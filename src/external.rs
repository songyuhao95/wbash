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
    let path = crate::files::windows_path(program);
    let candidates = executable_candidates(&path)?;

    if is_explicit_path(&path) {
        for candidate in candidates {
            match resolve_candidate(&candidate) {
                Ok(path) => return Ok(vec![path]),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        return Err(io::ErrorKind::NotFound.into());
    }

    let path_variable = env::var_os("PATH").unwrap_or_default();
    let mut matches = Vec::new();
    for directory in env::split_paths(&path_variable) {
        if directory.as_os_str().is_empty() {
            continue;
        }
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

fn is_pe_executable(path: &Path) -> bool {
    use std::io::Read;
    let mut signature = [0_u8; 2];
    std::fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut signature))
        .is_ok_and(|()| &signature == b"MZ")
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
