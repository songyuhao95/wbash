use crate::files::{read_row, windows_path};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};

const DEFAULT: &str = r#""%07.7_ax " 8/2 "%04x " "\n""#;
const CANONICAL: &str = r#""%08.8_ax  " 8/1 "%02x " "  " 8/1 "%02x ""#;
const CANONICAL_ASCII: &str = r#""  |" 16/1 "%_p" "|\n""#;

#[derive(Default)]
struct Options {
    formats: Vec<Format>,
    final_offset: Option<Unit>,
    skip: u64,
    limit: Option<u64>,
    verbose: bool,
    help: bool,
}

struct Format {
    units: Vec<Unit>,
    size: usize,
}

struct Unit {
    parts: Vec<Part>,
    count: usize,
    size: usize,
    repeat: bool,
}

enum Part {
    Literal(String),
    Value(Conversion),
}

#[derive(Default)]
struct Conversion {
    flags: String,
    width: usize,
    precision: Option<usize>,
    kind: char,
    radix: char,
    size: usize,
}

pub fn hexdump(
    arguments: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let (options, files) = match options(arguments) {
        Ok(options) => options,
        Err(error) => {
            let _ = writeln!(errors, "hexdump: {error}");
            return 1;
        }
    };
    if options.help {
        let _ = writeln!(
            output,
            "Usage: hexdump [-bCcdovx] [-e format] [-f file] [-n length] [-s offset] [file ...]"
        );
        return 0;
    }
    let mut sources = Sources {
        files: files.into_iter(),
        input,
        errors,
        current: None,
        read_stdin: false,
        failed: false,
    };
    match dump(&mut sources, output, &options) {
        Ok(()) => i32::from(sources.failed),
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => i32::from(sources.failed),
        Err(error) => {
            let _ = writeln!(sources.errors, "hexdump: {error}");
            1
        }
    }
}

fn options(arguments: &[OsString]) -> Result<(Options, Vec<&OsStr>), String> {
    let mut options = Options::default();
    let mut files = Vec::new();
    let mut arguments = arguments.iter().map(OsString::as_os_str);
    while let Some(argument) = arguments.next() {
        if argument == "--" {
            files.extend(arguments);
            break;
        }
        let Some(text) = argument.to_str() else {
            files.push(argument);
            continue;
        };
        let Some(flags) = text.strip_prefix('-').filter(|flags| !flags.is_empty()) else {
            files.push(argument);
            continue;
        };
        let mut value = None;
        let flags = if let Some(long) = flags.strip_prefix('-') {
            let (name, attached) = long.split_once('=').unwrap_or((long, ""));
            value = long.contains('=').then_some(OsStr::new(attached));
            match name {
                "one-byte-octal" => "b",
                "one-byte-char" => "c",
                "canonical" => "C",
                "two-bytes-decimal" => "d",
                "two-bytes-octal" => "o",
                "two-bytes-hex" => "x",
                "no-squeezing" => "v",
                "format" => "e",
                "format-file" => "f",
                "length" => "n",
                "skip" => "s",
                "help" => "h",
                _ => return Err(format!("unrecognized option {argument:?}")),
            }
        } else {
            flags
        };
        for (index, flag) in flags.bytes().enumerate() {
            let format = match flag {
                b'b' => r#""%07.7_ax " 16/1 "%03o " "\n""#,
                b'c' => r#""%07.7_ax " 16/1 "%3_c " "\n""#,
                b'C' => CANONICAL,
                b'd' => r#""%07.7_ax " 8/2 "  %05u " "\n""#,
                b'o' => r#""%07.7_ax " 8/2 " %06o " "\n""#,
                b'x' => r#""%07.7_ax " 8/2 "   %04x " "\n""#,
                b'v' => {
                    options.verbose = true;
                    continue;
                }
                b'h' => {
                    options.help = true;
                    continue;
                }
                b'e' | b'f' | b'n' | b's' => {
                    let rest = &flags[index + 1..];
                    let operand = if rest.is_empty() {
                        value.or_else(|| arguments.next())
                    } else {
                        Some(OsStr::new(rest))
                    }
                    .ok_or_else(|| format!("{argument:?} requires a value"))?;
                    match flag {
                        b'e' => options.add_format(&operand.to_string_lossy())?,
                        b'f' => {
                            let formats =
                                fs::read_to_string(windows_path(operand)).map_err(|error| {
                                    format!("{}: {error}", operand.to_string_lossy())
                                })?;
                            for format in formats.lines().map(str::trim) {
                                if !format.is_empty() && !format.starts_with('#') {
                                    options.add_format(format)?;
                                }
                            }
                        }
                        b'n' => options.limit = Some(size_argument(&operand.to_string_lossy())?),
                        _ => options.skip = size_argument(&operand.to_string_lossy())?,
                    }
                    break;
                }
                _ => return Err(format!("invalid option -{}", flag as char)),
            };
            let final_format = if flag == b'C' {
                r#""%08.8_Ax\n""#
            } else {
                r#""%07.7_Ax\n""#
            };
            options.add_format(final_format)?;
            options.add_format(format)?;
            if flag == b'C' {
                options.add_format(CANONICAL_ASCII)?;
            }
        }
    }
    if options.formats.is_empty() && options.final_offset.is_none() {
        options.add_format(r#""%07.7_Ax\n""#)?;
        options.add_format(DEFAULT)?;
    }
    Ok((options, files))
}

fn size_argument(text: &str) -> Result<u64, String> {
    let invalid = || format!("invalid length or offset {text:?}");
    let text = text.strip_prefix('+').unwrap_or(text);
    let (digits, radix) =
        if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
            (hex, 16)
        } else if text.starts_with('0') {
            (text, 8)
        } else {
            (text, 10)
        };
    let length = digits
        .chars()
        .take_while(|character| character.is_digit(radix))
        .count();
    let (digits, suffix) = digits.split_at(length);
    let count = u64::from_str_radix(digits, radix).map_err(|_| invalid())?;
    let multiplier = match suffix {
        "" => 1,
        "b" => 512,
        "k" | "K" | "KiB" => 1024,
        "KB" => 1000,
        "m" | "M" | "MiB" => 1024_u64.pow(2),
        "MB" => 1000_u64.pow(2),
        "g" | "G" | "GiB" => 1024_u64.pow(3),
        "GB" => 1000_u64.pow(3),
        _ => return Err(invalid()),
    };
    count.checked_mul(multiplier).ok_or_else(invalid)
}

impl Options {
    fn add_format(&mut self, mut text: &str) -> Result<(), String> {
        let mut format = Format {
            units: Vec::new(),
            size: 0,
        };
        while !text.trim_start().is_empty() {
            text = text.trim_start();
            let quote = text.find('"').ok_or("format unit must be double quoted")?;
            let prefix = text[..quote].trim();
            let (count, size) = prefix.split_once('/').unwrap_or((prefix, ""));
            let repeat = count.trim().is_empty();
            let count = if repeat {
                1
            } else {
                format_number(count.trim())?
            };
            let size = if size.trim().is_empty() {
                None
            } else {
                Some(format_number(size.trim())?)
            };
            let (body, rest) = quoted(&text[quote + 1..])?;
            text = rest;
            let (unit, final_offset) = parse_unit(&body, count, size, repeat)?;
            if final_offset {
                self.final_offset = Some(unit);
                break;
            }
            format.size = format
                .size
                .checked_add(unit.size * unit.count)
                .filter(|&size| size <= 1024 * 1024)
                .ok_or("format block too large")?;
            format.units.push(unit);
        }
        if !format.units.is_empty() {
            self.formats.push(format);
        }
        Ok(())
    }
}

fn format_number(digits: &str) -> Result<usize, String> {
    digits
        .parse()
        .ok()
        .filter(|&count| count <= 1024 * 1024)
        .ok_or_else(|| format!("invalid format count {digits:?}"))
}

fn quoted(text: &str) -> Result<(String, &str), String> {
    let mut chars = text.char_indices();
    let mut body = String::new();
    while let Some((index, character)) = chars.next() {
        match character {
            '"' => return Ok((body, &text[index + 1..])),
            '\\' => {
                let (_, escaped) = chars.next().ok_or("unterminated format escape")?;
                body.push(match escaped {
                    'a' => '\x07',
                    'b' => '\x08',
                    'f' => '\x0c',
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    'v' => '\x0b',
                    '0' => '\0',
                    other => other,
                });
            }
            _ => body.push(character),
        }
    }
    Err("unterminated format unit".into())
}

fn parse_unit(
    mut body: &str,
    count: usize,
    size: Option<usize>,
    repeat: bool,
) -> Result<(Unit, bool), String> {
    let mut parts = Vec::new();
    let mut consumed = 0;
    let mut values = 0;
    let mut final_offset = false;
    while let Some(index) = body.find('%') {
        if index != 0 {
            parts.push(Part::Literal(body[..index].to_owned()));
        }
        body = &body[index + 1..];
        if let Some(rest) = body.strip_prefix('%') {
            parts.push(Part::Literal("%".to_owned()));
            body = rest;
            continue;
        }
        let flags = take_prefix(&mut body, |character| "+- #0".contains(character));
        let width = take_prefix(&mut body, |character| character.is_ascii_digit());
        let precision = if let Some(rest) = body.strip_prefix('.') {
            body = rest;
            let digits = take_prefix(&mut body, |character| character.is_ascii_digit());
            Some(format_number(if digits.is_empty() { "0" } else { digits })?)
        } else {
            None
        };
        let special = body.starts_with('_');
        if special {
            body = &body[1..];
        }
        let kind = body.chars().next().ok_or("missing conversion")?;
        body = &body[kind.len_utf8()..];
        let mut radix = 'x';
        let size = match (special, kind) {
            (true, 'a' | 'A') => {
                radix = body
                    .chars()
                    .next()
                    .filter(|code| "dox".contains(*code))
                    .ok_or("invalid address radix")?;
                body = &body[1..];
                final_offset |= kind == 'A';
                0
            }
            (true, 'p' | 'c' | 'u') | (false, 'c') if size.is_none_or(|size| size == 1) => 1,
            (false, 'd' | 'i' | 'u' | 'o' | 'x' | 'X') => size
                .filter(|size| matches!(*size, 1 | 2 | 4 | 8))
                .or_else(|| size.is_none().then_some(4))
                .ok_or("invalid integer byte count")?,
            (false, 's') => size
                .or(precision)
                .ok_or("string conversion requires a byte count or precision")?,
            (false, 'e' | 'E' | 'f' | 'g' | 'G') => size
                .filter(|size| matches!(*size, 4 | 8))
                .or_else(|| size.is_none().then_some(8))
                .ok_or("invalid floating-point byte count")?,
            _ => return Err(format!("unsupported format conversion {kind:?}")),
        };
        consumed += size;
        values += usize::from(size != 0);
        let kind = match (special, kind) {
            (true, 'c') => 'r',
            (true, 'u') => 'N',
            _ => kind,
        };
        parts.push(Part::Value(Conversion {
            flags: flags.to_owned(),
            width: if width.is_empty() {
                0
            } else {
                format_number(width)?
            },
            precision,
            kind,
            radix,
            size,
        }));
    }
    if !body.is_empty() {
        parts.push(Part::Literal(body.to_owned()));
    }
    if size.is_some() && values > 1 {
        return Err("only one data conversion is allowed with a byte count".into());
    }
    let size = size.unwrap_or(consumed).max(consumed);
    Ok((
        Unit {
            parts,
            size,
            count,
            repeat,
        },
        final_offset,
    ))
}

fn take_prefix<'a>(text: &mut &'a str, predicate: impl Fn(char) -> bool) -> &'a str {
    let end = text
        .find(|character| !predicate(character))
        .unwrap_or(text.len());
    let (prefix, rest) = text.split_at(end);
    *text = rest;
    prefix
}

struct Sources<'a> {
    files: std::vec::IntoIter<&'a OsStr>,
    input: &'a mut dyn Read,
    errors: &'a mut dyn Write,
    current: Option<BufReader<File>>,
    read_stdin: bool,
    failed: bool,
}

impl Read for Sources<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            if let Some(file) = &mut self.current {
                let count = file.read(buffer)?;
                if count != 0 {
                    return Ok(count);
                }
                self.current = None;
            } else if let Some(path) = self.files.next() {
                match File::open(windows_path(path)) {
                    Ok(file) => self.current = Some(BufReader::new(file)),
                    Err(error) => {
                        writeln!(self.errors, "hexdump: {}: {error}", path.to_string_lossy())?;
                        self.failed = true;
                    }
                }
            } else if self.read_stdin {
                return self.input.read(buffer);
            } else {
                return Ok(0);
            }
        }
    }
}

fn dump(input: &mut Sources<'_>, output: &mut dyn Write, options: &Options) -> io::Result<()> {
    input.read_stdin = input.files.len() == 0;
    let mut position = io::copy(&mut (&mut *input).take(options.skip), &mut io::sink())?;
    if position != options.skip {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "cannot skip past end of input",
        ));
    }
    let mut input = input.take(options.limit.unwrap_or(u64::MAX));
    let row_size = options
        .formats
        .iter()
        .map(|format| format.size)
        .max()
        .unwrap_or(0)
        .max(1);
    let mut row = vec![0; row_size];
    let mut previous = Vec::new();
    let mut squeezed = false;
    loop {
        let length = read_row(&mut input, &mut row)?;
        if length == 0 {
            break;
        }
        if !options.verbose && row[..length] == previous {
            if !squeezed {
                writeln!(output, "*")?;
            }
            squeezed = true;
        } else {
            let mut rendered = Vec::new();
            for format in &options.formats {
                let mut consumed = 0_usize;
                for (index, unit) in format.units.iter().enumerate() {
                    let last_value = unit.size != 0
                        && format.units[index + 1..].iter().all(|unit| unit.size == 0);
                    let extra = if last_value && unit.repeat {
                        (row_size - format.size) / unit.size
                    } else {
                        0
                    };
                    for iteration in 0..unit.count + extra {
                        let end = consumed.saturating_add(unit.size).min(length);
                        let bytes = row.get(consumed..end).unwrap_or_default();
                        unit.render(
                            &mut rendered,
                            bytes,
                            position + consumed as u64,
                            iteration + 1 == unit.count + extra && unit.count + extra > 1,
                        );
                        consumed += unit.size;
                    }
                }
            }
            output.write_all(&rendered)?;
            previous.clear();
            previous.extend_from_slice(&row[..length]);
            squeezed = false;
        }
        position += length as u64;
    }
    if position != 0
        && let Some(unit) = &options.final_offset
    {
        let mut rendered = Vec::new();
        unit.render(&mut rendered, &[], position, false);
        output.write_all(&rendered)?;
    }
    Ok(())
}

impl Unit {
    fn render(&self, output: &mut Vec<u8>, bytes: &[u8], offset: u64, last: bool) {
        let mut consumed = 0;
        for (index, part) in self.parts.iter().enumerate() {
            match part {
                Part::Literal(text) if last && index + 1 == self.parts.len() => {
                    output.extend_from_slice(text.trim_end_matches([' ', '\t']).as_bytes());
                }
                Part::Literal(text) => output.extend_from_slice(text.as_bytes()),
                Part::Value(value) => {
                    let end = (consumed + value.size).min(bytes.len());
                    value.render(
                        output,
                        bytes.get(consumed..end).unwrap_or_default(),
                        offset + consumed as u64,
                    );
                    consumed += value.size;
                }
            }
        }
    }
}

impl Conversion {
    fn render(&self, output: &mut Vec<u8>, bytes: &[u8], offset: u64) {
        let byte = bytes.first().copied().unwrap_or_default();
        if self.size != 0 && bytes.is_empty() {
            output.resize(
                output.len() + self.width.max(self.precision.unwrap_or(0)),
                b' ',
            );
            return;
        }
        if self.kind == 'c' {
            self.render_text(output, &[byte]);
            return;
        }
        if self.kind == 's' {
            let end = bytes
                .iter()
                .position(|&byte| byte == 0)
                .unwrap_or(bytes.len());
            self.render_text(output, &bytes[..end.min(self.precision.unwrap_or(end))]);
            return;
        }
        let mut buffer = [0; 8];
        let count = bytes.len().min(buffer.len());
        buffer[..count].copy_from_slice(&bytes[..count]);
        let raw = u64::from_le_bytes(buffer);
        let (mut text, numeric) = match self.kind {
            'a' | 'A' => (digits(offset, self.radix), true),
            'o' | 'u' | 'x' | 'X' => (digits(raw, self.kind), true),
            'd' | 'i' => {
                let shift = 64 - self.size * 8;
                (((raw << shift) as i64 >> shift).to_string(), true)
            }
            'p' => (printable(byte).to_string(), false),
            'r' => (escaped_byte(byte), false),
            'N' => (named_byte(byte), false),
            _ => {
                let number = if self.size == 4 {
                    f64::from(f32::from_bits(raw as u32))
                } else {
                    f64::from_bits(raw)
                };
                let precision = self.precision.unwrap_or(6);
                let text = match self.kind {
                    'e' => format!("{number:.precision$e}"),
                    'E' => format!("{number:.precision$E}"),
                    'g' | 'G' => format!("{number:.precision$}")
                        .trim_end_matches('0')
                        .trim_end_matches('.')
                        .to_owned(),
                    _ => format!("{number:.precision$}"),
                };
                (text, false)
            }
        };
        if !numeric {
            self.render_text(output, text.as_bytes());
            return;
        }
        let mut prefix = if text.starts_with('-') {
            text.remove(0);
            "-"
        } else if matches!(self.kind, 'd' | 'i') && self.flags.contains('+') {
            "+"
        } else if matches!(self.kind, 'd' | 'i') && self.flags.contains(' ') {
            " "
        } else {
            ""
        };
        if self.flags.contains('#') && raw != 0 {
            prefix = match self.kind {
                'x' => "0x",
                'X' => "0X",
                'o' => "0",
                _ => prefix,
            };
        }
        if self.precision == Some(0) && text == "0" {
            text.clear();
        }
        let left = self.flags.contains('-');
        let zero_padding = self
            .precision
            .unwrap_or_else(|| {
                if !left && self.flags.contains('0') {
                    self.width.saturating_sub(prefix.len())
                } else {
                    0
                }
            })
            .saturating_sub(text.len());
        let spaces = self
            .width
            .saturating_sub(prefix.len() + zero_padding + text.len());
        output.extend(std::iter::repeat_n(b' ', if left { 0 } else { spaces }));
        output.extend_from_slice(prefix.as_bytes());
        output.resize(output.len() + zero_padding, b'0');
        output.extend_from_slice(text.as_bytes());
        output.extend(std::iter::repeat_n(b' ', if left { spaces } else { 0 }));
    }

    fn render_text(&self, output: &mut Vec<u8>, bytes: &[u8]) {
        let padding = self.width.saturating_sub(bytes.len());
        let left = self.flags.contains('-');
        output.extend(std::iter::repeat_n(b' ', if left { 0 } else { padding }));
        output.extend_from_slice(bytes);
        output.extend(std::iter::repeat_n(b' ', if left { padding } else { 0 }));
    }
}

fn digits(number: u64, radix: char) -> String {
    match radix {
        'o' => format!("{number:o}"),
        'x' => format!("{number:x}"),
        'X' => format!("{number:X}"),
        _ => number.to_string(),
    }
}

fn printable(byte: u8) -> char {
    if (32..127).contains(&byte) {
        char::from(byte)
    } else {
        '.'
    }
}

fn escaped_byte(byte: u8) -> String {
    match byte {
        0 => "\\0".into(),
        7 => "\\a".into(),
        8 => "\\b".into(),
        9 => "\\t".into(),
        10 => "\\n".into(),
        11 => "\\v".into(),
        12 => "\\f".into(),
        13 => "\\r".into(),
        32..=126 => char::from(byte).to_string(),
        _ => format!("{byte:03o}"),
    }
}

fn named_byte(byte: u8) -> String {
    const NAMES: [&str; 32] = [
        "nul", "soh", "stx", "etx", "eot", "enq", "ack", "bel", "bs", "ht", "lf", "vt", "ff", "cr",
        "so", "si", "dle", "dc1", "dc2", "dc3", "dc4", "nak", "syn", "etb", "can", "em", "sub",
        "esc", "fs", "gs", "rs", "us",
    ];
    match byte {
        0..=31 => NAMES[usize::from(byte)].into(),
        32..=126 => char::from(byte).to_string(),
        127 => "del".into(),
        _ => format!("{byte:x}"),
    }
}
