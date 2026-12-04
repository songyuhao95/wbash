use crate::files::windows_path;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};

#[derive(Default)]
struct Options {
    print_bytes: bool,
    verbose: bool,
    quiet: bool,
    skip: [u64; 2],
    limit: Option<u64>,
}

pub fn cmp(
    arguments: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let (options, names) = match parse_arguments(arguments, output) {
        Ok(Some(parsed)) => parsed,
        Ok(None) => return 0,
        Err(error) => {
            let _ = writeln!(errors, "cmp: {error}");
            return 2;
        }
    };
    let quiet = options.quiet;
    let [left_name, right_name] = names;
    let open = |name: &OsStr| {
        File::open(windows_path(name)).map_err(|error| {
            io::Error::new(error.kind(), format!("{}: {error}", name.to_string_lossy()))
        })
    };
    let result = match (left_name == "-", right_name == "-") {
        (true, true) if options.skip[0] == options.skip[1] => Ok(0),
        (true, true) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "cannot use two different offsets on standard input",
        )),
        (true, false) => open(right_name)
            .and_then(|mut right| compare([input, &mut right], names, options, output, errors)),
        (false, true) => open(left_name)
            .and_then(|mut left| compare([&mut left, input], names, options, output, errors)),
        (false, false) => (|| {
            let mut left = open(left_name)?;
            if left_name == right_name && options.skip[0] == options.skip[1] {
                return Ok(0);
            }
            let mut right = open(right_name)?;
            compare([&mut left, &mut right], names, options, output, errors)
        })(),
    };
    result.unwrap_or_else(|error| {
        if !quiet {
            let _ = writeln!(errors, "cmp: {error}");
        }
        2
    })
}

type Invocation<'a> = Option<(Options, [&'a OsStr; 2])>;

fn parse_arguments<'a>(
    arguments: &'a [OsString],
    output: &mut dyn Write,
) -> Result<Invocation<'a>, String> {
    let mut options = Options::default();
    let mut operands = Vec::new();
    let mut arguments = arguments.iter();
    let mut parse_options = true;
    while let Some(argument) = arguments.next() {
        let text = argument.to_string_lossy();
        if !parse_options || !text.starts_with('-') || text == "-" {
            operands.push(argument.as_os_str());
            continue;
        }
        if text == "--" {
            parse_options = false;
            continue;
        }
        if text == "--help" {
            writeln!(
                output,
                "Usage: cmp [OPTION]... FILE1 [FILE2 [SKIP1 [SKIP2]]]"
            )
            .map_err(|error| error.to_string())?;
            return Ok(None);
        }
        if text.starts_with("--") {
            let (name, attached) = text
                .split_once('=')
                .map_or((text.as_ref(), None), |(name, value)| (name, Some(value)));
            let option = match name {
                "--print-bytes" => 'b',
                "--verbose" => 'l',
                "--quiet" | "--silent" => 's',
                "--ignore-initial" => 'i',
                "--bytes" => 'n',
                _ => return Err(format!("unrecognized option '{name}'")),
            };
            if attached.is_some() && !matches!(option, 'i' | 'n') {
                return Err(format!("option '{name}' does not take an argument"));
            }
            set_option(&mut options, option, attached, &mut arguments)?;
        } else {
            let switches = &text[1..];
            for (index, option) in switches.char_indices() {
                if matches!(option, 'i' | 'n') {
                    let remaining = &switches[index + 1..];
                    let attached = (!remaining.is_empty()).then_some(remaining);
                    set_option(&mut options, option, attached, &mut arguments)?;
                    break;
                }
                set_option(&mut options, option, None, &mut arguments)?;
            }
        }
    }
    if options.verbose && options.quiet {
        return Err("options '-l' and '-s' are incompatible".into());
    }
    let (first, second, offsets) = match operands.as_slice() {
        [] => return Err("missing operand".into()),
        [first] => (*first, OsStr::new("-"), &[][..]),
        [first, second, offsets @ ..] if offsets.len() <= 2 => (*first, *second, offsets),
        [..] => return Err("too many operands".into()),
    };
    for (skip, operand) in options.skip.iter_mut().zip(offsets) {
        *skip = (*skip).max(parse_count(&operand.to_string_lossy())?);
    }
    Ok(Some((options, [first, second])))
}

fn set_option<'a>(
    options: &mut Options,
    option: char,
    attached: Option<&str>,
    arguments: &mut impl Iterator<Item = &'a OsString>,
) -> Result<(), String> {
    match option {
        'b' => options.print_bytes = true,
        'l' => options.verbose = true,
        's' => options.quiet = true,
        'n' | 'i' => {
            let value = attached
                .or_else(|| arguments.next().and_then(|argument| argument.to_str()))
                .ok_or_else(|| format!("option '-{option}' requires an argument"))?;
            if option == 'n' {
                let limit = parse_count(value)?;
                options.limit = Some(options.limit.map_or(limit, |old| old.min(limit)));
            } else {
                let (left, right) = value.split_once(':').unwrap_or((value, value));
                options.skip[0] = options.skip[0].max(parse_count(left)?);
                options.skip[1] = options.skip[1].max(parse_count(right)?);
            }
        }
        _ => return Err(format!("invalid option -- '{option}'")),
    }
    Ok(())
}

fn parse_count(value: &str) -> Result<u64, String> {
    let digits = value.trim_start_matches('+');
    let end = digits
        .find(|character: char| !character.is_ascii_digit())
        .unwrap_or(digits.len());
    let (number, suffix) = digits.split_at(end);
    let multiplier: u64 = match suffix {
        "" => 1,
        "kB" => 1_000,
        "K" | "KiB" => 1_024,
        "MB" => 1_000_000,
        "M" | "MiB" => 1_048_576,
        "GB" => 1_000_000_000,
        "G" | "GiB" => 1_073_741_824,
        _ => return Err(format!("invalid count '{value}'")),
    };
    number
        .parse::<u64>()
        .ok()
        .and_then(|count| count.checked_mul(multiplier))
        .ok_or_else(|| format!("invalid count '{value}'"))
}

fn compare(
    streams: [&mut dyn Read; 2],
    names: [&OsStr; 2],
    options: Options,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> io::Result<i32> {
    let [mut left, mut right] = streams.map(BufReader::new);
    let [left_name, right_name] = names.map(OsStr::to_string_lossy);
    io::copy(&mut left.by_ref().take(options.skip[0]), &mut io::sink())?;
    io::copy(&mut right.by_ref().take(options.skip[1]), &mut io::sink())?;

    let mut position = 0;
    let mut line = 1;
    let mut at_line_start = true;
    let mut different = false;
    let limit = options.limit.unwrap_or(u64::MAX);
    while position < limit {
        let first = left.fill_buf()?;
        let second = right.fill_buf()?;
        let len = first
            .len()
            .min(second.len())
            .min((limit - position).try_into().unwrap_or(usize::MAX));
        if len == 0 {
            if first.is_empty() != second.is_empty() {
                different = true;
                if !options.quiet {
                    let name = if first.is_empty() {
                        &left_name
                    } else {
                        &right_name
                    };
                    if position == 0 {
                        writeln!(errors, "cmp: EOF on {name} which is empty")?;
                    } else if options.verbose {
                        writeln!(errors, "cmp: EOF on {name} after byte {position}")?;
                    } else if at_line_start {
                        writeln!(
                            errors,
                            "cmp: EOF on {name} after byte {position}, line {}",
                            line - 1
                        )?;
                    } else {
                        writeln!(
                            errors,
                            "cmp: EOF on {name} after byte {position}, in line {line}"
                        )?;
                    }
                }
            }
            break;
        }
        for (&first, &second) in first[..len].iter().zip(&second[..len]) {
            position += 1;
            if first != second {
                different = true;
                if options.quiet {
                    return Ok(1);
                }
                if options.verbose {
                    if options.print_bytes {
                        writeln!(
                            output,
                            "{position} {first:3o} {:<4} {second:3o} {}",
                            byte_name(first),
                            byte_name(second)
                        )?;
                    } else {
                        writeln!(output, "{position} {first:3o} {second:3o}")?;
                    }
                } else {
                    if options.print_bytes {
                        writeln!(
                            output,
                            "{left_name} {right_name} differ: byte {position}, line {line} is {first:3o} {} {second:3o} {}",
                            byte_name(first),
                            byte_name(second)
                        )?;
                    } else {
                        writeln!(
                            output,
                            "{left_name} {right_name} differ: char {position}, line {line}"
                        )?;
                    }
                    return Ok(1);
                }
            }
            at_line_start = first == b'\n';
            line += u64::from(at_line_start);
        }
        left.consume(len);
        right.consume(len);
    }
    Ok(i32::from(different))
}

fn byte_name(byte: u8) -> String {
    match byte {
        0..=31 => format!("^{}", char::from(byte + b'@')),
        32..=126 => char::from(byte).to_string(),
        127 => "^?".into(),
        _ => format!("M-{}", byte_name(byte - 128)),
    }
}
