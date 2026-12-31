use crate::files::windows_path;
use object::{Object, ObjectSection, SectionFlags, elf, pe, read::ReadCache};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};

#[derive(Default)]
struct Options {
    minimum: usize,
    names: bool,
    data_sections: bool,
    whitespace: bool,
    radix: Option<u8>,
    encoding: u8,
    separator: Option<OsString>,
    help: bool,
}

pub fn strings(
    arguments: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let (options, mut files) = match options(arguments) {
        Ok(options) => options,
        Err(error) => {
            let _ = writeln!(errors, "strings: {error}");
            return 1;
        }
    };
    if options.help {
        return i32::from(
            writeln!(
                output,
                "Usage: strings [-adfow] [-n minimum] [-t radix] [-e encoding] [-s separator] [file ...]"
            )
            .is_err(),
        );
    }
    if files.is_empty() {
        files.push(OsStr::new("-"));
    }
    let mut status = 0;
    let mut stdin = BufReader::new(input);
    for file in files {
        let name = file.to_string_lossy();
        let result = if file == "-" {
            scan(&mut stdin, "{standard input}", 0, &options, output)
        } else {
            File::open(windows_path(file)).and_then(|file| scan_file(file, &name, &options, output))
        };
        if let Err(error) = result {
            if error.kind() == io::ErrorKind::BrokenPipe {
                return status;
            }
            let _ = writeln!(errors, "strings: {name}: {error}");
            status = 1;
        }
    }
    status
}

fn options(arguments: &[OsString]) -> Result<(Options, Vec<&OsStr>), String> {
    let mut options = Options {
        minimum: 4,
        encoding: b's',
        ..Options::default()
    };
    let mut files = Vec::new();
    let mut arguments = arguments.iter().map(OsString::as_os_str);
    while let Some(argument) = arguments.next() {
        let Some(text) = argument.to_str() else {
            files.push(argument);
            continue;
        };
        let mut flags = match text {
            "--" => {
                files.extend(arguments);
                break;
            }
            "--help" | "-h" => {
                options.help = true;
                continue;
            }
            "--all" => "a",
            "--data" => "d",
            "--print-file-name" => "f",
            "--include-all-whitespace" => "w",
            "-" => {
                files.push(argument);
                continue;
            }
            _ => match text.strip_prefix('-') {
                Some(flags) => flags,
                None => {
                    files.push(argument);
                    continue;
                }
            },
        };
        let mut value = None;
        if let Some(long) = flags.strip_prefix('-') {
            let (name, attached) = long.split_once('=').unwrap_or((long, ""));
            flags = match name {
                "bytes" => "n",
                "radix" => "t",
                "encoding" => "e",
                "output-separator" => "s",
                _ => return Err(format!("unsupported option {argument:?}")),
            };
            if long.contains('=') {
                value = Some(OsStr::new(attached));
            }
        }
        if flags.bytes().all(|byte| byte.is_ascii_digit()) {
            options.minimum = min_length(flags)?;
            continue;
        }
        for (position, flag) in flags.bytes().enumerate() {
            match flag {
                b'a' => options.data_sections = false,
                b'd' => options.data_sections = true,
                b'f' => options.names = true,
                b'w' => options.whitespace = true,
                b'o' => options.radix = Some(b'o'),
                b'e' | b'n' | b't' | b's' => {
                    let rest = &flags[position + 1..];
                    let value = if rest.is_empty() {
                        value
                            .or_else(|| arguments.next())
                            .ok_or_else(|| format!("{argument:?} requires a value"))?
                    } else {
                        OsStr::new(rest)
                    };
                    let text = value.to_string_lossy();
                    match (flag, text.as_bytes()) {
                        (b'n', _) => options.minimum = min_length(&text)?,
                        (b's', _) => options.separator = Some(value.to_owned()),
                        (b'e', [code @ (b's' | b'S' | b'b' | b'l' | b'B' | b'L')]) => {
                            options.encoding = *code;
                        }
                        (b't', [radix @ (b'o' | b'd' | b'x')]) => options.radix = Some(*radix),
                        _ => return Err(format!("invalid value {value:?} for -{}", flag as char)),
                    }
                    break;
                }
                _ => return Err(format!("unsupported option -{}", flag as char)),
            }
        }
    }
    Ok((options, files))
}

fn min_length(text: &str) -> Result<usize, String> {
    text.parse()
        .ok()
        .filter(|&length| length > 0)
        .ok_or_else(|| format!("invalid minimum string length {text:?}"))
}

fn scan_file(
    mut file: File,
    name: &str,
    options: &Options,
    output: &mut dyn Write,
) -> io::Result<()> {
    if options.data_sections {
        let length = file.metadata()?.len();
        let cache = ReadCache::new(&mut file);
        let mut ranges = Vec::new();
        if let Ok(object) = object::File::parse(&cache) {
            for section in object.sections() {
                let initialized = match section.flags() {
                    SectionFlags::Elf { sh_flags } => sh_flags & u64::from(elf::SHF_ALLOC) != 0,
                    SectionFlags::Coff { characteristics } => {
                        characteristics
                            & (pe::IMAGE_SCN_CNT_CODE | pe::IMAGE_SCN_CNT_INITIALIZED_DATA)
                            != 0
                            && characteristics
                                & (pe::IMAGE_SCN_LNK_REMOVE | pe::IMAGE_SCN_MEM_DISCARDABLE)
                                == 0
                    }
                    _ => false,
                };
                if initialized
                    && let Some((offset, size)) = section.file_range()
                    && size != 0
                    && offset.checked_add(size).is_some_and(|end| end <= length)
                {
                    ranges.push((offset, size));
                }
            }
        }
        if !ranges.is_empty() {
            for (offset, length) in ranges {
                file.seek(SeekFrom::Start(offset))?;
                scan(
                    &mut BufReader::new((&mut file).take(length)),
                    name,
                    offset,
                    options,
                    output,
                )?;
            }
            return Ok(());
        }
        file.rewind()?;
    }
    scan(&mut BufReader::new(file), name, 0, options, output)
}

fn scan(
    input: &mut dyn BufRead,
    name: &str,
    mut offset: u64,
    options: &Options,
    output: &mut dyn Write,
) -> io::Result<()> {
    let width = match options.encoding {
        b'b' | b'l' => 2,
        b'B' | b'L' => 4,
        _ => 1,
    };
    let separator = options
        .separator
        .as_deref()
        .map_or_else(|| "\n".into(), OsStr::to_string_lossy);
    let mut start = 0;
    let mut pending = Vec::new();
    let mut printing = false;
    let mut bytes = [0; 4];
    let mut filled = 0;
    loop {
        let available = input.fill_buf()?;
        if available.is_empty() {
            break;
        }
        for &byte in available {
            bytes[filled] = byte;
            filled += 1;
            offset += 1;
            if filled < width {
                continue;
            }
            let code = match options.encoding {
                b'b' => u32::from(u16::from_be_bytes([bytes[0], bytes[1]])),
                b'l' => u32::from(u16::from_le_bytes([bytes[0], bytes[1]])),
                b'B' => u32::from_be_bytes(bytes),
                b'L' => u32::from_le_bytes(bytes),
                _ => u32::from(bytes[0]),
            };
            let graphical = u8::try_from(code).ok().filter(|&byte| {
                byte == b' '
                    || byte == b'\t'
                    || byte.is_ascii_graphic()
                    || (options.whitespace && matches!(byte, b'\r' | b'\n' | 0x0b | 0x0c))
                    || (options.encoding == b'S' && byte >= 128)
            });
            if let Some(byte) = graphical {
                if printing {
                    output.write_all(&[byte])?;
                } else {
                    if pending.is_empty() {
                        start = offset - width as u64;
                    }
                    pending.push(byte);
                    if pending.len() == options.minimum {
                        if options.names {
                            write!(output, "{name}: ")?;
                        }
                        match options.radix {
                            Some(b'o') => write!(output, "{start:7o} ")?,
                            Some(b'd') => write!(output, "{start:7} ")?,
                            Some(b'x') => write!(output, "{start:7x} ")?,
                            _ => {}
                        }
                        output.write_all(&pending)?;
                        printing = true;
                    }
                }
                filled = 0;
            } else {
                if printing {
                    output.write_all(separator.as_bytes())?;
                    printing = false;
                }
                pending.clear();
                filled = 0;
            }
        }
        let consumed = available.len();
        input.consume(consumed);
    }
    if printing {
        output.write_all(separator.as_bytes())?;
    }
    Ok(())
}
