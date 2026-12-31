use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;

pub(crate) fn read_row(input: &mut dyn Read, buffer: &mut [u8]) -> io::Result<usize> {
    let mut length = 0;
    while length < buffer.len() {
        match input.read(&mut buffer[length..]) {
            Ok(0) => break,
            Ok(count) => length += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(length)
}

pub fn cat(
    arguments: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    cat_with_descriptors(arguments, input, output, errors, &BTreeMap::new())
}

pub fn cat_with_descriptors(
    arguments: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
    descriptors: &BTreeMap<u32, File>,
) -> i32 {
    let (visual, operands) = match cat_operands(arguments) {
        Ok(operands) => operands,
        Err(option) => {
            let _ = writeln!(
                errors,
                "cat: unsupported option {}",
                option.to_string_lossy()
            );
            return 2;
        }
    };
    let mut status = 0;
    for operand in operands {
        let result =
            if operand == "-" || matches!(operand.to_str(), Some("/dev/stdin" | "/dev/fd/0")) {
                copy_cat(input, output, visual)
            } else if let Some(fd) = extra_descriptor(operand) {
                descriptors
                    .get(&fd)
                    .ok_or_else(|| io::Error::other("Bad file descriptor"))
                    .and_then(File::try_clone)
                    .and_then(|mut file| copy_cat(&mut file, output, visual))
            } else {
                File::open(windows_path(operand))
                    .and_then(|mut file| copy_cat(&mut file, output, visual))
            };
        if let Err(error) = result {
            if error.kind() == io::ErrorKind::BrokenPipe {
                return status;
            }
            let _ = writeln!(errors, "cat: {}: {error}", operand.to_string_lossy());
            status = 1;
        }
    }
    status
}

fn extra_descriptor(path: &OsStr) -> Option<u32> {
    path.to_str()?
        .strip_prefix("/dev/fd/")
        .filter(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))?
        .parse()
        .ok()
        .filter(|fd| *fd >= 3)
}

fn cat_operands(arguments: &[OsString]) -> Result<(bool, Vec<&OsStr>), &OsStr> {
    let mut operands = Vec::new();
    let mut visual = false;
    let mut parse_options = true;
    for argument in arguments {
        if parse_options {
            if argument == "--" {
                parse_options = false;
                continue;
            }
            if argument != "-" && argument.as_encoded_bytes().starts_with(b"-") {
                for option in &argument.as_encoded_bytes()[1..] {
                    match option {
                        b'v' => visual = true,
                        _ => return Err(argument),
                    }
                }
                continue;
            }
        }
        operands.push(argument.as_os_str());
    }
    if operands.is_empty() {
        operands.push(OsStr::new("-"));
    }
    Ok((visual, operands))
}

fn copy_cat(input: &mut dyn Read, output: &mut dyn Write, visual: bool) -> io::Result<u64> {
    if !visual {
        return io::copy(input, output);
    }
    let mut buffer = [0u8; 8192];
    let mut total = 0;
    loop {
        match input.read(&mut buffer) {
            Ok(0) => return Ok(total),
            Ok(count) => {
                let mut escaped = Vec::with_capacity(count * 2);
                for &byte in &buffer[..count] {
                    write_visual_byte(byte, &mut escaped);
                }
                output.write_all(&escaped)?;
                total += count as u64;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
}

fn write_visual_byte(byte: u8, output: &mut Vec<u8>) {
    if byte >= 0x80 {
        output.extend_from_slice(b"M-");
        write_visual_byte(byte & 0x7f, output);
    } else if byte == 0x7f {
        output.extend_from_slice(b"^?");
    } else if byte < 0x20 && byte != b'\t' && byte != b'\n' {
        output.push(b'^');
        output.push(byte + 64);
    } else {
        output.push(byte);
    }
}

pub fn head(
    arguments: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let (count, _, operands) = match line_operands(arguments, false) {
        Ok(options) => options,
        Err(message) => {
            let _ = writeln!(errors, "head: {message}");
            return 2;
        }
    };
    let input = &mut BufReader::new(input);
    let mut status = 0;
    let mut wrote_header = false;
    let multiple_files = operands.len() > 1;
    for operand in operands {
        let result = (|| {
            let mut file_reader;
            let reader: &mut dyn BufRead = if operand == "-" {
                input
            } else {
                file_reader = BufReader::new(File::open(windows_path(operand))?);
                &mut file_reader
            };
            if multiple_files {
                let label = if operand == "-" {
                    "standard input".into()
                } else {
                    operand.to_string_lossy()
                };
                if wrote_header {
                    writeln!(output)?;
                }
                writeln!(output, "==> {label} <==")?;
                wrote_header = true;
            }
            copy_first_lines(reader, output, count)
        })();
        if let Err(error) = result {
            if error.kind() == io::ErrorKind::BrokenPipe {
                return status;
            }
            let _ = writeln!(errors, "head: {}: {error}", operand.to_string_lossy());
            status = 1;
        }
    }
    status
}

fn line_operands(
    arguments: &[OsString],
    allow_follow: bool,
) -> Result<(u64, bool, Vec<&OsStr>), String> {
    let mut operands = Vec::new();
    let mut count = 10;
    let mut follow = false;
    let mut parse_options = true;
    let mut arguments = arguments.iter();
    while let Some(argument) = arguments.next() {
        if parse_options && argument != "-" && argument.as_encoded_bytes().starts_with(b"-") {
            if argument == "--" {
                parse_options = false;
                continue;
            }
            let option = argument.to_string_lossy();
            if allow_follow && option == "-f" {
                follow = true;
                continue;
            }
            let value = if option == "-n" {
                arguments
                    .next()
                    .ok_or_else(|| "option -n requires a line count".to_string())?
                    .to_string_lossy()
            } else if let Some(value) = option.strip_prefix("-n") {
                value.into()
            } else {
                return Err(format!("unsupported option {option}"));
            };
            count = value
                .parse()
                .map_err(|_| format!("invalid line count: {value}"))?;
        } else {
            operands.push(argument.as_os_str());
        }
    }
    if operands.is_empty() {
        operands.push(OsStr::new("-"));
    }
    Ok((count, follow, operands))
}

fn copy_first_lines(
    input: &mut dyn BufRead,
    output: &mut dyn Write,
    mut remaining: u64,
) -> io::Result<()> {
    while remaining > 0 {
        let chunk = input.fill_buf()?;
        if chunk.is_empty() {
            break;
        }
        let mut used = chunk.len();
        for (position, byte) in chunk.iter().enumerate() {
            if *byte == b'\n' {
                remaining -= 1;
                if remaining == 0 {
                    used = position + 1;
                    break;
                }
            }
        }
        output.write_all(&chunk[..used])?;
        input.consume(used);
    }
    Ok(())
}

pub fn tail(
    arguments: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let (count, follow, operands) = match line_operands(arguments, true) {
        Ok(options) => options,
        Err(message) => {
            let _ = writeln!(errors, "tail: {message}");
            return 2;
        }
    };
    let mut status = 0;
    let mut open_files = Vec::new();
    let mut last = None;
    let multiple = operands.len() > 1;
    for operand in operands {
        let result = (|| {
            let mut file = if operand == "-" {
                None
            } else {
                Some(File::open(windows_path(operand))?)
            };
            if multiple {
                tail_header(operand, output, last.is_some())?;
                last = Some(operand);
            }
            match &mut file {
                Some(file) => {
                    let end = file.seek(SeekFrom::End(0))?;
                    let start = tail_start(file, count, end)?;
                    file.seek(SeekFrom::Start(start))?;
                    let bytes = io::copy(&mut file.take(end - start), output)?;
                    if follow {
                        open_files.push((file.try_clone()?, start + bytes, operand));
                    }
                    Ok(())
                }
                None => tail_lines(BufReader::new(&mut *input), output, count),
            }
        })();
        if let Err(error) = result {
            if error.kind() == io::ErrorKind::BrokenPipe {
                return status;
            }
            let _ = writeln!(errors, "tail: {}: {error}", operand.to_string_lossy());
            status = 1;
        }
    }

    while !open_files.is_empty() {
        if let Err(error) = output.flush() {
            if error.kind() != io::ErrorKind::BrokenPipe {
                let _ = writeln!(errors, "tail: {error}");
                return 1;
            }
            return status;
        }
        std::thread::sleep(std::time::Duration::from_millis(150));
        open_files.retain_mut(|(file, position, operand)| {
            let result = (|| {
                let length = file.metadata()?.len();
                if length < *position {
                    *position = file.seek(SeekFrom::Start(0))?;
                }
                if length > *position {
                    if multiple && last != Some(*operand) {
                        tail_header(operand, output, true)?;
                        last = Some(*operand);
                    }
                    *position += io::copy(file, output)?;
                }
                Ok::<_, io::Error>(())
            })();
            match result {
                Ok(()) => true,
                Err(error) if error.kind() == io::ErrorKind::BrokenPipe => false,
                Err(error) => {
                    let _ = writeln!(errors, "tail: {}: {error}", operand.to_string_lossy());
                    status = 1;
                    false
                }
            }
        });
    }
    status
}

fn tail_start(file: &mut File, mut count: u64, end: u64) -> io::Result<u64> {
    if count == 0 {
        return Ok(end);
    }
    let mut buffer = [0; 8192];
    let mut position = end;
    while position != 0 {
        let size = position.min(buffer.len() as u64) as usize;
        position -= size as u64;
        file.seek(SeekFrom::Start(position))?;
        file.read_exact(&mut buffer[..size])?;
        for (index, byte) in buffer[..size].iter().enumerate().rev() {
            let offset = position + index as u64 + 1;
            if *byte == b'\n' && offset != end {
                count -= 1;
                if count == 0 {
                    return Ok(offset);
                }
            }
        }
    }
    Ok(0)
}

fn tail_lines(mut input: impl BufRead, output: &mut dyn Write, count: u64) -> io::Result<()> {
    if count == 0 {
        return io::copy(&mut input, &mut io::sink()).map(|_| ());
    }
    let mut lines = std::collections::VecDeque::<Vec<u8>>::new();
    let mut line = Vec::new();
    while input.read_until(b'\n', &mut line)? > 0 {
        lines.push_back(line);
        line = if lines.len() as u64 > count {
            lines.pop_front().unwrap()
        } else {
            Vec::new()
        };
        line.clear();
    }
    for line in lines {
        output.write_all(&line)?;
    }
    Ok(())
}

fn tail_header(operand: &OsStr, output: &mut dyn Write, blank_line: bool) -> io::Result<()> {
    if blank_line {
        writeln!(output)?;
    }
    let label = if operand == "-" {
        "standard input".into()
    } else {
        operand.to_string_lossy()
    };
    writeln!(output, "==> {label} <==")
}

pub(crate) fn display_path(path: &std::path::Path) -> PathBuf {
    #[cfg(windows)]
    if let Some(value) = path.to_str() {
        if let Some(rest) = value.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = value.strip_prefix(r"\\?\")
            && matches!(rest.as_bytes(), [drive, b':', ..] if drive.is_ascii_alphabetic())
        {
            return PathBuf::from(rest);
        }
    }
    path.to_path_buf()
}

pub fn windows_path(value: &OsStr) -> PathBuf {
    #[cfg(windows)]
    {
        if value == OsStr::new("/dev/null") {
            return PathBuf::from("NUL");
        }
        if let Some(text) = value.to_str()
            && let Some(rest) = text.strip_prefix("/tmp")
            && (rest.is_empty() || rest.starts_with('/'))
        {
            let mut path = std::env::var_os("TMPDIR")
                .or_else(|| std::env::var_os("TEMP"))
                .map_or_else(std::env::temp_dir, PathBuf::from);
            if !rest.is_empty() {
                path.push(rest.trim_start_matches('/'));
            }
            return path;
        }
        use std::os::windows::ffi::{OsStrExt, OsStringExt};

        let wide: Vec<_> = value
            .encode_wide()
            .map(|character| {
                if character == u16::from(b'/') {
                    u16::from(b'\\')
                } else {
                    character
                }
            })
            .collect();
        PathBuf::from(OsString::from_wide(&wide))
    }
    #[cfg(not(windows))]
    {
        PathBuf::from(value)
    }
}

pub fn split_path_list(value: &OsStr) -> Vec<PathBuf> {
    if value.as_encoded_bytes().is_empty() {
        return Vec::new();
    }
    #[cfg(windows)]
    {
        let text = value.to_string_lossy();
        if !text.contains(';') && text.contains(':') {
            let bytes = text.as_bytes();
            let mut parts = Vec::new();
            let mut start = 0;
            for (index, &byte) in bytes.iter().enumerate() {
                if byte == b':' && !(index == start + 1 && bytes[start].is_ascii_alphabetic()) {
                    parts.push(&text[start..index]);
                    start = index + 1;
                }
            }
            parts.push(&text[start..]);
            if parts.len() > 1 {
                return parts
                    .into_iter()
                    .map(|part| windows_path(OsStr::new(part)))
                    .collect();
            }
        }
    }
    std::env::split_paths(value).collect()
}
