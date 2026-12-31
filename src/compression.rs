use crate::files::windows_path;
use bzip2::{Compression as BzCompression, read::MultiBzDecoder, write::BzEncoder};
use flate2::{Compression, GzBuilder, read::MultiGzDecoder};
use lzma_rust2::{CheckType, XzOptions, XzReader, XzWriter};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Default)]
enum Operation {
    #[default]
    Compress,
    Decompress,
    Test,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Gzip,
    Bzip2,
    Xz,
}

impl Format {
    fn suffix(self) -> &'static str {
        match self {
            Self::Gzip => ".gz",
            Self::Bzip2 => ".bz2",
            Self::Xz => ".xz",
        }
    }

    fn signature(self) -> &'static [u8] {
        match self {
            Self::Gzip => b"\x1f\x8b",
            Self::Bzip2 => b"BZh",
            Self::Xz => b"\xfd7zXZ\0",
        }
    }
}

struct Options {
    format: Format,
    operation: Operation,
    stdout: bool,
    keep: bool,
    force: bool,
    quiet: bool,
    suppress_errors: bool,
    no_warn: bool,
    verbose: bool,
    store_header: bool,
    level: u32,
    suffix: String,
    xz_check: CheckType,
    single_stream: bool,
}

pub fn run(
    name: &str,
    args: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let (format, operation, stdout) = match name {
        "gzip" => (Format::Gzip, Operation::Compress, false),
        "gunzip" => (Format::Gzip, Operation::Decompress, false),
        "zcat" => (Format::Gzip, Operation::Decompress, true),
        "bzip2" => (Format::Bzip2, Operation::Compress, false),
        "bunzip2" => (Format::Bzip2, Operation::Decompress, false),
        "bzcat" => (Format::Bzip2, Operation::Decompress, true),
        "xz" => (Format::Xz, Operation::Compress, false),
        "unxz" => (Format::Xz, Operation::Decompress, false),
        "xzcat" => (Format::Xz, Operation::Decompress, true),
        _ => unreachable!(),
    };
    let mut options = Options {
        format,
        operation,
        stdout,
        keep: false,
        force: false,
        quiet: false,
        suppress_errors: false,
        no_warn: false,
        verbose: false,
        store_header: true,
        level: if format == Format::Bzip2 { 9 } else { 6 },
        suffix: format.suffix().into(),
        xz_check: CheckType::Crc64,
        single_stream: false,
    };
    let operands = match parse(name, args, &mut options, output, errors) {
        Ok(Some(operands)) => operands,
        Ok(None) => return 0,
        Err(error) => {
            let _ = writeln!(errors, "{name}: {error}");
            return 1;
        }
    };
    let mut status = 0;
    for operand in operands {
        let result = if operand == "-" {
            transcode(&options, input, output, None)
        } else {
            process_file(operand, &options, output, errors)
        };
        let label = if operand == "-" {
            "stdin".into()
        } else {
            operand.to_string_lossy()
        };
        match result {
            Ok(()) if options.verbose => {
                let message = if matches!(options.operation, Operation::Test) {
                    "ok"
                } else {
                    "done"
                };
                let _ = writeln!(errors, "  {label}: {message}");
            }
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => break,
            Err(error) => {
                let warning = match format {
                    Format::Gzip => matches!(
                        error.kind(),
                        io::ErrorKind::AlreadyExists | io::ErrorKind::Unsupported
                    ),
                    Format::Xz => error.kind() == io::ErrorKind::Unsupported,
                    Format::Bzip2 => false,
                };
                if !options.suppress_errors && (!warning || !options.quiet) {
                    let _ = writeln!(errors, "{name}: {label}: {error}");
                }
                let code = if warning {
                    if options.no_warn || format == Format::Gzip && options.quiet {
                        0
                    } else {
                        2
                    }
                } else if format == Format::Bzip2
                    && (error.kind() == io::ErrorKind::UnexpectedEof
                        || error
                            .get_ref()
                            .and_then(|error| error.downcast_ref::<bzip2::Error>())
                            .is_some_and(|error| {
                                matches!(error, bzip2::Error::Data | bzip2::Error::DataMagic)
                            }))
                {
                    2
                } else {
                    1
                };
                status = match format {
                    Format::Bzip2 => status.max(code),
                    _ if status == 1 || code == 1 => 1,
                    _ => status.max(code),
                };
            }
        }
    }
    status
}

pub fn zgrep(
    args: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    crate::grep::grep_input(
        "zgrep",
        args,
        crate::grep::Input::Stream(input),
        output,
        errors,
        Some(|source| decoder(source, true)),
    )
}

fn parse<'a>(
    name: &str,
    args: &'a [OsString],
    options: &mut Options,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> Result<Option<Vec<&'a OsStr>>, String> {
    let mut operands = Vec::new();
    let mut remaining = args.iter();
    let mut parse_options = true;
    while let Some(arg) = remaining.next() {
        let text = arg.to_string_lossy();
        if !parse_options || !text.starts_with('-') || text == "-" {
            operands.push(arg.as_os_str());
            continue;
        }
        if text == "--" {
            parse_options = false;
            continue;
        }
        if options.format == Format::Xz {
            match text.as_ref() {
                "--single-stream" => {
                    options.single_stream = true;
                    continue;
                }
                "--no-sparse" => continue,
                _ => {}
            }
        }
        if text == "--help"
            || text == "-h"
            || options.format == Format::Xz && matches!(text.as_ref(), "-H" | "--long-help")
        {
            let flags = match options.format {
                Format::Gzip => "cdfknt123456789",
                Format::Bzip2 => "cdfkqtvz123456789",
                Format::Xz => "cdfkqtvz0123456789",
            };
            let usage = format!("Usage: {name} [-{flags}] [FILE]...");
            if options.format == Format::Bzip2 {
                writeln!(errors, "{usage}")
            } else {
                writeln!(output, "{usage}")
            }
            .map_err(|error| error.to_string())?;
            return Ok(None);
        }
        let (flags, attached) = if text.starts_with("--") {
            let (flag, value) = text
                .split_once('=')
                .map_or((text.as_ref(), None), |(flag, value)| (flag, Some(value)));
            let mapped = match flag {
                "--stdout" | "--to-stdout" => "c",
                "--decompress" | "--uncompress" => "d",
                "--compress" if options.format != Format::Gzip => "z",
                "--test" => "t",
                "--force" => "f",
                "--keep" => "k",
                "--quiet" | "--silent" => "q",
                "--no-name" => "n",
                "--name" => "N",
                "--fast" => "1",
                "--best" => "9",
                "--suffix" if options.format != Format::Bzip2 => "S",
                "--check" if options.format == Format::Xz => "C",
                "--format" if options.format == Format::Xz => "F",
                "--no-warn" if options.format == Format::Xz => "Q",
                "--version" => "V",
                "--verbose" if options.format != Format::Gzip => "v",
                _ => return Err(format!("unrecognized option '{flag}'")),
            };
            if value.is_some() && !matches!(mapped, "S" | "C" | "F") {
                return Err(format!("option '{flag}' does not take an argument"));
            }
            (mapped, value)
        } else {
            (&text[1..], None)
        };
        for (index, flag) in flags.char_indices() {
            match flag {
                'c' => options.stdout = true,
                'd' => options.operation = Operation::Decompress,
                'z' if options.format != Format::Gzip => options.operation = Operation::Compress,
                't' => options.operation = Operation::Test,
                'f' => options.force = true,
                'k' => options.keep = true,
                'q' => {
                    options.suppress_errors |= options.format == Format::Xz && options.quiet;
                    options.quiet = true;
                }
                'n' if options.format == Format::Gzip => options.store_header = false,
                'N' if options.format == Format::Gzip => options.store_header = true,
                'Q' if options.format == Format::Xz => options.no_warn = true,
                'v' if options.format != Format::Gzip => options.verbose = true,
                'V' => {
                    writeln!(output, "{name} (wbash {})", env!("CARGO_PKG_VERSION"))
                        .map_err(|error| error.to_string())?;
                    return Ok(None);
                }
                '0' if options.format == Format::Xz => options.level = 0,
                '1'..='9' => options.level = flag.to_digit(10).unwrap(),
                'S' if options.format != Format::Bzip2 => {
                    let rest = &flags[index + 1..];
                    let suffix = attached
                        .or_else(|| (!rest.is_empty()).then_some(rest))
                        .or_else(|| remaining.next().and_then(|suffix| suffix.to_str()))
                        .ok_or("option requires an argument -- 'S'")?;
                    if suffix.is_empty() || suffix.contains(['/', '\\', ':']) {
                        return Err(format!("invalid suffix '{suffix}'"));
                    }
                    options.suffix = suffix.to_owned();
                    break;
                }
                'C' | 'F' if options.format == Format::Xz => {
                    let rest = &flags[index + 1..];
                    let value = attached
                        .or_else(|| (!rest.is_empty()).then_some(rest))
                        .or_else(|| remaining.next().and_then(|value| value.to_str()))
                        .ok_or_else(|| format!("option requires an argument -- '{flag}'"))?;
                    if flag == 'C' {
                        options.xz_check = match value {
                            "none" => CheckType::None,
                            "crc32" => CheckType::Crc32,
                            "crc64" => CheckType::Crc64,
                            "sha256" => CheckType::Sha256,
                            _ => return Err(format!("unsupported integrity check '{value}'")),
                        };
                    } else if !matches!(value, "auto" | "xz") {
                        return Err(format!("unsupported format '{value}'"));
                    }
                    break;
                }
                _ => return Err(format!("invalid option -- '{flag}'")),
            }
        }
    }
    if operands.is_empty() {
        operands.push(OsStr::new("-"));
    }
    Ok(Some(operands))
}

fn process_file(
    operand: &OsStr,
    options: &Options,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> io::Result<()> {
    let mut path = windows_path(operand);
    let mut file = match File::open(&path) {
        Err(error)
            if error.kind() == io::ErrorKind::NotFound
                && options.format == Format::Gzip
                && !matches!(options.operation, Operation::Compress)
                && !operand.to_string_lossy().ends_with(&options.suffix) =>
        {
            path.as_mut_os_string().push(&options.suffix);
            File::open(&path)?
        }
        other => other?,
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not a regular file",
        ));
    }
    let modified = metadata.modified().ok();
    let header = path.file_name().zip(modified);
    if options.stdout || matches!(options.operation, Operation::Test) {
        return transcode(options, &mut file, output, header);
    }
    if !options.force && fs::symlink_metadata(&path)?.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "is a symbolic link",
        ));
    }
    let target = match output_path(&path, options) {
        Err(error)
            if error.kind() == io::ErrorKind::Unsupported
                && matches!(options.operation, Operation::Decompress) =>
        {
            if options.format == Format::Bzip2 {
                let mut target = path.clone();
                target.as_mut_os_string().push(".out");
                if !options.quiet {
                    writeln!(
                        errors,
                        "bzip2: can't guess original name for {} -- using {}",
                        path.display(),
                        target.display()
                    )?;
                }
                target
            } else {
                if options.format == Format::Xz {
                    let mut signature = [0; 6];
                    file.read_exact(&mut signature)?;
                    if signature != options.format.signature() {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "file format not recognized",
                        ));
                    }
                }
                return Err(error);
            }
        }
        result => result?,
    };
    if !options.force && target.exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} already exists", target.display()),
        ));
    }
    let parent = target
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    transcode(options, &mut file, temporary.as_file_mut(), header)?;
    temporary.as_file_mut().flush()?;
    if let Some(modified) = modified {
        temporary.as_file().set_modified(modified)?;
    }
    if options.force {
        temporary.persist(&target).map_err(|error| error.error)?;
    } else {
        temporary
            .persist_noclobber(&target)
            .map_err(|error| error.error)?;
    }
    drop(file);
    if !options.keep {
        fs::remove_file(path)?;
    }
    Ok(())
}

fn output_path(path: &Path, options: &Options) -> io::Result<PathBuf> {
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing file name"))?;
    let display = name.to_string_lossy();
    if matches!(options.operation, Operation::Compress) {
        if display.ends_with(&options.suffix)
            || options.format == Format::Bzip2
                && (display.ends_with(".tbz") || display.ends_with(".tbz2"))
            || options.format == Format::Xz && display.ends_with(".txz")
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "already has compression suffix -- unchanged",
            ));
        }
        let mut target = path.to_path_buf();
        target.as_mut_os_string().push(&options.suffix);
        return Ok(target);
    }
    let tar_suffixes: &[&str] = match options.format {
        Format::Gzip => &[".tgz", ".taz"],
        Format::Bzip2 => &[".tbz2", ".tbz"],
        Format::Xz => &[".txz"],
    };
    if let Some(stem) = tar_suffixes
        .iter()
        .find_map(|suffix| display.strip_suffix(suffix))
    {
        return Ok(path.with_file_name(format!("{stem}.tar")));
    }
    let suffixes: &[&str] = match options.format {
        Format::Gzip => &[".gz", "-gz", ".z", "-z", "_z", ".Z"],
        Format::Bzip2 => &[".bz2", ".bz"],
        Format::Xz => &[".xz"],
    };
    for suffix in std::iter::once(options.suffix.as_str()).chain(suffixes.iter().copied()) {
        if let Some(stem) = display.strip_suffix(suffix).filter(|stem| !stem.is_empty()) {
            return Ok(path.with_file_name(stem));
        }
    }
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "unknown suffix -- ignored",
    ))
}

fn transcode(
    options: &Options,
    input: &mut dyn Read,
    output: &mut dyn Write,
    header: Option<(&OsStr, SystemTime)>,
) -> io::Result<()> {
    match (options.operation, options.format) {
        (Operation::Compress, Format::Gzip) => {
            let mut builder = GzBuilder::new().operating_system(3);
            if let Some((filename, modified)) = header.filter(|_| options.store_header) {
                builder = builder.filename(filename.to_string_lossy().as_bytes());
                if let Ok(elapsed) = modified.duration_since(UNIX_EPOCH)
                    && let Ok(seconds) = elapsed.as_secs().try_into()
                {
                    builder = builder.mtime(seconds);
                }
            }
            let mut encoder = builder.write(output, Compression::new(options.level));
            io::copy(input, &mut encoder)?;
            encoder.finish()?;
        }
        (Operation::Compress, Format::Bzip2) => {
            let mut encoder = BzEncoder::new(output, BzCompression::new(options.level));
            io::copy(input, &mut encoder)?;
            encoder.finish()?;
        }
        (Operation::Compress, Format::Xz) => {
            let mut settings = XzOptions::with_preset(options.level);
            settings.set_check_sum_type(options.xz_check);
            let mut encoder = XzWriter::new(output, settings)?;
            io::copy(input, &mut encoder)?;
            encoder.finish()?;
        }
        (operation, format) => {
            let testing = matches!(operation, Operation::Test);
            let mut decoded = open_decoder(
                input,
                format,
                !testing && options.force && options.stdout,
                options.single_stream,
            )?;
            let mut sink = io::sink();
            let destination: &mut dyn Write = if testing { &mut sink } else { output };
            io::copy(&mut decoded, destination)?;
        }
    }
    Ok(())
}

pub fn decoder<'a>(input: impl Read + 'a, passthrough: bool) -> io::Result<Box<dyn Read + 'a>> {
    open_decoder(input, Format::Gzip, passthrough, false)
}

fn open_decoder<'a>(
    input: impl Read + 'a,
    format: Format,
    passthrough: bool,
    single_stream: bool,
) -> io::Result<Box<dyn Read + 'a>> {
    let input = BufReader::new(input);
    if !passthrough {
        return Ok(decompressor(input, format, single_stream));
    }
    let mut input = input;
    let signature = format.signature();
    let mut prefix = Vec::with_capacity(signature.len());
    input
        .by_ref()
        .take(signature.len() as u64)
        .read_to_end(&mut prefix)?;
    let compressed = prefix == signature;
    let data = io::Cursor::new(prefix).chain(input);
    if compressed {
        Ok(decompressor(data, format, single_stream))
    } else {
        Ok(Box::new(data))
    }
}

fn decompressor<'a>(
    input: impl Read + 'a,
    format: Format,
    single_stream: bool,
) -> Box<dyn Read + 'a> {
    match format {
        Format::Gzip => Box::new(MultiGzDecoder::new(input)),
        Format::Bzip2 => Box::new(MultiBzDecoder::new(input)),
        Format::Xz => Box::new(XzReader::new_mem_limit(input, !single_stream, 256 * 1024)),
    }
}
