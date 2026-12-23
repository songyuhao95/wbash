mod in_place;

use crate::files::windows_path;
use crate::regex_tools::{bracket_end, bre_to_ere, byte_pattern_builder};
use fancy_regex::Regex;
use std::borrow::Cow;
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::rc::Rc;

pub fn sed(
    arguments: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let mut options = match Options::parse(arguments) {
        Ok(parsed) => parsed,
        Err(message) => {
            let _ = writeln!(errors, "sed: {message}");
            return 2;
        }
    };
    let mut commands = Vec::new();
    for (index, script) in options.scripts.iter().enumerate() {
        let source = match script.read(input) {
            Ok(source) => source,
            Err((code, message)) => {
                let _ = writeln!(errors, "sed: {message}");
                return code;
            }
        };
        if index == 0 && source.starts_with("#n") {
            options.quiet = true;
        }
        if let Err(message) = parse_script(&source, options.syntax, &mut commands) {
            let _ = writeln!(errors, "sed: {message}");
            return 1;
        }
    }
    if let Err(message) = resolve_branches(&mut commands) {
        let _ = writeln!(errors, "sed: {message}");
        return 4;
    }

    let result = if let Some(suffix) = options.in_place {
        in_place::edit_files(&options, suffix, &mut commands, errors)
    } else {
        if options.operands.is_empty() {
            options.operands.push(OsStr::new("-"));
        }
        let mut source = SedInput::new(
            input,
            &options.operands,
            options.separate,
            options.syntax.separator(),
        );
        process_sed(
            &mut source,
            &mut commands,
            &mut Cycle::default(),
            options.quiet,
            output,
            errors,
        )
        .map(|quit| {
            if source.failed {
                2
            } else {
                quit.map_or(0, i32::from)
            }
        })
    };
    match result {
        Ok(status) => status,
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe && options.in_place.is_none() => 0,
        Err(error) => {
            let _ = writeln!(errors, "sed: {error}");
            if error.kind() == io::ErrorKind::InvalidInput {
                1
            } else {
                4
            }
        }
    }
}

enum Script<'args> {
    Inline(&'args OsStr),
    File(&'args OsStr),
}

impl Script<'_> {
    fn read(&self, input: &mut dyn Read) -> Result<String, (i32, String)> {
        match *self {
            Self::Inline(script) => script
                .to_str()
                .map(str::to_owned)
                .ok_or_else(|| (1, "script is not valid UTF-8".into())),
            Self::File(path) => {
                let data = if path == "-" {
                    let mut data = Vec::new();
                    input.read_to_end(&mut data).map(|_| data)
                } else {
                    fs::read(windows_path(path))
                }
                .map_err(|error| {
                    (
                        4,
                        format!("couldn't open file {}: {error}", path.to_string_lossy()),
                    )
                })?;
                String::from_utf8(data).map_err(|_| (1, "script is not valid UTF-8".into()))
            }
        }
    }
}

#[derive(Default)]
struct Options<'args> {
    quiet: bool,
    syntax: Syntax,
    separate: bool,
    in_place: Option<&'args str>,
    follow_symlinks: bool,
    scripts: Vec<Script<'args>>,
    operands: Vec<&'args OsStr>,
}

#[derive(Clone, Copy, Default)]
struct Syntax {
    extended: bool,
    null_data: bool,
}

impl Syntax {
    fn separator(self) -> u8 {
        if self.null_data { b'\0' } else { b'\n' }
    }
}

impl<'args> Options<'args> {
    fn parse(arguments: &'args [OsString]) -> Result<Self, String> {
        let mut options = Self::default();
        let mut parsing_options = true;
        let mut arguments = arguments.iter().map(OsString::as_os_str);
        while let Some(argument) = arguments.next() {
            if !parsing_options || argument == "-" || !argument.as_encoded_bytes().starts_with(b"-")
            {
                options.operands.push(argument);
                continue;
            }
            if argument == "--" {
                parsing_options = false;
                continue;
            }
            let option = argument.to_str().ok_or("option is not valid UTF-8")?;
            let (flags, attached) = if let Some(long) = option.strip_prefix("--") {
                let (name, value) = long
                    .split_once('=')
                    .map_or((long, None), |(name, value)| (name, Some(value)));
                let flag = match name {
                    "quiet" | "silent" if value.is_none() => "n",
                    "regexp-extended" if value.is_none() => "E",
                    "null-data" if value.is_none() => "z",
                    "separate" if value.is_none() => "s",
                    "in-place" => "i",
                    "follow-symlinks" if value.is_none() => {
                        options.follow_symlinks = true;
                        continue;
                    }
                    "expression" => "e",
                    "file" => "f",
                    _ => return Err(format!("unsupported option {option}")),
                };
                (flag, value)
            } else {
                (&option[1..], None)
            };
            for (offset, flag) in flags.char_indices() {
                match flag {
                    'n' => options.quiet = true,
                    'E' | 'r' => options.syntax.extended = true,
                    'z' => options.syntax.null_data = true,
                    's' => options.separate = true,
                    'i' => {
                        options.in_place = Some(attached.unwrap_or(&flags[offset + 1..]));
                        break;
                    }
                    'e' | 'f' => {
                        let tail = &flags[offset + 1..];
                        let value = attached.or_else(|| (!tail.is_empty()).then_some(tail));
                        let value = value
                            .map(OsStr::new)
                            .or_else(|| arguments.next())
                            .ok_or_else(|| format!("option -{flag} requires an argument"))?;
                        options.scripts.push(if flag == 'e' {
                            Script::Inline(value)
                        } else {
                            Script::File(value)
                        });
                        break;
                    }
                    _ => return Err(format!("unsupported option -{flag}")),
                }
            }
        }
        if options.scripts.is_empty() {
            if options.operands.is_empty() {
                return Err("missing script".into());
            }
            options
                .scripts
                .push(Script::Inline(options.operands.remove(0)));
        }
        Ok(options)
    }
}

enum Address {
    Line(usize),
    Last,
    Regex(Pattern),
}

struct Pattern(Option<Rc<Regex>>);

impl Pattern {
    fn compile(source: &str, syntax: Syntax, insensitive: bool) -> Result<Self, String> {
        if source.is_empty() {
            if insensitive {
                return Err("cannot specify modifiers on empty regexp".into());
            }
            return Ok(Self(None));
        }
        let pattern = if syntax.extended {
            Cow::Borrowed(source)
        } else {
            Cow::Owned(bre_to_ere(source))
        };
        byte_pattern_builder(&pattern, insensitive, syntax.null_data)
            .build()
            .map(|regex| Self(Some(Rc::new(regex))))
            .map_err(|error| format!("invalid regular expression: {error}"))
    }

    fn resolve<'a>(&self, last: &'a mut Option<Rc<Regex>>) -> io::Result<&'a Regex> {
        if let Some(regex) = &self.0 {
            *last = Some(Rc::clone(regex));
        }
        last.as_deref().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "no previous regular expression",
            )
        })
    }
}

#[derive(PartialEq)]
enum RangeState {
    Inactive,
    Active,
    Closed,
}

impl RangeState {
    fn at_start(address: Option<&Address>) -> Self {
        if matches!(address, Some(Address::Line(0))) {
            Self::Active
        } else {
            Self::Inactive
        }
    }
}

struct SedCommand {
    start: Option<Address>,
    end: Option<Address>,
    inverted: bool,
    range: RangeState,
    action: Action,
}

enum Action {
    Delete,
    Print,
    List,
    Quit {
        status: u8,
        print: bool,
    },
    Hold,
    Get,
    AppendHold,
    AppendGet,
    Exchange,
    Label(String),
    Branch {
        label: Option<String>,
        condition: BranchCondition,
        target: Option<usize>,
    },
    Substitute(Substitution),
}

#[derive(Clone, Copy)]
enum BranchCondition {
    Always,
    Substituted,
    NotSubstituted,
}

fn parse_script(
    mut script: &str,
    syntax: Syntax,
    commands: &mut Vec<SedCommand>,
) -> Result<(), String> {
    while !script.is_empty() {
        script = script.trim_start_matches(|character: char| {
            character == ';' || character.is_ascii_whitespace()
        });
        if script.is_empty() {
            break;
        }
        if script.starts_with('#') {
            script = script.split_once('\n').map_or("", |(_, rest)| rest);
            continue;
        }
        let (start, rest) = parse_address(script, syntax)?;
        let mut rest = trim_blanks(rest);
        let mut end = None;
        if let Some(tail) = rest.strip_prefix(',') {
            let (address, tail) = parse_address(trim_blanks(tail), syntax)?;
            if start.is_none() || address.is_none() {
                return Err("missing range address".into());
            }
            end = address;
            rest = trim_blanks(tail);
        }
        let inverted = rest.starts_with('!');
        if inverted {
            rest = trim_blanks(&rest[1..]);
        }
        let range = RangeState::at_start(start.as_ref());
        if range == RangeState::Active && !matches!(end, Some(Address::Regex(_))) {
            return Err("invalid usage of line address 0".into());
        }
        let Some((letter, tail)) = rest.split_at_checked(1) else {
            return Err("missing or unsupported command".into());
        };
        let (action, tail) = match letter {
            "d" => (Action::Delete, tail),
            "p" => (Action::Print, tail),
            "l" => (Action::List, tail),
            "h" => (Action::Hold, tail),
            "g" => (Action::Get, tail),
            "H" => (Action::AppendHold, tail),
            "G" => (Action::AppendGet, tail),
            "x" => (Action::Exchange, tail),
            ":" => {
                if start.is_some() || end.is_some() || inverted {
                    return Err("labels cannot have addresses".into());
                }
                let (label, tail) = take_label(tail);
                if label.is_empty() {
                    return Err("missing label".into());
                }
                (Action::Label(label.to_owned()), tail)
            }
            "b" | "t" | "T" => {
                let (label, tail) = take_label(tail);
                let condition = match letter {
                    "b" => BranchCondition::Always,
                    "t" => BranchCondition::Substituted,
                    _ => BranchCondition::NotSubstituted,
                };
                (
                    Action::Branch {
                        label: (!label.is_empty()).then(|| label.to_owned()),
                        condition,
                        target: None,
                    },
                    tail,
                )
            }
            "q" | "Q" => {
                if end.is_some() {
                    return Err("command only uses one address".into());
                }
                let (number, tail) = take_number(trim_blanks(tail));
                let status = if number.is_empty() {
                    0
                } else {
                    number.parse::<u32>().map_err(|_| "invalid exit status")? as u8
                };
                (
                    Action::Quit {
                        status,
                        print: letter == "q",
                    },
                    tail,
                )
            }
            "s" => {
                let (substitution, tail) = Substitution::parse(tail, syntax)?;
                (Action::Substitute(substitution), tail)
            }
            _ => return Err(format!("unsupported command: {letter}")),
        };
        script = trim_blanks(tail);
        if !script.is_empty() && !script.starts_with([';', '\n']) {
            return Err(format!("extra characters after {letter} command"));
        }
        commands.push(SedCommand {
            start,
            end,
            inverted,
            range,
            action,
        });
    }
    Ok(())
}

fn take_label(script: &str) -> (&str, &str) {
    let script = trim_blanks(script);
    let length = script
        .bytes()
        .take_while(|byte| !matches!(byte, b';' | b'\n' | b' ' | b'\t' | b'\r'))
        .count();
    script.split_at(length)
}

fn resolve_branches(commands: &mut [SedCommand]) -> Result<(), String> {
    let mut labels = HashMap::new();
    for (index, command) in commands.iter().enumerate() {
        if let Action::Label(label) = &command.action {
            labels.entry(label.clone()).or_insert(index);
        }
    }
    for command in commands {
        if let Action::Branch {
            label: Some(label),
            target,
            ..
        } = &mut command.action
        {
            *target = Some(
                *labels
                    .get(label)
                    .ok_or_else(|| format!("can't find label for jump to `{label}'"))?,
            );
        }
    }
    Ok(())
}

fn trim_blanks(text: &str) -> &str {
    text.trim_start_matches([' ', '\t', '\r'])
}

fn take_number(text: &str) -> (&str, &str) {
    text.split_at(text.bytes().take_while(u8::is_ascii_digit).count())
}

fn parse_address(script: &str, syntax: Syntax) -> Result<(Option<Address>, &str), String> {
    let (digits, rest) = take_number(script);
    if !digits.is_empty() {
        let number = digits.parse().map_err(|_| "invalid line address")?;
        return Ok((Some(Address::Line(number)), rest));
    }
    if let Some(rest) = script.strip_prefix('$') {
        return Ok((Some(Address::Last), rest));
    }
    let (delimiter, rest) = if let Some(rest) = script.strip_prefix('/') {
        (b'/', rest)
    } else if let Some(rest) = script.strip_prefix('\\') {
        take_delimiter(rest)?
    } else {
        return Ok((None, script));
    };
    let (pattern, rest) = read_delimited(rest, delimiter, true, syntax.extended)?;
    let rest = trim_blanks(rest);
    let insensitive = rest.starts_with('I');
    let tail = if insensitive { &rest[1..] } else { rest };
    Ok((
        Some(Address::Regex(Pattern::compile(
            &pattern,
            syntax,
            insensitive,
        )?)),
        tail,
    ))
}

fn take_delimiter(script: &str) -> Result<(u8, &str), String> {
    match script.as_bytes().first() {
        Some(&byte) if byte.is_ascii() && byte != b'\n' => Ok((byte, &script[1..])),
        _ => Err("expected a single-byte delimiter".into()),
    }
}

fn read_delimited(
    script: &str,
    delimiter: u8,
    regex: bool,
    extended: bool,
) -> Result<(Cow<'_, str>, &str), String> {
    let bytes = script.as_bytes();
    let mut value = String::new();
    let mut start = 0;
    let mut position = 0;
    while let Some(&byte) = bytes.get(position) {
        if byte == delimiter {
            let text = if start == 0 {
                Cow::Borrowed(&script[..position])
            } else {
                value.push_str(&script[start..position]);
                Cow::Owned(value)
            };
            return Ok((text, &script[position + 1..]));
        }
        match byte {
            b'\n' => break,
            b'\\' if position + 1 < bytes.len() => {
                if bytes[position + 1] == delimiter
                    && !((regex && is_regex_delimiter(delimiter, extended))
                        || (!regex && delimiter == b'&'))
                {
                    value.push_str(&script[start..position]);
                    start = position + 1;
                }
                position += 2;
            }
            b'[' if regex => {
                position = bracket_end(bytes, position)
                    .ok_or("unterminated regular expression character class")?
            }
            _ => position += 1,
        }
    }
    Err("unterminated address or substitution".into())
}

fn is_regex_delimiter(delimiter: u8, extended: bool) -> bool {
    b"^$.[*".contains(&delimiter) || (extended && b"+?(){}|".contains(&delimiter))
}

struct Substitution {
    pattern: Pattern,
    replacement: Vec<Replacement>,
    occurrence: usize,
    global: bool,
    print: bool,
}

impl Substitution {
    fn parse(script: &str, syntax: Syntax) -> Result<(Self, &str), String> {
        let (delimiter, script) = take_delimiter(script)?;
        let (pattern, script) = read_delimited(script, delimiter, true, syntax.extended)?;
        let (replacement, mut flags) = read_delimited(script, delimiter, false, syntax.extended)?;
        let mut global = false;
        let mut print = false;
        let mut insensitive = false;
        let mut occurrence = None;
        loop {
            flags = trim_blanks(flags);
            match flags.as_bytes().first() {
                Some(b'g') if !global => global = true,
                Some(b'p') if !print => print = true,
                Some(b'i' | b'I') => insensitive = true,
                Some(byte) if byte.is_ascii_digit() && occurrence.is_none() => {
                    let (digits, tail) = take_number(flags);
                    let number = digits
                        .parse()
                        .map_err(|_| "invalid substitution occurrence")?;
                    if number == 0 {
                        return Err("substitution occurrence must be positive".into());
                    }
                    occurrence = Some(number);
                    flags = tail;
                    continue;
                }
                None | Some(b';' | b'\n') => break,
                _ => return Err(format!("invalid substitution flags: {flags}")),
            }
            flags = &flags[1..];
        }
        let pattern = Pattern::compile(&pattern, syntax, insensitive)?;
        let replacement = Replacement::parse(replacement.as_bytes());
        if let Some(regex) = &pattern.0 {
            validate_references(&replacement, regex)?;
        }
        Ok((
            Self {
                pattern,
                replacement,
                occurrence: occurrence.unwrap_or(1),
                global,
                print,
            },
            flags,
        ))
    }
}

enum Replacement {
    Literal(Vec<u8>),
    Group(usize),
}

impl Replacement {
    fn parse(replacement: &[u8]) -> Vec<Self> {
        let mut parts = Vec::new();
        let mut literal = Vec::new();
        let mut bytes = replacement.iter().copied();
        while let Some(byte) = bytes.next() {
            let group = match byte {
                b'&' => Some(0),
                b'\\' => match bytes.next() {
                    Some(digit @ b'0'..=b'9') => Some(usize::from(digit - b'0')),
                    Some(escaped) => {
                        literal.push(match escaped {
                            b'a' => b'\x07',
                            b'f' => b'\x0c',
                            b'n' => b'\n',
                            b'r' => b'\r',
                            b't' => b'\t',
                            b'v' => b'\x0b',
                            byte => byte,
                        });
                        None
                    }
                    None => None,
                },
                byte => {
                    literal.push(byte);
                    None
                }
            };
            if let Some(group) = group {
                if !literal.is_empty() {
                    parts.push(Self::Literal(std::mem::take(&mut literal)));
                }
                parts.push(Self::Group(group));
            }
        }
        if !literal.is_empty() {
            parts.push(Self::Literal(literal));
        }
        parts
    }
}

fn validate_references(replacement: &[Replacement], regex: &Regex) -> Result<(), String> {
    for part in replacement {
        if let Replacement::Group(index) = part
            && *index >= regex.captures_len()
        {
            return Err(format!(
                "invalid reference \\{index} on substitution replacement"
            ));
        }
    }
    Ok(())
}

impl Substitution {
    fn apply(&self, input: &[u8], last: &mut Option<Rc<Regex>>) -> io::Result<Option<Vec<u8>>> {
        let regex = self.pattern.resolve(last)?;
        if self.pattern.0.is_none() {
            validate_references(&self.replacement, regex)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        }
        let mut output = None::<Vec<u8>>;
        let mut cursor = 0;
        for (index, captures) in regex.captures_iter(input).enumerate() {
            let captures = captures.map_err(io::Error::other)?;
            if index + 1 < self.occurrence {
                continue;
            }
            let matched = captures.get(0).expect("capture zero is always present");
            let result = output.get_or_insert_with(|| Vec::with_capacity(input.len()));
            result.extend_from_slice(&input[cursor..matched.start()]);
            for part in &self.replacement {
                match part {
                    Replacement::Literal(bytes) => result.extend_from_slice(bytes),
                    Replacement::Group(index) => {
                        if let Some(matched) = captures.get(*index) {
                            result.extend_from_slice(matched.as_bytes());
                        }
                    }
                }
            }
            cursor = matched.end();
            if !self.global {
                break;
            }
        }
        if let Some(result) = &mut output {
            result.extend_from_slice(&input[cursor..]);
        }
        Ok(output)
    }
}

struct SedInput<'input, 'args> {
    stdin: BufReader<&'input mut dyn Read>,
    operands: std::iter::Copied<std::slice::Iter<'args, &'args OsStr>>,
    current: Option<&'args OsStr>,
    file: Option<BufReader<File>>,
    failed: bool,
    separate: bool,
    new_file: bool,
    separator: u8,
}

impl<'input, 'args> SedInput<'input, 'args> {
    fn new(
        input: &'input mut dyn Read,
        operands: &'args [&'args OsStr],
        separate: bool,
        separator: u8,
    ) -> Self {
        Self {
            stdin: BufReader::new(input),
            operands: operands.iter().copied(),
            current: None,
            file: None,
            failed: false,
            separate,
            new_file: false,
            separator,
        }
    }
}

impl SedInput<'_, '_> {
    fn reader(&mut self) -> &mut dyn BufRead {
        match &mut self.file {
            Some(reader) => reader,
            None => &mut self.stdin,
        }
    }

    fn advance(&mut self, errors: &mut dyn Write) -> io::Result<bool> {
        loop {
            if self.current.is_some() && !self.reader().fill_buf()?.is_empty() {
                return Ok(true);
            }
            self.file = None;
            self.current = self.operands.next();
            self.new_file = true;
            let Some(operand) = self.current else {
                return Ok(false);
            };
            if operand != "-" {
                match File::open(windows_path(operand)) {
                    Ok(file) => self.file = Some(BufReader::new(file)),
                    Err(error) => {
                        report_read_error(errors, operand, &error);
                        self.current = None;
                        self.failed = true;
                    }
                }
            }
        }
    }

    fn is_last(&mut self, errors: &mut dyn Write) -> io::Result<bool> {
        if self.separate {
            Ok(self.reader().fill_buf()?.is_empty())
        } else {
            Ok(!self.advance(errors)?)
        }
    }
}

fn report_read_error(errors: &mut dyn Write, operand: &OsStr, error: &io::Error) {
    let _ = writeln!(
        errors,
        "sed: can't read {}: {error}",
        operand.to_string_lossy()
    );
}

#[derive(Default)]
struct Cycle {
    number: usize,
    bytes: Vec<u8>,
    hold: Vec<u8>,
    terminated: bool,
    substituted: bool,
    last_regex: Option<Rc<Regex>>,
}

impl Address {
    fn matches(
        &self,
        cycle: &mut Cycle,
        source: &mut SedInput<'_, '_>,
        errors: &mut dyn Write,
    ) -> io::Result<bool> {
        match self {
            Self::Line(number) => Ok(cycle.number == *number),
            Self::Last => source.is_last(errors),
            Self::Regex(pattern) => pattern
                .resolve(&mut cycle.last_regex)?
                .is_match(cycle.bytes.as_slice())
                .map_err(io::Error::other),
        }
    }
}

impl SedCommand {
    fn selected(
        &mut self,
        cycle: &mut Cycle,
        source: &mut SedInput<'_, '_>,
        errors: &mut dyn Write,
    ) -> io::Result<bool> {
        let matched = match (&self.start, &self.end) {
            (Some(start), Some(end)) => {
                let was_active = self.range == RangeState::Active;
                if !was_active {
                    if self.range == RangeState::Closed {
                        return Ok(self.inverted);
                    }
                    let opens = if let Address::Line(first) = start {
                        cycle.number >= *first
                            && !(cycle.number > *first
                                && matches!(end, Address::Line(last) if cycle.number > *last))
                    } else {
                        start.matches(cycle, source, errors)?
                    };
                    if !opens {
                        return Ok(self.inverted);
                    }
                    self.range = RangeState::Active;
                }
                let closes = match end {
                    Address::Line(last) => cycle.number >= *last,
                    Address::Regex(_) if !was_active => false,
                    _ => end.matches(cycle, source, errors)?,
                };
                if closes {
                    self.range = if matches!(start, Address::Line(_)) {
                        RangeState::Closed
                    } else {
                        RangeState::Inactive
                    };
                }
                !was_active || !matches!(end, Address::Line(last) if cycle.number > *last)
            }
            (Some(start), None) => start.matches(cycle, source, errors)?,
            _ => true,
        };
        Ok(matched != self.inverted)
    }
}

struct SedOutput<'output> {
    writer: &'output mut dyn Write,
    separator: [u8; 1],
    missing_terminator: bool,
}

impl SedOutput<'_> {
    fn print(&mut self, cycle: &Cycle) -> io::Result<()> {
        if self.missing_terminator {
            self.writer.write_all(&self.separator)?;
        }
        self.writer.write_all(&cycle.bytes)?;
        if cycle.terminated {
            self.writer.write_all(&self.separator)?;
        }
        self.missing_terminator = !cycle.terminated;
        Ok(())
    }

    fn list(&mut self, cycle: &Cycle) -> io::Result<()> {
        for byte in &cycle.bytes {
            match *byte {
                b'\\' => self.writer.write_all(b"\\\\")?,
                b'\t' => self.writer.write_all(b"\\t")?,
                b'\r' => self.writer.write_all(b"\\r")?,
                0x07 => self.writer.write_all(b"\\a")?,
                0x08 => self.writer.write_all(b"\\b")?,
                0x0b => self.writer.write_all(b"\\v")?,
                0x0c => self.writer.write_all(b"\\f")?,
                byte if byte.is_ascii_graphic() || byte == b' ' => {
                    self.writer.write_all(&[byte])?
                }
                byte => write!(self.writer, "\\{byte:03o}")?,
            }
        }
        self.writer.write_all(b"$\n")
    }
}

fn process_sed(
    source: &mut SedInput<'_, '_>,
    commands: &mut [SedCommand],
    cycle: &mut Cycle,
    quiet: bool,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> io::Result<Option<u8>> {
    let mut output = SedOutput {
        writer: output,
        separator: [source.separator],
        missing_terminator: false,
    };
    'records: while source.advance(errors)? {
        if source.separate && std::mem::take(&mut source.new_file) {
            cycle.number = 0;
            for command in &mut *commands {
                command.range = RangeState::at_start(command.start.as_ref());
            }
        }
        cycle.bytes.clear();
        let separator = source.separator;
        source.reader().read_until(separator, &mut cycle.bytes)?;
        cycle.number += 1;
        cycle.terminated = cycle.bytes.last() == Some(&separator);
        if cycle.terminated {
            cycle.bytes.pop();
        }
        cycle.substituted = false;
        let command_count = commands.len();
        let mut index = 0;
        while index < command_count {
            let command = &mut commands[index];
            if !command.selected(cycle, source, errors)? {
                index += 1;
                continue;
            }
            match &command.action {
                Action::Delete => continue 'records,
                Action::Print => output.print(cycle)?,
                Action::List => output.list(cycle)?,
                Action::Hold => cycle.hold.clone_from(&cycle.bytes),
                Action::Get => cycle.bytes.clone_from(&cycle.hold),
                Action::AppendHold => {
                    cycle.hold.push(b'\n');
                    cycle.hold.extend_from_slice(&cycle.bytes);
                }
                Action::AppendGet => {
                    cycle.bytes.push(b'\n');
                    cycle.bytes.extend_from_slice(&cycle.hold);
                }
                Action::Exchange => std::mem::swap(&mut cycle.bytes, &mut cycle.hold),
                Action::Label(_) => {}
                Action::Branch {
                    condition, target, ..
                } => {
                    let should_branch = match condition {
                        BranchCondition::Always => true,
                        BranchCondition::Substituted => cycle.substituted,
                        BranchCondition::NotSubstituted => !cycle.substituted,
                    };
                    if !matches!(condition, BranchCondition::Always) {
                        cycle.substituted = false;
                    }
                    if should_branch {
                        index = target.unwrap_or(command_count);
                        continue;
                    }
                }
                Action::Quit {
                    status: code,
                    print,
                } => {
                    if *print && !quiet {
                        output.print(cycle)?;
                    }
                    return Ok(Some(*code));
                }
                Action::Substitute(substitution) => {
                    if let Some(result) = substitution.apply(&cycle.bytes, &mut cycle.last_regex)? {
                        cycle.bytes = result;
                        cycle.substituted = true;
                        if substitution.print {
                            output.print(cycle)?;
                        }
                    }
                }
            }
            index += 1;
        }
        if !quiet {
            output.print(cycle)?;
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outputs_before_eof_and_quit_does_not_read_another_record() {
        struct InterruptedInput {
            first: Option<&'static [u8]>,
        }

        impl Read for InterruptedInput {
            fn read(&mut self, target: &mut [u8]) -> io::Result<usize> {
                let data = self
                    .first
                    .take()
                    .ok_or_else(|| io::Error::other("test read past the first record"))?;
                target[..data.len()].copy_from_slice(data);
                Ok(data.len())
            }
        }

        for (script, expected_status) in [("s/one/first/", 4), ("s/one/first/; 1q5", 5)] {
            let args = [OsString::from(script)];
            let mut input = InterruptedInput {
                first: Some(b"one\n"),
            };
            let mut output = Vec::new();
            let mut errors = Vec::new();
            let status = sed(&args, &mut input, &mut output, &mut errors);
            assert_eq!(status, expected_status, "{script}: {errors:?}");
            assert_eq!(output, b"first\n", "{script}");
            assert_eq!(errors.is_empty(), status == 5, "{script}: {errors:?}");
        }
    }
}
