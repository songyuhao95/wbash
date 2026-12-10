mod parse;

use std::ffi::{OsStr, OsString};
use std::fs::{self, Permissions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use super::{hunk_range, lines, strip_trailing_cr, write_content};
use crate::files::windows_path;
use crate::search::is_reparse_point;
use crate::tar::safe_member;
use parse::{Ed, FilePatch, Format, Hunk, Kind};

const USAGE: &str = "Usage: patch [OPTION]... [ORIGINAL [PATCHFILE]]";

enum Reverse {
    Ask,
    Batch,
    Force,
    Forward,
}

struct Options {
    input: Option<PathBuf>,
    output: Option<PathBuf>,
    reject: Option<PathBuf>,
    original: Option<PathBuf>,
    directory: PathBuf,
    format: Option<Format>,
    strip: Option<usize>,
    fuzz: usize,
    reverse: bool,
    detect_reverse: Reverse,
    whitespace: bool,
    dry_run: bool,
    binary: bool,
    quiet: bool,
    backup: bool,
    backup_mismatch: bool,
    suffix: OsString,
    remove_empty: bool,
    posix: bool,
}

impl Options {
    fn parse(arguments: &[OsString]) -> Result<Self, String> {
        let posix = std::env::var_os("POSIXLY_CORRECT").is_some();
        let mut options = Self {
            input: None,
            output: None,
            reject: None,
            original: None,
            directory: PathBuf::from("."),
            format: None,
            strip: None,
            fuzz: 2,
            reverse: false,
            detect_reverse: Reverse::Ask,
            whitespace: false,
            dry_run: false,
            binary: false,
            quiet: false,
            backup: false,
            backup_mismatch: !posix,
            suffix: std::env::var_os("SIMPLE_BACKUP_SUFFIX").unwrap_or_else(|| ".orig".into()),
            remove_empty: false,
            posix,
        };
        let mut flags = true;
        let mut operands = Vec::new();
        let mut arguments = arguments.iter();
        while let Some(argument) = arguments.next() {
            let text = argument.to_str().unwrap_or_default();
            if flags && text == "--" {
                flags = false;
                continue;
            }
            if !flags || !text.starts_with('-') || text == "-" {
                operands.push(windows_path(argument));
                continue;
            }
            let (letters, attached) = if let Some(long) = text.strip_prefix("--") {
                let (name, value) = long
                    .split_once('=')
                    .map_or((long, None), |(name, value)| (name, Some(value)));
                match name {
                    "input" => ("i", value),
                    "output" => ("o", value),
                    "reject-file" => ("r", value),
                    "directory" => ("d", value),
                    "strip" => ("p", value),
                    "fuzz" => ("F", value),
                    "suffix" => ("z", value),
                    _ if value.is_some() => return Err(format!("invalid option '{text}'")),
                    "unified" => ("u", None),
                    "context" => ("c", None),
                    "normal" => ("n", None),
                    "ed" => ("e", None),
                    "reverse" => ("R", None),
                    "forward" => ("N", None),
                    "force" => ("f", None),
                    "batch" => ("t", None),
                    "ignore-whitespace" => ("l", None),
                    "silent" | "quiet" => ("s", None),
                    "backup" => ("b", None),
                    "remove-empty-files" => ("E", None),
                    "dry-run" => {
                        options.dry_run = true;
                        continue;
                    }
                    "binary" => {
                        options.binary = true;
                        continue;
                    }
                    "posix" => {
                        options.posix = true;
                        options.backup_mismatch = false;
                        continue;
                    }
                    "backup-if-mismatch" | "no-backup-if-mismatch" => {
                        options.backup_mismatch = name == "backup-if-mismatch";
                        continue;
                    }
                    _ => return Err(format!("unrecognized option '{text}'")),
                }
            } else {
                (&text[1..], None)
            };
            let mut letters = letters.chars();
            while let Some(flag) = letters.next() {
                match flag {
                    'u' => options.format = Some(Format::Unified),
                    'c' => options.format = Some(Format::Context),
                    'n' => options.format = Some(Format::Normal),
                    'e' => options.format = Some(Format::Ed),
                    'R' => options.reverse = true,
                    'N' => options.detect_reverse = Reverse::Forward,
                    'f' => options.detect_reverse = Reverse::Force,
                    't' => options.detect_reverse = Reverse::Batch,
                    'l' => options.whitespace = true,
                    's' => options.quiet = true,
                    'b' => options.backup = true,
                    'E' => options.remove_empty = true,
                    'p' | 'F' | 'i' | 'o' | 'r' | 'd' | 'z' => {
                        let tail = letters.as_str();
                        let value = attached
                            .or_else(|| (!tail.is_empty()).then_some(tail))
                            .map(OsString::from)
                            .or_else(|| arguments.next().cloned())
                            .ok_or_else(|| format!("option '-{flag}' requires an argument"))?;
                        if flag == 'p' || flag == 'F' {
                            let number = value
                                .to_str()
                                .and_then(|text| text.parse().ok())
                                .ok_or_else(|| {
                                    format!("invalid number '{}'", value.to_string_lossy())
                                })?;
                            if flag == 'p' {
                                options.strip = Some(number);
                            } else {
                                options.fuzz = number;
                            }
                        } else {
                            let path = windows_path(&value);
                            match flag {
                                'i' => options.input = Some(path),
                                'o' => options.output = Some(path),
                                'r' => options.reject = Some(path),
                                'd' => options.directory = path,
                                'z' => options.suffix = value,
                                _ => unreachable!(),
                            }
                        }
                        break;
                    }
                    _ => return Err(format!("invalid option -- '{flag}'")),
                }
            }
        }
        let mut operands = operands.into_iter();
        options.original = operands.next();
        if let Some(input) = operands.next()
            && options.input.replace(input).is_some()
        {
            return Err("patch input was specified twice".into());
        }
        if operands.next().is_some() {
            return Err("too many arguments".into());
        }
        if options.suffix.is_empty() || options.suffix.to_string_lossy().contains(['/', '\\', ':'])
        {
            return Err("invalid backup suffix".into());
        }
        Ok(options)
    }
}

pub fn patch(
    arguments: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    if arguments == ["--help"] {
        return if writeln!(output, "{USAGE}").is_ok() {
            0
        } else {
            2
        };
    }
    if arguments == ["--version"] || arguments == ["-v"] {
        return if writeln!(output, "patch (wbash {})", env!("CARGO_PKG_VERSION")).is_ok() {
            0
        } else {
            2
        };
    }
    match Options::parse(arguments)
        .and_then(|options| run(&options, input, output).map_err(|error| error.to_string()))
    {
        Ok(status) => status,
        Err(error) => {
            let _ = writeln!(errors, "patch: **** {error}");
            2
        }
    }
}

fn run(options: &Options, input: &mut dyn Read, output: &mut dyn Write) -> io::Result<i32> {
    let mut data = match &options.input {
        Some(path) if path != Path::new("-") => fs::read(options.directory.join(path))?,
        _ => {
            let mut data = Vec::new();
            input.read_to_end(&mut data)?;
            data
        }
    };
    if !options.binary
        && data
            .split_inclusive(|byte| *byte == b'\n')
            .find(|line| line.ends_with(b"\n"))
            .is_some_and(|line| line.ends_with(b"\r\n"))
    {
        strip_trailing_cr(&mut data);
        if !options.quiet {
            writeln!(
                output,
                "(Stripping trailing CRs from patch; use --binary to disable.)"
            )?;
        }
    }
    let patches = parse::parse(&data, options.format).map_err(invalid)?;
    if patches.len() > 1 && (options.original.is_some() || options.output.is_some()) {
        return Err(invalid(
            "multiple file patches with a single explicit file operand",
        ));
    }
    let mut status = 0;
    for patch in patches {
        status = status.max(apply(options, &patch, output)?);
    }
    Ok(status)
}

fn apply(options: &Options, patch: &FilePatch, output: &mut dyn Write) -> io::Result<i32> {
    let Some(relative) = select_name(options, patch)? else {
        if !options.quiet {
            writeln!(output, "can't find file to patch")?;
            writeln!(output, "Perhaps you used the wrong -p or --strip option?")?;
            writeln!(output, "Skipping patch.")?;
        }
        return Ok(1);
    };
    let path = options.directory.join(&relative);
    let destination = options.output.as_ref().unwrap_or(&relative);
    let target = options.directory.join(destination);
    let original = load_original(&path)?;
    if !patch.ed.is_empty() {
        if options.reverse {
            return Err(invalid("can't reverse an ed script"));
        }
        if original.is_none() {
            return Err(invalid(format!(
                "{}: No such file or directory",
                display(&relative)
            )));
        }
        let data = apply_ed(
            &patch.ed,
            &original.as_ref().expect("original was checked").0,
        )?;
        announce(options, &relative, destination, output)?;
        if !options.dry_run {
            save_data(destination, &target, &data, original.as_ref(), output)?;
        }
        return Ok(0);
    }
    announce(options, &relative, destination, output)?;
    let source = original
        .as_ref()
        .map_or(&[][..], |(contents, _)| contents.as_slice());
    let source_lines = lines(source);
    let mut reverse = options.reverse;
    let mut skipped = false;
    let creating = from_null(patch, reverse);
    let already_exists = creating && original.is_some();
    let first_hunk = &patch.hunks[0];
    if !matches!(options.detect_reverse, Reverse::Force)
        && (already_exists || locate(first_hunk, reverse, &source_lines, 0, 0, options).is_none())
        && !from_null(patch, !reverse)
        && (!before(first_hunk, !reverse).is_empty() || source.is_empty())
        && locate(first_hunk, !reverse, &source_lines, 0, 0, options).is_some()
    {
        if matches!(options.detect_reverse, Reverse::Batch) {
            reverse = !reverse;
            if !options.quiet {
                let decision = if reverse {
                    "Assuming -R"
                } else {
                    "Ignoring -R"
                };
                writeln!(
                    output,
                    "Reversed (or previously applied) patch detected!  {decision}."
                )?;
            }
        } else {
            skipped = true;
            if !options.quiet {
                writeln!(
                    output,
                    "Reversed (or previously applied) patch detected!  Skipping patch."
                )?;
            }
        }
    }
    let mut patched = Vec::new();
    let mut rejects = Vec::new();
    let mut cursor = 0;
    let mut offset = 0_i128;
    let mut mismatch = false;
    let creating = from_null(patch, reverse);
    for (index, hunk) in patch.hunks.iter().enumerate() {
        if skipped {
            rejects.push(hunk);
            continue;
        }
        let number = index + 1;
        let original_start = before(hunk, reverse).start as i128;
        let new_start = after(hunk, reverse).start as i128;
        let expected = new_start + offset + 1;
        let position = if creating && original.is_some() {
            None
        } else {
            locate(hunk, reverse, &source_lines, cursor, offset, options)
        };
        if let Some((start, fuzz)) = position {
            offset = start as i128 - original_start;
            mismatch |= offset != 0 || fuzz != 0;
            if !options.quiet && (offset != 0 || fuzz != 0) {
                write!(
                    output,
                    "Hunk #{number} succeeded at {}",
                    new_start + offset + 1
                )?;
                if fuzz != 0 {
                    write!(output, " with fuzz {fuzz}")?;
                }
                if offset != 0 {
                    let units = if offset.abs() == 1 { "line" } else { "lines" };
                    write!(output, " (offset {offset} {units})")?;
                }
                writeln!(output, ".")?;
            }
            for line in &source_lines[cursor..start] {
                patched.extend_from_slice(line);
            }
            cursor = start;
            for line in &hunk.lines {
                match orientation(line.kind, reverse) {
                    Kind::Context => {
                        patched.extend_from_slice(source_lines[cursor]);
                        cursor += 1;
                    }
                    Kind::Delete => cursor += 1,
                    Kind::Insert => patched.extend_from_slice(line.bytes),
                }
            }
        } else {
            mismatch = true;
            rejects.push(hunk);
            if !options.quiet {
                let different_endings = source.contains(&b'\r')
                    && hunk.lines.iter().all(|line| !line.bytes.ends_with(b"\r\n"));
                let suffix = if different_endings {
                    " (different line endings)"
                } else {
                    ""
                };
                writeln!(output, "Hunk #{number} FAILED at {expected}{suffix}.")?;
            }
        }
    }
    for line in &source_lines[cursor..] {
        patched.extend_from_slice(line);
    }
    let rejected = rejects.len();
    if rejected != 0 {
        let result = if skipped { "ignored" } else { "FAILED" };
        let reject = options
            .reject
            .clone()
            .unwrap_or_else(|| append_suffix(destination, ".rej".as_ref()));
        write!(
            output,
            "{rejected} out of {} hunk{} {result}",
            patch.hunks.len(),
            if patch.hunks.len() == 1 { "" } else { "s" }
        )?;
        if !options.dry_run {
            writeln!(output, " -- saving rejects to file {}", display(&reject))?;
            save_reject(
                &options.directory.join(reject),
                &relative,
                &rejects,
                reverse,
            )?;
        } else {
            writeln!(output)?;
        }
    }
    if !options.dry_run && !skipped {
        if let Some((contents, permissions)) = &original
            && (options.backup || (mismatch && options.backup_mismatch))
            && options.output.is_none()
        {
            atomic_save(
                &append_suffix(&path, &options.suffix),
                contents,
                Some(permissions),
            )?;
        }
        if cursor != 0 || rejected < patch.hunks.len() || options.output.is_some() {
            let removing = to_null(patch, reverse) || options.remove_empty;
            if removing && rejected == 0 && patched.is_empty() && options.output.is_none() {
                if original.is_some() {
                    fs::remove_file(path)?;
                }
            } else {
                save_data(destination, &target, &patched, original.as_ref(), output)?;
            }
        }
    }
    Ok(i32::from(rejected != 0))
}

fn announce(
    options: &Options,
    relative: &Path,
    destination: &Path,
    output: &mut dyn Write,
) -> io::Result<()> {
    if !options.quiet {
        let verb = if options.dry_run {
            "checking"
        } else {
            "patching"
        };
        if destination == relative {
            writeln!(output, "{verb} file {}", quoted(relative))?;
        } else if destination != Path::new("-") {
            writeln!(
                output,
                "{verb} file {} (read from {})",
                quoted(destination),
                quoted(relative)
            )?;
        }
    }
    Ok(())
}

fn from_null(patch: &FilePatch, reverse: bool) -> bool {
    let name = if reverse {
        &patch.new_name
    } else {
        &patch.old_name
    };
    name.as_deref() == Some("/dev/null")
}

fn to_null(patch: &FilePatch, reverse: bool) -> bool {
    from_null(patch, !reverse)
}

fn select_name(options: &Options, patch: &FilePatch) -> io::Result<Option<PathBuf>> {
    if let Some(path) = &options.original {
        return Ok(Some(path.clone()));
    }
    let mut candidates = Vec::new();
    for name in [&patch.old_name, &patch.new_name, &patch.index]
        .into_iter()
        .flatten()
    {
        if name == "/dev/null" {
            continue;
        }
        let normalized = name.replace('\\', "/");
        let parts: Vec<_> = normalized
            .split('/')
            .filter(|part| !part.is_empty())
            .collect();
        let start = options
            .strip
            .unwrap_or_else(|| parts.len().saturating_sub(1));
        let Some(rest) = parts.get(start..).filter(|rest| !rest.is_empty()) else {
            continue;
        };
        if start == 0 && options.strip.is_some() && normalized.starts_with('/') {
            return Err(invalid(format!("unsafe patch path: {name}")));
        }
        let relative = safe_member(&windows_path(OsStr::new(&rest.join("/"))))
            .map_err(|_| invalid(format!("unsafe patch path: {name}")))?;
        if relative.as_os_str().is_empty() || candidates.contains(&relative) {
            continue;
        }
        check_components(&options.directory, &relative)?;
        candidates.push(relative);
    }
    if !options.posix {
        candidates.sort_by_key(|path| {
            (
                path.components().count(),
                path.file_name().map_or(0, OsStr::len),
                path.as_os_str().len(),
            )
        });
    }
    if let Some(found) = candidates
        .iter()
        .find(|path| options.directory.join(path).is_file())
    {
        return Ok(Some(found.clone()));
    }
    if from_null(patch, options.reverse) || from_null(patch, !options.reverse) {
        return Ok(candidates.into_iter().next());
    }
    Ok(None)
}

fn check_components(directory: &Path, relative: &Path) -> io::Result<()> {
    let mut path = directory.to_path_buf();
    for component in relative.components() {
        path.push(component.as_os_str());
        match fs::symlink_metadata(&path) {
            Ok(metadata) if is_reparse_point(&metadata) => {
                return Err(invalid(format!("unsafe patch path: {}", display(relative))));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => break,
            Err(error) => return Err(error),
            _ => {}
        }
    }
    Ok(())
}

fn load_original(path: &Path) -> io::Result<Option<(Vec<u8>, Permissions)>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() && !is_reparse_point(&metadata) => {
            Ok(Some((fs::read(path)?, metadata.permissions())))
        }
        Ok(_) => Err(invalid(format!("{} is not a regular file", display(path)))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn before(hunk: &Hunk, reverse: bool) -> std::ops::Range<usize> {
    after(hunk, !reverse)
}

fn after(hunk: &Hunk, reverse: bool) -> std::ops::Range<usize> {
    if reverse {
        hunk.old.clone()
    } else {
        hunk.new.clone()
    }
}

fn orientation(kind: Kind, reverse: bool) -> Kind {
    match (kind, reverse) {
        (Kind::Delete, true) => Kind::Insert,
        (Kind::Insert, true) => Kind::Delete,
        _ => kind,
    }
}

fn locate(
    hunk: &Hunk,
    reverse: bool,
    source: &[&[u8]],
    cursor: usize,
    offset: i128,
    options: &Options,
) -> Option<(usize, usize)> {
    let range = before(hunk, reverse);
    let end = source.len().checked_sub(range.len())?;
    if cursor > end {
        return None;
    }
    let expected = range.start as i128 + offset;
    let nearest = expected.clamp(cursor as i128, end as i128) as usize;
    let prefix = hunk
        .lines
        .iter()
        .take_while(|line| line.kind == Kind::Context)
        .count();
    let suffix = hunk
        .lines
        .iter()
        .rev()
        .take_while(|line| line.kind == Kind::Context)
        .count();
    let context = prefix.max(suffix);
    for fuzz in 0..=options.fuzz.min(context) {
        let front = (prefix + fuzz).saturating_sub(context);
        let back = (suffix + fuzz).saturating_sub(context);
        let compare = &hunk.lines[front..hunk.lines.len() - back];
        let check = |start: usize| {
            let source = &source[start + front..start + range.len() - back];
            compare
                .iter()
                .filter(|line| orientation(line.kind, reverse) != Kind::Insert)
                .zip(source)
                .all(|(line, actual)| equal(line.bytes, actual, options.whitespace))
        };
        if prefix + fuzz < context && range.start == 0 {
            if cursor == 0 && check(0) {
                return Some((0, fuzz));
            }
        } else if suffix + fuzz < context {
            if check(end) {
                return Some((end, fuzz));
            }
        } else {
            let largest = (end - nearest).max(nearest - cursor);
            for distance in 0..=largest {
                if distance <= end - nearest && check(nearest + distance) {
                    return Some((nearest + distance, fuzz));
                }
                if distance != 0 && distance <= nearest - cursor && check(nearest - distance) {
                    return Some((nearest - distance, fuzz));
                }
            }
        }
    }
    None
}

fn equal(expected: &[u8], actual: &[u8], whitespace: bool) -> bool {
    if expected == actual {
        return true;
    }
    if !whitespace || expected.ends_with(b"\n") != actual.ends_with(b"\n") {
        return false;
    }
    fn words(line: &[u8]) -> impl Iterator<Item = &[u8]> {
        line.split(|byte| matches!(byte, b' ' | b'\t'))
            .filter(|word| !word.is_empty())
    }
    words(expected).eq(words(actual))
}

fn apply_ed(commands: &[Ed], data: &[u8]) -> io::Result<Vec<u8>> {
    let mut contents = lines(data);
    for command in commands {
        match command {
            Ed::Replace(range, replacement) if range.end <= contents.len() => {
                contents.splice(range.clone(), replacement.iter().copied());
            }
            Ed::Unescape(range) if range.end <= contents.len() => {
                for line in &mut contents[range.clone()] {
                    if let Some(body) = line.strip_prefix(b".") {
                        *line = body;
                    }
                }
            }
            _ => return Err(invalid("ed command addresses an absent line")),
        }
    }
    Ok(contents.concat())
}

fn save_reject(path: &Path, relative: &Path, hunks: &[&Hunk], reverse: bool) -> io::Result<()> {
    let mut data = Vec::new();
    writeln!(data, "--- {}", display(relative))?;
    writeln!(data, "+++ {}", display(relative))?;
    for hunk in hunks {
        let old = before(hunk, reverse);
        let new = after(hunk, reverse);
        writeln!(
            data,
            "@@ -{} +{} @@",
            hunk_range(old.start, old.len()),
            hunk_range(new.start, new.len())
        )?;
        for line in &hunk.lines {
            data.push(match orientation(line.kind, reverse) {
                Kind::Context => b' ',
                Kind::Delete => b'-',
                Kind::Insert => b'+',
            });
            write_content(&mut data, line.bytes)?;
        }
    }
    atomic_save(path, &data, None)
}

fn save_data(
    destination: &Path,
    target: &Path,
    data: &[u8],
    original: Option<&(Vec<u8>, Permissions)>,
    output: &mut dyn Write,
) -> io::Result<()> {
    if destination == Path::new("-") {
        output.write_all(data)
    } else {
        atomic_save(target, data, original.map(|(_, permissions)| permissions))
    }
}

fn atomic_save(path: &Path, data: &[u8], permissions: Option<&Permissions>) -> io::Result<()> {
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(directory)?;
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    temporary.write_all(data)?;
    if let Some(permissions) = permissions {
        temporary.as_file().set_permissions(permissions.clone())?;
    }
    temporary.persist(path).map_err(|failure| failure.error)?;
    Ok(())
}

fn display(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn quoted(path: &Path) -> String {
    let name = display(path);
    if name.contains(char::is_whitespace) {
        format!("'{}'", name.replace('\'', "'\\''"))
    } else {
        name
    }
}

fn append_suffix(path: &Path, suffix: &OsStr) -> PathBuf {
    let mut path = path.as_os_str().to_os_string();
    path.push(suffix);
    path.into()
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}
