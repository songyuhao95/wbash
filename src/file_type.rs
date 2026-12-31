use crate::files::windows_path;
use pure_magic::{MagicDb, StreamKind, TextEncoding};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;

const HELP: &str = concat!(
    "Usage: file [OPTION]... FILE...\n",
    "Identify file types from their contents. Use '-' to read standard input.\n\n",
    "  -b, --brief          omit file names\n",
    "  -i, --mime           show MIME type and character encoding\n",
    "      --mime-type      show MIME type only\n",
    "      --mime-encoding  show character encoding only\n",
    "  -f, --files-from=FILE  read file names from FILE\n",
    "  -F, --separator=STRING  change the separator after the file name\n",
    "  -N, --no-pad         omit padding after file names\n",
    "  -0, --print0         terminate names with NUL (twice for NUL-delimited pairs)\n",
    "  -L, --dereference    follow links\n",
    "  -h, --no-dereference  inspect links themselves\n",
    "  -E                   return failure on file errors\n",
);

struct Options {
    brief: bool,
    mime_type: bool,
    mime_encoding: bool,
    follow: bool,
    no_pad: bool,
    nul: u8,
    strict: bool,
    separator: OsString,
    lists: Vec<OsString>,
    files: Vec<OsString>,
    show: Option<&'static str>,
}

impl Options {
    fn parse(args: &[OsString]) -> Result<Self, String> {
        let mut options = Self {
            brief: false,
            mime_type: false,
            mime_encoding: false,
            follow: std::env::var_os("POSIXLY_CORRECT").is_some(),
            no_pad: false,
            nul: 0,
            strict: false,
            separator: ":".into(),
            lists: Vec::new(),
            files: Vec::new(),
            show: None,
        };
        let mut flags = true;
        let mut args = args.iter();
        while let Some(argument) = args.next() {
            let Some(text) = argument.to_str() else {
                options.files.push(argument.clone());
                continue;
            };
            if !flags || text == "-" || !text.starts_with('-') {
                options.files.push(argument.clone());
                continue;
            }
            if text == "--" {
                flags = false;
                continue;
            }
            if let Some(long) = text.strip_prefix("--") {
                let (name, value) = long.split_once('=').map_or((long, None), |(name, value)| {
                    (name, Some(OsStr::new(value)))
                });
                if matches!(name, "files-from" | "separator") {
                    let value = value
                        .or_else(|| args.next().map(OsString::as_os_str))
                        .ok_or_else(|| format!("option '--{name}' requires an argument"))?;
                    options.set_value(name == "files-from", value);
                    continue;
                }
                if value.is_some() {
                    return Err(format!("unrecognized option '{text}'"));
                }
                match name {
                    "brief" => options.brief = true,
                    "mime" => {
                        options.mime_type = true;
                        options.mime_encoding = true;
                    }
                    "mime-type" => options.mime_type = true,
                    "mime-encoding" => options.mime_encoding = true,
                    "dereference" => options.follow = true,
                    "no-dereference" => options.follow = false,
                    "no-pad" => options.no_pad = true,
                    "print0" => options.nul = options.nul.saturating_add(1),
                    "help" => {
                        options.show = Some(HELP);
                        break;
                    }
                    "version" => {
                        options.show =
                            Some(concat!("file (wbash) ", env!("CARGO_PKG_VERSION"), "\n"));
                        break;
                    }
                    _ => return Err(format!("unrecognized option '{text}'")),
                }
            } else {
                for (index, flag) in text[1..].char_indices() {
                    match flag {
                        'b' => options.brief = true,
                        'i' => {
                            options.mime_type = true;
                            options.mime_encoding = true;
                        }
                        'L' => options.follow = true,
                        'h' => options.follow = false,
                        'N' => options.no_pad = true,
                        '0' => options.nul = options.nul.saturating_add(1),
                        'E' => options.strict = true,
                        'f' | 'F' => {
                            let tail = &text[index + 2..];
                            let value = if tail.is_empty() {
                                args.next()
                                    .ok_or_else(|| {
                                        format!("option requires an argument -- '{flag}'")
                                    })?
                                    .as_os_str()
                            } else {
                                OsStr::new(tail)
                            };
                            options.set_value(flag == 'f', value);
                            break;
                        }
                        _ => return Err(format!("invalid option -- '{flag}'")),
                    }
                }
            }
        }
        if options.show.is_none() && options.files.is_empty() && options.lists.is_empty() {
            return Err("missing file operand".into());
        }
        Ok(options)
    }

    fn set_value(&mut self, list: bool, value: &OsStr) {
        if list {
            self.lists.push(value.to_owned());
        } else {
            self.separator = value.to_owned();
        }
    }
}

pub fn file(
    args: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let options = match Options::parse(args) {
        Ok(options) => options,
        Err(message) => {
            let _ = writeln!(errors, "file: {message}");
            return 1;
        }
    };
    if let Some(text) = options.show {
        return i32::from(output.write_all(text.as_bytes()).is_err());
    }
    let mut status = 0;
    match process(&options, input, output, errors, &mut status) {
        Ok(()) => status,
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => status,
        Err(error) => {
            let _ = writeln!(errors, "file: {error}");
            1
        }
    }
}

fn process(
    options: &Options,
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
    status: &mut i32,
) -> io::Result<()> {
    for list in &options.lists {
        let names = if list == "-" {
            read_names(BufReader::new(&mut *input))
        } else {
            File::open(windows_path(list)).and_then(|file| read_names(BufReader::new(file)))
        };
        match names {
            Ok(names) => {
                let width = if list == "-" { 0 } else { name_width(&names) };
                *status |= render_files(options, &names, width, input, output)?;
            }
            Err(_) => {
                let _ = writeln!(errors, "file: Cannot open `{}'", list.to_string_lossy());
                *status = 1;
            }
        }
    }
    *status |= render_files(
        options,
        &options.files,
        name_width(&options.files),
        input,
        output,
    )?;
    Ok(())
}

fn read_names(reader: impl BufRead) -> io::Result<Vec<OsString>> {
    reader
        .lines()
        .map(|line| line.map(OsString::from))
        .collect()
}

fn name_width(files: &[OsString]) -> usize {
    files
        .iter()
        .map(|name| name.as_encoded_bytes().len())
        .max()
        .unwrap_or(0)
}

fn render_files(
    options: &Options,
    files: &[OsString],
    width: usize,
    input: &mut dyn Read,
    output: &mut dyn Write,
) -> io::Result<i32> {
    let mut status = 0;
    for name in files {
        if !options.brief {
            let display = if name == "-" {
                "/dev/stdin".into()
            } else {
                name.to_string_lossy()
            };
            output.write_all(display.as_bytes())?;
            if options.nul != 0 {
                output.write_all(b"\0")?;
            }
            if options.nul < 2 {
                let padding = if options.no_pad {
                    0
                } else {
                    width.saturating_sub(name.as_encoded_bytes().len())
                };
                write!(
                    output,
                    "{} {:padding$}",
                    options.separator.to_string_lossy(),
                    ""
                )?;
            }
        }
        let result = if name == "-" {
            examine_stream(&mut *input).map_err(|error| ("read", error))
        } else {
            examine_path(&windows_path(name), options.follow)
        };
        match result {
            Ok(kind) => kind.write(options, output)?,
            Err((operation, error)) => {
                let reason = match error.kind() {
                    io::ErrorKind::NotFound => "No such file or directory".into(),
                    io::ErrorKind::PermissionDenied => "Permission denied".into(),
                    _ => error.to_string(),
                };
                let operation = if options.strict {
                    status = 1;
                    output.write_all(b"ERROR: ")?;
                    operation
                } else {
                    "open"
                };
                write!(
                    output,
                    "cannot {operation} `{}' ({reason})",
                    name.to_string_lossy()
                )?;
            }
        }
        output.write_all(if options.nul >= 2 { b"\0" } else { b"\n" })?;
    }
    Ok(status)
}

struct Kind {
    description: String,
    mime: String,
    encoding: &'static str,
}

impl Kind {
    fn new(
        description: impl Into<String>,
        mime: impl Into<String>,
        encoding: &'static str,
    ) -> Self {
        Self {
            description: description.into(),
            mime: mime.into(),
            encoding,
        }
    }

    fn write(&self, options: &Options, output: &mut dyn Write) -> io::Result<()> {
        match (options.mime_type, options.mime_encoding) {
            (false, false) => output.write_all(self.description.as_bytes()),
            (true, false) => output.write_all(self.mime.as_bytes()),
            (false, true) => output.write_all(self.encoding.as_bytes()),
            (true, true) => write!(output, "{}; charset={}", self.mime, self.encoding),
        }
    }
}

fn examine_path(path: &Path, follow: bool) -> Result<Kind, (&'static str, io::Error)> {
    let metadata = if follow {
        fs::metadata(path)
    } else {
        fs::symlink_metadata(path)
    }
    .map_err(|error| ("stat", error))?;
    if metadata.file_type().is_symlink() {
        let target = fs::read_link(path).map_err(|error| ("read link", error))?;
        let description = if fs::metadata(path).is_ok() {
            format!("symbolic link to {}", target.to_string_lossy())
        } else {
            format!("broken symbolic link to {}", target.to_string_lossy())
        };
        return Ok(Kind::new(description, "inode/symlink", "binary"));
    }
    if metadata.is_dir() {
        return Ok(Kind::new("directory", "inode/directory", "binary"));
    }
    #[cfg(unix)]
    if !metadata.is_file() {
        use std::os::unix::fs::FileTypeExt;
        let kind = metadata.file_type();
        return Ok(if kind.is_fifo() {
            Kind::new("fifo (named pipe)", "inode/fifo", "binary")
        } else if kind.is_socket() {
            Kind::new("socket", "inode/socket", "binary")
        } else if kind.is_char_device() {
            Kind::new("character special", "inode/chardevice", "binary")
        } else {
            Kind::new("block special", "inode/blockdevice", "binary")
        });
    }
    let input = File::open(path).map_err(|error| ("open", error))?;
    examine_stream(input).map_err(|error| ("read", error))
}

fn examine_stream(input: impl Read) -> io::Result<Kind> {
    let mut bytes = Vec::new();
    input.take(1_048_576).read_to_end(&mut bytes)?;
    match bytes.len() {
        0 => return Ok(Kind::new("empty", "inode/x-empty", "binary")),
        1 => {
            return Ok(Kind::new(
                "very short file (no magic)",
                "application/octet-stream",
                "binary",
            ));
        }
        _ => {}
    }
    let db: &MagicDb = magic_db::global().map_err(io::Error::other)?;
    let detected = db
        .best_magic_slice(&bytes, None)
        .map_err(io::Error::other)?;
    let encoding = match detected.stream_kind() {
        Some(StreamKind::Text(TextEncoding::Ascii)) => "us-ascii",
        Some(StreamKind::Text(TextEncoding::Utf8)) => "utf-8",
        Some(StreamKind::Text(_)) => "unknown-8bit",
        _ => "binary",
    };
    if !detected.is_default() {
        let mime = match detected.mime_type() {
            "application/gzip" => "application/x-gzip",
            other => other,
        };
        return Ok(Kind::new(detected.message(), mime, encoding));
    }
    if encoding == "binary" {
        return Ok(Kind::new("data", "application/octet-stream", encoding));
    }
    let mut description = match encoding {
        "us-ascii" => "ASCII text".to_string(),
        "utf-8" => "UTF-8 Unicode text".to_string(),
        _ => "Non-ISO extended-ASCII text".to_string(),
    };
    let mut endings = [false; 3];
    for (index, &byte) in bytes.iter().enumerate() {
        match (byte, bytes.get(index + 1)) {
            (b'\r', Some(b'\n')) => endings[0] = true,
            (b'\r', _) => endings[1] = true,
            (b'\n', _) if index == 0 || bytes[index - 1] != b'\r' => endings[2] = true,
            _ => {}
        }
    }
    if endings == [false; 3] {
        description.push_str(", with no line terminators");
    } else if endings[0] || endings[1] {
        let labels = ["CRLF", "CR", "LF"];
        let names = labels
            .into_iter()
            .zip(endings)
            .filter_map(|(label, used)| used.then_some(label));
        description.push_str(&format!(
            ", with {} line terminators",
            names.collect::<Vec<_>>().join(", ")
        ));
    }
    Ok(Kind::new(description, "text/plain", encoding))
}
