use crate::files::windows_path;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::Path;

#[derive(Clone, Copy, Default)]
struct Options {
    to_dos: bool,
    force: bool,
    quiet: bool,
    keep_date: bool,
    keep_utf16: bool,
    keep_bom: bool,
    add_bom: bool,
    double_newline: bool,
}

impl Options {
    fn program(self) -> &'static str {
        if self.to_dos { "unix2dos" } else { "dos2unix" }
    }

    fn format(self) -> &'static str {
        if self.to_dos { "DOS" } else { "Unix" }
    }
}

struct Job<'a> {
    input: &'a OsStr,
    output: Option<&'a OsStr>,
    options: Options,
}

enum Conversion {
    Converted,
    Binary(u16, u64),
    Skipped(&'static str),
}

pub fn dos2unix(
    arguments: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    run(false, arguments, input, output, errors)
}

pub fn unix2dos(
    arguments: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    run(true, arguments, input, output, errors)
}

fn run(
    to_dos: bool,
    arguments: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let mut options = Options {
        to_dos,
        keep_bom: to_dos,
        ..Options::default()
    };
    let program = options.program();
    let mut jobs = Vec::new();
    let mut pending = None;
    let mut new_file = false;
    let mut parse_options = true;
    for argument in arguments {
        let flag = argument
            .to_str()
            .filter(|flag| parse_options && flag.starts_with('-') && *flag != "-");
        match flag {
            Some("--") => parse_options = false,
            Some("-h" | "--help") => {
                return i32::from(
                    writeln!(
                        output,
                        "Usage: {program} [options] [FILE ...] [-n INFILE OUTFILE ...]"
                    )
                    .is_err(),
                );
            }
            Some("-n" | "--newfile" | "-o" | "--oldfile") => {
                if pending.is_some() {
                    let _ = writeln!(errors, "{program}: missing output file after -n");
                    return 1;
                }
                new_file = matches!(flag, Some("-n" | "--newfile"));
            }
            Some("-ascii") => {}
            Some(flag) => {
                let flags = match flag {
                    "--force" => "f",
                    "--safe" => "s",
                    "--quiet" => "q",
                    "--keepdate" => "k",
                    "--keep-bom" => "b",
                    "--remove-bom" => "r",
                    "--add-bom" => "m",
                    "--keep-utf16" => "u",
                    "--newline" => "l",
                    _ => &flag[1..],
                };
                for option in flags.chars() {
                    match option {
                        'f' => options.force = true,
                        's' => options.force = false,
                        'q' => options.quiet = true,
                        'k' => options.keep_date = true,
                        'b' => {
                            options.keep_bom = true;
                            options.add_bom = false;
                        }
                        'r' => {
                            options.keep_bom = false;
                            options.add_bom = false;
                        }
                        'm' => options.add_bom = true,
                        'u' => options.keep_utf16 = true,
                        'l' => options.double_newline = true,
                        _ => {
                            let _ = writeln!(errors, "{program}: unsupported option {flag}");
                            return 1;
                        }
                    }
                }
            }
            None if new_file => {
                if let Some(source) = pending.take() {
                    jobs.push(Job {
                        input: source,
                        output: Some(argument),
                        options,
                    });
                } else {
                    pending = Some(argument.as_os_str());
                }
            }
            None => jobs.push(Job {
                input: argument,
                output: None,
                options,
            }),
        }
    }
    if pending.is_some() {
        let _ = writeln!(errors, "{program}: missing output file after -n");
        return 1;
    }
    if jobs.is_empty() {
        return report(
            options,
            "stdin",
            convert(input, output, options),
            errors,
            true,
        );
    }
    let mut status = 0;
    for job in jobs {
        let result = convert_file(&job);
        if matches!(result, Ok(Conversion::Converted)) && !job.options.quiet {
            if let Some(target) = job.output {
                let _ = writeln!(
                    errors,
                    "{program}: converting file {} to file {} in {} format...",
                    job.input.to_string_lossy(),
                    target.to_string_lossy(),
                    options.format()
                );
            } else {
                let _ = writeln!(
                    errors,
                    "{program}: converting file {} to {} format...",
                    job.input.to_string_lossy(),
                    options.format()
                );
            }
        }
        status |= report(
            job.options,
            &job.input.to_string_lossy(),
            result,
            errors,
            false,
        );
    }
    status
}

fn report(
    options: Options,
    name: &str,
    result: io::Result<Conversion>,
    errors: &mut dyn Write,
    filter: bool,
) -> i32 {
    let program = options.program();
    match result {
        Ok(Conversion::Converted) => 0,
        Ok(Conversion::Binary(byte, line)) => {
            if !options.quiet {
                let _ = writeln!(
                    errors,
                    "{program}: Binary symbol 0x{byte:02X} found at line {line}"
                );
                let _ = writeln!(errors, "{program}: Skipping binary file {name}");
            }
            i32::from(filter)
        }
        Ok(Conversion::Skipped(kind)) => {
            if !options.quiet {
                let _ = writeln!(errors, "{program}: Skipping {name}, {kind}.");
            }
            0
        }
        Err(error) => {
            if !options.quiet {
                let _ = writeln!(errors, "{program}: {name}: {error}");
            }
            1
        }
    }
}

fn convert_file(job: &Job<'_>) -> io::Result<Conversion> {
    let source = windows_path(job.input);
    let target = job.output.map_or_else(|| source.clone(), windows_path);
    let metadata = fs::symlink_metadata(&source)?;
    if metadata.is_symlink() {
        return Ok(Conversion::Skipped("symbolic link"));
    }
    if !metadata.is_file() {
        return Ok(Conversion::Skipped("not a regular file"));
    }
    let parent = target
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut input = File::open(&source)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    let result = convert(&mut input, temporary.as_file_mut(), job.options)?;
    if matches!(result, Conversion::Converted) {
        if job.options.keep_date {
            temporary.as_file().set_times(
                fs::FileTimes::new()
                    .set_accessed(metadata.accessed()?)
                    .set_modified(metadata.modified()?),
            )?;
        }
        temporary
            .as_file()
            .set_permissions(metadata.permissions())?;
        drop(input);
        temporary.persist(target).map_err(|error| error.error)?;
    }
    Ok(result)
}

#[derive(Clone, Copy)]
enum Encoding {
    Bytes,
    Utf8,
    Utf16Le,
    Utf16Be,
}

impl Encoding {
    fn prefix(self) -> &'static [u8] {
        match self {
            Self::Bytes => &[],
            Self::Utf8 => b"\xef\xbb\xbf",
            Self::Utf16Le => b"\xff\xfe",
            Self::Utf16Be => b"\xfe\xff",
        }
    }

    fn utf16(self) -> bool {
        matches!(self, Self::Utf16Le | Self::Utf16Be)
    }

    fn read_unit(
        self,
        bytes: &mut impl Iterator<Item = io::Result<u8>>,
    ) -> io::Result<Option<u16>> {
        let Some(first) = bytes.next().transpose()? else {
            return Ok(None);
        };
        if !self.utf16() {
            return Ok(Some(first.into()));
        }
        let second = bytes.next().transpose()?.ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "incomplete UTF-16 code unit")
        })?;
        Ok(Some(if matches!(self, Self::Utf16Le) {
            u16::from_le_bytes([first, second])
        } else {
            u16::from_be_bytes([first, second])
        }))
    }
}

fn convert(
    input: &mut dyn Read,
    output: &mut dyn Write,
    options: Options,
) -> io::Result<Conversion> {
    let mut prefix = Vec::with_capacity(3);
    (&mut *input).take(3).read_to_end(&mut prefix)?;
    let source = [Encoding::Utf8, Encoding::Utf16Le, Encoding::Utf16Be]
        .into_iter()
        .find(|encoding| prefix.starts_with(encoding.prefix()))
        .unwrap_or(Encoding::Bytes);
    let mut bytes =
        BufReader::new(io::Cursor::new(&prefix[source.prefix().len()..]).chain(input)).bytes();
    let mut units = std::iter::from_fn(|| source.read_unit(&mut bytes).transpose()).peekable();
    let target = if source.utf16() && options.keep_utf16 {
        source
    } else {
        Encoding::Utf8
    };
    let mut output = BufWriter::new(output);
    if options.add_bom || (options.keep_bom && !source.prefix().is_empty()) {
        output.write_all(target.prefix())?;
    }
    let mut line = 1;
    let mut utf16 = [0; 2];
    let raw = !source.utf16() || target.utf16();
    while let Some(unit) = units.next() {
        let unit = unit?;
        if !options.force && matches!(unit, 0..=8 | 11 | 14..=31) {
            output.flush()?;
            return Ok(Conversion::Binary(unit, line));
        }
        let pair = unit == 13 && matches!(units.peek(), Some(Ok(10)));
        if pair {
            units.next();
        }
        if pair || unit == 10 {
            let repeat = if options.double_newline && pair != options.to_dos {
                2
            } else {
                1
            };
            for _ in 0..repeat {
                if options.to_dos {
                    write_unit(&mut output, target, 13)?;
                }
                write_unit(&mut output, target, 10)?;
            }
            line += 1;
        } else if unit == 13 && options.to_dos {
            write_unit(&mut output, target, unit)?;
            if matches!(units.peek(), Some(Ok(13))) {
                units.next();
                write_unit(&mut output, target, 13)?;
            }
        } else if raw {
            write_unit(&mut output, target, unit)?;
        } else {
            utf16[0] = unit;
            let length = if (0xD800..=0xDBFF).contains(&unit) {
                utf16[1] = units.next().transpose()?.ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        "incomplete UTF-16 surrogate pair",
                    )
                })?;
                2
            } else {
                1
            };
            let character = char::decode_utf16(utf16[..length].iter().copied())
                .next()
                .unwrap()
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            output.write_all(character.encode_utf8(&mut [0; 4]).as_bytes())?;
        }
    }
    output.flush()?;
    Ok(Conversion::Converted)
}

fn write_unit(output: &mut dyn Write, encoding: Encoding, unit: u16) -> io::Result<()> {
    match encoding {
        Encoding::Utf16Le => output.write_all(&unit.to_le_bytes()),
        Encoding::Utf16Be => output.write_all(&unit.to_be_bytes()),
        _ => output.write_all(&[unit as u8]),
    }
}
