use crate::files::windows_path;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};

pub fn rev(
    arguments: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let mut files = Vec::new();
    let mut parse_options = true;
    for argument in arguments {
        match argument.to_str() {
            Some("--") if parse_options => parse_options = false,
            Some("-h" | "--help") if parse_options => {
                return i32::from(
                    writeln!(
                        output,
                        "Usage: rev [options] [file ...]\n\nReverse lines characterwise."
                    )
                    .is_err(),
                );
            }
            Some(option) if parse_options && option.starts_with('-') && option != "-" => {
                let _ = writeln!(errors, "rev: unsupported option {option}");
                return 1;
            }
            _ => files.push(Some(argument)),
        }
    }

    if files.is_empty() {
        files.push(None);
    }
    let mut status = 0;
    for file in files {
        let result = if let Some(file) = file {
            File::open(windows_path(file))
                .and_then(|reader| reverse_lines(BufReader::new(reader), output))
        } else {
            reverse_lines(BufReader::new(&mut *input), output)
        };
        if let Err(error) = result {
            if error.kind() == io::ErrorKind::BrokenPipe {
                return status;
            }
            let name = file.map_or("stdin".into(), |file| file.to_string_lossy());
            let _ = writeln!(errors, "rev: {name}: {error}");
            status = 1;
        }
    }
    status
}

fn reverse_lines(mut input: impl BufRead, output: &mut dyn Write) -> io::Result<()> {
    let mut bytes = Vec::new();
    let mut reversed = String::new();
    while input.read_until(b'\n', &mut bytes)? != 0 {
        let line = std::str::from_utf8(bytes.strip_suffix(b"\n").unwrap_or(&bytes))
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        reversed.extend(line.chars().rev());
        if bytes.last() == Some(&b'\n') {
            reversed.push('\n');
        }
        output.write_all(reversed.as_bytes())?;
        reversed.clear();
        bytes.clear();
    }
    Ok(())
}
