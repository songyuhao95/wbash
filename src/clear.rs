use std::ffi::OsString;
use std::io::{Read, Write};

#[cfg(windows)]
use windows_sys::Win32::System::Console::{
    ENABLE_PROCESSED_OUTPUT, ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, GetStdHandle,
    STD_OUTPUT_HANDLE, SetConsoleMode,
};

const HELP: &str = "clear - clear the terminal display\n\nUsage: clear [OPTION]\n\nClear the visible screen and, when supported, the terminal scrollback.\nOutput is a Windows Terminal compatible ANSI escape sequence.\n\n  -x             keep the scrollback buffer\n  -V, --version  display version information\n      --help     display this help\n\nExamples\n  clear\n  clear -x\n";

pub fn clear(
    arguments: &[OsString],
    _input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let mut scrollback = true;
    for argument in arguments {
        match argument.to_str() {
            Some("--help") => {
                return if output.write_all(HELP.as_bytes()).is_ok() {
                    0
                } else {
                    1
                };
            }
            Some("-V" | "--version") => {
                return if writeln!(output, "clear (wbash) {}", env!("CARGO_PKG_VERSION")).is_ok() {
                    0
                } else {
                    1
                };
            }
            Some("-x") => scrollback = false,
            _ => {
                let _ = writeln!(
                    errors,
                    "clear: invalid option or operand '{}'; try 'clear --help'",
                    argument.to_string_lossy()
                );
                return 2;
            }
        }
    }
    #[cfg(windows)]
    let console = match enable_terminal_output() {
        Ok(console) => console,
        Err(error) => {
            let _ = writeln!(errors, "clear: {error}");
            return 1;
        }
    };
    let sequence = if scrollback {
        b"\x1b[H\x1b[2J\x1b[3J".as_slice()
    } else {
        b"\x1b[H\x1b[2J".as_slice()
    };
    let result = output.write_all(sequence).and_then(|()| output.flush());
    #[cfg(windows)]
    if let Some((handle, mode)) = console {
        unsafe {
            SetConsoleMode(handle, mode);
        }
    }
    match result {
        Ok(()) => 0,
        Err(error) => {
            let _ = writeln!(errors, "clear: {error}");
            1
        }
    }
}

#[cfg(windows)]
fn enable_terminal_output() -> std::io::Result<Option<(windows_sys::Win32::Foundation::HANDLE, u32)>>
{
    let handle = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
    let mut mode = 0;
    if unsafe { GetConsoleMode(handle, &mut mode) } == 0 {
        return Ok(None);
    }
    let enabled = mode | ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING;
    if enabled == mode {
        return Ok(None);
    }
    if unsafe { SetConsoleMode(handle, enabled) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(Some((handle, mode)))
}
