use crate::files::windows_path;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read, Write};

#[derive(Clone, Copy)]
enum Algorithm {
    Bsd,
    SysV,
}

pub fn sum(
    arguments: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let (algorithm, operands) = match sum_options(arguments) {
        Ok(options) => options,
        Err(option) => {
            let _ = writeln!(
                errors,
                "sum: unsupported option {}",
                option.to_string_lossy()
            );
            return 1;
        }
    };
    let print_names =
        operands.len() > 1 || !operands.is_empty() && matches!(algorithm, Algorithm::SysV);
    let operands = if operands.is_empty() {
        vec![OsStr::new("-")]
    } else {
        operands
    };
    let mut status = 0;
    for operand in operands {
        let result = if operand == "-" {
            measure(input, algorithm)
        } else {
            File::open(windows_path(operand)).and_then(|mut file| measure(&mut file, algorithm))
        };
        let result = result.and_then(|(checksum, blocks)| {
            match algorithm {
                Algorithm::Bsd => write!(output, "{checksum:05} {blocks:5}")?,
                Algorithm::SysV => write!(output, "{checksum} {blocks}")?,
            }
            if print_names {
                write!(output, " {}", operand.to_string_lossy())?;
            }
            writeln!(output)
        });
        if let Err(error) = result {
            if error.kind() == io::ErrorKind::BrokenPipe {
                return status;
            }
            let _ = writeln!(errors, "sum: {}: {error}", operand.to_string_lossy());
            status = 1;
        }
    }
    status
}

fn sum_options(arguments: &[OsString]) -> Result<(Algorithm, Vec<&OsStr>), &OsStr> {
    let mut algorithm = Algorithm::Bsd;
    let mut parse_options = true;
    let mut operands = Vec::new();
    for argument in arguments.iter().map(OsString::as_os_str) {
        if parse_options && argument == "--" {
            parse_options = false;
        } else if parse_options && argument == "--sysv" {
            algorithm = Algorithm::SysV;
        } else if parse_options && argument != "-" && argument.as_encoded_bytes().starts_with(b"-")
        {
            for &flag in &argument.as_encoded_bytes()[1..] {
                algorithm = match flag {
                    b'r' => Algorithm::Bsd,
                    b's' => Algorithm::SysV,
                    _ => return Err(argument),
                };
            }
        } else {
            operands.push(argument);
        }
    }
    Ok((algorithm, operands))
}

fn measure(input: &mut dyn Read, algorithm: Algorithm) -> io::Result<(u16, u64)> {
    let mut buffer = [0; 8192];
    let mut bytes = 0;
    let mut bsd = 0u16;
    let mut sysv = 0u32;
    loop {
        let count = match input.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        bytes += count as u64;
        match algorithm {
            Algorithm::Bsd => {
                for &byte in &buffer[..count] {
                    bsd = bsd.rotate_right(1).wrapping_add(u16::from(byte));
                }
            }
            Algorithm::SysV => {
                for &byte in &buffer[..count] {
                    sysv = sysv.wrapping_add(u32::from(byte));
                }
            }
        }
    }
    match algorithm {
        Algorithm::Bsd => Ok((bsd, bytes.div_ceil(1024))),
        Algorithm::SysV => {
            let folded = (sysv & 0xffff) + (sysv >> 16);
            Ok((
                ((folded & 0xffff) + (folded >> 16)) as u16,
                bytes.div_ceil(512),
            ))
        }
    }
}
