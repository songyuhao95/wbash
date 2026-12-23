use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{self, IsTerminal, Read, Write};
use std::os::windows::io::AsHandle;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use windows_sys::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS,
};

const HELP: &str = "nohup - run a command detached from the Windows console\n\nUsage: nohup [--] COMMAND [ARG]...\n\nRun COMMAND and wait for it to finish. The child has no console and may\ncontinue after wbash exits. Redirected streams are kept. If standard input\nis a terminal it is made unreadable. If standard output is a terminal,\noutput is appended to nohup.out, or to a file in HOME if that fails.\nTerminal standard error is redirected to the command's standard output.\n\n      --help     display this help\n      --version  display version information\n\nWindows job policies may prevent a child from leaving an enclosing job.\nIn that case nohup warns and runs it in the available job.\n\nExamples\n  nohup my-program.exe >log.txt 2>&1 &\n  nohup printf '%s\\n' ready\n";

pub fn nohup(
    arguments: &[OsString],
    _input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let mut arguments = arguments;
    if let Some(first) = arguments.first() {
        if first == "--help" {
            return i32::from(output.write_all(HELP.as_bytes()).is_err());
        }
        if first == "--version" {
            return i32::from(
                writeln!(output, "nohup (wbash) {}", env!("CARGO_PKG_VERSION")).is_err(),
            );
        }
        if first == "--" {
            arguments = &arguments[1..];
        } else if first.to_string_lossy().starts_with('-') && first != "-" {
            let _ = writeln!(
                errors,
                "nohup: unknown option '{}'; try 'nohup --help'",
                first.to_string_lossy()
            );
            return 125;
        }
    }
    let Some((program, operands)) = arguments.split_first() else {
        let _ = writeln!(errors, "nohup: missing command; try 'nohup --help'");
        return 125;
    };
    let (executable, operands) = match crate::external::resolve(program) {
        Ok(path) => (path, operands.to_vec()),
        Err(error) => {
            let name = program.to_str().filter(|name| {
                crate::builtin(name).is_some()
                    || crate::grep::handles(name)
                    || crate::upstream::resolve(name).is_some()
            });
            let Some(name) = name else {
                let _ = writeln!(
                    errors,
                    "nohup: failed to run '{}': {error}",
                    program.to_string_lossy()
                );
                return if error.kind() == io::ErrorKind::NotFound {
                    127
                } else {
                    126
                };
            };
            let executable = match std::env::current_exe() {
                Ok(path) => path,
                Err(error) => {
                    let _ = writeln!(errors, "nohup: {error}");
                    return 125;
                }
            };
            let operands = ["--wbash-run-builtin".into(), name.into()]
                .into_iter()
                .chain(operands.iter().cloned())
                .collect();
            (executable, operands)
        }
    };
    let input_terminal = io::stdin().is_terminal();
    let output_terminal = io::stdout().is_terminal();
    let error_terminal = io::stderr().is_terminal();
    let output_file = if output_terminal {
        match open_output() {
            Ok((file, path)) => {
                let _ = writeln!(
                    errors,
                    "nohup: {}appending output to '{}'",
                    if input_terminal {
                        "ignoring input and "
                    } else {
                        ""
                    },
                    path.display()
                );
                Some(file)
            }
            Err(error) => {
                let _ = writeln!(errors, "nohup: cannot open nohup.out: {error}");
                return 125;
            }
        }
    } else {
        if input_terminal || error_terminal {
            let _ = writeln!(
                errors,
                "nohup: {}{}",
                if input_terminal { "ignoring input" } else { "" },
                if error_terminal {
                    if input_terminal {
                        " and redirecting stderr to stdout"
                    } else {
                        "redirecting stderr to stdout"
                    }
                } else {
                    ""
                }
            );
        }
        None
    };
    let input = if input_terminal {
        match OpenOptions::new().write(true).open("NUL") {
            Ok(file) => Stdio::from(file),
            Err(error) => {
                let _ = writeln!(errors, "nohup: cannot redirect input: {error}");
                return 125;
            }
        }
    } else {
        Stdio::inherit()
    };
    let (stdout, stderr) = match redirect_output(output_file, error_terminal) {
        Ok(streams) => streams,
        Err(error) => {
            let _ = writeln!(errors, "nohup: cannot redirect output: {error}");
            return 125;
        }
    };
    let mut command = Command::new(executable);
    command
        .args(operands)
        .stdin(input)
        .stdout(stdout)
        .stderr(stderr);
    let flags = CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS;
    command.creation_flags(flags | CREATE_BREAKAWAY_FROM_JOB);
    let child = match command.spawn() {
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            let _ = writeln!(
                errors,
                "nohup: enclosing Windows job prevents breakaway; running within that job"
            );
            command.creation_flags(flags).spawn()
        }
        result => result,
    };
    match child.and_then(|mut child| child.wait()) {
        Ok(status) => status.code().unwrap_or(1),
        Err(error) => {
            let _ = writeln!(
                errors,
                "nohup: failed to run '{}': {error}",
                program.to_string_lossy()
            );
            126
        }
    }
}

fn open_output() -> io::Result<(File, PathBuf)> {
    let local = PathBuf::from("nohup.out");
    let open = |path: &PathBuf| OpenOptions::new().create(true).append(true).open(path);
    match open(&local) {
        Ok(file) => Ok((file, local)),
        Err(error) => {
            let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
            let Some(home) = home else { return Err(error) };
            let path = PathBuf::from(home).join("nohup.out");
            open(&path).map(|file| (file, path))
        }
    }
}

fn redirect_output(file: Option<File>, error_terminal: bool) -> io::Result<(Stdio, Stdio)> {
    let stderr = if error_terminal {
        if let Some(file) = &file {
            Stdio::from(file.try_clone()?)
        } else {
            Stdio::from(io::stdout().as_handle().try_clone_to_owned()?)
        }
    } else {
        Stdio::inherit()
    };
    let stdout = file.map_or_else(Stdio::inherit, Stdio::from);
    Ok((stdout, stderr))
}
