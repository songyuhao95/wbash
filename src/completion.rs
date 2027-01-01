use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::shell_state::ShellState;

const DEFAULT: &str = "\0default";
const EMPTY: &str = "\0empty";
pub(crate) const DEFAULT_COMP_WORDBREAKS: &str = " \t\n\"'><=;|&(:";
const ACTIONS: &[(&str, char)] = &[
    ("alias", 'a'),
    ("builtin", 'b'),
    ("command", 'c'),
    ("directory", 'd'),
    ("export", 'e'),
    ("file", 'f'),
    ("group", 'g'),
    ("job", 'j'),
    ("keyword", 'k'),
    ("service", 's'),
    ("user", 'u'),
    ("variable", 'v'),
];
const NAMED_ACTIONS: &[&str] = &[
    "arrayvar",
    "binding",
    "disabled",
    "enabled",
    "function",
    "helptopic",
    "hostname",
    "running",
    "setopt",
    "shopt",
    "signal",
    "stopped",
];
const OPTIONS: &[&str] = &[
    "bashdefault",
    "default",
    "dirnames",
    "filenames",
    "noquote",
    "nosort",
    "nospace",
    "plusdirs",
];

pub(crate) fn lookup<'a>(
    specs: &'a BTreeMap<String, CompletionSpec>,
    command: Option<&str>,
) -> Option<&'a CompletionSpec> {
    match command {
        Some(command) => specs
            .get(command)
            .or_else(|| {
                command
                    .rsplit(['/', '\\'])
                    .next()
                    .and_then(|name| specs.get(name))
            })
            .or_else(|| specs.get(DEFAULT)),
        None => specs.get(EMPTY),
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub(crate) struct CompletionSpec {
    pub(crate) actions: BTreeSet<String>,
    pub(crate) options: BTreeSet<String>,
    pub(crate) glob: Option<String>,
    pub(crate) words: Option<String>,
    pub(crate) function: Option<String>,
    pub(crate) command: Option<String>,
    pub(crate) filter: Option<String>,
    pub(crate) prefix: Option<String>,
    pub(crate) suffix: Option<String>,
}

#[derive(Default)]
pub(crate) struct Parsed {
    pub(crate) spec: CompletionSpec,
    pub(crate) names: Vec<String>,
    pub(crate) print: bool,
    pub(crate) remove: bool,
    pub(crate) special: Option<&'static str>,
}

fn option_error(errors: &mut dyn Write, name: &str, message: &str) -> i32 {
    let _ = writeln!(errors, "{name}: {message}");
    let _ = writeln!(
        errors,
        "{name}: usage: {name} [-abcdefgjksuv] [-o option] [-A action] [-G glob] [-W words] [-F function] [-C command] [-X filter] [-P prefix] [-S suffix] [name ...]"
    );
    2
}

pub(crate) fn parse(
    name: &str,
    arguments: &[OsString],
    errors: &mut dyn Write,
) -> Result<Parsed, i32> {
    let mut parsed = Parsed::default();
    let mut index = 0;
    while let Some(argument) = arguments.get(index).and_then(|value| value.to_str()) {
        if argument == "--" {
            index += 1;
            break;
        }
        let Some(flags) = argument.strip_prefix('-').filter(|flags| !flags.is_empty()) else {
            break;
        };
        let mut flags = flags.chars();
        while let Some(flag) = flags.next() {
            if let Some((action, _)) = ACTIONS.iter().find(|(_, short)| *short == flag) {
                parsed.spec.actions.insert((*action).to_owned());
                continue;
            }
            match flag {
                'p' | 'r' | 'D' | 'E' if name == "complete" => match flag {
                    'p' => parsed.print = true,
                    'r' => parsed.remove = true,
                    'D' => parsed.special = Some(DEFAULT),
                    'E' if parsed.special != Some(DEFAULT) => parsed.special = Some(EMPTY),
                    _ => {}
                },
                'A' | 'o' | 'G' | 'W' | 'F' | 'C' | 'X' | 'P' | 'S' => {
                    let value = if flags.as_str().is_empty() {
                        index += 1;
                        arguments.get(index).and_then(|value| value.to_str())
                    } else {
                        Some(flags.as_str())
                    };
                    let Some(value) = value else {
                        return Err(option_error(
                            errors,
                            name,
                            &format!("-{flag}: option requires an argument"),
                        ));
                    };
                    match flag {
                        'A' if ACTIONS.iter().any(|(action, _)| *action == value)
                            || NAMED_ACTIONS.contains(&value) =>
                        {
                            parsed.spec.actions.insert(value.to_owned());
                        }
                        'A' => {
                            return Err(option_error(
                                errors,
                                name,
                                &format!("{value}: invalid action name"),
                            ));
                        }
                        'o' if OPTIONS.contains(&value) => {
                            parsed.spec.options.insert(value.to_owned());
                        }
                        'o' => {
                            return Err(option_error(
                                errors,
                                name,
                                &format!("{value}: invalid option name"),
                            ));
                        }
                        'G' => parsed.spec.glob = Some(value.to_owned()),
                        'W' => parsed.spec.words = Some(value.to_owned()),
                        'F' => parsed.spec.function = Some(value.to_owned()),
                        'C' => parsed.spec.command = Some(value.to_owned()),
                        'X' => parsed.spec.filter = Some(value.to_owned()),
                        'P' => parsed.spec.prefix = Some(value.to_owned()),
                        'S' => parsed.spec.suffix = Some(value.to_owned()),
                        _ => unreachable!(),
                    }
                    break;
                }
                _ => {
                    return Err(option_error(
                        errors,
                        name,
                        &format!("-{flag}: invalid option"),
                    ));
                }
            }
        }
        index += 1;
    }
    parsed.names = arguments[index..]
        .iter()
        .map(|value| value.to_string_lossy().into_owned())
        .collect();
    Ok(parsed)
}

impl CompletionSpec {
    fn render(&self, name: &str) -> String {
        let mut parts = vec!["complete".to_owned()];
        for option in OPTIONS {
            if self.options.contains(*option) {
                parts.extend(["-o".to_owned(), (*option).to_owned()]);
            }
        }
        for (action, short) in ACTIONS {
            if self.actions.contains(*action) {
                parts.push(format!("-{short}"));
            }
        }
        for action in NAMED_ACTIONS {
            if self.actions.contains(*action) {
                parts.extend(["-A".to_owned(), (*action).to_owned()]);
            }
        }
        for (flag, value) in [
            ("-G", &self.glob),
            ("-W", &self.words),
            ("-P", &self.prefix),
            ("-S", &self.suffix),
            ("-X", &self.filter),
            ("-C", &self.command),
        ] {
            if let Some(value) = value {
                parts.extend([flag.to_owned(), crate::shell::quote_reusable(value)]);
            }
        }
        if let Some(function) = &self.function {
            parts.extend(["-F".to_owned(), quote_name(function)]);
        }
        parts.push(match name {
            DEFAULT => "-D".to_owned(),
            EMPTY => "-E".to_owned(),
            _ => quote_name(name),
        });
        parts.join(" ")
    }
}

fn quote_name(name: &str) -> String {
    if !name.is_empty()
        && name
            .chars()
            .all(|character| character.is_alphanumeric() || "_./-".contains(character))
    {
        name.to_owned()
    } else {
        crate::shell::quote_reusable(name)
    }
}

pub(crate) fn complete(
    specs: &mut BTreeMap<String, CompletionSpec>,
    arguments: &[OsString],
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let parsed = match parse("complete", arguments, errors) {
        Ok(parsed) => parsed,
        Err(status) => return status,
    };
    let names = parsed
        .special
        .map_or_else(|| parsed.names.clone(), |special| vec![special.to_owned()]);
    if parsed.print || arguments.is_empty() {
        if names.is_empty() {
            for (name, spec) in specs.iter() {
                let _ = writeln!(output, "{}", spec.render(name));
            }
            return 0;
        }
        let mut status = 0;
        for name in names {
            if let Some(spec) = specs.get(&name) {
                let _ = writeln!(output, "{}", spec.render(&name));
            } else {
                let _ = writeln!(errors, "complete: {name}: no completion specification");
                status = 1;
            }
        }
        return status;
    }
    if parsed.remove {
        if names.is_empty() {
            specs.clear();
            return 0;
        }
        let mut status = 0;
        for name in names {
            if specs.remove(&name).is_none() {
                let _ = writeln!(errors, "complete: {name}: no completion specification");
                status = 1;
            }
        }
        return status;
    }
    if names.is_empty() {
        return option_error(errors, "complete", "missing completion name");
    }
    for name in names {
        specs.insert(name, parsed.spec.clone());
    }
    0
}

pub(crate) fn compopt(
    specs: &mut BTreeMap<String, CompletionSpec>,
    active: &mut Option<BTreeSet<String>>,
    arguments: &[OsString],
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let mut changes = Vec::new();
    let mut special = None;
    let mut index = 0;
    while let Some(argument) = arguments.get(index).and_then(|value| value.to_str()) {
        match argument {
            "--" => {
                index += 1;
                break;
            }
            "-D" => special = Some(DEFAULT),
            "-E" if special != Some(DEFAULT) => special = Some(EMPTY),
            "-E" => {}
            "-o" | "+o" => {
                index += 1;
                let Some(option) = arguments.get(index).and_then(|value| value.to_str()) else {
                    return option_error(errors, "compopt", "option requires an argument");
                };
                if !OPTIONS.contains(&option) {
                    return option_error(
                        errors,
                        "compopt",
                        &format!("{option}: invalid option name"),
                    );
                }
                changes.push((option.to_owned(), argument == "-o"));
            }
            _ if argument.starts_with('-') || argument.starts_with('+') => {
                return option_error(errors, "compopt", &format!("{argument}: invalid option"));
            }
            _ => break,
        }
        index += 1;
    }
    let names: Vec<_> = special.map_or_else(
        || {
            arguments[index..]
                .iter()
                .map(|value| value.to_string_lossy().into_owned())
                .collect()
        },
        |special| vec![special.to_owned()],
    );
    if names.is_empty() {
        let Some(options) = active.as_mut() else {
            let _ = writeln!(
                errors,
                "compopt: not currently executing completion function"
            );
            return 1;
        };
        if changes.is_empty() {
            write_options(output, options, "");
        } else {
            apply_options(options, &changes);
        }
        return 0;
    }
    let mut status = 0;
    for name in names {
        if let Some(spec) = specs.get_mut(&name) {
            if changes.is_empty() {
                let display_name = match name.as_str() {
                    DEFAULT => "-D",
                    EMPTY => "-E",
                    _ => &name,
                };
                write_options(output, &spec.options, display_name);
            } else {
                apply_options(&mut spec.options, &changes);
            }
        } else {
            let _ = writeln!(errors, "compopt: {name}: no completion specification");
            status = 1;
        }
    }
    status
}

fn write_options(output: &mut dyn Write, options: &BTreeSet<String>, name: &str) {
    let _ = write!(output, "compopt ");
    for option in options {
        let _ = write!(output, "-o {option} ");
    }
    let _ = writeln!(output, "{name}");
}

fn apply_options(options: &mut BTreeSet<String>, changes: &[(String, bool)]) {
    for (option, enabled) in changes {
        if *enabled {
            options.insert(option.clone());
        } else {
            options.remove(option);
        }
    }
}

pub(crate) fn file_matches(state: &ShellState, prefix: &str, directories: bool) -> Vec<String> {
    let split = prefix.rfind(['/', '\\']).map_or(0, |index| index + 1);
    let (directory, leaf) = prefix.split_at(split);
    let path = if directory.is_empty() {
        PathBuf::from(".")
    } else if let Some(rest) = directory.strip_prefix("~/") {
        let Some(home) = crate::shell::home_directory() else {
            return Vec::new();
        };
        PathBuf::from(home).join(rest)
    } else {
        crate::files::windows_path(Path::new(directory).as_os_str())
    };
    let Ok(entries) = std::fs::read_dir(path) else {
        return Vec::new();
    };
    let ignored_suffixes = state
        .variable("FIGNORE")
        .map(|value| {
            value
                .to_string_lossy()
                .split(':')
                .filter(|suffix| !suffix.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let mut accepted = Vec::new();
    let mut ignored = Vec::new();
    for entry in entries.flatten() {
        let filename = entry.file_name().to_string_lossy().into_owned();
        let is_directory = entry.path().is_dir();
        if filename.starts_with(leaf) && (!directories || is_directory) {
            let candidate = format!("{directory}{filename}");
            if !directories
                && !is_directory
                && ignored_suffixes
                    .iter()
                    .any(|suffix| filename.ends_with(suffix))
            {
                ignored.push(candidate);
            } else {
                accepted.push(candidate);
            }
        }
    }
    let mut matches = if !accepted.is_empty() || directories || state.shopt_enabled("force_fignore")
    {
        accepted
    } else {
        ignored
    };
    matches.sort();
    matches
}

pub(crate) fn generate(state: &ShellState, spec: &CompletionSpec, word: &str) -> Vec<String> {
    let mut matches = Vec::new();
    for action in &spec.actions {
        match action.as_str() {
            "file" | "directory" => {
                matches.extend(file_matches(state, word, action == "directory"))
            }
            _ => matches.extend(state.completion_action(action)),
        }
    }
    matches.retain(|candidate| candidate.starts_with(word));
    matches
}

pub(crate) fn finish(spec: &CompletionSpec, mut matches: Vec<String>, word: &str) -> Vec<String> {
    if let Some(filter) = &spec.filter {
        let (keep, pattern) = filter
            .strip_prefix('!')
            .map_or((false, filter.as_str()), |pattern| (true, pattern));
        let pattern = pattern.replace('&', word);
        matches.retain(|candidate| crate::glob::matches_pattern(&pattern, candidate) == keep);
    }
    let mut seen = BTreeSet::new();
    matches.retain(|candidate| seen.insert(candidate.clone()));
    for candidate in &mut matches {
        if let Some(prefix) = &spec.prefix {
            candidate.insert_str(0, prefix);
        }
        if let Some(suffix) = &spec.suffix {
            candidate.push_str(suffix);
        }
    }
    matches
}
