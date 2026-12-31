use crate::external::search;
use std::ffi::OsString;
use std::io::{Read, Write};

pub fn which(
    arguments: &[OsString],
    _: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let mut all = false;
    let mut commands = Vec::new();
    let mut options = true;
    for argument in arguments {
        match argument.to_str() {
            Some("--") if options => options = false,
            Some("-a" | "--all") if options => all = true,
            Some("--help") if options => {
                return i32::from(writeln!(output, "Usage: which [-a|--all] PROGRAM...").is_err());
            }
            Some(flag) if options && flag.starts_with('-') => {
                let _ = writeln!(errors, "which: unsupported option {flag}");
                return 1;
            }
            _ => commands.push(argument),
        }
    }
    if commands.is_empty() {
        let _ = writeln!(errors, "Usage: which [-a|--all] PROGRAM...");
        return 1;
    }

    let mut status = 0;
    for command in commands {
        match search(command, all) {
            Ok(paths) => {
                for path in paths {
                    if writeln!(output, "{}", path.display()).is_err() {
                        return 1;
                    }
                }
            }
            Err(error) => {
                let _ = writeln!(errors, "which: {error}");
                status += 1;
            }
        }
    }
    status
}
