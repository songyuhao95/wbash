use super::{Cycle, Options, SedCommand, SedInput, process_sed, report_read_error};
use crate::files::windows_path;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use tempfile::{Builder, NamedTempFile};

pub(super) fn edit_files(
    options: &Options<'_>,
    suffix: &str,
    commands: &mut [SedCommand],
    errors: &mut dyn Write,
) -> io::Result<i32> {
    if options.operands.is_empty() {
        let _ = writeln!(errors, "sed: no input files");
        return Ok(4);
    }
    let mut cycle = Cycle::default();
    let mut failed = false;
    let separator = options.syntax.separator();
    let single_input = [OsStr::new("-")];
    for operand in &options.operands {
        let (path, input) = match open_input(windows_path(operand), options.follow_symlinks) {
            Ok(result) => result,
            Err(error) => {
                report_read_error(errors, operand, &error);
                failed = true;
                continue;
            }
        };
        let Some(mut input) = input else {
            let _ = writeln!(
                errors,
                "sed: couldn't edit {}: not a regular file",
                path.display()
            );
            return Ok(4);
        };
        let mut temporary = create_temporary_file(&path)
            .map_err(|error| edit_error(&path, "couldn't create temporary file for", &error))?;
        let edited = (|| {
            copy_access(&input, temporary.as_file())
                .map_err(|error| edit_error(&path, "cannot preserve access to", &error))?;
            let mut source = SedInput::new(&mut input, &single_input, true, separator);
            let mut output = BufWriter::new(temporary.as_file_mut());
            let quit = process_sed(
                &mut source,
                commands,
                &mut cycle,
                options.quiet,
                &mut output,
                errors,
            )?;
            output.flush()?;
            Ok(quit)
        })();
        let result = edited.and_then(|quit| {
            input
                .metadata()
                .and_then(|metadata| {
                    prepare_permissions(temporary.as_file(), metadata.permissions())
                })
                .map_err(|error| edit_error(&path, "cannot preserve permissions on", &error))?;
            drop(input);
            commit(&temporary, &path, backup_path(&path, suffix).as_deref())?;
            Ok(quit)
        });
        match result {
            Ok(quit) => {
                #[cfg(windows)]
                temporary.disable_cleanup(true);
                if let Some(status) = quit {
                    return Ok(if failed { 2 } else { i32::from(status) });
                }
            }
            Err(error) => {
                discard(&temporary);
                return Err(error);
            }
        }
    }
    Ok(if failed { 2 } else { 0 })
}

fn open_input(mut path: PathBuf, follow_symlinks: bool) -> io::Result<(PathBuf, Option<File>)> {
    if follow_symlinks {
        for _ in 0..40 {
            if !path.symlink_metadata()?.is_symlink() {
                break;
            }
            let target = path.read_link()?;
            path = parent(&path).join(target);
        }
        if path.symlink_metadata()?.is_symlink() {
            return Err(io::Error::other("too many symbolic links"));
        }
    }
    let input = path
        .metadata()?
        .is_file()
        .then(|| File::open(&path))
        .transpose()?;
    Ok((path, input))
}

fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

fn create_temporary_file(path: &Path) -> io::Result<NamedTempFile> {
    Builder::new()
        .prefix(".sed-")
        .make_in(parent(path), |name| {
            let mut open = OpenOptions::new();
            open.read(true).write(true).create_new(true);
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                use windows_sys::Win32::Storage::FileSystem::{
                    DELETE, FILE_GENERIC_READ, FILE_GENERIC_WRITE, WRITE_DAC,
                };

                open.access_mode(FILE_GENERIC_READ | FILE_GENERIC_WRITE | DELETE | WRITE_DAC);
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;

                open.mode(0o600);
            }
            open.open(name)
        })
}

#[cfg(windows)]
fn copy_access(input: &File, output: &File) -> io::Result<()> {
    crate::windows_acl::copy_dacl(input, output)
}

#[cfg(not(windows))]
fn copy_access(_input: &File, _output: &File) -> io::Result<()> {
    Ok(())
}

fn prepare_permissions(output: &File, permissions: Permissions) -> io::Result<()> {
    #[cfg(windows)]
    {
        let mut attributes = output.metadata()?.permissions();
        attributes.set_readonly(permissions.readonly());
        output.set_permissions(attributes)
    }
    #[cfg(not(windows))]
    output.set_permissions(permissions)
}

fn backup_path(path: &Path, suffix: &str) -> Option<PathBuf> {
    if suffix.is_empty() || suffix == "*" {
        return None;
    }
    let mut name = OsString::new();
    if suffix.contains('*') {
        for (index, piece) in suffix.split('*').enumerate() {
            if index > 0 {
                name.push(path.as_os_str());
            }
            name.push(piece);
        }
    } else {
        name.push(path.as_os_str());
        name.push(suffix);
    }
    Some(windows_path(&name))
}

fn commit(temporary: &NamedTempFile, path: &Path, backup: Option<&Path>) -> io::Result<()> {
    if let Some(backup) = backup {
        rename_backup(path, backup, true)
            .map_err(|error| edit_error(path, "cannot rename", &error))?;
    }
    let moved = backup.is_some()
        && path
            .symlink_metadata()
            .is_err_and(|error| error.kind() == io::ErrorKind::NotFound);
    if let Err(error) = rename_temporary(temporary, path, !moved) {
        if let Some(backup) = backup.filter(|_| moved)
            && let Err(restore) = rename_backup(backup, path, false)
        {
            return Err(io::Error::other(format!(
                "cannot rename temporary file to {}: {error}; original remains at {}: {restore}",
                path.display(),
                backup.display()
            )));
        }
        return Err(edit_error(path, "cannot rename temporary file to", &error));
    }
    Ok(())
}

#[cfg(windows)]
fn rename_backup(source: &Path, destination: &Path, replace: bool) -> io::Result<()> {
    use crate::windows_metadata::rename_open_file;
    use crate::windows_permissions::open_security;
    use windows_sys::Win32::Storage::FileSystem::DELETE;

    if replace {
        match fs::rename(source, destination) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {}
            Err(error) => return Err(error),
        }
    }
    rename_open_file(&open_security(source, DELETE, false)?, destination, replace)
}

#[cfg(not(windows))]
fn rename_backup(source: &Path, destination: &Path, replace: bool) -> io::Result<()> {
    if replace {
        fs::rename(source, destination)
    } else {
        fs::hard_link(source, destination)?;
        fs::remove_file(source)
    }
}

#[cfg(windows)]
fn rename_temporary(
    temporary: &NamedTempFile,
    destination: &Path,
    replace: bool,
) -> io::Result<()> {
    crate::windows_metadata::rename_open_file(temporary.as_file(), destination, replace)
}

#[cfg(not(windows))]
fn rename_temporary(
    temporary: &NamedTempFile,
    destination: &Path,
    replace: bool,
) -> io::Result<()> {
    if replace {
        fs::rename(temporary.path(), destination)
    } else {
        fs::hard_link(temporary.path(), destination)
    }
}

#[cfg(windows)]
#[allow(clippy::permissions_set_readonly_false)]
fn discard(temporary: &NamedTempFile) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_DISPOSITION_INFO, FileDispositionInfo, SetFileInformationByHandle,
    };

    let file = temporary.as_file();
    if let Ok(metadata) = file.metadata() {
        let mut permissions = metadata.permissions();
        permissions.set_readonly(false);
        let _ = file.set_permissions(permissions);
    }
    let info = FILE_DISPOSITION_INFO { DeleteFile: true };
    unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            (&raw const info).cast(),
            size_of_val(&info) as u32,
        );
    }
}

#[cfg(not(windows))]
fn discard(_temporary: &NamedTempFile) {}

fn edit_error(path: &Path, operation: &str, error: &io::Error) -> io::Error {
    io::Error::other(format!("{operation} {}: {error}", path.display()))
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn restores_the_original_if_the_new_file_cannot_be_renamed() {
        let directory = tempfile::tempdir().unwrap();
        let original = directory.path().join("input");
        let backup = directory.path().join("input.bak");
        fs::write(&original, b"original").unwrap();
        let mut temporary = NamedTempFile::new_in(directory.path()).unwrap();
        temporary.write_all(b"edited").unwrap();

        assert!(commit(&temporary, &original, Some(&backup)).is_err());
        assert_eq!(fs::read(original).unwrap(), b"original");
        assert!(!backup.exists());
    }
}
