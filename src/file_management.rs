use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;
use std::time::SystemTime;

pub fn ls(
    arguments: &[OsString],
    _input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let (all, long, paths) = match parse_options(arguments, &["-a", "-l"]) {
        Ok((flags, paths)) => (
            flags.iter().any(|flag| flag == "-a"),
            flags.iter().any(|flag| flag == "-l"),
            paths,
        ),
        Err(error) => return report(errors, "ls", error),
    };
    let paths = if paths.is_empty() {
        vec![OsStr::new(".")]
    } else {
        paths
    };
    let multiple = paths.len() > 1;
    let mut status = 0;
    let mut files = Vec::new();
    let mut directories = Vec::new();
    for operand in &paths {
        let path = crate::files::windows_path(operand);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_dir() && !is_reparse_point(&metadata) => {
                directories.push((operand, path));
            }
            Ok(metadata) => files.push((operand, metadata)),
            Err(error) => {
                let _ = writeln!(errors, "ls: {}: {error}", operand.to_string_lossy());
                status = 1;
            }
        }
    }
    // GNU ls prints all non-directory operands first, followed by each
    // directory operand with a header when there is more than one operand.
    for (operand, metadata) in &files {
        if let Err(error) = write_entry(operand, metadata, long, output) {
            if error.kind() == io::ErrorKind::BrokenPipe {
                return status;
            }
            let _ = writeln!(errors, "ls: {}: {error}", operand.to_string_lossy());
            status = 1;
        }
    }
    for (index, (operand, path)) in directories.iter().enumerate() {
        if (index > 0 || !files.is_empty()) && output.write_all(b"\n").is_err() {
            return status;
        }
        match list_path(path, operand, all, long, multiple, output) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => return status,
            Err(error) => {
                let _ = writeln!(errors, "ls: {}: {error}", operand.to_string_lossy());
                status = 1;
            }
        }
    }
    status
}

fn list_path(
    path: &Path,
    label: &OsStr,
    all: bool,
    long: bool,
    multiple: bool,
    output: &mut dyn Write,
) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() || is_reparse_point(&metadata) {
        return write_entry(label, &metadata, long, output);
    }
    if multiple {
        writeln!(output, "{}:", label.to_string_lossy())?;
    }
    if all {
        write_entry(OsStr::new("."), &metadata, long, output)?;
        let parent = fs::metadata(path.join(".."))?;
        write_entry(OsStr::new(".."), &parent, long, output)?;
    }
    let mut entries: Vec<_> = fs::read_dir(path)?
        .map(|entry| entry.map(|entry| (entry.file_name(), entry)))
        .collect::<io::Result<_>>()?;
    entries.sort_by(|(left, _), (right, _)| left.cmp(right));
    for (name, entry) in entries {
        if !all && name.to_string_lossy().starts_with('.') {
            continue;
        }
        let metadata = entry.metadata()?;
        write_entry(&name, &metadata, long, output)?;
    }
    Ok(())
}

fn write_entry(
    name: &OsStr,
    metadata: &fs::Metadata,
    long: bool,
    output: &mut dyn Write,
) -> io::Result<()> {
    if !long {
        return writeln!(output, "{}", name.to_string_lossy());
    }
    let kind = if metadata.is_dir() {
        'd'
    } else if is_reparse_point(metadata) {
        'l'
    } else {
        '-'
    };
    let readonly = metadata.permissions().readonly();
    let modified = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
    let modified = modified
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    writeln!(
        output,
        "{kind} {} {:>12} {:>12} {}",
        if readonly { "readonly" } else { "writable" },
        metadata.len(),
        modified,
        name.to_string_lossy()
    )
}

pub fn touch(
    arguments: &[OsString],
    _input: &mut dyn Read,
    _output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let (no_create, paths) = match parse_options(arguments, &["-c"]) {
        Ok((flags, paths)) => (flags.iter().any(|flag| flag == "-c"), paths),
        Err(error) => return report(errors, "touch", error),
    };
    if paths.is_empty() {
        return report(errors, "touch", "missing file operand".into());
    }
    let mut status = 0;
    for operand in paths {
        let path = crate::files::windows_path(operand);
        let result = if no_create && !path.exists() {
            Ok(())
        } else {
            touch_path(&path)
        };
        if let Err(error) = result {
            let _ = writeln!(errors, "touch: {}: {error}", operand.to_string_lossy());
            status = 1;
        }
    }
    status
}

fn touch_path(path: &Path) -> io::Result<()> {
    if path.exists() {
        let file = OpenOptions::new().write(true).open(path)?;
        file.set_times(
            fs::FileTimes::new()
                .set_accessed(SystemTime::now())
                .set_modified(SystemTime::now()),
        )
    } else {
        File::create(path).map(|_| ())
    }
}

pub fn mkdir(
    arguments: &[OsString],
    _input: &mut dyn Read,
    _output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let (parents, paths) = match parse_options(arguments, &["-p"]) {
        Ok((flags, paths)) => (flags.iter().any(|flag| flag == "-p"), paths),
        Err(error) => return report(errors, "mkdir", error),
    };
    if paths.is_empty() {
        return report(errors, "mkdir", "missing operand".into());
    }
    let mut status = 0;
    for operand in paths {
        let path = crate::files::windows_path(operand);
        let result = if parents {
            fs::create_dir_all(&path)
        } else {
            fs::create_dir(&path)
        };
        if let Err(error) = result {
            let _ = writeln!(errors, "mkdir: {}: {error}", operand.to_string_lossy());
            status = 1;
        }
    }
    status
}

pub fn rmdir(
    arguments: &[OsString],
    _input: &mut dyn Read,
    _output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let paths = match operands_without_flags(arguments) {
        Ok(paths) if !paths.is_empty() => paths,
        Ok(_) => return report(errors, "rmdir", "missing operand".into()),
        Err(error) => return report(errors, "rmdir", error),
    };
    let mut status = 0;
    for operand in paths {
        if let Err(error) = fs::remove_dir(crate::files::windows_path(operand)) {
            let _ = writeln!(errors, "rmdir: {}: {error}", operand.to_string_lossy());
            status = 1;
        }
    }
    status
}

pub fn cp(
    arguments: &[OsString],
    _input: &mut dyn Read,
    _output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let (recursive, paths) = match parse_options(arguments, &["-r", "-R"]) {
        Ok((flags, paths)) => (flags.iter().any(|flag| flag == "-r" || flag == "-R"), paths),
        Err(error) => return report(errors, "cp", error),
    };
    if paths.len() != 2 {
        return report(errors, "cp", "expected source and destination".into());
    }
    let source = crate::files::windows_path(paths[0]);
    let destination_arg = crate::files::windows_path(paths[1]);
    let destination = if destination_arg.is_dir() {
        destination_arg.join(source.file_name().unwrap_or(OsStr::new("")))
    } else {
        destination_arg
    };
    match copy_item(&source, &destination, recursive) {
        Ok(()) => 0,
        Err(error) => report(
            errors,
            "cp",
            format!("{}: {error}", paths[0].to_string_lossy()),
        ),
    }
}

fn copy_item(source: &Path, destination: &Path, recursive: bool) -> io::Result<()> {
    let metadata = fs::symlink_metadata(source)?;
    if is_directory(&metadata) && !is_reparse_point(&metadata) {
        if source.file_name().is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "refusing to copy a filesystem root",
            ));
        }
        if !recursive {
            return Err(io::Error::new(
                io::ErrorKind::IsADirectory,
                "is a directory (use -r)",
            ));
        }
        if is_descendant(destination, source) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot copy a directory into itself",
            ));
        }
        fs::create_dir_all(destination)?;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            copy_item(&entry.path(), &destination.join(entry.file_name()), true)?;
        }
        return Ok(());
    }
    if same_file(source, destination)? {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "source and destination are the same file",
        ));
    }
    if is_reparse_point(&metadata) {
        return copy_link(source, destination, is_directory(&metadata));
    }
    clear_readonly(destination)?;
    fs::copy(source, destination).map(|_| ())
}

pub fn mv(
    arguments: &[OsString],
    _input: &mut dyn Read,
    _output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let paths = match operands_without_flags(arguments) {
        Ok(paths) if paths.len() == 2 => paths,
        Ok(_) => return report(errors, "mv", "expected source and destination".into()),
        Err(error) => return report(errors, "mv", error),
    };
    let source = crate::files::windows_path(paths[0]);
    let destination_arg = crate::files::windows_path(paths[1]);
    let destination = if destination_arg.is_dir() {
        destination_arg.join(source.file_name().unwrap_or(OsStr::new("")))
    } else {
        destination_arg
    };
    if same_file(&source, &destination).unwrap_or(false) {
        return report(
            errors,
            "mv",
            "source and destination are the same file".into(),
        );
    }
    match fs::rename(&source, &destination) {
        Ok(()) => 0,
        Err(rename_error) => {
            let _ = clear_readonly(&destination);
            if fs::rename(&source, &destination).is_ok() {
                return 0;
            }
            match copy_item(&source, &destination, true) {
                Ok(()) => match remove_item(&source, true) {
                    Ok(()) => 0,
                    Err(error) => report(
                        errors,
                        "mv",
                        format!("{}: {error}", paths[0].to_string_lossy()),
                    ),
                },
                Err(_) => report(
                    errors,
                    "mv",
                    format!("{}: {rename_error}", paths[0].to_string_lossy()),
                ),
            }
        }
    }
}

pub fn rm(
    arguments: &[OsString],
    _input: &mut dyn Read,
    _output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let (recursive, force, paths) = match parse_options(arguments, &["-r", "-R", "-f"]) {
        Ok((flags, paths)) => (
            flags.iter().any(|flag| flag == "-r" || flag == "-R"),
            flags.iter().any(|flag| flag == "-f"),
            paths,
        ),
        Err(error) => return report(errors, "rm", error),
    };
    if paths.is_empty() {
        if force {
            return 0;
        }
        return report(errors, "rm", "missing operand".into());
    }
    let mut status = 0;
    for operand in paths {
        let path = crate::files::windows_path(operand);
        if force && !path.exists() {
            continue;
        }
        if let Err(error) = remove_item(&path, recursive) {
            if force && error.kind() == io::ErrorKind::NotFound {
                continue;
            }
            let _ = writeln!(errors, "rm: {}: {error}", operand.to_string_lossy());
            status = 1;
        }
    }
    status
}

fn remove_item(path: &Path, recursive: bool) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if is_directory(&metadata) && !is_reparse_point(&metadata) {
        if path.file_name().is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "refusing to remove a filesystem root",
            ));
        }
        if !recursive {
            return Err(io::Error::new(
                io::ErrorKind::IsADirectory,
                "is a directory",
            ));
        }
        for entry in fs::read_dir(path)? {
            remove_item(&entry?.path(), true)?;
        }
        fs::remove_dir(path)
    } else if is_directory(&metadata) {
        fs::remove_dir(path)
    } else {
        clear_readonly(path)?;
        fs::remove_file(path)
    }
}

fn copy_link(source: &Path, destination: &Path, is_dir: bool) -> io::Result<()> {
    let target = fs::read_link(source)?;
    #[cfg(windows)]
    {
        if is_dir {
            std::os::windows::fs::symlink_dir(target, destination)
        } else {
            std::os::windows::fs::symlink_file(target, destination)
        }
    }
    #[cfg(not(windows))]
    {
        let _ = is_dir;
        std::os::unix::fs::symlink(target, destination)
    }
}

pub fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

fn is_directory(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x10 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.is_dir()
    }
}

#[cfg_attr(windows, allow(clippy::permissions_set_readonly_false))]
fn clear_readonly(path: &Path) -> io::Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let mut permissions = metadata.permissions();
    if permissions.readonly() {
        #[cfg(windows)]
        permissions.set_readonly(false);
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;
            permissions.set_mode(permissions.mode() | 0o200);
        }
        fs::set_permissions(path, permissions)?;
    }
    Ok(())
}

pub(crate) fn same_file(source: &Path, destination: &Path) -> io::Result<bool> {
    let source_meta = fs::metadata(source)?;
    let destination_meta = match fs::metadata(destination) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    if let (Ok(source_path), Ok(destination_path)) =
        (fs::canonicalize(source), fs::canonicalize(destination))
        && source_path == destination_path
    {
        return Ok(true);
    }
    #[cfg(windows)]
    {
        let _ = (source_meta, destination_meta);
        Ok(windows_file_identity(source)
            .zip(windows_file_identity(destination))
            .is_some_and(|(source, destination)| source == destination))
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(source_meta.dev() == destination_meta.dev()
            && source_meta.ino() == destination_meta.ino())
    }
}

#[cfg(windows)]
fn windows_file_identity(path: &Path) -> Option<(u32, u64)> {
    use std::os::windows::io::AsRawHandle;

    #[repr(C)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    #[repr(C)]
    struct ByHandleFileInformation {
        attributes: u32,
        creation_time: FileTime,
        last_access_time: FileTime,
        last_write_time: FileTime,
        volume_serial_number: u32,
        file_size_high: u32,
        file_size_low: u32,
        number_of_links: u32,
        file_index_high: u32,
        file_index_low: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandle(
            file: *mut std::ffi::c_void,
            information: *mut ByHandleFileInformation,
        ) -> i32;
    }

    let file = File::open(path).ok()?;
    let mut information = std::mem::MaybeUninit::<ByHandleFileInformation>::uninit();
    let success = unsafe {
        GetFileInformationByHandle(file.as_raw_handle().cast(), information.as_mut_ptr())
    };
    if success == 0 {
        return None;
    }
    let information = unsafe { information.assume_init() };
    Some((
        information.volume_serial_number,
        (u64::from(information.file_index_high) << 32) | u64::from(information.file_index_low),
    ))
}

fn is_descendant(destination: &Path, source: &Path) -> bool {
    let source = fs::canonicalize(source).unwrap_or_else(|_| source.to_path_buf());
    let destination = if destination.exists() {
        fs::canonicalize(destination).unwrap_or_else(|_| destination.to_path_buf())
    } else if let (Some(parent), Some(name)) = (destination.parent(), destination.file_name()) {
        fs::canonicalize(parent)
            .map(|parent| parent.join(name))
            .unwrap_or_else(|_| destination.to_path_buf())
    } else {
        destination.to_path_buf()
    };
    #[cfg(windows)]
    {
        let source = source
            .to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .to_lowercase();
        let destination = destination.to_string_lossy().to_lowercase();
        destination != source && destination.starts_with(&format!("{source}\\"))
    }
    #[cfg(not(windows))]
    {
        destination != source && destination.starts_with(source)
    }
}

fn operands_without_flags(arguments: &[OsString]) -> Result<Vec<&OsStr>, String> {
    parse_options(arguments, &[]).map(|(_, operands)| operands)
}

fn parse_options<'a>(
    arguments: &'a [OsString],
    supported: &[&str],
) -> Result<(Vec<String>, Vec<&'a OsStr>), String> {
    let mut flags = Vec::new();
    let mut operands = Vec::new();
    let mut options = true;
    for argument in arguments {
        if options && argument == "--" {
            options = false;
        } else if options && argument != "-" && argument.as_encoded_bytes().starts_with(b"-") {
            let flag = argument
                .to_str()
                .ok_or_else(|| format!("unsupported option {}", argument.to_string_lossy()))?;
            if flag.starts_with("--") {
                return Err(format!("unsupported option {flag}"));
            }
            for option in flag[1..].chars().map(|value| format!("-{value}")) {
                if !supported.contains(&option.as_str()) {
                    return Err(format!("unsupported option {option}"));
                }
                flags.push(option);
            }
        } else {
            operands.push(argument.as_os_str());
        }
    }
    Ok((flags, operands))
}

fn report(errors: &mut dyn Write, command: &str, message: String) -> i32 {
    let _ = writeln!(errors, "{command}: {message}");
    2
}
