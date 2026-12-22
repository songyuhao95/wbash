use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, IsTerminal, Read, Write};

use crate::files::windows_path;

pub fn more(arguments: std::vec::IntoIter<OsString>) -> i32 {
    let output = io::stdout();
    let arguments = arguments.as_slice();
    if let Some(flag) = arguments.get(1) {
        if flag == "--help" {
            return uu_more::uumain(arguments.iter().cloned());
        }
        if flag == "--version" || flag == "-V" {
            return uu_more::uumain(["more".into(), "--version".into()].into_iter());
        }
    }
    let options = match MoreOptions::parse(&arguments[1..]) {
        Ok(options) => options,
        Err(option) => {
            eprintln!("more: unknown option -{option}\nTry 'more --help' for more information.");
            return 1;
        }
    };
    if output.is_terminal() {
        return uu_more::uumain(options.interactive_arguments().into_iter());
    }
    match options.write(&mut output.lock()) {
        Ok(()) => 0,
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => 0,
        Err(error) => {
            eprintln!("more: {error}");
            1
        }
    }
}

pub fn zmore(arguments: std::vec::IntoIter<OsString>) -> i32 {
    let mut files = arguments.as_slice().get(1..).unwrap_or_default();
    match files.first().and_then(|name| name.to_str()) {
        Some("--help") => {
            println!("Usage: zmore [FILE]...");
            return 0;
        }
        Some("--version") => {
            println!("zmore (wbash {})", env!("CARGO_PKG_VERSION"));
            return 0;
        }
        Some("--") => files = &files[1..],
        Some(option) if option.starts_with('-') && option != "-" => {
            eprintln!("zmore: {option}: unknown option; try 'zmore --help' for help");
            return 1;
        }
        _ => {}
    }
    let stdin = [OsString::from("-")];
    if files.is_empty() {
        files = &stdin;
    }
    let output = io::stdout();
    let result = if output.is_terminal() {
        crate::less::zmore_console(files)
    } else {
        copy_compressed(files, &mut output.lock())
    };
    match result {
        Ok(()) => 0,
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => 0,
        Err(error) => {
            eprintln!("zmore: {error}");
            1
        }
    }
}

fn copy_compressed(files: &[OsString], output: &mut dyn Write) -> io::Result<()> {
    for file in files {
        let name = file.to_string_lossy();
        if files.len() > 1 {
            writeln!(output, "::::::::::::::\n{name}\n::::::::::::::")?;
        }
        let mut decoded = match compressed_source(file)
            .and_then(|source| crate::compression::decoder(source, true))
        {
            Ok(decoded) => decoded,
            Err(error) => {
                writeln!(output, "gzip: {name}: {error}")?;
                continue;
            }
        };
        if let Err(error) = io::copy(&mut decoded, output) {
            if error.kind() == io::ErrorKind::BrokenPipe {
                return Err(error);
            }
            writeln!(output, "gzip: {name}: {error}")?;
        }
    }
    Ok(())
}

fn compressed_source(file: &OsString) -> io::Result<Box<dyn Read>> {
    if file == "-" {
        return Ok(Box::new(io::stdin()));
    }
    let mut path = windows_path(file);
    let source = match File::open(&path) {
        Err(error)
            if error.kind() == io::ErrorKind::NotFound
                && !path.extension().is_some_and(|ext| ext == "gz") =>
        {
            path.as_mut_os_string().push(".gz");
            File::open(path)?
        }
        source => source?,
    };
    Ok(Box::new(source))
}

#[derive(Default)]
struct MoreOptions<'a> {
    squeeze: bool,
    page_lines: Option<usize>,
    interactive_flags: Vec<char>,
    skip_lines: usize,
    search: Option<&'a str>,
    files: &'a [OsString],
}

impl<'a> MoreOptions<'a> {
    fn parse(mut arguments: &'a [OsString]) -> Result<Self, String> {
        let mut options = Self::default();
        while let [argument, rest @ ..] = arguments {
            let Some(text) = argument.to_str() else {
                break;
            };
            if text == "--" {
                arguments = rest;
                break;
            }
            if let Some(flags) = text.strip_prefix('-') {
                let mut flags_iter = flags.char_indices().peekable();
                while let Some((position, flag)) = flags_iter.next() {
                    match flag {
                        's' => options.squeeze = true,
                        'c' | 'd' | 'f' | 'l' | 'p' | 'u' => options.interactive_flags.push(flag),
                        '0'..='9' => {
                            while flags_iter
                                .peek()
                                .is_some_and(|(_, next)| next.is_ascii_digit())
                            {
                                flags_iter.next();
                            }
                            let end = flags_iter
                                .peek()
                                .map_or(flags.len(), |(position, _)| *position);
                            options.page_lines = flags[position..end].parse().ok();
                        }
                        '-' => (),
                        _ => return Err(flags[position..].to_owned()),
                    }
                }
            } else if let Some(pattern) = text.strip_prefix("+/") {
                options.search = Some(pattern);
            } else if let Some(line) = text
                .strip_prefix('+')
                .and_then(|line| line.parse::<usize>().ok())
            {
                options.skip_lines = line.saturating_sub(1);
            } else {
                break;
            }
            arguments = rest;
        }
        options.files = arguments;
        Ok(options)
    }

    fn interactive_arguments(&self) -> Vec<OsString> {
        let mut arguments = vec!["more".into()];
        arguments.extend(
            self.interactive_flags
                .iter()
                .map(|flag| format!("-{flag}").into()),
        );
        if self.squeeze {
            arguments.push("-s".into());
        }
        if let Some(lines) = self.page_lines {
            arguments.extend(["-n".into(), lines.to_string().into()]);
        }
        if let Some(pattern) = self.search {
            arguments.extend(["-P".into(), pattern.into()]);
        } else if self.skip_lines != 0 {
            arguments.extend(["-F".into(), (self.skip_lines + 1).to_string().into()]);
        }
        if !self.files.is_empty() {
            arguments.push("--".into());
            arguments.extend_from_slice(self.files);
        }
        arguments
    }

    fn write(&self, output: &mut dyn Write) -> io::Result<()> {
        let input = io::stdin();
        let mut stdin_has_data = false;
        if !input.is_terminal() {
            let mut input = input.lock();
            stdin_has_data = !input.fill_buf()?.is_empty();
            io::copy(&mut input, output)?;
        }
        for (index, file) in self.files.iter().enumerate() {
            let path = windows_path(file);
            let name = file.to_string_lossy();
            match fs::metadata(&path) {
                Ok(metadata) if metadata.is_dir() => {
                    writeln!(output, "\n*** {name}: directory ***\n")?;
                    continue;
                }
                Err(error) => {
                    let message = if error.kind() == io::ErrorKind::NotFound {
                        "No such file or directory".to_owned()
                    } else {
                        error.to_string()
                    };
                    eprintln!("more: stat of {name} failed: {message}");
                    continue;
                }
                Ok(_) => (),
            }
            let mut input = match File::open(path) {
                Ok(file) => BufReader::new(file),
                Err(error) => {
                    eprintln!("more: {name}: {error}");
                    continue;
                }
            };
            if index == 0 && !stdin_has_data {
                if let Some(pattern) = self.search {
                    search(&mut input, output, pattern)?;
                } else {
                    let mut line = Vec::new();
                    for _ in 0..self.skip_lines {
                        line.clear();
                        if input.read_until(b'\n', &mut line)? == 0 {
                            break;
                        }
                    }
                }
            }
            if stdin_has_data || self.files.len() > 1 {
                writeln!(output, "::::::::::::::\n{name}\n::::::::::::::")?;
            }
            io::copy(&mut input, output)?;
        }
        Ok(())
    }
}

fn search(input: &mut BufReader<File>, output: &mut dyn Write, pattern: &str) -> io::Result<()> {
    use std::io::{Seek, SeekFrom};

    let expression =
        crate::regex_tools::compile_pattern(pattern, false, false).map_err(io::Error::other)?;
    let mut line = Vec::new();
    let mut positions = [0; 3];
    let mut count = 0;
    loop {
        positions[count % positions.len()] = input.stream_position()?;
        line.clear();
        if input.read_until(b'\n', &mut line)? == 0 {
            write!(output, "\rPattern not found")?;
            input.rewind()?;
            return Ok(());
        }
        if expression
            .is_match(line.strip_suffix(b"\n").unwrap_or(&line))
            .map_err(io::Error::other)?
        {
            if count > 1 {
                write!(output, "\n...skipping\n")?;
            }
            input.seek(SeekFrom::Start(
                positions[count.saturating_sub(2) % positions.len()],
            ))?;
            return Ok(());
        }
        count += 1;
    }
}
