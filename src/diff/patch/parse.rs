use std::ops::Range;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Format {
    Unified,
    Context,
    Normal,
    Ed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Context,
    Delete,
    Insert,
}

#[derive(Clone, Copy)]
pub(super) struct Line<'a> {
    pub kind: Kind,
    pub bytes: &'a [u8],
}

pub(super) struct Hunk<'a> {
    pub old: Range<usize>,
    pub new: Range<usize>,
    pub lines: Vec<Line<'a>>,
}

pub(super) struct FilePatch<'a> {
    pub old_name: Option<String>,
    pub new_name: Option<String>,
    pub index: Option<String>,
    pub hunks: Vec<Hunk<'a>>,
    pub ed: Vec<Ed<'a>>,
}

pub(super) enum Ed<'a> {
    Replace(Range<usize>, Vec<&'a [u8]>),
    Unescape(Range<usize>),
}

pub(super) fn parse(data: &[u8], format: Option<Format>) -> Result<Vec<FilePatch<'_>>, String> {
    let mut cursor = Cursor {
        lines: super::super::lines(data),
        index: 0,
    };
    let mut patches = Vec::new();
    let mut index = None;
    while let Some(line) = cursor.peek() {
        if let Some(name) = line.strip_prefix(b"Index: ") {
            index = Some(filename(name)?);
            cursor.index += 1;
            continue;
        }
        let following = cursor.lines.get(cursor.index + 1);
        let detected = if line.starts_with(b"--- ")
            && following.is_some_and(|next| next.starts_with(b"+++ "))
        {
            Some(Format::Unified)
        } else if line.starts_with(b"*** ")
            && following.is_some_and(|next| next.starts_with(b"--- "))
            && !line.trim_ascii_end().ends_with(b" ****")
        {
            Some(Format::Context)
        } else if command(line).is_some() {
            Some(Format::Normal)
        } else if ed_command(line).is_some() {
            Some(Format::Ed)
        } else {
            None
        };
        let Some(detected) =
            detected.filter(|detected| format.is_none_or(|format| *detected == format))
        else {
            cursor.index += 1;
            continue;
        };
        let (old_name, new_name) = match detected {
            Format::Unified | Format::Context => {
                let old = filename(&cursor.next()?[4..])?;
                let new = filename(&cursor.next()?[4..])?;
                (Some(old), Some(new))
            }
            _ => (None, None),
        };
        let mut file = FilePatch {
            old_name,
            new_name,
            index: index.take(),
            hunks: Vec::new(),
            ed: Vec::new(),
        };
        while let Some(line) = cursor.peek() {
            let hunk = match detected {
                Format::Unified if line.starts_with(b"@@") => cursor.unified()?,
                Format::Context if line.starts_with(b"***************") => cursor.context()?,
                Format::Normal if command(line).is_some() => cursor.normal()?,
                Format::Ed if ed_command(line).is_some() => {
                    file.ed.push(cursor.ed()?);
                    continue;
                }
                Format::Ed if matches!(line.trim_ascii_end(), b"w" | b"q") => {
                    cursor.index += 1;
                    continue;
                }
                _ => break,
            };
            file.hunks.push(hunk);
        }
        if file.hunks.is_empty() && file.ed.is_empty() {
            return Err(format!("missing hunk at line {}", cursor.index + 1));
        }
        patches.push(file);
    }
    if patches.is_empty() {
        return Err("Only garbage was found in the patch input.".into());
    }
    Ok(patches)
}

fn filename(raw: &[u8]) -> Result<String, String> {
    let raw = raw.trim_ascii_end();
    if let Some(mut quoted) = raw.strip_prefix(b"\"") {
        let mut result = Vec::new();
        while let Some((&byte, rest)) = quoted.split_first() {
            quoted = rest;
            match byte {
                b'"' => {
                    return String::from_utf8(result).map_err(|_| "file name is not UTF-8".into());
                }
                b'\\' => {
                    let (&escaped, rest) = quoted.split_first().ok_or("unterminated file name")?;
                    quoted = rest;
                    result.push(match escaped {
                        b'\\' | b'"' => escaped,
                        b'0'..=b'3'
                            if quoted.get(..2).is_some_and(|digits| {
                                digits.iter().all(|byte| matches!(byte, b'0'..=b'7'))
                            }) =>
                        {
                            let value =
                                (escaped - b'0') * 64 + (quoted[0] - b'0') * 8 + (quoted[1] - b'0');
                            quoted = &quoted[2..];
                            value
                        }
                        _ => return Err("unsupported escape in file name".into()),
                    });
                }
                _ => result.push(byte),
            }
        }
        return Err("unterminated file name".into());
    }
    let name = raw.split(|byte| *byte == b'\t').next().unwrap_or(raw);
    std::str::from_utf8(name)
        .map(str::to_owned)
        .map_err(|_| "file name is not UTF-8".into())
}

struct Cursor<'a> {
    lines: Vec<&'a [u8]>,
    index: usize,
}

impl<'a> Cursor<'a> {
    fn peek(&self) -> Option<&'a [u8]> {
        self.lines.get(self.index).copied()
    }

    fn next(&mut self) -> Result<&'a [u8], String> {
        let line = self.peek().ok_or("unexpected end of file in patch")?;
        self.index += 1;
        Ok(line)
    }

    fn invalid(&self) -> String {
        format!("malformed patch at line {}", self.index.max(1))
    }

    fn content(&mut self, data: &'a [u8]) -> Result<&'a [u8], String> {
        if self.peek().is_some_and(|line| line.starts_with(b"\\ ")) {
            let _ = self.next()?;
            Ok(data.strip_suffix(b"\n").unwrap_or(data))
        } else {
            Ok(data)
        }
    }

    fn unified(&mut self) -> Result<Hunk<'a>, String> {
        let header = self.next()?;
        let mut parts = header.split(|byte| *byte == b' ');
        let (Some(b"@@"), Some(old), Some(new), Some(end)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(self.invalid());
        };
        if !end.starts_with(b"@@") {
            return Err(self.invalid());
        }
        let old = unified_range(old.strip_prefix(b"-")).ok_or_else(|| self.invalid())?;
        let new = unified_range(new.strip_prefix(b"+")).ok_or_else(|| self.invalid())?;
        let mut old_left = old.len();
        let mut new_left = new.len();
        let mut lines = Vec::new();
        while old_left != 0 || new_left != 0 {
            let line = self.next()?;
            let (kind, data) = match line {
                [b' ', content @ ..] if old_left > 0 && new_left > 0 => {
                    old_left -= 1;
                    new_left -= 1;
                    (Kind::Context, content)
                }
                b"\n" if old_left > 0 && new_left > 0 => {
                    old_left -= 1;
                    new_left -= 1;
                    (Kind::Context, line)
                }
                [b'-', content @ ..] if old_left > 0 => {
                    old_left -= 1;
                    (Kind::Delete, content)
                }
                [b'+', content @ ..] if new_left > 0 => {
                    new_left -= 1;
                    (Kind::Insert, content)
                }
                _ => return Err(self.invalid()),
            };
            lines.push(Line {
                kind,
                bytes: self.content(data)?,
            });
        }
        if !lines.iter().any(|line| line.kind != Kind::Context) {
            return Err(self.invalid());
        }
        Ok(Hunk { old, new, lines })
    }

    fn context(&mut self) -> Result<Hunk<'a>, String> {
        self.next()?;
        let old = context_range(self.next()?, b"*** ", b" ****").ok_or_else(|| self.invalid())?;
        let mut before = self.context_lines(old.len(), Kind::Delete)?;
        let new = context_range(self.next()?, b"--- ", b" ----").ok_or_else(|| self.invalid())?;
        let mut after = self.context_lines(new.len(), Kind::Insert)?;
        if before.is_empty() {
            before.extend(
                after
                    .iter()
                    .filter(|line| line.kind == Kind::Context)
                    .copied(),
            );
        }
        if after.is_empty() {
            after.extend(
                before
                    .iter()
                    .filter(|line| line.kind == Kind::Context)
                    .copied(),
            );
        }
        if before.len() != old.len() || after.len() != new.len() {
            return Err(self.invalid());
        }
        let mut before = before.into_iter().peekable();
        let mut after = after.into_iter().peekable();
        let mut lines = Vec::new();
        loop {
            while let Some(line) = before.next_if(|line| line.kind != Kind::Context) {
                lines.push(line);
            }
            while let Some(line) = after.next_if(|line| line.kind != Kind::Context) {
                lines.push(line);
            }
            match (before.next(), after.next()) {
                (Some(left), Some(right)) if left.bytes == right.bytes => lines.push(left),
                (None, None) => break,
                _ => return Err(self.invalid()),
            }
        }
        Ok(Hunk { old, new, lines })
    }

    fn context_lines(&mut self, count: usize, change: Kind) -> Result<Vec<Line<'a>>, String> {
        let mut lines = Vec::new();
        for _ in 0..count {
            let Some(line) = self.peek() else { break };
            let (kind, data) = match line {
                [b' ', b' ', content @ ..] => (Kind::Context, content),
                [b'!', b' ', content @ ..] => (change, content),
                [b'-', b' ', content @ ..] if change == Kind::Delete => (change, content),
                [b'+', b' ', content @ ..] if change == Kind::Insert => (change, content),
                b"\n" => (Kind::Context, line),
                _ => break,
            };
            self.next()?;
            lines.push(Line {
                kind,
                bytes: self.content(data)?,
            });
        }
        Ok(lines)
    }

    fn normal(&mut self) -> Result<Hunk<'a>, String> {
        let (old, new) = command(self.next()?).ok_or_else(|| self.invalid())?;
        let mut lines = Vec::new();
        for _ in old.clone() {
            let data = self
                .next()?
                .strip_prefix(b"< ")
                .ok_or_else(|| self.invalid())?;
            lines.push(Line {
                kind: Kind::Delete,
                bytes: self.content(data)?,
            });
        }
        if !old.is_empty() && !new.is_empty() && self.next()?.trim_ascii_end() != b"---" {
            return Err(self.invalid());
        }
        for _ in new.clone() {
            let data = self
                .next()?
                .strip_prefix(b"> ")
                .ok_or_else(|| self.invalid())?;
            lines.push(Line {
                kind: Kind::Insert,
                bytes: self.content(data)?,
            });
        }
        Ok(Hunk { old, new, lines })
    }

    fn ed(&mut self) -> Result<Ed<'a>, String> {
        let (range, operation) = ed_command(self.next()?).ok_or_else(|| self.invalid())?;
        match operation {
            b's' => Ok(Ed::Unescape(range)),
            b'd' => Ok(Ed::Replace(range, Vec::new())),
            _ => {
                let mut lines = Vec::new();
                loop {
                    let line = self.next()?;
                    if line.strip_suffix(b"\n").unwrap_or(line) == b"." {
                        break;
                    }
                    lines.push(line);
                }
                Ok(Ed::Replace(range, lines))
            }
        }
    }
}

fn number(text: &[u8]) -> Option<usize> {
    let value = std::str::from_utf8(text).ok()?.parse::<usize>().ok()?;
    (value <= isize::MAX as usize).then_some(value)
}

fn unified_range(text: Option<&[u8]>) -> Option<Range<usize>> {
    let mut parts = text?.splitn(2, |byte| *byte == b',');
    let line = number(parts.next()?)?;
    let count = match parts.next() {
        Some(text) => number(text)?,
        None => 1,
    };
    let start = if count == 0 {
        line
    } else {
        line.checked_sub(1)?
    };
    Some(start..start.checked_add(count)?)
}

fn inclusive(text: &[u8], empty: bool) -> Option<Range<usize>> {
    let mut parts = text.splitn(2, |byte| *byte == b',');
    let start = number(parts.next()?)?;
    let end = match parts.next() {
        Some(text) if !empty => number(text)?,
        Some(_) => return None,
        None => start,
    };
    if empty {
        return Some(start..start);
    }
    (start > 0 && end >= start).then(|| start - 1..end)
}

fn context_range(line: &[u8], prefix: &[u8], suffix: &[u8]) -> Option<Range<usize>> {
    let numbers = line
        .trim_ascii_end()
        .strip_prefix(prefix)?
        .strip_suffix(suffix)?;
    inclusive(numbers, numbers == b"0")
}

fn command(line: &[u8]) -> Option<(Range<usize>, Range<usize>)> {
    let line = line.trim_ascii_end();
    let marker = line
        .iter()
        .position(|byte| matches!(byte, b'a' | b'c' | b'd'))?;
    let operation = line[marker];
    Some((
        inclusive(&line[..marker], operation == b'a')?,
        inclusive(&line[marker + 1..], operation == b'd')?,
    ))
}

fn ed_command(line: &[u8]) -> Option<(Range<usize>, u8)> {
    let line = line.trim_ascii_end();
    if let Some(range) = line.strip_suffix(b"s/^\\.//") {
        return Some((inclusive(range, false)?, b's'));
    }
    let (&operation, range) = line.split_last()?;
    if !matches!(operation, b'a' | b'c' | b'd') {
        return None;
    }
    Some((inclusive(range, operation == b'a')?, operation))
}
