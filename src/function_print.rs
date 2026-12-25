use crate::shell::{CaseTerminator, CompoundCommand, Condition, Pipeline, Stage};
use crate::type_builtin::normalize_function_words;

pub(crate) fn body(source: &str) -> Option<String> {
    if source.contains("<<") {
        return None;
    }
    let commands = crate::shell::script_commands_with_extglob(source, true).ok()?;
    sequence(&commands, 1, false)
}

fn indent(depth: usize) -> String {
    " ".repeat(depth * 4)
}

fn sequence(commands: &[Pipeline], depth: usize, terminated: bool) -> Option<String> {
    let mut result = String::new();
    let mut background = false;
    for (index, command) in commands.iter().enumerate() {
        if index == 0 {
            result.push_str(&indent(depth));
        } else {
            match command.condition {
                Condition::OnSuccess => result.push_str(" && "),
                Condition::OnFailure => result.push_str(" || "),
                Condition::Always if background => result.push_str(" & "),
                Condition::Always => {
                    result.push_str(";\n");
                    result.push_str(&indent(depth));
                }
            }
        }
        if command.inverted {
            result.push_str("! ");
        }
        for (position, stage) in command.stages.iter().enumerate() {
            if position != 0 {
                result.push_str(" | ");
            }
            result.push_str(&stage_text(stage, depth)?);
        }
        background = command.background;
    }
    if !commands.is_empty() {
        if background {
            result.push_str(" &");
        } else if terminated {
            result.push(';');
        }
    }
    Some(result)
}

fn stage_text(stage: &Stage, depth: usize) -> Option<String> {
    let source = stage.source.as_deref()?.trim();
    let Some(compound) = &stage.compound else {
        return Some(simple(source));
    };
    let suffix = |closing| {
        if stage.redirects.is_empty() {
            Some(String::new())
        } else {
            let tail = crate::shell::compound_redirect_source(source, closing)?;
            Some(format!(" {}", simple(tail)))
        }
    };
    let nested = indent(depth);
    match compound {
        CompoundCommand::Conditional(_) | CompoundCommand::Arithmetic(_) => Some(source.to_owned()),
        CompoundCommand::If(command) => {
            let mut result = if_text(&command.branches, command.fallback.as_deref(), depth)?;
            result.push_str(&suffix("fi")?);
            Some(result)
        }
        CompoundCommand::While(command) => {
            let keyword = if command.until { "until" } else { "while" };
            Some(format!(
                "{keyword} {}; do\n{}\n{nested}done{}",
                sequence(&command.condition, 0, false)?.trim(),
                sequence(&command.body, depth + 1, true)?,
                suffix("done")?
            ))
        }
        CompoundCommand::For(command) => {
            let list = if command.words.is_some() {
                format!(" in {}", command.trace_words)
            } else {
                String::new()
            };
            Some(format!(
                "for {}{list};\n{nested}do\n{}\n{nested}done{}",
                command.variable,
                sequence(&command.body, depth + 1, true)?,
                suffix("done")?
            ))
        }
        CompoundCommand::Case(command) => {
            let mut result = format!("case {} in \n", command.subject_source);
            for clause in &command.clauses {
                if clause.patterns.iter().any(|pattern| {
                    !pattern.pattern_literals.is_empty() || !pattern.pattern_escapes.is_empty()
                }) {
                    return None;
                }
                let patterns = clause
                    .patterns
                    .iter()
                    .map(|pattern| pattern.text.as_str())
                    .collect::<Vec<_>>()
                    .join("|");
                result.push_str(&format!("{}{patterns})\n", indent(depth + 1)));
                if !clause.commands.is_empty() {
                    result.push_str(&sequence(&clause.commands, depth + 2, false)?);
                    result.push('\n');
                }
                let terminator = match clause.terminator {
                    CaseTerminator::Stop => ";;",
                    CaseTerminator::FallThrough => ";&",
                    CaseTerminator::Retest => ";;&",
                };
                result.push_str(&format!("{}{terminator}\n", indent(depth + 1)));
            }
            result.push_str(&format!("{nested}esac{}", suffix("esac")?));
            Some(result)
        }
        CompoundCommand::Group(commands) => Some(format!(
            "{{ \n{}\n{nested}}}{}",
            sequence(commands, depth + 1, false)?,
            suffix("}")?
        )),
        CompoundCommand::Subshell { body, .. } => {
            let commands = crate::shell::script_commands_with_extglob(body, true).ok()?;
            let inner = if commands.len() == 1 {
                sequence(&commands, depth, false)?.trim_start().to_owned()
            } else if commands.iter().all(|command| {
                !command.background && command.stages.iter().all(|stage| stage.compound.is_none())
            }) {
                sequence(&commands, 0, false)?.replace(";\n", "; ")
            } else {
                return None;
            };
            Some(format!("( {inner} ){}", suffix(")")?))
        }
        _ => None,
    }
}

fn if_text(
    branches: &[(Vec<Pipeline>, Vec<Pipeline>)],
    fallback: Option<&[Pipeline]>,
    depth: usize,
) -> Option<String> {
    let ((condition, commands), remaining) = branches.split_first()?;
    let padding = indent(depth);
    let mut result = format!(
        "if {}; then\n{}",
        sequence(condition, 0, false)?.trim(),
        sequence(commands, depth + 1, true)?
    );
    if !remaining.is_empty() {
        result.push_str(&format!(
            "\n{padding}else\n{}{};",
            indent(depth + 1),
            if_text(remaining, fallback, depth + 1)?
        ));
    } else if let Some(commands) = fallback {
        result.push_str(&format!(
            "\n{padding}else\n{}",
            sequence(commands, depth + 1, true)?
        ));
    }
    result.push_str(&format!("\n{padding}fi"));
    Some(result)
}

fn simple(source: &str) -> String {
    let source = normalize_function_words(source);
    if source.trim() == "time" {
        return "time ".to_owned();
    }
    let mut result = String::new();
    let mut quote = None;
    let mut escaped = false;
    let mut position = 0;
    while position < source.len() {
        let character = source[position..].chars().next().unwrap();
        if escaped {
            escaped = false;
        } else if character == '\\' && quote != Some('\'') {
            escaped = true;
        } else if quote == Some(character) {
            quote = None;
        } else if quote.is_none() && matches!(character, '\'' | '"') {
            quote = Some(character);
        } else if quote.is_none() && matches!(character, '<' | '>') {
            let rest = &source[position..];
            if rest.starts_with(">&")
                && (position == 0 || source[..position].ends_with(char::is_whitespace))
            {
                result.push('1');
            }
            let length =
                if rest.starts_with(">>") || rest.starts_with(">|") || rest.starts_with("<>") {
                    2
                } else {
                    1
                };
            result.push_str(&rest[..length]);
            position += length;
            if !source[position..].starts_with(['&', ' ', '\t']) {
                result.push(' ');
            }
            continue;
        }
        result.push(character);
        position += character.len_utf8();
    }
    result
}
