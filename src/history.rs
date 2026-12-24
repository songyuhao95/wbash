use std::collections::{BTreeMap, VecDeque};
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::files::windows_path;
use crate::glob::matches_pattern;
use crate::shell::home_directory;

const DEFAULT_SIZE: usize = 500;
const USAGE: &str =
    "history [-c] [-d offset] [n] or history -anrw [filename] or history -ps arg [arg...]";

#[derive(Default, Serialize, Deserialize)]
pub struct History {
    entries: VecDeque<Entry>,
    display_base: i64,
    event_base: usize,
    current: Option<usize>,
    file_positions: BTreeMap<PathBuf, usize>,
    #[serde(skip)]
    path_override: Option<PathBuf>,
    #[serde(skip)]
    histcontrol_override: Option<String>,
    #[serde(skip)]
    histignore_override: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    command: String,
    pending: bool,
}

impl History {
    pub fn set_path(&mut self, path: Option<&OsStr>) {
        self.path_override = path.map(windows_path);
    }

    pub fn set_filters(&mut self, control: Option<&OsStr>, ignore: Option<&OsStr>) {
        self.histcontrol_override = control.map(|value| value.to_string_lossy().into_owned());
        self.histignore_override = ignore.map(|value| value.to_string_lossy().into_owned());
    }

    #[cfg(windows)]
    pub(crate) fn entries(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|entry| entry.command.as_str())
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.display_base == 0 && self.file_positions.is_empty()
    }

    pub fn load(&mut self) -> io::Result<()> {
        if let Some(path) = self.configured_path() {
            match self.read_file(&path, false) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                result => result?,
            }
        }
        Ok(())
    }

    pub fn save(&mut self) -> io::Result<()> {
        if let Some(path) = self.configured_path() {
            self.append_file(
                &path,
                size_limit("HISTFILESIZE", size_limit("HISTSIZE", Some(DEFAULT_SIZE))),
            )?;
        }
        Ok(())
    }

    pub fn record(&mut self, command: &str) {
        self.current = None;
        let environment_ignore = env::var("HISTIGNORE").ok();
        let control = self
            .histcontrol_override
            .clone()
            .or_else(|| env::var("HISTCONTROL").ok())
            .unwrap_or_default();
        let has = |setting| control.split(':').any(|value| value == setting);
        let duplicate = self
            .entries
            .back()
            .is_some_and(|entry| entry.command == command);
        if command.is_empty()
            || (has("ignorespace") || has("ignoreboth")) && command.starts_with(' ')
            || (has("ignoredups") || has("ignoreboth")) && duplicate
            || ignored(
                command,
                duplicate,
                self.histignore_override
                    .as_deref()
                    .or(environment_ignore.as_deref()),
            )
        {
            return;
        }
        if has("erasedups") {
            let original = self.entries.len();
            self.entries.retain(|entry| entry.command != command);
            self.display_base -= (original - self.entries.len()) as i64;
        }
        self.add(command.to_owned(), true);
        self.current = self.entries.len().checked_sub(1);
    }

    pub fn record_script_command(&mut self, command: &str, cmdhist: bool, lithist: bool) {
        if !cmdhist || lithist || !command.contains('\n') {
            self.record(command);
            return;
        }
        let mut normalized = String::new();
        for (index, line) in command.lines().enumerate() {
            if index != 0 {
                normalized.push(' ');
            }
            normalized.push_str(line);
            if !line.is_empty()
                && !line.trim_end().ends_with([';', '|', '&', '{', '}'])
                && command.lines().nth(index + 1).is_some()
                && matches!(line.trim(), "do" | "then" | "else" | "{")
            {
                normalized.push(';');
            }
        }
        self.record(&normalized);
    }

    pub fn fc(
        &mut self,
        arguments: &[OsString],
        output: &mut dyn Write,
        errors: &mut dyn Write,
    ) -> (i32, Option<String>) {
        let mut listing = false;
        let mut numbers = true;
        let mut reverse = false;
        let mut editor = None;
        let mut substitute = false;
        let mut operands = Vec::new();
        let mut stop_options = false;
        let mut iter = arguments.iter().map(|value| value.to_string_lossy());
        while let Some(argument) = iter.next() {
            if argument == "--" {
                operands.extend(iter.map(|value| value.into_owned()));
                break;
            }
            if !argument.starts_with('-') || argument == "-" {
                operands.push(argument.into_owned());
                operands.extend(iter.map(|value| value.into_owned()));
                break;
            }
            for flag in argument[1..].chars() {
                match flag {
                    'l' => listing = true,
                    'n' => numbers = false,
                    'r' => reverse = true,
                    's' => substitute = true,
                    'e' => {
                        editor = iter.next().map(|value| value.into_owned());
                        if editor.is_none() {
                            let _ = writeln!(errors, "fc: option requires an argument -- 'e'");
                            return (2, None);
                        }
                        for value in iter.by_ref() {
                            operands.push(value.into_owned());
                        }
                        stop_options = true;
                        break;
                    }
                    'v' => {
                        let _ = writeln!(errors, "fc: -v: invalid option");
                        let _ = writeln!(
                            errors,
                            "fc: usage: fc [-e ename] [-lnr] [first] [last] or fc -s [pat=rep] [command]"
                        );
                        return (2, None);
                    }
                    _ => {
                        let _ = writeln!(errors, "fc: -{flag}: invalid option");
                        let _ = writeln!(
                            errors,
                            "fc: usage: fc [-e ename] [-lnr] [first] [last] or fc -s [pat=rep] [command]"
                        );
                        return (2, None);
                    }
                }
            }
            if stop_options {
                break;
            }
        }
        if substitute {
            let replacement = operands.first().cloned().unwrap_or_default();
            let Some(separator) = replacement.find('=') else {
                let _ = writeln!(
                    errors,
                    "fc: usage: fc [-e ename] [-lnr] [first] [last] or fc -s [pat=rep] [command]"
                );
                return (2, None);
            };
            let pattern = &replacement[..separator];
            let replacement = &replacement[separator + 1..];
            let specification = operands.get(1).map(String::as_str);
            let Some(command) = self.resolve_command(specification) else {
                let _ = writeln!(errors, "fc: no command found");
                return (1, None);
            };
            let command = command.replace(pattern, replacement);
            let _ = writeln!(output, "{command}");
            return (0, Some(command));
        }

        let (start, end) = self.resolve_range(&operands);
        if start >= end || end > self.entries.len() {
            let _ = writeln!(errors, "fc: history specification out of range");
            return (1, None);
        }
        let mut selected = self.entries.range(start..end).collect::<Vec<_>>();
        if reverse {
            selected.reverse();
        }
        if !listing && editor.as_deref().is_none_or(|name| name == "cat") {
            for entry in &selected {
                let _ = writeln!(output, "{}", entry.command);
            }
            let command = selected
                .iter()
                .map(|entry| entry.command.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            return (0, Some(command));
        }
        for (offset, entry) in selected.iter().enumerate() {
            if numbers {
                let number = self.display_base + start as i64 + offset as i64 + 1;
                let _ = writeln!(output, "{number}\t {}", entry.command);
            } else {
                let _ = writeln!(output, "{}", entry.command);
            }
        }
        (0, None)
    }

    fn resolve_command(&self, specification: Option<&str>) -> Option<String> {
        let index = specification
            .and_then(|value| self.resolve_index(value))
            .unwrap_or_else(|| self.entries.len().saturating_sub(1));
        self.entries.get(index).map(|entry| entry.command.clone())
    }

    fn resolve_range(&self, operands: &[String]) -> (usize, usize) {
        if operands.is_empty() {
            return (self.entries.len().saturating_sub(16), self.entries.len());
        }
        let end = self
            .resolve_index(&operands[operands.len() - 1])
            .unwrap_or(self.entries.len().saturating_sub(1));
        let start = if operands.len() > 1 {
            self.resolve_index(&operands[0]).unwrap_or(end)
        } else {
            end
        };
        (start.min(end), end.saturating_add(1))
    }

    fn resolve_index(&self, specification: &str) -> Option<usize> {
        if let Ok(number) = specification.parse::<i64>() {
            if number < 0 {
                return self
                    .entries
                    .len()
                    .checked_sub(number.unsigned_abs() as usize);
            }
            return number
                .checked_sub(self.event_base as i64 + 1)
                .and_then(|index| usize::try_from(index).ok());
        }
        self.entries
            .iter()
            .rposition(|entry| entry.command.starts_with(specification))
    }

    fn add(&mut self, command: String, pending: bool) {
        self.entries.push_back(Entry { command, pending });
        self.limit();
    }

    fn limit(&mut self) {
        if let Some(maximum) = size_limit("HISTSIZE", Some(DEFAULT_SIZE)) {
            let drop = self.entries.len().saturating_sub(maximum);
            self.entries.drain(..drop);
            self.display_base += drop as i64;
            self.event_base += drop;
            self.current = self.current.and_then(|index| index.checked_sub(drop));
        }
    }

    fn remove(&mut self, index: usize) -> bool {
        if self.entries.remove(index).is_none() {
            return false;
        }
        self.current = match self.current {
            Some(current) if current == index => None,
            Some(current) if current > index => Some(current - 1),
            current => current,
        };
        true
    }

    fn remove_current(&mut self) {
        if let Some(index) = self.current {
            self.remove(index);
        }
    }

    pub fn execute(
        &mut self,
        arguments: &[OsString],
        output: &mut dyn Write,
        errors: &mut dyn Write,
    ) -> i32 {
        let mut arguments = arguments.iter().map(|arg| arg.to_string_lossy()).peekable();
        let mut action = None;
        let mut offset = None;
        while let Some(option) = arguments.next_if(|arg| arg.starts_with('-') && *arg != "-") {
            if option == "--" {
                break;
            }
            for flag in option[1..].chars() {
                match flag {
                    'c' => {
                        self.display_base = 0;
                        self.event_base = 0;
                        self.entries.clear();
                        self.current = None;
                    }
                    'd' => {
                        let Some(value) = arguments.next() else {
                            let _ =
                                writeln!(errors, "wbash: history: -d: option requires an argument");
                            return usage(errors);
                        };
                        offset = Some(value);
                    }
                    'a' | 'n' | 'r' | 'w' | 'p' | 's' => {
                        if action
                            .replace(flag)
                            .is_some_and(|previous| previous != flag)
                        {
                            let _ = writeln!(errors, "wbash: history: incompatible options");
                            return usage(errors);
                        }
                    }
                    _ => {
                        let _ = writeln!(errors, "wbash: history: -{flag}: invalid option");
                        return usage(errors);
                    }
                }
            }
        }
        if let Some(offset) = &offset {
            let index = offset
                .parse::<i64>()
                .ok()
                .and_then(|number| usize::try_from(number - self.display_base - 1).ok());
            if !index.is_some_and(|index| self.remove(index)) {
                let _ = writeln!(
                    errors,
                    "wbash: history: {offset}: history position out of range"
                );
                return 1;
            }
        }

        let operands = arguments.collect::<Vec<_>>();
        match action {
            Some('s') => {
                if !operands.is_empty() {
                    self.remove_current();
                    self.add(operands.join(" "), true);
                }
                0
            }
            Some('p') => {
                let mut status = 0;
                for operand in operands {
                    match self.expand(&operand) {
                        Ok(value) if writeln!(output, "{value}").is_ok() => {}
                        Ok(_) => return 1,
                        Err(event) => {
                            let _ = writeln!(
                                errors,
                                "wbash: history: {event}: history expansion failed"
                            );
                            status = 1;
                        }
                    }
                }
                status
            }
            Some(action) => {
                let path = operands.first().map_or_else(
                    || self.configured_path(),
                    |path| Some(windows_path(OsStr::new(path.as_ref()))),
                );
                let Some(path) = path else {
                    return 0;
                };
                let result = match action {
                    'a' => self.append_file(&path, None),
                    'n' => self.read_file(&path, true),
                    'r' => self.read_file(&path, false),
                    'w' => self.write_file(&path),
                    _ => unreachable!(),
                };
                if let Err(error) = result {
                    let _ = writeln!(errors, "wbash: history: {}: {error}", path.display());
                    return 1;
                }
                0
            }
            None if offset.is_some() => 0,
            None => {
                if self.entries.is_empty()
                    && let Some(path) = self.configured_path()
                    && path.is_file()
                {
                    let _ = self.read_file(&path, false);
                }
                self.limit();
                let count = match operands.as_slice() {
                    [] => self.entries.len(),
                    [count] => match count.parse::<i64>() {
                        Ok(0) => 0,
                        Ok(count) => usize::try_from(count.unsigned_abs()).unwrap_or(usize::MAX),
                        Err(_) => {
                            let _ = writeln!(
                                errors,
                                "wbash: history: {count}: numeric argument required"
                            );
                            return 1;
                        }
                    },
                    _ => {
                        let _ = writeln!(errors, "wbash: history: too many arguments");
                        return 1;
                    }
                };
                let start = self.entries.len().saturating_sub(count);
                for (index, entry) in self.entries.iter().enumerate().skip(start) {
                    if writeln!(
                        output,
                        "{:5}  {}",
                        self.display_base + index as i64 + 1,
                        entry.command
                    )
                    .is_err()
                    {
                        return 1;
                    }
                }
                0
            }
        }
    }

    pub fn expand(&self, source: &str) -> Result<String, String> {
        let mut result = String::new();
        let mut input = source;
        let mut quote = None;
        while !input.is_empty() {
            let character = input.chars().next().unwrap();
            let tail = &input[character.len_utf8()..];
            if character == '\\' && quote != Some('\'') && !tail.is_empty() {
                let escaped = tail.chars().next().unwrap();
                result.push(character);
                result.push(escaped);
                input = &tail[escaped.len_utf8()..];
                continue;
            }
            if matches!(character, '\'' | '"') {
                if quote == Some(character) {
                    quote = None;
                } else if quote.is_none() {
                    quote = Some(character);
                }
                result.push(character);
                input = tail;
                continue;
            }
            if character != '!'
                || quote == Some('\'')
                || tail.is_empty()
                || tail.starts_with([' ', '\t', '\n', '='])
            {
                result.push(character);
                input = tail;
                continue;
            }
            let (length, entry) = if tail.starts_with('!') {
                (1, self.entries.back())
            } else if let Some(query) = tail.strip_prefix('?') {
                let end = query.find('?').unwrap_or(query.len());
                let needle = &query[..end];
                (
                    1 + end + usize::from(end < query.len()),
                    self.entries
                        .iter()
                        .rev()
                        .find(|entry| entry.command.contains(needle)),
                )
            } else {
                let negative = tail.starts_with('-');
                let number = &tail[usize::from(negative)..];
                let digits = number.bytes().take_while(u8::is_ascii_digit).count();
                if digits != 0 {
                    let index = number[..digits].parse::<usize>().ok().and_then(|value| {
                        if negative {
                            (value != 0)
                                .then(|| self.entries.len().checked_sub(value))
                                .flatten()
                        } else {
                            value.checked_sub(self.event_base + 1)
                        }
                    });
                    (
                        usize::from(negative) + digits,
                        index.and_then(|index| self.entries.get(index)),
                    )
                } else {
                    let end = tail
                        .find([
                            ' ', '\t', '\n', ':', ';', '|', '&', '\'', '"', ')', '<', '>',
                        ])
                        .unwrap_or(tail.len());
                    let name = &tail[..end];
                    (
                        end,
                        self.entries
                            .iter()
                            .rev()
                            .find(|entry| !name.is_empty() && entry.command.starts_with(name)),
                    )
                }
            };
            let Some(entry) = entry else {
                return Err(format!("!{}", &tail[..length.min(tail.len())]));
            };
            result.push_str(&entry.command);
            input = &tail[length..];
        }
        Ok(result)
    }

    fn read_file(&mut self, path: &Path, unread: bool) -> io::Result<()> {
        let mut file = File::open(path)?;
        file.lock_shared()?;
        let contents = read_text(&mut file)?;
        let start = if unread {
            self.file_positions.get(path).copied().unwrap_or(0)
        } else {
            0
        };
        let mut lines = contents.lines();
        let count = lines.clone().count();
        if start <= count {
            for line in lines.by_ref().skip(start) {
                self.add(line.to_owned(), false);
            }
        }
        self.file_positions.insert(path.to_owned(), count);
        Ok(())
    }

    fn append_file(&mut self, path: &Path, limit: Option<usize>) -> io::Result<()> {
        if !self.entries.iter().any(|entry| entry.pending) {
            return Ok(());
        }
        let mut file = open_history(path)?;
        let contents = read_text(&mut file)?;
        let mut lines = String::new();
        if !contents.is_empty() && !contents.ends_with('\n') {
            lines.push('\n');
        }
        for entry in self.entries.iter().filter(|entry| entry.pending) {
            lines.push_str(&entry.command);
            lines.push('\n');
        }
        file.write_all(lines.as_bytes())?;

        let previous = contents.lines().count();
        let complete = contents + &lines;
        let count = complete.lines().count();
        if let Some(limit) = limit
            && count > limit
        {
            write_lines(&mut file, complete.lines().skip(count - limit))?;
        }
        if self.file_positions.get(path).copied().unwrap_or(0) == previous {
            self.file_positions.insert(
                path.to_owned(),
                limit.map_or(count, |limit| count.min(limit)),
            );
        }
        for entry in &mut self.entries {
            entry.pending = false;
        }
        Ok(())
    }

    fn write_file(&mut self, path: &Path) -> io::Result<()> {
        let mut file = open_history(path)?;
        write_lines(
            &mut file,
            self.entries.iter().map(|entry| entry.command.as_str()),
        )?;
        let lines = self
            .entries
            .iter()
            .map(|entry| entry.command.lines().count().max(1))
            .sum();
        self.file_positions.insert(path.to_owned(), lines);
        for entry in &mut self.entries {
            entry.pending = false;
        }
        Ok(())
    }

    fn configured_path(&self) -> Option<PathBuf> {
        self.path_override.clone().or_else(history_path)
    }
}

fn usage(errors: &mut dyn Write) -> i32 {
    let _ = writeln!(errors, "history: usage: {USAGE}");
    2
}

fn size_limit(name: &str, default: Option<usize>) -> Option<usize> {
    match env::var(name) {
        Ok(value) => value.parse().ok(),
        Err(_) => default,
    }
}

fn ignored(command: &str, duplicate: bool, patterns: Option<&str>) -> bool {
    let Some(patterns) = patterns else {
        return false;
    };
    let mut escaped = false;
    patterns
        .split(|character| {
            let separator = !escaped && character == ':';
            escaped = !escaped && character == '\\';
            separator
        })
        .any(|pattern| (pattern == "&" && duplicate) || matches_pattern(pattern, command))
}

fn history_path() -> Option<PathBuf> {
    match env::var_os("HISTFILE") {
        Some(path) => (!path.is_empty()).then(|| windows_path(&path)),
        None => home_directory().map(|home| PathBuf::from(home).join(".bash_history")),
    }
}

fn open_history(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    file.lock()?;
    Ok(file)
}

fn read_text(file: &mut File) -> io::Result<String> {
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn write_lines<'a>(file: &mut File, lines: impl Iterator<Item = &'a str>) -> io::Result<()> {
    let mut text = String::new();
    for line in lines {
        text.push_str(line);
        text.push('\n');
    }
    file.seek(SeekFrom::Start(0))?;
    file.write_all(text.as_bytes())?;
    file.set_len(text.len() as u64)
}
