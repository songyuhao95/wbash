use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::{Read, Write};

use fancy_regex::RegexBuilder;

use crate::ps;
use crate::shell_state::signal_spec;

struct Options {
    full: bool,
    exact: bool,
    insensitive: bool,
    inverse: bool,
    newest: bool,
    oldest: bool,
    count: bool,
    list_name: bool,
    list_full: bool,
    echo: bool,
    ignore_ancestors: bool,
    parents: Option<BTreeSet<u32>>,
    sessions: Option<BTreeSet<u32>>,
    delimiter: String,
    signal: i32,
    pattern: Option<String>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            full: false,
            exact: false,
            insensitive: false,
            inverse: false,
            newest: false,
            oldest: false,
            count: false,
            list_name: false,
            list_full: false,
            echo: false,
            ignore_ancestors: false,
            parents: None,
            sessions: None,
            delimiter: "\n".into(),
            signal: 15,
            pattern: None,
        }
    }
}

pub fn pgrep(
    arguments: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    run("pgrep", arguments, input, output, errors)
}

pub fn pkill(
    arguments: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    run("pkill", arguments, input, output, errors)
}

fn run(
    name: &str,
    arguments: &[OsString],
    _input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let killing = name == "pkill";
    if arguments
        .first()
        .is_some_and(|argument| argument == "--help")
    {
        let help = format!(
            "{name} - {} Windows processes by name or command line\n\nUsage: {name} [OPTION]... [PATTERN]\n\n  -f, --full             match the full command line\n  -x, --exact            match the entire name or command line\n  -i, --ignore-case      ignore case\n  -v, --inverse          select processes that do not match\n  -n, --newest           select the newest match\n  -o, --oldest           select the oldest match\n  -P, --parent LIST      select parent process IDs\n  -s, --session LIST     select Windows session IDs\n  -c, --count            print the number of matches\n  -A, --ignore-ancestors exclude ancestor processes\n{}      --help             display this help\n\nLists contain comma-separated IDs. Protected processes may hide their command line.\n\nExamples\n  {name} -x notepad.exe\n  {name} -P 1234 -f example\n",
            if killing { "signal" } else { "find" },
            if killing {
                "  -e, --echo             print each signaled process\n  -SIGNAL, --signal SIG  use TERM, KILL or 0\n"
            } else {
                "  -l, --list-name        print process names with IDs\n  -a, --list-full        print command lines with IDs\n  -d, --delimiter TEXT   separate IDs with TEXT\n"
            }
        );
        return if output.write_all(help.as_bytes()).is_ok() {
            0
        } else {
            1
        };
    }
    let options = match parse(arguments, killing) {
        Ok(options) => options,
        Err(error) => {
            let _ = writeln!(errors, "{name}: {error}");
            return 2;
        }
    };
    let pattern = options.pattern.as_deref().unwrap_or("");
    let pattern = if options.exact {
        format!("\\A(?:{pattern})\\z")
    } else {
        pattern.to_owned()
    };
    let mut builder = RegexBuilder::new(&pattern);
    builder.case_insensitive(options.insensitive);
    let expression = match builder.build() {
        Ok(expression) => expression,
        Err(error) => {
            let _ = writeln!(errors, "{name}: {error}");
            return 2;
        }
    };
    let processes = match ps::snapshot() {
        Ok(processes) => processes,
        Err(error) => {
            let _ = writeln!(errors, "{name}: {error}");
            return 1;
        }
    };
    let mut excluded = BTreeSet::from([std::process::id()]);
    if options.ignore_ancestors {
        let mut current = std::process::id();
        while let Some(process) = processes.iter().find(|process| process.pid == current) {
            if process.ppid == 0 || !excluded.insert(process.ppid) {
                break;
            }
            current = process.ppid;
        }
    }
    let mut matches = Vec::new();
    for process in processes {
        if excluded.contains(&process.pid)
            || options
                .parents
                .as_ref()
                .is_some_and(|parents| !parents.contains(&process.ppid))
            || options
                .sessions
                .as_ref()
                .is_some_and(|sessions| !sessions.contains(&process.session))
        {
            continue;
        }
        let command = if options.full {
            ps::command_line(process.pid)
        } else {
            None
        };
        let subject = if options.full {
            let Some(command) = command.as_deref() else {
                continue;
            };
            command
        } else {
            &process.comm
        };
        let matched = match expression.is_match(subject) {
            Ok(matched) => matched,
            Err(error) => {
                let _ = writeln!(errors, "{name}: {error}");
                return 2;
            }
        };
        if matched != options.inverse {
            matches.push((process, command));
        }
    }
    matches.sort_by_key(|(process, _)| process.pid);
    if options.newest || options.oldest {
        matches.retain(|(process, _)| process.created != 0);
        matches.sort_by_key(|(process, _)| (process.created, process.pid));
        if options.newest {
            matches.reverse();
        }
        matches.truncate(1);
    }
    if killing {
        let mut signaled = 0;
        for (process, _) in &matches {
            match ps::signal_process(process, options.signal as u32) {
                Ok(()) => {
                    signaled += 1;
                    if options.echo {
                        let _ = writeln!(output, "{} signaled (pid {})", process.comm, process.pid);
                    }
                }
                Err(error) => {
                    let _ = writeln!(errors, "{name}: {}: {error}", process.pid);
                }
            }
        }
        if options.count {
            let _ = writeln!(output, "{signaled}");
        }
        return if signaled == 0 { 1 } else { 0 };
    }
    if options.count {
        let _ = writeln!(output, "{}", matches.len());
    } else {
        let lines: Vec<_> = matches
            .iter()
            .map(|(process, command)| {
                if options.list_full {
                    let command = command
                        .clone()
                        .or_else(|| ps::command_line(process.pid))
                        .unwrap_or_else(|| process.comm.clone());
                    format!("{} {command}", process.pid)
                } else if options.list_name {
                    format!("{} {}", process.pid, process.comm)
                } else {
                    process.pid.to_string()
                }
            })
            .collect();
        if !lines.is_empty() {
            let _ = writeln!(output, "{}", lines.join(&options.delimiter));
        }
    }
    if matches.is_empty() { 1 } else { 0 }
}

fn parse(arguments: &[OsString], killing: bool) -> Result<Options, String> {
    let mut options = Options::default();
    let mut index = 0;
    let mut operands = false;
    while index < arguments.len() {
        let argument = arguments[index]
            .to_str()
            .ok_or("invalid argument encoding")?;
        if !operands && argument == "--" {
            operands = true;
        } else if !operands && argument.starts_with('-') && argument != "-" {
            if killing && let Some(signal) = argument.strip_prefix('-').and_then(signal_spec) {
                set_signal(&mut options, signal)?;
            } else if argument.starts_with("--") {
                let (flag, attached) = argument
                    .split_once('=')
                    .map_or((argument, None), |(flag, value)| (flag, Some(value)));
                match flag {
                    "--parent" | "--session" | "--delimiter" | "--signal" => {
                        let value = if let Some(value) = attached {
                            value
                        } else {
                            index += 1;
                            arguments
                                .get(index)
                                .and_then(|value| value.to_str())
                                .ok_or_else(|| format!("{flag} requires an argument"))?
                        };
                        match flag {
                            "--parent" => options.parents = Some(parse_ids(value)?),
                            "--session" => options.sessions = Some(parse_ids(value)?),
                            "--delimiter" if !killing => options.delimiter = value.into(),
                            "--signal" if killing => set_signal(
                                &mut options,
                                signal_spec(value).ok_or("invalid signal")?,
                            )?,
                            _ => return Err(format!("unsupported option {flag}")),
                        }
                    }
                    _ if attached.is_some() => {
                        return Err(format!("unexpected argument for {flag}"));
                    }
                    "--full" => options.full = true,
                    "--exact" => options.exact = true,
                    "--ignore-case" => options.insensitive = true,
                    "--inverse" => options.inverse = true,
                    "--newest" => options.newest = true,
                    "--oldest" => options.oldest = true,
                    "--count" => options.count = true,
                    "--ignore-ancestors" => options.ignore_ancestors = true,
                    "--list-name" if !killing => options.list_name = true,
                    "--list-full" if !killing => options.list_full = true,
                    "--echo" if killing => options.echo = true,
                    _ => return Err(format!("unknown option {flag}")),
                }
            } else {
                for (position, flag) in argument[1..].char_indices() {
                    match flag {
                        'f' => options.full = true,
                        'x' => options.exact = true,
                        'i' => options.insensitive = true,
                        'v' => options.inverse = true,
                        'n' => options.newest = true,
                        'o' => options.oldest = true,
                        'c' => options.count = true,
                        'A' => options.ignore_ancestors = true,
                        'l' if !killing => options.list_name = true,
                        'a' if !killing => options.list_full = true,
                        'e' if killing => options.echo = true,
                        'P' | 's' | 'd' => {
                            let attached = &argument[1 + position + flag.len_utf8()..];
                            let value = if attached.is_empty() {
                                index += 1;
                                arguments
                                    .get(index)
                                    .and_then(|value| value.to_str())
                                    .ok_or_else(|| format!("-{flag} requires an argument"))?
                            } else {
                                attached
                            };
                            match flag {
                                'P' => options.parents = Some(parse_ids(value)?),
                                's' => options.sessions = Some(parse_ids(value)?),
                                'd' if !killing => options.delimiter = value.into(),
                                _ => return Err(format!("unsupported option -{flag}")),
                            }
                            break;
                        }
                        _ => return Err(format!("unknown option -{flag}")),
                    }
                }
            }
        } else {
            operands = true;
            if options.pattern.replace(argument.into()).is_some() {
                return Err("only one pattern is allowed".into());
            }
        }
        index += 1;
    }
    if options.newest && options.oldest {
        return Err("-n and -o cannot be combined".into());
    }
    if options.pattern.is_none() && options.parents.is_none() && options.sessions.is_none() {
        return Err("a pattern or filter is required".into());
    }
    Ok(options)
}

fn parse_ids(value: &str) -> Result<BTreeSet<u32>, String> {
    value
        .split(',')
        .map(|id| id.parse().map_err(|_| format!("invalid ID '{id}'")))
        .collect()
}

fn set_signal(options: &mut Options, signal: i32) -> Result<(), String> {
    if !matches!(signal, 0 | 9 | 15) {
        return Err("Windows process signaling supports only 0, KILL and TERM here".into());
    }
    options.signal = signal;
    Ok(())
}
