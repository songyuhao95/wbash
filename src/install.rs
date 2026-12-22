use crate::file_management::{is_reparse_point, same_file};
use crate::file_modes;
use crate::files::windows_path;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, FileTimes, Metadata};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;
use uucore::fs::are_files_identical;

#[derive(Default)]
struct Options<'a> {
    create_leading: bool,
    directories: bool,
    preserve_times: bool,
    compare: bool,
    verbose: bool,
    no_target_directory: bool,
    target_directory: Option<&'a OsStr>,
    mode: Option<u32>,
    help: bool,
}

pub fn install(
    arguments: &[OsString],
    _: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let (options, paths) = match options(arguments) {
        Ok(parsed) => parsed,
        Err(error) => {
            let _ = writeln!(errors, "install: {error}");
            return 1;
        }
    };
    if options.help {
        let _ = writeln!(
            output,
            "Usage: install [-CDdprTv] [-m mode] [-t directory] SOURCE... DEST"
        );
        return 0;
    }
    let operation = if options.directories {
        install_directories(&paths, &options, output, errors)
    } else {
        install_files(&paths, &options, output, errors)
    };
    match operation {
        Ok(status) => status,
        Err(error) => {
            let _ = writeln!(errors, "install: {error}");
            1
        }
    }
}

fn options(arguments: &[OsString]) -> Result<(Options<'_>, Vec<PathBuf>), String> {
    let mut options = Options::default();
    let mut arguments = arguments.iter().map(OsString::as_os_str);
    let mut paths = Vec::new();
    let mut mode = None;
    while let Some(argument) = arguments.next() {
        if argument == "--" {
            paths.extend(arguments.map(windows_path));
            break;
        }
        let Some(flag) = argument
            .to_str()
            .and_then(|text| text.strip_prefix('-'))
            .filter(|flag| !flag.is_empty())
        else {
            paths.push(windows_path(argument));
            continue;
        };
        let (flag, attached) = if let Some(long) = flag.strip_prefix('-') {
            let (name, value) = long.split_once('=').unwrap_or((long, ""));
            let flag = match name {
                "compare" => "C",
                "directory" => "d",
                "preserve-timestamps" => "p",
                "verbose" => "v",
                "no-target-directory" => "T",
                "target-directory" => "t",
                "mode" => "m",
                "help" => "h",
                _ => return Err(format!("unrecognized option {argument:?}")),
            };
            (flag, long.contains('=').then_some(OsStr::new(value)))
        } else {
            (flag, None)
        };
        for (index, key) in flag.bytes().enumerate() {
            match key {
                b'C' => options.compare = true,
                b'D' => options.create_leading = true,
                b'd' => options.directories = true,
                b'p' => options.preserve_times = true,
                b'v' => options.verbose = true,
                b'T' => options.no_target_directory = true,
                b'h' => options.help = true,
                b'c' => {}
                b'm' | b't' => {
                    let rest = &flag[index + 1..];
                    let value = if rest.is_empty() {
                        attached.or_else(|| arguments.next())
                    } else {
                        Some(OsStr::new(rest))
                    }
                    .ok_or_else(|| format!("{argument:?} requires a value"))?;
                    if key == b'm' {
                        mode = Some(value);
                    } else {
                        options.target_directory = Some(value);
                    }
                    break;
                }
                _ => return Err(format!("unsupported option -{}", char::from(key))),
            }
        }
    }
    if let Some(value) = mode {
        let value = value.to_string_lossy();
        options.mode = Some(
            file_modes::parse(&value, 0, options.directories)
                .ok_or_else(|| format!("invalid mode {value:?}"))?,
        );
    }
    if options.no_target_directory && options.target_directory.is_some()
        || options.directories
            && (options.no_target_directory || options.target_directory.is_some())
    {
        return Err("options -d, -t and -T are mutually exclusive".into());
    }
    Ok((options, paths))
}

fn install_directories(
    paths: &[PathBuf],
    options: &Options<'_>,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> io::Result<i32> {
    if paths.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "missing file operand",
        ));
    }
    let mut status = 0;
    for path in paths {
        let result = make_directories(path, options.verbose, output);
        #[cfg(not(windows))]
        let result =
            result.and_then(|()| set_mode(&File::open(path)?, options.mode.unwrap_or(0o755)));
        if let Err(error) = result {
            writeln!(errors, "install: {}: {error}", path.display())?;
            status = 1;
        }
    }
    Ok(status)
}

fn install_files(
    paths: &[PathBuf],
    options: &Options<'_>,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> io::Result<i32> {
    let (sources, target) = if let Some(target) = options.target_directory {
        (paths, windows_path(target))
    } else {
        let (target, sources) = paths
            .split_last()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing file operand"))?;
        (sources, target.clone())
    };
    if sources.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "missing source operand",
        ));
    }
    let into_directory =
        options.target_directory.is_some() || !options.no_target_directory && target.is_dir();
    if !into_directory && sources.len() > 1 {
        return Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            format!("target '{}'", target.display()),
        ));
    }
    if options.target_directory.is_some() && !target.is_dir() && !options.create_leading {
        return Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            format!("target '{}'", target.display()),
        ));
    }
    let mut status = 0;
    for source in sources {
        let destination = if into_directory {
            target.join(source.file_name().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "invalid source path")
            })?)
        } else {
            target.clone()
        };
        match copy_file(source, &destination, options, output) {
            Ok(true) if options.verbose => writeln!(
                output,
                "'{}' -> '{}'",
                source.display(),
                destination.display()
            )?,
            Ok(_) => {}
            Err(error) => {
                writeln!(
                    errors,
                    "install: {} -> {}: {error}",
                    source.display(),
                    destination.display()
                )?;
                status = 1;
            }
        }
    }
    Ok(status)
}

fn copy_file(
    source: &Path,
    destination: &Path,
    options: &Options<'_>,
    output: &mut dyn Write,
) -> io::Result<bool> {
    let number = options.mode.unwrap_or(0o755);
    let mut input = File::open(source)?;
    let source_meta = input.metadata()?;
    if !source_meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "source is not a regular file",
        ));
    }
    let destination_meta = match fs::symlink_metadata(destination) {
        Ok(metadata) => Some(metadata),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    if let Some(metadata) = &destination_meta {
        if metadata.is_dir() {
            return Err(io::ErrorKind::IsADirectory.into());
        }
        if !is_reparse_point(metadata) {
            if same_file(source, destination)? {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "source and destination are the same file",
                ));
            }
            if options.compare
                && source_meta.len() == metadata.len()
                && mode_matches(metadata, number)
                && are_files_identical(source, destination)?
            {
                return Ok(false);
            }
        }
    }
    let parent = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if options.create_leading {
        make_directories(parent, options.verbose, output)?;
    }
    let mut temporary = NamedTempFile::new_in(parent)?;
    io::copy(&mut input, &mut temporary)?;
    if options.preserve_times {
        temporary.as_file().set_times(
            FileTimes::new()
                .set_accessed(source_meta.accessed()?)
                .set_modified(source_meta.modified()?),
        )?;
    }
    #[cfg(windows)]
    let file = if destination_meta
        .as_ref()
        .is_some_and(|meta| !is_reparse_point(meta) && meta.permissions().readonly())
    {
        crate::windows_metadata::replace_readonly(temporary.path(), destination)?;
        temporary.into_file()
    } else {
        temporary
            .persist(destination)
            .map_err(|error| error.error)?
    };
    #[cfg(windows)]
    set_mode(&file, number)?;
    #[cfg(not(windows))]
    {
        set_mode(temporary.as_file(), number)?;
        temporary
            .persist(destination)
            .map_err(|error| error.error)?;
    }
    Ok(true)
}

fn make_directories(path: &Path, verbose: bool, output: &mut dyn Write) -> io::Result<()> {
    if !verbose {
        return fs::create_dir_all(path);
    }
    let ancestors: Vec<_> = path
        .ancestors()
        .take_while(|parent| !parent.as_os_str().is_empty() && !parent.is_dir())
        .collect();
    for path in ancestors.into_iter().rev() {
        match fs::create_dir(path) {
            Ok(()) => writeln!(output, "install: creating directory '{}'", path.display())?,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(windows)]
fn set_mode(file: &File, mode: u32) -> io::Result<()> {
    let mut permissions = file.metadata()?.permissions();
    permissions.set_readonly(mode & 0o200 == 0);
    file.set_permissions(permissions)
}

#[cfg(not(windows))]
fn set_mode(file: &File, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(fs::Permissions::from_mode(mode))
}

#[cfg(windows)]
fn mode_matches(metadata: &Metadata, mode: u32) -> bool {
    metadata.permissions().readonly() == (mode & 0o200 == 0)
}

#[cfg(not(windows))]
fn mode_matches(metadata: &Metadata, mode: u32) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o7777 == mode
}
