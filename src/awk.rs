use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{BufRead, BufReader, Cursor, Read, Write};

use awk_rs::{Interpreter, Lexer, Parser};

use crate::files::windows_path;

pub fn awk(
    arguments: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let (field_separator, program, files) = match parse_arguments(arguments) {
        Ok(invocation) => invocation,
        Err(message) => {
            let _ = writeln!(errors, "awk: {message}");
            return 2;
        }
    };
    let Some(program) = program.to_str() else {
        let _ = writeln!(errors, "awk: program must be valid UTF-8");
        return 2;
    };
    let mut lexer = Lexer::new(program);
    let tokens = match lexer.tokenize() {
        Ok(tokens) => tokens,
        Err(error) => {
            let _ = writeln!(errors, "awk: {error}");
            return 2;
        }
    };
    let mut parser = Parser::new(tokens);
    let program = match parser.parse() {
        Ok(program) => program,
        Err(error) => {
            let _ = writeln!(errors, "awk: {error}");
            return 2;
        }
    };

    let mut stdin_reader: Option<Box<dyn BufRead + '_>> = Some(Box::new(BufReader::new(input)));
    let mut inputs: Vec<Box<dyn BufRead + '_>> = Vec::new();
    let mut filenames = Vec::new();
    let mut status = 0;
    if files.is_empty() {
        inputs.push(stdin_reader.take().unwrap());
        filenames.push(String::new());
    } else {
        let mut stdin_consumed = false;
        for file in files {
            if file == "-" {
                if stdin_consumed {
                    inputs.push(Box::new(BufReader::new(Cursor::new(Vec::<u8>::new()))));
                } else {
                    stdin_consumed = true;
                    inputs.push(stdin_reader.take().unwrap());
                }
                filenames.push("-".to_string());
                continue;
            }
            match File::open(windows_path(file)) {
                Ok(file_handle) => {
                    inputs.push(Box::new(BufReader::new(file_handle)));
                    filenames.push(file.to_string_lossy().into_owned());
                }
                Err(error) => {
                    let _ = writeln!(errors, "awk: {}: {error}", file.to_string_lossy());
                    status = 2;
                }
            }
        }
    }

    let mut interpreter = Interpreter::new(&program);
    if let Some(field_separator) = field_separator {
        interpreter.set_fs(field_separator);
    }
    interpreter.set_filenames(filenames);
    let mut writer = output;
    match interpreter.run(inputs, &mut writer) {
        Ok(exit_code) if status == 0 => exit_code,
        Ok(_) => status,
        Err(error) => {
            let _ = writeln!(errors, "awk: {error}");
            2
        }
    }
}

fn parse_arguments(
    arguments: &[OsString],
) -> Result<(Option<&str>, &OsStr, &[OsString]), &'static str> {
    let mut field_separator = None;
    let mut index = 0;
    while let Some(argument) = arguments.get(index) {
        if argument == "--" {
            index += 1;
            break;
        }
        if argument == "-F" {
            let Some(value) = arguments.get(index + 1) else {
                return Err("option -F requires a field separator");
            };
            field_separator = Some(
                value
                    .to_str()
                    .ok_or("field separator must be valid UTF-8")?,
            );
            index += 2;
            continue;
        }
        if let Some(value) = argument.to_str().and_then(|value| value.strip_prefix("-F")) {
            field_separator = Some(value);
            index += 1;
            continue;
        }
        if argument.as_encoded_bytes().starts_with(b"-") {
            return Err("unsupported option");
        }
        break;
    }

    let Some(program) = arguments.get(index) else {
        return Err("usage: awk [-F separator] program [file ...]");
    };
    Ok((field_separator, program, &arguments[index + 1..]))
}
