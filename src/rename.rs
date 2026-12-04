use crate::files::windows_path;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;

pub fn rename(
    arguments: &[OsString],
    _: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let mut dry_run = false;
    let mut no_overwrite = false;
    let mut verbose = false;
    let mut operands = Vec::new();
    let mut parse_options = true;
    for argument in arguments {
        let Some(text) = argument.to_str() else {
            let _ = writeln!(errors, "rename: argument is not valid Unicode");
            return 1;
        };
        if !parse_options || !text.starts_with('-') || text == "-" {
            operands.push(text);
            continue;
        }
        if text == "--" {
            parse_options = false;
            continue;
        }
        if matches!(text, "-h" | "--help") {
            return i32::from(
                writeln!(
                    output,
                    "Usage: rename [-nov] EXPRESSION REPLACEMENT FILE..."
                )
                .is_err(),
            );
        }
        let flags = match text {
            "--no-act" => "n",
            "--no-overwrite" => "o",
            "--verbose" => "v",
            _ => &text[1..],
        };
        for flag in flags.chars() {
            match flag {
                'n' => {
                    dry_run = true;
                    no_overwrite = true;
                }
                'o' => no_overwrite = true,
                'v' => verbose = true,
                _ => {
                    let _ = writeln!(errors, "rename: unsupported option {text}");
                    return 1;
                }
            }
        }
    }
    let [expression, replacement, files @ ..] = operands.as_slice() else {
        let _ = writeln!(errors, "rename: not enough arguments");
        return 1;
    };
    if files.is_empty() {
        let _ = writeln!(errors, "rename: not enough arguments");
        return 1;
    }
    if expression == replacement {
        return 4;
    }

    let contains_separator = |text: &str| text.chars().any(std::path::is_separator);
    let whole_path = contains_separator(expression) || contains_separator(replacement);
    let mut changed = false;
    let mut failed = false;
    for file in files {
        let basename_start = if whole_path {
            0
        } else {
            file.rfind(std::path::is_separator)
                .map_or(0, |index| index + 1)
        };
        let Some(position) = file[basename_start..].find(expression) else {
            continue;
        };
        let position = basename_start + position;
        let target = format!(
            "{}{replacement}{}",
            &file[..position],
            &file[position + expression.len()..]
        );
        let source_path = windows_path(file.as_ref());
        let target_path = windows_path(target.as_ref());
        if no_overwrite && target_path.symlink_metadata().is_ok() {
            if writeln!(output, "Skipping existing file: `{target}'").is_err() {
                return 1;
            }
            continue;
        }
        let result = if dry_run {
            Ok(())
        } else if no_overwrite {
            rename_exclusive(&source_path, &target_path)
        } else {
            fs::rename(&source_path, &target_path)
        };
        match result {
            Ok(()) => changed = true,
            Err(error) if no_overwrite && error.kind() == io::ErrorKind::AlreadyExists => {
                if writeln!(output, "Skipping existing file: `{target}'").is_err() {
                    return 1;
                }
                continue;
            }
            Err(error) => {
                let _ = writeln!(errors, "rename: {file}: rename to {target} failed: {error}");
                failed = true;
                continue;
            }
        }
        if verbose && writeln!(output, "`{file}' -> `{target}'").is_err() {
            return 1;
        }
    }
    match (changed, failed) {
        (true, false) => 0,
        (false, true) => 1,
        (true, true) => 2,
        (false, false) => 4,
    }
}

#[cfg(windows)]
fn rename_exclusive(source: &Path, target: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileW;

    let wide = |path: &Path| -> io::Result<Vec<u16>> {
        let mut encoded: Vec<_> = path.as_os_str().encode_wide().collect();
        if encoded.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "path contains NUL",
            ));
        }
        encoded.push(0);
        Ok(encoded)
    };
    let source = wide(source)?;
    let target = wide(target)?;
    if unsafe { MoveFileW(source.as_ptr(), target.as_ptr()) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn rename_exclusive(source: &Path, target: &Path) -> io::Result<()> {
    fs::rename(source, target)
}
