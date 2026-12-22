use crate::files::windows_path;
use crate::printf::{EscapeMode, Field, write_escape};
use crate::windows_metadata::{EPOCH, FileInfo, Volume, VolumeInfo, accounts, open, timestamp};
use std::cell::OnceCell;
use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::os::windows::io::{AsRawHandle, RawHandle};

const FILE_DEFAULT: &str = concat!(
    "  File: %N\n",
    "  Size: %-10s\tBlocks: %-10b IO Block: %-6o %F\n",
    "Device: %Dh/%dd\tInode: %-11i Links: %h\n",
    "Access: (%04a/%A)  Uid: (%5u/%8U)   Gid: (%5g/%8G)\n",
    "Access: %x\nModify: %y\nChange: %z\n Birth: %w",
);
const FILE_TERSE: &str = "%n %s %b %f %u %g %D %i %h %t %T %X %Y %Z %W %o";
const FS_DEFAULT: &str = concat!(
    "  File: \"%n\"\n",
    "    ID: %-8i Namelen: %-7l Type: %T\n",
    "Block size: %-10s Fundamental block size: %S\n",
    "Blocks: Total: %-10b Free: %-10f Available: %a\n",
    "Inodes: Total: %-10c Free: %d",
);
const FS_TERSE: &str = "%n %i %l %t %s %S %b %f %a %c %d";

#[derive(Default)]
struct Options<'args> {
    follow: bool,
    filesystem: bool,
    terse: bool,
    printf: bool,
    format: Option<&'args [u8]>,
    files: Vec<&'args OsStr>,
    show: Option<&'static str>,
}

impl<'args> Options<'args> {
    fn parse(arguments: &'args [OsString]) -> Result<Self, String> {
        let mut options = Self::default();
        let mut flags = true;
        let mut arguments = arguments.iter().map(OsString::as_os_str);
        while let Some(argument) = arguments.next() {
            let bytes = argument.as_encoded_bytes();
            if !flags || bytes == b"-" || !bytes.starts_with(b"-") {
                options.files.push(argument);
            } else if bytes == b"--" {
                flags = false;
            } else if let Some(long) = bytes.strip_prefix(b"--") {
                let (option, inline) = match long.iter().position(|&byte| byte == b'=') {
                    Some(index) => (&long[..index], Some(&long[index + 1..])),
                    None => (long, None),
                };
                match option {
                    b"format" | b"printf" => {
                        options.printf = option == b"printf";
                        options.format = Some(
                            inline
                                .or_else(|| arguments.next().map(OsStr::as_encoded_bytes))
                                .ok_or_else(|| {
                                    format!(
                                        "option '{}' requires an argument",
                                        argument.to_string_lossy()
                                    )
                                })?,
                        );
                    }
                    b"dereference" if inline.is_none() => options.follow = true,
                    b"file-system" if inline.is_none() => options.filesystem = true,
                    b"terse" if inline.is_none() => options.terse = true,
                    b"help" if inline.is_none() => {
                        options.show = Some(concat!(
                            "Usage: stat [OPTION]... FILE...\n",
                            "Display file or file system status.\n\n",
                            "  -L, --dereference     follow links\n",
                            "  -f, --file-system     display file system status\n",
                            "  -c, --format=FORMAT   use FORMAT and append a newline\n",
                            "      --printf=FORMAT   interpret escapes without appending a newline\n",
                            "  -t, --terse           display the information in terse form\n",
                            "      --help            display this help\n",
                            "      --version         display version information\n",
                        ));
                        break;
                    }
                    b"version" if inline.is_none() => {
                        options.show =
                            Some(concat!("stat (wbash) ", env!("CARGO_PKG_VERSION"), "\n"));
                        break;
                    }
                    _ => {
                        return Err(format!(
                            "unrecognized option '{}'",
                            argument.to_string_lossy()
                        ));
                    }
                }
            } else {
                for (index, &flag) in bytes[1..].iter().enumerate() {
                    match flag {
                        b'L' => options.follow = true,
                        b'f' => options.filesystem = true,
                        b't' => options.terse = true,
                        b'c' => {
                            options.printf = false;
                            options.format = Some(if index + 2 < bytes.len() {
                                &bytes[index + 2..]
                            } else {
                                arguments
                                    .next()
                                    .ok_or("option requires an argument -- 'c'")?
                                    .as_encoded_bytes()
                            });
                            break;
                        }
                        _ => return Err(format!("invalid option -- '{}'", char::from(flag))),
                    }
                }
            }
        }
        if options.files.is_empty() && options.show.is_none() {
            return Err("missing operand".into());
        }
        Ok(options)
    }

    fn format(&self) -> &[u8] {
        if let Some(format) = self.format {
            return format;
        }
        match (self.filesystem, self.terse) {
            (true, true) => FS_TERSE,
            (true, false) => FS_DEFAULT,
            (false, true) => FILE_TERSE,
            (false, false) => FILE_DEFAULT,
        }
        .as_bytes()
    }
}

pub fn stat(
    arguments: &[OsString],
    _input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let options = match Options::parse(arguments) {
        Ok(options) => options,
        Err(message) => {
            let _ = writeln!(
                errors,
                "stat: {message}\nTry 'stat --help' for more information."
            );
            return 1;
        }
    };
    if let Some(text) = options.show {
        return i32::from(output.write_all(text.as_bytes()).is_err());
    }
    let mut status = 0;
    for operand in &options.files {
        let name = operand.to_string_lossy();
        let path = windows_path(operand);
        if options.filesystem && *operand == "-" {
            let _ = writeln!(
                errors,
                "stat: using '-' to denote standard input does not work in file system mode"
            );
            status = 1;
            continue;
        }
        let opened = if *operand == "-" {
            Ok(None)
        } else {
            open(&path, options.filesystem || options.follow).map(Some)
        };
        let result = opened.and_then(|file| {
            let handle = file
                .as_ref()
                .map_or_else(|| io::stdin().as_raw_handle(), AsRawHandle::as_raw_handle);
            if options.filesystem {
                let volume = Volume::read(handle)?;
                let info = volume.info(file.as_ref().unwrap())?;
                Ok(Data::Filesystem(volume, info))
            } else {
                let info = FileInfo::read(handle, &path, options.follow)?;
                Ok(Data::File {
                    info,
                    volume: OnceCell::new(),
                    accounts: OnceCell::new(),
                    handle,
                    _file: file,
                })
            }
        });
        match result {
            Ok(data) => match render(&options, &name, &data, output, errors) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::BrokenPipe => return status,
                Err(error) => {
                    let _ = writeln!(errors, "stat: {error}");
                    return 1;
                }
            },
            Err(error) => {
                let operation = if options.filesystem {
                    "read file system information for"
                } else {
                    "statx"
                };
                let reason = match error.kind() {
                    io::ErrorKind::NotFound => "No such file or directory".into(),
                    io::ErrorKind::PermissionDenied => "Permission denied".into(),
                    _ => error.to_string(),
                };
                let _ = writeln!(
                    errors,
                    "stat: cannot {operation} {}: {reason}",
                    shell_quote(&name)
                );
                status = 1;
            }
        }
    }
    status
}

enum Data {
    File {
        info: FileInfo,
        volume: OnceCell<Option<Volume>>,
        accounts: OnceCell<(
            crate::windows_metadata::Account,
            crate::windows_metadata::Account,
        )>,
        handle: RawHandle,
        _file: Option<std::fs::File>,
    },
    Filesystem(Volume, VolumeInfo),
}

fn render(
    options: &Options<'_>,
    name: &str,
    data: &Data,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> io::Result<()> {
    let mut format = options.format();
    while let Some((&byte, rest)) = format.split_first() {
        format = rest;
        match byte {
            b'\\' if options.printf => match format {
                [
                    b'a'
                    | b'b'
                    | b'e'
                    | b'f'
                    | b'n'
                    | b'r'
                    | b't'
                    | b'v'
                    | b'"'
                    | b'\\'
                    | b'0'..=b'7',
                    ..,
                ] => {
                    write_escape(&mut format, output, EscapeMode::Format)?;
                }
                [b'x', digit, ..] if digit.is_ascii_hexdigit() => {
                    write_escape(&mut format, output, EscapeMode::Format)?;
                }
                [code, rest @ ..] => {
                    let _ = writeln!(
                        errors,
                        "stat: warning: unrecognized escape '\\{}'",
                        char::from(*code)
                    );
                    output.write_all(&[*code])?;
                    format = rest;
                }
                [] => {
                    let _ = writeln!(errors, "stat: warning: backslash at end of format");
                    output.write_all(b"\\")?;
                }
            },
            b'%' if format.starts_with(b"%") => {
                output.write_all(b"%")?;
                format = &format[1..];
            }
            b'%' if format.is_empty() => output.write_all(b"%")?,
            b'%' => {
                let specifier = format;
                let field = Field::parse_stat(&mut format)?;
                if format.is_empty() || format.starts_with(b"%") {
                    let length = specifier.len() - format.len() + usize::from(!format.is_empty());
                    let directive = format!("%{}", String::from_utf8_lossy(&specifier[..length]));
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("{}: invalid directive", shell_quote(&directive)),
                    ));
                }
                let conversion = format[0];
                format = &format[1..];
                write_field(
                    output,
                    field,
                    conversion,
                    name,
                    data,
                    options.format.is_none(),
                )?;
            }
            byte => output.write_all(&[byte])?,
        }
    }
    if !options.printf {
        output.write_all(b"\n")?;
    }
    Ok(())
}

fn write_field(
    output: &mut dyn Write,
    field: Field,
    conversion: u8,
    name: &str,
    data: &Data,
    default_format: bool,
) -> io::Result<()> {
    if conversion == b'n' {
        return field.write_stat_text(output, name);
    }
    let (value, radix) = match data {
        Data::File {
            info,
            volume,
            accounts: identities,
            handle,
            ..
        } => match conversion {
            b's' => (i128::from(info.size), b'u'),
            b'b' => (i128::from(info.allocated.div_ceil(512)), b'u'),
            b'B' => (512, b'u'),
            b'd' => (i128::from(info.device), b'u'),
            b'D' => (i128::from(info.device), b'x'),
            b'i' => return field.write_stat_unsigned(output, info.inode, b'u'),
            b'h' => (i128::from(info.links), b'u'),
            b'a' => (i128::from(info.mode & 0o7777), b'o'),
            b'f' => (i128::from(info.mode), b'x'),
            b't' | b'T' => (0, b'x'),
            b'C' => return field.write_stat_text(output, "?"),
            b'F' => return field.write_stat_text(output, file_type(info)),
            b'A' => return field.write_stat_text(output, &permissions(info.mode)),
            b'N' => {
                let style = std::env::var("QUOTING_STYLE").unwrap_or_else(|_| {
                    if default_format && info.link.is_none() {
                        "literal".into()
                    } else {
                        String::new()
                    }
                });
                let mut quoted = quote_name(name, &style);
                if let Some(target) = &info.link {
                    quoted.push_str(" -> ");
                    quoted.push_str(&quote_name(&target.to_string_lossy(), &style));
                }
                return field.write_stat_text(output, &quoted);
            }
            b'o' | b'm' => {
                let volume = volume.get_or_init(|| Volume::read(*handle).ok()).as_ref();
                if conversion == b'm' {
                    let root = volume.map(|volume| volume.root.to_string_lossy());
                    return field.write_stat_text(output, root.as_deref().unwrap_or("?"));
                }
                (
                    i128::from(volume.map_or(0, |volume| volume.block_size)),
                    b'u',
                )
            }
            b'u' | b'U' | b'g' | b'G' => {
                let (owner, group) = identities.get_or_init(|| accounts(*handle));
                let account = if matches!(conversion, b'u' | b'U') {
                    owner
                } else {
                    group
                };
                if matches!(conversion, b'U' | b'G') {
                    return field
                        .write_stat_text(output, account.name.as_deref().unwrap_or("UNKNOWN"));
                }
                (i128::from(account.id.unwrap_or(u32::MAX)), b'u')
            }
            b'w' | b'W' | b'x' | b'X' | b'y' | b'Y' | b'z' | b'Z' => {
                let ticks = match conversion.to_ascii_lowercase() {
                    b'w' => info.birth,
                    b'x' => info.access,
                    b'y' => info.modify,
                    _ => info.change,
                };
                if conversion.is_ascii_lowercase() {
                    return field.write_stat_text(output, &timestamp(ticks));
                }
                let unix = if ticks == 0 {
                    0
                } else {
                    i128::from(ticks) - EPOCH
                };
                return field.write_stat_seconds(output, unix);
            }
            _ => return output.write_all(b"?"),
        },
        Data::Filesystem(volume, info) => match conversion {
            b'i' => (i128::from(info.serial), b'x'),
            b'l' => (i128::from(info.name_limit), b'u'),
            b'T' => return field.write_stat_text(output, &info.name),
            b's' | b'S' => (i128::from(volume.block_size), b'u'),
            b'b' => (i128::from(info.total), b'u'),
            b'f' => (i128::from(info.free), b'u'),
            b'a' => (i128::from(info.available), b'u'),
            b't' | b'c' | b'd' => (0, b'u'),
            _ => return output.write_all(b"?"),
        },
    };
    field.write_stat_number(output, value, radix)
}

fn file_type(info: &FileInfo) -> &'static str {
    match info.mode & 0o170000 {
        0o120000 => "symbolic link",
        0o040000 => "directory",
        0o020000 => "character special file",
        0o010000 => "fifo",
        _ if info.size == 0 => "regular empty file",
        _ => "regular file",
    }
}

fn permissions(mode: u32) -> String {
    let kind = match mode & 0o170000 {
        0o120000 => 'l',
        0o040000 => 'd',
        0o020000 => 'c',
        0o010000 => 'p',
        _ => '-',
    };
    let mut result = String::from(kind);
    for (index, letter) in "rwxrwxrwx".chars().enumerate() {
        result.push(if mode & (1 << (8 - index)) == 0 {
            '-'
        } else {
            letter
        });
    }
    result
}

fn shell_quote(name: &str) -> String {
    if !name.contains('\'') {
        format!("'{name}'")
    } else if !name.contains(['"', '\\', '$', '`', '!']) {
        format!("\"{name}\"")
    } else {
        format!("'{}'", name.replace('\'', "'\\''"))
    }
}

fn quote_name(name: &str, style: &str) -> String {
    let simple = !name.is_empty()
        && name.chars().all(|character| {
            character.is_alphanumeric() || matches!(character, '_' | '.' | '-' | '/')
        });
    match style {
        "literal" => name.into(),
        "shell" | "shell-escape" if simple => name.into(),
        "c" | "c-maybe" | "escape" | "locale" | "clocale" => {
            let escaped: String = name
                .chars()
                .flat_map(|character| match character {
                    '\0'..='\x1f' | '\\' | '"' => character.escape_default().collect::<Vec<_>>(),
                    _ => vec![character],
                })
                .collect();
            match style {
                "escape" => escaped,
                "c-maybe" if escaped == name => escaped,
                _ => format!("\"{escaped}\""),
            }
        }
        _ => shell_quote(name),
    }
}
