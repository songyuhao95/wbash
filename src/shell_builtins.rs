use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io::{self, IsTerminal, Read, Write};
use std::path::{Component, PathBuf};

use crate::files::windows_path;
use crate::printf::{EscapeMode, write_escape};
use crate::shell_state::ShellState;
use crate::shell_text;

fn write_builtin_message(
    errors: &mut dyn Write,
    location: Option<(&OsStr, usize)>,
    program: &str,
    message: impl fmt::Display,
) {
    if let Some((name, line)) = location {
        let _ = writeln!(
            errors,
            "{}: line {line}: {program}: {message}",
            crate::shell_text::to_native(name).to_string_lossy()
        );
    } else {
        let _ = writeln!(errors, "{program}: {message}");
    }
}

fn display_io_error(error: &io::Error) -> String {
    if error.kind() == io::ErrorKind::NotFound {
        "No such file or directory".to_owned()
    } else if cfg!(windows) && error.raw_os_error() == Some(267) {
        "Not a directory".to_owned()
    } else {
        error.to_string()
    }
}

fn format_cpu_time(ticks: u64) -> String {
    let seconds = ticks / 10_000_000;
    let milliseconds = (ticks % 10_000_000) / 10_000;
    format!(
        "{}m{seconds_remainder}.{milliseconds:03}s",
        seconds / 60,
        seconds_remainder = seconds % 60
    )
}

pub(crate) fn times(
    arguments: &[OsString],
    output: &mut dyn Write,
    errors: &mut dyn Write,
    child_times: crate::children::CpuTimes,
) -> i32 {
    if !arguments.is_empty() {
        let _ = writeln!(errors, "times: usage: times");
        return 2;
    }
    let process_times = crate::children::current_process_times().unwrap_or_default();
    if writeln!(
        output,
        "{} {}\n{} {}",
        format_cpu_time(process_times.user),
        format_cpu_time(process_times.system),
        format_cpu_time(child_times.user),
        format_cpu_time(child_times.system)
    )
    .is_err()
    {
        return 1;
    }
    0
}

pub(crate) fn suspend(arguments: &[OsString], login_shell: bool, errors: &mut dyn Write) -> i32 {
    let mut force = false;
    for argument in arguments {
        match argument.to_str() {
            Some("--") => break,
            Some("-f") => force = true,
            Some(value) if value.starts_with('-') => {
                let _ = writeln!(errors, "suspend: -{}: invalid option", &value[1..]);
                let _ = writeln!(errors, "suspend: usage: suspend [-f]");
                return 2;
            }
            Some(_) | None => {
                let _ = writeln!(errors, "suspend: usage: suspend [-f]");
                return 2;
            }
        }
    }
    if login_shell && !force {
        let _ = writeln!(errors, "suspend: cannot suspend a login shell");
        return 1;
    }
    match crate::children::set_process_suspended(std::process::id(), true) {
        Ok(()) => 0,
        Err(error) => {
            let _ = writeln!(errors, "suspend: {error}");
            1
        }
    }
}

fn test_operand_bytes(argument: &OsStr) -> Vec<u8> {
    if let Some(text) = argument.to_str()
        && text
            .chars()
            .any(|character| shell_text::escaped_byte(character).is_some())
    {
        return shell_text::bytes(text).into_owned();
    }
    shell_text::native_bytes(argument).into_owned()
}

pub fn exit(
    arguments: &[OsString],
    previous_status: i32,
    interactive: bool,
    errors: &mut dyn Write,
    location: Option<(&OsStr, usize)>,
) -> (i32, bool) {
    let arguments = match arguments {
        [first, rest @ ..] if first == "--" => rest,
        _ => arguments,
    };
    let [status, rest @ ..] = arguments else {
        return (previous_status, true);
    };
    let status = status.to_string_lossy();
    let Ok(code) = status.trim_ascii().parse::<i64>() else {
        write_builtin_message(
            errors,
            location,
            "exit",
            format_args!("{status}: numeric argument required"),
        );
        return (2, true);
    };
    if !rest.is_empty() {
        write_builtin_message(errors, location, "exit", "too many arguments");
        return (1, !interactive);
    }
    (i32::from(code as u8), true)
}

pub fn loop_control(
    name: &str,
    arguments: &[OsString],
    depth: usize,
    errors: &mut dyn Write,
    location: Option<(&OsStr, usize)>,
) -> (i32, Option<usize>) {
    let prefix = location
        .map(|(source, line)| {
            format!(
                "{}: line {line}: ",
                crate::shell_text::to_native(source).to_string_lossy()
            )
        })
        .unwrap_or_default();
    if depth == 0 {
        let _ = writeln!(
            errors,
            "{prefix}{name}: only meaningful in a `for', `while', or `until' loop"
        );
        return (0, Some(0));
    }
    let arguments = match arguments {
        [first, rest @ ..] if first == "--" => rest,
        _ => arguments,
    };
    let [count, rest @ ..] = arguments else {
        return (0, Some(1));
    };
    let Some(levels) = parse_shell_integer(count) else {
        let _ = writeln!(
            errors,
            "{prefix}{name}: {}: numeric argument required",
            count.to_string_lossy()
        );
        return (128, None);
    };
    if !rest.is_empty() {
        let _ = writeln!(errors, "{prefix}{name}: too many arguments");
        return (1, None);
    }
    if levels < 1 {
        let _ = writeln!(
            errors,
            "{prefix}{name}: {}: loop count out of range",
            count.to_string_lossy()
        );
        return (1, Some(depth));
    }
    (
        0,
        Some(usize::try_from(levels).unwrap_or(usize::MAX).min(depth)),
    )
}

pub fn cd(
    arguments: &[OsString],
    _input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let mut state = ShellState::default();
    state.initialize_directory_variables();
    let arguments: Vec<_> = arguments
        .iter()
        .map(|argument| crate::shell_text::from_native(argument))
        .collect();
    cd_in_session(&mut state, &arguments, output, errors, None)
}

pub(crate) fn cd_in_session(
    state: &mut ShellState,
    arguments: &[OsString],
    output: &mut dyn Write,
    errors: &mut dyn Write,
    location: Option<(&OsStr, usize)>,
) -> i32 {
    cd_in_session_named(state, arguments, output, errors, location, "cd")
}

fn spelling_distance_one(left: &OsStr, right: &OsStr) -> bool {
    let left: Vec<_> = left.to_string_lossy().chars().collect();
    let right: Vec<_> = right.to_string_lossy().chars().collect();
    if left == right {
        return true;
    }
    if left.len() == right.len() {
        let differences: Vec<_> = left
            .iter()
            .zip(&right)
            .enumerate()
            .filter_map(|(index, (left, right))| (left != right).then_some(index))
            .collect();
        return differences.len() == 1
            || (differences.len() == 2
                && differences[1] == differences[0] + 1
                && left[differences[0]] == right[differences[1]]
                && left[differences[1]] == right[differences[0]]);
    }
    if left.len().abs_diff(right.len()) != 1 {
        return false;
    }
    let (longer, shorter) = if left.len() > right.len() {
        (&left, &right)
    } else {
        (&right, &left)
    };
    let mut long_index = 0;
    let mut short_index = 0;
    let mut skipped = false;
    while long_index < longer.len() && short_index < shorter.len() {
        if longer[long_index] == shorter[short_index] {
            long_index += 1;
            short_index += 1;
        } else if skipped {
            return false;
        } else {
            skipped = true;
            long_index += 1;
        }
    }
    true
}

fn correct_directory_spelling(path: &OsStr) -> Option<PathBuf> {
    let requested = windows_path(path);
    let absolute = if requested.is_absolute() {
        requested
    } else {
        env::current_dir().ok()?.join(requested)
    };
    let mut corrected = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => corrected.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => corrected.push(component.as_os_str()),
            Component::Normal(name) => {
                let direct = corrected.join(name);
                if direct.is_dir() {
                    corrected = direct;
                    continue;
                }
                let mut matches = std::fs::read_dir(&corrected)
                    .ok()?
                    .filter_map(Result::ok)
                    .filter_map(|entry| {
                        entry
                            .file_type()
                            .ok()
                            .filter(|file_type| file_type.is_dir())
                            .filter(|_| spelling_distance_one(name, &entry.file_name()))
                            .map(|_| entry.path())
                    });
                let candidate = matches.next()?;
                if matches.next().is_some() {
                    return None;
                }
                corrected = candidate;
            }
        }
    }
    corrected.is_dir().then_some(corrected)
}

fn cd_in_session_named(
    state: &mut ShellState,
    arguments: &[OsString],
    output: &mut dyn Write,
    errors: &mut dyn Write,
    location: Option<(&OsStr, usize)>,
    command: &str,
) -> i32 {
    if state.restricted {
        if let Some((name, line)) = location {
            let _ = writeln!(
                errors,
                "{}: line {line}: {command}: restricted",
                crate::shell_text::to_native(name).to_string_lossy()
            );
        } else {
            let _ = writeln!(errors, "{command}: restricted");
        }
        return 1;
    }
    let arguments = match arguments {
        [first, rest @ ..] if first == "--" => rest,
        arguments => arguments,
    };
    let mut physical = false;
    let mut operands = arguments;
    while let Some(first) = operands.first() {
        match first.to_string_lossy().as_ref() {
            "-L" => operands = &operands[1..],
            "-P" => {
                physical = true;
                operands = &operands[1..];
            }
            value if value.starts_with('-') && value != "-" => {
                write_builtin_message(
                    errors,
                    location,
                    command,
                    format_args!("unsupported option {value}"),
                );
                return 2;
            }
            _ => break,
        }
    }
    let print_path = matches!(operands, [operand] if operand == "-");
    let path = match operands {
        [] => state.variable("HOME"),
        [_] if print_path => state.variable("OLDPWD"),
        [path] => Some(path.clone()),
        _ => {
            write_builtin_message(errors, location, command, "too many arguments");
            return 1;
        }
    };
    let Some(path) = path else {
        let name = if print_path { "OLDPWD" } else { "HOME" };
        write_builtin_message(errors, location, command, format_args!("{name} not set"));
        return 1;
    };
    let previous = state.variable("PWD");
    let path = crate::shell_text::to_native(&path).into_owned();
    let mut target = windows_path(&path);
    let mut cdpath_output = None;
    if !path.is_empty()
        && !target.is_absolute()
        && !path.as_encoded_bytes().starts_with(b".")
        && let Some(cdpath) = state.variable("CDPATH")
    {
        let separator = if cfg!(windows) { ';' } else { ':' };
        for entry in cdpath.to_string_lossy().split(separator) {
            let base = if entry.is_empty() || entry == "." {
                env::current_dir().unwrap_or_default()
            } else {
                windows_path(OsStr::new(entry))
            };
            let candidate = base.join(&path);
            if candidate.is_dir() {
                if !entry.is_empty() {
                    cdpath_output = Some(candidate.clone());
                }
                target = candidate;
                break;
            }
        }
    }
    if !target.is_dir()
        && state.shopt_enabled("cdable_vars")
        && let Some(name) = path
            .to_str()
            .filter(|name| crate::shell::valid_variable_name(name))
        && let Some(value) = state.variable(name)
    {
        let value = crate::shell_text::to_native(&value).into_owned();
        let variable_target = windows_path(&value);
        if variable_target.is_dir() {
            target = variable_target;
        }
    }
    if !target.is_dir()
        && state.shopt_enabled("cdspell")
        && let Some(corrected) = correct_directory_spelling(&path)
    {
        target = corrected;
    }
    if !path.is_empty()
        && let Err(error) = env::set_current_dir(&target)
    {
        let path = crate::shell::display_word(&shell_text::from_native(&path).to_string_lossy());
        write_builtin_message(
            errors,
            location,
            command,
            format_args!("{path}: {}", display_io_error(&error)),
        );
        return 1;
    }

    let mut status = 0;
    if print_path
        && let Err(error) = writeln!(output, "{}", path.to_string_lossy())
        && error.kind() != io::ErrorKind::BrokenPipe
    {
        write_builtin_message(errors, location, command, error);
        status = 1;
    }
    if status == 0
        && let Some(path) = cdpath_output
        && let Err(error) = writeln!(output, "{}", path.to_string_lossy())
        && error.kind() != io::ErrorKind::BrokenPipe
    {
        write_builtin_message(errors, location, command, error);
        status = 1;
    }
    let oldpwd = state.assign_oldpwd(previous.as_deref());
    let pwd = env::current_dir().and_then(|current| {
        let current = if physical {
            crate::files::display_path(&current)
        } else {
            current
        };
        state.assign(
            "PWD",
            &crate::shell_text::encode(&current.to_string_lossy()),
        )
    });
    for error in [oldpwd, pwd].into_iter().filter_map(Result::err) {
        write_builtin_message(errors, location, command, error);
        status = 1;
    }
    if status == 0 {
        state.sync_directory_stack_current();
    }
    status
}

fn current_directory_text() -> Option<String> {
    env::current_dir()
        .ok()
        .map(|path| crate::shell_text::encode(&path.to_string_lossy()).into_owned())
}

fn directory_stack_path(value: &str, logical: bool) -> String {
    if logical {
        return value.to_owned();
    }
    let Some(home) = env::var_os("HOME").map(|value| {
        crate::shell_text::from_native(&value)
            .to_string_lossy()
            .into_owned()
    }) else {
        return value.to_owned();
    };
    if value == home {
        "~".to_owned()
    } else if value.starts_with(&home)
        && value
            .as_bytes()
            .get(home.len())
            .is_some_and(|separator| *separator == b'/' || *separator == b'\\')
    {
        format!("~{}", &value[home.len()..])
    } else {
        value.to_owned()
    }
}

fn print_directory_stack(
    values: &[String],
    logical: bool,
    per_line: bool,
    verbose: bool,
    output: &mut dyn Write,
) -> i32 {
    let values: Vec<_> = values
        .iter()
        .map(|value| directory_stack_path(value, logical))
        .collect();
    let result = if verbose {
        values
            .iter()
            .enumerate()
            .try_for_each(|(index, value)| writeln!(output, " {index}  {value}"))
    } else if per_line {
        values
            .iter()
            .try_for_each(|value| writeln!(output, "{value}"))
    } else {
        writeln!(output, "{}", values.join(" "))
    };
    i32::from(result.is_err())
}

fn directory_index(argument: &OsStr, length: usize, preserve_sign: bool) -> Result<usize, String> {
    let text = argument.to_string_lossy();
    let (from_end, digits) = match text.as_bytes().first() {
        Some(b'+') => (false, &text[1..]),
        Some(b'-') => (true, &text[1..]),
        _ => return Err(format!("{text}: invalid option")),
    };
    let index = digits
        .parse::<usize>()
        .map_err(|_| format!("{text}: invalid number"))?;
    let index = if from_end {
        length.checked_sub(index + 1)
    } else {
        Some(index)
    }
    .ok_or_else(|| {
        let display = if preserve_sign { text.as_ref() } else { digits };
        format!("{display}: directory stack index out of range")
    })?;
    if index >= length {
        let display = if preserve_sign { text.as_ref() } else { digits };
        return Err(format!("{display}: directory stack index out of range"));
    }
    Ok(index)
}

fn directory_usage(command: &str, usage: &str, errors: &mut dyn Write) {
    let _ = writeln!(errors, "{command}: usage: {command} {usage}");
}

pub(crate) fn umask_in_session(
    state: &mut ShellState,
    arguments: &[OsString],
    output: &mut dyn Write,
    errors: &mut dyn Write,
    location: Option<(&OsStr, usize)>,
) -> i32 {
    let mut symbolic = false;
    let mut print_command = false;
    let mut mode = None;
    for argument in arguments {
        let text = argument.to_string_lossy();
        if text == "--" {
            continue;
        }
        if text == "-S" {
            symbolic = true;
        } else if text == "-p" {
            print_command = true;
        } else if text.starts_with('-') {
            write_builtin_message(
                errors,
                location,
                "umask",
                format_args!("{text}: invalid option"),
            );
            let _ = writeln!(errors, "umask: usage: umask [-p] [-S] [mode]");
            return 2;
        } else if mode.is_some() {
            write_builtin_message(errors, location, "umask", "too many arguments");
            return 2;
        } else {
            mode = Some(text.into_owned());
        }
    }
    let Some(mode) = mode else {
        if symbolic {
            let allowed = (!state.umask) & 0o777;
            let mode = format!(
                "u={},g={},o={}",
                permission_letters((allowed >> 6) & 7),
                permission_letters((allowed >> 3) & 7),
                permission_letters(allowed & 7)
            );
            if print_command {
                let _ = writeln!(output, "umask -S {mode}");
            } else {
                let _ = writeln!(output, "{mode}");
            }
        } else if print_command {
            let _ = writeln!(output, "umask {:04o}", state.umask & 0o777);
        } else {
            let _ = writeln!(output, "{:04o}", state.umask & 0o777);
        }
        return 0;
    };
    let next = if mode.bytes().all(|byte| byte.is_ascii_digit()) {
        if !mode.bytes().all(|byte| matches!(byte, b'0'..=b'7')) {
            write_builtin_message(
                errors,
                location,
                "umask",
                format_args!("{mode}: octal number out of range"),
            );
            return 1;
        }
        let Ok(value) = u32::from_str_radix(&mode, 8) else {
            write_builtin_message(
                errors,
                location,
                "umask",
                format_args!("{mode}: octal number out of range"),
            );
            return 1;
        };
        if value > 0o777 {
            write_builtin_message(
                errors,
                location,
                "umask",
                format_args!("{mode}: octal number out of range"),
            );
            return 1;
        }
        value
    } else {
        match parse_umask_symbolic(&mode, state.umask) {
            Ok(value) => value,
            Err(UmaskSymbolicError::Character(character)) => {
                write_builtin_message(
                    errors,
                    location,
                    "umask",
                    format_args!("`{character}': invalid symbolic mode character"),
                );
                return 1;
            }
            Err(UmaskSymbolicError::Operator(character)) => {
                write_builtin_message(
                    errors,
                    location,
                    "umask",
                    format_args!("`{character}': invalid symbolic mode operator"),
                );
                return 1;
            }
        }
    };
    state.umask = next;
    0
}

fn permission_letters(bits: u32) -> String {
    let mut result = String::new();
    if bits & 4 != 0 {
        result.push('r');
    }
    if bits & 2 != 0 {
        result.push('w');
    }
    if bits & 1 != 0 {
        result.push('x');
    }
    result
}

enum UmaskSymbolicError {
    Character(char),
    Operator(char),
}

fn parse_umask_symbolic(text: &str, current_mask: u32) -> Result<u32, UmaskSymbolicError> {
    let mut allowed = (!current_mask) & 0o777;
    for clause in text.split(',') {
        let Some(operator_index) = clause.find(['+', '-', '=']) else {
            return Err(UmaskSymbolicError::Operator(':'));
        };
        let who = &clause[..operator_index];
        let operator = clause.as_bytes()[operator_index] as char;
        let symbols = &clause[operator_index + 1..];
        let selected = if who.is_empty() {
            0o777
        } else {
            let mut selected = 0;
            for character in who.chars() {
                selected |= match character {
                    'u' => 0o700,
                    'g' => 0o070,
                    'o' => 0o007,
                    'a' => 0o777,
                    character => return Err(UmaskSymbolicError::Character(character)),
                };
            }
            selected
        };
        let mut bits = 0;
        for character in symbols.chars() {
            bits |= match character {
                'r' => 0o444,
                'w' => 0o222,
                'x' => 0o111,
                character => return Err(UmaskSymbolicError::Character(character)),
            };
        }
        let bits = bits & selected;
        match operator {
            '+' => allowed |= bits,
            '-' => allowed &= !bits,
            '=' => allowed = (allowed & !selected) | bits,
            character => return Err(UmaskSymbolicError::Operator(character)),
        }
    }
    Ok((!allowed) & 0o777)
}

pub(crate) fn dirs_in_session(
    state: &mut ShellState,
    arguments: &[OsString],
    output: &mut dyn Write,
    errors: &mut dyn Write,
    location: Option<(&OsStr, usize)>,
) -> i32 {
    let mut logical = false;
    let mut per_line = false;
    let mut verbose = false;
    let mut selector = None;
    for argument in arguments {
        let text = argument.to_string_lossy();
        if text == "--" {
            continue;
        }
        if text.starts_with('-')
            && text.len() > 1
            && text[1..].bytes().all(|byte| byte.is_ascii_digit())
            || text.starts_with('+')
                && text.len() > 1
                && text[1..].bytes().all(|byte| byte.is_ascii_digit())
        {
            if selector.is_some() {
                write_builtin_message(
                    errors,
                    location,
                    "dirs",
                    format_args!("{text}: invalid option"),
                );
                directory_usage("dirs", "[-clpv] [+N] [-N]", errors);
                return 2;
            }
            selector = Some(argument.clone());
        } else if let Some(options) = text.strip_prefix('-') {
            for option in options.bytes() {
                match option {
                    b'c' => {
                        let Some(current) = current_directory_text() else {
                            return 1;
                        };
                        state.set_directory_stack(vec![current]);
                        return 0;
                    }
                    b'l' => logical = true,
                    b'p' => per_line = true,
                    b'v' => verbose = true,
                    _ => {
                        write_builtin_message(
                            errors,
                            location,
                            "dirs",
                            format_args!("{text}: invalid number"),
                        );
                        directory_usage("dirs", "[-clpv] [+N] [-N]", errors);
                        return 2;
                    }
                }
            }
        } else {
            write_builtin_message(
                errors,
                location,
                "dirs",
                format_args!("{text}: invalid option"),
            );
            directory_usage("dirs", "[-clpv] [+N] [-N]", errors);
            return 2;
        }
    }
    let values = state.directory_stack_values();
    if let Some(selector) = selector {
        match directory_index(&selector, values.len(), false) {
            Ok(index) => {
                if verbose {
                    let value = directory_stack_path(&values[index], logical);
                    i32::from(writeln!(output, " {index}  {value}").is_err())
                } else {
                    print_directory_stack(&values[index..=index], logical, per_line, false, output)
                }
            }
            Err(message) => {
                write_builtin_message(errors, location, "dirs", &message);
                if !message.ends_with("directory stack index out of range") {
                    directory_usage("dirs", "[-clpv] [+N] [-N]", errors);
                }
                1
            }
        }
    } else {
        print_directory_stack(&values, logical, per_line, verbose, output)
    }
}

pub(crate) fn pushd_in_session(
    state: &mut ShellState,
    arguments: &[OsString],
    output: &mut dyn Write,
    errors: &mut dyn Write,
    location: Option<(&OsStr, usize)>,
) -> i32 {
    let mut no_cd = false;
    let mut operand = None;
    for argument in arguments {
        let text = argument.to_string_lossy();
        if text == "--" {
            continue;
        }
        if text == "-n" {
            no_cd = true;
        } else if operand.is_none() {
            operand = Some(argument.clone());
        } else {
            write_builtin_message(errors, location, "pushd", "too many arguments");
            directory_usage("pushd", "[-n] [+N | -N | dir]", errors);
            return 1;
        }
    }
    let mut values = state.directory_stack_values();
    if values.is_empty() {
        state.sync_directory_stack_current();
        values = state.directory_stack_values();
    }
    let Some(operand) = operand else {
        if values.len() < 2 {
            write_builtin_message(errors, location, "pushd", "no other directory");
            return 1;
        }
        values.swap(0, 1);
        if !no_cd {
            let target = crate::shell_text::to_native(OsStr::new(&values[0]));
            let mut sink = io::sink();
            if cd_in_session_named(
                state,
                &[target.into()],
                &mut sink,
                errors,
                location,
                "pushd",
            ) != 0
            {
                return 1;
            }
        }
        state.set_directory_stack(values);
        return print_directory_stack(&state.directory_stack_values(), false, false, false, output);
    };
    let text = operand.to_string_lossy();
    if text.starts_with('+') || text.starts_with('-') {
        let index = match directory_index(&operand, values.len(), true) {
            Ok(index) => index,
            Err(message) => {
                write_builtin_message(errors, location, "pushd", &message);
                if !message.ends_with("directory stack index out of range") {
                    directory_usage("pushd", "[-n] [+N | -N | dir]", errors);
                }
                return 1;
            }
        };
        if no_cd && index == 0 {
            return 0;
        }
        values.rotate_left(index);
        if !no_cd {
            let target = crate::shell_text::to_native(OsStr::new(&values[0]));
            let mut sink = io::sink();
            if cd_in_session_named(
                state,
                &[target.into()],
                &mut sink,
                errors,
                location,
                "pushd",
            ) != 0
            {
                return 1;
            }
            if let Some(current) = current_directory_text() {
                values[0] = current;
            }
        }
    } else {
        if !no_cd {
            let mut sink = io::sink();
            if cd_in_session_named(
                state,
                std::slice::from_ref(&operand),
                &mut sink,
                errors,
                location,
                "pushd",
            ) != 0
            {
                return 1;
            }
        }
        let new_directory = if no_cd {
            text.into_owned()
        } else {
            current_directory_text().unwrap_or_else(|| text.into_owned())
        };
        let insert_at = if no_cd { 1.min(values.len()) } else { 0 };
        values.insert(insert_at, new_directory);
    }
    state.set_directory_stack(values);
    print_directory_stack(&state.directory_stack_values(), false, false, false, output)
}

pub(crate) fn popd_in_session(
    state: &mut ShellState,
    arguments: &[OsString],
    output: &mut dyn Write,
    errors: &mut dyn Write,
    location: Option<(&OsStr, usize)>,
) -> i32 {
    let mut no_cd = false;
    let mut selector = None;
    for argument in arguments {
        let text = argument.to_string_lossy();
        if text == "--" {
            continue;
        }
        if text == "-n" {
            no_cd = true;
        } else if selector.is_none() {
            selector = Some(argument.clone());
        } else {
            write_builtin_message(errors, location, "popd", "too many arguments");
            directory_usage("popd", "[-n] [+N | -N]", errors);
            return 1;
        }
    }
    let mut values = state.directory_stack_values();
    let parsed_selector = selector
        .as_ref()
        .map(|selector| directory_index(selector, values.len(), true));
    if values.len() < 2 {
        if let Some(Err(message)) = parsed_selector
            && message.ends_with("invalid number")
        {
            write_builtin_message(errors, location, "popd", &message);
            if !message.ends_with("directory stack index out of range") {
                directory_usage("popd", "[-n] [+N | -N]", errors);
            }
            return 1;
        }
        write_builtin_message(errors, location, "popd", "directory stack empty");
        return 1;
    }
    let index = match parsed_selector {
        Some(Ok(index)) => index,
        Some(Err(message)) => {
            write_builtin_message(errors, location, "popd", &message);
            if !message.ends_with("directory stack index out of range") {
                directory_usage("popd", "[-n] [+N | -N]", errors);
            }
            return 1;
        }
        None => 0,
    };
    values.remove(index);
    if !no_cd {
        let target = crate::shell_text::to_native(OsStr::new(&values[0]));
        let mut sink = io::sink();
        if cd_in_session_named(state, &[target.into()], &mut sink, errors, location, "popd") != 0 {
            return 1;
        }
        if let Some(current) = current_directory_text() {
            values[0] = current;
        }
    }
    state.set_directory_stack(values);
    print_directory_stack(&state.directory_stack_values(), false, false, false, output)
}

pub fn pwd(
    arguments: &[OsString],
    _input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let mut physical = false;
    for argument in arguments {
        match argument.to_string_lossy().as_ref() {
            "--" | "-L" => {}
            "-P" => physical = true,
            _ => {
                let _ = writeln!(errors, "pwd: unexpected argument");
                return 2;
            }
        }
    }
    match env::current_dir().and_then(|path| {
        let path = if physical {
            crate::files::display_path(&path)
        } else {
            path
        };
        writeln!(output, "{}", path.display())
    }) {
        Ok(()) => 0,
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => 0,
        Err(error) => {
            let _ = writeln!(errors, "pwd: {error}");
            1
        }
    }
}

pub fn no_op(
    _arguments: &[OsString],
    _input: &mut dyn Read,
    _output: &mut dyn Write,
    _errors: &mut dyn Write,
) -> i32 {
    0
}

pub fn false_command(
    _arguments: &[OsString],
    _input: &mut dyn Read,
    _output: &mut dyn Write,
    _errors: &mut dyn Write,
) -> i32 {
    1
}

pub fn printenv(arguments: &[OsString], output: &mut dyn Write) -> i32 {
    if arguments.is_empty() {
        let mut variables = std::env::vars_os().collect::<Vec<_>>();
        variables.sort_by(|left, right| left.0.cmp(&right.0));
        for (name, value) in variables {
            let _ = writeln!(
                output,
                "{}={}",
                name.to_string_lossy(),
                value.to_string_lossy()
            );
        }
        return 0;
    }
    let mut status = 0;
    for name in arguments {
        match std::env::var_os(name) {
            Some(value) => {
                let _ = writeln!(output, "{}", value.to_string_lossy());
            }
            None => status = 1,
        }
    }
    status
}
pub fn echo(
    arguments: &[OsString],
    _input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    echo_with_xpg(arguments, output, errors, false)
}

pub fn echo_with_xpg(
    arguments: &[OsString],
    output: &mut dyn Write,
    errors: &mut dyn Write,
    xpg_echo: bool,
) -> i32 {
    let mut newline = true;
    let mut expand_escapes = xpg_echo;
    let mut operands = arguments;
    while let Some((argument, rest)) = operands.split_first() {
        let Some(options) = argument.as_encoded_bytes().strip_prefix(b"-") else {
            break;
        };
        if options.is_empty()
            || !options
                .iter()
                .all(|option| matches!(option, b'n' | b'e' | b'E'))
        {
            break;
        }
        for option in options {
            match option {
                b'n' => newline = false,
                b'e' => expand_escapes = true,
                b'E' => expand_escapes = false,
                _ => unreachable!(),
            }
        }
        operands = rest;
    }
    let result = (|| {
        for (index, argument) in operands.iter().enumerate() {
            if index > 0 {
                output.write_all(b" ")?;
            }
            let value = crate::shell_text::native_bytes(argument);
            let mut bytes = value.as_ref();
            if expand_escapes {
                while let Some(backslash) = bytes.iter().position(|&byte| byte == b'\\') {
                    output.write_all(&bytes[..backslash])?;
                    bytes = &bytes[backslash + 1..];
                    if write_escape(&mut bytes, output, EscapeMode::Echo)? {
                        return Ok(());
                    }
                }
            }
            output.write_all(bytes)?;
        }
        if newline {
            output.write_all(b"\n")?;
        }
        Ok::<_, io::Error>(())
    })();
    match result {
        Ok(()) => 0,
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => 0,
        Err(error) => {
            let message = if cfg!(windows) && error.raw_os_error() == Some(5) {
                "write error: Bad file descriptor".to_owned()
            } else {
                error.to_string()
            };
            let _ = writeln!(errors, "echo: {message}");
            1
        }
    }
}

pub fn export(
    arguments: &[OsString],
    _input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    crate::shell_state::ShellState::default().export(arguments, output, errors)
}

pub fn test(
    arguments: &[OsString],
    _input: &mut dyn Read,
    _output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    test_expression("test", arguments, errors, TestContext::default(), None)
}

pub fn bracket(
    arguments: &[OsString],
    _input: &mut dyn Read,
    _output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let Some((closing, expression)) = arguments.split_last() else {
        let _ = writeln!(errors, "[: missing `]'");
        return 2;
    };
    if closing != "]" {
        let _ = writeln!(errors, "[: missing `]'");
        return 2;
    }
    test_expression(
        "[",
        expression,
        errors,
        TestContext::default(),
        Some(closing),
    )
}

pub(crate) fn test_in_session(
    state: &ShellState,
    name: &str,
    arguments: &[OsString],
    terminals: &BTreeSet<u32>,
    descriptors: &BTreeMap<u32, std::fs::File>,
    errors: &mut dyn Write,
) -> i32 {
    let (arguments, closing) = if name == "[" {
        let Some((closing, expression)) = arguments.split_last() else {
            write_test_error(name, &"missing `]'", errors);
            return 2;
        };
        if closing != "]" {
            write_test_error(name, &"missing `]'", errors);
            return 2;
        }
        (expression, Some(closing.as_os_str()))
    } else {
        (arguments, None)
    };
    test_expression(
        name,
        arguments,
        errors,
        TestContext {
            state: Some(state),
            terminals: Some(terminals),
            descriptors: Some(descriptors),
        },
        closing,
    )
}

fn write_test_error(name: &str, error: &dyn fmt::Display, errors: &mut dyn Write) {
    let _ = writeln!(errors, "{name}: {error}");
}

fn test_expression(
    name: &str,
    arguments: &[OsString],
    errors: &mut dyn Write,
    context: TestContext<'_>,
    closing: Option<&OsStr>,
) -> i32 {
    match evaluate_test(arguments, context) {
        Ok(value) => i32::from(!value),
        Err(error) => {
            let error = match (error, closing) {
                (TestError::CloseParenthesis(None), Some(closing)) => {
                    TestError::CloseParenthesis(Some(closing))
                }
                (error, _) => error,
            };
            write_test_error(name, &error, errors);
            2
        }
    }
}

pub(crate) fn evaluate_conditional_test(
    arguments: &[OsString],
    state: &ShellState,
    terminals: &BTreeSet<u32>,
    descriptors: &BTreeMap<u32, std::fs::File>,
) -> Result<bool, String> {
    evaluate_test(
        arguments,
        TestContext {
            state: Some(state),
            terminals: Some(terminals),
            descriptors: Some(descriptors),
        },
    )
    .map_err(|error| error.to_string())
}

#[derive(Clone, Copy, Default)]
struct TestContext<'a> {
    state: Option<&'a ShellState>,
    terminals: Option<&'a BTreeSet<u32>>,
    descriptors: Option<&'a BTreeMap<u32, std::fs::File>>,
}

enum TestError<'a> {
    ArgumentExpected,
    TooManyArguments,
    UnaryOperator(&'a OsStr),
    BinaryOperator(&'a OsStr),
    Integer(&'a OsStr),
    CloseParenthesis(Option<&'a OsStr>),
}

impl fmt::Display for TestError<'_> {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ArgumentExpected => output.write_str("argument expected"),
            Self::TooManyArguments => output.write_str("too many arguments"),
            Self::UnaryOperator(value) => {
                write!(
                    output,
                    "{}: unary operator expected",
                    value.to_string_lossy()
                )
            }
            Self::BinaryOperator(value) => {
                write!(
                    output,
                    "{}: binary operator expected",
                    value.to_string_lossy()
                )
            }
            Self::Integer(value) => {
                write!(
                    output,
                    "{}: integer expression expected",
                    value.to_string_lossy()
                )
            }
            Self::CloseParenthesis(found) => {
                output.write_str("`)' expected")?;
                if let Some(value) = found {
                    write!(output, ", found {}", value.to_string_lossy())?;
                }
                Ok(())
            }
        }
    }
}

type TestResult<'a> = Result<bool, TestError<'a>>;

fn evaluate_test<'a>(operands: &'a [OsString], context: TestContext<'_>) -> TestResult<'a> {
    match operands {
        [] => Ok(false),
        [value] => Ok(!value.is_empty()),
        [operator, value] => two_argument_test(operator, value, context),
        [left, operator, right] => {
            let operator_text = operator.to_str().unwrap_or_default();
            match operator_text {
                "-a" => Ok(!left.is_empty() && !right.is_empty()),
                "-o" => Ok(!left.is_empty() || !right.is_empty()),
                operator if is_binary_test(operator) => binary_test(left, operator, right),
                _ if left == "!" => two_argument_test(operator, right, context).map(|value| !value),
                _ if left.as_encoded_bytes().starts_with(b"(")
                    && right.as_encoded_bytes().starts_with(b")") =>
                {
                    Ok(!operator.is_empty())
                }
                _ => Err(TestError::BinaryOperator(operator)),
            }
        }
        [negation, rest @ ..] if operands.len() == 4 && negation == "!" => {
            evaluate_test(rest, context).map(|value| !value)
        }
        [open, operator, value, close] if open == "(" && close == ")" => {
            two_argument_test(operator, value, context)
        }
        _ => {
            let mut parser = TestParser(operands, context);
            let result = parser.parse_or()?;
            if parser.0.is_empty() {
                Ok(result)
            } else {
                Err(TestError::TooManyArguments)
            }
        }
    }
}

struct TestParser<'a, 'context>(&'a [OsString], TestContext<'context>);

impl<'a> TestParser<'a, '_> {
    fn parse_or(&mut self) -> TestResult<'a> {
        let mut result = self.parse_and()?;
        while self.consume("-o") {
            result |= self.parse_and()?;
        }
        Ok(result)
    }

    fn parse_and(&mut self) -> TestResult<'a> {
        let mut result = self.parse_term()?;
        while self.consume("-a") {
            result &= self.parse_term()?;
        }
        Ok(result)
    }

    fn parse_term(&mut self) -> TestResult<'a> {
        let mut negate = false;
        while self.consume("!") {
            negate = !negate;
        }
        let result = if self.consume("(") {
            let result = self.parse_or()?;
            if !self.consume(")") {
                return Err(TestError::CloseParenthesis(
                    self.0.first().map(OsString::as_os_str),
                ));
            }
            result
        } else {
            self.parse_comparison()?
        };
        Ok(result ^ negate)
    }

    fn parse_comparison(&mut self) -> TestResult<'a> {
        let [left, remaining @ ..] = self.0 else {
            return Err(TestError::ArgumentExpected);
        };
        if let [operator, right, rest @ ..] = remaining
            && let Some(operator) = operator
                .to_str()
                .filter(|operator| is_binary_test(operator))
        {
            self.0 = rest;
            return binary_test(left, operator, right);
        }
        if matches!(left.as_encoded_bytes(), [b'-', _]) {
            let [right, rest @ ..] = remaining else {
                if !left.to_str().is_some_and(is_unary_test) {
                    return Err(TestError::UnaryOperator(left));
                }
                return Err(TestError::ArgumentExpected);
            };
            self.0 = rest;
            return two_argument_test(left, right, self.1);
        }
        self.0 = remaining;
        Ok(!left.is_empty())
    }

    fn consume(&mut self, expected: &str) -> bool {
        if let [value, rest @ ..] = self.0
            && value == expected
        {
            self.0 = rest;
            true
        } else {
            false
        }
    }
}

fn is_file_test(operator: &str) -> bool {
    matches!(
        operator,
        "-e" | "-a"
            | "-b"
            | "-c"
            | "-d"
            | "-f"
            | "-g"
            | "-h"
            | "-k"
            | "-L"
            | "-N"
            | "-O"
            | "-G"
            | "-p"
            | "-r"
            | "-s"
            | "-S"
            | "-t"
            | "-u"
            | "-w"
            | "-x"
    )
}

fn is_unary_test(operator: &str) -> bool {
    matches!(operator, "-n" | "-z" | "-o" | "-v" | "-R") || is_file_test(operator)
}

fn two_argument_test<'a>(
    operator: &'a OsStr,
    value: &OsStr,
    context: TestContext<'_>,
) -> TestResult<'a> {
    let state = context.state;
    match operator.to_str() {
        Some("!" | "-z") => Ok(value.is_empty()),
        Some("-n") => Ok(!value.is_empty()),
        Some("-o") => Ok(value
            .to_str()
            .is_some_and(|option| state.is_some_and(|state| state.set_option_enabled(option)))),
        Some("-v") => Ok(value.to_str().is_some_and(|name| {
            state.map_or_else(
                || std::env::var_os(name).is_some(),
                |state| state.variable_is_set(name),
            )
        })),
        Some("-R") => Ok(value
            .to_str()
            .is_some_and(|name| state.is_some_and(|state| state.nameref_is_set(name)))),
        Some(operator) if is_file_test(operator) => Ok(file_test(operator, value, context)),
        _ => Err(TestError::UnaryOperator(operator)),
    }
}

fn is_binary_test(operator: &str) -> bool {
    matches!(
        operator,
        "=" | "=="
            | "!="
            | "<"
            | ">"
            | "-eq"
            | "-ne"
            | "-gt"
            | "-ge"
            | "-lt"
            | "-le"
            | "-ef"
            | "-nt"
            | "-ot"
    )
}

fn file_test(operator: &str, value: &OsStr, context: TestContext<'_>) -> bool {
    if let Some(fd) = crate::shell_devices::descriptor(value) {
        if let Some(file) = context.descriptors.and_then(|files| files.get(&fd)) {
            return descriptor_test(operator, file);
        }
        return standard_descriptor_test(operator, fd);
    }
    if value == "/dev/tty" {
        let input = std::fs::File::open("CONIN$");
        let output = std::fs::OpenOptions::new().write(true).open("CONOUT$");
        return match operator {
            "-e" | "-a" | "-c" => true,
            "-r" => input.is_ok(),
            "-w" => output.is_ok(),
            _ => false,
        };
    }
    let path = if value == "/dev/null" {
        std::path::PathBuf::from("NUL")
    } else {
        windows_path(value)
    };
    match operator {
        "-e" | "-a" => path.exists(),
        "-b" | "-S" | "-u" | "-g" | "-k" => false,
        "-c" | "-p" => {
            use std::os::windows::fs::OpenOptionsExt;
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_CHAR, FILE_TYPE_PIPE, GetFileType};

            std::fs::OpenOptions::new()
                .access_mode(0)
                .open(path)
                .is_ok_and(|file| {
                    let kind = unsafe { GetFileType(file.as_raw_handle()) };
                    kind == if operator == "-c" { FILE_TYPE_CHAR } else { FILE_TYPE_PIPE }
                })
        }
        "-f" => path.is_file(),
        "-d" => path.is_dir(),
        "-s" => std::fs::metadata(path).is_ok_and(|metadata| metadata.len() > 0),
        "-N" => std::fs::metadata(path).is_ok_and(|metadata| {
            matches!((metadata.accessed(), metadata.modified()), (Ok(accessed), Ok(modified)) if accessed <= modified)
        }),
        "-r" | "-w" => {
            use windows_sys::Win32::Storage::FileSystem::{FILE_READ_DATA, FILE_WRITE_DATA};
            let access = if operator == "-r" { FILE_READ_DATA } else { FILE_WRITE_DATA };
            crate::windows_permissions::open_security(&path, access, true).is_ok()
        }
        "-x" => {
            use windows_sys::Win32::Storage::FileSystem::FILE_EXECUTE;
            let executable = path.is_dir()
                || path.is_file() && path.extension().is_some_and(|extension| {
                    extension.eq_ignore_ascii_case("exe") || extension.eq_ignore_ascii_case("com")
                });
            executable && crate::windows_permissions::open_security(&path, FILE_EXECUTE, true).is_ok()
        }
        "-t" => parse_shell_integer(value).is_some_and(|fd| match context.terminals {
            Some(terminals) => u32::try_from(fd).is_ok_and(|fd| terminals.contains(&fd)),
            None => match fd {
                0 => io::stdin().is_terminal(),
                1 => io::stdout().is_terminal(),
                2 => io::stderr().is_terminal(),
                _ => false,
            },
        }),
        "-L" | "-h" => {
            std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink())
        }
        "-O" | "-G" => {
            crate::windows_identity::file_matches_current_identity(&path, operator == "-G")
        }
        _ => false,
    }
}

fn standard_descriptor_test(operator: &str, fd: u32) -> bool {
    match operator {
        "-e" | "-a" => fd <= 2,
        "-r" => fd == 0,
        "-w" => matches!(fd, 1 | 2),
        _ => false,
    }
}

fn descriptor_test(operator: &str, file: &std::fs::File) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_CHAR, FILE_TYPE_PIPE, GetFileType};

    let kind = unsafe { GetFileType(file.as_raw_handle()) };
    match operator {
        "-e" | "-a" => kind != windows_sys::Win32::Storage::FileSystem::FILE_TYPE_UNKNOWN,
        "-c" => kind == FILE_TYPE_CHAR,
        "-p" => kind == FILE_TYPE_PIPE,
        "-f" => file.metadata().is_ok_and(|metadata| metadata.is_file()),
        "-d" => file.metadata().is_ok_and(|metadata| metadata.is_dir()),
        "-s" => file.metadata().is_ok_and(|metadata| metadata.len() > 0),
        "-r" | "-w" => crate::shell_devices::access(file)
            .is_some_and(|access| access & if operator == "-r" { 1 } else { 6 } != 0),
        _ => false,
    }
}

fn binary_test<'a>(left: &'a OsStr, operator: &str, right: &'a OsStr) -> TestResult<'a> {
    match operator {
        "-ef" => Ok(
            crate::file_management::same_file(&windows_path(left), &windows_path(right))
                .unwrap_or(false),
        ),
        "-nt" | "-ot" => {
            let modified = |path: &OsStr| {
                std::fs::metadata(windows_path(path))
                    .and_then(|file| file.modified())
                    .ok()
            };
            Ok(match (modified(left), modified(right)) {
                (Some(left), Some(right)) => {
                    let ordering = left.cmp(&right);
                    if operator == "-nt" {
                        ordering.is_gt()
                    } else {
                        ordering.is_lt()
                    }
                }
                (Some(_), None) => operator == "-nt",
                (None, Some(_)) => operator == "-ot",
                (None, None) => false,
            })
        }
        "=" | "==" => Ok(test_operand_bytes(left) == test_operand_bytes(right)),
        "!=" => Ok(test_operand_bytes(left) != test_operand_bytes(right)),
        "<" => Ok(test_operand_bytes(left) < test_operand_bytes(right)),
        ">" => Ok(test_operand_bytes(left) > test_operand_bytes(right)),
        "-eq" | "-ne" | "-gt" | "-ge" | "-lt" | "-le" => {
            let left_number = parse_shell_integer(left).ok_or(TestError::Integer(left))?;
            let right_number = parse_shell_integer(right).ok_or(TestError::Integer(right))?;
            Ok(match operator {
                "-eq" => left_number == right_number,
                "-ne" => left_number != right_number,
                "-gt" => left_number > right_number,
                "-ge" => left_number >= right_number,
                "-lt" => left_number < right_number,
                "-le" => left_number <= right_number,
                _ => unreachable!(),
            })
        }
        _ => unreachable!(),
    }
}

fn parse_shell_integer(value: &OsStr) -> Option<i64> {
    value
        .to_str()?
        .trim_start_matches(|character: char| {
            character.is_ascii_whitespace() || character == '\u{000b}'
        })
        .trim_end_matches([' ', '\t'])
        .parse::<i64>()
        .ok()
}
