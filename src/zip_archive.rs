use crate::file_management::is_reparse_point;
use crate::files::windows_path;
use crate::search::NamePattern;
use crate::tar::{archive_name, safe_member};
use jiff::{Timestamp, civil, tz::TimeZone};
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, FileTimes, Metadata};
use std::io::{self, BufRead, BufReader, Read, Seek, Write};
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;
use tempfile::NamedTempFile;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipArchive, ZipWriter};

#[derive(Default)]
struct Create {
    recursive: bool,
    quiet: bool,
    junk_paths: bool,
    stdin_list: bool,
    level: Option<i64>,
    archive: OsString,
    files: Vec<OsString>,
}

impl Create {
    fn parse(args: &[OsString]) -> io::Result<Self> {
        let mut options = Self::default();
        let mut operands = false;
        for arg in args {
            let text = arg.to_string_lossy();
            if !operands && text == "--" {
                operands = true;
            } else if !operands && text.len() > 1 && text.starts_with('-') {
                for flag in text[1..].chars() {
                    match flag {
                        'q' => options.quiet = true,
                        'r' => options.recursive = true,
                        'j' => options.junk_paths = true,
                        '@' => options.stdin_list = true,
                        '0'..='9' => options.level = flag.to_digit(10).map(i64::from),
                        _ => return Err(invalid(format!("invalid option -- '{flag}'"))),
                    }
                }
            } else if options.archive.is_empty() {
                options.archive = arg.clone();
            } else {
                options.files.push(arg.clone());
            }
        }
        if options.archive.is_empty() {
            return Err(invalid("missing archive operand"));
        }
        Ok(options)
    }
}

struct Source {
    path: PathBuf,
    metadata: Metadata,
}

pub fn zip(
    args: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    if args == [OsString::from("--help")] {
        return i32::from(writeln!(output, "Usage: zip [-qrj0-9] [-@] ARCHIVE [FILE]...").is_err());
    }
    let result = Create::parse(args).and_then(|options| create(options, input, output, errors));
    match result {
        Ok(status) => status,
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => 0,
        Err(error) => {
            let _ = writeln!(errors, "zip error: {error}");
            3
        }
    }
}

fn create(
    mut options: Create,
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> io::Result<i32> {
    if options.stdin_list {
        for line in BufReader::new(&mut *input).lines() {
            options.files.push(line?.into());
        }
    }
    let stdout = options.archive == "-";
    let archive_path = archive_path(&options.archive);
    let excluded = (!stdout)
        .then(|| archive_path.canonicalize().ok())
        .flatten();
    let mut sources = BTreeMap::new();
    let mut order = Vec::new();
    for file in &options.files {
        let path = windows_path(file);
        if path == Path::new("-") && !options.stdin_list {
            if sources.insert("-".to_owned(), None).is_none() {
                order.push("-".to_owned());
            }
            continue;
        }
        let name = source_name(&path, options.junk_paths)?;
        match collect(
            &options,
            path,
            name,
            excluded.as_deref(),
            &mut sources,
            &mut order,
        ) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if !options.quiet {
                    writeln!(
                        errors,
                        "zip warning: name not matched: {}",
                        file.to_string_lossy()
                    )?;
                }
            }
            Err(error) => return Err(error),
        }
    }
    if sources.is_empty() {
        writeln!(
            output,
            "\nzip error: Nothing to do! ({})",
            archive_path.display()
        )?;
        return Ok(12);
    }
    if stdout {
        let mut writer = ZipWriter::new_stream(output);
        for name in order {
            add(
                &mut writer,
                &name,
                sources.remove(&name).unwrap(),
                &options,
                input,
            )?;
        }
        writer.finish()?;
        return Ok(0);
    }
    let parent = archive_path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temporary = NamedTempFile::new_in(parent)?;
    let mut writer = ZipWriter::new(temporary.as_file_mut());
    let mut changes = Vec::new();
    match File::open(&archive_path) {
        Ok(file) => {
            let mut previous = ZipArchive::new(file)?;
            writer.set_raw_comment(previous.comment().into())?;
            for index in 0..previous.len() {
                let entry = previous.by_index_raw(index)?;
                if let Some((name, source)) = sources.remove_entry(entry.name()) {
                    add(&mut writer, &name, source, &options, input)?;
                    changes.push((name, "updating"));
                } else {
                    writer.raw_copy_file(entry)?;
                }
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    for name in order {
        if let Some(source) = sources.remove(&name) {
            add(&mut writer, &name, source, &options, input)?;
            changes.push((name, "adding"));
        }
    }
    writer.finish()?;
    let published = temporary
        .persist(archive_path)
        .map_err(|error| error.error)?;
    if !options.quiet {
        let mut archive = ZipArchive::new(published)?;
        for (name, operation) in changes {
            let entry = archive.by_name(&name)?;
            if entry.compression() == CompressionMethod::Stored {
                writeln!(output, "  {operation}: {name} (stored 0%)")?;
            } else {
                let ratio = if entry.size() == 0 {
                    0
                } else {
                    (i128::from(entry.size()) - i128::from(entry.compressed_size())) * 100
                        / i128::from(entry.size())
                };
                writeln!(output, "  {operation}: {name} (deflated {ratio}%)")?;
            }
        }
    }
    Ok(0)
}

fn source_name(path: &Path, junk_paths: bool) -> io::Result<String> {
    if junk_paths {
        return Ok(path
            .file_name()
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned()));
    }
    let relative: PathBuf = path
        .components()
        .filter(|part| !matches!(part, Component::RootDir | Component::Prefix(_)))
        .collect();
    Ok(archive_name(&safe_member(&relative)?))
}

fn collect(
    options: &Create,
    path: PathBuf,
    name: String,
    excluded: Option<&Path>,
    sources: &mut BTreeMap<String, Option<Source>>,
    order: &mut Vec<String>,
) -> io::Result<()> {
    let metadata = path.symlink_metadata()?;
    if is_reparse_point(&metadata) {
        return Err(invalid(format!("cannot archive link {}", path.display())));
    }
    if excluded.is_some_and(|archive| path.canonicalize().is_ok_and(|source| source == archive)) {
        return Ok(());
    }
    if metadata.is_dir() && options.recursive {
        if !options.junk_paths && !name.is_empty() {
            add_source(format!("{name}/"), path.clone(), metadata, sources, order)?;
        }
        let mut entries = fs::read_dir(&path)?.collect::<io::Result<Vec<_>>>()?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let leaf = entry.file_name();
            let leaf = leaf.to_string_lossy();
            let child = if options.junk_paths || name.is_empty() {
                leaf.into_owned()
            } else {
                format!("{name}/{leaf}")
            };
            collect(options, entry.path(), child, excluded, sources, order)?;
        }
    } else if metadata.is_file() || metadata.is_dir() && !options.junk_paths && !name.is_empty() {
        let name = if metadata.is_dir() {
            format!("{name}/")
        } else {
            name
        };
        add_source(name, path, metadata, sources, order)?;
    }
    Ok(())
}

fn add_source(
    name: String,
    path: PathBuf,
    metadata: Metadata,
    sources: &mut BTreeMap<String, Option<Source>>,
    order: &mut Vec<String>,
) -> io::Result<()> {
    if let Some(previous) = sources.get(&name) {
        if previous
            .as_ref()
            .is_some_and(|previous| previous.path == path)
        {
            return Ok(());
        }
        return Err(invalid(format!("duplicate archive member: {name}")));
    }
    order.push(name.clone());
    sources.insert(name, Some(Source { path, metadata }));
    Ok(())
}

fn add<W: Write + Seek>(
    archive: &mut ZipWriter<W>,
    name: &str,
    source: Option<Source>,
    options: &Create,
    input: &mut dyn Read,
) -> io::Result<()> {
    let (size, modified) = source.as_ref().map_or((None, None), |source| {
        (Some(source.metadata.len()), source.metadata.modified().ok())
    });
    let (compression, level) = if options.level == Some(0) || size.is_some_and(|bytes| bytes <= 10)
    {
        (CompressionMethod::Stored, None)
    } else {
        (CompressionMethod::Deflated, options.level)
    };
    let modified = modified
        .or_else(|| source.is_none().then(SystemTime::now))
        .and_then(|value| Timestamp::try_from(value).ok())
        .and_then(|value| DateTime::try_from(value.to_zoned(TimeZone::system()).datetime()).ok())
        .unwrap_or_default();
    let settings = SimpleFileOptions::default()
        .compression_method(compression)
        .compression_level(level)
        .last_modified_time(modified)
        .large_file(size.is_none_or(|size| size >= u64::from(u32::MAX) - 65_536));
    if let Some(source) = source {
        if source.metadata.is_dir() {
            archive.add_directory(name, settings.unix_permissions(0o755))?;
        } else {
            archive.start_file(name, settings.unix_permissions(0o644))?;
            io::copy(&mut File::open(source.path)?, archive)?;
        }
    } else {
        archive.start_file(name, settings.unix_permissions(0o644))?;
        io::copy(input, archive)?;
    }
    Ok(())
}

pub(crate) fn archive_path(value: &OsStr) -> PathBuf {
    let mut path = windows_path(value);
    if value != "-" && path.extension().is_none() {
        path.set_extension("zip");
    }
    path
}

#[derive(Clone, Copy, Default, PartialEq)]
enum ReadMode {
    #[default]
    Extract,
    Print,
    Test,
    List,
    Names,
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Overwrite {
    #[default]
    Ask,
    Never,
    Always,
}

#[derive(Default)]
struct Extract {
    mode: ReadMode,
    quiet: u8,
    junk_paths: bool,
    overwrite: Overwrite,
    output_dir: Option<PathBuf>,
    archive: OsString,
    members: Vec<NamePattern>,
    excluded: Vec<NamePattern>,
}

impl Extract {
    fn parse(args: &[OsString]) -> io::Result<Self> {
        let mut options = Self::default();
        let mut operands = false;
        let mut exclude = false;
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let text = arg.to_string_lossy();
            if !operands && text == "--" {
                operands = true;
                continue;
            }
            if !operands && text == "-x" && !options.archive.is_empty() {
                exclude = true;
                continue;
            }
            if !operands && text.len() > 1 && text.starts_with('-') {
                if text == "-Z1" {
                    options.mode = ReadMode::Names;
                    continue;
                }
                for (index, flag) in text[1..].char_indices() {
                    match flag {
                        'q' => options.quiet = options.quiet.saturating_add(1),
                        'p' => options.mode = ReadMode::Print,
                        'l' => options.mode = ReadMode::List,
                        't' => options.mode = ReadMode::Test,
                        'j' => options.junk_paths = true,
                        'n' => options.overwrite = Overwrite::Never,
                        'o' => options.overwrite = Overwrite::Always,
                        'd' => {
                            let tail = &text[index + 2..];
                            let dir = if tail.is_empty() {
                                args.next()
                                    .ok_or_else(|| invalid("option -d requires a directory"))?
                                    .as_os_str()
                            } else {
                                OsStr::new(tail)
                            };
                            options.output_dir = Some(windows_path(dir));
                            break;
                        }
                        _ => return Err(invalid(format!("invalid option -- '{flag}'"))),
                    }
                }
            } else if options.archive.is_empty() {
                options.archive = arg.clone();
            } else {
                let patterns = if exclude {
                    &mut options.excluded
                } else {
                    &mut options.members
                };
                patterns.push(NamePattern::new(&text));
            }
        }
        if options.archive.is_empty() {
            return Err(invalid("missing archive operand"));
        }
        Ok(options)
    }
}

pub fn unzip(
    args: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    if let Some(option) = args.first().and_then(|arg| arg.to_str())
        && let Some(flags) = option.strip_prefix("-Z")
    {
        let mut arguments = args[1..].to_vec();
        if !flags.is_empty() {
            arguments.insert(0, format!("-{flags}").into());
        }
        return crate::zipinfo::zipinfo(&arguments, input, output, errors);
    }
    if args == [OsString::from("--help")] {
        return i32::from(
            writeln!(
                output,
                "Usage: unzip [-lpqtjno] ARCHIVE [FILE]... [-x PATTERN]... [-d DIR]"
            )
            .is_err(),
        );
    }
    let options = match Extract::parse(args) {
        Ok(options) => options,
        Err(error) => {
            let _ = writeln!(errors, "unzip: {error}");
            return 10;
        }
    };
    match extract(&options, input, output, errors) {
        Ok(status) => status,
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => 0,
        Err(error) => {
            let _ = writeln!(errors, "unzip: {error}");
            2
        }
    }
}

fn extract(
    options: &Extract,
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> io::Result<i32> {
    let requested = windows_path(&options.archive);
    let implied = archive_path(&options.archive);
    let file = match File::open(&requested).or_else(|error| {
        if error.kind() == io::ErrorKind::NotFound && requested != implied {
            File::open(&implied)
        } else {
            Err(error)
        }
    }) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if options.mode != ReadMode::Print {
                writeln!(
                    errors,
                    "unzip: cannot find or open {}, {} or {}.ZIP.",
                    requested.display(),
                    implied.display(),
                    requested.display()
                )?;
            }
            return Ok(9);
        }
        Err(error) => return Err(error),
    };
    let display = if requested.is_file() {
        requested
    } else {
        implied
    };
    let mut archive = ZipArchive::new(file)?;
    if options.quiet == 0 && !matches!(options.mode, ReadMode::Print | ReadMode::Names) {
        writeln!(output, "Archive:  {}", display.display())?;
    }
    if options.mode == ReadMode::List {
        writeln!(
            output,
            "  Length      Date    Time    Name\n---------  ---------- -----   ----"
        )?;
    }
    let mut used = 0;
    let mut bytes = 0u64;
    let mut found = vec![false; options.members.len()];
    let mut status = 0;
    let mut replace = options.overwrite;
    for index in 0..archive.len() {
        let name = archive.name_for_index(index).unwrap_or_default();
        let mut selected = found.is_empty();
        for (pattern, matched) in options.members.iter().zip(&mut found) {
            if pattern.matches(name) {
                *matched = true;
                selected = true;
            }
        }
        if !selected || options.excluded.iter().any(|pattern| pattern.matches(name)) {
            continue;
        }
        let raw = matches!(options.mode, ReadMode::List | ReadMode::Names);
        let mut member = if raw {
            archive.by_index_raw(index)?
        } else {
            archive.by_index(index)?
        };
        let name = member.name().to_owned();
        let directory = member.is_dir();
        used += 1;
        bytes = bytes.saturating_add(member.size());
        match options.mode {
            ReadMode::Names => writeln!(output, "{name}")?,
            ReadMode::List => {
                let date = member.last_modified().unwrap_or_default();
                writeln!(
                    output,
                    "{:>9}  {:02}-{:02}-{:04} {:02}:{:02}   {name}",
                    member.size(),
                    date.month(),
                    date.day(),
                    date.year(),
                    date.hour(),
                    date.minute()
                )?;
            }
            ReadMode::Print if !directory => {
                io::copy(&mut member, output)?;
            }
            ReadMode::Print => {}
            ReadMode::Test => {
                if options.quiet == 0 {
                    write!(output, "    testing: {name:<24} ")?;
                }
                match io::copy(&mut member, &mut io::sink()) {
                    Ok(_) if options.quiet == 0 => writeln!(output, "OK")?,
                    Ok(_) => {}
                    Err(error) => {
                        writeln!(errors, "unzip: {name}: {error}")?;
                        status = 2;
                    }
                }
            }
            ReadMode::Extract => {
                match restore(&mut member, options, &mut replace, input, output, errors) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::BrokenPipe => return Err(error),
                    Err(error) => {
                        writeln!(errors, "unzip: {name}: {error}")?;
                        status = 2;
                    }
                }
            }
        }
    }
    if options.mode == ReadMode::List {
        writeln!(
            output,
            "---------                     -------\n{bytes:>9}                     {used} file{}",
            if used == 1 { "" } else { "s" }
        )?;
    }
    if options.mode == ReadMode::Test && status == 0 && options.quiet < 2 && used != 0 {
        writeln!(
            output,
            "No errors detected in compressed data of {}.",
            display.display()
        )?;
    }
    if found.contains(&false) && status == 0 {
        status = if used == 0 { 11 } else { 1 };
    }
    Ok(status)
}

fn restore<R: Read>(
    member: &mut zip::read::ZipFile<'_, R>,
    options: &Extract,
    replace: &mut Overwrite,
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> io::Result<()> {
    let name = member.name();
    if name.contains(['\\', '\0']) || member.is_symlink() {
        return Err(invalid("unsupported archive member path or type"));
    }
    let mut relative = safe_member(Path::new(name))?;
    if relative.as_os_str().is_empty() {
        return Err(invalid("empty archive member path"));
    }
    let directory = member.is_dir();
    if options.junk_paths {
        if directory {
            return Ok(());
        }
        relative = PathBuf::from(
            relative
                .file_name()
                .ok_or_else(|| invalid("missing file name"))?,
        );
    }
    let root = options.output_dir.as_deref().unwrap_or(Path::new("."));
    fs::create_dir_all(root)?;
    let mut target = root.to_path_buf();
    let parent = if directory {
        relative.as_path()
    } else {
        relative.parent().unwrap_or(Path::new(""))
    };
    for part in parent.components() {
        target.push(part.as_os_str());
        match fs::create_dir(&target) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                let metadata = target.symlink_metadata()?;
                if !metadata.is_dir() || is_reparse_point(&metadata) {
                    return Err(invalid(format!(
                        "unsafe output directory: {}",
                        target.display()
                    )));
                }
            }
            Err(error) => return Err(error),
        }
    }
    if directory {
        return Ok(());
    }
    let target = root.join(relative);
    let overwrite = match target.symlink_metadata() {
        Ok(metadata) if !metadata.is_file() || is_reparse_point(&metadata) => {
            return Err(invalid(format!("unsafe output file: {}", target.display())));
        }
        Ok(_) => match *replace {
            Overwrite::Never => return Ok(()),
            Overwrite::Always => true,
            Overwrite::Ask => {
                if !ask_replace(&target, replace, input, errors)? {
                    return Ok(());
                }
                true
            }
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(error),
    };
    let action = if member.compression() == CompressionMethod::Stored {
        "extracting"
    } else {
        "inflating"
    };
    let modified = member
        .last_modified()
        .and_then(|date| civil::DateTime::try_from(date).ok())
        .and_then(|date| TimeZone::system().to_timestamp(date).ok())
        .map(SystemTime::from);
    let mut temporary = NamedTempFile::new_in(
        target
            .parent()
            .ok_or_else(|| invalid("missing output parent"))?,
    )?;
    io::copy(member, &mut temporary)?;
    if let Some(modified) = modified {
        temporary
            .as_file()
            .set_times(FileTimes::new().set_modified(modified))?;
    }
    if overwrite {
        temporary.persist(&target).map_err(|error| error.error)?;
    } else {
        temporary
            .persist_noclobber(&target)
            .map_err(|error| error.error)?;
    }
    if options.quiet == 0 {
        writeln!(output, "  {action}: {}  ", target.display())?;
    }
    Ok(())
}

fn ask_replace(
    target: &Path,
    replace: &mut Overwrite,
    input: &mut dyn Read,
    errors: &mut dyn Write,
) -> io::Result<bool> {
    write!(
        errors,
        "replace {}? [y]es, [n]o, [A]ll, [N]one: ",
        target.display()
    )?;
    errors.flush()?;
    let mut first = [0];
    if input.read(&mut first)? == 0 {
        *replace = Overwrite::Never;
        return Ok(false);
    }
    let mut rest = first;
    while rest[0] != b'\n' && input.read(&mut rest)? != 0 {}
    match first[0] {
        b'A' => *replace = Overwrite::Always,
        b'N' => *replace = Overwrite::Never,
        _ => {}
    }
    Ok(matches!(first[0], b'y' | b'Y' | b'A'))
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}
