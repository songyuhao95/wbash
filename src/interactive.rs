use std::io::{self, IsTerminal, Write};
use std::path::Path;
#[cfg(windows)]
use std::process::Command;

use crate::{aliases::Aliases, children, pipeline, shell, shell_state::ShellState};

#[cfg(windows)]
pub const SESSION_FLAG: &str = "--wbash-terminal-session";

pub(crate) fn prompt_text(
    state: &mut ShellState,
    name: &str,
    default: &str,
    status: i32,
) -> String {
    let prompt = state
        .variable(name)
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| default.to_owned());
    let mut expanded = String::with_capacity(prompt.len());
    let mut characters = prompt.chars().peekable();
    while let Some(character) = characters.next() {
        if character != '\\' {
            expanded.push(character);
            continue;
        }
        let Some(escape) = characters.next() else {
            expanded.push('\\');
            break;
        };
        match escape {
            'a' => expanded.push('\x07'),
            'e' => expanded.push('\x1b'),
            'n' => expanded.push('\n'),
            'r' => expanded.push('\r'),
            'd' | 't' | 'T' | '@' | 'A' => {
                let format = match escape {
                    'd' => "%a %b %e",
                    't' => "%H:%M:%S",
                    'T' => "%I:%M:%S",
                    '@' => "%I:%M %p",
                    _ => "%H:%M",
                };
                expanded.push_str(&prompt_time(format));
            }
            'D' if characters.peek() == Some(&'{') => {
                characters.next();
                let format: String = characters
                    .by_ref()
                    .take_while(|character| *character != '}')
                    .collect();
                expanded.push_str(&prompt_time(if format.is_empty() { "%X" } else { &format }));
            }
            's' => expanded.push_str("wbash"),
            'v' => {
                let version = state
                    .variable("BASH_VERSION")
                    .map(|value| value.to_string_lossy().into_owned())
                    .unwrap_or_default();
                expanded.push_str(&version.split('.').take(2).collect::<Vec<_>>().join("."));
            }
            'u' => expanded.push_str(
                &state
                    .variable("USERNAME")
                    .or_else(|| state.variable("USER"))
                    .map(|value| value.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            ),
            'h' => expanded.push_str(&prompt_hostname(state, false)),
            'H' => expanded.push_str(&prompt_hostname(state, true)),
            'w' => expanded.push_str(&prompt_working_directory(state)),
            'W' => expanded.push_str(&prompt_working_directory_name(state)),
            'j' => expanded.push_str(
                &state
                    .background_jobs
                    .iter()
                    .filter(|job| !job.internal)
                    .count()
                    .to_string(),
            ),
            '!' => expanded.push_str(&state.history.next_number().to_string()),
            '#' => expanded.push_str(&(state.interactive_commands + 1).to_string()),
            'V' => expanded.push_str(
                &state
                    .variable("BASH_VERSION")
                    .map(|value| value.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            ),
            '$' => expanded.push('$'),
            '\\' => expanded.push('\\'),
            '[' | ']' => {}
            _ => {
                expanded.push('\\');
                expanded.push(escape);
            }
        }
    }
    pipeline::expand_prompt(&expanded, status, state)
}

fn prompt_time(format: &str) -> String {
    jiff::fmt::strtime::format(format, &jiff::Zoned::now()).unwrap_or_default()
}

fn prompt_hostname(state: &ShellState, full: bool) -> String {
    let hostname = state
        .variable("COMPUTERNAME")
        .or_else(|| state.variable("HOSTNAME"))
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default();
    if full {
        hostname
    } else {
        hostname.split('.').next().unwrap_or_default().to_owned()
    }
}

fn prompt_working_directory(state: &ShellState) -> String {
    let directory = state
        .variable("PWD")
        .map(|value| value.to_string_lossy().into_owned())
        .or_else(|| {
            std::env::current_dir()
                .ok()
                .map(|path| path.to_string_lossy().into_owned())
        })
        .unwrap_or_default();
    let Some(home) = state
        .variable("HOME")
        .map(|value| value.to_string_lossy().into_owned())
    else {
        return directory;
    };
    if directory.eq_ignore_ascii_case(&home) {
        return "~".to_owned();
    }
    let Some(rest) = directory.get(home.len()..) else {
        return directory;
    };
    if directory
        .get(..home.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(&home))
        && rest.starts_with(['\\', '/'])
    {
        format!("~{rest}")
    } else {
        directory
    }
}

fn prompt_working_directory_name(state: &ShellState) -> String {
    let directory = prompt_working_directory(state);
    if directory == "~" {
        return directory;
    }
    Path::new(&directory)
        .file_name()
        .map_or(directory.clone(), |name| {
            name.to_string_lossy().into_owned()
        })
}

#[cfg(windows)]
pub fn launch() -> i32 {
    use std::time::{Duration, Instant};

    let result = std::env::current_exe().and_then(|executable| {
        if let Ok(directory) = std::env::current_dir()
            && let Ok(mut terminal) = Command::new("wt.exe")
                .args(["--window", "new", "new-tab", "--startingDirectory"])
                .arg(directory)
                .arg(&executable)
                .arg(SESSION_FLAG)
                .spawn()
        {
            let deadline = Instant::now() + Duration::from_millis(500);
            loop {
                match terminal.try_wait() {
                    Ok(Some(status)) if status.success() => return Ok(()),
                    Ok(None) if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    Ok(None) => return Ok(()),
                    _ => break,
                }
            }
        }
        children::spawn_console(&executable, &[SESSION_FLAG.into()])
    });
    match result {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("wbash: cannot open a console session: {error}");
            1
        }
    }
}

#[cfg(not(windows))]
pub fn launch() -> i32 {
    console_session()
}

pub fn console_session() -> i32 {
    if !io::stdin().is_terminal() {
        eprintln!("wbash: interactive mode requires a terminal");
        return 1;
    }
    if let Err(error) = children::attach_interrupt() {
        eprintln!("wbash: cannot handle interrupt: {error}");
        return 1;
    }

    let mut state = ShellState::default();
    state.initialize_bash(None);
    state.sync_history_configuration();
    if let Err(error) = state.history.load() {
        eprintln!("wbash: cannot read history: {error}");
    }
    let status = read_commands(&mut state);
    state.hangup_background_jobs();
    state.sync_history_configuration();
    if let Err(error) = state.history.save(state.shopt_enabled("histappend")) {
        eprintln!("wbash: cannot save history: {error}");
    }
    status
}

fn read_commands(state: &mut ShellState) -> i32 {
    let mut status = 0;
    let mut ignored_eof = 0;
    #[cfg(windows)]
    let mut pending_edit = None;
    #[cfg(windows)]
    let mut editor = match crate::line_editor::LineEditor::new() {
        Ok(editor) => editor,
        Err(error) => {
            eprintln!("wbash: cannot initialize line editor: {error}");
            return 1;
        }
    };
    loop {
        #[cfg(not(windows))]
        let prompt = prompt_text(state, "PS1", "wbash$ ", status);
        #[cfg(not(windows))]
        if let Err(error) = write!(io::stderr().lock(), "{prompt}") {
            eprintln!("wbash: cannot write prompt: {error}");
            return 1;
        }
        #[cfg(windows)]
        let initial = pending_edit.take();
        #[cfg(windows)]
        let input = editor.read_with_initial(state, initial.as_deref(), status);
        #[cfg(not(windows))]
        let input = read_line();
        let source = match input {
            Ok(Some(source)) => {
                ignored_eof = 0;
                source
            }
            Ok(None) => {
                let limit = state
                    .variable("IGNOREEOF")
                    .and_then(|value| value.to_string_lossy().parse::<usize>().ok())
                    .unwrap_or(10);
                if state.set_option_enabled("ignoreeof") && ignored_eof < limit {
                    ignored_eof += 1;
                    eprintln!("Use \"exit\" to leave the shell.");
                    continue;
                }
                return status;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                if children::console_signal() == 1 {
                    let outcome =
                        pipeline::run(Vec::new(), status, state, pipeline::RunMode::Interactive, 0);
                    status = outcome.status;
                    if outcome.exit {
                        return status;
                    }
                    continue;
                }
                eprintln!();
                status = 130;
                continue;
            }
            Err(error) => {
                eprintln!("wbash: cannot read command: {error}");
                return 1;
            }
        };

        children::clear_interrupt();
        let mut source = source.trim_end_matches(['\r', '\n']).to_owned();
        let mut incomplete = false;
        loop {
            let no_aliases = Aliases::default();
            let aliases = if state.shopt_enabled("expand_aliases") {
                &state.aliases
            } else {
                &no_aliases
            };
            let parse_result = shell::commands_with_extglob(
                &crate::shell_text::encode(&source),
                aliases,
                state.shopt_enabled("extglob"),
            );
            let Some(error) = parse_result
                .err()
                .filter(|error| shell::needs_more_input(error))
            else {
                break;
            };
            let prompt = prompt_text(state, "PS2", "> ", status);
            if let Err(error) = write!(io::stderr().lock(), "{prompt}") {
                eprintln!("wbash: cannot write prompt: {error}");
                return 1;
            }
            match read_line() {
                Ok(Some(line)) => {
                    source.push('\n');
                    source.push_str(line.trim_end_matches(['\r', '\n']));
                }
                Ok(None) => {
                    eprintln!("wbash: {error}");
                    status = 2;
                    incomplete = true;
                    break;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                    eprintln!();
                    status = 130;
                    incomplete = true;
                    break;
                }
                Err(error) => {
                    eprintln!("wbash: cannot read here-document: {error}");
                    return 1;
                }
            }
        }
        if incomplete {
            continue;
        }
        if !source.trim().is_empty() {
            state.interactive_commands += 1;
        }
        let result = if source.is_empty() {
            let commands = shell::commands_with_extglob(
                &crate::shell_text::encode(":"),
                &Aliases::default(),
                state.shopt_enabled("extglob"),
            )
            .unwrap_or_default();
            pipeline::run(commands, status, state, pipeline::RunMode::Interactive, 0)
        } else {
            let expansion = match expand_history_line(&source, state) {
                Ok(expansion) => expansion,
                Err(event) => {
                    state.history.record_script_command(
                        &source,
                        state.shopt_enabled("cmdhist"),
                        state.shopt_enabled("lithist"),
                    );
                    eprintln!("wbash: {event}: event not found");
                    #[cfg(windows)]
                    if state.shopt_enabled("histreedit") {
                        pending_edit = Some(source);
                        continue;
                    }
                    status = 1;
                    continue;
                }
            };
            if expansion.expanded && state.shopt_enabled("histverify") {
                #[cfg(windows)]
                {
                    pending_edit = Some(expansion.command);
                    continue;
                }
            }
            execute_expanded_line(&expansion.command, status, state)
        };
        status = result.status;
        #[cfg(windows)]
        if state.shopt_enabled("checkwinsize")
            && let Ok((columns, lines)) = editor.window_size()
        {
            let _ = state.assign("COLUMNS", &columns.to_string());
            let _ = state.assign("LINES", &lines.to_string());
        }
        state.notify_background_jobs(&mut io::stderr().lock());
        if result.exit {
            return status;
        }
        if children::interrupted() {
            eprintln!();
        }
    }
}

pub fn execute(source: &str, status: i32, state: &mut ShellState) -> i32 {
    state.initialize_bash(None);
    run_parsed(
        shell::commands_with_extglob(
            &crate::shell_text::encode(source),
            &Aliases::default(),
            state.shopt_enabled("extglob"),
        ),
        status,
        state,
        0,
        pipeline::RunMode::CommandString,
        None,
    )
}

pub fn execute_noninteractive(
    source: &str,
    state: &mut ShellState,
    command_string: bool,
    source_name: Option<&std::ffi::OsStr>,
) -> i32 {
    state.initialize_bash(source_name);
    let mode = if command_string {
        pipeline::RunMode::CommandString
    } else {
        pipeline::RunMode::Script
    };
    pipeline::run_script(
        &crate::shell_text::encode(source),
        0,
        state,
        mode,
        0,
        source_name,
    )
}

pub fn substitute(
    source: &str,
    status: i32,
    state: &mut ShellState,
    loop_depth: usize,
    first_line: usize,
    source_name: Option<&std::ffi::OsStr>,
) -> i32 {
    shell::set_parser_options(state.posix, state.shopt_enabled("extquote"));
    let commands =
        shell::substitution_commands(source, &state.aliases, state.shopt_enabled("extglob"));
    if let Some(name) = source_name {
        return match commands {
            Ok(commands) => {
                pipeline::run_at(
                    commands,
                    status,
                    state,
                    pipeline::RunMode::Worker,
                    loop_depth,
                    first_line,
                    Some((name.to_owned(), 1, true)),
                )
                .status
            }
            Err(error) => {
                eprintln!("wbash: {error}");
                2
            }
        };
    }
    run_parsed(
        commands,
        status,
        state,
        loop_depth,
        pipeline::RunMode::Worker,
        Some(first_line),
    )
}

pub fn execute_session(source: &str) -> i32 {
    let mut state = ShellState::default();
    state.initialize_bash(None);
    let mut status = 0;
    for line in source.lines() {
        let outcome = execute_line(line, status, &mut state);
        status = outcome.status;
        if outcome.exit {
            break;
        }
    }
    status
}

fn execute_line(source: &str, status: i32, state: &mut ShellState) -> pipeline::Outcome {
    let source = match expand_history_line(source, state) {
        Ok(expansion) => expansion.command,
        Err(event) => {
            state.history.record_script_command(
                source,
                state.shopt_enabled("cmdhist"),
                state.shopt_enabled("lithist"),
            );
            eprintln!("wbash: {event}: event not found");
            return pipeline::Outcome {
                status: 1,
                exit: false,
            };
        }
    };
    execute_expanded_line(&source, status, state)
}

fn expand_history_line(
    source: &str,
    state: &mut ShellState,
) -> Result<crate::history::HistoryExpansion, String> {
    state.history.expand_command_with_posix(source, state.posix)
}

fn execute_expanded_line(source: &str, status: i32, state: &mut ShellState) -> pipeline::Outcome {
    state.history.record_script_command(
        source,
        state.shopt_enabled("cmdhist"),
        state.shopt_enabled("lithist"),
    );
    if !state.shopt.contains("expand_aliases") && !state.disabled_shopt.contains("expand_aliases") {
        state.shopt.insert("expand_aliases".to_owned());
    }
    let no_aliases = Aliases::default();
    let aliases = if state.shopt_enabled("expand_aliases") {
        &state.aliases
    } else {
        &no_aliases
    };
    let status = match shell::commands_with_extglob(
        &crate::shell_text::encode(source),
        aliases,
        state.shopt_enabled("extglob"),
    ) {
        Ok(commands) if commands.is_empty() => status,
        Ok(commands) => {
            let outcome = pipeline::run(commands, status, state, pipeline::RunMode::Interactive, 0);
            state.history.cancel_record_suppression();
            return outcome;
        }
        Err(error) => {
            eprintln!("wbash: {error}");
            2
        }
    };
    pipeline::Outcome {
        status,
        exit: false,
    }
}

fn run_parsed(
    commands: Result<Vec<shell::Pipeline>, &'static str>,
    status: i32,
    state: &mut ShellState,
    loop_depth: usize,
    mode: pipeline::RunMode,
    first_line: Option<usize>,
) -> i32 {
    match commands {
        Ok(commands) => match first_line {
            Some(first_line) => {
                pipeline::run_at(commands, status, state, mode, loop_depth, first_line, None).status
            }
            None => pipeline::run(commands, status, state, mode, loop_depth).status,
        },
        Err(error) => {
            eprintln!("wbash: {error}");
            2
        }
    }
}

#[cfg(windows)]
fn read_line() -> io::Result<Option<String>> {
    use std::ptr::null;
    use windows_sys::Win32::Foundation::{ERROR_OPERATION_ABORTED, GetLastError, SetLastError};
    use windows_sys::Win32::System::Console::{GetStdHandle, ReadConsoleW, STD_INPUT_HANDLE};

    const CTRL_Z: u16 = 0x1a;
    let input = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    let mut buffer = [0u16; 1024];
    let mut line = Vec::new();
    loop {
        let mut count = 0;
        let (read, error) = unsafe {
            SetLastError(0);
            let read = ReadConsoleW(
                input,
                buffer.as_mut_ptr().cast(),
                buffer.len() as u32,
                &mut count,
                null(),
            );
            (read, GetLastError())
        };
        if error == ERROR_OPERATION_ABORTED {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if read == 0 {
            return Err(io::Error::from_raw_os_error(error as i32));
        }
        line.extend_from_slice(&buffer[..count as usize]);
        if count == 0 || line.ends_with(&[u16::from(b'\n')]) {
            break;
        }
    }
    if line.is_empty() || line.first() == Some(&CTRL_Z) {
        Ok(None)
    } else {
        String::from_utf16(&line)
            .map(Some)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    }
}

#[cfg(not(windows))]
fn read_line() -> io::Result<Option<String>> {
    let mut line = String::new();
    io::stdin()
        .read_line(&mut line)
        .map(|count| (count != 0).then_some(line))
}
