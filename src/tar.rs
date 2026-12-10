use crate::files::windows_path;
use flate2::{Compression, write::GzEncoder};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Create,
    List,
    Extract,
}

struct Options {
    mode: Mode,
    archive: OsString,
    directory: PathBuf,
    gzip: bool,
    literal_names: bool,
    members: Vec<PathBuf>,
}

pub fn tar(
    arguments: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let result = match parse(arguments, output) {
        Ok(Some(options)) if options.mode == Mode::Create => create(options, output, errors),
        Ok(Some(options)) if options.archive == "-" => read_archive(options, input, output),
        Ok(Some(options)) => File::open(windows_path(&options.archive))
            .and_then(|file| read_archive(options, BufReader::new(file), output)),
        Ok(None) => return 0,
        Err(error) => Err(error),
    };
    match result {
        Ok(()) => 0,
        Err(error) => {
            let _ = writeln!(errors, "tar: {error}");
            2
        }
    }
}

fn parse(arguments: &[OsString], output: &mut dyn Write) -> io::Result<Option<Options>> {
    let mut mode = None;
    let mut archive = OsString::from("-");
    let mut directory = None;
    let mut gzip = false;
    let mut auto_compress = false;
    let mut literal_names = false;
    let mut members = Vec::new();
    let mut parse_options = true;
    let mut arguments = arguments.iter().enumerate();
    while let Some((index, argument)) = arguments.next() {
        let text = argument.to_string_lossy();
        if parse_options && text == "--" {
            parse_options = false;
            continue;
        }
        let legacy = index == 0 && !text.starts_with('-');
        if !parse_options || (!legacy && (!text.starts_with('-') || text == "-")) {
            members.push(windows_path(argument));
            continue;
        }
        if text == "--help" {
            writeln!(
                output,
                "Usage: tar -c|-t|-x [-z] [-f ARCHIVE] [-C DIR] [FILE]..."
            )?;
            return Ok(None);
        }
        let (flags, attached) = if text.starts_with("--") {
            let (flag, value) = text
                .split_once('=')
                .map_or((text.as_ref(), None), |(flag, value)| (flag, Some(value)));
            if flag == "--quoting-style" {
                literal_names = match value
                    .or_else(|| arguments.next().and_then(|(_, value)| value.to_str()))
                {
                    Some("literal") => true,
                    Some("escape") => false,
                    _ => return Err(invalid("quoting style must be 'literal' or 'escape'")),
                };
                continue;
            }
            let mapped = match flag {
                "--create" => "c",
                "--list" => "t",
                "--extract" | "--get" => "x",
                "--gzip" | "--gunzip" => "z",
                "--auto-compress" => "a",
                "--file" => "f",
                "--directory" => "C",
                _ => return Err(invalid(format!("unrecognized option '{flag}'"))),
            };
            if value.is_some() && !matches!(mapped, "f" | "C") {
                return Err(invalid(format!(
                    "option '{flag}' does not take an argument"
                )));
            }
            (mapped, value.map(OsStr::new))
        } else if legacy {
            (text.as_ref(), None)
        } else {
            (&text[1..], None)
        };
        for (offset, flag) in flags.char_indices() {
            let selected = match flag {
                'c' => Some(Mode::Create),
                't' => Some(Mode::List),
                'x' => Some(Mode::Extract),
                'z' => {
                    gzip = true;
                    None
                }
                'a' => {
                    auto_compress = true;
                    None
                }
                'f' | 'C' => {
                    let rest = &flags[offset + 1..];
                    let value = attached
                        .or_else(|| (!legacy && !rest.is_empty()).then_some(OsStr::new(rest)))
                        .or_else(|| arguments.next().map(|(_, value)| value.as_os_str()))
                        .ok_or_else(|| invalid(format!("option '{flag}' requires an argument")))?;
                    if flag == 'f' {
                        archive = value.to_owned();
                    } else if !members.is_empty() || directory.is_some() {
                        return Err(invalid("use a single -C before member names"));
                    } else {
                        directory = Some(windows_path(value));
                    }
                    if !legacy {
                        break;
                    }
                    None
                }
                _ => return Err(invalid(format!("invalid option -- '{flag}'"))),
            };
            if let Some(selected) = selected {
                if mode.is_some_and(|previous| previous != selected) {
                    return Err(invalid("specify only one of -c, -t, and -x"));
                }
                mode = Some(selected);
            }
        }
    }
    let mode = mode.ok_or_else(|| invalid("specify one of -c, -t, and -x"))?;
    if mode == Mode::Create && members.is_empty() {
        return Err(invalid("Cowardly refusing to create an empty archive"));
    }
    if auto_compress && mode == Mode::Create {
        let name = archive.to_string_lossy();
        gzip |= name.ends_with(".gz") || name.ends_with(".tgz");
        if !gzip && !name.ends_with(".tar") {
            return Err(invalid("unsupported archive suffix for -a"));
        }
    }
    Ok(Some(Options {
        mode,
        archive,
        directory: directory.unwrap_or_else(|| PathBuf::from(".")),
        gzip,
        literal_names,
        members,
    }))
}

struct ArchiveFiles<'a> {
    target: PathBuf,
    temporary: PathBuf,
    target_exists: bool,
    errors: &'a mut dyn Write,
}

fn create(options: Options, output: &mut dyn Write, errors: &mut dyn Write) -> io::Result<()> {
    let root = options.directory.canonicalize()?;
    if options.archive == "-" {
        return write_archive(&options, &root, None, output);
    }
    let target = windows_path(&options.archive);
    let name = target
        .file_name()
        .ok_or_else(|| invalid("missing archive file name"))?;
    let directory = target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let directory = directory.canonicalize()?;
    let target = directory.join(name);
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    let excluded = ArchiveFiles {
        target: target.clone(),
        temporary: temporary.path().canonicalize()?,
        target_exists: target.symlink_metadata().is_ok(),
        errors,
    };
    write_archive(&options, &root, Some(excluded), temporary.as_file_mut())?;
    temporary.as_file_mut().flush()?;
    temporary.persist(target).map_err(|error| error.error)?;
    Ok(())
}

fn write_archive(
    options: &Options,
    root: &Path,
    excluded: Option<ArchiveFiles<'_>>,
    output: &mut dyn Write,
) -> io::Result<()> {
    if options.gzip {
        let mut encoder = GzEncoder::new(output, Compression::default());
        append_members(&options.members, root, excluded, &mut encoder)?;
        encoder.finish()?;
    } else {
        append_members(&options.members, root, excluded, output)?;
    }
    Ok(())
}

fn append_members(
    members: &[PathBuf],
    root: &Path,
    mut excluded: Option<ArchiveFiles<'_>>,
    output: &mut dyn Write,
) -> io::Result<()> {
    let mut archive = ::tar::Builder::new(output);
    archive.follow_symlinks(false);
    for member in members {
        let name = safe_member(member)?;
        let name = if name.as_os_str().is_empty() {
            Path::new(".")
        } else {
            &name
        };
        let source = if name == Path::new(".") {
            root.to_path_buf()
        } else {
            root.join(name)
        };
        append_path(&mut archive, &source, name, &mut excluded)?;
    }
    archive.finish()
}

fn append_path(
    archive: &mut ::tar::Builder<&mut dyn Write>,
    source: &Path,
    name: &Path,
    excluded: &mut Option<ArchiveFiles<'_>>,
) -> io::Result<()> {
    if let Some(excluded) = excluded {
        let skipped = if source == excluded.target {
            Some(name.to_path_buf())
        } else if source == excluded.temporary {
            if excluded.target_exists {
                return Ok(());
            }
            let target_name = excluded.target.file_name().unwrap();
            Some(name.with_file_name(target_name))
        } else {
            None
        };
        if let Some(skipped) = skipped {
            writeln!(
                excluded.errors,
                "tar: {}: file is the archive; not dumped",
                archive_name(&skipped)
            )?;
            return Ok(());
        }
    }
    let metadata = source.symlink_metadata()?;
    let display_name = archive_name(name);
    let append_as = if display_name.starts_with("./") {
        let mut data = display_name.into_bytes();
        if metadata.is_dir() {
            data.push(b'/');
        }
        data.push(0);
        let mut header = ::tar::Header::new_gnu();
        let long_link = b"././@LongLink";
        header.as_old_mut().name[..long_link.len()].copy_from_slice(long_link);
        header.set_entry_type(::tar::EntryType::GNULongName);
        header.set_size(data.len() as u64);
        header.set_cksum();
        archive.append(&header, data.as_slice())?;
        Path::new("wbash-member")
    } else {
        name
    };
    if metadata.is_dir() {
        archive.append_dir(append_as.join(""), source)?;
        let mut entries = fs::read_dir(source)?.collect::<io::Result<Vec<_>>>()?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            append_path(
                archive,
                &entry.path(),
                &name.join(entry.file_name()),
                excluded,
            )?;
        }
    } else {
        archive.append_path_with_name(source, append_as)?;
    }
    Ok(())
}

fn read_archive(options: Options, input: impl Read, output: &mut dyn Write) -> io::Result<()> {
    let mut archive = ::tar::Archive::new(crate::compression::decoder(input, !options.gzip)?);
    let selected = options
        .members
        .iter()
        .map(|member| safe_member(member))
        .collect::<io::Result<Vec<_>>>()?;
    let mut found = vec![false; selected.len()];
    let directory = if options.mode == Mode::Extract {
        Some(options.directory.canonicalize()?)
    } else {
        None
    };
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?;
        let name = if directory.is_some() {
            safe_member(&path)?
        } else {
            path.components().collect()
        };
        let mut matches = selected.is_empty();
        for ((requested, found), original) in selected.iter().zip(&mut found).zip(&options.members)
        {
            if name.starts_with(requested) || path.as_ref() == original {
                *found = true;
                matches = true;
            }
        }
        if matches {
            if let Some(directory) = &directory {
                let kind = entry.header().entry_type();
                if kind.is_symlink() || kind.is_hard_link() {
                    let target = entry
                        .link_name()?
                        .ok_or_else(|| invalid("link target missing"))?;
                    safe_member(&target)?;
                } else if !(kind.is_file() || kind.is_dir() || kind.is_gnu_sparse()) {
                    return Err(invalid(format!(
                        "unsupported archive member type: {}",
                        path.display()
                    )));
                }
                if !entry.unpack_in(directory)? {
                    return Err(invalid(format!(
                        "cannot extract unsafe member: {}",
                        name.display()
                    )));
                }
            } else {
                print_name(&entry.path_bytes(), options.literal_names, output)?;
                output.write_all(b"\n")?;
            }
        }
    }
    io::copy(&mut archive.into_inner(), &mut io::sink())?;
    if let Some(index) = found.iter().position(|found| !found) {
        return Err(invalid(format!(
            "{}: Not found in archive",
            options.members[index].display()
        )));
    }
    Ok(())
}

pub(crate) fn archive_name(path: &Path) -> String {
    let name = path.to_string_lossy();
    if cfg!(windows) {
        name.replace('\\', "/")
    } else {
        name.into_owned()
    }
}

fn print_name(bytes: &[u8], literal: bool, output: &mut dyn Write) -> io::Result<()> {
    if literal {
        return output.write_all(bytes);
    }
    for &byte in bytes {
        let escape = match byte {
            b'\\' => br"\\",
            b'\n' => br"\n",
            b'\t' => br"\t",
            b'\r' => br"\r",
            7 => br"\a",
            8 => br"\b",
            11 => br"\v",
            12 => br"\f",
            b' '..=b'~' => {
                output.write_all(&[byte])?;
                continue;
            }
            _ => {
                write!(output, "\\{byte:03o}")?;
                continue;
            }
        };
        output.write_all(escape)?;
    }
    Ok(())
}

pub(crate) fn safe_member(path: &Path) -> io::Result<PathBuf> {
    let mut relative = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::Normal(name) if !cfg!(windows) || ordinary_windows_name(name) => {
                relative.push(name)
            }
            _ => return Err(invalid(format!("unsafe archive path: {}", path.display()))),
        }
    }
    Ok(relative)
}

fn ordinary_windows_name(name: &OsStr) -> bool {
    let name = name.to_string_lossy();
    if name.ends_with([' ', '.']) || name.contains([':', '<', '>', '"', '|', '?', '*']) {
        return false;
    }
    let device = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    !matches!(
        device.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) && !["COM", "LPT"].iter().any(|prefix| {
        device.strip_prefix(prefix).is_some_and(|number| {
            matches!(
                number,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    })
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}
