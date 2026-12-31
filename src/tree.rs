use crate::file_management::is_reparse_point;
use crate::files::windows_path;
use crate::search::NamePattern;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::vec::IntoIter;

#[derive(Default)]
struct Options {
    hidden: bool,
    only_directories: bool,
    directories_first: bool,
    full_path: bool,
    no_indent: bool,
    no_report: bool,
    reverse: bool,
    unicode: bool,
    literal: bool,
    quote: bool,
    show_size: bool,
    level: Option<usize>,
    include: Vec<NamePattern>,
    exclude: Vec<NamePattern>,
    roots: Vec<OsString>,
}

pub fn tree(
    args: &[OsString],
    _: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let options = match parse(args, output) {
        Ok(Some(options)) => options,
        Ok(None) => return 0,
        Err(error) => {
            let _ = writeln!(errors, "tree: {error}");
            return 1;
        }
    };
    let mut output = BufWriter::new(output);
    match render(&options, &mut output).and_then(|()| output.flush()) {
        Ok(()) => 0,
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => 0,
        Err(error) => {
            let _ = writeln!(errors, "tree: {error}");
            1
        }
    }
}

fn parse(args: &[OsString], output: &mut dyn Write) -> Result<Option<Options>, String> {
    let mut options = Options::default();
    let mut parse_options = true;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let Some(flag) = arg
            .to_str()
            .filter(|text| parse_options && text.starts_with('-') && *text != "-")
        else {
            options.roots.push(arg.clone());
            continue;
        };
        match flag {
            "--" => {
                parse_options = false;
                continue;
            }
            "--help" => {
                writeln!(
                    output,
                    "usage: tree [-adfinNQrs] [-L LEVEL] [-P PATTERN] [-I PATTERN] [DIR ...]"
                )
                .map_err(|error| error.to_string())?;
                return Ok(None);
            }
            "--dirsfirst" => {
                options.directories_first = true;
                continue;
            }
            "--noreport" => {
                options.no_report = true;
                continue;
            }
            _ => {}
        }
        if let Some(suffix) = flag.strip_prefix("--charset") {
            let value = if suffix.is_empty() {
                args.next().and_then(|argument| argument.to_str())
            } else {
                suffix.strip_prefix('=')
            };
            options.unicode = match value.map(str::to_ascii_lowercase).as_deref() {
                Some("utf-8" | "utf8") => true,
                Some("ascii" | "us-ascii") => false,
                _ => return Err("supported character sets are ASCII and UTF-8".into()),
            };
            continue;
        }
        let flags = &flag[1..];
        for (index, option) in flags.char_indices() {
            match option {
                'a' => options.hidden = true,
                'd' => options.only_directories = true,
                'f' => options.full_path = true,
                'i' => options.no_indent = true,
                'n' => {}
                'N' => options.literal = true,
                'Q' => options.quote = true,
                'r' => options.reverse = true,
                's' => options.show_size = true,
                'L' | 'P' | 'I' => {
                    let remainder = &flags[index + 1..];
                    let value = if remainder.is_empty() {
                        args.next().and_then(|arg| arg.to_str())
                    } else {
                        Some(remainder)
                    };
                    let value = value.ok_or_else(|| format!("missing argument to -{option}"))?;
                    match option {
                        'L' => {
                            options.level = Some(
                                value
                                    .parse::<usize>()
                                    .ok()
                                    .filter(|level| *level > 0)
                                    .ok_or_else(|| {
                                        "Invalid level, must be greater than 0.".to_string()
                                    })?,
                            );
                        }
                        'P' => options.include = value.split('|').map(NamePattern::new).collect(),
                        'I' => options.exclude = value.split('|').map(NamePattern::new).collect(),
                        _ => unreachable!(),
                    }
                    break;
                }
                _ => return Err(format!("Invalid argument -{option}.")),
            }
        }
    }
    if options.roots.is_empty() {
        options.roots.push(".".into());
    }
    Ok(Some(options))
}

struct Entry {
    path: PathBuf,
    name: OsString,
    metadata: fs::Metadata,
    directory: bool,
    linked: bool,
}

fn entries(path: &Path, options: &Options) -> io::Result<IntoIter<Entry>> {
    let mut entries = Vec::new();
    for item in fs::read_dir(path)? {
        let item = item?;
        let name = item.file_name();
        let display = name.to_string_lossy();
        if (!options.hidden && display.starts_with('.'))
            || options
                .exclude
                .iter()
                .any(|pattern| pattern.matches(&display))
        {
            continue;
        }
        let path = item.path();
        let metadata = path.symlink_metadata()?;
        let linked = is_reparse_point(&metadata);
        let directory =
            metadata.is_dir() || linked && path.metadata().is_ok_and(|target| target.is_dir());
        if !directory
            && (options.only_directories
                || (!options.include.is_empty()
                    && !options
                        .include
                        .iter()
                        .any(|pattern| pattern.matches(&display))))
        {
            continue;
        }
        entries.push(Entry {
            path,
            name,
            metadata,
            directory,
            linked,
        });
    }
    entries.sort_unstable_by(|first, second| {
        let group = if options.directories_first {
            second.directory.cmp(&first.directory)
        } else {
            std::cmp::Ordering::Equal
        };
        group.then_with(|| {
            let order = first
                .name
                .to_string_lossy()
                .as_bytes()
                .cmp(second.name.to_string_lossy().as_bytes());
            if options.reverse {
                order.reverse()
            } else {
                order
            }
        })
    });
    Ok(entries.into_iter())
}

struct Level {
    children: IntoIter<Entry>,
    last: bool,
}

fn render(options: &Options, output: &mut dyn Write) -> io::Result<()> {
    let mut directories = 0;
    let mut files = 0;
    for name in &options.roots {
        let root = windows_path(name);
        write_name(output, &slash_path(name), options)?;
        let Ok(children) = entries(&root, options) else {
            writeln!(output, " [error opening dir]")?;
            continue;
        };
        writeln!(output)?;
        let mut stack = vec![Level {
            children,
            last: true,
        }];
        let display_root = slash_path(name);
        while let Some(level) = stack.last_mut() {
            let Some(entry) = level.children.next() else {
                stack.pop();
                continue;
            };
            let last = level.children.len() == 0;
            if entry.directory {
                directories += 1
            } else {
                files += 1
            };
            if !options.no_indent {
                for parent in stack.iter().skip(1) {
                    output.write_all(match (parent.last, options.unicode) {
                        (true, _) => b"    ",
                        (false, true) => "│\u{a0}\u{a0} ".as_bytes(),
                        (false, false) => b"|   ",
                    })?;
                }
                output.write_all(match (last, options.unicode) {
                    (true, true) => "└── ".as_bytes(),
                    (false, true) => "├── ".as_bytes(),
                    (true, false) => b"`-- ",
                    (false, false) => b"|-- ",
                })?;
            }
            if options.show_size {
                write!(output, "[{:>11}]  ", entry.metadata.len())?;
            }
            if options.full_path {
                let relative = entry.path.strip_prefix(&root).unwrap_or(&entry.path);
                let separator = if display_root.ends_with('/') { "" } else { "/" };
                write_name(
                    output,
                    &format!(
                        "{display_root}{separator}{}",
                        slash_path(relative.as_os_str())
                    ),
                    options,
                )?;
            } else {
                write_name(output, &entry.name.to_string_lossy(), options)?;
            }
            let children = if entry.linked {
                if let Ok(target) = fs::read_link(&entry.path) {
                    output.write_all(b" -> ")?;
                    write_name(output, &slash_path(target.as_os_str()), options)?;
                }
                None
            } else if entry.directory && options.level.is_none_or(|max| stack.len() < max) {
                match entries(&entry.path, options) {
                    Ok(children) => Some(children),
                    Err(_) => {
                        output.write_all(b" [error opening dir]")?;
                        None
                    }
                }
            } else {
                None
            };
            writeln!(output)?;
            if let Some(children) = children {
                stack.push(Level { children, last });
            }
        }
    }
    if !options.no_report {
        let word = if directories == 1 {
            "directory"
        } else {
            "directories"
        };
        write!(output, "\n{directories} {word}")?;
        if !options.only_directories {
            let word = if files == 1 { "file" } else { "files" };
            write!(output, ", {files} {word}")?;
        }
        writeln!(output)?;
    }
    Ok(())
}

fn slash_path(path: &OsStr) -> String {
    let path = path.to_string_lossy();
    if cfg!(windows) {
        path.replace('\\', "/")
    } else {
        path.into_owned()
    }
}

fn write_name(output: &mut dyn Write, name: &str, options: &Options) -> io::Result<()> {
    if options.quote {
        output.write_all(b"\"")?;
    }
    if options.literal {
        output.write_all(name.as_bytes())?;
    } else {
        for byte in name.bytes() {
            match byte {
                b'"' | b'\\' if options.quote => output.write_all(&[b'\\', byte])?,
                32..=126 => output.write_all(&[byte])?,
                _ => write!(output, "\\{byte:03o}")?,
            }
        }
    }
    if options.quote {
        output.write_all(b"\"")?;
    }
    Ok(())
}
