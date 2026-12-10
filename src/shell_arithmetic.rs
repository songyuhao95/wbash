use std::io;

use crate::shell::UnboundParameter;
use crate::shell_state::{ShellState, is_readonly_error};

#[derive(Debug)]
pub(crate) struct ArithmeticSyntaxError(String);

impl ArithmeticSyntaxError {
    pub(crate) fn is(error: &io::Error) -> bool {
        error.get_ref().is_some_and(|source| source.is::<Self>())
    }
}

impl std::fmt::Display for ArithmeticSyntaxError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for ArithmeticSyntaxError {}

pub fn evaluate(source: &str, state: &mut ShellState) -> io::Result<i64> {
    let source = expand_array_subscript_parameters(source, state);
    evaluate_value(&source, state, &mut Vec::new(), 0).map_err(|error| {
        if is_readonly_error(&error)
            || UnboundParameter::is(&error)
            || ArithmeticSyntaxError::is(&error)
        {
            error
        } else {
            io::Error::other(format!("{source}: {error}"))
        }
    })
}

fn evaluate_value(
    source: &str,
    state: &mut ShellState,
    variables: &mut Vec<String>,
    depth: usize,
) -> io::Result<i64> {
    if source.trim().is_empty() {
        return Ok(0);
    }
    let tokens = tokenize(source).map_err(|error| syntax_error(source, error, None))?;
    let mut parser = Parser {
        tokens: &tokens,
        last_token_source: "",
    };
    let expression = parser.expression(1, 0).map_err(|error| {
        if error == "arithmetic operand expected" {
            syntax_error(
                source,
                "syntax error: operand expected",
                Some(parser.last_token_source),
            )
        } else {
            syntax_error(source, error, None)
        }
    })?;
    if let Some(lexeme) = parser.tokens.first() {
        return Err(syntax_error(
            source,
            "syntax error in expression",
            Some(lexeme.remaining_source),
        ));
    }
    expression.evaluate(state, variables, depth)
}

fn syntax_error(source: &str, message: &str, token: Option<&str>) -> io::Error {
    let mut diagnostic = format!("{}: {message}", source.trim_start());
    if let Some(token) = token {
        diagnostic.push_str(&format!(" (error token is \"{token}\")"));
    }
    io::Error::other(ArithmeticSyntaxError(diagnostic))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Token<'a> {
    Name(&'a str),
    Number(i64),
    Operator(&'static str),
}

struct Lexeme<'src> {
    token: Token<'src>,
    remaining_source: &'src str,
}

fn tokenize(mut source: &str) -> Result<Vec<Lexeme<'_>>, &'static str> {
    const OPERATORS: &[&str] = &[
        "<<=", ">>=", "**", "++", "--", "<<", ">>", "<=", ">=", "==", "!=", "&&", "||", "+=", "-=",
        "*=", "/=", "%=", "&=", "^=", "|=", "+", "-", "*", "/", "%", "<", ">", "!", "~", "&", "^",
        "|", "=", "?", ":", ",", "(", ")", "[", "]",
    ];
    let mut tokens = Vec::new();
    while let Some(&first) = source.trim_start().as_bytes().first() {
        source = source.trim_start();
        if tokens.len() == 1024 {
            return Err("arithmetic expression too long");
        }
        let (token, size) = if first.is_ascii_digit() {
            let end = source
                .bytes()
                .position(|byte| {
                    !byte.is_ascii_alphanumeric() && !matches!(byte, b'_' | b'@' | b'#')
                })
                .unwrap_or(source.len());
            (Token::Number(number(&source[..end])?), end)
        } else if first.is_ascii_alphabetic() || first == b'_' {
            let end = source
                .bytes()
                .position(|byte| !byte.is_ascii_alphanumeric() && byte != b'_')
                .unwrap_or(source.len());
            (Token::Name(&source[..end]), end)
        } else if let Some(&operator) = OPERATORS.iter().find(|op| source.starts_with(**op)) {
            (Token::Operator(operator), operator.len())
        } else {
            return Err("invalid arithmetic token");
        };
        tokens.push(Lexeme {
            token,
            remaining_source: source,
        });
        source = &source[size..];
    }
    Ok(tokens)
}

fn number(text: &str) -> Result<i64, &'static str> {
    let (base, digits) = if let Some((base, digits)) = text.split_once('#') {
        let base = base
            .parse::<u32>()
            .ok()
            .filter(|base| (2..=64).contains(base))
            .ok_or("invalid arithmetic base")?;
        (base, digits)
    } else if let Some(digits) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        (16, digits)
    } else {
        (if text.starts_with('0') { 8 } else { 10 }, text)
    };
    if digits.is_empty() {
        return Err("missing arithmetic digits");
    }
    digits.bytes().try_fold(0_i64, |value, byte| {
        let digit = match byte {
            b'0'..=b'9' => byte - b'0',
            b'a'..=b'z' => byte - b'a' + 10,
            b'A'..=b'Z' => byte - b'A' + if base <= 36 { 10 } else { 36 },
            b'@' => 62,
            b'_' => 63,
            _ => return Err("invalid arithmetic digit"),
        };
        if u32::from(digit) >= base {
            return Err("value too great for arithmetic base");
        }
        Ok(value
            .wrapping_mul(i64::from(base))
            .wrapping_add(i64::from(digit)))
    })
}

enum Expression<'a> {
    Number(i64),
    Variable(&'a str),
    ArrayElement(&'a str, Box<Self>),
    Grouped(Box<Self>),
    Unary(&'static str, Box<Self>),
    Update(Target<'a>, i64, bool),
    Binary(&'static str, Box<Self>, Box<Self>),
    Assignment(Target<'a>, &'static str, Box<Self>),
    Select(Box<Self>, Box<Self>, Box<Self>),
}

enum Target<'a> {
    Variable(&'a str),
    ArrayElement(&'a str, Box<Expression<'a>>),
}

enum ResolvedTarget<'a> {
    Variable(&'a str),
    ArrayElement(&'a str, i64),
}

struct Parser<'a, 'src> {
    tokens: &'a [Lexeme<'src>],
    last_token_source: &'src str,
}

impl<'src> Parser<'_, 'src> {
    fn peek(&self) -> Option<Token<'src>> {
        self.tokens.first().map(|lexeme| lexeme.token)
    }

    fn take(&mut self) -> Option<Token<'src>> {
        let (lexeme, rest) = self.tokens.split_first()?;
        self.tokens = rest;
        self.last_token_source = lexeme.remaining_source;
        Some(lexeme.token)
    }

    fn expect(&mut self, operator: &'static str) -> Result<(), &'static str> {
        if self.take() == Some(Token::Operator(operator)) {
            Ok(())
        } else {
            Err("missing delimiter in arithmetic expression")
        }
    }

    fn expression(&mut self, minimum: u8, depth: usize) -> Result<Expression<'src>, &'static str> {
        if depth == 128 {
            return Err("arithmetic expression nested too deeply");
        }
        let mut left = self.operand(depth)?;
        while let Some(Token::Operator(operator)) = self.peek() {
            let precedence = precedence(operator);
            if precedence < minimum {
                break;
            }
            self.take();
            if operator == "?" {
                let yes = self.expression(1, depth + 1)?;
                self.expect(":")?;
                let no = self.expression(precedence, depth + 1)?;
                left = Expression::Select(Box::new(left), Box::new(yes), Box::new(no));
            } else if precedence == 2 {
                let target = left.into_target()?;
                let right = self.expression(precedence, depth + 1)?;
                left = Expression::Assignment(target, operator, Box::new(right));
            } else {
                let right = self.expression(precedence + u8::from(operator != "**"), depth + 1)?;
                left = Expression::Binary(operator, Box::new(left), Box::new(right));
            }
        }
        Ok(left)
    }

    fn operand(&mut self, depth: usize) -> Result<Expression<'src>, &'static str> {
        Ok(match self.take() {
            Some(Token::Number(value)) => Expression::Number(value),
            Some(Token::Name(name)) => {
                let target = self.target(name, depth)?;
                let expression = match target {
                    Target::Variable(name) => Expression::Variable(name),
                    Target::ArrayElement(name, index) => Expression::ArrayElement(name, index),
                };
                if let Some(Token::Operator(operator @ ("++" | "--"))) = self.peek() {
                    self.take();
                    Expression::Update(expression.into_target()?, increment(operator), true)
                } else {
                    expression
                }
            }
            Some(Token::Operator(operator @ ("++" | "--"))) => {
                let Some(Token::Name(name)) = self.take() else {
                    return Err("arithmetic variable required");
                };
                Expression::Update(self.target(name, depth)?, increment(operator), false)
            }
            Some(Token::Operator(operator @ ("+" | "-" | "!" | "~"))) => {
                Expression::Unary(operator, Box::new(self.expression(15, depth + 1)?))
            }
            Some(Token::Operator("(")) => {
                let nested = self.expression(1, depth + 1)?;
                self.expect(")")?;
                Expression::Grouped(Box::new(nested))
            }
            _ => return Err("arithmetic operand expected"),
        })
    }

    fn target(&mut self, name: &'src str, depth: usize) -> Result<Target<'src>, &'static str> {
        if self.peek() == Some(Token::Operator("[")) {
            self.take();
            let index = self.expression(1, depth + 1)?;
            self.expect("]")?;
            Ok(Target::ArrayElement(name, Box::new(index)))
        } else {
            Ok(Target::Variable(name))
        }
    }
}

fn precedence(operator: &str) -> u8 {
    match operator {
        "," => 1,
        "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "<<=" | ">>=" | "&=" | "^=" | "|=" => 2,
        "?" => 3,
        "||" => 4,
        "&&" => 5,
        "|" => 6,
        "^" => 7,
        "&" => 8,
        "==" | "!=" => 9,
        "<" | "<=" | ">" | ">=" => 10,
        "<<" | ">>" => 11,
        "+" | "-" => 12,
        "*" | "/" | "%" => 13,
        "**" => 14,
        _ => 0,
    }
}

fn increment(operator: &str) -> i64 {
    if operator == "++" { 1 } else { -1 }
}

impl<'a> Expression<'a> {
    fn into_target(self) -> Result<Target<'a>, &'static str> {
        match self {
            Self::Variable(name) => Ok(Target::Variable(name)),
            Self::ArrayElement(name, index) => Ok(Target::ArrayElement(name, index)),
            _ => Err("arithmetic variable required"),
        }
    }

    fn evaluate(
        &self,
        state: &mut ShellState,
        variables: &mut Vec<String>,
        depth: usize,
    ) -> io::Result<i64> {
        if depth == 512 {
            return Err(io::Error::other("arithmetic expression nested too deeply"));
        }
        let depth = depth + 1;
        Ok(match self {
            Self::Number(value) => *value,
            Self::Variable(name) => read_variable(name, state, variables, depth)?,
            Self::ArrayElement(name, index) => {
                let index = index.evaluate(state, variables, depth)?;
                read_array_element(name, index, state, variables, depth)?
            }
            Self::Grouped(expression) => expression.evaluate(state, variables, depth)?,
            Self::Unary(operator, expression) => {
                let value = expression.evaluate(state, variables, depth)?;
                match *operator {
                    "+" => value,
                    "-" => value.wrapping_neg(),
                    "!" => i64::from(value == 0),
                    "~" => !value,
                    _ => unreachable!(),
                }
            }
            Self::Update(target, delta, postfix) => {
                let target = resolve_target(target, state, variables, depth)?;
                let old = read_target(&target, state, variables, depth)?;
                let new = old.wrapping_add(*delta);
                write_target(&target, new, state)?;
                if *postfix { old } else { new }
            }
            Self::Assignment(target, operator, right) => {
                let target = resolve_target(target, state, variables, depth)?;
                let old = if *operator == "=" {
                    0
                } else {
                    read_target(&target, state, variables, depth)?
                };
                let right = right.evaluate(state, variables, depth)?;
                let value = if *operator == "=" {
                    right
                } else {
                    binary(operator.strip_suffix('=').unwrap(), old, right)
                        .map_err(io::Error::other)?
                };
                write_target(&target, value, state)?;
                value
            }
            Self::Binary(operator, left, right) => {
                let left = left.evaluate(state, variables, depth)?;
                match *operator {
                    "&&" if left == 0 => 0,
                    "||" if left != 0 => 1,
                    _ => binary(operator, left, right.evaluate(state, variables, depth)?)
                        .map_err(io::Error::other)?,
                }
            }
            Self::Select(condition, yes, no) => {
                let selected = if condition.evaluate(state, variables, depth)? != 0 {
                    yes
                } else {
                    no
                };
                selected.evaluate(state, variables, depth)?
            }
        })
    }
}

fn resolve_target<'a>(
    target: &'a Target<'a>,
    state: &mut ShellState,
    variables: &mut Vec<String>,
    depth: usize,
) -> io::Result<ResolvedTarget<'a>> {
    match target {
        Target::Variable(name) => Ok(ResolvedTarget::Variable(name)),
        Target::ArrayElement(name, index) => Ok(ResolvedTarget::ArrayElement(
            name,
            index.evaluate(state, variables, depth)?,
        )),
    }
}

fn read_target(
    target: &ResolvedTarget<'_>,
    state: &mut ShellState,
    variables: &mut Vec<String>,
    depth: usize,
) -> io::Result<i64> {
    match target {
        ResolvedTarget::Variable(name) => read_variable(name, state, variables, depth),
        ResolvedTarget::ArrayElement(name, index) => {
            read_array_element(name, *index, state, variables, depth)
        }
    }
}

fn write_target(target: &ResolvedTarget<'_>, value: i64, state: &mut ShellState) -> io::Result<()> {
    match target {
        ResolvedTarget::Variable(name) => state
            .assign(name, &value.to_string())
            .map_err(io::Error::other),
        ResolvedTarget::ArrayElement(name, index) => {
            if state
                .assign_array_element(name, *index, &value.to_string())
                .map_err(io::Error::other)?
            {
                Ok(())
            } else {
                Err(io::Error::other("bad array subscript"))
            }
        }
    }
}

fn read_variable(
    name: &str,
    state: &mut ShellState,
    variables: &mut Vec<String>,
    depth: usize,
) -> io::Result<i64> {
    let value = match state.variable(name) {
        Some(value) => value,
        None if state.nounset => return Err(UnboundParameter::error(name)),
        None => return Ok(0),
    };
    if variables.len() == 64 || variables.iter().any(|variable| variable == name) {
        return Err(io::Error::other("expression recursion level exceeded"));
    }
    variables.push(name.to_owned());
    let value = expand_array_subscript_parameters(&value.to_string_lossy(), state);
    let result = evaluate_value(&value, state, variables, depth);
    variables.pop();
    result
}

fn read_array_element(
    name: &str,
    index: i64,
    state: &mut ShellState,
    variables: &mut Vec<String>,
    depth: usize,
) -> io::Result<i64> {
    let key = format!("{name}[{index}]");
    let Some(value) = state.array_element(name, index) else {
        if state.nounset {
            return Err(UnboundParameter::error(key));
        }
        return Ok(0);
    };
    if variables.len() == 64 || variables.iter().any(|variable| variable == &key) {
        return Err(io::Error::other("expression recursion level exceeded"));
    }
    variables.push(key);
    let value = expand_array_subscript_parameters(&value.to_string_lossy(), state);
    let result = evaluate_value(&value, state, variables, depth);
    variables.pop();
    result
}

fn expand_array_subscript_parameters(source: &str, state: &ShellState) -> String {
    let mut result = String::with_capacity(source.len());
    let mut cursor = 0usize;
    let mut subscript_depth = 0usize;
    let mut quote = None;
    while cursor < source.len() {
        let character = source[cursor..].chars().next().unwrap();
        if let Some(delimiter) = quote {
            if character == delimiter {
                quote = None;
            }
            result.push(character);
            cursor += character.len_utf8();
            continue;
        }
        if matches!(character, '\'' | '"') {
            quote = Some(character);
            result.push(character);
            cursor += character.len_utf8();
            continue;
        }
        match character {
            '[' => {
                subscript_depth += 1;
                result.push(character);
                cursor += 1;
            }
            ']' => {
                subscript_depth = subscript_depth.saturating_sub(1);
                result.push(character);
                cursor += 1;
            }
            '$' if subscript_depth > 0 => {
                let start = cursor + character.len_utf8();
                let (end, name) = if source[start..].starts_with('{') {
                    let name_start = start + 1;
                    let close = source[name_start..]
                        .find('}')
                        .map(|offset| name_start + offset);
                    match close {
                        Some(close) => (close + 1, &source[name_start..close]),
                        None => {
                            result.push(character);
                            cursor += character.len_utf8();
                            continue;
                        }
                    }
                } else {
                    let name_end = source[start..]
                        .char_indices()
                        .take_while(|(_, next)| *next == '_' || next.is_ascii_alphanumeric())
                        .last()
                        .map_or(start, |(offset, next)| start + offset + next.len_utf8());
                    if name_end == start {
                        result.push(character);
                        cursor += character.len_utf8();
                        continue;
                    }
                    (name_end, &source[start..name_end])
                };
                if !name
                    .chars()
                    .next()
                    .is_some_and(|first| first == '_' || first.is_ascii_alphabetic())
                    || !name
                        .chars()
                        .all(|next| next == '_' || next.is_ascii_alphanumeric())
                {
                    result.push(character);
                    cursor += character.len_utf8();
                    continue;
                }
                cursor = end;
                let value = state
                    .variable(name)
                    .map(|value| value.to_string_lossy().into_owned())
                    .unwrap_or_default();
                result.push_str(&value);
            }
            _ => {
                result.push(character);
                cursor += character.len_utf8();
            }
        }
    }
    result
}

fn binary(operator: &str, left: i64, right: i64) -> Result<i64, &'static str> {
    Ok(match operator {
        "," => right,
        "||" | "&&" => i64::from(right != 0),
        "|" => left | right,
        "^" => left ^ right,
        "&" => left & right,
        "==" => i64::from(left == right),
        "!=" => i64::from(left != right),
        "<" => i64::from(left < right),
        "<=" => i64::from(left <= right),
        ">" => i64::from(left > right),
        ">=" => i64::from(left >= right),
        "<<" => left.wrapping_shl(right as u32),
        ">>" => left.wrapping_shr(right as u32),
        "+" => left.wrapping_add(right),
        "-" => left.wrapping_sub(right),
        "*" => left.wrapping_mul(right),
        "/" | "%" if right == 0 => return Err("division by 0"),
        "/" => left.wrapping_div(right),
        "%" => left.wrapping_rem(right),
        "**" if right < 0 => return Err("exponent less than 0"),
        "**" => power(left, right),
        _ => unreachable!(),
    })
}

fn power(mut base: i64, mut exponent: i64) -> i64 {
    let mut result = 1_i64;
    while exponent > 0 {
        if exponent & 1 != 0 {
            result = result.wrapping_mul(base);
        }
        exponent >>= 1;
        base = base.wrapping_mul(base);
    }
    result
}
