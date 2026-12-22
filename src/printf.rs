use std::borrow::Cow;
use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};

use crate::shell_text;

#[derive(Default)]
struct NumericErrors {
    invalid: Vec<Vec<u8>>,
    warnings: Vec<String>,
}

type Assignment<'a> = &'a mut dyn FnMut(&str, usize);

impl NumericErrors {
    fn mark(&mut self, argument: &[u8]) {
        if !self.invalid.iter().any(|existing| existing == argument) {
            self.invalid.push(argument.to_vec());
        }
    }

    fn warn(&mut self, message: String) {
        if !self.warnings.contains(&message) {
            self.warnings.push(message);
        }
    }
}

fn printf_error(
    errors: &mut dyn Write,
    location: Option<(&OsStr, usize)>,
    message: std::fmt::Arguments<'_>,
) {
    if let Some((name, line)) = location {
        let _ = writeln!(
            errors,
            "{}: line {line}: printf: {message}",
            shell_text::to_native(name).to_string_lossy()
        );
    } else {
        let _ = writeln!(errors, "printf: {message}");
    }
}

pub fn printf(
    arguments: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    printf_with_location(arguments, input, output, errors, None)
}

pub fn printf_with_location(
    arguments: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
    location: Option<(&OsStr, usize)>,
) -> i32 {
    run_printf(arguments, input, output, errors, location, None)
}

pub fn printf_with_location_and_assignment(
    arguments: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
    location: Option<(&OsStr, usize)>,
    assignments: &mut dyn FnMut(&str, usize),
) -> i32 {
    run_printf(
        arguments,
        input,
        output,
        errors,
        location,
        Some(assignments),
    )
}

fn run_printf(
    arguments: &[OsString],
    _input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
    location: Option<(&OsStr, usize)>,
    mut assignments: Option<Assignment<'_>>,
) -> i32 {
    let (format, operands) = match arguments {
        [separator, format, operands @ ..] if separator == "--" => (format, operands),
        [format, operands @ ..]
            if !format.as_encoded_bytes().starts_with(b"-") || format == "-" =>
        {
            (format, operands)
        }
        _ => {
            let _ = writeln!(errors, "printf: usage: printf [-v var] format [arguments]");
            return 2;
        }
    };
    let format = shell_text::native_bytes(format);
    let mut values = operands
        .iter()
        .map(|argument| shell_text::native_bytes(argument));
    let mut numeric_error = NumericErrors::default();
    let mut buffered = Vec::new();
    loop {
        let previous = values.len();
        match print_once(
            &format,
            &mut values,
            &mut buffered,
            &mut numeric_error,
            &mut assignments,
        ) {
            Ok(true) => break,
            Ok(false) if values.len() == 0 || values.len() == previous => break,
            Ok(false) => {}
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => break,
            Err(error) => {
                printf_error(errors, location, format_args!("{error}"));
                let _ = output.write_all(&buffered);
                return 1;
            }
        }
    }
    for argument in &numeric_error.invalid {
        printf_error(
            errors,
            location,
            format_args!("{}: invalid number", String::from_utf8_lossy(argument)),
        );
    }
    for warning in &numeric_error.warnings {
        printf_error(errors, location, format_args!("{warning}"));
    }
    let _ = output.write_all(&buffered);
    i32::from(!numeric_error.invalid.is_empty())
}

fn shell_quote(value: &[u8]) -> Vec<u8> {
    if value.is_empty() {
        return b"''".to_vec();
    }
    if value
        .iter()
        .any(|&byte| byte < b' ' || byte == b'\x7f' || byte >= 0x80)
    {
        let mut quoted = b"$'".to_vec();
        for &byte in value {
            match byte {
                7 => quoted.extend_from_slice(b"\\a"),
                8 => quoted.extend_from_slice(b"\\b"),
                9 => quoted.extend_from_slice(b"\\t"),
                10 => quoted.extend_from_slice(b"\\n"),
                11 => quoted.extend_from_slice(b"\\v"),
                12 => quoted.extend_from_slice(b"\\f"),
                13 => quoted.extend_from_slice(b"\\r"),
                27 => quoted.extend_from_slice(b"\\E"),
                b'\\' => quoted.extend_from_slice(b"\\\\"),
                b'\'' => quoted.extend_from_slice(b"\\'"),
                byte if byte < b' ' || byte == b'\x7f' || byte >= 0x80 => {
                    quoted.extend_from_slice(format!("\\{byte:03o}").as_bytes());
                }
                byte => quoted.push(byte),
            }
        }
        quoted.push(b'\'');
        return quoted;
    }
    let mut quoted = Vec::with_capacity(value.len() + 8);
    for (index, &byte) in value.iter().enumerate() {
        let safe = byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'%' | b'+' | b'-' | b'.' | b'/' | b':' | b'=' | b'@' | b'_'
            )
            || byte == b'~' && index > 0
            || byte == b'#' && index > 0;
        if !safe {
            quoted.push(b'\\');
        }
        quoted.push(byte);
    }
    quoted
}

fn print_once<'value>(
    mut format: &[u8],
    values: &mut impl Iterator<Item = Cow<'value, [u8]>>,
    output: &mut Vec<u8>,
    numeric_error: &mut NumericErrors,
    assignments: &mut Option<Assignment<'_>>,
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
                let spec_length = literal.len().saturating_sub(format.len());
                if format.first() == Some(&b'(') {
                    let after_open = &format[1..];
                    let mut depth = 1usize;
                    let mut close = None;
                    for (index, byte) in after_open.iter().enumerate() {
                        match byte {
                            b'(' => depth += 1,
                            b')' => {
                                depth -= 1;
                                if depth == 0 {
                                    close = Some(index);
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                    let Some(close) = close else {
                        return Err(format_error("missing `)' in time format"));
                    };
                    let time_format = &after_open[..close];
                    let after_close = &after_open[close + 1..];
                    let Some((&next, rest)) = after_close.split_first() else {
                        return Err(format_error("missing time format character"));
                    };
                    format = rest;
                    if next != b'T' {
                        let token = format!(
                            "%({}){}",
                            String::from_utf8_lossy(time_format),
                            char::from(next)
                        );
                        numeric_error.warn(format!(
                            "warning: `{}': invalid time format specification",
                            char::from(next)
                        ));
                        output.extend_from_slice(token.as_bytes());
                        continue;
                    }
                    let argument = values.next().unwrap_or_default();
                    let mut timestamp = integer(&argument, numeric_error) as i64;
                    if timestamp == -2 {
                        timestamp = crate::printf_time::shell_start();
                    } else if timestamp < 0 {
                        timestamp = crate::printf_time::now();
                    }
                    let formatted = crate::printf_time::format(
                        &String::from_utf8_lossy(time_format),
                        timestamp,
                    );
                    field.write(output, b"", b"", formatted.as_bytes(), 0)?;
                    continue;
                }
                let Some((&conversion, rest)) = format.split_first() else {
                    return Err(format_error(format!(
                        "`{}': missing format character",
                        String::from_utf8_lossy(&literal[..spec_length])
                    )));
                };
                format = rest;
                if !b"scbdiuoxXqfFeEgGn".contains(&conversion) {
                    return Err(format_error(format!(
                        "`{}': invalid format character",
                        char::from(conversion)
                    )));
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
                    b'q' => {
                        let quoted = shell_quote(value);
                        field.write(output, b"", b"", &quoted, 0)?;
                    }
                    b'n' => {
                        if let Some(assign) = assignments.as_mut() {
                            assign(&String::from_utf8_lossy(value), output.len());
                        }
                    }
                    b'c' => field.write(output, b"", b"", &value[..value.len().min(1)], 0)?,
                    b'b' => {
                        let mut scan = value;
                        while let Some((&byte, rest)) = scan.split_first() {
                            scan = rest;
                            if byte == b'\\'
                                && let Some((&escape, rest)) = scan.split_first()
                            {
                                scan = rest;
                                if escape == b'x'
                                    && !scan.first().is_some_and(u8::is_ascii_hexdigit)
                                {
                                    numeric_error.warn("missing hex digit for \\x".to_owned());
                                }
                            }
                        }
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
                    b'f' | b'F' | b'e' | b'E' | b'g' | b'G' => {
                        let number = floating(value, numeric_error);
                        let sign: &[u8] = if number.is_sign_negative() {
                            b"-"
                        } else if field.plus {
                            b"+"
                        } else if field.space {
                            b" "
                        } else {
                            b""
                        };
                        let body = format_float(
                            number.abs(),
                            conversion,
                            field.precision,
                            field.alternate,
                        );
                        field.write(output, sign, b"", body.as_bytes(), 0)?;
                    }
                    _ => {
                        let number = integer(value, numeric_error);
                        let signed = matches!(conversion, b'd' | b'i');
                        let number = if signed {
                            if i64::try_from(number).is_err() {
                                numeric_error.mark(value);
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
        numeric_error: &mut NumericErrors,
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
        while let Some((&modifier, rest)) = format.split_first() {
            if !matches!(modifier, b'h' | b'l' | b'j' | b'z' | b't' | b'L') {
                break;
            }
            *format = rest;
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

fn integer(argument: &[u8], numeric_error: &mut NumericErrors) -> i128 {
    let argument = argument.trim_ascii_start();
    if argument.is_empty() {
        return 0;
    }
    if matches!(argument[0], b'\'' | b'"') {
        if let Ok(text) = std::str::from_utf8(&argument[1..]) {
            return text
                .chars()
                .next()
                .map_or(0, |character| i128::from(character as u32));
        }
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
                numeric_error.mark(argument);
                u64::MAX
            }
        };
    }
    if consumed == 0 || consumed != digits.len() {
        numeric_error.mark(argument);
    }
    if negative {
        -i128::from(result)
    } else {
        i128::from(result)
    }
}

fn floating(argument: &[u8], numeric_error: &mut NumericErrors) -> f64 {
    if matches!(argument.trim_ascii_start().first(), Some(b'\'' | b'"')) {
        return integer(argument, numeric_error) as f64;
    }
    let text = String::from_utf8_lossy(argument);
    let text = text.trim();
    if text.is_empty() {
        return 0.0;
    }
    match text.parse::<f64>() {
        Ok(value) => value,
        Err(_) => {
            numeric_error.mark(argument);
            0.0
        }
    }
}

fn trim_fraction(text: &str, alternate: bool) -> String {
    if alternate || !text.contains('.') {
        return text.to_owned();
    }
    let trimmed = text.trim_end_matches('0').trim_end_matches('.');
    trimmed.to_owned()
}

fn scientific(
    value: f64,
    precision: usize,
    uppercase: bool,
    alternate: bool,
    trim: bool,
) -> String {
    let formatted = format!("{value:.*e}", precision);
    let (mantissa, exponent) = formatted.split_once('e').unwrap_or((&formatted, "0"));
    let exponent = exponent.parse::<i32>().unwrap_or(0);
    let mut mantissa = mantissa.to_owned();
    if trim && !alternate {
        mantissa = trim_fraction(&mantissa, false);
    } else if alternate && !mantissa.contains('.') {
        mantissa.push('.');
    }
    format!(
        "{mantissa}{}{:+03}",
        if uppercase { 'E' } else { 'e' },
        exponent
    )
}

fn format_float(value: f64, conversion: u8, precision: Option<usize>, alternate: bool) -> String {
    if value.is_nan() {
        return if conversion.is_ascii_uppercase() {
            "NAN".to_owned()
        } else {
            "nan".to_owned()
        };
    }
    if value.is_infinite() {
        return if conversion.is_ascii_uppercase() {
            "INF".to_owned()
        } else {
            "inf".to_owned()
        };
    }
    let uppercase = conversion.is_ascii_uppercase();
    match conversion {
        b'f' | b'F' => {
            let mut formatted = format!("{value:.*}", precision.unwrap_or(6));
            if alternate && !formatted.contains('.') {
                formatted.push('.');
            }
            formatted
        }
        b'e' | b'E' => scientific(value, precision.unwrap_or(6), uppercase, alternate, false),
        _ => {
            let significant = precision.unwrap_or(6).max(1);
            let probe = format!("{value:.*e}", significant - 1);
            let exponent = probe
                .split_once('e')
                .and_then(|(_, exponent)| exponent.parse::<i32>().ok())
                .unwrap_or(0);
            if exponent < -4 || exponent >= significant as i32 {
                scientific(value, significant - 1, uppercase, alternate, true)
            } else {
                let decimals = (significant as i32 - 1 - exponent).max(0) as usize;
                trim_fraction(&format!("{value:.*}", decimals), alternate)
            }
        }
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
        b'\'' | b'"' if mode == EscapeMode::Format => code,
        b'?' if mode == EscapeMode::Format => b'?',
        b'c' => {
            if mode == EscapeMode::Format {
                output.write_all(b"\\c")?;
                return Ok(false);
            }
            return Ok(true);
        }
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
                if mode != EscapeMode::Format {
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

fn format_error(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}
