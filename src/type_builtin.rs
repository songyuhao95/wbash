use crate::aliases::Aliases;
use crate::command_cache::CommandCache;
use crate::shell_state::{ShellFunction, has_session_builtin};
use crate::{external, has_utility};
use std::collections::{BTreeSet, HashMap};
use std::ffi::{OsStr, OsString};
use std::io::{self, Write};
use std::path::Path;

const DEFAULT_COMMAND_PATH: &str = "/usr/local/bin:/usr/GNU/bin:/usr/bin:/bin:.";

#[derive(Clone, Copy, Default)]
enum Output {
    #[default]
    Description,
    Kind,
    Path,
}

#[derive(Default)]
struct Options {
    all: bool,
    force_path: bool,
    mode: Output,
}

enum Command<'a> {
    Alias(&'a str),
    Function(&'a ShellFunction),
    Keyword,
    Builtin,
    Utility,
    File(&'a Path),
    Hashed(&'a Path),
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_with_disabled_and_path(
    arguments: &[OsString],
    aliases: &Aliases,
    functions: &HashMap<String, ShellFunction>,
    hashed: &mut CommandCache,
    output: &mut dyn Write,
    errors: &mut dyn Write,
    location: Option<(&OsStr, usize)>,
    disabled_builtins: &BTreeSet<String>,
    path_variable: Option<&OsStr>,
) -> i32 {
    let (options, arguments) = match options(arguments) {
        Ok(parsed) => parsed,
        Err(option) => {
            write_type_diagnostic(
                errors,
                location,
                format_args!("type: -{option}: invalid option"),
            );
            let _ = writeln!(errors, "type: usage: type [-afptP] name [name ...]");
            return 2;
        }
    };
    let mut status = 0;
    for name in arguments {
        match show(
            name,
            aliases,
            functions,
            hashed,
            &options,
            output,
            disabled_builtins,
            path_variable,
        ) {
            Ok(true) => {}
            Ok(false) => {
                if matches!(options.mode, Output::Description) && !options.force_path {
                    write_type_diagnostic(
                        errors,
                        location,
                        format_args!("type: {}: not found", name.to_string_lossy()),
                    );
                }
                status = 1;
            }
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => return status,
            Err(error) => {
                write_type_diagnostic(errors, location, format_args!("type: {error}"));
                return 1;
            }
        }
    }
    status
}

fn write_type_diagnostic(
    errors: &mut dyn Write,
    location: Option<(&OsStr, usize)>,
    message: std::fmt::Arguments<'_>,
) {
    if let Some((name, line)) = location {
        let _ = writeln!(
            errors,
            "{}: line {line}: {message}",
            crate::shell_text::to_native(name).to_string_lossy()
        );
    } else {
        let _ = writeln!(errors, "wbash: {message}");
    }
}

fn options(mut arguments: &[OsString]) -> Result<(Options, &[OsString]), char> {
    let mut options = Options::default();
    while let [first, rest @ ..] = arguments {
        if first == "--" {
            arguments = rest;
            break;
        }
        let Some(flags) = first
            .to_str()
            .and_then(|first| first.strip_prefix('-'))
            .filter(|flags| !flags.is_empty())
        else {
            break;
        };
        for flag in flags.chars() {
            match flag {
                'a' => options.all = true,
                'f' => {}
                'p' => options.mode = Output::Path,
                't' if !matches!(options.mode, Output::Path) => options.mode = Output::Kind,
                't' => {}
                'P' => options.force_path = true,
                _ => return Err(flag),
            }
        }
        arguments = rest;
    }
    Ok((options, arguments))
}

#[allow(clippy::too_many_arguments)]
fn show(
    name: &OsStr,
    aliases: &Aliases,
    functions: &HashMap<String, ShellFunction>,
    hashed: &mut CommandCache,
    options: &Options,
    output: &mut dyn Write,
    disabled_builtins: &BTreeSet<String>,
    path_variable: Option<&OsStr>,
) -> io::Result<bool> {
    let text = name.to_string_lossy();
    let mut found = false;
    let path_only = options.force_path || options.all && matches!(options.mode, Output::Path);
    if !path_only {
        let alias = aliases.get(&text).map(Command::Alias);
        let keyword = is_keyword(&text).then_some(Command::Keyword);
        let function = functions.get(text.as_ref()).map(Command::Function);
        let builtin = is_builtin_enabled(&text, disabled_builtins).then_some(Command::Builtin);
        for command in [alias, keyword, function, builtin].into_iter().flatten() {
            if matches!(options.mode, Output::Path) {
                return Ok(true);
            }
            command.write(output, &text, options.mode)?;
            if !options.all {
                return Ok(true);
            }
            found = true;
        }
        if has_utility(&text)
            && (!is_builtin_enabled(&text, disabled_builtins)
                || path_variable.is_some_and(|path| path == OsStr::new(DEFAULT_COMMAND_PATH)))
        {
            Command::Utility.write(output, &text, options.mode)?;
            found = true;
            if !options.all {
                return Ok(found);
            }
        }
    }
    let hashed_path = if !options.force_path
        && !is_builtin_enabled(&text, disabled_builtins)
        && !has_utility(&text)
    {
        hashed.search(&text).map(|path| {
            Path::new(&crate::shell_text::to_native(OsStr::new(&path)).into_owned()).to_path_buf()
        })
    } else {
        None
    };
    if let Some(path) = &hashed_path {
        let mode = if options.force_path {
            Output::Path
        } else {
            options.mode
        };
        Command::Hashed(path).write(output, &text, mode)?;
        found = true;
        if !options.all {
            return Ok(found);
        }
    }
    let paths =
        external::search_shell_with_path(name, options.all, path_variable).unwrap_or_default();
    for path in paths
        .iter()
        .filter(|path| Some(*path) != hashed_path.as_ref())
    {
        let mode = if options.force_path {
            Output::Path
        } else {
            options.mode
        };
        Command::File(path).write(output, &text, mode)?;
        found = true;
    }
    Ok(found)
}

pub(crate) fn is_builtin(name: &str) -> bool {
    has_session_builtin(name)
        || matches!(
            name,
            "." | "["
                | "builtin"
                | "break"
                | "cd"
                | "command"
                | "continue"
                | "echo"
                | "eval"
                | "exit"
                | "exec"
                | "export"
                | "false"
                | "printf"
                | "pwd"
                | "return"
                | "source"
                | "test"
                | "true"
                | ":"
        )
}

fn is_builtin_enabled(name: &str, disabled_builtins: &BTreeSet<String>) -> bool {
    is_builtin(name) && !disabled_builtins.contains(name)
}

impl Command<'_> {
    fn write(&self, output: &mut dyn Write, name: &str, mode: Output) -> io::Result<()> {
        match (self, mode) {
            (Self::Alias(_), Output::Kind) => writeln!(output, "alias"),
            (Self::Function(_), Output::Kind) => writeln!(output, "function"),
            (Self::Builtin, Output::Kind) => writeln!(output, "builtin"),
            (Self::File(_) | Self::Hashed(_), Output::Kind) => {
                writeln!(output, "file")
            }
            (Self::Alias(value), _) => writeln!(output, "{name} is aliased to `{value}'"),
            (Self::Keyword, Output::Kind) => writeln!(output, "keyword"),
            (Self::Keyword, _) => writeln!(output, "{name} is a shell keyword"),
            (Self::Function(_), Output::Description) => {
                writeln!(output, "{name} is a function")?;
                crate::shell_state::write_function_definition(
                    name,
                    self.function_body().unwrap(),
                    output,
                )
            }
            (Self::Function(_), Output::Path) => Ok(()),
            (Self::Builtin, _) => writeln!(output, "{name} is a shell builtin"),
            (Self::Utility, Output::Kind) => writeln!(output, "file"),
            (Self::Utility, Output::Path) => Ok(()),
            (Self::Utility, _) => writeln!(output, "{name} is a wbash command"),
            (Self::File(path), Output::Path) => writeln!(output, "{}", path.display()),
            (Self::File(path), Output::Description) => {
                writeln!(output, "{name} is {}", path.display())
            }
            (Self::Hashed(path), Output::Description) => {
                writeln!(output, "{name} is hashed ({})", path.display())
            }
            (Self::Hashed(path), Output::Path) => writeln!(output, "{}", path.display()),
        }
    }

    fn function_body(&self) -> Option<&ShellFunction> {
        match self {
            Self::Function(body) => Some(body),
            _ => None,
        }
    }
}

pub(crate) fn normalize_function_redirects(source: &str) -> String {
    let mut result = String::new();
    let mut previous = None;
    for (offset, character) in source.char_indices() {
        if source[offset..].starts_with(">&")
            && previous.is_none_or(|previous: char| previous.is_whitespace())
        {
            result.push('1');
        }
        result.push(character);
        previous = Some(character);
    }
    result
}

pub(crate) fn write_function_body(output: &mut dyn Write, body: &str) -> io::Result<()> {
    let mut source_lines = body.lines();
    let mut lines = Vec::new();
    while let Some(line) = source_lines.next() {
        let mut line = line.trim().to_owned();
        if line.is_empty() {
            continue;
        }
        if line
            .as_bytes()
            .windows(3)
            .any(|window| window == b"\x24\x28\x28")
            && !line.contains("))")
        {
            for next in source_lines.by_ref() {
                line.push('\n');
                line.push_str(next.trim());
                if next.contains("))") {
                    break;
                }
            }
        }
        let (header, delimiters) = function_heredocs(&line);
        let mut documents = String::new();
        for (delimiter, strip_tabs) in delimiters {
            for source_line in source_lines.by_ref() {
                let source_line = if strip_tabs {
                    source_line.trim_start_matches('\t')
                } else {
                    source_line
                };
                documents.push_str(source_line);
                documents.push('\n');
                if source_line == delimiter {
                    documents.push('\n');
                    break;
                }
            }
        }
        lines.push((header, documents));
    }
    let mut normalized = Vec::new();
    for (line, documents) in lines {
        if (line.starts_with("for ") || line.starts_with("while ") || line.starts_with("until "))
            && let Some((header, rest)) = line.split_once("; do")
            && rest.is_empty()
        {
            normalized.push((format!("{header};"), String::new()));
            normalized.push(("do".to_owned(), documents));
        } else if line.starts_with("coproc ")
            && let Some((header, rest)) = line.split_once("{ ")
            && !rest.is_empty()
        {
            normalized.push((format!("{header}{{ "), String::new()));
            normalized.push((rest.to_owned(), documents));
        } else if let Some(rest) = line.strip_prefix("coproc (") {
            normalized.push((format!("coproc COPROC ({}", rest), documents));
        } else {
            normalized.push((line, documents));
        }
    }
    let mut position = 0;
    while position + 1 < normalized.len() {
        if normalized[position].0 == "(" && !normalized[position + 1].1.is_empty() {
            normalized.remove(position);
            normalized[position].0.insert_str(0, "( ");
        }
        position += 1;
    }
    let mut lines = Vec::with_capacity(normalized.len());
    let mut position = 0;
    while position < normalized.len() {
        let (mut line, documents) = normalized[position].clone();
        if line.contains("$((") && !line.contains("))") {
            while position + 1 < normalized.len() {
                position += 1;
                line.push('\n');
                line.push_str(&normalized[position].0);
                if normalized[position].0.contains("))") {
                    break;
                }
            }
        }
        lines.push((line, documents));
        position += 1;
    }
    let mut depth = 1usize;
    let mut blocks = Vec::new();
    let mut consumed = 0;
    for (index, (line, documents)) in lines.iter().enumerate() {
        if index < consumed {
            continue;
        }
        let line = normalize_function_words(line);
        let line = line.as_str();
        if line.ends_with("()") && lines.get(index + 1).is_some_and(|(next, _)| next == "{") {
            let mut end = index + 2;
            let mut nesting = 1usize;
            while end < lines.len() && nesting > 0 {
                let next = &lines[end].0;
                if next == "{" {
                    nesting += 1;
                } else if next.starts_with('}') {
                    nesting -= 1;
                }
                end += 1;
            }
            if nesting == 0 {
                let source = lines[index..end]
                    .iter()
                    .map(|(text, _)| text.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                if let Ok(commands) = crate::shell::script_commands_with_extglob(&source, false)
                    && let Some(crate::shell::CompoundCommand::FunctionDefinition {
                        name,
                        body,
                        redirects,
                    }) = commands
                        .first()
                        .and_then(|command| command.stages.first())
                        .and_then(|stage| stage.compound.as_ref())
                {
                    let function = ShellFunction {
                        body: body.clone(),
                        redirects: redirects.clone(),
                        readonly: false,
                    };
                    let mut printed = Vec::new();
                    crate::shell_state::write_function_definition(name, &function, &mut printed)?;
                    let printed = printed.strip_suffix(b"\n").unwrap_or(&printed);
                    let mut printed_lines =
                        printed.split(|byte| *byte == b'\n').enumerate().peekable();
                    while let Some((line_index, printed_line)) = printed_lines.next() {
                        write!(output, "{:width$}", "", width = depth * 4)?;
                        if line_index == 0 {
                            output.write_all(b"function ")?;
                        }
                        output.write_all(printed_line)?;
                        if printed_lines.peek().is_none() && end < lines.len() {
                            output.write_all(b";")?;
                        }
                        output.write_all(b"\n")?;
                    }
                    consumed = end;
                    continue;
                }
            }
        }
        if line.starts_with("{ ")
            && let Some(close) = line.rfind('}')
            && let Some(commands) = crate::shell_state::function_statements(&line[1..close])
            && !commands.is_empty()
        {
            write_indented(output, depth, "{ ")?;
            for (position, command) in commands.iter().enumerate() {
                let suffix = if position + 1 < commands.len() {
                    ";"
                } else {
                    ""
                };
                write_indented(output, depth + 1, &format!("{command}{suffix}"))?;
            }
            let redirect = normalize_function_redirects(line[close + 1..].trim());
            let suffix = if index + 1 < lines.len() { ";" } else { "" };
            let redirect = if redirect.is_empty() {
                String::new()
            } else {
                format!(" {redirect}")
            };
            write_indented(output, depth, &format!("}}{redirect}{suffix}"))?;
            continue;
        }
        if !documents.is_empty() {
            for block in &mut blocks {
                if let Block::Loop(_, has_document) = block {
                    *has_document = true;
                }
            }
            write_indented(output, depth, line)?;
            let documents = if lines.get(index + 1).is_some_and(|(next, _)| next == ")") {
                documents.strip_suffix('\n').unwrap_or(documents)
            } else {
                documents
            };
            output.write_all(&crate::shell_text::bytes(documents))?;
            continue;
        }
        if line.starts_with("coproc ") && line.ends_with("{ ") {
            write_indented(output, depth, line)?;
            blocks.push(Block::Brace(depth));
            depth += 1;
            continue;
        }
        if line == "}" {
            if let Some(Block::Brace(base)) = blocks.pop() {
                depth = base;
            }
            write_indented(output, depth, "}")?;
            continue;
        }
        if line == ")" {
            writeln!(output, " )")?;
            continue;
        }
        if line == "do" {
            if let Some(Block::PendingLoop(base)) = blocks.last().copied() {
                blocks.pop();
                blocks.push(Block::Loop(base, false));
                depth = base;
            }
            write_indented(output, depth, "do")?;
            depth += 1;
            continue;
        }
        if line == "done" {
            let (base, has_document) = match blocks.pop() {
                Some(Block::Loop(base, has_document)) => (base, has_document),
                _ => (depth.saturating_sub(1), false),
            };
            depth = base;
            let suffix = if index + 1 < lines.len() && !has_document {
                ";"
            } else {
                ""
            };
            write_indented(output, depth, &format!("done{suffix}"))?;
            continue;
        }
        if line == "fi" {
            let base = match blocks.pop() {
                Some(Block::If(base)) => base,
                _ => depth.saturating_sub(1),
            };
            depth = base;
            let suffix = if index + 1 < lines.len() { ";" } else { "" };
            write_indented(output, depth, &format!("fi{suffix}"))?;
            continue;
        }
        if line.starts_with("for ") || line.starts_with("while ") || line.starts_with("until ") {
            let formatted = format_arithmetic_for(line);
            let suffix = if formatted.ends_with(';') || line.starts_with("for ((") {
                ""
            } else {
                ";"
            };
            write_indented(output, depth, &format!("{formatted}{suffix}"))?;
            blocks.push(Block::PendingLoop(depth));
            continue;
        }
        if line.starts_with("if ") {
            write_indented(output, depth, line)?;
            blocks.push(Block::If(depth));
            depth += 1;
            continue;
        }
        let final_command = index + 1 == lines.len();
        let command = line.trim_end_matches(';');
        let command = if command.contains("$((\n") {
            let mut formatted = String::new();
            for (line_index, part) in command.split('\n').enumerate() {
                if line_index > 0 {
                    formatted.push('\n');
                    let indent = if part.trim_start().starts_with("))") {
                        depth * 4 + 8
                    } else {
                        depth * 4 + 16
                    };
                    formatted.push_str(&" ".repeat(indent));
                    formatted.push_str(part.trim());
                } else {
                    formatted.push_str(part);
                }
            }
            formatted
        } else {
            command.to_owned()
        };
        let command = if command == "time" {
            "time ".to_owned()
        } else {
            command
        };
        let suffix = if final_command { "" } else { ";" };
        write_indented(output, depth, &format!("{command}{suffix}"))?;
    }
    Ok(())
}

pub(crate) fn normalize_function_words(source: &str) -> String {
    let source = source.replace("|&", "2>&1 |");
    let mut result = String::new();
    let mut quote = None;
    let mut escaped = false;
    let mut index = 0;
    while index < source.len() {
        if !escaped
            && quote.is_none()
            && source.as_bytes().get(index..index.saturating_add(3)) == Some(b"\x24\x28\x28")
            && let Some(offset) = source[index + 3..].find("))")
        {
            let end = index + 3 + offset + 2;
            result.push_str(&source[index..end]);
            index = end;
            continue;
        }
        let character = source[index..].chars().next().unwrap();
        if !escaped
            && quote.is_none()
            && character == '{'
            && (index == 0 || source[..index].ends_with(char::is_whitespace))
            && let Some(end) = source[index + 1..].find('}')
        {
            let end = index + 1 + end;
            let name = &source[index + 1..end];
            let valid = crate::shell::valid_variable_name(name)
                || crate::shell::array_parameter(name)
                    .is_some_and(|(name, _)| crate::shell::valid_variable_name(name));
            let operator = &source[end + 1..];
            if valid && operator.starts_with(['<', '>']) {
                result.push_str(&source[index..=end]);
                if let Some(rest) = operator.strip_prefix("<&-") {
                    result.push_str(">&-");
                    index = source.len() - rest.len();
                } else if operator.starts_with("<&")
                    || operator.starts_with(">&")
                    || operator.starts_with("<<")
                {
                    index = end + 1;
                } else {
                    let length = if operator.starts_with(">>") || operator.starts_with(">|") {
                        2
                    } else {
                        1
                    };
                    result.push_str(&operator[..length]);
                    index = end + 1 + length;
                    if !source[index..].starts_with(char::is_whitespace) {
                        result.push(' ');
                    }
                }
                continue;
            }
        }
        if !escaped
            && quote.is_none()
            && source[index..].starts_with("$'")
            && let Some((value, consumed)) = crate::shell::decode_ansi_c_quote(&source[index + 2..])
        {
            result.push_str(&crate::shell::quote_reusable(&value));
            index += 2 + consumed;
            continue;
        }
        if escaped {
            escaped = false;
        } else if character == '\\' && quote != Some('\'') {
            escaped = true;
        } else if quote == Some(character) {
            quote = None;
        } else if quote.is_none() && matches!(character, '\'' | '"') {
            quote = Some(character);
        }
        result.push(character);
        index += character.len_utf8();
    }
    result
}

fn function_heredocs(line: &str) -> (String, Vec<(String, bool)>) {
    let mut delimiters = Vec::new();
    let mut quote = None;
    let mut escaped = false;
    let mut arithmetic = false;
    let mut first = None;
    let mut index = 0;
    while index < line.len() {
        if arithmetic {
            if line[index..].starts_with("))") {
                arithmetic = false;
                index += 2;
            } else {
                index += line[index..].chars().next().unwrap().len_utf8();
            }
            continue;
        }
        let character = line[index..].chars().next().unwrap();
        if escaped {
            escaped = false;
        } else if character == '\\' && quote != Some('\'') {
            escaped = true;
        } else if quote == Some(character) {
            quote = None;
        } else if quote.is_none() && matches!(character, '\'' | '"') {
            quote = Some(character);
        } else if quote.is_none()
            && line.as_bytes().get(index..index.saturating_add(3)) == Some(b"\x24\x28\x28")
        {
            arithmetic = true;
            index += 3;
            continue;
        } else if quote.is_none() && line[index..].starts_with("<<<") {
            index += 3;
            continue;
        } else if quote.is_none() && line[index..].starts_with("<<") {
            first.get_or_insert(index);
            let (delimiter, strip_tabs, end) = crate::shell::heredoc_delimiter(line, index + 2);
            if !delimiter.is_empty() {
                delimiters.push((delimiter, strip_tabs));
                index = end;
                continue;
            }
        }
        index += character.len_utf8();
    }
    let Some(first) = first else {
        return (line.to_owned(), delimiters);
    };
    let prefix = line[..first].trim_end();
    let (_, _, end) = crate::shell::heredoc_delimiter(line, first + 2);
    let redirect = &line[first..end];
    let trailing = line[end..].trim_start();
    if delimiters.len() == 1 && trailing.starts_with(">>") {
        return (
            format!(
                "{prefix}  {trailing} {}",
                line[first..end].replace("<< ", "<<").replace("<<- ", "<<-")
            ),
            delimiters,
        );
    }
    let (prefix, variable) = prefix
        .rsplit_once(char::is_whitespace)
        .filter(|(_, word)| {
            word.strip_prefix('{')
                .and_then(|word| word.strip_suffix('}'))
                .is_some_and(crate::shell::valid_variable_name)
        })
        .map_or((prefix, ""), |(prefix, variable)| (prefix, variable));
    let redirect = if let Some(rest) = redirect.strip_prefix("<<-") {
        format!("<<-{}", rest.trim_start())
    } else {
        format!("<<{}", redirect[2..].trim_start())
    };
    let trailing = trailing
        .strip_prefix(">>")
        .map(|rest| format!(">> {rest}"))
        .or_else(|| trailing.strip_prefix(">").map(|rest| format!("> {rest}")))
        .or_else(|| trailing.strip_prefix("<").map(|rest| format!("< {rest}")))
        .unwrap_or_else(|| trailing.to_owned());
    let result = if trailing.is_empty() {
        format!("{prefix}  {variable}{redirect}")
    } else {
        format!("{prefix}  {variable}{trailing} {redirect}")
    };
    (result, delimiters)
}

pub(crate) fn normalize_function_for_export(body: &str) -> String {
    let ends_with_newline = body.ends_with('\n');
    let mut source_lines = body.lines();
    let mut lines = Vec::new();
    while let Some(line) = source_lines.next() {
        let (_, delimiters) = function_heredocs(line);
        let line = if let Some(first) = line
            .find("<<")
            .filter(|index| !line[*index..].starts_with("<<<"))
        {
            let (_, _, end) = crate::shell::heredoc_delimiter(line, first + 2);
            let trailing = line[end..].trim_start();
            if trailing.is_empty() {
                line.to_owned()
            } else {
                let prefix = line[..first].trim_end();
                let redirect = &line[first..end];
                let trailing = trailing
                    .strip_prefix(">>")
                    .map(|rest| format!(">> {rest}"))
                    .or_else(|| trailing.strip_prefix('>').map(|rest| format!("> {rest}")))
                    .or_else(|| trailing.strip_prefix('<').map(|rest| format!("< {rest}")))
                    .unwrap_or_else(|| trailing.to_owned());
                format!("{prefix} {trailing} {redirect}")
            }
        } else {
            line.to_owned()
        };
        lines.push(line);
        for (delimiter, strip_tabs) in delimiters {
            for source_line in source_lines.by_ref() {
                let comparison = if strip_tabs {
                    source_line.trim_start_matches('\t')
                } else {
                    source_line
                };
                lines.push(source_line.to_owned());
                if comparison == delimiter {
                    break;
                }
            }
        }
    }
    let mut result = lines.join("\n");
    if ends_with_newline {
        result.push('\n');
    }
    result
}

#[derive(Clone, Copy)]
enum Block {
    PendingLoop(usize),
    Loop(usize, bool),
    If(usize),
    Brace(usize),
}

fn format_arithmetic_for(line: &str) -> String {
    let Some(header) = line
        .strip_prefix("for")
        .map(str::trim_start)
        .and_then(|header| header.strip_prefix("(("))
        .and_then(|header| header.strip_suffix("))"))
    else {
        return line.to_owned();
    };
    let mut expressions = header.splitn(3, ';').map(str::trim);
    let initializer = expressions.next().unwrap_or_default();
    let condition = expressions.next().unwrap_or_default();
    let step = expressions.next().unwrap_or_default();
    let closing_gap = if !step.is_empty() && header.ends_with(char::is_whitespace) {
        " "
    } else {
        ""
    };
    format!(
        "for (({}; {}; {}{closing_gap}))",
        if initializer.is_empty() {
            "1"
        } else {
            initializer
        },
        if condition.is_empty() { "1" } else { condition },
        if step.is_empty() { "1" } else { step }
    )
}

fn is_keyword(name: &str) -> bool {
    matches!(
        name,
        "if" | "then"
            | "else"
            | "elif"
            | "fi"
            | "case"
            | "esac"
            | "while"
            | "until"
            | "for"
            | "do"
            | "done"
            | "in"
            | "function"
            | "select"
            | "time"
            | "coproc"
            | "!"
            | "[["
            | "]]"
            | "{"
            | "}"
    )
}

fn write_indented(output: &mut dyn Write, depth: usize, line: &str) -> io::Result<()> {
    writeln!(output, "{}{line}", " ".repeat(depth * 4))
}
