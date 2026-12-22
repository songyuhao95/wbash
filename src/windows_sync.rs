use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Component, Path, PathBuf, Prefix};

use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, GetDriveTypeW, GetLogicalDrives,
    GetVolumeNameForVolumeMountPointW,
};
use windows_sys::Win32::System::WindowsProgramming::{DRIVE_FIXED, DRIVE_REMOVABLE};

use crate::files::windows_path;
use crate::search::is_reparse_point;
use crate::windows_metadata::Volume;
use crate::windows_permissions::wide;

pub fn sync(arguments: &[OsString], output: &mut dyn Write, errors: &mut dyn Write) -> i32 {
    if let Some(status) = help("sync", arguments, output) {
        return status;
    }
    let result = (|| {
        let mut files = Vec::new();
        let mut data = false;
        let mut filesystem = false;
        let mut flags = true;
        for argument in arguments {
            let text = argument.to_str().unwrap_or_default();
            if flags && text == "--" {
                flags = false;
            } else if flags && matches!(text, "-d" | "--data") {
                data = true;
            } else if flags && matches!(text, "-f" | "--file-system") {
                filesystem = true;
            } else if flags && text.starts_with('-') && text != "-" {
                return Err(invalid(format!("unrecognized option '{text}'")));
            } else {
                files.push(windows_path(argument));
            }
        }
        if data && filesystem {
            return Err(invalid("cannot specify both --data and --file-system"));
        }
        if files.is_empty() {
            if data || filesystem {
                return Err(invalid("missing file operand"));
            }
            return sync_volumes(errors);
        }
        let mut status = 0;
        let mut volumes = std::collections::HashSet::new();
        for path in files {
            let result = if filesystem {
                crate::windows_metadata::open(&path, true).and_then(|file| {
                    let volume = Volume::read(file.as_raw_handle())?;
                    if volumes.insert(volume.root.clone()) {
                        sync_volume(&volume.root)
                    } else {
                        Ok(())
                    }
                })
            } else {
                OpenOptions::new()
                    .write(true)
                    .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                    .open(&path)
                    .and_then(|file| {
                        if data {
                            file.sync_data()
                        } else {
                            file.sync_all()
                        }
                    })
            };
            if let Err(error) = result {
                writeln!(errors, "sync: {}: {error}", path.display())?;
                status = 1;
            }
        }
        Ok(status)
    })();
    status("sync", result, errors)
}

fn sync_volumes(errors: &mut dyn Write) -> io::Result<i32> {
    let drives = unsafe { GetLogicalDrives() };
    if drives == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut status = 0;
    for (index, letter) in (b'A'..=b'Z').enumerate() {
        if drives & (1 << index) == 0 {
            continue;
        }
        let path = format!("{}:\\", char::from(letter));
        let name = wide(OsStr::new(&path))?;
        if !matches!(
            unsafe { GetDriveTypeW(name.as_ptr()) },
            DRIVE_FIXED | DRIVE_REMOVABLE
        ) {
            continue;
        }
        if let Err(error) = sync_volume(Path::new(&path)) {
            writeln!(errors, "sync: {path}: {error}")?;
            status = 1;
        }
    }
    Ok(status)
}

fn sync_volume(root: &Path) -> io::Result<()> {
    let mut name = [0_u16; 128];
    let root = wide(root.as_os_str())?;
    if unsafe {
        GetVolumeNameForVolumeMountPointW(root.as_ptr(), name.as_mut_ptr(), name.len() as u32)
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let end = name
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(name.len());
    let name = name[..end]
        .strip_suffix(&[u16::from(b'\\')])
        .unwrap_or(&name[..end]);
    OpenOptions::new()
        .write(true)
        .open(OsString::from_wide(name))?
        .sync_all()
}

enum Removal {
    Keep,
    Unlink,
    Wipe { sync: bool },
}

struct Shred {
    files: Vec<PathBuf>,
    size: Option<u64>,
    count: u32,
    zero: bool,
    exact: bool,
    force: bool,
    verbose: bool,
    removal: Removal,
    random_source: Option<PathBuf>,
}

impl Shred {
    fn parse(arguments: &[OsString]) -> io::Result<Self> {
        let mut options = Self {
            files: Vec::new(),
            size: None,
            count: 3,
            zero: false,
            exact: false,
            force: false,
            verbose: false,
            removal: Removal::Keep,
            random_source: None,
        };
        let mut flags = true;
        let mut arguments = arguments.iter();
        while let Some(argument) = arguments.next() {
            let text = argument.to_str().unwrap_or_default();
            if flags && text == "--" {
                flags = false;
                continue;
            }
            if !flags || text == "-" || !text.starts_with('-') {
                options.files.push(windows_path(argument));
                continue;
            }
            let (letters, attached) = if let Some(long) = text.strip_prefix("--") {
                let (name, value) = long
                    .split_once('=')
                    .map_or((long, None), |(name, value)| (name, Some(value)));
                match name {
                    "iterations" => ("n", value),
                    "size" => ("s", value),
                    "random-source" => ("S", value),
                    "remove" => {
                        options.removal = match value.unwrap_or("wipesync") {
                            "unlink" => Removal::Unlink,
                            "wipe" => Removal::Wipe { sync: false },
                            "wipesync" => Removal::Wipe { sync: true },
                            mode => {
                                return Err(invalid(format!("invalid removal method '{mode}'")));
                            }
                        };
                        continue;
                    }
                    _ if value.is_some() => {
                        return Err(invalid(format!("invalid option '{text}'")));
                    }
                    "zero" => ("z", None),
                    "exact" => ("x", None),
                    "force" => ("f", None),
                    "verbose" => ("v", None),
                    _ => return Err(invalid(format!("unrecognized option '{text}'"))),
                }
            } else {
                (&text[1..], None)
            };
            let mut letters = letters.chars();
            while let Some(flag) = letters.next() {
                match flag {
                    'z' => options.zero = true,
                    'x' => options.exact = true,
                    'f' => options.force = true,
                    'v' => options.verbose = true,
                    'u' => options.removal = Removal::Wipe { sync: true },
                    'n' | 's' | 'S' => {
                        let tail = letters.as_str();
                        let value = attached
                            .or_else(|| (!tail.is_empty()).then_some(tail))
                            .or_else(|| arguments.next().and_then(|argument| argument.to_str()))
                            .ok_or_else(|| {
                                invalid(format!("option '-{flag}' requires an argument"))
                            })?;
                        match flag {
                            'n' => {
                                options.count = value
                                    .parse::<u32>()
                                    .ok()
                                    .filter(|count| *count < u32::MAX)
                                    .ok_or_else(|| {
                                        invalid(format!("invalid iteration count '{value}'"))
                                    })?
                            }
                            's' => options.size = Some(byte_count(value)?),
                            _ => options.random_source = Some(windows_path(OsStr::new(value))),
                        }
                        break;
                    }
                    _ => return Err(invalid(format!("invalid option -- '{flag}'"))),
                }
            }
        }
        if options.files.is_empty() {
            return Err(invalid("missing file operand"));
        }
        Ok(options)
    }
}

fn byte_count(value: &str) -> io::Result<u64> {
    let end = value.bytes().take_while(u8::is_ascii_digit).count();
    let quantity = value[..end].parse::<u64>().ok();
    let suffix = &value[end..];
    let magnitude = match suffix {
        "" | "B" => Some(1),
        "b" => Some(512),
        _ => {
            let suffix = suffix.to_ascii_uppercase();
            let mut letters = suffix.chars();
            let power = letters.next().and_then(|first| "KMGTPEZY".find(first));
            let base: u64 = match letters.as_str() {
                "" | "IB" => 1024,
                "B" => 1000,
                _ => 0,
            };
            power
                .filter(|_| base != 0)
                .and_then(|index| base.checked_pow(index as u32 + 1))
        }
    };
    quantity
        .zip(magnitude)
        .and_then(|(quantity, unit)| quantity.checked_mul(unit))
        .ok_or_else(|| invalid(format!("invalid size '{value}'")))
}

pub fn shred(arguments: &[OsString], output: &mut dyn Write, errors: &mut dyn Write) -> i32 {
    if let Some(status) = help("shred", arguments, output) {
        return status;
    }
    let result = Shred::parse(arguments).and_then(|options| {
        let mut random = options.random_source.as_ref().map(File::open).transpose()?;
        let mut status = 0;
        for path in &options.files {
            let result = if path == Path::new("-") {
                Err(invalid("invalid file type"))
            } else {
                shred_file(&options, path, &mut random, errors)
            };
            if let Err(error) = result {
                writeln!(errors, "shred: {}: {error}", path.display())?;
                status = 1;
            }
        }
        Ok(status)
    });
    status("shred", result, errors)
}

fn shred_file(
    options: &Shred,
    path: &Path,
    random: &mut Option<File>,
    errors: &mut dyn Write,
) -> io::Result<()> {
    if matches!(path.components().next(), Some(Component::Prefix(prefix))
        if matches!(prefix.kind(), Prefix::DeviceNS(_) | Prefix::Verbatim(_)))
        || path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().contains(':'))
    {
        return Err(invalid("shred requires a regular file path"));
    }
    let metadata = path.symlink_metadata()?;
    if !metadata.is_file() || is_reparse_point(&metadata) {
        return Err(invalid("shred requires a regular file"));
    }
    let permissions = metadata.permissions();
    if options.force && permissions.readonly() {
        crate::windows_attributes::update_readonly(path, &metadata, false)?;
    }
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || is_reparse_point(&metadata) {
            return Err(invalid("shred requires a regular file"));
        }
        let length = metadata.len();
        let size = if let Some(size) = options.size {
            size
        } else if options.exact {
            length
        } else {
            let block = Volume::read(crate::windows_metadata::open(path, true)?.as_raw_handle())?
                .block_size;
            length
                .div_ceil(block)
                .checked_mul(block)
                .ok_or_else(|| invalid("file size overflow"))?
        };
        let passes = options.count + u32::from(options.zero);
        for pass in 0..passes {
            let zero = pass == options.count;
            if options.verbose {
                let pattern = if zero { "000000" } else { "random" };
                writeln!(
                    errors,
                    "shred: {}: pass {}/{passes} ({pattern})...",
                    path.display(),
                    pass + 1
                )?;
            }
            file.rewind()?;
            overwrite(&mut file, random, size, zero)?;
            file.sync_all()?;
        }
        if !matches!(options.removal, Removal::Keep) {
            file.set_len(0)?;
            file.sync_all()?;
            drop(file);
            remove(options, path)?;
        }
        Ok(())
    })();
    if options.force && permissions.readonly() && path.exists() {
        std::fs::set_permissions(path, permissions)?;
    }
    result
}

fn overwrite(
    output: &mut dyn Write,
    random: &mut Option<File>,
    mut remaining: u64,
    zero: bool,
) -> io::Result<()> {
    let mut buffer = vec![0; 64 * 1024];
    while remaining > 0 {
        let length = remaining.min(buffer.len() as u64) as usize;
        let buffer = &mut buffer[..length];
        if !zero {
            if let Some(random) = random {
                random.read_exact(buffer)?;
            } else {
                getrandom::fill(buffer).map_err(|error| io::Error::other(error.to_string()))?;
            }
        }
        output.write_all(buffer)?;
        remaining -= length as u64;
    }
    Ok(())
}

fn remove(options: &Shred, path: &Path) -> io::Result<()> {
    if let Removal::Wipe { sync } = options.removal {
        let parent = path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let temporary = tempfile::Builder::new()
            .prefix(".shred-")
            .tempfile_in(parent)?;
        let (file, name) = temporary.into_parts();
        drop(file);
        std::fs::rename(path, &name)?;
        if sync {
            OpenOptions::new().write(true).open(&name)?.sync_all()?;
        }
        name.close()
    } else {
        std::fs::remove_file(path)
    }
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

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}
