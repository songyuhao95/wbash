use std::collections::VecDeque;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};

use fancy_regex::Regex;
use regex_automata::nfa::thompson::{self, WhichCaptures, pikevm};
use regex_automata::{Anchored, Input as RegexInput, MatchKind, util::syntax};

use crate::files::windows_path;
use crate::regex_tools::{bre_to_ere, byte_pattern_builder};
use crate::search::{NamePattern, is_reparse_point};

type Decoder = for<'input> fn(&'input mut dyn Read) -> io::Result<Box<dyn Read + 'input>>;

pub(crate) enum Input<'stream> {
    Stream(&'stream mut dyn Read),
    File(&'stream mut File),
}

impl Read for Input<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::File(input) => input.read(buffer),
            Self::Stream(input) => input.read(buffer),
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
enum BinaryMode {
    #[default]
    Binary,
    Text,
    WithoutMatch,
}

struct BinaryInput<'source> {
    source: &'source mut dyn Read,
    mode: BinaryMode,
    detected: bool,
}

impl Read for BinaryInput<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let length = self.source.read(buffer)?;
        let data = &mut buffer[..length];
        if self.mode != BinaryMode::Text && !self.detected {
            self.detected = data.contains(&0);
        }
        if self.detected {
            if self.mode == BinaryMode::WithoutMatch {
                return Ok(0);
            }
            for byte in data {
                if *byte == 0 {
                    *byte = b'\n';
                }
            }
        }
        Ok(length)
    }
}

pub(crate) fn handles(program: &str) -> bool {
    matches!(program, "grep" | "egrep" | "fgrep")
}

pub fn grep_input(
    program: &str,
    arguments: &[OsString],
    mut input: Input<'_>,
    output: &mut dyn Write,
    errors: &mut dyn Write,
    decode: Option<Decoder>,
) -> i32 {
    let diagnostic = if decode.is_some() { program } else { "grep" };
    let (options, expressions, operands) =
        match Options::parse(arguments, &mut input, program, decode.is_some()) {
            Ok(config) => config,
            Err(error) => {
                let _ = writeln!(errors, "{diagnostic}: {error}");
                return 2;
            }
        };
    if options.max_count == Some(0) {
        return 1;
    }
    let mut search = Search {
        program: diagnostic,
        options,
        expressions,
        decode,
        output,
        errors,
        many_operands: operands.len() > 1,
        matched: false,
        failed: false,
        printed_records: false,
        ancestors: Vec::new(),
    };
    let result = if operands.is_empty() && search.options.directories.recursive() {
        search.visit(Path::new("."), ".", true, true)
    } else {
        search.operands(&operands, &mut input)
    };
    if result.is_err() || (search.options.quiet && search.matched) {
        0
    } else if search.failed {
        2
    } else {
        i32::from(!search.matched)
    }
}

struct Search<'streams> {
    program: &'streams str,
    options: Options,
    expressions: Vec<Expression>,
    decode: Option<Decoder>,
    output: &'streams mut dyn Write,
    errors: &'streams mut dyn Write,
    many_operands: bool,
    matched: bool,
    failed: bool,
    printed_records: bool,
    ancestors: Vec<PathBuf>,
}

impl Search<'_> {
    fn operands(&mut self, operands: &[OsString], input: &mut Input<'_>) -> io::Result<()> {
        if operands.is_empty() {
            let result = self.scan_stdin(input, false);
            return self.record(result, "(standard input)");
        }
        for operand in operands {
            if operand == "-" {
                let result = self.scan_stdin(input, self.many_operands);
                self.record(result, "-")?;
            } else {
                self.visit(
                    &windows_path(operand),
                    &operand.to_string_lossy(),
                    true,
                    false,
                )?;
            }
            if self.options.quiet && self.matched {
                break;
            }
        }
        Ok(())
    }

    fn scan_stdin(&mut self, input: &mut Input<'_>, show_filename: bool) -> io::Result<()> {
        let position = match input {
            Input::File(file) if self.options.max_count.is_some() => file.stream_position().ok(),
            _ => None,
        };
        let end = self.scan(input, None, show_filename)?;
        if let Some(position) = position
            && let Some(end) = end
            && let Input::File(file) = input
        {
            file.seek(SeekFrom::Start(position + end))?;
        }
        Ok(())
    }

    fn visit(
        &mut self,
        path: &Path,
        label: &str,
        command_line: bool,
        implicit_root: bool,
    ) -> io::Result<()> {
        let result = self.scan_path(path, label, command_line, implicit_root);
        self.record(result, label)
    }

    fn scan_path(
        &mut self,
        path: &Path,
        label: &str,
        command_line: bool,
        implicit_root: bool,
    ) -> io::Result<()> {
        let metadata = if command_line || self.options.directories == Directories::Follow {
            fs::metadata(path)?
        } else {
            let metadata = fs::symlink_metadata(path)?;
            if is_reparse_point(&metadata) {
                return Ok(());
            }
            metadata
        };
        if metadata.is_dir() {
            return match self.options.directories {
                Directories::Read => Err(io::Error::other("Is a directory")),
                Directories::Skip => Ok(()),
                Directories::Recurse | Directories::Follow => {
                    if self.options.excluded_directory(label, command_line) {
                        Ok(())
                    } else {
                        self.scan_directory(path, label, implicit_root)
                    }
                }
            };
        }
        if (command_line || metadata.is_file()) && self.options.included_file(label, command_line) {
            let mut file = File::open(path)?;
            self.scan(&mut file, Some(label), self.many_operands || !command_line)?;
        }
        Ok(())
    }

    fn scan_directory(&mut self, path: &Path, label: &str, implicit_root: bool) -> io::Result<()> {
        let follow = self.options.directories == Directories::Follow;
        if follow {
            let canonical = path.canonicalize()?;
            if self.ancestors.contains(&canonical) {
                if !self.options.suppress_errors {
                    let _ = writeln!(
                        self.errors,
                        "{}: warning: {label}: recursive directory loop",
                        self.program
                    );
                }
                return Ok(());
            }
            self.ancestors.push(canonical);
        }
        let result = self.scan_entries(path, label, implicit_root);
        if follow {
            self.ancestors.pop();
        }
        result
    }

    fn scan_entries(&mut self, path: &Path, label: &str, implicit_root: bool) -> io::Result<()> {
        let prefix = if implicit_root {
            String::new()
        } else if cfg!(windows)
            && matches!(label.as_bytes(), [letter, b':'] if letter.is_ascii_alphabetic())
        {
            label.to_owned()
        } else {
            format!(
                "{}{}",
                label.trim_end_matches(std::path::is_separator),
                std::path::MAIN_SEPARATOR
            )
        };
        for entry in fs::read_dir(path)? {
            match entry {
                Ok(entry) => {
                    let shown = format!("{prefix}{}", entry.file_name().to_string_lossy());
                    self.visit(&entry.path(), &shown, false, false)?;
                }
                Err(error) => self.record(Err(error), label)?,
            }
            if self.options.quiet && self.matched {
                break;
            }
        }
        Ok(())
    }

    fn scan(
        &mut self,
        source: &mut dyn Read,
        label: Option<&str>,
        show_filename: bool,
    ) -> io::Result<Option<u64>> {
        let mut decoded;
        let source = if let Some(decode) = self.decode {
            decoded = decode(source)?;
            decoded.as_mut()
        } else {
            source
        };
        let options = &self.options;
        let mut reader = BufReader::with_capacity(
            32 * 1024,
            BinaryInput {
                source,
                mode: if options.null_data {
                    BinaryMode::Text
                } else {
                    options.binary_mode
                },
                detected: false,
            },
        );
        let stdin_label = options.label.as_deref().unwrap_or("(standard input)");
        let label = label.unwrap_or(stdin_label);
        let print_prefix = options.filename.unwrap_or(show_filename);
        let print_lines = options.print_records();
        let compressed = self.decode.is_some();
        let mut printed_source = false;
        let mut records = RecordOutput {
            options,
            writer: self.output,
            label: print_prefix.then_some(label),
            printed: if compressed {
                &mut printed_source
            } else {
                &mut self.printed_records
            },
            last_number: None,
            compressed,
        };
        let mut before: VecDeque<(u64, u64, Vec<u8>)> = VecDeque::new();
        let mut after = 0;
        let terminator = options.record_separator();
        let mut line = Vec::new();
        let mut fragments = Vec::new();
        let mut number = 0u64;
        let mut selected = 0u64;
        let mut offset = 0u64;
        let mut selected_end = None;
        let limit = options.max_count.unwrap_or(u64::MAX);
        while selected < limit || after > 0 {
            line.clear();
            let length = reader.read_until(terminator, &mut line)?;
            let binary = reader.get_ref().detected;
            if binary && options.binary_mode == BinaryMode::WithoutMatch {
                selected = 0;
                selected_end = None;
                break;
            }
            if length == 0 {
                break;
            }
            if binary {
                if selected >= limit {
                    break;
                }
                after = 0;
                before.clear();
            }
            number += 1;
            let start = offset;
            offset += length as u64;
            let content = line.strip_suffix(&[terminator]).unwrap_or(&line);
            if selected < limit && is_match(&self.expressions, content)? != options.invert {
                selected += 1;
                selected_end = Some(offset);
                if options.quiet || options.list.is_some() {
                    break;
                }
                if print_lines && binary {
                    if compressed && print_prefix {
                        write!(records.writer, "{label}:")?;
                    }
                    let binary_label = if compressed { stdin_label } else { label };
                    writeln!(records.writer, "Binary file {binary_label} matches")?;
                    break;
                }
                if print_lines && options.only_matching {
                    if !options.invert {
                        records.write_fragments(
                            number,
                            start,
                            content,
                            &mut self.expressions,
                            &mut fragments,
                        )?;
                    }
                } else if print_lines {
                    while let Some((number, start, data)) = before.pop_front() {
                        records.write(number, start, &data, false)?;
                    }
                    records.write(number, start, &line, true)?;
                    after = options.after;
                }
            } else if after > 0 {
                records.write(number, start, &line, false)?;
                after -= 1;
            } else if print_lines && !binary && options.before > 0 && selected < limit {
                let recycled = if before.len() == options.before {
                    before
                        .pop_front()
                        .map_or_else(Vec::new, |(_, _, data)| data)
                } else {
                    Vec::new()
                };
                before.push_back((number, start, std::mem::replace(&mut line, recycled)));
            }
        }
        self.matched |= selected != 0;
        if !options.quiet {
            if let Some(want_match) = options.list {
                if want_match == (selected != 0) {
                    options.write_label(label, b"\n", self.output)?;
                }
            } else if options.count {
                if print_prefix {
                    options.write_label(label, b":", self.output)?;
                }
                writeln!(self.output, "{selected}")?;
            }
        }
        Ok(options.max_count.and(selected_end))
    }

    fn record(&mut self, result: io::Result<()>, label: &str) -> io::Result<()> {
        match result {
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => return Err(error),
            Err(error) => {
                self.failed = true;
                if !self.options.suppress_errors {
                    let _ = writeln!(self.errors, "{}: {label}: {error}", self.program);
                }
            }
            Ok(()) => {}
        }
        Ok(())
    }
}

fn is_match(expressions: &[Expression], content: &[u8]) -> io::Result<bool> {
    for expression in expressions {
        if expression
            .regex
            .is_match(content)
            .map_err(io::Error::other)?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

struct Expression {
    regex: Regex,
    longest: Option<(pikevm::PikeVM, pikevm::Cache)>,
}

impl Expression {
    fn next_fragment(
        &mut self,
        content: &[u8],
        mut position: usize,
    ) -> io::Result<Option<Range<usize>>> {
        while position < content.len() {
            let Some(found) = self
                .regex
                .find_from_pos(content, position)
                .map_err(io::Error::other)?
            else {
                break;
            };
            let start = found.start();
            let mut end = found.end();
            if end < content.len()
                && let Some((matcher, cache)) = &mut self.longest
            {
                let input = RegexInput::new(content)
                    .range(start..)
                    .anchored(Anchored::Yes);
                let mut slots = [None; 2];
                if matcher.search_slots(cache, &input, &mut slots).is_some()
                    && let Some(longest_end) = slots[1]
                {
                    end = end.max(longest_end.get());
                }
            }
            if start < end {
                return Ok(Some(start..end));
            }
            position = end + 1;
        }
        Ok(None)
    }
}

struct RecordOutput<'streams> {
    options: &'streams Options,
    writer: &'streams mut dyn Write,
    label: Option<&'streams str>,
    printed: &'streams mut bool,
    last_number: Option<u64>,
    compressed: bool,
}

impl RecordOutput<'_> {
    fn write_fragments(
        &mut self,
        number: u64,
        offset: u64,
        content: &[u8],
        expressions: &mut [Expression],
        candidates: &mut Vec<Option<Range<usize>>>,
    ) -> io::Result<()> {
        candidates.clear();
        for expression in &mut *expressions {
            candidates.push(expression.next_fragment(content, 0)?);
        }
        while let Some(found) = candidates
            .iter()
            .flatten()
            .min_by_key(|found| (found.start, std::cmp::Reverse(found.end)))
            .cloned()
        {
            self.write(
                number,
                offset + found.start as u64,
                &content[found.start..found.end],
                true,
            )?;
            for (candidate, expression) in candidates.iter_mut().zip(&mut *expressions) {
                if candidate
                    .as_ref()
                    .is_some_and(|next| next.start < found.end)
                {
                    *candidate = expression.next_fragment(content, found.end)?;
                }
            }
        }
        Ok(())
    }

    fn write(&mut self, number: u64, offset: u64, record: &[u8], matched: bool) -> io::Result<()> {
        if self.options.context
            && *self.printed
            && self.last_number != Some(number - 1)
            && let Some(separator) = &self.options.group_separator
        {
            if let Some(label) = self.label.filter(|_| self.compressed) {
                for line in separator.split('\n') {
                    writeln!(self.writer, "{label}:{line}")?;
                }
            } else {
                writeln!(self.writer, "{separator}")?;
            }
        }
        self.last_number = Some(number);
        *self.printed = true;
        let delimiter = if matched { ':' } else { '-' };
        if let Some(label) = self.label {
            let delimiter = if self.compressed {
                b':'
            } else {
                delimiter as u8
            };
            self.options.write_label(label, &[delimiter], self.writer)?;
        }
        if self.options.line_numbers {
            write!(self.writer, "{number}{delimiter}")?;
        }
        if self.options.byte_offset {
            write!(self.writer, "{offset}{delimiter}")?;
        }
        self.writer.write_all(record)?;
        let terminator = [self.options.record_separator()];
        if !record.ends_with(&terminator) {
            self.writer.write_all(&terminator)?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Matcher {
    Basic,
    Extended,
    Fixed,
}

impl Matcher {
    fn compile(self, bytes: &[u8], options: &Options) -> Result<Expression, String> {
        let pattern = match (self, std::str::from_utf8(bytes)) {
            (Self::Basic, Ok(text)) => bre_to_ere(text),
            (Self::Basic, Err(_)) => bre_to_ere(&escape_pattern_bytes(bytes, false)),
            (Self::Extended, Ok(text)) => text.to_owned(),
            (Self::Extended, Err(_)) => escape_pattern_bytes(bytes, false),
            (Self::Fixed, Ok(text)) => fancy_regex::escape(text).into_owned(),
            (Self::Fixed, Err(_)) => escape_pattern_bytes(bytes, true),
        };
        let needs_longest = options.only_matching
            && options.print_records()
            && !options.invert
            && !options.whole_line
            && self != Self::Fixed;
        let longest = if needs_longest {
            compile_longest(&pattern, options)
        } else {
            None
        };
        let pattern = if options.whole_line {
            format!(r"\A(?:{pattern})\z")
        } else if options.whole_word {
            format!(r"(?<!\w)(?:{pattern})(?!\w)")
        } else {
            pattern
        };
        let regex = byte_pattern_builder(&pattern, options.insensitive, options.null_data)
            .leftmost_longest(needs_longest && longest.is_none())
            .build()
            .map_err(|error| format!("invalid regular expression: {error}"))?;
        Ok(Expression { regex, longest })
    }
}

fn compile_longest(pattern: &str, options: &Options) -> Option<(pikevm::PikeVM, pikevm::Cache)> {
    let pattern = if options.whole_word {
        std::borrow::Cow::Owned(format!(r"\b{{start-half}}(?:{pattern})\b{{end-half}}"))
    } else {
        std::borrow::Cow::Borrowed(pattern)
    };
    let matcher = pikevm::PikeVM::builder()
        .configure(pikevm::PikeVM::config().match_kind(MatchKind::All))
        .syntax(
            syntax::Config::new()
                .unicode(false)
                .utf8(false)
                .case_insensitive(options.insensitive)
                .dot_matches_new_line(options.null_data),
        )
        .thompson(
            thompson::Config::new()
                .utf8(false)
                .which_captures(WhichCaptures::Implicit),
        )
        .build(&pattern)
        .ok()?;
    let cache = matcher.create_cache();
    Some((matcher, cache))
}

enum PatternSource<'name> {
    Argument(&'name str),
    File(&'name str),
}

impl PatternSource<'_> {
    fn compile(
        self,
        matcher: Matcher,
        options: &Options,
        input: &mut dyn Read,
        expressions: &mut Vec<Expression>,
    ) -> Result<(), String> {
        let data;
        let bytes = match self {
            Self::Argument(pattern) => pattern.as_bytes(),
            Self::File(path) => {
                data = if path == "-" {
                    let mut bytes = Vec::new();
                    input.read_to_end(&mut bytes).map(|_| bytes)
                } else {
                    fs::read(windows_path(path.as_ref()))
                }
                .map_err(|error| format!("{path}: {error}"))?;
                if data.is_empty() {
                    return Ok(());
                }
                data.strip_suffix(b"\n").unwrap_or(&data)
            }
        };
        for pattern in bytes.split(|&byte| byte == b'\n') {
            expressions.push(matcher.compile(pattern, options)?);
        }
        Ok(())
    }
}

fn escape_pattern_bytes(bytes: &[u8], literal: bool) -> String {
    let mut pattern = String::with_capacity(bytes.len());
    let mut bytes = bytes.iter().copied();
    while let Some(mut byte) = bytes.next() {
        if !literal
            && byte == b'\\'
            && let Some(escaped) = bytes.next()
        {
            if escaped.is_ascii() {
                pattern.push('\\');
            }
            byte = escaped;
        }
        if literal || !byte.is_ascii() {
            let _ = write!(pattern, "\\x{byte:02x}");
        } else {
            pattern.push(char::from(byte));
        }
    }
    pattern
}

#[derive(Default, PartialEq)]
enum Directories {
    #[default]
    Read,
    Skip,
    Recurse,
    Follow,
}

impl Directories {
    fn recursive(&self) -> bool {
        matches!(self, Self::Recurse | Self::Follow)
    }

    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "read" => Ok(Self::Read),
            "skip" => Ok(Self::Skip),
            "recurse" => Ok(Self::Recurse),
            _ => Err(format!("invalid directory action '{value}'")),
        }
    }
}

#[derive(Default)]
struct Options {
    insensitive: bool,
    invert: bool,
    whole_word: bool,
    whole_line: bool,
    line_numbers: bool,
    byte_offset: bool,
    only_matching: bool,
    binary_mode: BinaryMode,
    count: bool,
    list: Option<bool>,
    quiet: bool,
    filename: Option<bool>,
    label: Option<String>,
    null: bool,
    null_data: bool,
    suppress_errors: bool,
    before: usize,
    after: usize,
    context: bool,
    group_separator: Option<String>,
    max_count: Option<u64>,
    directories: Directories,
    file_filters: Vec<(bool, NamePattern)>,
    directory_filters: Vec<NamePattern>,
}

impl Options {
    fn parse(
        arguments: &[OsString],
        input: &mut dyn Read,
        program: &str,
        compressed: bool,
    ) -> Result<(Self, Vec<Expression>, Vec<OsString>), String> {
        let mut options = Self {
            group_separator: Some("--".into()),
            ..Self::default()
        };
        let mut matcher = match program {
            "egrep" => Some(Matcher::Extended),
            "fgrep" => Some(Matcher::Fixed),
            _ => None,
        };
        let mut before = None;
        let mut after = None;
        let mut context = None;
        let mut patterns = Vec::new();
        let mut operands = Vec::new();
        let mut parsing_options = true;
        let mut arguments = arguments.iter();
        while let Some(argument) = arguments.next() {
            if !parsing_options || argument == "-" || !argument.as_encoded_bytes().starts_with(b"-")
            {
                operands.push(argument.clone());
                continue;
            }
            if argument == "--" {
                parsing_options = false;
                continue;
            }
            let option = argument.to_str().ok_or("unsupported non-text option")?;
            let (flags, attached) = if let Some(long) = option.strip_prefix("--") {
                let (name, attached) = long
                    .split_once('=')
                    .map_or((long, None), |(name, value)| (name, Some(value)));
                let flags = match name {
                    "extended-regexp" => "E",
                    "fixed-strings" => "F",
                    "basic-regexp" => "G",
                    "ignore-case" => "i",
                    "invert-match" => "v",
                    "word-regexp" => "w",
                    "line-regexp" => "x",
                    "line-number" => "n",
                    "byte-offset" => "b",
                    "only-matching" => "o",
                    "text" => "a",
                    "binary-files" => {
                        let value = option_value(name, attached, &mut arguments)?;
                        options.binary_mode = match value {
                            "binary" => BinaryMode::Binary,
                            "text" => BinaryMode::Text,
                            "without-match" => BinaryMode::WithoutMatch,
                            _ => return Err(format!("unknown binary-files type '{value}'")),
                        };
                        continue;
                    }
                    "regexp" => "e",
                    "file" => "f",
                    "count" => "c",
                    "before-context" => "B",
                    "after-context" => "A",
                    "context" => "C",
                    "max-count" => "m",
                    "files-with-matches" => "l",
                    "files-without-match" => "L",
                    "quiet" | "silent" => "q",
                    "with-filename" => "H",
                    "no-filename" => "h",
                    "null" => "Z",
                    "null-data" => "z",
                    "no-messages" => "s",
                    "recursive" => "r",
                    "dereference-recursive" => "R",
                    "directories" => "d",
                    "group-separator" => {
                        options.group_separator =
                            Some(option_value(name, attached, &mut arguments)?.to_owned());
                        continue;
                    }
                    "no-group-separator" if attached.is_none() => {
                        options.group_separator = None;
                        continue;
                    }
                    "label" => {
                        options.label =
                            Some(option_value(name, attached, &mut arguments)?.to_owned());
                        continue;
                    }
                    "include" | "exclude" | "exclude-dir" if !compressed => {
                        let pattern = option_value(name, attached, &mut arguments)?;
                        if name == "exclude-dir" {
                            options
                                .directory_filters
                                .push(NamePattern::compile(pattern.trim_end_matches('/'), true));
                        } else {
                            options
                                .file_filters
                                .push((name == "include", NamePattern::compile(pattern, true)));
                        }
                        continue;
                    }
                    _ => return Err(format!("unsupported option {option}")),
                };
                if attached.is_some() && !matches!(flags, "A" | "B" | "C" | "m" | "d" | "e" | "f") {
                    return Err(format!("option --{name} does not take a value"));
                }
                (flags, attached)
            } else {
                (&option[1..], None)
            };
            let mut flags_iter = flags.char_indices().peekable();
            while let Some((offset, flag)) = flags_iter.next() {
                match flag {
                    'E' | 'F' | 'G' => {
                        let selected = match flag {
                            'E' => Matcher::Extended,
                            'F' => Matcher::Fixed,
                            _ => Matcher::Basic,
                        };
                        if matcher.is_some_and(|current| current != selected) {
                            return Err("conflicting matchers specified".into());
                        }
                        matcher = Some(selected);
                    }
                    'i' => options.insensitive = true,
                    'v' => options.invert = true,
                    'w' => options.whole_word = true,
                    'x' => options.whole_line = true,
                    'n' => options.line_numbers = true,
                    'b' => options.byte_offset = true,
                    'o' => options.only_matching = true,
                    'a' => options.binary_mode = BinaryMode::Text,
                    'I' => options.binary_mode = BinaryMode::WithoutMatch,
                    'c' => options.count = true,
                    'l' | 'L' => options.list = Some(flag == 'l'),
                    'q' => options.quiet = true,
                    'H' | 'h' => options.filename = Some(flag == 'H'),
                    'Z' if !compressed => options.null = true,
                    'z' if !compressed => options.null_data = true,
                    's' => options.suppress_errors = true,
                    'r' if !compressed => options.directories = Directories::Recurse,
                    'R' if !compressed => options.directories = Directories::Follow,
                    'A' | 'B' | 'C' | 'm' | 'e' | 'f' | 'd' if flag != 'd' || !compressed => {
                        let tail = &flags[offset + flag.len_utf8()..];
                        let value = option_value(
                            &format!("-{flag}"),
                            attached.or_else(|| (!tail.is_empty()).then_some(tail)),
                            &mut arguments,
                        )?;
                        match flag {
                            'e' => patterns.push(PatternSource::Argument(value)),
                            'f' => patterns.push(PatternSource::File(value)),
                            'A' => after = Some(context_count(value)?),
                            'B' => before = Some(context_count(value)?),
                            'C' => context = Some(context_count(value)?),
                            'm' if value == "-1" => options.max_count = None,
                            'm' => {
                                options.max_count = Some(
                                    value
                                        .parse()
                                        .map_err(|_| format!("invalid max count '{value}'"))?,
                                );
                            }
                            _ => options.directories = Directories::parse(value)?,
                        }
                        break;
                    }
                    '0'..='9' => {
                        let mut end = offset + 1;
                        while flags_iter
                            .peek()
                            .is_some_and(|(_, next)| next.is_ascii_digit())
                        {
                            flags_iter.next();
                            end += 1;
                        }
                        context = Some(context_count(&flags[offset..end])?);
                    }
                    _ => return Err(format!("unsupported option -{flag}")),
                }
            }
        }
        if !options.only_matching {
            options.context = before.is_some() || after.is_some() || context.is_some();
            options.before = before.or(context).unwrap_or(0);
            options.after = after.or(context).unwrap_or(0);
        }
        let positional;
        if patterns.is_empty() {
            if operands.is_empty() {
                return Err("missing pattern".into());
            }
            positional = operands.remove(0);
            patterns.push(PatternSource::Argument(
                positional.to_str().ok_or("pattern is not valid UTF-8")?,
            ));
        }
        let matcher = matcher.unwrap_or(Matcher::Basic);
        let mut expressions = Vec::new();
        for pattern in patterns {
            pattern.compile(matcher, &options, input, &mut expressions)?;
        }
        Ok((options, expressions, operands))
    }

    fn record_separator(&self) -> u8 {
        if self.null_data { b'\0' } else { b'\n' }
    }

    fn print_records(&self) -> bool {
        !self.quiet && self.list.is_none() && !self.count
    }

    fn write_label(&self, label: &str, delimiter: &[u8], output: &mut dyn Write) -> io::Result<()> {
        output.write_all(label.as_bytes())?;
        output.write_all(if self.null { b"\0" } else { delimiter })
    }

    fn included_file(&self, label: &str, command_line: bool) -> bool {
        if self.file_filters.is_empty() {
            return true;
        }
        let label = glob_path(label);
        self.file_filters
            .iter()
            .rev()
            .find_map(|(include, pattern)| {
                matches_filename(pattern, &label, command_line).then_some(*include)
            })
            .unwrap_or(!self.file_filters[0].0)
    }

    fn excluded_directory(&self, label: &str, command_line: bool) -> bool {
        if self.directory_filters.is_empty() {
            return false;
        }
        let label = glob_path(label);
        self.directory_filters
            .iter()
            .any(|pattern| matches_filename(pattern, label.trim_end_matches('/'), command_line))
    }
}

fn context_count(value: &str) -> Result<usize, String> {
    value
        .parse()
        .map_err(|_| format!("invalid context length '{value}'"))
}

fn option_value<'arguments>(
    name: &str,
    attached: Option<&'arguments str>,
    arguments: &mut impl Iterator<Item = &'arguments OsString>,
) -> Result<&'arguments str, String> {
    if let Some(value) = attached {
        return Ok(value);
    }
    arguments
        .next()
        .ok_or_else(|| format!("option {name} requires a value"))?
        .to_str()
        .ok_or_else(|| format!("option {name} requires UTF-8 text"))
}

fn glob_path(label: &str) -> std::borrow::Cow<'_, str> {
    if cfg!(windows) && label.contains('\\') {
        std::borrow::Cow::Owned(label.replace('\\', "/"))
    } else {
        std::borrow::Cow::Borrowed(label)
    }
}

fn matches_filename(pattern: &NamePattern, label: &str, command_line: bool) -> bool {
    if command_line {
        pattern.matches(label)
            || label
                .match_indices('/')
                .map(|(index, _)| &label[index + 1..])
                .any(|suffix| {
                    !suffix.is_empty() && !suffix.starts_with('/') && pattern.matches(suffix)
                })
    } else {
        pattern.matches(label.rsplit('/').next().unwrap_or(label))
    }
}
