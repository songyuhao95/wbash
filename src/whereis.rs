use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use crate::files::{display_path, windows_path};

const HELP: &str = "Usage: whereis [options] [-BMS DIRECTORY... -f] NAME...\n\
    -b, -m, -s  search for binaries, manuals, or sources\n\
    -B, -M, -S  set the respective search directories\n\
    -f          end the search directory list\n\
    -u          show names with multiple matches\n\
    -l          list search directories";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Binary = 1,
    Manual = 2,
    Source = 4,
}

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Self::Binary => "bin",
            Self::Manual => "man",
            Self::Source => "src",
        }
    }
}

#[derive(Default)]
struct Search {
    directories: Vec<(Kind, PathBuf)>,
    selection: u8,
    searched: bool,
    unusual: bool,
}

impl Search {
    fn defaults() -> Self {
        let mut search = Self::default();
        for (kind, variable) in [
            (Kind::Binary, "PATH"),
            (Kind::Manual, "MANPATH"),
            (Kind::Source, "WBASH_SOURCE_PATH"),
        ] {
            if let Some(value) = env::var_os(variable) {
                for directory in env::split_paths(&value) {
                    search.add(kind, &directory);
                }
            }
        }
        search
    }

    fn add(&mut self, kind: Kind, directory: &Path) {
        if fs::read_dir(directory).is_err() {
            return;
        }
        let Ok(directory) = fs::canonicalize(directory) else {
            return;
        };
        let directory = display_path(&directory);
        if !self.directories.contains(&(kind, directory.clone())) {
            self.directories.push((kind, directory));
        }
    }

    fn select(&mut self, kind: Kind) {
        if self.searched {
            self.selection = 0;
            self.searched = false;
        }
        self.selection |= kind as u8;
    }

    fn lookup(&mut self, operand: &str, output: &mut dyn Write) -> io::Result<()> {
        self.searched = true;
        let name = operand.rsplit(['/', '\\']).next().unwrap_or(operand);
        let name = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
        let mut results = Vec::new();
        for (kind, path) in &self.directories {
            if self.selection != 0 && self.selection & (*kind as u8) == 0 {
                continue;
            }
            if let Ok(entries) = fs::read_dir(path) {
                let mut paths: Vec<_> = entries
                    .filter_map(Result::ok)
                    .filter(|entry| filename_matches(name, &entry.file_name().to_string_lossy()))
                    .map(|entry| entry.path())
                    .collect();
                paths.sort_unstable();
                results.extend(paths);
            }
        }
        if !self.unusual || results.len() > 1 {
            write!(output, "{name}:")?;
            for path in results {
                write!(output, " {}", path.display())?;
            }
            writeln!(output)?;
        }
        Ok(())
    }
}

pub fn whereis(
    arguments: &[OsString],
    _: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    match run(arguments, output) {
        Ok(()) => 0,
        Err(message) => {
            let _ = writeln!(errors, "whereis: {message}");
            1
        }
    }
}

fn run(arguments: &[OsString], output: &mut dyn Write) -> Result<(), String> {
    if arguments.is_empty() {
        return Err("not enough arguments".into());
    }
    let mut search = Search::defaults();
    let mut missing_terminator = false;
    let mut arguments = arguments.iter().peekable();
    while let Some(argument) = arguments.next() {
        let text = argument.to_string_lossy();
        let Some(flags) = text.strip_prefix('-') else {
            search
                .lookup(&text, output)
                .map_err(|error| error.to_string())?;
            continue;
        };
        let mut flags = match flags {
            "-help" => "h",
            "-version" => "V",
            flags => flags,
        }
        .chars();
        while let Some(flag) = flags.next() {
            match flag {
                'h' => return writeln!(output, "{HELP}").map_err(|error| error.to_string()),
                'V' => {
                    return writeln!(output, "whereis (wbash)").map_err(|error| error.to_string());
                }
                'f' => missing_terminator = false,
                'u' => {
                    search.unusual = true;
                    missing_terminator = false;
                }
                'b' | 'm' | 's' => {
                    search.select(kind(flag));
                    missing_terminator = false;
                }
                'B' | 'M' | 'S' if flags.as_str().is_empty() => {
                    let kind = kind(flag);
                    search.directories.retain(|&(class, _)| class != kind);
                    while let Some(path) =
                        arguments.next_if(|path| !path.as_encoded_bytes().starts_with(b"-"))
                    {
                        search.add(kind, &windows_path(path));
                    }
                    missing_terminator = true;
                }
                'l' => {
                    for (kind, path) in &search.directories {
                        writeln!(output, "{}: {}", kind.label(), path.display())
                            .map_err(|error| error.to_string())?;
                    }
                }
                _ => return Err("bad usage".into()),
            }
        }
    }
    if missing_terminator {
        return Err("option -f is missing".into());
    }
    Ok(())
}

fn kind(flag: char) -> Kind {
    match flag.to_ascii_lowercase() {
        'b' => Kind::Binary,
        'm' => Kind::Manual,
        _ => Kind::Source,
    }
}

fn filename_matches(name: &str, mut candidate: &str) -> bool {
    loop {
        if candidate_matches(name, candidate) {
            return true;
        }
        let Some(rest) = candidate.strip_prefix("s.") else {
            return false;
        };
        candidate = rest;
    }
}

fn candidate_matches(name: &str, candidate: &str) -> bool {
    let Some(prefix) = candidate.get(..name.len()) else {
        return false;
    };
    if !(prefix == name || cfg!(windows) && prefix.eq_ignore_ascii_case(name)) {
        return false;
    }
    let suffix = &candidate[name.len()..];
    if suffix.is_empty() {
        return true;
    }
    let suffix = suffix.trim_start_matches(|ch: char| ch.is_ascii_digit());
    let extension = [".Z", ".gz", ".xz", ".bz2"]
        .iter()
        .find_map(|compression| suffix.strip_suffix(compression))
        .filter(|uncompressed| !uncompressed.is_empty())
        .unwrap_or(suffix);
    let Some(extension) = extension.strip_prefix('.') else {
        return false;
    };
    extension
        .split_once('.')
        .is_none_or(|(_, rest)| rest == "C")
}
