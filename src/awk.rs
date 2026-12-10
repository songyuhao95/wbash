use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{BufRead, BufReader, Cursor, Read, Write};

use awk_rs::{Interpreter, Lexer, Parser, Token, TokenKind};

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
    let mut parser = Parser::new(normalize_parenthesized_printf(tokens));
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

/// GNU awk also accepts `printf(format, arg, ...)` written with a
/// function-call style parenthesis pair. The POSIX statement form is
/// `printf format, arg, ...`, so drop the two parentheses that wrap the
/// whole argument list and let the parser read the remaining tokens.
fn normalize_parenthesized_printf(tokens: Vec<Token>) -> Vec<Token> {
    let mut normalized = Vec::with_capacity(tokens.len());
    let mut index = 0;
    while index < tokens.len() {
        let parenthesized = matches!(tokens[index].kind, TokenKind::Printf)
            && tokens
                .get(index + 1)
                .is_some_and(|token| token.kind == TokenKind::LeftParen);
        if !parenthesized {
            normalized.push(tokens[index].clone());
            index += 1;
            continue;
        }
        let mut depth = 0;
        let mut close = None;
        for (offset, token) in tokens[index + 1..].iter().enumerate() {
            match token.kind {
                TokenKind::LeftParen => depth += 1,
                TokenKind::RightParen => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(index + 1 + offset);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(close) = close else {
            normalized.extend(tokens[index..].iter().cloned());
            break;
        };
        normalized.push(tokens[index].clone());
        normalized.extend(tokens[index + 2..close].iter().cloned());
        index = close + 1;
    }
    normalized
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
