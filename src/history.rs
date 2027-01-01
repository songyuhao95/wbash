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

const USAGE: &str =
    "history [-c] [-d offset] [n] or history -anrw [filename] or history -ps arg [arg...]";

const DEFAULT_SIZE: usize = 500;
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
    #[serde(skip)]
    hist_size_override: Option<usize>,
    #[serde(skip)]
    hist_file_size_override: Option<usize>,
    #[serde(default)]
    last_substitution: Option<(String, String)>,
    #[serde(skip)]
    skip_next_record: bool,
    #[serde(skip)]
    loaded_path: Option<PathBuf>,
}

pub(crate) struct HistoryExpansion {
    pub(crate) command: String,
    pub(crate) print_only: bool,
    pub(crate) expanded: bool,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    command: String,
    pending: bool,
}

impl History {
    pub(crate) fn next_number(&self) -> i64 {
        self.display_base + self.entries.len() as i64 + 1
    }

    pub fn set_path(&mut self, path: Option<&OsStr>) {
        let path = path.map(history_file_path);
        if self.path_override != path {
            self.loaded_path = None;
        }
        self.path_override = path;
    }

    pub fn set_filters(&mut self, control: Option<&OsStr>, ignore: Option<&OsStr>) {
        self.histcontrol_override = control.map(|value| value.to_string_lossy().into_owned());
        self.histignore_override = ignore.map(|value| value.to_string_lossy().into_owned());
    }

    pub fn set_limits(&mut self, history: Option<&OsStr>, file: Option<&OsStr>) {
        self.hist_size_override = history.and_then(|value| value.to_str()?.parse().ok());
        self.hist_file_size_override = file.and_then(|value| value.to_str()?.parse().ok());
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
            self.loaded_path = Some(path);
        }
        Ok(())
    }

    pub fn ensure_loaded(&mut self) -> io::Result<()> {
        let Some(path) = self.configured_path() else {
            self.loaded_path = None;
            return Ok(());
        };
        if self.loaded_path.as_ref() != Some(&path) {
            self.load()?;
        }
        Ok(())
    }

    pub fn save(&mut self, append: bool) -> io::Result<()> {
        if let Some(path) = self.configured_path() {
            let limit = self.limit_value(
                "HISTFILESIZE",
                self.limit_value("HISTSIZE", Some(DEFAULT_SIZE)),
            );
            if append {
                self.append_file(&path, limit)?;
            } else {
                self.limit();
                self.write_file_with_limit(&path, limit)?;
            }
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
        if !cmdhist && command.contains('\n') {
            for line in command.lines() {
                self.record(line);
            }
            return;
        }
        if lithist || !command.contains('\n') {
            self.record(command);
            return;
        }
        let mut normalized = String::new();
        let lines = command.lines().collect::<Vec<_>>();
        for (index, line) in lines.iter().enumerate() {
            if index
                .checked_sub(1)
                .and_then(|index| lines.get(index))
                .is_some()
            {
                let current = line.trim();
                let needs_separator =
                    matches!(current, "do" | "then" | "else" | "fi" | "done" | "esac");
                if needs_separator {
                    normalized.push(';');
                }
                normalized.push(' ');
            }
            normalized.push_str(line);
        }
        self.record(&normalized);
    }

    pub fn cancel_record_suppression(&mut self) {
        self.skip_next_record = false;
    }

    pub fn take_record_suppression(&mut self) -> bool {
        std::mem::take(&mut self.skip_next_record)
    }

    pub fn fc(
        &mut self,
        arguments: &[OsString],
        output: &mut dyn Write,
        errors: &mut dyn Write,
        location: Option<(&OsStr, usize)>,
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
            if argument.starts_with('-')
                && argument.len() > 1
                && argument[1..]
                    .chars()
                    .all(|character| character.is_ascii_digit())
            {
                operands.push(argument.into_owned());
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
                        write_diagnostic(errors, location, "fc", "-v: invalid option");
                        let _ = writeln!(
                            errors,
                            "fc: usage: fc [-e ename] [-lnr] [first] [last] or fc -s [pat=rep] [command]"
                        );
                        return (2, None);
                    }
                    _ => {
                        write_diagnostic(
                            errors,
                            location,
                            "fc",
                            &format!("-{flag}: invalid option"),
                        );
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
            let mut replacements = Vec::<(String, String)>::new();
            let mut specification = None;
            for operand in &operands {
                if let Some((pattern, replacement)) = operand.split_once('=') {
                    replacements.push((pattern.to_owned(), replacement.to_owned()));
                } else if specification.is_none() {
                    specification = Some(operand.as_str());
                } else {
                    let _ = writeln!(
                        errors,
                        "fc: usage: fc [-e ename] [-lnr] [first] [last] or fc -s [pat=rep] [command]"
                    );
                    return (2, None);
                }
            }
            if replacements.is_empty() && specification.is_none() {
                if let Some((pattern, replacement)) = self.last_substitution.clone() {
                    replacements.push((pattern, replacement));
                } else {
                    let _ = writeln!(
                        errors,
                        "fc: usage: fc [-e ename] [-lnr] [first] [last] or fc -s [pat=rep] [command]"
                    );
                    return (2, None);
                }
            }
            let Some(command) = self.resolve_command(specification) else {
                write_diagnostic(errors, location, "fc", "no command found");
                return (1, None);
            };
            let command = replacements
                .into_iter()
                .fold(command, |command, (pattern, replacement)| {
                    command.replace(&pattern, &replacement)
                });
            if let Some((pattern, replacement)) = operands
                .iter()
                .filter_map(|operand| operand.split_once('='))
                .next_back()
            {
                self.last_substitution = Some((pattern.to_owned(), replacement.to_owned()));
            }
            let _ = writeln!(output, "{command}");
            return (0, Some(command));
        }

        let (start, end) = self.resolve_range(&operands, listing);
        if start >= end || end > self.entries.len() {
            write_diagnostic(errors, location, "fc", "history specification out of range");
            return (1, None);
        }
        let mut selected = self
            .entries
            .iter()
            .enumerate()
            .skip(start)
            .take(end - start)
            .collect::<Vec<_>>();
        if reverse {
            selected.reverse();
        }
        if !listing && editor.is_none() {
            for (_, entry) in &selected {
                let _ = writeln!(output, "{}", entry.command);
            }
            let command = selected
                .iter()
                .map(|(_, entry)| entry.command.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            return (0, Some(command));
        }
        if editor.as_deref() == Some("cat") {
            let command = selected
                .iter()
                .map(|(_, entry)| entry.command.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let _ = writeln!(output, "{command}");
            let _ = writeln!(output, "{command}");
            return (0, Some(command));
        }
        for (index, entry) in selected {
            if numbers {
                let number = self.display_base + index as i64 + 1;
                let _ = writeln!(output, "{number}\t {}", entry.command);
            } else {
                let _ = writeln!(output, "\t {}", entry.command);
            }
        }
        (0, None)
    }

    fn resolve_command(&self, specification: Option<&str>) -> Option<String> {
        let index = match specification {
            Some(value) => self.resolve_index(value)?,
            None => self.entries.len().saturating_sub(1),
        };
        self.entries.get(index).map(|entry| entry.command.clone())
    }

    fn resolve_range(&self, operands: &[String], listing: bool) -> (usize, usize) {
        if operands.is_empty() {
            let start = if listing {
                self.entries.len().saturating_sub(16)
            } else {
                self.entries.len().saturating_sub(1)
            };
            return (start, self.entries.len());
        }
        let end = self.resolve_index(&operands[operands.len() - 1]);
        let Some(end) = end else {
            return (self.entries.len(), self.entries.len());
        };
        if operands.len() == 1 {
            return if listing {
                (end, self.entries.len())
            } else {
                (end, end.saturating_add(1))
            };
        }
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
        if let Some(maximum) = self.limit_value("HISTSIZE", Some(DEFAULT_SIZE)) {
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
        location: Option<(&OsStr, usize)>,
    ) -> i32 {
        let mut arguments = arguments.iter().map(|arg| arg.to_string_lossy()).peekable();
        let mut action = None;
        let mut offset = None;
        let mut clear = false;
        while let Some(option) = arguments.next_if(|arg| arg.starts_with('-') && *arg != "-") {
            if option == "--" {
                break;
            }
            for flag in option[1..].chars() {
                match flag {
                    'c' => {
                        clear = true;
                        self.display_base = 0;
                        self.event_base = 0;
                        self.entries.clear();
                        self.current = None;
                    }
                    'd' => {
                        let Some(value) = arguments.next() else {
                            history_diagnostic(errors, location, "-d: option requires an argument");
                            let _ = writeln!(errors, "history: usage: {USAGE}");
                            return 2;
                        };
                        offset = Some(value);
                    }
                    'a' | 'n' | 'r' | 'w' | 'p' | 's' => {
                        if action
                            .replace(flag)
                            .is_some_and(|previous| previous != flag)
                        {
                            history_diagnostic(
                                errors,
                                location,
                                "cannot use more than one of -anrw",
                            );
                            return 2;
                        }
                    }
                    _ => {
                        history_diagnostic(errors, location, &format!("-{flag}: invalid option"));
                        let _ = writeln!(errors, "history: usage: {USAGE}");
                        return 2;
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
                history_diagnostic(
                    errors,
                    location,
                    &format!("{offset}: history position out of range"),
                );
                return 1;
            }
        }

        let operands = arguments.collect::<Vec<_>>();
        if clear && action.is_none() && offset.is_none() && operands.is_empty() {
            self.skip_next_record = true;
            return 0;
        }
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
                            if let Some((file, line)) = location {
                                let file = crate::shell_text::to_native(file);
                                let _ = writeln!(
                                    errors,
                                    "{}: line {line}: history: {event}: history expansion failed",
                                    file.to_string_lossy()
                                );
                            } else {
                                let _ = writeln!(
                                    errors,
                                    "wbash: history: {event}: history expansion failed"
                                );
                            }
                            status = 1;
                        }
                    }
                }
                status
            }
            Some(action) => {
                let path = operands.first().map_or_else(
                    || self.configured_path(),
                    |path| Some(history_file_path(OsStr::new(path.as_ref()))),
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
                    [] => self.entries.len().min(
                        self.limit_value("HISTSIZE", Some(DEFAULT_SIZE))
                            .unwrap_or(DEFAULT_SIZE),
                    ),
                    [count] => match count.parse::<i64>() {
                        Ok(0) => 0,
                        Ok(count) => usize::try_from(count.unsigned_abs()).unwrap_or(usize::MAX),
                        Err(_) => {
                            history_diagnostic(
                                errors,
                                location,
                                &format!("{count}: numeric argument required"),
                            );
                            return 1;
                        }
                    },
                    _ => {
                        history_diagnostic(errors, location, "too many arguments");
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

    pub fn expand(&mut self, source: &str) -> Result<String, String> {
        self.expand_command(source)
            .map(|expansion| expansion.command)
    }

    pub(crate) fn expand_command(&mut self, source: &str) -> Result<HistoryExpansion, String> {
        self.expand_command_with_posix(source, false)
    }

    pub(crate) fn expand_command_with_posix(
        &mut self,
        source: &str,
        posix: bool,
    ) -> Result<HistoryExpansion, String> {
        if let Some(command) = quick_substitution(self, source) {
            return command.map(|command| HistoryExpansion {
                command,
                print_only: false,
                expanded: true,
            });
        }
        let mut result = String::new();
        let mut input = source;
        let mut quote = None;
        let mut command_substitution_depth = 0;
        let mut print_only = false;
        let mut expanded = false;
        while !input.is_empty() {
            let character = input.chars().next().unwrap();
            let tail = &input[character.len_utf8()..];
            if character == '$' && tail.starts_with('(') && quote != Some('\'') {
                command_substitution_depth += 1;
            } else if character == ')' && command_substitution_depth != 0 {
                command_substitution_depth -= 1;
            }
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
            if character == '#'
                && quote.is_none()
                && (result.is_empty() || result.chars().last().is_some_and(char::is_whitespace))
            {
                result.push_str(input);
                break;
            }
            if character != '!'
                || quote == Some('\'')
                || tail.is_empty()
                || tail.starts_with([' ', '\t', '\n', '=', '"', ')', ';', '|', '&', '<', '>'])
                || (quote != Some('"') && tail.starts_with('\''))
                || (command_substitution_depth != 0 && tail.starts_with('\''))
                || (posix && quote == Some('"'))
                || result.ends_with(['#', '['])
                || result.ends_with("${")
            {
                result.push(character);
                input = tail;
                continue;
            }
            let (length, entry, match_word) = self.resolve_event(tail);
            let Some(entry) = entry else {
                let error_length = if length == 0 && tail.starts_with('\'') {
                    1
                } else {
                    length.min(tail.len())
                };
                return Err(format!("!{}", &tail[..error_length]));
            };
            let command = entry.command.clone();
            let suffix = &tail[length..];
            let (replacement, suffix_length, only) = self
                .apply_history_suffix(&command, suffix, match_word)
                .map_err(|error| format!("!{}{}", &tail[..length], error))?;
            result.push_str(&replacement);
            print_only |= only;
            expanded = true;
            input = &tail[length + suffix_length..];
        }
        Ok(HistoryExpansion {
            command: result,
            print_only,
            expanded,
        })
    }

    fn resolve_event(&self, tail: &str) -> (usize, Option<&Entry>, Option<usize>) {
        if tail.starts_with('!') {
            return (1, self.entries.back(), None);
        }
        if let Some(query) = tail.strip_prefix('?') {
            let end = query.find('?').unwrap_or(query.len());
            let needle = &query[..end];
            let entry = self
                .entries
                .iter()
                .rev()
                .find(|entry| entry.command.contains(needle));
            let match_word = entry.and_then(|entry| {
                history_words(&entry.command)
                    .iter()
                    .rposition(|word| word.contains(needle))
            });
            return (1 + end + usize::from(end < query.len()), entry, match_word);
        }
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
            return (
                usize::from(negative) + digits,
                index.and_then(|index| self.entries.get(index)),
                None,
            );
        }
        if tail.starts_with([':', '$', '^', '*']) {
            return (0, self.entries.back(), None);
        }
        let end = tail
            .find([
                ' ', '\t', '\n', ':', ';', '|', '&', '\'', '"', ')', '<', '>',
            ])
            .unwrap_or(tail.len());
        let name = &tail[..end];
        if let Some((prefix, suffix)) = name.rsplit_once('-')
            && suffix.chars().all(|character| character.is_ascii_digit())
            && !prefix.is_empty()
            && self
                .entries
                .iter()
                .rev()
                .any(|entry| entry.command.starts_with(prefix))
        {
            return (
                prefix.len(),
                self.entries
                    .iter()
                    .rev()
                    .find(|entry| entry.command.starts_with(prefix)),
                None,
            );
        }
        let wildcard = name.strip_suffix('*');
        if let Some(prefix) = wildcard
            && !prefix.is_empty()
            && let Some(entry) = self
                .entries
                .iter()
                .rev()
                .find(|entry| entry.command.starts_with(prefix))
        {
            return (prefix.len(), Some(entry), None);
        }
        (
            end,
            self.entries.iter().rev().find(|entry| {
                wildcard.map_or_else(
                    || !name.is_empty() && entry.command.starts_with(name),
                    |prefix| !prefix.is_empty() && entry.command.starts_with(prefix),
                )
            }),
            None,
        )
    }

    fn apply_history_suffix(
        &mut self,
        command: &str,
        suffix: &str,
        match_word: Option<usize>,
    ) -> Result<(String, usize, bool), String> {
        if !suffix.starts_with(':') {
            if suffix.starts_with(['^', '$', '*'])
                || suffix.starts_with("-$")
                || suffix.as_bytes().get(1).is_some_and(u8::is_ascii_digit)
            {
                let (designator, length) = parse_word_designator(suffix, match_word)?;
                let selected = select_history_words(command, &designator, match_word);
                return Ok((selected.join(" "), length, false));
            }
            return Ok((command.to_owned(), 0, false));
        }
        let mut current = command.to_owned();
        let mut position = 0;
        let mut print_only = false;
        while suffix[position..].starts_with(':') {
            position += 1;
            let rest = &suffix[position..];
            if rest.starts_with("gs") || rest.starts_with('s') {
                let global = rest.starts_with("gs");
                let start = if global { 2 } else { 1 };
                let Some(delimiter) = rest[start..].chars().next() else {
                    return Err(format!(":{}", &suffix[0..position.min(suffix.len())]));
                };
                let delimiter_start = position + start + delimiter.len_utf8();
                let Some((old_end, new_end)) =
                    substitution_ends(suffix, delimiter_start, delimiter)
                else {
                    return Err(suffix[..suffix.len()].to_owned());
                };
                let old = &suffix[delimiter_start..old_end];
                let new = &suffix[old_end + delimiter.len_utf8()..new_end];
                current = if global {
                    current.replace(old, &new.replace('&', old))
                } else {
                    current.replacen(old, &new.replace('&', old), 1)
                };
                self.last_substitution = Some((old.to_owned(), new.to_owned()));
                position = new_end + delimiter.len_utf8();
                continue;
            }
            if rest.starts_with("g&") {
                if let Some((old, new)) = self.last_substitution.clone() {
                    current = current.replace(&old, &new.replace('&', &old));
                    position += 2;
                    continue;
                }
                return Err(":g&".to_owned());
            }
            let Some(character) = rest.chars().next() else {
                break;
            };
            if character == 'p' {
                print_only = true;
                position += 1;
                continue;
            }
            if matches!(character, 'h' | 't' | 'r' | 'e' | 'q' | 'x') {
                current = apply_word_modifier(current, character);
                position += 1;
                continue;
            }
            if matches!(character, '^' | '$' | '*' | '-' | '%' | '0'..='9') {
                let (designator, length) = parse_word_designator(rest, match_word)?;
                let selected = select_history_words(&current, &designator, match_word);
                if selected.is_empty() && designator != "0" {
                    current.clear();
                } else {
                    current = selected.join(" ");
                }
                position += length;
                continue;
            }
            return Err(format!(":{character}"));
        }
        Ok((current, position, print_only))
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
        self.write_file_with_limit(path, None)
    }

    fn write_file_with_limit(&mut self, path: &Path, limit: Option<usize>) -> io::Result<()> {
        let mut file = open_history(path)?;
        let start = limit.map_or(0, |limit| self.entries.len().saturating_sub(limit));
        write_lines(
            &mut file,
            self.entries
                .iter()
                .skip(start)
                .map(|entry| entry.command.as_str()),
        )?;
        let lines = self
            .entries
            .iter()
            .skip(start)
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

    fn limit_value(&self, name: &str, default: Option<usize>) -> Option<usize> {
        let override_value = match name {
            "HISTSIZE" => self.hist_size_override,
            "HISTFILESIZE" => self.hist_file_size_override,
            _ => None,
        };
        override_value.or_else(|| size_limit(name, default))
    }
}

fn quick_substitution(history: &History, source: &str) -> Option<Result<String, String>> {
    if !source.starts_with('^') {
        return None;
    }
    let content_end = source.trim_end_matches(['\r', '\n']).len();
    let old_end = source[1..content_end].find('^').map(|index| index + 1)?;
    let new_end = source[old_end + 1..content_end]
        .find('^')
        .map(|index| old_end + 1 + index)
        .unwrap_or(content_end);
    let Some(entry) = history.entries.back() else {
        return Some(Err(source[..new_end + 1].to_owned()));
    };
    let old = &source[1..old_end];
    let new = &source[old_end + 1..new_end];
    let tail = if new_end < content_end {
        &source[new_end + 1..]
    } else {
        &source[content_end..]
    };
    Some(Ok(entry.command.replacen(old, new, 1) + tail))
}

fn substitution_ends(source: &str, start: usize, delimiter: char) -> Option<(usize, usize)> {
    let find = |from| {
        let mut escaped = false;
        for (offset, character) in source[from..].char_indices() {
            if escaped {
                escaped = false;
                continue;
            }
            if character == '\\' {
                escaped = true;
            } else if character == delimiter {
                return Some(from + offset);
            }
        }
        None
    };
    let old_end = find(start)?;
    let new_start = old_end + delimiter.len_utf8();
    let new_end = find(new_start)?;
    Some((old_end, new_end))
}

fn parse_word_designator(
    source: &str,
    match_word: Option<usize>,
) -> Result<(String, usize), String> {
    let Some(first) = source.chars().next() else {
        return Err(":".to_owned());
    };
    if matches!(first, '^' | '$' | '*' | '%') {
        return Ok((first.to_string(), first.len_utf8()));
    }
    if first == '-' {
        if source[1..].starts_with('$') {
            return Ok(("-$".to_owned(), 2));
        }
        let digits = source[1..].bytes().take_while(u8::is_ascii_digit).count();
        if digits != 0 {
            return Ok((source[..digits + 1].to_owned(), digits + 1));
        }
        return Ok(("-".to_owned(), 1));
    }
    if !first.is_ascii_digit() {
        return Err(format!(":{first}"));
    }
    let digits = source.bytes().take_while(u8::is_ascii_digit).count();
    let mut length = digits;
    if source[digits..].starts_with('*') {
        length += 1;
    } else if source[digits..].starts_with('-') {
        length += 1;
        if source[length..].starts_with('$') || source[length..].starts_with('*') {
            length += 1;
        } else {
            length += source[length..]
                .bytes()
                .take_while(u8::is_ascii_digit)
                .count();
        }
    }
    let designator = &source[..length];
    if designator == "%" && match_word.is_none() {
        return Err(":%".to_owned());
    }
    Ok((designator.to_owned(), length))
}

fn select_history_words(command: &str, designator: &str, match_word: Option<usize>) -> Vec<String> {
    let words = history_words(command);
    if words.is_empty() {
        return Vec::new();
    }
    let last = words.len() - 1;
    let range = match designator {
        "0" => 0..=0,
        "^" => 1..=1,
        "$" => last..=last,
        "*" | "1-" | "1-$" | "1*" => 1..=last,
        "-" | "-$" => 0..=last,
        "%" => match_word.unwrap_or(last)..=match_word.unwrap_or(last),
        value if value.ends_with('*') => value[..value.len() - 1]
            .parse::<usize>()
            .ok()
            .map(|start| start..=last)
            .unwrap_or(0..=0),
        value if value.contains('-') => {
            let (start, end) = value.split_once('-').unwrap_or((value, ""));
            let start = start.parse::<usize>().unwrap_or(0);
            let end = if end.is_empty() {
                last.saturating_sub(1)
            } else if end == "$" {
                last
            } else {
                end.parse::<usize>().unwrap_or(last)
            };
            start..=end
        }
        value => value
            .parse::<usize>()
            .ok()
            .map(|index| index..=index)
            .unwrap_or(0..=0),
    };
    range
        .filter_map(|index| words.get(index).cloned())
        .collect()
}

fn history_words(command: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    let mut escaped = false;
    for character in command.chars() {
        if escaped {
            current.push(character);
            escaped = false;
            continue;
        }
        if character == '\\' && quote != Some('\'') {
            current.push(character);
            escaped = true;
            continue;
        }
        if matches!(character, '\'' | '"') {
            if quote == Some(character) {
                quote = None;
            } else if quote.is_none() {
                quote = Some(character);
            }
            current.push(character);
            continue;
        }
        if quote.is_none() {
            if character.is_whitespace() {
                if !current.is_empty() {
                    words.push(current.clone());
                    current.clear();
                }
                continue;
            }
            let descriptor = !current.is_empty()
                && current.bytes().all(|byte| byte.is_ascii_digit())
                && matches!(character, '<' | '>');
            let duplicate = current.ends_with(['<', '>']) && matches!(character, '<' | '>');
            let redirect_stderr = current.ends_with(['<', '>']) && character == '&';
            let redirect_target = current.ends_with(">&") && character.is_ascii_digit();
            if descriptor || duplicate || redirect_stderr || redirect_target {
                current.push(character);
                continue;
            }
            if current.ends_with(['<', '>']) || current.ends_with(">&") {
                words.push(current.clone());
                current.clear();
            }
        }
        current.push(character);
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

fn apply_word_modifier(value: String, modifier: char) -> String {
    match modifier {
        'q' => shell_quote(&strip_matching_quotes(&value)),
        'x' => history_words(&value)
            .into_iter()
            .map(|word| shell_quote(&strip_matching_quotes(&word)))
            .collect::<Vec<_>>()
            .join(" "),
        'h' | 't' | 'r' | 'e' => history_words(&value)
            .into_iter()
            .map(|word| path_modifier(&strip_matching_quotes(&word), modifier))
            .collect::<Vec<_>>()
            .join(" "),
        _ => value,
    }
}

fn path_modifier(value: &str, modifier: char) -> String {
    let separator = value.rfind(['/', '\\']);
    match modifier {
        'h' => separator.map_or_else(String::new, |index| value[..index].to_owned()),
        't' => separator.map_or_else(|| value.to_owned(), |index| value[index + 1..].to_owned()),
        'r' => {
            let start = separator.map_or(0, |index| index + 1);
            value[..start + value[start..].rfind('.').unwrap_or(value[start..].len())].to_owned()
        }
        'e' => {
            let start = separator.map_or(0, |index| index + 1);
            value[start + value[start..].rfind('.').unwrap_or(value[start..].len())..].to_owned()
        }
        _ => value.to_owned(),
    }
}

fn strip_matching_quotes(value: &str) -> String {
    if value.len() >= 2
        && ((value.starts_with('\'') && value.ends_with('\''))
            || (value.starts_with('"') && value.ends_with('"')))
    {
        value[1..value.len() - 1].to_owned()
    } else {
        value.to_owned()
    }
}

fn shell_quote(value: &str) -> String {
    if value.is_empty() {
        return "''".to_owned();
    }
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn history_diagnostic(errors: &mut dyn Write, location: Option<(&OsStr, usize)>, message: &str) {
    if let Some((file, line)) = location {
        let file = crate::shell_text::to_native(file);
        let _ = writeln!(
            errors,
            "{}: line {line}: history: {message}",
            file.to_string_lossy()
        );
    } else {
        let _ = writeln!(errors, "wbash: history: {message}");
    }
}

fn write_diagnostic(
    errors: &mut dyn Write,
    location: Option<(&OsStr, usize)>,
    command: &str,
    message: &str,
) {
    if let Some((file, line)) = location {
        let file = crate::shell_text::to_native(file);
        let _ = writeln!(
            errors,
            "{}: line {line}: {command}: {message}",
            file.to_string_lossy()
        );
    } else {
        let _ = writeln!(errors, "wbash: {command}: {message}");
    }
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
        Some(path) => (!path.is_empty()).then(|| history_file_path(&path)),
        None => home_directory().map(|home| PathBuf::from(home).join(".bash_history")),
    }
}

fn history_file_path(value: &OsStr) -> PathBuf {
    #[cfg(windows)]
    if value == OsStr::new("/dev/null") {
        return PathBuf::from("NUL");
    }
    windows_path(value)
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

#[cfg(test)]
mod tests {
    use super::History;
    use std::ffi::OsStr;

    fn entries(history: &History) -> Vec<String> {
        history
            .entries
            .iter()
            .map(|entry| entry.command.clone())
            .collect()
    }

    fn history() -> History {
        let mut history = History::default();
        history.set_filters(Some(OsStr::new("")), Some(OsStr::new("")));
        history
    }

    #[test]
    fn cmdhist_disabled_records_each_input_line() {
        let mut history = history();
        history.record_script_command("if true; then\nprintf split\nfi", false, false);

        assert_eq!(
            entries(&history),
            ["if true; then", "printf split", "fi"]
                .into_iter()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn cmdhist_and_lithist_keep_the_expected_entry_shape() {
        let command = "if true; then\nprintf value\nfi";

        let mut compact = history();
        compact.record_script_command(command, true, false);
        assert_eq!(
            entries(&compact),
            ["if true; then printf value; fi"]
                .into_iter()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        );

        let mut literal = history();
        literal.record_script_command(command, true, true);
        assert_eq!(
            entries(&literal),
            [command].into_iter().map(str::to_owned).collect::<Vec<_>>()
        );
    }
}
