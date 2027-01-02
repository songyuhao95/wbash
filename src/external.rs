use std::ffi::OsStr;
use std::io;
use std::path::{Component, Path, PathBuf};

pub(crate) fn search_shell_with_path(
    program: &OsStr,
    all: bool,
    path_variable: Option<&OsStr>,
) -> io::Result<Vec<PathBuf>> {
    let path = crate::files::windows_path(program);
    if is_explicit_path(&path) && path.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::IsADirectory,
            "is a directory",
        ));
    }
    let directories = if is_explicit_path(&path) {
        vec![PathBuf::new()]
    } else {
        let search_path = path_variable
            .map(OsStr::to_os_string)
            .or_else(|| std::env::var_os("PATH"))
            .unwrap_or_default();
        crate::files::split_path_list(&search_path)
    };
    let mut matches = Vec::new();
    let mut denied = None;
    for directory in directories {
        let candidate = std::path::absolute(directory.join(&path))?;
        let resolved = if is_shell_script(&candidate) {
            match script_execute_access(&candidate) {
                Ok(()) => Some(candidate),
                Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                    denied = Some(error);
                    None
                }
                Err(error) => return Err(error),
            }
        } else {
            search_with_path(candidate.as_os_str(), false, None)
                .ok()
                .and_then(|paths| paths.into_iter().next())
        };
        if let Some(resolved) = resolved {
            matches.push(resolved);
            if !all {
                break;
            }
        }
    }
    if matches.is_empty() {
        Err(denied.unwrap_or_else(|| io::ErrorKind::NotFound.into()))
    } else {
        Ok(matches)
    }
}

fn script_execute_access(path: &Path) -> io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_EXECUTE;
    std::fs::OpenOptions::new()
        .access_mode(FILE_EXECUTE)
        .open(path)
        .map(|_| ())
}

pub(crate) fn is_shell_script(path: &Path) -> bool {
    path.is_file()
        && !path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
        && !is_pe_executable(path)
}

pub fn resolve(program: &OsStr) -> io::Result<PathBuf> {
    let mut matches = search(program, false)?;
    Ok(matches.remove(0))
}

#[allow(dead_code)]
pub fn resolve_script(program: &OsStr) -> io::Result<PathBuf> {
    let path_variable = std::env::var_os("PATH").unwrap_or_default();
    resolve_script_with_path(program, &path_variable)
}

pub fn resolve_script_with_path(program: &OsStr, path_variable: &OsStr) -> io::Result<PathBuf> {
    let path = crate::files::windows_path(program);
    if is_explicit_path(&path) {
        return resolve_script_candidate(&path);
    }
    for directory in crate::files::split_path_list(path_variable) {
        match resolve_script_candidate(&directory.join(&path)) {
            Ok(path) => return Ok(path),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::ErrorKind::NotFound.into())
}

fn resolve_script_candidate(candidate: &Path) -> io::Result<PathBuf> {
    let metadata = std::fs::metadata(candidate)?;
    if !metadata.is_file() {
        return Err(io::ErrorKind::NotFound.into());
    }
    script_execute_access(candidate)?;
    std::path::absolute(candidate)
}

pub fn search(program: &OsStr, all: bool) -> io::Result<Vec<PathBuf>> {
    search_with_path(program, all, None)
}

#[allow(dead_code)]
pub fn resolve_with_path(program: &OsStr, path_variable: &OsStr) -> io::Result<PathBuf> {
    let mut matches = search_with_path(program, false, Some(path_variable))?;
    Ok(matches.remove(0))
}

pub fn search_with_path(
    program: &OsStr,
    all: bool,
    path_variable: Option<&OsStr>,
) -> io::Result<Vec<PathBuf>> {
    let path = crate::files::windows_path(program);
    let candidates = executable_candidates(&path)?;

    if is_explicit_path(&path) {
        if path.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::IsADirectory,
                "is a directory",
            ));
        }
        for candidate in candidates {
            match resolve_candidate(&candidate) {
                Ok(path) => return Ok(vec![path]),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        return Err(io::ErrorKind::NotFound.into());
    }

    let path_variable = path_variable
        .map(OsStr::to_os_string)
        .or_else(|| std::env::var_os("PATH"))
        .unwrap_or_default();
    let mut matches = Vec::new();
    for directory in crate::files::split_path_list(&path_variable) {
        for candidate in &candidates {
            match resolve_candidate(&directory.join(candidate)) {
                Ok(absolute) => {
                    matches.push(absolute);
                    if !all {
                        break;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        if !all && !matches.is_empty() {
            break;
        }
    }

    if matches.is_empty() {
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{} not found in PATH", program.to_string_lossy()),
        ))
    } else {
        Ok(matches)
    }
}

/// Windows normally resolves commands by appending .exe, but Bash can also
/// execute an extensionless PE file directly (the GNU tests copy the shell to
/// a file named sh), so try the literal name before the usual .exe form.
fn executable_candidates(path: &Path) -> io::Result<Vec<PathBuf>> {
    match path.extension().and_then(OsStr::to_str) {
        Some(extension) if extension.eq_ignore_ascii_case("exe") => Ok(vec![path.to_path_buf()]),
        Some(_) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "external commands must be Windows .exe files",
        )),
        None => {
            let mut candidates = Vec::new();
            if is_pe_executable(path) {
                candidates.push(path.to_path_buf());
            }
            let mut with_extension = path.to_path_buf().into_os_string();
            with_extension.push(".exe");
            candidates.push(PathBuf::from(with_extension));
            Ok(candidates)
        }
    }
}

pub(crate) fn is_pe_executable(path: &Path) -> bool {
    use std::io::Read;
    let mut signature = [0_u8; 2];
    std::fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut signature))
        .is_ok_and(|()| &signature == b"MZ")
}

pub(crate) fn is_explicit_path(path: &Path) -> bool {
    path.components().count() > 1
        || matches!(
            path.components().next(),
            Some(
                Component::CurDir
                    | Component::ParentDir
                    | Component::RootDir
                    | Component::Prefix(_)
            )
        )
}

fn resolve_candidate(candidate: &Path) -> io::Result<PathBuf> {
    let metadata = std::fs::metadata(candidate)?;
    if !metadata.is_file() {
        return Err(io::ErrorKind::NotFound.into());
    }

    std::path::absolute(candidate)
}
