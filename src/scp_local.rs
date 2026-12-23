use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::{self, FileTimes, OpenOptions};
use std::io::{self, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_WRITE_ATTRIBUTES};

pub fn copy(arguments: &[OsString], errors: &mut dyn Write) -> Option<i32> {
    let mut recursive = false;
    let mut preserve = false;
    let mut operands = Vec::new();
    let mut options = true;
    for argument in arguments {
        let text = argument.to_str()?;
        if options && text == "--" {
            options = false;
        } else if options && text.starts_with('-') && text != "-" {
            for flag in text[1..].chars() {
                match flag {
                    'r' => recursive = true,
                    'p' => preserve = true,
                    'q' | 'C' => (),
                    _ => return None,
                }
            }
        } else if is_local(text) {
            operands.push(crate::files::windows_path(argument));
        } else {
            return None;
        }
    }
    if operands.len() < 2 {
        return None;
    }
    let destination = operands.pop()?;
    if operands.len() > 1 && !destination.is_dir() {
        let _ = writeln!(
            errors,
            "scp: {}: target is not a directory",
            destination.display()
        );
        return Some(1);
    }
    let mut status = 0;
    for source in operands {
        let target = if destination.is_dir() {
            let Some(name) = source.file_name() else {
                let _ = writeln!(errors, "scp: {}: invalid source name", source.display());
                status = 1;
                continue;
            };
            destination.join(name)
        } else {
            destination.clone()
        };
        if let Err(error) = copy_item(&source, &target, recursive, preserve, &mut HashSet::new()) {
            let _ = writeln!(errors, "scp: {}: {error}", source.display());
            status = 1;
        }
    }
    Some(status)
}

fn is_local(path: &str) -> bool {
    if path.starts_with("scp://") || path.starts_with("sftp://") {
        return false;
    }
    let Some(colon) = path.find(':') else {
        return true;
    };
    if colon == 1 && path.as_bytes()[0].is_ascii_alphabetic() {
        return true;
    }
    path[..colon].contains(['/', '\\'])
}

fn copy_item(
    source: &Path,
    destination: &Path,
    recursive: bool,
    preserve: bool,
    ancestors: &mut HashSet<PathBuf>,
) -> io::Result<()> {
    let metadata = fs::metadata(source)?;
    if metadata.is_dir() {
        if !recursive {
            return Err(io::Error::new(
                io::ErrorKind::IsADirectory,
                "use -r to copy directories",
            ));
        }
        let source_path = fs::canonicalize(source)?;
        let destination_path = if destination.exists() {
            fs::canonicalize(destination)?
        } else {
            let parent = destination
                .parent()
                .filter(|path| !path.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            let name = destination.file_name().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "invalid destination")
            })?;
            fs::canonicalize(parent)?.join(name)
        };
        if destination_path.starts_with(&source_path) || !ancestors.insert(source_path.clone()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "recursive copy would enter the source directory",
            ));
        }
        let result: io::Result<()> = (|| {
            if !destination.exists() {
                fs::create_dir(destination)?;
            }
            for entry in fs::read_dir(source)? {
                let entry = entry?;
                copy_item(
                    &entry.path(),
                    &destination.join(entry.file_name()),
                    true,
                    preserve,
                    ancestors,
                )?;
            }
            Ok(())
        })();
        ancestors.remove(&source_path);
        result?;
    } else {
        if crate::file_management::same_file(source, destination)? {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "source and destination are the same file",
            ));
        }
        fs::copy(source, destination)?;
    }
    if preserve {
        let file = OpenOptions::new()
            .access_mode(FILE_WRITE_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(destination)?;
        file.set_times(
            FileTimes::new()
                .set_accessed(metadata.accessed()?)
                .set_modified(metadata.modified()?),
        )?;
        fs::set_permissions(destination, metadata.permissions())?;
    }
    Ok(())
}
