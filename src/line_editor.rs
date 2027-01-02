use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::io::AsRawHandle;
use std::path::PathBuf;
use std::ptr::null;

use unicode_width::UnicodeWidthStr;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Console::{
    CONSOLE_SCREEN_BUFFER_INFO, COORD, ENABLE_ECHO_INPUT, ENABLE_EXTENDED_FLAGS, ENABLE_LINE_INPUT,
    ENABLE_PROCESSED_INPUT, ENABLE_QUICK_EDIT_MODE, FillConsoleOutputCharacterW, GetConsoleMode,
    GetConsoleScreenBufferInfo, INPUT_RECORD, KEY_EVENT, LEFT_ALT_PRESSED, LEFT_CTRL_PRESSED,
    RIGHT_ALT_PRESSED, RIGHT_CTRL_PRESSED, ReadConsoleInputW, SetConsoleCursorPosition,
    SetConsoleMode, WriteConsoleW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LCONTROL, VK_LEFT,
    VK_LMENU, VK_LSHIFT, VK_MENU, VK_RCONTROL, VK_RETURN, VK_RIGHT, VK_RMENU, VK_RSHIFT, VK_SHIFT,
    VK_TAB, VK_UP,
};

use crate::shell_state::ShellState;

struct Completion {
    commands: Vec<String>,
    variables: Vec<String>,
    path: Option<std::ffi::OsString>,
}

struct HistorySearch {
    query: String,
    position: Option<usize>,
    origin: usize,
    forward: bool,
    failing: bool,
    original_line: String,
    original_cursor: usize,
}

impl HistorySearch {
    fn update(&mut self, history: &[String], repeat: bool) -> Option<usize> {
        let position = if self.forward {
            let start = self
                .position
                .map_or(self.origin, |index| index + usize::from(repeat));
            (start..history.len()).find(|index| history[*index].contains(&self.query))
        } else {
            let end = self
                .position
                .map_or(self.origin, |index| index + usize::from(!repeat));
            (0..end)
                .rev()
                .find(|index| history[*index].contains(&self.query))
        };
        self.failing = position.is_none();
        if let Some(index) = position {
            self.position = Some(index);
        }
        position
    }

    fn prompt(&self) -> String {
        let failure = if self.failing { "failing " } else { "" };
        let direction = if self.forward { "forward" } else { "reverse" };
        format!("({failure}{direction}-i-search)${}: ", self.query)
    }
}

impl Completion {
    fn complete(
        &self,
        line: &str,
        cursor: usize,
        state: &mut ShellState,
    ) -> (usize, Vec<String>, bool) {
        let wordbreaks = state
            .variable("COMP_WORDBREAKS")
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_else(|| crate::completion::DEFAULT_COMP_WORDBREAKS.to_owned());
        let (start, command) = word_start(&line[..cursor], &wordbreaks);
        let raw = &line[start..cursor];
        if let Some(prefix) = raw.strip_prefix('$') {
            let (prefix, braces) = prefix
                .strip_prefix('{')
                .map_or((prefix, false), |name| (name, true));
            let candidates = self
                .variables
                .iter()
                .filter(|name| name.starts_with(prefix))
                .map(|name| {
                    if braces {
                        format!("${{{name}}}")
                    } else {
                        format!("${name}")
                    }
                })
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            return (start, candidates, false);
        }
        let (quote, prefix) = unquote(raw);
        let words = completion_words(&line[..cursor], &wordbreaks);
        if let Some((matches, options)) =
            crate::pipeline::complete_line(state, line, cursor, &words)
            && (!matches.is_empty()
                || !options.contains("default") && !options.contains("bashdefault"))
        {
            let mut candidates: Vec<_> = matches
                .into_iter()
                .map(|mut candidate| {
                    let directory = options.contains("filenames")
                        && crate::files::windows_path(std::ffi::OsStr::new(&candidate)).is_dir();
                    if directory && !candidate.ends_with('/') {
                        candidate.push('/');
                    }
                    if options.contains("noquote") {
                        candidate
                    } else {
                        escape_completion(&candidate, quote, directory, state)
                    }
                })
                .collect();
            if !options.contains("nosort") {
                candidates.sort();
            }
            return (start, candidates, options.contains("nospace"));
        }
        if command
            && prefix.is_empty()
            && state.shopt_enabled("no_empty_cmd_completion")
            && crate::completion::lookup(&state.completion_specs, None).is_none()
        {
            return (start, Vec::new(), false);
        }
        let mut candidates = BTreeSet::new();
        if command && !prefix.contains(['/', '\\']) && !prefix.contains(':') {
            let lower = prefix.to_lowercase();
            for name in &self.commands {
                if name.to_lowercase().starts_with(&lower) {
                    candidates.insert(escape(name, quote, false));
                }
            }
            if let Some(path) = &self.path {
                for directory in std::env::split_paths(path) {
                    let Ok(entries) = std::fs::read_dir(directory) else {
                        continue;
                    };
                    for entry in entries.flatten() {
                        let path = entry.path();
                        let Some(extension) = path.extension().and_then(|value| value.to_str())
                        else {
                            continue;
                        };
                        if !["exe", "com", "cmd", "bat"]
                            .iter()
                            .any(|value| extension.eq_ignore_ascii_case(value))
                        {
                            continue;
                        }
                        let Some(name) = path.file_stem().and_then(|value| value.to_str()) else {
                            continue;
                        };
                        if name.to_lowercase().starts_with(&lower) {
                            candidates.insert(escape(name, quote, false));
                        }
                    }
                }
            }
        } else {
            let split = prefix.rfind(['/', '\\']).map_or(0, |index| index + 1);
            let (directory, name) = prefix.split_at(split);
            let expanded = if let Some(rest) = directory.strip_prefix("~/") {
                crate::shell::home_directory().map(|home| PathBuf::from(home).join(rest))
            } else if directory.is_empty() {
                Some(PathBuf::from("."))
            } else {
                Some(crate::files::windows_path(std::ffi::OsStr::new(directory)))
            };
            let (directory, directory_path) = match expanded {
                Some(directory_path) => {
                    if directory_path.is_dir() {
                        (directory.to_owned(), directory_path)
                    } else if state.shopt_enabled("dirspell") {
                        correct_directory(directory)
                            .unwrap_or_else(|| (directory.to_owned(), directory_path))
                    } else {
                        (directory.to_owned(), directory_path)
                    }
                }
                None => return (start, Vec::new(), false),
            };
            if let Ok(entries) = std::fs::read_dir(directory_path) {
                let lower = name.to_lowercase();
                let ignored_suffixes = state
                    .variable("FIGNORE")
                    .map(|value| {
                        value
                            .to_string_lossy()
                            .split(':')
                            .filter(|suffix| !suffix.is_empty())
                            .map(str::to_owned)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let mut accepted = Vec::new();
                let mut ignored = Vec::new();
                for entry in entries.flatten() {
                    let filename = entry.file_name();
                    let Some(filename) = filename.to_str() else {
                        continue;
                    };
                    if !filename.to_lowercase().starts_with(&lower)
                        || filename.starts_with('.') && !name.starts_with('.')
                    {
                        continue;
                    }
                    let is_directory = entry.path().is_dir();
                    let replacement_directory = if state.shopt_enabled("direxpand") {
                        expand_directory(&directory).unwrap_or_else(|| directory.to_owned())
                    } else {
                        directory.to_owned()
                    };
                    let mut replacement = format!("{replacement_directory}{filename}");
                    if is_directory {
                        replacement.push('/');
                    }
                    let escaped = escape_completion(&replacement, quote, is_directory, state);
                    if !is_directory
                        && ignored_suffixes
                            .iter()
                            .any(|suffix| filename.ends_with(suffix))
                    {
                        ignored.push(escaped);
                    } else {
                        accepted.push(escaped);
                    }
                }
                let selected = if !accepted.is_empty() || state.shopt_enabled("force_fignore") {
                    accepted
                } else {
                    ignored
                };
                for candidate in selected {
                    candidates.insert(candidate);
                }
            }
        }
        (start, candidates.into_iter().collect(), false)
    }
}

fn expand_directory(directory: &str) -> Option<String> {
    let rest = directory.strip_prefix("~/")?;
    let home = crate::shell::home_directory()?;
    let mut expanded = PathBuf::from(home)
        .join(rest)
        .to_string_lossy()
        .replace('\\', "/");
    if !expanded.ends_with('/') {
        expanded.push('/');
    }
    Some(expanded)
}

fn correct_directory(directory: &str) -> Option<(String, PathBuf)> {
    let body = directory.strip_suffix(['/', '\\']).unwrap_or(directory);
    let separator = body.rfind(['/', '\\']);
    let (parent, misspelled) =
        separator.map_or(("", body), |index| (&body[..=index], &body[index + 1..]));
    if misspelled.is_empty() {
        return None;
    }
    let parent_path = if parent.is_empty() {
        PathBuf::from(".")
    } else if let Some(rest) = parent.strip_prefix("~/") {
        PathBuf::from(crate::shell::home_directory()?).join(rest)
    } else {
        crate::files::windows_path(std::ffi::OsStr::new(parent))
    };
    let mut best = None;
    let mut best_distance = usize::MAX;
    for entry in std::fs::read_dir(parent_path).ok()?.flatten() {
        if !entry.path().is_dir() {
            continue;
        }
        let candidate = entry.file_name().to_string_lossy().into_owned();
        let distance = edit_distance(&misspelled.to_lowercase(), &candidate.to_lowercase());
        if distance < best_distance {
            best = Some(candidate);
            best_distance = distance;
        } else if distance == best_distance {
            best = None;
        }
    }
    let candidate = best?;
    if best_distance > 2 {
        return None;
    }
    let corrected = format!("{parent}{candidate}/");
    let corrected_path = if parent.is_empty() {
        PathBuf::from(candidate)
    } else if let Some(rest) = parent.strip_prefix("~/") {
        PathBuf::from(crate::shell::home_directory()?)
            .join(rest)
            .join(&candidate)
    } else {
        let parent_path = crate::files::windows_path(std::ffi::OsStr::new(parent));
        parent_path.join(candidate)
    };
    Some((corrected, corrected_path))
}

fn edit_distance(left: &str, right: &str) -> usize {
    let mut previous: Vec<_> = (0..=right.chars().count()).collect();
    for (left_index, left_character) in left.chars().enumerate() {
        let mut current = vec![left_index + 1];
        for (right_index, right_character) in right.chars().enumerate() {
            current.push(if left_character == right_character {
                previous[right_index]
            } else {
                1 + previous[right_index]
                    .min(previous[right_index + 1])
                    .min(current[right_index])
            });
        }
        previous = current;
    }
    previous[right.chars().count()]
}

fn completion_words(line: &str, wordbreaks: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut start = None;
    let mut quote = None;
    let mut escaped = false;
    for (index, character) in line.char_indices() {
        if escaped {
            escaped = false;
        } else if character == '\\' && quote != Some('\'') {
            start.get_or_insert(index);
            escaped = true;
        } else if let Some(delimiter) = quote {
            if character == delimiter {
                quote = None;
            }
        } else if matches!(character, '\'' | '"') {
            start.get_or_insert(index);
            quote = Some(character);
        } else if wordbreaks.contains(character) {
            if let Some(begin) = start.take() {
                words.push(unquote(&line[begin..index]).1);
            }
            if matches!(character, ';' | '|' | '&' | '\n') {
                words.clear();
            }
        } else {
            start.get_or_insert(index);
        }
    }
    words.push(start.map_or_else(String::new, |begin| unquote(&line[begin..]).1));
    words
}

fn word_start(line: &str, wordbreaks: &str) -> (usize, bool) {
    let mut start = 0;
    let mut command = true;
    let mut in_word = false;
    let mut quote = None;
    let mut escaped = false;
    for (index, character) in line.char_indices() {
        if escaped {
            escaped = false;
        } else if character == '\\' && quote != Some('\'') {
            escaped = true;
            if !in_word {
                start = index;
                in_word = true;
            }
        } else if let Some(delimiter) = quote {
            if character == delimiter {
                quote = None;
            }
        } else if matches!(character, '\'' | '"') {
            if !in_word {
                start = index;
                in_word = true;
            }
            quote = Some(character);
        } else if wordbreaks.contains(character) {
            if in_word {
                command = false;
            }
            in_word = false;
            start = index + character.len_utf8();
            if matches!(character, ';' | '|' | '&' | '\n') {
                command = true;
            }
        } else if !in_word {
            start = index;
            in_word = true;
        }
    }
    (start, command)
}

fn unquote(raw: &str) -> (Option<char>, String) {
    let quote = raw
        .chars()
        .next()
        .filter(|character| matches!(character, '\'' | '"'));
    let body = if let Some(quote) = quote {
        let body = &raw[quote.len_utf8()..];
        body.strip_suffix(quote).unwrap_or(body)
    } else {
        raw
    };
    if quote == Some('\'') {
        return (quote, body.to_owned());
    }
    let mut result = String::new();
    let mut characters = body.chars().peekable();
    while let Some(character) = characters.next() {
        if character == '\\'
            && characters.peek().is_some_and(|next| {
                " \t\\'\"$;&|()<>*?[]{}!".contains(*next) || *next == char::from(96)
            })
        {
            result.push(characters.next().unwrap());
        } else {
            result.push(character);
        }
    }
    (quote, result)
}

fn escape(value: &str, quote: Option<char>, directory: bool) -> String {
    match quote {
        Some('\'') => {
            let mut result = format!("'{}", value.replace('\'', "'\\''"));
            if !directory {
                result.push('\'');
            }
            result
        }
        Some('"') => {
            let mut result = String::from("\"");
            for character in value.chars() {
                if matches!(character, '\\' | '"' | '$') || character == char::from(96) {
                    result.push('\\');
                }
                result.push(character);
            }
            if !directory {
                result.push('"');
            }
            result
        }
        _ => {
            let mut result = String::new();
            for character in value.chars() {
                if character.is_whitespace()
                    || "\\'\"$;&|()<>*?[]{}!".contains(character)
                    || character == char::from(96)
                {
                    result.push('\\');
                }
                result.push(character);
            }
            result
        }
    }
}

fn escape_completion(
    value: &str,
    quote: Option<char>,
    directory: bool,
    state: &ShellState,
) -> String {
    let escaped = escape(value, quote, directory);
    if quote.is_none() && !state.shopt_enabled("complete_fullquote") {
        escaped.replace(r"\$", "$")
    } else {
        escaped
    }
}

fn check(result: i32) -> io::Result<()> {
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

struct InputMode {
    input: HANDLE,
    original: u32,
}

impl InputMode {
    fn new(input: HANDLE) -> io::Result<Self> {
        let mut original = 0;
        check(unsafe { GetConsoleMode(input, &mut original) })?;
        let mode = (original & !(ENABLE_LINE_INPUT | ENABLE_ECHO_INPUT | ENABLE_QUICK_EDIT_MODE))
            | ENABLE_EXTENDED_FLAGS
            | ENABLE_PROCESSED_INPUT;
        check(unsafe { SetConsoleMode(input, mode) })?;
        Ok(Self { input, original })
    }
}

impl Drop for InputMode {
    fn drop(&mut self) {
        unsafe { SetConsoleMode(self.input, self.original) };
    }
}

fn screen_info(output: HANDLE) -> io::Result<CONSOLE_SCREEN_BUFFER_INFO> {
    let mut info = CONSOLE_SCREEN_BUFFER_INFO::default();
    check(unsafe { GetConsoleScreenBufferInfo(output, &mut info) })?;
    Ok(info)
}

fn write_console(output: HANDLE, text: &str) -> io::Result<()> {
    let wide: Vec<_> = text.encode_utf16().collect();
    let mut written = 0;
    check(unsafe {
        WriteConsoleW(
            output,
            wide.as_ptr().cast(),
            wide.len() as u32,
            &mut written,
            null(),
        )
    })?;
    if written != wide.len() as u32 {
        return Err(io::ErrorKind::WriteZero.into());
    }
    Ok(())
}

struct Display {
    output: HANDLE,
    start: COORD,
    end: COORD,
    text: String,
}

impl Display {
    fn new(output: HANDLE) -> io::Result<Self> {
        let start = screen_info(output)?.dwCursorPosition;
        Ok(Self {
            output,
            start,
            end: start,
            text: String::new(),
        })
    }

    fn draw(&mut self, prompt: &str, line: &str, cursor: usize) -> io::Result<()> {
        let info = screen_info(self.output)?;
        let width = i32::from(info.dwSize.X).max(1);
        let text = format!("{prompt}{line}");
        let common = self
            .text
            .chars()
            .zip(text.chars())
            .take_while(|(left, right)| left == right)
            .map(|(character, _)| character.len_utf8())
            .sum::<usize>();
        let start = i32::from(self.start.Y) * width + i32::from(self.start.X);
        let coordinate = |offset: i32| COORD {
            X: (offset % width) as i16,
            Y: (offset / width) as i16,
        };
        if common < text.len() {
            check(unsafe {
                SetConsoleCursorPosition(
                    self.output,
                    coordinate(start + self.text[..common].width() as i32),
                )
            })?;
            write_console(self.output, &text[common..])?;
        }
        let end = screen_info(self.output)?.dwCursorPosition;
        let expected_end = start + text.width() as i32;
        let actual_end = i32::from(end.Y) * width + i32::from(end.X);
        if common < text.len() && actual_end < expected_end {
            let adjusted = (actual_end - text.width() as i32).max(0);
            self.start = coordinate(adjusted);
        }
        let start = i32::from(self.start.Y) * width + i32::from(self.start.X);
        let end_offset = start + text.width() as i32;
        if self.text.width() > text.width() {
            let mut written = 0;
            check(unsafe {
                FillConsoleOutputCharacterW(
                    self.output,
                    u16::from(b' '),
                    (self.text.width() - text.width()) as u32,
                    coordinate(end_offset),
                    &mut written,
                )
            })?;
        }
        self.end = coordinate(end_offset);
        self.text = text;
        let offset = (start + prompt.width() as i32 + line[..cursor].width() as i32)
            .min(i32::from(info.dwSize.Y) * width - 1);
        check(unsafe { SetConsoleCursorPosition(self.output, coordinate(offset)) })
    }

    fn finish(&self) -> io::Result<()> {
        check(unsafe { SetConsoleCursorPosition(self.output, self.end) })?;
        write_console(self.output, "\r\n")
    }
}

fn previous_boundary(line: &str, cursor: usize) -> usize {
    line[..cursor]
        .char_indices()
        .next_back()
        .map_or(0, |(index, _)| index)
}

fn next_boundary(line: &str, cursor: usize) -> usize {
    cursor + line[cursor..].chars().next().map_or(0, char::len_utf8)
}

fn previous_word_boundary(line: &str, cursor: usize) -> usize {
    let mut position = cursor;
    while position > 0
        && line[..position]
            .chars()
            .next_back()
            .is_some_and(char::is_whitespace)
    {
        position = previous_boundary(line, position);
    }
    while position > 0
        && !line[..position]
            .chars()
            .next_back()
            .is_some_and(char::is_whitespace)
    {
        position = previous_boundary(line, position);
    }
    position
}

fn next_word_boundary(line: &str, cursor: usize) -> usize {
    let mut position = cursor;
    while position < line.len()
        && line[position..]
            .chars()
            .next()
            .is_some_and(char::is_whitespace)
    {
        position = next_boundary(line, position);
    }
    while position < line.len()
        && !line[position..]
            .chars()
            .next()
            .is_some_and(char::is_whitespace)
    {
        position = next_boundary(line, position);
    }
    position
}

fn kill_range(
    line: &mut String,
    range: std::ops::Range<usize>,
    ring: &mut Vec<String>,
    backward: bool,
    merge: bool,
) -> bool {
    if range.is_empty() {
        return false;
    }
    let removed = line[range.clone()].to_owned();
    line.replace_range(range, "");
    if merge && let Some(previous) = ring.first_mut() {
        if backward {
            previous.insert_str(0, &removed);
        } else {
            previous.push_str(&removed);
        }
    } else {
        ring.insert(0, removed);
        ring.truncate(60);
    }
    true
}

fn transpose_characters(line: &mut String, cursor: &mut usize) {
    if *cursor == 0 || line.is_empty() {
        return;
    }
    let at_end = *cursor == line.len();
    let (left_start, middle, right_end) = if at_end {
        let middle = previous_boundary(line, *cursor);
        if middle == 0 {
            return;
        }
        (previous_boundary(line, middle), middle, *cursor)
    } else {
        (
            previous_boundary(line, *cursor),
            *cursor,
            next_boundary(line, *cursor),
        )
    };
    let left = line[left_start..middle].to_owned();
    let right = line[middle..right_end].to_owned();
    line.replace_range(left_start..right_end, &format!("{right}{left}"));
    if !at_end {
        *cursor = left_start + right.len();
    }
}

fn common_prefix(candidates: &[String]) -> String {
    let Some(first) = candidates.first() else {
        return String::new();
    };
    let mut end = first.len();
    for candidate in &candidates[1..] {
        end = first[..end]
            .char_indices()
            .take_while(|(index, character)| {
                candidate
                    .get(*index..)
                    .is_some_and(|suffix| suffix.starts_with(*character))
            })
            .map(|(index, character)| index + character.len_utf8())
            .last()
            .unwrap_or(0);
    }
    first[..end].to_owned()
}

pub(crate) struct LineEditor {
    input: File,
    output: File,
}

impl LineEditor {
    pub(crate) fn new() -> io::Result<Self> {
        Ok(Self {
            input: OpenOptions::new().read(true).write(true).open("CONIN$")?,
            output: OpenOptions::new().read(true).write(true).open("CONOUT$")?,
        })
    }

    pub(crate) fn window_size(&self) -> io::Result<(u16, u16)> {
        let info = screen_info(self.output.as_raw_handle())?;
        let width = i32::from(info.srWindow.Right) - i32::from(info.srWindow.Left) + 1;
        let height = i32::from(info.srWindow.Bottom) - i32::from(info.srWindow.Top) + 1;
        Ok((
            u16::try_from(width.max(1)).unwrap_or(u16::MAX),
            u16::try_from(height.max(1)).unwrap_or(u16::MAX),
        ))
    }

    pub(crate) fn read_with_initial(
        &mut self,
        state: &mut ShellState,
        initial: Option<&str>,
        status: i32,
    ) -> io::Result<Option<String>> {
        let input = self.input.as_raw_handle();
        let output = self.output.as_raw_handle();
        let _mode = InputMode::new(input)?;
        let mut display = Display::new(output)?;
        let (commands, variables) = state.completion_names();
        let completion = Completion {
            commands,
            variables,
            path: state.variable("PATH"),
        };
        let history: Vec<_> = state.history.entries().map(str::to_owned).collect();
        let mut history_index = history.len();
        let mut draft = String::new();
        let mut line = initial.unwrap_or_default().to_owned();
        let mut cursor = line.len();
        let mut search: Option<HistorySearch> = None;
        let mut surrogate = None;
        let mut last_tab = false;
        let mut pending_meta = false;
        let mut last_kill = false;
        let mut last_yank: Option<(usize, usize)> = None;
        let prompt = crate::interactive::prompt_text(state, "PS1", "wbash$ ", status);
        display.draw(&prompt, &line, cursor)?;
        loop {
            if !crate::children::wait_console_input(input)? {
                let pending = crate::children::take_pending_signals();
                let child_completion = crate::children::take_child_completion_wake();
                if crate::children::console_signal() == 1 {
                    display.finish()?;
                    return Err(io::ErrorKind::Interrupted.into());
                }
                if !pending.is_empty() || child_completion {
                    state.pending_signals.extend(pending);
                    display.finish()?;
                    return Ok(Some(String::new()));
                }
                crate::children::clear_interrupt();
                display.finish()?;
                return Err(io::ErrorKind::Interrupted.into());
            }
            let mut record = INPUT_RECORD::default();
            let mut count = 0;
            check(unsafe { ReadConsoleInputW(input, &mut record, 1, &mut count) })?;
            if count == 0 || u32::from(record.EventType) != KEY_EVENT {
                continue;
            }
            let key = unsafe { record.Event.KeyEvent };
            let character = unsafe { key.uChar.UnicodeChar };
            let is_surrogate = (0xd800..=0xdfff).contains(&character);
            if (key.bKeyDown == 0) != is_surrogate {
                continue;
            }
            let code = key.wVirtualKeyCode;
            if !is_surrogate
                && matches!(
                    code,
                    VK_CONTROL
                        | VK_SHIFT
                        | VK_MENU
                        | VK_LCONTROL
                        | VK_RCONTROL
                        | VK_LSHIFT
                        | VK_RSHIFT
                        | VK_LMENU
                        | VK_RMENU
                )
            {
                continue;
            }
            let control = key.dwControlKeyState & (LEFT_CTRL_PRESSED | RIGHT_CTRL_PRESSED) != 0;
            let alt = key.dwControlKeyState & (LEFT_ALT_PRESSED | RIGHT_ALT_PRESSED) != 0;
            if code == VK_ESCAPE && !control && !alt {
                if search.take().is_some() {
                    display.draw(&prompt, &line, cursor)?;
                    continue;
                }
                pending_meta = true;
                continue;
            }
            let meta = pending_meta || (alt && key.dwControlKeyState & RIGHT_ALT_PRESSED == 0);
            pending_meta = false;
            let letter = if !alt
                && (1..=26).contains(&character)
                && !matches!(code, VK_TAB | VK_RETURN | VK_BACK)
            {
                char::from_u32(u32::from(character) + u32::from(b'A') - 1)
            } else if control && !alt {
                char::from_u32(u32::from(code)).map(|value| value.to_ascii_uppercase())
            } else {
                None
            };
            let meta_letter = if meta && !control {
                char::from_u32(u32::from(character))
                    .filter(char::is_ascii_alphabetic)
                    .or_else(|| char::from_u32(u32::from(code)).filter(char::is_ascii_alphabetic))
                    .map(|value| value.to_ascii_uppercase())
            } else {
                None
            };
            if let Some(current) = search.as_mut() {
                let mut repeat = false;
                let handled = match (code, letter) {
                    (VK_RETURN, _) => {
                        display.finish()?;
                        return Ok(Some(line));
                    }
                    (_, Some('R' | 'S')) => {
                        let forward = letter == Some('S');
                        repeat = true;
                        current.forward = forward;
                        true
                    }
                    (_, Some('C' | 'G')) => {
                        line.clone_from(&current.original_line);
                        cursor = current.original_cursor;
                        search = None;
                        display.draw(&prompt, &line, cursor)?;
                        continue;
                    }
                    (VK_BACK, _) => {
                        current.query.pop();
                        current.position = None;
                        true
                    }
                    (_, _) if !control && !alt && character >= 32 => {
                        for value in crate::children::decode_console_unit(character, &mut surrogate)
                            .into_iter()
                            .flatten()
                        {
                            current.query.push(value);
                        }
                        true
                    }
                    _ => false,
                };
                if handled {
                    if let Some(found) = current.update(&history, repeat) {
                        line.clone_from(&history[found]);
                        cursor = line.len();
                    }
                    display.draw(&current.prompt(), &line, cursor)?;
                    continue;
                }
                search = None;
            }
            let merge_kill = last_kill;
            last_kill = false;
            let previous_yank = last_yank.take();
            if let Some(letter) = meta_letter {
                match letter {
                    'B' => cursor = previous_word_boundary(&line, cursor),
                    'F' => cursor = next_word_boundary(&line, cursor),
                    'D' => {
                        let end = next_word_boundary(&line, cursor);
                        last_kill = kill_range(
                            &mut line,
                            cursor..end,
                            &mut state.readline_kill_ring,
                            false,
                            merge_kill,
                        );
                    }
                    'Y' => {
                        if let Some((start, end)) = previous_yank
                            && !state.readline_kill_ring.is_empty()
                        {
                            state.readline_kill_ring.rotate_left(1);
                            let value = &state.readline_kill_ring[0];
                            line.replace_range(start..end, value);
                            cursor = start + value.len();
                            last_yank = Some((start, cursor));
                        }
                    }
                    _ => {}
                }
                if matches!(letter, 'B' | 'F' | 'D' | 'Y') {
                    last_tab = false;
                    display.draw(&prompt, &line, cursor)?;
                    continue;
                }
            }
            match (code, letter) {
                (VK_RETURN, _) => {
                    display.finish()?;
                    return Ok(Some(line));
                }
                (_, Some('C')) => {
                    display.finish()?;
                    return Err(io::ErrorKind::Interrupted.into());
                }
                (_, Some('D')) if line.is_empty() => {
                    display.finish()?;
                    return Ok(None);
                }
                (VK_LEFT, _) | (_, Some('B')) => {
                    cursor = previous_boundary(&line, cursor);
                }
                (VK_RIGHT, _) | (_, Some('F')) => {
                    cursor = next_boundary(&line, cursor);
                }
                (VK_HOME, _) | (_, Some('A')) => {
                    cursor = 0;
                }
                (VK_END, _) | (_, Some('E')) => {
                    cursor = line.len();
                }
                (VK_BACK, _) => {
                    let previous = previous_boundary(&line, cursor);
                    line.replace_range(previous..cursor, "");
                    cursor = previous;
                }
                (VK_DELETE, _) | (_, Some('D')) => {
                    line.replace_range(cursor..next_boundary(&line, cursor), "");
                }
                (_, Some('U')) => {
                    last_kill = kill_range(
                        &mut line,
                        0..cursor,
                        &mut state.readline_kill_ring,
                        true,
                        merge_kill,
                    );
                    cursor = 0;
                }
                (_, Some('K')) => {
                    let end = line.len();
                    last_kill = kill_range(
                        &mut line,
                        cursor..end,
                        &mut state.readline_kill_ring,
                        false,
                        merge_kill,
                    );
                }
                (_, Some('W')) => {
                    let mut previous = cursor;
                    while previous > 0
                        && line[..previous]
                            .chars()
                            .next_back()
                            .is_some_and(char::is_whitespace)
                    {
                        previous = previous_boundary(&line, previous);
                    }
                    while previous > 0
                        && !line[..previous]
                            .chars()
                            .next_back()
                            .is_some_and(char::is_whitespace)
                    {
                        previous = previous_boundary(&line, previous);
                    }
                    last_kill = kill_range(
                        &mut line,
                        previous..cursor,
                        &mut state.readline_kill_ring,
                        true,
                        merge_kill,
                    );
                    cursor = previous;
                }
                (_, Some('Y')) => {
                    if let Some(value) = state.readline_kill_ring.first() {
                        let start = cursor;
                        line.insert_str(cursor, value);
                        cursor += value.len();
                        last_yank = Some((start, cursor));
                    }
                }
                (_, Some('T')) => {
                    transpose_characters(&mut line, &mut cursor);
                }
                (VK_UP, _) | (_, Some('P')) => {
                    if history_index == history.len() {
                        draft = line.clone();
                    }
                    history_index = history_index.saturating_sub(1);
                    if let Some(entry) = history.get(history_index) {
                        line.clone_from(entry);
                        cursor = line.len();
                    }
                }
                (VK_DOWN, _) | (_, Some('N')) => {
                    history_index = (history_index + 1).min(history.len());
                    line = history
                        .get(history_index)
                        .cloned()
                        .unwrap_or_else(|| draft.clone());
                    cursor = line.len();
                }
                (_, Some('R' | 'S')) => {
                    let current = HistorySearch {
                        query: String::new(),
                        position: None,
                        origin: history_index,
                        forward: letter == Some('S'),
                        failing: false,
                        original_line: line.clone(),
                        original_cursor: cursor,
                    };
                    display.draw(&current.prompt(), &line, cursor)?;
                    search = Some(current);
                    last_tab = false;
                    continue;
                }
                (VK_TAB, _) => {
                    let (start, candidates, nospace) = completion.complete(&line, cursor, state);
                    if !candidates.is_empty() {
                        let replacement = if candidates.len() == 1 {
                            candidates[0].clone()
                        } else {
                            common_prefix(&candidates)
                        };
                        if replacement.len() > cursor - start || candidates.len() == 1 {
                            let mut replacement = replacement;
                            if candidates.len() == 1
                                && !nospace
                                && !replacement.ends_with('/')
                                && cursor == line.len()
                            {
                                replacement.push(' ');
                            }
                            line.replace_range(start..cursor, &replacement);
                            cursor = start + replacement.len();
                        } else if last_tab {
                            display.finish()?;
                            write_console(output, &candidates.join("  "))?;
                            write_console(output, "\r\n")?;
                            display = Display::new(output)?;
                        }
                    }
                    last_tab = true;
                    display.draw(&prompt, &line, cursor)?;
                    continue;
                }
                (_, _)
                    if !control
                        && (!alt || key.dwControlKeyState & RIGHT_ALT_PRESSED != 0)
                        && character >= 32 =>
                {
                    for value in crate::children::decode_console_unit(character, &mut surrogate)
                        .into_iter()
                        .flatten()
                    {
                        line.insert(cursor, value);
                        cursor += value.len_utf8();
                    }
                }
                _ => continue,
            }
            last_tab = false;
            display.draw(&prompt, &line, cursor)?;
        }
    }
}
