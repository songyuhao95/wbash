use std::env;
use std::ffi::OsStr;
use std::io;
use std::path::{Component, Path, PathBuf};

pub fn resolve(program: &OsStr) -> io::Result<PathBuf> {
    let mut matches = search(program, false)?;
    Ok(matches.remove(0))
}

pub fn resolve_script(program: &OsStr) -> io::Result<PathBuf> {
    let path = crate::files::windows_path(program);
    if is_explicit_path(&path) {
        return resolve_script_candidate(&path);
    }
    let path_variable = env::var_os("PATH").unwrap_or_default();
    for directory in env::split_paths(&path_variable) {
        if directory.as_os_str().is_empty() {
            continue;
        }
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
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "external application is not a file",
        ));
    }
    std::path::absolute(candidate)
}

pub fn search(program: &OsStr, all: bool) -> io::Result<Vec<PathBuf>> {
    let path = with_exe_extension(&crate::files::windows_path(program))?;

    if is_explicit_path(&path) {
        return resolve_candidate(&path).map(|path| vec![path]);
    }

    let path_variable = env::var_os("PATH").unwrap_or_default();
    let mut matches = Vec::new();
    for directory in env::split_paths(&path_variable) {
        if directory.as_os_str().is_empty() {
            continue;
        }
        let candidate = directory.join(&path);
        match resolve_candidate(&candidate) {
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

    if matches.is_empty() {
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{} not found in PATH", program.to_string_lossy()),
        ))
    } else {
        Ok(matches)
    }
}

fn with_exe_extension(path: &Path) -> io::Result<PathBuf> {
    match path.extension().and_then(OsStr::to_str) {
        Some(extension) if extension.eq_ignore_ascii_case("exe") => Ok(path.to_path_buf()),
        Some(_) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "external commands must be Windows .exe files",
        )),
        None => {
            let mut path = path.to_path_buf().into_os_string();
            path.push(".exe");
            Ok(PathBuf::from(path))
        }
    }
}

fn is_explicit_path(path: &Path) -> bool {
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
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "external application is not a file",
        ));
    }

    std::path::absolute(candidate)
}
