use std::borrow::Cow;
use std::ffi::OsString;
use std::io::{self, Read, Write};

use crate::shell_text;

pub fn printf(
    arguments: &[OsString],
    _input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let (format, operands) = match arguments {
        [separator, format, operands @ ..] if separator == "--" => (format, operands),
        [format, operands @ ..]
            if !format.as_encoded_bytes().starts_with(b"-") || format == "-" =>
        {
            (format, operands)
        }
        _ => {
            let _ = writeln!(errors, "usage: printf format [arguments...]");
            return 2;
        }
    };
    let format = shell_text::native_bytes(format);
    let mut values = operands
        .iter()
        .map(|argument| shell_text::native_bytes(argument));
    let mut numeric_error = false;
    loop {
        let previous = values.len();
        match print_once(&format, &mut values, output, &mut numeric_error) {
            Ok(true) => break,
            Ok(false) if values.len() == 0 || values.len() == previous => break,
            Ok(false) => {}
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => break,
            Err(error) => {
                let _ = writeln!(errors, "printf: {error}");
                return 1;
            }
        }
    }
    if numeric_error {
        let _ = writeln!(errors, "printf: invalid numeric argument");
    }
    i32::from(numeric_error)
}

fn print_once<'value>(
    mut format: &[u8],
    values: &mut impl Iterator<Item = Cow<'value, [u8]>>,
    output: &mut dyn Write,
    numeric_error: &mut bool,
) -> io::Result<bool> {
    while let Some((&first, rest)) = format.split_first() {
        let literal = format;
        format = rest;
        match first {
            b'\\' => {
                if write_escape(&mut format, output, EscapeMode::Format)? {
                    return Ok(true);
                }
            }
            b'%' if format.starts_with(b"%") => {
                format = &format[1..];
                output.write_all(b"%")?;
            }
            b'%' => {
                let mut field = Field::parse(&mut format, values, numeric_error)?;
                let Some((&conversion, rest)) = format.split_first() else {
                    return Err(format_error("incomplete format specifier"));
                };
                format = rest;
                if !b"scbdiuoxX".contains(&conversion) {
                    return Err(format_error("unsupported format specifier"));
                }
                if matches!(conversion, b's' | b'c' | b'b') {
                    field.zero = false;
                }
                let value = values.next().unwrap_or_default();
                let value = value.as_ref();
                match conversion {
                    b's' => {
                        let limit = field.precision.unwrap_or(value.len()).min(value.len());
                        field.write(output, b"", b"", &value[..limit], 0)?;
                    }
                    b'c' => field.write(output, b"", b"", &value[..value.len().min(1)], 0)?,
                    b'b' => {
                        let mut decoded = Vec::new();
                        let mut cursor = value;
                        let mut stopped = false;
                        while let Some((&byte, rest)) = cursor.split_first() {
                            cursor = rest;
                            if byte == b'\\' {
                                if write_escape(&mut cursor, &mut decoded, EscapeMode::Argument)? {
                                    stopped = true;
                                    break;
                                }
                            } else {
                                decoded.push(byte);
                            }
                        }
                        let limit = field.precision.unwrap_or(decoded.len()).min(decoded.len());
                        field.write(output, b"", b"", &decoded[..limit], 0)?;
                        if stopped {
                            return Ok(true);
                        }
                    }
                    _ => {
                        let number = integer(value, numeric_error);
                        let signed = matches!(conversion, b'd' | b'i');
                        let number = if signed {
                            if i64::try_from(number).is_err() {
                                *numeric_error = true;
                            }
                            number.clamp(i64::MIN.into(), i64::MAX.into())
                        } else {
                            i128::from(number as u64)
                        };
                        let magnitude = number.unsigned_abs();
                        let digits = if magnitude == 0 && field.precision == Some(0) {
                            String::new()
                        } else {
                            match conversion {
                                b'o' => format!("{magnitude:o}"),
                                b'x' => format!("{magnitude:x}"),
                                b'X' => format!("{magnitude:X}"),
                                _ => magnitude.to_string(),
                            }
                        };
                        let sign = if signed && number < 0 {
                            b"-".as_slice()
                        } else if signed && field.plus {
                            b"+".as_slice()
                        } else if signed && field.space {
                            b" ".as_slice()
                        } else {
                            b"".as_slice()
                        };
                        let zeros = field.precision.unwrap_or(0).saturating_sub(digits.len());
                        let prefix = match (field.alternate, conversion) {
                            (true, b'x') if magnitude > 0 => b"0x".as_slice(),
                            (true, b'X') if magnitude > 0 => b"0X".as_slice(),
                            (true, b'o') if zeros == 0 && !digits.starts_with('0') => {
                                b"0".as_slice()
                            }
                            _ => b"".as_slice(),
                        };
                        field.zero &= field.precision.is_none();
                        field.write(output, sign, prefix, digits.as_bytes(), zeros)?;
                    }
                }
            }
            _ => {
                let length = format
                    .iter()
                    .position(|byte| matches!(byte, b'\\' | b'%'))
                    .unwrap_or(format.len());
                output.write_all(&literal[..=length])?;
                format = &format[length..];
            }
        }
    }
    Ok(false)
}

#[derive(Default)]
pub(crate) struct Field {
    width: usize,
    precision: Option<usize>,
    left: bool,
    plus: bool,
    space: bool,
    alternate: bool,
    zero: bool,
    #[cfg(windows)]
    stat_default_precision: bool,
}

impl Field {
    fn parse<'value>(
        format: &mut &[u8],
        values: &mut impl Iterator<Item = Cow<'value, [u8]>>,
        numeric_error: &mut bool,
    ) -> io::Result<Self> {
        let mut field = Self::default();
        while let Some((&flag, rest)) = format.split_first() {
            match flag {
                b'-' => field.left = true,
                b'+' => field.plus = true,
                b' ' => field.space = true,
                b'#' => field.alternate = true,
                b'0' => field.zero = true,
                _ => break,
            }
            *format = rest;
        }
        if let Some(rest) = format.strip_prefix(b"*") {
            *format = rest;
            let width = integer(&values.next().unwrap_or_default(), numeric_error);
            field.left |= width < 0;
            field.width = usize::try_from(width.unsigned_abs())
                .map_err(|_| format_error("field width out of range"))?;
        } else {
            field.width = decimal(format)?;
        }
        if let Some(rest) = format.strip_prefix(b".") {
            *format = rest;
            if let Some(rest) = format.strip_prefix(b"*") {
                *format = rest;
                let precision = integer(&values.next().unwrap_or_default(), numeric_error);
                if precision >= 0 {
                    field.precision = Some(
                        usize::try_from(precision)
                            .map_err(|_| format_error("precision out of range"))?,
                    );
                }
            } else {
                field.precision = Some(decimal(format)?);
            }
        }
        Ok(field)
    }

    fn write(
        &self,
        output: &mut dyn Write,
        sign: &[u8],
        prefix: &[u8],
        body: &[u8],
        mut zeros: usize,
    ) -> io::Result<()> {
        let value_width = (sign.len() + prefix.len() + body.len()).saturating_add(zeros);
        let mut pad = self.width.saturating_sub(value_width);
        if !self.left {
            if self.zero {
                zeros += pad;
                pad = 0;
            }
            repeat(output, b' ', pad)?;
        }
        output.write_all(sign)?;
        output.write_all(prefix)?;
        repeat(output, b'0', zeros)?;
        output.write_all(body)?;
        if self.left {
            repeat(output, b' ', pad)?;
        }
        Ok(())
    }

    #[cfg(windows)]
    pub(crate) fn parse_stat(format: &mut &[u8]) -> io::Result<Self> {
        let mut field = Self::default();
        while let Some((&flag, rest)) = format.split_first() {
            match flag {
                b'-' => field.left = true,
                b'+' => field.plus = true,
                b' ' => field.space = true,
                b'#' => field.alternate = true,
                b'0' => field.zero = true,
                b'\'' => {}
                _ => break,
            }
            *format = rest;
        }
        field.width = decimal(format)?;
        if let Some(rest) = format.strip_prefix(b".") {
            *format = rest;
            field.precision = Some(decimal(format)?);
            field.stat_default_precision = rest.len() == format.len();
        }
        Ok(field)
    }

    #[cfg(windows)]
    pub(crate) fn write_stat_text(mut self, output: &mut dyn Write, text: &str) -> io::Result<()> {
        self.zero = false;
        let bytes = text.as_bytes();
        self.write(
            output,
            b"",
            b"",
            &bytes[..self.precision.unwrap_or(bytes.len()).min(bytes.len())],
            0,
        )
    }

    #[cfg(windows)]
    pub(crate) fn write_stat_number(
        self,
        output: &mut dyn Write,
        value: i128,
        conversion: u8,
    ) -> io::Result<()> {
        self.write_stat_integer(output, value.unsigned_abs(), value < 0, conversion)
    }

    #[cfg(windows)]
    pub(crate) fn write_stat_unsigned(
        self,
        output: &mut dyn Write,
        value: u128,
        conversion: u8,
    ) -> io::Result<()> {
        self.write_stat_integer(output, value, false, conversion)
    }

    #[cfg(windows)]
    fn write_stat_integer(
        mut self,
        output: &mut dyn Write,
        magnitude: u128,
        negative: bool,
        conversion: u8,
    ) -> io::Result<()> {
        let digits = if magnitude == 0 && self.precision == Some(0) {
            String::new()
        } else {
            match conversion {
                b'o' => format!("{magnitude:o}"),
                b'x' => format!("{magnitude:x}"),
                _ => magnitude.to_string(),
            }
        };
        let zeros = self.precision.unwrap_or(0).saturating_sub(digits.len());
        let prefix: &[u8] = match (self.alternate, conversion) {
            (true, b'x') if magnitude > 0 => b"0x",
            (true, b'o') if zeros == 0 && !digits.starts_with('0') => b"0",
            _ => b"",
        };
        let sign: &[u8] = if negative {
            b"-"
        } else if conversion == b'd' && self.plus {
            b"+"
        } else if conversion == b'd' && self.space {
            b" "
        } else {
            b""
        };
        self.zero &= self.precision.is_none();
        self.write(output, sign, prefix, digits.as_bytes(), zeros)
    }

    #[cfg(windows)]
    pub(crate) fn write_stat_seconds(
        mut self,
        output: &mut dyn Write,
        ticks: i128,
    ) -> io::Result<()> {
        const TICKS: i128 = crate::windows_metadata::TICKS_PER_SECOND;
        let precision = if self.stat_default_precision {
            9
        } else {
            self.precision.take().unwrap_or(0)
        };
        let magnitude = ticks.unsigned_abs();
        if precision == 0 {
            return self.write_stat_integer(output, magnitude / TICKS as u128, ticks < 0, b'd');
        }
        let fraction = format!("{:07}", magnitude % TICKS as u128);
        let shown = precision.min(fraction.len());
        let body = format!(
            "{}.{part}",
            magnitude / TICKS as u128,
            part = &fraction[..shown]
        );
        let sign: &[u8] = if ticks < 0 {
            b"-"
        } else if self.plus {
            b"+"
        } else if self.space {
            b" "
        } else {
            b""
        };
        let trailing = if self.left {
            self.width
                .saturating_sub(sign.len() + body.len() + precision - shown)
        } else {
            0
        };
        self.width = if self.left {
            0
        } else {
            self.width.saturating_sub(precision - shown)
        };
        self.write(output, sign, b"", body.as_bytes(), 0)?;
        repeat(output, b'0', precision - shown)?;
        repeat(output, b' ', trailing)
    }
}

fn decimal(input: &mut &[u8]) -> io::Result<usize> {
    let mut value = 0usize;
    while let Some((&digit, rest)) = input.split_first() {
        if !digit.is_ascii_digit() {
            break;
        }
        value = value
            .checked_mul(10)
            .and_then(|value| value.checked_add(usize::from(digit - b'0')))
            .ok_or_else(|| format_error("field out of range"))?;
        *input = rest;
    }
    Ok(value)
}

fn integer(argument: &[u8], numeric_error: &mut bool) -> i128 {
    let argument = argument.trim_ascii_start();
    if argument.is_empty() {
        return 0;
    }
    if matches!(argument[0], b'\'' | b'"') {
        return i128::from(argument.get(1).copied().unwrap_or(0));
    }
    let (negative, digits) = match argument {
        [b'-', digits @ ..] => (true, digits),
        [b'+', digits @ ..] => (false, digits),
        _ => (false, argument),
    };
    let (radix, digits) = match digits {
        [b'0', b'x' | b'X', rest @ ..] => (16, rest),
        [b'0', ..] => (8, digits),
        _ => (10, digits),
    };
    let mut result = 0u64;
    let mut consumed = 0;
    for &digit in digits {
        let Some(value) = char::from(digit).to_digit(radix) else {
            break;
        };
        consumed += 1;
        result = match result
            .checked_mul(u64::from(radix))
            .and_then(|result| result.checked_add(u64::from(value)))
        {
            Some(result) => result,
            None => {
                *numeric_error = true;
                u64::MAX
            }
        };
    }
    *numeric_error |= consumed == 0 || consumed != digits.len();
    if negative {
        -i128::from(result)
    } else {
        i128::from(result)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum EscapeMode {
    Format,
    Argument,
    Echo,
}

pub(crate) fn write_escape(
    input: &mut &[u8],
    output: &mut dyn Write,
    mode: EscapeMode,
) -> io::Result<bool> {
    let Some((&code, rest)) = input.split_first() else {
        output.write_all(b"\\")?;
        return Ok(false);
    };
    *input = rest;
    let byte = match code {
        b'a' => 7,
        b'b' => 8,
        b'e' | b'E' => 27,
        b'f' => 12,
        b'n' => b'\n',
        b'r' => b'\r',
        b't' => b'\t',
        b'v' => 11,
        b'\\' => code,
        b'\'' | b'"' if mode != EscapeMode::Echo => code,
        b'c' => return Ok(true),
        b'0'..=b'7' if mode != EscapeMode::Echo || code == b'0' => {
            let (initial, limit) = if mode != EscapeMode::Format && code == b'0' {
                (0, 3)
            } else {
                (u32::from(code - b'0'), 2)
            };
            take_digits(input, 8, limit, initial).0 as u8
        }
        b'x' | b'u' | b'U' => {
            let width = if code == b'x' {
                2
            } else if code == b'u' {
                4
            } else {
                8
            };
            let (value, digits) = take_digits(input, 16, width, 0);
            if digits == 0 {
                if mode == EscapeMode::Echo {
                    output.write_all(&[b'\\', code])?;
                    return Ok(false);
                }
                return Err(format_error("missing hexadecimal escape digits"));
            }
            if code != b'x' {
                if mode == EscapeMode::Echo
                    && value > 0x7f
                    && (char::from_u32(value).is_none()
                        || ["LC_ALL", "LC_CTYPE", "LANG"]
                            .into_iter()
                            .find_map(|name| {
                                std::env::var(name).ok().filter(|value| !value.is_empty())
                            })
                            .is_some_and(|locale| matches!(locale.as_str(), "C" | "POSIX")))
                {
                    let width = if value < 0x1_0000 { 4 } else { 8 };
                    write!(output, "\\u{value:0width$X}")?;
                    return Ok(false);
                }
                if let Some(character) = char::from_u32(value) {
                    output.write_all(character.encode_utf8(&mut [0; 4]).as_bytes())?;
                } else {
                    return Err(format_error("invalid Unicode escape"));
                }
                return Ok(false);
            }
            value as u8
        }
        _ => {
            output.write_all(b"\\")?;
            code
        }
    };
    output.write_all(&[byte])?;
    Ok(false)
}

fn take_digits(input: &mut &[u8], radix: u32, limit: usize, mut value: u32) -> (u32, usize) {
    for count in 0..limit {
        let Some((&byte, rest)) = input.split_first() else {
            return (value, count);
        };
        let Some(digit) = char::from(byte).to_digit(radix) else {
            return (value, count);
        };
        value = value * radix + digit;
        *input = rest;
    }
    (value, limit)
}

fn repeat(output: &mut dyn Write, byte: u8, mut count: usize) -> io::Result<()> {
    let block = [byte; 256];
    while count > 0 {
        let length = count.min(block.len());
        output.write_all(&block[..length])?;
        count -= length;
    }
    Ok(())
}

fn format_error(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}
