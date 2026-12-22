use crate::files::{read_row, windows_path};
use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};

#[derive(Clone, Copy, Default, PartialEq)]
enum Format {
    #[default]
    Hex,
    Plain,
    Bits,
    LittleEndian,
    Include,
}

#[derive(Default)]
struct Options {
    format: Format,
    columns: usize,
    group: Option<usize>,
    length: Option<u64>,
    seek: i64,
    display_offset: i64,
    reverse: bool,
    uppercase: bool,
    capitalize: bool,
    autoskip: bool,
    help: bool,
}

pub fn xxd(
    arguments: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let (config, files) = match options(arguments) {
        Ok(options) => options,
        Err(error) => {
            let _ = writeln!(errors, "xxd: {error}");
            return 1;
        }
    };
    if config.help {
        let _ = writeln!(
            output,
            "Usage: xxd [-abCeipru] [-c cols] [-g group] [-l length] [-o offset] [-s offset] [infile [outfile]]"
        );
        return 0;
    }
    let infile = files.first().copied().filter(|file| *file != "-");
    let outfile = files.get(1).copied().filter(|file| *file != "-");
    let mut file_in = if let Some(path) = infile {
        match File::open(windows_path(path)) {
            Ok(file) => Some(file),
            Err(error) => {
                let _ = writeln!(errors, "xxd: {}: {error}", path.to_string_lossy());
                return 2;
            }
        }
    } else {
        None
    };
    let mut file_out = if let Some(path) = outfile {
        match OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(!config.reverse)
            .open(windows_path(path))
        {
            Ok(file) => Some(BufWriter::new(file)),
            Err(error) => {
                let _ = writeln!(errors, "xxd: {}: {error}", path.to_string_lossy());
                return 3;
            }
        }
    } else {
        None
    };
    let mut offset = 0;
    if !config.reverse && config.seek != 0 {
        let seek = if let Some(file) = &mut file_in {
            file.seek(if config.seek < 0 {
                SeekFrom::End(config.seek)
            } else {
                SeekFrom::Start(config.seek as u64)
            })
        } else if config.seek < 0 {
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "negative stdin offset",
            ))
        } else {
            io::copy(&mut input.take(config.seek as u64), &mut io::sink()).and_then(|count| {
                if count == config.seek as u64 {
                    Ok(count)
                } else {
                    Err(io::ErrorKind::UnexpectedEof.into())
                }
            })
        };
        match seek {
            Ok(position) => offset = position,
            Err(_) => {
                let _ = writeln!(errors, "xxd: sorry cannot seek.");
                return 4;
            }
        }
    }
    let input: &mut dyn Read = file_in.as_mut().map_or(input, |file| file);
    let result = if config.reverse {
        if !matches!(config.format, Format::Hex | Format::Plain) {
            let _ = writeln!(errors, "xxd: sorry, cannot revert this type of hexdump");
            return 255;
        }
        reverse(BufReader::new(input), file_out.as_mut(), output, &config)
    } else {
        let output: &mut dyn Write = file_out.as_mut().map_or(output, |file| file);
        let mut input = input.take(config.length.unwrap_or(u64::MAX));
        dump(&mut input, output, infile, offset, &config)
    };
    let result = result.and_then(|()| file_out.as_mut().map_or(Ok(()), Write::flush));
    match result {
        Ok(()) => 0,
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => 0,
        Err(error) => {
            let _ = writeln!(errors, "xxd: {error}");
            1
        }
    }
}

fn options(arguments: &[OsString]) -> Result<(Options, Vec<&OsStr>), String> {
    let mut options = Options::default();
    let mut arguments = arguments.iter().map(OsString::as_os_str);
    let mut files = Vec::new();
    while let Some(argument) = arguments.next() {
        if argument == "--" {
            files.extend(arguments);
            break;
        }
        let Some(flag) = argument.to_str().and_then(|argument| {
            argument
                .strip_prefix("--")
                .or_else(|| argument.strip_prefix('-'))
                .filter(|flag| !flag.is_empty())
        }) else {
            files.push(argument);
            files.extend(arguments);
            break;
        };
        match flag {
            "capitalize" => options.capitalize = true,
            "cols" | "groupsize" | "len" | "seek" | "offset" => {
                let flag = if flag == "offset" {
                    b'o'
                } else {
                    flag.as_bytes()[0]
                };
                number_option(&mut options, flag, "", &mut arguments)?;
            }
            _ => match flag.as_bytes()[0] {
                b'a' => options.autoskip = !options.autoskip,
                b'b' => options.format = Format::Bits,
                b'C' => options.capitalize = true,
                b'e' => options.format = Format::LittleEndian,
                b'i' => options.format = Format::Include,
                b'p' => options.format = Format::Plain,
                b'r' => options.reverse = true,
                b'u' => options.uppercase = true,
                b'h' => options.help = true,
                key @ (b'c' | b'g' | b'l' | b's' | b'o') => {
                    number_option(&mut options, key, &flag[1..], &mut arguments)?;
                }
                _ => return Err(format!("unsupported option {argument:?}")),
            },
        }
    }
    if files.len() > 2 {
        return Err("expected at most two file operands".into());
    }
    if options.columns == 0 {
        options.columns = match options.format {
            Format::Bits => 6,
            Format::Plain => 30,
            Format::Include => 12,
            _ => 16,
        };
    }
    if options.columns > 256 {
        return Err("invalid number of columns (expected 1 through 256)".into());
    }
    let group = options.group.unwrap_or(match options.format {
        Format::Bits => 1,
        Format::LittleEndian => 4,
        _ => 2,
    });
    if options.format == Format::LittleEndian
        && group != 0
        && group <= options.columns
        && !group.is_power_of_two()
    {
        return Err("number of octets per group must be a power of 2 with -e.".into());
    }
    options.group = Some(if group == 0 || group > options.columns {
        options.columns
    } else {
        group
    });
    Ok((options, files))
}

fn number_option<'a>(
    options: &mut Options,
    flag: u8,
    attached: &str,
    arguments: &mut impl Iterator<Item = &'a OsStr>,
) -> Result<(), String> {
    let text = if attached.is_empty() {
        arguments.next().and_then(OsStr::to_str).unwrap_or_default()
    } else {
        attached
    };
    let number = text.trim_start_matches('+');
    let negative = number.starts_with('-');
    let number = number.trim_start_matches('-');
    let parsed = if let Some(hex) = number
        .strip_prefix("0x")
        .or_else(|| number.strip_prefix("0X"))
    {
        i64::from_str_radix(hex, 16)
    } else if number.starts_with('0') {
        i64::from_str_radix(number, 8)
    } else {
        number.parse()
    };
    let number = parsed.map_err(|_| format!("invalid value {text:?} for -{}", flag as char))?;
    let number = if negative { -number } else { number };
    match flag {
        b'c' if number >= 0 => options.columns = number as usize,
        b'g' => options.group = Some(number.max(0) as usize),
        b'l' => options.length = u64::try_from(number).ok(),
        b's' => options.seek = number,
        b'o' => options.display_offset = number,
        _ => return Err(format!("invalid value {text:?} for -{}", flag as char)),
    }
    Ok(())
}

fn dump(
    input: &mut dyn Read,
    output: &mut dyn Write,
    infile: Option<&OsStr>,
    mut offset: u64,
    options: &Options,
) -> io::Result<()> {
    let name = infile
        .filter(|_| options.format == Format::Include)
        .map(|name| {
            let bytes = name.as_encoded_bytes();
            let prefix = if bytes.first().is_some_and(u8::is_ascii_digit) {
                "__"
            } else {
                ""
            };
            let mut result = prefix.to_owned();
            result.extend(bytes.iter().map(|&byte| match byte {
                byte if !byte.is_ascii_alphanumeric() => '_',
                byte if options.capitalize => byte.to_ascii_uppercase() as char,
                byte => byte as char,
            }));
            result
        });
    if let Some(name) = &name {
        writeln!(output, "unsigned char {name}[] = {{")?;
    }
    let mut buffer = vec![0; options.columns];
    let mut count = 0;
    let mut zeros = 0;
    let mut second_zero = Vec::new();
    let mut last_zero = Vec::new();
    loop {
        let length = read_row(input, &mut buffer)?;
        if length == 0 {
            if zeros > 3 {
                output.write_all(b"*\n")?;
            }
            if zeros == 3 {
                output.write_all(&second_zero)?;
            }
            if zeros >= 2 {
                output.write_all(&last_zero)?;
            }
            break;
        }
        let bytes = &buffer[..length];
        match options.format {
            Format::Plain => {
                for &byte in bytes {
                    output.write_all(&hex_byte(byte, options.uppercase))?;
                }
                output.write_all(b"\n")?;
            }
            Format::Include => {
                output.write_all(if count == 0 { b"  " } else { b",\n  " })?;
                for (index, &byte) in bytes.iter().enumerate() {
                    if index != 0 {
                        output.write_all(b", ")?;
                    }
                    output.write_all(if options.uppercase { b"0X" } else { b"0x" })?;
                    output.write_all(&hex_byte(byte, options.uppercase))?;
                }
            }
            _ => {
                let address = offset.wrapping_add_signed(options.display_offset) as u32;
                let row = dump_row(bytes, address, options);
                if options.autoskip
                    && length == options.columns
                    && bytes.iter().all(|&byte| byte == 0)
                {
                    zeros += 1;
                    if zeros == 1 {
                        output.write_all(&row)?;
                    } else {
                        if zeros == 2 {
                            second_zero.clone_from(&row);
                        }
                        last_zero = row;
                    }
                } else {
                    if zeros == 2 {
                        output.write_all(&last_zero)?;
                    } else if zeros > 2 {
                        output.write_all(b"*\n")?;
                    }
                    zeros = 0;
                    output.write_all(&row)?;
                }
            }
        }
        offset += length as u64;
        count += length;
    }
    if options.format == Format::Include && count != 0 {
        writeln!(output)?;
    }
    if let Some(name) = name {
        let suffix = if options.capitalize { "LEN" } else { "len" };
        writeln!(output, "}};\nunsigned int {name}_{suffix} = {count};")?;
    }
    Ok(())
}

fn dump_row(bytes: &[u8], address: u32, options: &Options) -> Vec<u8> {
    let group = options.group.unwrap_or(1);
    let bits = options.format == Format::Bits;
    let digit_count = if bits { 8 } else { 2 };
    let ascii_start = 12 + digit_count * options.columns + (options.columns - 1) / group;
    let mut row = vec![b' '; ascii_start + bytes.len() + 1];
    row[..9].copy_from_slice(format!("{address:08x}:").as_bytes());
    for (index, &byte) in bytes.iter().enumerate() {
        let column = if options.format == Format::LittleEndian {
            index ^ (group - 1)
        } else {
            index
        };
        let start = 10 + digit_count * column + column / group;
        if bits {
            row[start..start + 8].copy_from_slice(format!("{byte:08b}").as_bytes());
        } else if start + 2 <= row.len() {
            row[start..start + 2].copy_from_slice(&hex_byte(byte, options.uppercase));
        }
    }
    for (index, &byte) in bytes.iter().enumerate() {
        row[ascii_start + index] = if (32..127).contains(&byte) {
            byte
        } else {
            b'.'
        };
    }
    let end = row.len() - 1;
    row[end] = b'\n';
    row
}

fn reverse(
    mut input: impl BufRead,
    mut file: Option<&mut BufWriter<File>>,
    output: &mut dyn Write,
    options: &Options,
) -> io::Result<()> {
    let mut offset = 0_u64;
    let mut row = Vec::new();
    let mut pending = None;
    while input.read_until(b'\n', &mut row)? != 0 {
        let mut digits = row.as_slice();
        let mut limit = usize::MAX;
        if options.format == Format::Hex {
            let Some(colon) = row.iter().position(|&byte| byte == b':') else {
                row.clear();
                continue;
            };
            let address = std::str::from_utf8(&row[..colon])
                .ok()
                .and_then(|text| u64::from_str_radix(text.trim(), 16).ok())
                .and_then(|address| address.checked_add_signed(options.seek));
            let Some(address) = address else {
                row.clear();
                continue;
            };
            if let Some(file) = &mut file {
                file.seek(SeekFrom::Start(address))?;
            } else if let Some(gap) = address.checked_sub(offset) {
                io::copy(&mut io::repeat(0).take(gap), output)?;
            } else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "cannot seek backwards",
                ));
            }
            offset = address;
            digits = &row[colon + 1..];
            if digits.starts_with(b" ") {
                digits = &digits[1..];
            }
            if let Some(end) = digits.windows(2).position(|pair| pair == b"  ") {
                digits = &digits[..end];
            }
            limit = options.columns;
            pending = None;
        }
        let destination: &mut dyn Write = file.as_deref_mut().map_or(&mut *output, |file| file);
        for &byte in digits {
            if limit == 0 {
                break;
            }
            if let Some(nibble) = (byte as char).to_digit(16) {
                if let Some(high) = pending.take() {
                    destination.write_all(&[high << 4 | nibble as u8])?;
                    offset += 1;
                    limit -= 1;
                } else {
                    pending = Some(nibble as u8);
                }
            } else if !byte.is_ascii_whitespace() {
                pending = None;
            }
        }
        row.clear();
    }
    Ok(())
}

fn hex_byte(byte: u8, uppercase: bool) -> [u8; 2] {
    let alphabet = if uppercase {
        b"0123456789ABCDEF"
    } else {
        b"0123456789abcdef"
    };
    [
        alphabet[(byte >> 4) as usize],
        alphabet[(byte & 15) as usize],
    ]
}
