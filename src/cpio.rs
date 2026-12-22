mod header;

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use header::{Format, Header, TRAILER, padding};

use crate::files::windows_path;
use crate::glob::matches_pattern;
use crate::search::is_reparse_point;
use crate::tar::{archive_name, safe_member};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Create,
    Read,
    Pass,
}

struct Options {
    mode: Mode,
    format: Option<Format>,
    archive: Option<PathBuf>,
    directory: PathBuf,
    operands: Vec<String>,
    pattern_file: Option<PathBuf>,
    block_size: usize,
    list: bool,
    null: bool,
    parents: bool,
    newer: bool,
    preserve_times: bool,
    verbose: bool,
    quiet: bool,
    numeric: bool,
    reverse: bool,
    dereference: bool,
    stdout: bool,
    verify: bool,
    link: bool,
}

const USAGE: &str = "Usage: cpio -o [-0v] [-H bin|odc|newc|crc] [-F ARCHIVE]\n\
Usage: cpio -i [-dtmvun] [-F ARCHIVE] [PATTERN ...]\n\
Usage: cpio -p [-0dlmuv] DIRECTORY";

impl Options {
    fn parse(arguments: &[OsString]) -> Result<Self, String> {
        let mut mode = None;
        let mut options = Self {
            mode: Mode::Read,
            format: None,
            archive: None,
            directory: PathBuf::from("."),
            operands: Vec::new(),
            pattern_file: None,
            block_size: 512,
            list: false,
            null: false,
            parents: false,
            newer: true,
            preserve_times: false,
            verbose: false,
            quiet: false,
            numeric: false,
            reverse: false,
            dereference: false,
            stdout: false,
            verify: false,
            link: false,
        };
        let mut flags = true;
        let mut arguments = arguments.iter();
        while let Some(argument) = arguments.next() {
            let text = argument.to_str().ok_or("argument is not UTF-8")?;
            if flags && text == "--" {
                flags = false;
                continue;
            }
            if !flags || !text.starts_with('-') || text == "-" {
                options.operands.push(text.to_owned());
                continue;
            }
            let (letters, value) = if let Some(long) = text.strip_prefix("--") {
                let (name, value) = long
                    .split_once('=')
                    .map_or((long, None), |(key, val)| (key, Some(val)));
                let letter = match name {
                    "create" => "o",
                    "extract" => "i",
                    "pass-through" => "p",
                    "list" => "t",
                    "format" => "H",
                    "file" => "F",
                    "directory" => "D",
                    "pattern-file" => "E",
                    "io-size" => "C",
                    "block-size" => "B#",
                    "quiet" => "quiet",
                    "null" => "0",
                    "make-directories" => "d",
                    "unconditional" => "u",
                    "preserve-modification-time" => "m",
                    "verbose" => "v",
                    "numeric-uid-gid" => "n",
                    "nonmatching" => "f",
                    "dereference" => "L",
                    "link" => "l",
                    "to-stdout" => "stdout",
                    "only-verify-crc" => "verify",
                    "force-local"
                    | "no-preserve-owner"
                    | "no-absolute-filenames"
                    | "device-independent"
                    | "reproducible"
                    | "ignore-devno"
                    | "renumber-inodes" => "default",
                    _ => return Err(format!("unrecognized option '--{name}'")),
                };
                if value.is_some() && !matches!(letter, "H" | "F" | "D" | "E" | "C" | "B#") {
                    return Err(format!("option '--{name}' does not take an argument"));
                }
                (letter, value)
            } else {
                (&text[1..], None)
            };
            match letters {
                "quiet" => {
                    options.quiet = true;
                    continue;
                }
                "stdout" => {
                    options.stdout = true;
                    continue;
                }
                "verify" => {
                    options.verify = true;
                    continue;
                }
                "default" => continue,
                "B#" => {
                    options.block_size =
                        block_size(operand(&mut arguments, value, "block-size")?, 512)?;
                    continue;
                }
                _ => {}
            }
            let mut letters = letters.chars();
            while let Some(flag) = letters.next() {
                match flag {
                    'o' | 'i' | 'p' => {
                        let selected = match flag {
                            'o' => Mode::Create,
                            'p' => Mode::Pass,
                            _ => Mode::Read,
                        };
                        if mode.is_some_and(|mode| mode != selected) {
                            return Err("conflicting operation modes".into());
                        }
                        mode = Some(selected);
                    }
                    't' => options.list = true,
                    '0' => options.null = true,
                    'B' => options.block_size = 5120,
                    'c' => options.format = Some(Format::Newc),
                    'd' => options.parents = true,
                    'u' => options.newer = false,
                    'm' => options.preserve_times = true,
                    'v' => options.verbose = true,
                    'n' => options.numeric = true,
                    'f' => options.reverse = true,
                    'L' => options.dereference = true,
                    'l' => options.link = true,
                    'H' | 'F' | 'I' | 'O' | 'C' | 'D' | 'E' => {
                        let rest = letters.as_str();
                        let operand = operand(
                            &mut arguments,
                            value.or_else(|| (!rest.is_empty()).then_some(rest)),
                            &flag.to_string(),
                        )?;
                        match flag {
                            'H' => options.format = Some(Format::parse(operand)?),
                            'C' => options.block_size = block_size(operand, 1)?,
                            'D' => options.directory = windows_path(operand.as_ref()),
                            'E' => options.pattern_file = Some(windows_path(operand.as_ref())),
                            _ if operand == "-" => options.archive = None,
                            _ => options.archive = Some(PathBuf::from(operand)),
                        }
                        break;
                    }
                    _ => return Err(format!("invalid option -- '{flag}'")),
                }
            }
        }
        options.mode = match (mode, options.list) {
            (Some(Mode::Create | Mode::Pass), true) => {
                return Err("conflicting operation modes".into());
            }
            (Some(mode), _) => mode,
            (None, true) => Mode::Read,
            (None, false) => return Err("specify -o, -i, -t, or -p".into()),
        };
        match options.mode {
            Mode::Create if !options.operands.is_empty() => return Err("too many arguments".into()),
            Mode::Pass if options.operands.len() != 1 => {
                return Err("specify one destination directory".into());
            }
            _ => {}
        }
        Ok(options)
    }
}

fn operand<'a>(
    remaining: &mut impl Iterator<Item = &'a OsString>,
    value: Option<&'a str>,
    option: &str,
) -> Result<&'a str, String> {
    value
        .or_else(|| remaining.next().and_then(|value| value.to_str()))
        .ok_or_else(|| format!("option '{option}' requires an argument"))
}

fn block_size(value: &str, unit: usize) -> Result<usize, String> {
    value
        .parse::<usize>()
        .ok()
        .and_then(|size| size.checked_mul(unit))
        .filter(|size| *size > 0 && *size <= u32::MAX as usize)
        .ok_or_else(|| format!("invalid block size '{value}'"))
}

pub fn cpio(
    arguments: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    if arguments
        .iter()
        .any(|arg| matches!(arg.to_str(), Some("--help" | "--usage" | "-?")))
    {
        return i32::from(writeln!(output, "{USAGE}").is_err());
    }
    if arguments == ["--version"] {
        return i32::from(writeln!(output, "cpio (wbash {})", env!("CARGO_PKG_VERSION")).is_err());
    }
    let options = match Options::parse(arguments) {
        Ok(options) => options,
        Err(error) => {
            let _ = writeln!(errors, "cpio: {error}");
            return 64;
        }
    };
    match run(options, input, output, errors) {
        Ok(status) => status,
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => 0,
        Err(error) => {
            let _ = writeln!(errors, "cpio: {error}");
            2
        }
    }
}

fn run(
    mut options: Options,
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> io::Result<i32> {
    match options.mode {
        Mode::Create => {
            if let Some(archive) = &options.archive {
                let path = windows_path(archive.as_os_str());
                let mut file = tempfile::NamedTempFile::new_in(parent(&path))
                    .map_err(|error| archive_error(archive, error))?;
                let status = create(&options, input, &mut file, errors)?;
                file.persist(path).map_err(|failure| failure.error)?;
                Ok(status)
            } else {
                create(&options, input, output, errors)
            }
        }
        Mode::Read => {
            if let Some(path) = &options.pattern_file {
                let patterns = fs::read_to_string(path)?;
                options.operands.extend(patterns.lines().map(str::to_owned));
            }
            if let Some(archive) = &options.archive {
                let mut file = File::open(windows_path(archive.as_os_str()))
                    .map_err(|error| archive_error(archive, error))?;
                read_archive(&options, &mut file, output, errors)
            } else {
                read_archive(&options, input, output, errors)
            }
        }
        Mode::Pass => pass(&options, input, errors),
    }
}

fn archive_error(path: &Path, error: io::Error) -> io::Error {
    let reason = if error.kind() == io::ErrorKind::NotFound {
        "No such file or directory".to_owned()
    } else {
        error.to_string()
    };
    io::Error::new(
        error.kind(),
        format!("Cannot open {}: {reason}", path.display()),
    )
}

fn names(input: &mut dyn Read, nul: bool) -> impl Iterator<Item = io::Result<String>> {
    BufReader::new(input)
        .split(if nul { 0 } else { b'\n' })
        .map(move |result| {
            let mut name = result?;
            if !nul && cfg!(windows) && name.last() == Some(&b'\r') {
                name.pop();
            }
            String::from_utf8(name).map_err(|_| invalid("file name is not UTF-8"))
        })
}

fn create(
    options: &Options,
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> io::Result<i32> {
    let format = options.format.unwrap_or_default();
    let mut output = Counter {
        stream: output,
        bytes: 0,
    };
    let mut status = 0;
    let mut inode = 0_u32;
    for name in names(input, options.null) {
        let name = name?;
        if name.is_empty() {
            continue;
        }
        inode = inode
            .checked_add(1)
            .ok_or_else(|| invalid("too many archive entries"))?;
        let path = options.directory.join(windows_path(name.as_ref()));
        let name = source_name(&name);
        match entry_header(&path, name, inode, format, options.dereference) {
            Ok((header, mut file)) => {
                header.write(&mut output)?;
                if let Some(file) = &mut file {
                    let checksum = transfer(file, &mut output, header.size, format == Format::Crc)?;
                    if format == Format::Crc && checksum != header.checksum {
                        return Err(invalid(format!(
                            "{}: file changed during archiving",
                            header.name
                        )));
                    }
                }
                output.write_all(&[0; 3][..format.pad_data(header.size)])?;
                if options.verbose {
                    writeln!(errors, "{}", header.name)?;
                }
            }
            Err(error) => {
                writeln!(errors, "cpio: {}: {error}", path.display())?;
                status = 2;
            }
        }
    }
    Header {
        name: TRAILER.into(),
        links: 1,
        format,
        ..Header::default()
    }
    .write(&mut output)?;
    let mut remaining = padding(
        options.block_size,
        (output.bytes % options.block_size as u64) as usize,
    );
    let zeroes = [0; 8192];
    while remaining != 0 {
        let count = remaining.min(zeroes.len());
        output.write_all(&zeroes[..count])?;
        remaining -= count;
    }
    blocks(options, output.bytes, errors)?;
    Ok(status)
}

fn source_name(name: &str) -> String {
    let native = windows_path(name.as_ref());
    let name = archive_name(&native);
    let name = match native.components().next() {
        Some(Component::Prefix(prefix)) => name.get(prefix.as_os_str().len()..).unwrap_or(&name),
        _ => &name,
    };
    let name = name.trim_end_matches('/');
    let name = name.trim_start_matches("./").trim_start_matches('/');
    if name.is_empty() {
        ".".into()
    } else {
        name.into()
    }
}

fn entry_header(
    path: &Path,
    name: String,
    inode: u32,
    format: Format,
    dereference: bool,
) -> io::Result<(Header, Option<File>)> {
    if name.contains('\0') || name == TRAILER {
        return Err(invalid("invalid archive member name"));
    }
    let metadata = if dereference {
        path.metadata()?
    } else {
        path.symlink_metadata()?
    };
    let directory = metadata.is_dir();
    if (!directory && !metadata.is_file()) || !dereference && is_reparse_point(&metadata) {
        return Err(invalid("unsupported file type"));
    }
    let mode = if directory {
        0o040755
    } else if metadata.permissions().readonly() {
        0o100444
    } else {
        0o100644
    };
    let modified = metadata
        .modified()?
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs());
    let mut file = if directory {
        None
    } else {
        Some(File::open(path)?)
    };
    let size = if directory { 0 } else { metadata.len() };
    let mut checksum = 0;
    if format == Format::Crc
        && let Some(file) = &mut file
    {
        checksum = transfer(file, &mut io::sink(), size, true)?;
        file.rewind()?;
    }
    Ok((
        Header {
            format,
            inode,
            mode,
            links: if directory { 2 } else { 1 },
            modified,
            size,
            checksum,
            name,
            ..Header::default()
        },
        file,
    ))
}

fn read_archive(
    options: &Options,
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> io::Result<i32> {
    let mut input = Counter {
        stream: BufReader::new(input),
        bytes: 0,
    };
    let mut links = HashMap::<_, LinkGroup>::new();
    let mut status = 0;
    let mut directories = Vec::new();
    loop {
        let header = Header::read(&mut input).map_err(|error| {
            if error.kind() == io::ErrorKind::UnexpectedEof {
                invalid("premature end of archive")
            } else {
                error
            }
        })?;
        if header.name == TRAILER {
            break;
        }
        if options.format.is_some_and(|format| {
            format != header.format
                && !(format == Format::Binary && header.format == Format::BigEndian)
        }) {
            return Err(invalid("archive format differs from -H"));
        }
        let matches = options.operands.is_empty()
            || options
                .operands
                .iter()
                .any(|pattern| matches_pattern(pattern, &header.name));
        let selected = matches != options.reverse;
        let mut transferred = false;
        let kind = header.mode & 0o170000;
        if selected && options.list {
            print_entry(&header, options, output)?;
        } else if selected && options.stdout && kind == 0o100000 && !options.verify {
            verify_member(&header, &mut input, output)?;
            transferred = true;
        } else if selected && !options.stdout && !options.verify {
            let relative = safe_member(Path::new(&header.name))?;
            let target = target_path(&options.directory, &relative, options.parents)?;
            match kind {
                0o040000 => {
                    make_directory(&target)?;
                    directories.push((target, header.modified));
                }
                0o100000 if !should_write(&target, header.modified, options.newer)? => {
                    writeln!(
                        errors,
                        "cpio: {} not created: newer or same age version exists",
                        header.name
                    )?;
                }
                0o100000 => {
                    if let Some(key) = header.hardlink_key() {
                        let group = links.entry(key).or_default();
                        if header.size == 0 && group.existing.is_none() {
                            group.pending.push(target);
                            group.modified = header.modified;
                            group.mode = header.mode;
                        } else if let Some(existing) = &group.existing {
                            persist_link(existing, &target)?;
                        } else {
                            save(&target, &header, &mut input, options)?;
                            transferred = true;
                            for pending in group.pending.drain(..) {
                                persist_link(&target, &pending)?;
                            }
                            group.existing = Some(target);
                        }
                    } else {
                        save(&target, &header, &mut input, options)?;
                        transferred = true;
                    }
                }
                _ => {
                    writeln!(
                        errors,
                        "cpio: {}: unsupported archive member type",
                        header.name
                    )?;
                    status = 2;
                }
            }
            if options.verbose {
                writeln!(errors, "{}", header.name)?;
            }
        }
        if !transferred {
            verify_member(&header, &mut input, &mut io::sink())?;
        }
        input.read_exact(&mut [0; 3][..header.format.pad_data(header.size)])?;
    }
    for group in links.into_values() {
        if let Some((first, rest)) = group.pending.split_first() {
            let header = Header {
                mode: group.mode,
                modified: group.modified,
                ..Header::default()
            };
            save(first, &header, &mut io::empty(), options)?;
            for path in rest {
                persist_link(first, path)?;
            }
        }
    }
    if options.preserve_times {
        for (path, modified) in directories.into_iter().rev() {
            set_directory_time(&path, timestamp(modified)?)?;
        }
    }
    blocks(options, input.bytes, errors)?;
    Ok(status)
}

#[derive(Default)]
struct LinkGroup {
    existing: Option<PathBuf>,
    pending: Vec<PathBuf>,
    modified: u64,
    mode: u32,
}

fn pass(options: &Options, input: &mut dyn Read, errors: &mut dyn Write) -> io::Result<i32> {
    let root = options
        .directory
        .join(windows_path(options.operands[0].as_ref()))
        .canonicalize()?;
    if !root.is_dir() {
        return Err(invalid("destination is not a directory"));
    }
    let mut bytes = 0_u64;
    let mut status = 0;
    let mut directories = Vec::new();
    for name in names(input, options.null) {
        let name = name?;
        if name.is_empty() {
            continue;
        }
        let source = options.directory.join(windows_path(name.as_ref()));
        let relative = safe_member(Path::new(&source_name(&name)))?;
        let target = target_path(&root, &relative, options.parents)?;
        let (header, file) = match entry_header(&source, name, 0, Format::Newc, options.dereference)
        {
            Ok(entry) => entry,
            Err(error) => {
                writeln!(errors, "cpio: {}: {error}", source.display())?;
                status = 2;
                continue;
            }
        };
        if let Some(mut file) = file {
            if !should_write(&target, header.modified, options.newer)? {
                continue;
            }
            if !options.link || persist_link(&source, &target).is_err() {
                save(&target, &header, &mut file, options)?;
                bytes = bytes.saturating_add(header.size);
            }
        } else {
            make_directory(&target)?;
            directories.push((target.clone(), header.modified));
        }
        if options.verbose {
            writeln!(errors, "{}", target.display())?;
        }
    }
    if options.preserve_times {
        for (path, modified) in directories.into_iter().rev() {
            set_directory_time(&path, timestamp(modified)?)?;
        }
    }
    blocks(options, bytes, errors)?;
    Ok(status)
}

fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

fn target_path(root: &Path, relative: &Path, create: bool) -> io::Result<PathBuf> {
    let mut target = root.to_path_buf();
    if let Some(parent) = relative.parent() {
        for component in parent.components() {
            if let Component::Normal(name) = component {
                target.push(name);
                if create {
                    make_directory(&target)?;
                } else {
                    directory_metadata(&target, &target.symlink_metadata()?)?;
                }
            }
        }
    }
    Ok(root.join(relative))
}

fn make_directory(path: &Path) -> io::Result<()> {
    match fs::create_dir(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            directory_metadata(path, &path.symlink_metadata()?)
        }
        Err(error) => Err(error),
    }
}

fn directory_metadata(path: &Path, metadata: &fs::Metadata) -> io::Result<()> {
    if metadata.is_dir() && !is_reparse_point(metadata) {
        Ok(())
    } else {
        Err(invalid(format!(
            "unsafe extraction directory: {}",
            path.display()
        )))
    }
}

fn should_write(path: &Path, modified: u64, newer: bool) -> io::Result<bool> {
    match path.symlink_metadata() {
        Ok(metadata) if !metadata.is_file() || is_reparse_point(&metadata) => Err(invalid(
            format!("unsafe extraction target: {}", path.display()),
        )),
        Ok(metadata) => {
            Ok(!newer || metadata.modified().unwrap_or(UNIX_EPOCH) < timestamp(modified)?)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error),
    }
}

fn save(path: &Path, header: &Header, input: &mut dyn Read, options: &Options) -> io::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(parent(path))?;
    verify_member(header, input, &mut file)?;
    if options.preserve_times {
        file.as_file().set_modified(timestamp(header.modified)?)?;
    }
    let file = persist(file, path)?;
    #[cfg(windows)]
    {
        let mut permissions = file.metadata()?.permissions();
        permissions.set_readonly(header.mode & 0o200 == 0 && header.mode != 0);
        file.set_permissions(permissions)?;
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(header.mode & 0o777))?;
    }
    Ok(())
}

fn persist(file: tempfile::NamedTempFile, path: &Path) -> io::Result<File> {
    #[cfg(windows)]
    if path
        .symlink_metadata()
        .is_ok_and(|metadata| metadata.permissions().readonly() && !is_reparse_point(&metadata))
    {
        crate::windows_metadata::replace_readonly(file.path(), path)?;
        return Ok(file.into_file());
    }
    file.persist(path).map_err(|failure| failure.error)
}

fn persist_link(source: &Path, target: &Path) -> io::Result<()> {
    let directory = tempfile::Builder::new()
        .prefix(".wbash-cpio-")
        .tempdir_in(parent(target))?;
    let link = directory.path().join("link");
    fs::hard_link(source, &link)?;
    #[cfg(windows)]
    if target
        .symlink_metadata()
        .is_ok_and(|metadata| metadata.permissions().readonly() && !is_reparse_point(&metadata))
    {
        return crate::windows_metadata::replace_readonly(&link, target);
    }
    fs::rename(link, target)
}

fn verify_member(header: &Header, input: &mut dyn Read, output: &mut dyn Write) -> io::Result<()> {
    let checked = header.format == Format::Crc && header.mode & 0o170000 == 0o100000;
    let checksum = transfer(input, output, header.size, checked)?;
    if checked && checksum != header.checksum {
        return Err(invalid(format!("{}: checksum mismatch", header.name)));
    }
    Ok(())
}

fn transfer(
    input: &mut dyn Read,
    output: &mut dyn Write,
    size: u64,
    checksum: bool,
) -> io::Result<u32> {
    let mut input = input.take(size);
    if !checksum {
        if io::copy(&mut input, output)? != size {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "premature end of file",
            ));
        }
        return Ok(0);
    }
    let mut sum = 0_u32;
    let mut buffer = [0; 8192];
    while input.limit() != 0 {
        let count = input.read(&mut buffer)?;
        if count == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "premature end of file",
            ));
        }
        sum = buffer[..count]
            .iter()
            .fold(sum, |sum, &byte| sum.wrapping_add(u32::from(byte)));
        output.write_all(&buffer[..count])?;
    }
    Ok(sum)
}

fn timestamp(seconds: u64) -> io::Result<SystemTime> {
    UNIX_EPOCH
        .checked_add(Duration::from_secs(seconds))
        .ok_or_else(|| invalid("invalid modification time"))
}

fn set_directory_time(path: &Path, time: SystemTime) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
        fs::OpenOptions::new()
            .write(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)?
            .set_modified(time)
    }
    #[cfg(not(windows))]
    File::open(path)?.set_modified(time)
}

fn print_entry(header: &Header, options: &Options, output: &mut dyn Write) -> io::Result<()> {
    if !options.verbose {
        return writeln!(output, "{}", header.name);
    }
    let uid = if !options.numeric && header.uid == 0 {
        "root".into()
    } else {
        header.uid.to_string()
    };
    let gid = if !options.numeric && header.gid == 0 {
        "root".into()
    } else {
        header.gid.to_string()
    };
    let time = jiff::Timestamp::try_from(timestamp(header.modified)?)
        .map_err(io::Error::other)?
        .in_tz("UTC")
        .map_err(io::Error::other)?;
    let date = if SystemTime::now()
        .duration_since(timestamp(header.modified)?)
        .is_ok_and(|age| age.as_secs() < 180 * 86400)
    {
        format!("{}", time.strftime("%b %e %H:%M"))
    } else {
        format!("{}", time.strftime("%b %e  %Y"))
    };
    let name = header
        .name
        .replace('\\', "\\\\")
        .replace(' ', "\\ ")
        .replace('\n', "\\n")
        .replace('\t', "\\t");
    writeln!(
        output,
        "{} {:>3} {uid:<8} {gid:<8} {:>8} {date} {name}",
        crate::file_modes::unix_permissions(header.mode),
        header.links,
        header.size
    )
}

struct Counter<Stream> {
    stream: Stream,
    bytes: u64,
}

impl<Stream: Read> Read for Counter<Stream> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.stream.read(buffer)?;
        self.bytes += count as u64;
        Ok(count)
    }
}

impl<Stream: Write> Write for Counter<Stream> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let count = self.stream.write(buffer)?;
        self.bytes += count as u64;
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

fn blocks(options: &Options, bytes: u64, errors: &mut dyn Write) -> io::Result<()> {
    if !options.quiet {
        let count = bytes.div_ceil(options.block_size as u64);
        let label = if count == 1 { "block" } else { "blocks" };
        writeln!(errors, "{count} {label}")?;
    }
    Ok(())
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}
