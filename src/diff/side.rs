use std::ffi::OsString;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::PathBuf;

use unicode_width::UnicodeWidthChar;

use super::{differences, lines, read_operand, strip_trailing_cr};
use crate::files::windows_path;

const USAGE: &str = "Usage: sdiff [OPTION]... FILE1 FILE2";

#[derive(Clone, Copy)]
enum Space {
    Exact,
    Tab,
    Trailing,
    Change,
    All,
}

struct Options {
    files: Vec<OsString>,
    merge: Option<PathBuf>,
    width: usize,
    tabs: usize,
    expand: bool,
    left: bool,
    suppress: bool,
    text: bool,
    ignore_case: bool,
    ignore_blank: bool,
    strip_cr: bool,
    space: Space,
}

impl Options {
    fn parse(arguments: &[OsString]) -> Result<Self, String> {
        let mut options = Self {
            files: Vec::new(),
            merge: None,
            width: 130,
            tabs: 8,
            expand: false,
            left: false,
            suppress: false,
            text: false,
            ignore_case: false,
            ignore_blank: false,
            strip_cr: false,
            space: Space::Exact,
        };
        let mut flags = true;
        let mut arguments = arguments.iter();
        while let Some(argument) = arguments.next() {
            let text = argument.to_str().unwrap_or_default();
            if flags && text == "--" {
                flags = false;
                continue;
            }
            if !flags || text == "-" || !text.starts_with('-') {
                options.files.push(argument.clone());
                continue;
            }
            let (letters, attached) = if let Some(long) = text.strip_prefix("--") {
                let (name, value) = long
                    .split_once('=')
                    .map_or((long, None), |(name, value)| (name, Some(value)));
                match name {
                    "output" => ("o", value),
                    "width" => ("w", value),
                    "tabsize" => ("T", value),
                    _ if value.is_some() => return Err(format!("invalid option '{text}'")),
                    "expand-tabs" => ("t", None),
                    "left-column" => ("l", None),
                    "suppress-common-lines" => ("s", None),
                    "text" => ("a", None),
                    "ignore-case" => ("i", None),
                    "ignore-blank-lines" => ("B", None),
                    "ignore-tab-expansion" => ("E", None),
                    "ignore-trailing-space" => ("Z", None),
                    "ignore-space-change" => ("b", None),
                    "ignore-all-space" => ("W", None),
                    "strip-trailing-cr" => {
                        options.strip_cr = true;
                        continue;
                    }
                    "minimal" | "speed-large-files" => continue,
                    _ => return Err(format!("unrecognized option '{text}'")),
                }
            } else {
                (&text[1..], None)
            };
            let mut letters = letters.chars();
            while let Some(flag) = letters.next() {
                match flag {
                    'o' | 'w' | 'T' => {
                        let tail = letters.as_str();
                        let value = attached
                            .or_else(|| (!tail.is_empty()).then_some(tail))
                            .map(OsString::from)
                            .or_else(|| arguments.next().cloned())
                            .ok_or_else(|| format!("option '-{flag}' requires an argument"))?;
                        if flag == 'o' {
                            options.merge = Some(windows_path(&value));
                        } else {
                            let limit = value
                                .to_str()
                                .and_then(|text| text.parse::<usize>().ok())
                                .filter(|size| (1..=i32::MAX as usize).contains(size))
                                .ok_or_else(|| {
                                    format!("invalid size '{}'", value.to_string_lossy())
                                })?;
                            if flag == 'w' {
                                options.width = limit;
                            } else {
                                options.tabs = limit;
                            }
                        }
                        break;
                    }
                    'a' => options.text = true,
                    'i' => options.ignore_case = true,
                    't' => options.expand = true,
                    'l' => options.left = true,
                    's' => options.suppress = true,
                    'B' => options.ignore_blank = true,
                    'E' => options.space = Space::Tab,
                    'Z' => options.space = Space::Trailing,
                    'b' => options.space = Space::Change,
                    'W' => options.space = Space::All,
                    'd' | 'H' => {}
                    _ => return Err(format!("invalid option -- '{flag}'")),
                }
            }
        }
        if options.files.len() != 2 {
            return Err(USAGE.into());
        }
        let stdin_count = options.files.iter().filter(|name| *name == "-").count();
        if stdin_count > 1 || (stdin_count > 0 && options.merge.is_some()) {
            return Err("standard input is unavailable for this comparison".into());
        }
        Ok(options)
    }

    fn key(&self, line: &[u8]) -> Vec<u8> {
        let terminated = line.ends_with(b"\n");
        let body = line.strip_suffix(b"\n").unwrap_or(line);
        let body = if matches!(self.space, Space::Trailing | Space::Change | Space::All) {
            body.trim_ascii_end()
        } else {
            body
        };
        let mut key = Vec::with_capacity(line.len());
        for byte in body.iter().copied() {
            match self.space {
                Space::Tab if byte == b'\t' => {
                    let spaces = self.tabs - key.len() % self.tabs;
                    key.resize(key.len() + spaces, b' ');
                }
                Space::All if byte.is_ascii_whitespace() => {}
                Space::Change if byte.is_ascii_whitespace() => {
                    if key.last() != Some(&b' ') {
                        key.push(b' ');
                    }
                }
                _ => key.push(byte),
            }
        }
        if self.ignore_case {
            key.make_ascii_lowercase();
        }
        if terminated || matches!(self.space, Space::Trailing | Space::Change | Space::All) {
            key.push(b'\n');
        }
        key
    }
}

pub fn sdiff(
    arguments: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    if arguments == ["--help"] {
        return if writeln!(output, "{USAGE}").is_ok() {
            0
        } else {
            2
        };
    }
    if arguments == ["--version"] || arguments == ["-v"] {
        return if writeln!(output, "sdiff (wbash {})", env!("CARGO_PKG_VERSION")).is_ok() {
            0
        } else {
            2
        };
    }
    match Options::parse(arguments).and_then(|options| run(options, input, output)) {
        Ok(status) => status,
        Err(error) => {
            let _ = writeln!(errors, "sdiff: {error}");
            2
        }
    }
}

fn run(options: Options, input: &mut dyn Read, output: &mut dyn Write) -> Result<i32, String> {
    let read = |index: usize, input: &mut dyn Read| {
        let name = &options.files[index];
        read_operand(name, &windows_path(name), input)
            .map_err(|error| format!("{}: {error}", name.to_string_lossy()))
    };
    let mut left_data = read(0, input)?;
    let mut right_data = read(1, input)?;
    if !options.text
        && [&left_data, &right_data]
            .iter()
            .any(|data| data.contains(&0))
    {
        if left_data == right_data {
            return Ok(0);
        }
        if options.merge.is_some() {
            return Err("cannot merge binary files".into());
        }
        writeln!(
            output,
            "Binary files {} and {} differ",
            options.files[0].to_string_lossy(),
            options.files[1].to_string_lossy()
        )
        .map_err(|error| error.to_string())?;
        return Ok(1);
    }
    if options.strip_cr {
        strip_trailing_cr(&mut left_data);
        strip_trailing_cr(&mut right_data);
    }
    let left = lines(&left_data);
    let right = lines(&right_data);
    compare(&options, &left, &right, input, output).map_err(|error| error.to_string())
}

fn compare(
    options: &Options,
    left: &[&[u8]],
    right: &[&[u8]],
    input: &mut dyn Read,
    output: &mut dyn Write,
) -> io::Result<i32> {
    let left_keys: Vec<_> = left.iter().map(|line| options.key(line)).collect();
    let right_keys: Vec<_> = right.iter().map(|line| options.key(line)).collect();
    let changes = differences(&left_keys, &right_keys);
    let layout = Layout::new(options);
    let mut suppress = options.suppress;
    let mut merge = options.merge.as_ref().map(File::create).transpose()?;
    let mut input = BufReader::new(input);
    let mut previous_left = 0;
    let mut previous_right = 0;
    let mut status = 0;
    for change in changes {
        let old = &left[change.old.clone()];
        let new = &right[change.new.clone()];
        if options.ignore_blank && old.iter().chain(new).all(|line| *line == b"\n") {
            continue;
        }
        display_common(
            &layout,
            &left[previous_left..change.old.start],
            &right[previous_right..change.new.start],
            options.left,
            suppress,
            output,
            merge.as_mut(),
        )?;
        previous_left = change.old.end;
        previous_right = change.new.end;
        status = 1;
        layout.rows(old, new, (b'|', b'<', b'>'), output)?;
        if let Some(merge) = &mut merge {
            let selected = loop {
                output.write_all(b"%")?;
                output.flush()?;
                let mut command = String::new();
                input.read_line(&mut command)?;
                match command.trim() {
                    "l" | "1" => break old,
                    "r" | "2" => break new,
                    "s" => suppress = true,
                    "v" => suppress = false,
                    "q" | "" => return Ok(2),
                    _ => output.write_all(b"l: use left; r: use right; s: hide common lines; v: show common lines; q: quit\n")?,
                }
            };
            write_lines(merge, selected)?;
        }
    }
    display_common(
        &layout,
        &left[previous_left..],
        &right[previous_right..],
        options.left,
        suppress,
        output,
        merge.as_mut(),
    )?;
    Ok(status)
}

fn display_common(
    layout: &Layout,
    left: &[&[u8]],
    right: &[&[u8]],
    left_only: bool,
    suppress: bool,
    output: &mut dyn Write,
    merge: Option<&mut File>,
) -> io::Result<()> {
    if !suppress {
        if left_only {
            layout.rows(left, &[], (b' ', b'(', b')'), output)?;
        } else {
            layout.rows(left, right, (b' ', b'(', b')'), output)?;
        }
    }
    if let Some(merge) = merge {
        write_lines(merge, left)?;
    }
    Ok(())
}

fn write_lines(output: &mut dyn Write, lines: &[&[u8]]) -> io::Result<()> {
    for line in lines {
        output.write_all(line)?;
    }
    Ok(())
}

struct Layout {
    half: usize,
    right: usize,
    tabs: usize,
    expand: bool,
}

impl Layout {
    fn new(options: &Options) -> Self {
        let alignment = if options.expand { 1 } else { options.tabs };
        let middle = (options.width + alignment + 3) / 2;
        let right = middle - middle % alignment;
        let half = (right.saturating_sub(3)).min(options.width.saturating_sub(right));
        Self {
            half,
            right: if half == 0 { options.width } else { right },
            tabs: options.tabs,
            expand: options.expand,
        }
    }

    fn rows(
        &self,
        left: &[&[u8]],
        right: &[&[u8]],
        markers: (u8, u8, u8),
        output: &mut dyn Write,
    ) -> io::Result<()> {
        for row in 0..left.len().max(right.len()) {
            let (left, right) = (left.get(row).copied(), right.get(row).copied());
            let left_end = left.is_some_and(|line| line.ends_with(b"\n"));
            let right_end = right.is_some_and(|line| line.ends_with(b"\n"));
            let marker = match (left, right) {
                (None, _) => markers.2,
                (_, None) => markers.1,
                _ if markers.0 == b'|' && left_end != right_end => {
                    if left_end {
                        b'/'
                    } else {
                        b'\\'
                    }
                }
                _ => markers.0,
            };
            let mut column = if let Some(line) = left {
                self.half_line(line, 0, output)?
            } else {
                0
            };
            if marker != b' ' {
                let middle = (self.half + self.right - 1) / 2;
                self.pad(column, middle, output)?;
                output.write_all(&[marker])?;
                column = middle + 1;
            }
            if let Some(line) = right.filter(|line| *line != b"\n") {
                self.pad(column, self.right, output)?;
                self.half_line(line, self.right, output)?;
            }
            if left_end || right_end {
                output.write_all(b"\n")?;
            }
        }
        Ok(())
    }

    fn pad(&self, mut column: usize, end: usize, output: &mut dyn Write) -> io::Result<()> {
        if !self.expand {
            let mut tab = column + self.tabs - column % self.tabs;
            while tab <= end {
                output.write_all(b"\t")?;
                column = tab;
                tab += self.tabs;
            }
        }
        spaces(end.saturating_sub(column), output)
    }

    fn half_line(&self, line: &[u8], indent: usize, output: &mut dyn Write) -> io::Result<usize> {
        let line = line.strip_suffix(b"\n").unwrap_or(line);
        let mut position = 0;
        let mut printed = 0;
        for chunk in line.utf8_chunks() {
            for character in chunk.valid().chars() {
                match character {
                    '\t' => {
                        let next = position + self.tabs - position % self.tabs;
                        if position == printed && position < self.half {
                            if self.expand {
                                printed = next.min(self.half);
                                spaces(printed - position, output)?;
                            } else if next < self.half {
                                output.write_all(b"\t")?;
                                printed = next;
                            }
                        }
                        position = next;
                    }
                    '\r' => {
                        output.write_all(b"\r")?;
                        self.pad(0, indent, output)?;
                        position = 0;
                        printed = 0;
                    }
                    '\x08' => {
                        position = position.saturating_sub(1);
                        if position < printed {
                            output.write_all(b"\x08")?;
                            printed = position;
                        }
                    }
                    _ => {
                        position += character.width().unwrap_or(0);
                        if position <= self.half {
                            output.write_all(character.encode_utf8(&mut [0; 4]).as_bytes())?;
                            printed = position;
                        }
                    }
                }
            }
            for byte in chunk.invalid() {
                position += 1;
                if position <= self.half {
                    output.write_all(&[*byte])?;
                    printed = position;
                }
            }
        }
        Ok(printed)
    }
}

fn spaces(mut count: usize, output: &mut dyn Write) -> io::Result<()> {
    let buffer = [b' '; 128];
    while count != 0 {
        let written = count.min(buffer.len());
        output.write_all(&buffer[..written])?;
        count -= written;
    }
    Ok(())
}
