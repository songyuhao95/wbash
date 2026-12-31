use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};

use crate::files::windows_path;

pub fn cut(
    arguments: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let (delimiter, selection, characters, operands) = match cut_options(arguments) {
        Ok(options) => options,
        Err(message) => return report(errors, "cut", message),
    };
    let Some(selection) = selection else {
        return report(errors, "cut", "one of -b, -c or -f is required");
    };
    let sources = read_sources(&operands, input, errors, "cut");
    let mut status = sources.status;
    for source in sources.values {
        for (line, terminated) in records(&source) {
            let result = if characters {
                write_selected(&line, &selection, output)
            } else {
                write_fields(&line, delimiter, &selection, output)
            };
            if let Err(error) = result {
                if error.kind() == io::ErrorKind::BrokenPipe {
                    return status;
                }
                let _ = writeln!(errors, "cut: {error}");
                status = 1;
                break;
            }
            if terminated && let Err(error) = output.write_all(b"\n") {
                if error.kind() == io::ErrorKind::BrokenPipe {
                    return status;
                }
                let _ = writeln!(errors, "cut: {error}");
                status = 1;
                break;
            }
        }
    }
    status
}

pub fn sort(
    arguments: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let (numeric, reverse, unique, operands) = match simple_options(arguments, &["-n", "-r", "-u"])
    {
        Ok((flags, operands)) => (
            flags.iter().any(|flag| flag == "-n"),
            flags.iter().any(|flag| flag == "-r"),
            flags.iter().any(|flag| flag == "-u"),
            operands,
        ),
        Err(message) => return report(errors, "sort", message),
    };
    let sources = read_sources(&operands, input, errors, "sort");
    let mut lines: Vec<Vec<u8>> = sources
        .values
        .iter()
        .flat_map(|source| records(source).into_iter().map(|(line, _)| line))
        .collect();
    lines.sort_by(|left, right| {
        let order = if numeric {
            let order = compare_numeric(left, right);
            if order == std::cmp::Ordering::Equal && !unique {
                left.cmp(right)
            } else {
                order
            }
        } else {
            left.cmp(right)
        };
        if reverse { order.reverse() } else { order }
    });
    if unique {
        if numeric {
            lines.dedup_by(|right, left| compare_numeric(left, right).is_eq());
        } else {
            lines.dedup();
        }
    }
    let mut status = sources.status;
    for line in lines {
        if let Err(error) = output
            .write_all(&line)
            .and_then(|_| output.write_all(b"\n"))
        {
            if error.kind() == io::ErrorKind::BrokenPipe {
                return status;
            }
            let _ = writeln!(errors, "sort: {error}");
            status = 1;
            break;
        }
    }
    status
}

pub fn uniq(
    arguments: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let (count, duplicates, unique, operands) = match simple_options(arguments, &["-c", "-d", "-u"])
    {
        Ok((flags, operands)) => (
            flags.iter().any(|flag| flag == "-c"),
            flags.iter().any(|flag| flag == "-d"),
            flags.iter().any(|flag| flag == "-u"),
            operands,
        ),
        Err(message) => return report(errors, "uniq", message),
    };
    let sources = read_sources(&operands, input, errors, "uniq");
    let lines: Vec<Vec<u8>> = sources
        .values
        .iter()
        .flat_map(|source| records(source).into_iter().map(|(line, _)| line))
        .collect();
    let groups = group_lines(&lines);
    let mut status = sources.status;
    for (line, amount) in groups {
        if (duplicates && amount == 1) || (unique && amount > 1) {
            continue;
        }
        let result = (|| {
            if count {
                write!(output, "{amount:>7} ")?;
            }
            output.write_all(line)?;
            output.write_all(b"\n")
        })();
        if let Err(error) = result {
            if error.kind() == io::ErrorKind::BrokenPipe {
                return status;
            }
            let _ = writeln!(errors, "uniq: {error}");
            status = 1;
            break;
        }
    }
    status
}

pub fn wc(
    arguments: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let (flags, operands) = match simple_options(arguments, &["-l", "-w", "-c"]) {
        Ok(options) => options,
        Err(message) => return report(errors, "wc", message),
    };
    let show_lines = flags.is_empty() || flags.iter().any(|flag| flag == "-l");
    let show_words = flags.is_empty() || flags.iter().any(|flag| flag == "-w");
    let show_bytes = flags.is_empty() || flags.iter().any(|flag| flag == "-c");
    let multiple = operands.len() > 1;
    let mut status = 0;
    let mut counts = Vec::new();
    let mut regular_bytes = 0_u64;
    let mut unknown_size = false;
    if operands.is_empty() {
        unknown_size = true;
        match count_stream(input, show_lines, show_words) {
            Ok(count) => counts.push((count, None)),
            Err(error) => {
                let _ = writeln!(errors, "wc: {error}");
                status = 1;
            }
        }
    }
    for &operand in &operands {
        let count = if operand == "-" {
            unknown_size = true;
            count_stream(input, show_lines, show_words)
        } else {
            File::open(windows_path(operand)).and_then(|mut file| {
                let metadata = file.metadata()?;
                if metadata.is_file() {
                    regular_bytes = regular_bytes.saturating_add(metadata.len());
                } else {
                    unknown_size = true;
                }
                count_stream(&mut file, show_lines, show_words)
            })
        };
        match count {
            Ok(count) => counts.push((count, Some(operand.to_string_lossy()))),
            Err(error) => {
                let _ = writeln!(errors, "wc: {}: {error}", operand.to_string_lossy());
                status = 1;
            }
        }
    }
    let totals = counts
        .iter()
        .fold(Counts::default(), |mut total, (count, _)| {
            total.lines += count.lines;
            total.words += count.words;
            total.bytes += count.bytes;
            total
        });
    let width = if multiple
        || [show_lines, show_words, show_bytes]
            .into_iter()
            .filter(|flag| *flag)
            .count()
            > 1
    {
        regular_bytes
            .to_string()
            .len()
            .max(if unknown_size { 7 } else { 1 })
    } else {
        1
    };
    for (count, label) in counts {
        if let Err(error) = write_counts(
            output,
            count,
            show_lines,
            show_words,
            show_bytes,
            width,
            label.as_deref(),
        ) {
            if error.kind() == io::ErrorKind::BrokenPipe {
                return status;
            }
            let _ = writeln!(errors, "wc: {error}");
            status = 1;
            break;
        }
    }
    if multiple
        && let Err(error) = write_counts(
            output,
            totals,
            show_lines,
            show_words,
            show_bytes,
            width,
            Some("total"),
        )
        && error.kind() != io::ErrorKind::BrokenPipe
    {
        let _ = writeln!(errors, "wc: {error}");
        status = 1;
    }
    status
}

pub fn tr(
    arguments: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let (delete, squeeze, sets) = match tr_options(arguments) {
        Ok(options) => options,
        Err(message) => return report(errors, "tr", message),
    };
    let source = expand_set(sets[0].as_bytes());
    let target = sets.get(1).map(|set| expand_set(set.as_bytes()));
    let mut translation = [None; 256];
    if let Some(target) = &target {
        for (index, byte) in source.iter().enumerate() {
            translation[usize::from(*byte)] =
                Some(*target.get(index).or_else(|| target.last()).unwrap_or(byte));
        }
    }
    let squeeze_set = if squeeze {
        target.as_deref().unwrap_or(&source)
    } else {
        &[]
    };
    let mut previous = None;
    let mut buffer = [0; 16 * 1024];
    loop {
        let length = match input.read(&mut buffer) {
            Ok(0) => return 0,
            Ok(length) => length,
            Err(error) => {
                let _ = writeln!(errors, "tr: {error}");
                return 1;
            }
        };
        for &byte in &buffer[..length] {
            if delete && source.contains(&byte) {
                continue;
            }
            let translated = translation[usize::from(byte)].unwrap_or(byte);
            if squeeze && previous == Some(translated) && squeeze_set.contains(&translated) {
                continue;
            }
            if let Err(error) = output.write_all(&[translated]) {
                if error.kind() == io::ErrorKind::BrokenPipe {
                    return 0;
                }
                let _ = writeln!(errors, "tr: {error}");
                return 1;
            }
            previous = Some(translated);
        }
    }
}

pub fn tee(
    arguments: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let (append, operands) = match simple_options(arguments, &["-a"]) {
        Ok((flags, operands)) => (flags.iter().any(|flag| flag == "-a"), operands),
        Err(message) => return report(errors, "tee", message),
    };
    let mut status = 0;
    let mut files = Vec::new();
    for operand in operands {
        let path = windows_path(operand);
        let opened = if append {
            OpenOptions::new().create(true).append(true).open(&path)
        } else {
            File::create(&path)
        };
        match opened {
            Ok(file) => files.push((operand, file)),
            Err(error) => {
                let _ = writeln!(errors, "tee: {}: {error}", operand.to_string_lossy());
                status = 1;
            }
        }
    }
    let mut buffer = [0; 16 * 1024];
    loop {
        let length = match input.read(&mut buffer) {
            Ok(0) => return status,
            Ok(length) => length,
            Err(error) => {
                let _ = writeln!(errors, "tee: {error}");
                return 1;
            }
        };
        let chunk = &buffer[..length];
        if let Err(error) = output.write_all(chunk) {
            if error.kind() == io::ErrorKind::BrokenPipe {
                return status;
            }
            let _ = writeln!(errors, "tee: {error}");
            status = 1;
        }
        for (operand, file) in &mut files {
            if let Err(error) = file.write_all(chunk) {
                let _ = writeln!(errors, "tee: {}: {error}", operand.to_string_lossy());
                status = 1;
            }
        }
    }
}

#[derive(Default, Clone, Copy)]
struct Counts {
    lines: u64,
    words: u64,
    bytes: u64,
}

struct Sources {
    values: Vec<Vec<u8>>,
    status: i32,
}

fn read_sources(
    operands: &[&OsStr],
    input: &mut dyn Read,
    errors: &mut dyn Write,
    command: &str,
) -> Sources {
    let operands = if operands.is_empty() {
        vec![OsStr::new("-")]
    } else {
        operands.to_vec()
    };
    let mut values = Vec::new();
    let mut status = 0;
    for operand in operands {
        let mut bytes = Vec::new();
        let result = if operand == "-" {
            input.read_to_end(&mut bytes)
        } else {
            File::open(windows_path(operand)).and_then(|mut file| file.read_to_end(&mut bytes))
        };
        match result {
            Ok(_) => values.push(bytes),
            Err(error) => {
                let _ = writeln!(errors, "{command}: {}: {error}", operand.to_string_lossy());
                status = 1;
            }
        }
    }
    Sources { values, status }
}

fn simple_options<'a>(
    arguments: &'a [OsString],
    supported: &[&str],
) -> Result<(Vec<String>, Vec<&'a OsStr>), String> {
    let mut flags = Vec::new();
    let mut operands = Vec::new();
    let mut options = true;
    for argument in arguments {
        if options && argument == "--" {
            options = false;
        } else if options && argument != "-" && argument.as_encoded_bytes().starts_with(b"-") {
            let flag = argument
                .to_str()
                .ok_or_else(|| format!("unsupported option {}", argument.to_string_lossy()))?;
            if supported.contains(&flag) {
                flags.push(flag.to_string());
            } else {
                return Err(format!("unsupported option {flag}"));
            }
        } else {
            operands.push(argument.as_os_str());
        }
    }
    Ok((flags, operands))
}

type CutOptions<'a> = (u8, Option<Vec<(usize, usize)>>, bool, Vec<&'a OsStr>);

fn cut_options(arguments: &[OsString]) -> Result<CutOptions<'_>, String> {
    let mut delimiter = b'\t';
    let mut selection = None;
    let mut characters = false;
    let mut delimiter_specified = false;
    let mut operands = Vec::new();
    let mut options = true;
    let mut arguments = arguments.iter();
    while let Some(argument) = arguments.next() {
        if options && argument == "--" {
            options = false;
        } else if options && (argument == "-d" || argument == "-f" || argument == "-c") {
            let value = arguments
                .next()
                .ok_or_else(|| format!("option {argument:?} requires an argument"))?;
            match argument.to_str().unwrap_or_default() {
                "-d" => {
                    let bytes = value.as_encoded_bytes();
                    if bytes.len() != 1 {
                        return Err("delimiter must be a single byte".into());
                    }
                    delimiter = bytes[0];
                    delimiter_specified = true;
                }
                "-f" => {
                    if selection.is_some() {
                        return Err("only one of -b, -c or -f may be specified".into());
                    }
                    selection = Some(parse_selection(value)?);
                }
                "-c" => {
                    if selection.is_some() {
                        return Err("only one of -b, -c or -f may be specified".into());
                    }
                    selection = Some(parse_selection(value)?);
                    characters = true;
                }
                _ => unreachable!(),
            }
        } else if options && argument.as_encoded_bytes().starts_with(b"-") {
            return Err(format!("unsupported option {}", argument.to_string_lossy()));
        } else {
            operands.push(argument.as_os_str());
        }
    }
    if characters && delimiter_specified {
        return Err("-d may only be used with -f".into());
    }
    Ok((delimiter, selection, characters, operands))
}

fn parse_selection(value: &OsStr) -> Result<Vec<(usize, usize)>, String> {
    let value = value
        .to_str()
        .ok_or_else(|| "selection must be valid UTF-8".to_string())?;
    let mut selected = Vec::new();
    for part in value.split(',') {
        let (start, end) = match part.split_once('-') {
            Some(("", end)) => (1, parse_position(end)?),
            Some((start, "")) => (parse_position(start)?, usize::MAX),
            Some((start, end)) => (parse_position(start)?, parse_position(end)?),
            None => {
                let position = parse_position(part)?;
                (position, position)
            }
        };
        if end < start {
            return Err("invalid decreasing range".into());
        }
        selected.push((start, end));
    }
    Ok(selected)
}

fn parse_position(value: &str) -> Result<usize, String> {
    let position = value
        .parse::<usize>()
        .map_err(|_| format!("invalid range endpoint: {value}"))?;
    if position == 0 {
        return Err("positions are numbered from 1".into());
    }
    Ok(position)
}

fn selected(position: usize, ranges: &[(usize, usize)]) -> bool {
    ranges
        .iter()
        .any(|(start, end)| (*start..=*end).contains(&position))
}

fn write_selected(
    line: &[u8],
    selected_ranges: &[(usize, usize)],
    output: &mut dyn Write,
) -> io::Result<()> {
    for (index, byte) in line.iter().enumerate() {
        if selected(index + 1, selected_ranges) {
            output.write_all(&[*byte])?;
        }
    }
    Ok(())
}

fn write_fields(
    line: &[u8],
    delimiter: u8,
    selected_ranges: &[(usize, usize)],
    output: &mut dyn Write,
) -> io::Result<()> {
    if !line.contains(&delimiter) {
        return output.write_all(line);
    }
    let mut wrote_field = false;
    for (index, field) in (1..).zip(line.split(|byte| *byte == delimiter)) {
        if selected(index, selected_ranges) {
            if wrote_field {
                output.write_all(&[delimiter])?;
            }
            output.write_all(field)?;
            wrote_field = true;
        }
    }
    Ok(())
}

fn records(bytes: &[u8]) -> Vec<(Vec<u8>, bool)> {
    let mut records = Vec::new();
    let mut start = 0;
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b'\n' {
            records.push((bytes[start..index].to_vec(), true));
            start = index + 1;
        }
    }
    if start < bytes.len() {
        records.push((bytes[start..].to_vec(), false));
    }
    records
}

fn compare_numeric(left: &[u8], right: &[u8]) -> std::cmp::Ordering {
    let left = decimal_key(left);
    let right = decimal_key(right);
    let magnitude = left
        .integer
        .len()
        .cmp(&right.integer.len())
        .then_with(|| left.integer.cmp(&right.integer))
        .then_with(|| compare_fraction(&left.fraction, &right.fraction));
    match (left.negative, right.negative) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        (true, true) => magnitude.reverse(),
        (false, false) => magnitude,
    }
}

struct DecimalKey {
    negative: bool,
    integer: Vec<u8>,
    fraction: Vec<u8>,
}

fn decimal_key(bytes: &[u8]) -> DecimalKey {
    let bytes = bytes
        .iter()
        .copied()
        .skip_while(|byte| matches!(*byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c))
        .collect::<Vec<_>>();
    let mut index = 0;
    let negative = match bytes.first() {
        Some(b'-') => {
            index = 1;
            true
        }
        Some(b'+') => {
            index = 1;
            false
        }
        _ => false,
    };
    let mut integer = Vec::new();
    let mut fraction = Vec::new();
    let mut after_decimal = false;
    let mut has_digit = false;
    while let Some(byte) = bytes.get(index) {
        if byte.is_ascii_digit() {
            has_digit = true;
            if after_decimal {
                fraction.push(*byte);
            } else {
                integer.push(*byte);
            }
        } else if *byte == b'.' && !after_decimal {
            after_decimal = true;
        } else {
            break;
        }
        index += 1;
    }
    if !has_digit {
        return DecimalKey {
            negative: false,
            integer: vec![b'0'],
            fraction: Vec::new(),
        };
    }
    let first_nonzero = integer.iter().position(|byte| *byte != b'0');
    integer = first_nonzero.map_or_else(|| vec![b'0'], |start| integer[start..].to_vec());
    while fraction.last() == Some(&b'0') {
        fraction.pop();
    }
    DecimalKey {
        negative: negative && (integer.as_slice() != b"0" || !fraction.is_empty()),
        integer,
        fraction,
    }
}

fn compare_fraction(left: &[u8], right: &[u8]) -> std::cmp::Ordering {
    for index in 0..left.len().max(right.len()) {
        let left = left.get(index).copied().unwrap_or(b'0');
        let right = right.get(index).copied().unwrap_or(b'0');
        match left.cmp(&right) {
            std::cmp::Ordering::Equal => {}
            order => return order,
        }
    }
    std::cmp::Ordering::Equal
}

fn group_lines(lines: &[Vec<u8>]) -> Vec<(&[u8], usize)> {
    let mut groups = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        let start = index;
        index += 1;
        while index < lines.len() && lines[index] == lines[start] {
            index += 1;
        }
        groups.push((lines[start].as_slice(), index - start));
    }
    groups
}

fn count_stream(input: &mut dyn Read, lines: bool, words: bool) -> io::Result<Counts> {
    let mut counts = Counts::default();
    let mut buffer = [0; 64 * 1024];
    let mut in_word = false;
    loop {
        let length = input.read(&mut buffer)?;
        if length == 0 {
            return Ok(counts);
        }
        let bytes = &buffer[..length];
        counts.bytes += length as u64;
        if lines {
            counts.lines += bytes.iter().filter(|byte| **byte == b'\n').count() as u64;
        }
        if words {
            for byte in bytes {
                let whitespace = matches!(*byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c);
                if !whitespace && !in_word {
                    counts.words += 1;
                }
                in_word = !whitespace;
            }
        }
    }
}

fn selected_counts(counts: Counts, lines: bool, words: bool, bytes: bool) -> Vec<u64> {
    let mut selected = Vec::new();
    if lines {
        selected.push(counts.lines);
    }
    if words {
        selected.push(counts.words);
    }
    if bytes {
        selected.push(counts.bytes);
    }
    selected
}

fn write_counts(
    output: &mut dyn Write,
    counts: Counts,
    lines: bool,
    words: bool,
    bytes: bool,
    width: usize,
    label: Option<&str>,
) -> io::Result<()> {
    let selected = selected_counts(counts, lines, words, bytes);
    for (index, count) in selected.iter().enumerate() {
        if index > 0 {
            output.write_all(b" ")?;
        }
        write!(output, "{count:>width$}")?;
    }
    if let Some(label) = label {
        if !selected.is_empty() {
            output.write_all(b" ")?;
        }
        write!(output, "{label}")?;
    }
    writeln!(output)
}

fn tr_options(arguments: &[OsString]) -> Result<(bool, bool, Vec<String>), String> {
    let mut delete = false;
    let mut squeeze = false;
    let mut sets = Vec::new();
    let mut options = true;
    for argument in arguments {
        if options && argument == "--" {
            options = false;
        } else if options && argument == "-d" {
            delete = true;
        } else if options && argument == "-s" {
            squeeze = true;
        } else if options && argument.as_encoded_bytes().starts_with(b"-") {
            return Err(format!("unsupported option {}", argument.to_string_lossy()));
        } else {
            sets.push(
                argument
                    .to_str()
                    .ok_or_else(|| "character sets must be valid UTF-8".to_string())?
                    .to_string(),
            );
        }
    }
    let valid_count = if delete && squeeze {
        (1..=2).contains(&sets.len())
    } else if delete || squeeze {
        sets.len() == 1
    } else {
        sets.len() == 2
    };
    if !valid_count {
        return Err("invalid number of character sets".into());
    }
    Ok((delete, squeeze, sets))
}

fn expand_set(value: &[u8]) -> Vec<u8> {
    let mut expanded = Vec::new();
    let mut index = 0;
    while index < value.len() {
        if value[index] == b'\\' && index + 1 < value.len() {
            let next = value[index + 1];
            if (b'0'..=b'7').contains(&next) {
                let mut number = 0u16;
                let mut digits = 0;
                while index + 1 < value.len()
                    && digits < 3
                    && (b'0'..=b'7').contains(&value[index + 1])
                {
                    number = number * 8 + u16::from(value[index + 1] - b'0');
                    index += 1;
                    digits += 1;
                }
                expanded.push(number as u8);
                index += 1;
            } else {
                expanded.push(match next {
                    b'n' => b'\n',
                    b'r' => b'\r',
                    b't' => b'\t',
                    other => other,
                });
                index += 2;
            }
        } else if index + 2 < value.len() && value[index + 1] == b'-' {
            let start = value[index];
            let end = value[index + 2];
            if start <= end {
                expanded.extend(start..=end);
            } else {
                expanded.push(start);
                expanded.push(b'-');
                expanded.push(end);
            }
            index += 3;
        } else {
            expanded.push(value[index]);
            index += 1;
        }
    }
    expanded
}

fn report(errors: &mut dyn Write, command: &str, message: impl std::fmt::Display) -> i32 {
    let _ = writeln!(errors, "{command}: {message}");
    2
}
