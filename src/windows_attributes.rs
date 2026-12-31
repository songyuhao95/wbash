use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{ERROR_HANDLE_EOF, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_COMPRESSED, FILE_FLAG_BACKUP_SEMANTICS, FindClose, FindFirstStreamW,
    FindNextStreamW, FindStreamInfoStandard, WIN32_FIND_STREAM_DATA,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::FSCTL_SET_COMPRESSION;

use crate::files::windows_path;
use crate::search::is_reparse_point;
use crate::windows_permissions::wide;

const STREAM_PREFIX: &str = "wbash.fattr.";
const FLAGS: &str = "sudicatADSTjewo";

pub fn xattr(
    command: &str,
    arguments: &[OsString],
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    if let Some(status) = help(command, arguments, output) {
        return status;
    }
    let result = if command == "getfattr" {
        getfattr(arguments, output, errors)
    } else {
        setfattr(arguments, errors)
    };
    status(command, result, errors)
}

fn getfattr(
    arguments: &[OsString],
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> io::Result<i32> {
    let mut options = GetOptions::default();
    let mut files = Vec::new();
    let mut flags = true;
    let mut arguments = arguments.iter();
    while let Some(argument) = arguments.next() {
        let text = argument.to_str().unwrap_or_default();
        if flags && text == "--" {
            flags = false;
        } else if flags && matches!(text, "-d" | "--dump") {
            options.dump = true;
        } else if flags && matches!(text, "-h" | "--no-dereference") {
            options.no_follow = true;
        } else if flags && matches!(text, "-R" | "--recursive") {
            options.recursive = true;
        } else if flags && text == "--only-values" {
            options.only_values = true;
        } else if flags && text == "--absolute-names" {
            options.absolute = true;
        } else if flags && matches!(text, "-P" | "--physical") {
            options.physical = true;
        } else if flags && text.starts_with('-') {
            let (name, inline) = text
                .split_once('=')
                .map_or((text, None), |(name, value)| (name, Some(value)));
            let (name, value) = if let Some(rest) =
                name.strip_prefix("-n").filter(|_| !name.starts_with("--"))
            {
                ("--name", (!rest.is_empty()).then_some(rest).or(inline))
            } else if let Some(rest) = name.strip_prefix("-m").filter(|_| !name.starts_with("--")) {
                ("--match", (!rest.is_empty()).then_some(rest).or(inline))
            } else if let Some(rest) = name.strip_prefix("-e").filter(|_| !name.starts_with("--")) {
                ("--encoding", (!rest.is_empty()).then_some(rest).or(inline))
            } else {
                (name, inline)
            };
            let value = inline_or_next(value, &mut arguments, name)?;
            match name {
                "--name" => {
                    validate(value)?;
                    options.name = Some(value);
                }
                "--match" => {
                    options.pattern = Some(
                        fancy_regex::Regex::new(if value == "-" { ".*" } else { value })
                            .map_err(|error| invalid(error.to_string()))?,
                    );
                }
                "--encoding" => {
                    options.encoding = match value {
                        "text" => Encoding::Text,
                        "hex" => Encoding::Hex,
                        "base64" => Encoding::Base64,
                        _ => return Err(invalid(format!("invalid encoding '{value}'"))),
                    };
                }
                _ => return Err(invalid(format!("unrecognized option '{text}'"))),
            }
        } else {
            files.push(windows_path(argument));
        }
    }
    attributes_visit(
        "getfattr",
        files,
        options.recursive,
        errors,
        |path, link| {
            if link && options.physical {
                return Ok(());
            }
            attrs_for(path, &options, output)
        },
    )
}

#[derive(Default)]
struct GetOptions<'a> {
    name: Option<&'a str>,
    pattern: Option<fancy_regex::Regex>,
    encoding: Encoding,
    dump: bool,
    only_values: bool,
    no_follow: bool,
    recursive: bool,
    physical: bool,
    absolute: bool,
}

fn attrs_for(path: &Path, options: &GetOptions, output: &mut dyn Write) -> io::Result<()> {
    if options.no_follow && is_reparse_point(&path.symlink_metadata()?) {
        return Err(invalid(
            "extended attributes on a Windows reparse point are unavailable",
        ));
    }
    let name = path.to_string_lossy().replace('\\', "/");
    let name = if options.absolute {
        name.as_str()
    } else {
        name.trim_start_matches('/')
    };
    let attributes = if let Some(key) = options.name {
        vec![key.to_owned()]
    } else {
        stream_names(path)?
    };
    let show_value = options.dump || options.name.is_some() || options.only_values;
    let mut heading = false;
    for attr in attributes {
        if let Some(pattern) = &options.pattern
            && !pattern
                .is_match(&attr)
                .map_err(|error| invalid(error.to_string()))?
        {
            continue;
        }
        let data = if show_value {
            let target = stream_path(path, &attr);
            Some(fs::read(target).map_err(|error| match error.kind() {
                io::ErrorKind::NotFound => invalid(format!("{attr}: No such attribute")),
                _ => error,
            })?)
        } else {
            None
        };
        if options.only_values {
            if let Some(data) = data {
                output.write_all(&data)?;
            }
            continue;
        }
        if !heading {
            writeln!(output, "# file: {name}")?;
            heading = true;
        }
        write!(output, "{attr}")?;
        if let Some(data) = data {
            match options.encoding {
                Encoding::Hex => write!(output, "=0x{}", to_hex(&data))?,
                Encoding::Base64 => {
                    write!(
                        output,
                        "=0s{}",
                        base64_simd::STANDARD.encode_to_string(&data)
                    )?;
                }
                Encoding::Text | Encoding::Auto => {
                    if options.encoding == Encoding::Auto
                        && !data
                            .iter()
                            .all(|byte| matches!(byte, b' '..=b'~' | b'\n' | b'\r' | b'\t'))
                    {
                        write!(
                            output,
                            "=0s{}",
                            base64_simd::STANDARD.encode_to_string(&data)
                        )?;
                    } else {
                        output.write_all(b"=\"")?;
                        for byte in data {
                            match byte {
                                b'\\' | b'"' => output.write_all(&[b'\\', byte])?,
                                b' '..=b'~' => output.write_all(&[byte])?,
                                _ => write!(output, "\\{byte:03o}")?,
                            }
                        }
                        output.write_all(b"\"")?;
                    }
                }
            }
        }
        writeln!(output)?;
    }
    if heading {
        writeln!(output)?;
    }
    Ok(())
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Encoding {
    #[default]
    Auto,
    Text,
    Hex,
    Base64,
}

fn setfattr(arguments: &[OsString], errors: &mut dyn Write) -> io::Result<i32> {
    let mut key = None;
    let mut value = None;
    let mut remove = false;
    let mut flags = true;
    let mut no_follow = false;
    let mut files = Vec::new();
    let mut arguments = arguments.iter();
    while let Some(argument) = arguments.next() {
        let text = argument.to_str().unwrap_or_default();
        if flags && text == "--" {
            flags = false;
        } else if flags && matches!(text, "-h" | "--no-dereference") {
            no_follow = true;
        } else if flags && text.starts_with('-') {
            let (name, inline) = text
                .split_once('=')
                .map_or((text, None), |(name, value)| (name, Some(value)));
            let value_text = inline_or_next(inline, &mut arguments, name)?;
            match name {
                "-n" | "--name" | "-x" | "--remove" => {
                    if key.replace(value_text).is_some() {
                        return Err(invalid("specify one attribute to modify"));
                    }
                    remove = matches!(name, "-x" | "--remove");
                }
                "-v" | "--value" => value = Some(decode_value(value_text)?),
                _ => return Err(invalid(format!("unrecognized option '{text}'"))),
            }
        } else {
            files.push(windows_path(argument));
        }
    }
    let key = key.ok_or_else(|| invalid("specify -n NAME or -x NAME"))?;
    validate(key)?;
    if remove && value.is_some() {
        return Err(invalid("a value cannot be supplied with -x"));
    }
    attributes_visit("setfattr", files, false, errors, |path, link| {
        if link && no_follow {
            return Err(invalid(
                "extended attributes on a Windows reparse point are unavailable",
            ));
        }
        fs::metadata(path)?;
        let target = stream_path(path, key);
        if remove {
            fs::remove_file(target).map_err(|error| match error.kind() {
                io::ErrorKind::NotFound => invalid(format!("{key}: No such attribute")),
                _ => error,
            })
        } else {
            fs::write(target, value.as_deref().unwrap_or(b""))
        }
    })
}

fn decode_value(text: &str) -> io::Result<Vec<u8>> {
    if let Some(hex) = text.strip_prefix("0x") {
        from_hex(hex).ok_or_else(|| invalid("invalid hex value"))
    } else if let Some(base64) = text.strip_prefix("0s") {
        base64_simd::STANDARD
            .decode_to_vec(base64)
            .map_err(|_| invalid("invalid base64 value"))
    } else {
        let mut result = Vec::new();
        let mut bytes = text.as_bytes();
        if let Some(quoted) = bytes
            .strip_prefix(b"\"")
            .and_then(|bytes| bytes.strip_suffix(b"\""))
        {
            bytes = quoted;
        }
        while let Some((&byte, rest)) = bytes.split_first() {
            bytes = rest;
            if byte == b'\\' {
                if let [
                    first @ b'0'..=b'3',
                    second @ b'0'..=b'7',
                    third @ b'0'..=b'7',
                    tail @ ..,
                ] = bytes
                {
                    result.push((first - b'0') * 64 + (second - b'0') * 8 + (third - b'0'));
                    bytes = tail;
                    continue;
                }
                if let Some((&escaped, tail)) = bytes.split_first() {
                    result.push(escaped);
                    bytes = tail;
                    continue;
                }
            }
            result.push(byte);
        }
        Ok(result)
    }
}

fn validate(name: &str) -> io::Result<()> {
    if name.starts_with("user.")
        && (6..=120).contains(&name.len())
        && !name.bytes().any(|byte| byte.is_ascii_control())
    {
        Ok(())
    } else {
        Err(invalid(
            "Windows extended attributes require a user.* name up to 120 UTF-8 bytes",
        ))
    }
}

fn stream_path(path: &Path, name: &str) -> PathBuf {
    let mut path = path.as_os_str().to_os_string();
    path.push(format!(":{STREAM_PREFIX}{}:$DATA", to_hex(name.as_bytes())));
    path.into()
}

fn stream_names(path: &Path) -> io::Result<Vec<String>> {
    let path = wide(fs::canonicalize(path)?.as_os_str())?;
    let mut data = WIN32_FIND_STREAM_DATA::default();
    let handle = unsafe {
        FindFirstStreamW(
            path.as_ptr(),
            FindStreamInfoStandard,
            (&mut data as *mut WIN32_FIND_STREAM_DATA).cast(),
            0,
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return stream_end().map(|()| Vec::new());
    }
    let mut names = Vec::new();
    let result = loop {
        let end = data
            .cStreamName
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(data.cStreamName.len());
        let name = String::from_utf16_lossy(&data.cStreamName[..end]);
        if let Some(hex) = name
            .strip_prefix(&format!(":{STREAM_PREFIX}"))
            .and_then(|name| name.strip_suffix(":$DATA"))
            && let Some(name) = from_hex(hex).and_then(|bytes| String::from_utf8(bytes).ok())
            && validate(&name).is_ok()
        {
            names.push(name);
        }
        if unsafe { FindNextStreamW(handle, (&mut data as *mut WIN32_FIND_STREAM_DATA).cast()) }
            == 0
        {
            break stream_end();
        }
    };
    unsafe { FindClose(handle) };
    result?;
    names.sort();
    Ok(names)
}

fn stream_end() -> io::Result<()> {
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(ERROR_HANDLE_EOF as i32) {
        Ok(())
    } else {
        Err(error)
    }
}

fn to_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    bytes
        .iter()
        .flat_map(|byte| {
            [
                char::from(DIGITS[(byte >> 4) as usize]),
                char::from(DIGITS[(byte & 15) as usize]),
            ]
        })
        .collect()
}

fn from_hex(text: &str) -> Option<Vec<u8>> {
    let (pairs, remainder) = text.as_bytes().as_chunks::<2>();
    if !remainder.is_empty() {
        return None;
    }
    pairs
        .iter()
        .map(|digits| {
            let high = char::from(digits[0]).to_digit(16)? as u8;
            let low = char::from(digits[1]).to_digit(16)? as u8;
            Some(high << 4 | low)
        })
        .collect()
}

pub fn flags(
    command: &str,
    arguments: &[OsString],
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    if let Some(status) = help(command, arguments, output) {
        return status;
    }
    let result = if command == "chattr" {
        chattr(arguments, output, errors)
    } else {
        lsattr(arguments, output, errors)
    };
    status(command, result, errors)
}

fn lsattr(
    arguments: &[OsString],
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> io::Result<i32> {
    let mut files = Vec::new();
    let mut flags = true;
    let mut directory = false;
    let mut hidden = false;
    let mut recursive = false;
    for argument in arguments {
        let text = argument.to_str().unwrap_or_default();
        if flags && text == "--" {
            flags = false;
        } else if flags && let Some(short) = text.strip_prefix('-') {
            for option in short.chars() {
                match option {
                    'd' => directory = true,
                    'a' => hidden = true,
                    'R' => recursive = true,
                    _ => return Err(invalid(format!("invalid option -- '{option}'"))),
                }
            }
        } else {
            files.push(windows_path(argument));
        }
    }
    if files.is_empty() {
        files.push(PathBuf::from("."));
    }
    attributes_visit("lsattr", files, false, errors, |path, link| {
        if !directory && !link && path.is_dir() {
            list_directory(path, output, hidden, recursive)?;
        } else {
            print_flags(path, output)?;
        }
        Ok(())
    })
}

fn list_directory(
    directory: &Path,
    output: &mut dyn Write,
    hidden: bool,
    recursive: bool,
) -> io::Result<()> {
    let mut pending = vec![directory.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let mut children = fs::read_dir(&directory)?.collect::<Result<Vec<_>, _>>()?;
        children.sort_by_key(|entry| entry.file_name());
        for entry in children {
            if !hidden && entry.file_name().as_encoded_bytes().starts_with(b".") {
                continue;
            }
            let path = entry.path();
            let metadata = print_flags(&path, output)?;
            if recursive && metadata.is_dir() && !is_reparse_point(&metadata) {
                pending.push(path);
            }
        }
    }
    Ok(())
}

fn print_flags(path: &Path, output: &mut dyn Write) -> io::Result<fs::Metadata> {
    let metadata = path.symlink_metadata()?;
    for flag in FLAGS.bytes() {
        let enabled = match flag {
            b'i' => metadata.permissions().readonly(),
            b'c' => metadata.file_attributes() & FILE_ATTRIBUTE_COMPRESSED != 0,
            _ => false,
        };
        output.write_all(&[if enabled { flag } else { b'-' }])?;
    }
    let path = path.to_string_lossy().replace('\\', "/");
    writeln!(output, "--- {path}")?;
    Ok(metadata)
}

fn chattr(
    arguments: &[OsString],
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> io::Result<i32> {
    let mut files = Vec::new();
    let mut operations = Vec::new();
    let mut flags = true;
    let mut verbose = false;
    let mut recursive = false;
    for argument in arguments {
        let text = argument.to_str().unwrap_or_default();
        if flags && text == "--" {
            flags = false;
        } else if flags && text == "-R" {
            recursive = true;
        } else if flags && text == "-V" {
            verbose = true;
        } else if flags && files.is_empty() && text.starts_with(['+', '-', '=']) {
            let (operator, attributes) = text.split_at(1);
            if !attributes.bytes().all(|flag| matches!(flag, b'i' | b'c')) {
                return Err(invalid(
                    "Windows chattr supports i (read-only) and c (compression)",
                ));
            }
            operations.push((operator, attributes));
        } else {
            files.push(windows_path(argument));
        }
    }
    if operations.is_empty() {
        return Err(invalid("specify +, -, or = and attributes"));
    }
    attributes_visit("chattr", files, recursive, errors, |path, link| {
        if link {
            return Err(invalid("attributes on reparse points are unavailable"));
        }
        let metadata = path.symlink_metadata()?;
        let was_compressed = metadata.file_attributes() & FILE_ATTRIBUTE_COMPRESSED != 0;
        let was_readonly = metadata.permissions().readonly();
        let mut compressed = was_compressed;
        let mut readonly = was_readonly;
        for &(operator, attributes) in &operations {
            compressed = change_flag(operator, attributes, 'c', compressed);
            readonly = change_flag(operator, attributes, 'i', readonly);
        }
        if !readonly && was_readonly {
            update_readonly(path, &metadata, false)?;
        }
        if compressed != was_compressed
            && let Err(error) = compression(path, compressed)
        {
            if was_readonly && !readonly {
                update_readonly(path, &metadata, true)?;
            }
            return Err(error);
        }
        if readonly && !was_readonly {
            update_readonly(path, &metadata, true)?;
        }
        if verbose {
            print_flags(path, output)?;
        }
        Ok(())
    })
}

fn change_flag(operator: &str, mask: &str, flag: char, previous: bool) -> bool {
    match operator {
        "+" => previous || mask.contains(flag),
        "-" => previous && !mask.contains(flag),
        _ => mask.contains(flag),
    }
}

pub(crate) fn update_readonly(
    path: &Path,
    metadata: &fs::Metadata,
    readonly: bool,
) -> io::Result<()> {
    let mut permissions = metadata.permissions();
    permissions.set_readonly(readonly);
    fs::set_permissions(path, permissions)
}

fn compression(path: &Path, compressed: bool) -> io::Result<()> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    let code: u16 = u16::from(compressed);
    let mut returned = 0;
    if unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_SET_COMPRESSION,
            (&code as *const u16).cast(),
            size_of::<u16>() as u32,
            null_mut(),
            0,
            &mut returned,
            null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn attributes_visit(
    command: &str,
    files: Vec<PathBuf>,
    recursive: bool,
    errors: &mut dyn Write,
    mut operation: impl FnMut(&Path, bool) -> io::Result<()>,
) -> io::Result<i32> {
    if files.is_empty() {
        return Err(invalid("missing file operand"));
    }
    let mut pending: Vec<_> = files.into_iter().rev().collect();
    let mut status = 0;
    while let Some(path) = pending.pop() {
        let result = path.symlink_metadata().and_then(|metadata| {
            let link = is_reparse_point(&metadata);
            if recursive && metadata.is_dir() && !link {
                for entry in fs::read_dir(&path)? {
                    pending.push(entry?.path());
                }
            }
            operation(&path, link)
        });
        if let Err(error) = result {
            writeln!(errors, "{command}: {}: {error}", path.display())?;
            status = 1;
        }
    }
    Ok(status)
}

fn status(command: &str, result: io::Result<i32>, errors: &mut dyn Write) -> i32 {
    match result {
        Ok(status) => status,
        Err(error) => {
            let _ = writeln!(errors, "{command}: {error}");
            1
        }
    }
}

fn help(command: &str, args: &[OsString], output: &mut dyn Write) -> Option<i32> {
    if args == ["--help"] {
        Some(i32::from(
            writeln!(output, "Usage: {command} [OPTION]... FILE...").is_err(),
        ))
    } else if args == ["--version"] {
        Some(i32::from(
            writeln!(output, "{command} (wbash {})", env!("CARGO_PKG_VERSION")).is_err(),
        ))
    } else {
        None
    }
}

fn inline_or_next<'a>(
    inline: Option<&'a str>,
    args: &mut impl Iterator<Item = &'a OsString>,
    name: &str,
) -> io::Result<&'a str> {
    inline
        .or_else(|| args.next().and_then(|arg| arg.to_str()))
        .ok_or_else(|| invalid(format!("option '{name}' requires an argument")))
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}
