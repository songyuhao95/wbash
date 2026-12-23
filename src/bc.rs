use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, IsTerminal, Read, Write};
use std::str::FromStr;

use dashu_float::DBig;
use num_bigint::BigInt;
use num_traits::{Signed, ToPrimitive, Zero};

const HELP: &str = "bc - arbitrary-precision decimal calculator\n\nUsage: bc [OPTION]... [FILE]...\n\nRead expressions from standard input or files. Each expression result is\nprinted on its own line. Decimal arithmetic uses truncating division.\n\n  -q, --quiet       suppress the startup banner\n  -l, --mathlib     set scale to 20 and enable sqrt, s, c, a, l and e\n  -s, --standard    reject extensions (accepted for compatibility)\n  -w, --warn        report extensions (accepted for compatibility)\n  -i, --interactive run interactively (accepted for compatibility)\n  -v, --version     display version information\n      --help        display this help\n\nVariables persist across input lines. The special variable scale controls\ndivision precision and may be assigned an integer from 0 through 1000.\nSupported operators are +, -, *, /, %, ^ and parentheses.\n\nExamples\n  echo 'scale=4; 22/7' | bc\n  bc -q file.bc\n";

#[derive(Clone, Debug, PartialEq, Eq)]
struct Decimal {
    value: BigInt,
    scale: u32,
}

impl Decimal {
    fn integer(value: impl Into<BigInt>) -> Self {
        Self {
            value: value.into(),
            scale: 0,
        }
    }

    fn ten_pow(scale: u32) -> BigInt {
        BigInt::from(10u8).pow(scale)
    }

    fn align(&self, scale: u32) -> BigInt {
        &self.value * Self::ten_pow(scale - self.scale)
    }

    fn add(&self, other: &Self, subtract: bool) -> Self {
        let scale = self.scale.max(other.scale);
        let right = other.align(scale);
        Self {
            value: if subtract {
                self.align(scale) - right
            } else {
                self.align(scale) + right
            },
            scale,
        }
    }

    fn rescale(self, scale: u32) -> Self {
        let value = if scale >= self.scale {
            self.value * Self::ten_pow(scale - self.scale)
        } else {
            self.value / Self::ten_pow(self.scale - scale)
        };
        Self { value, scale }
    }

    fn multiply(&self, other: &Self, scale: u32) -> Self {
        let full_scale = self.scale + other.scale;
        Self {
            value: &self.value * &other.value,
            scale: full_scale,
        }
        .rescale(full_scale.min(scale.max(self.scale).max(other.scale)))
    }

    fn divide(&self, other: &Self, scale: u32) -> Result<Self, String> {
        if other.value.is_zero() {
            return Err("division by zero".into());
        }
        let exponent = scale as i64 + other.scale as i64 - self.scale as i64;
        let numerator = if exponent >= 0 {
            &self.value * Self::ten_pow(exponent as u32)
        } else {
            &self.value / Self::ten_pow((-exponent) as u32)
        };
        Ok(Self {
            value: numerator / &other.value,
            scale,
        })
    }

    fn remainder(&self, other: &Self, scale: u32) -> Result<Self, String> {
        let quotient = self.divide(other, scale)?;
        let product = quotient.multiply(other, scale + other.scale);
        Ok(self.add(&product, true))
    }

    fn exponent(&self, other: &Self, scale: u32) -> Result<Self, String> {
        if other.scale != 0 {
            return Err("exponent is not an integer".into());
        }
        let exponent = other
            .clone()
            .rescale(0)
            .value
            .to_i32()
            .filter(|value| value.unsigned_abs() <= 10000)
            .ok_or("exponent out of range")?;
        if self
            .value
            .bits()
            .saturating_mul(exponent.unsigned_abs() as u64)
            > 1_000_000
        {
            return Err("result too large".into());
        }
        if exponent >= 0 {
            let exponent = exponent as u32;
            let value = self.value.pow(exponent);
            let result_scale = self.scale.saturating_mul(exponent);
            if result_scale > 100_000 {
                return Err("result scale too large".into());
            }
            Ok(Self {
                value,
                scale: result_scale,
            }
            .rescale(result_scale.min(scale.max(self.scale))))
        } else {
            Self::integer(1).divide(&self.exponent(&Self::integer(-exponent), scale)?, scale)
        }
    }

    fn format(&self) -> String {
        if self.scale == 0 || self.value.is_zero() {
            return self.value.to_string();
        }
        let negative = self.value.is_negative();
        let digits = self.value.abs().to_string();
        let scale = self.scale as usize;
        let padded = if digits.len() < scale {
            format!("{}{}", "0".repeat(scale - digits.len()), digits)
        } else {
            digits
        };
        let split = padded.len() - scale;
        format!(
            "{}{}.{}",
            if negative { "-" } else { "" },
            &padded[..split],
            &padded[split..]
        )
    }

    fn float(&self, precision: usize) -> Result<DBig, String> {
        let value = DBig::from_str(&format!("{}e-{}", self.value, self.scale))
            .map_err(|_| "invalid decimal")?;
        Ok(value.with_precision(precision).value())
    }

    fn from_float(value: DBig, scale: u32) -> Result<Self, String> {
        let repr = value.repr();
        if !repr.is_finite() || repr.exponent().unsigned_abs() > 100_000 {
            return Err("result out of range".into());
        }
        let significand = repr
            .significand()
            .to_string()
            .parse::<BigInt>()
            .map_err(|_| "invalid decimal result")?;
        let exponent = repr.exponent() + scale as isize;
        let value = if exponent >= 0 {
            significand * Self::ten_pow(exponent as u32)
        } else {
            significand / Self::ten_pow((-exponent) as u32)
        };
        Ok(Self { value, scale })
    }
}

pub fn bc(
    arguments: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let mut quiet = false;
    let mut math = false;
    let mut files = Vec::new();
    let mut options = true;
    for argument in arguments {
        if !options {
            files.push(argument.clone());
            continue;
        }
        match argument.to_str() {
            Some("--help") => return i32::from(output.write_all(HELP.as_bytes()).is_err()),
            Some("-v" | "--version") => {
                return i32::from(
                    writeln!(output, "bc (wbash) {}", env!("CARGO_PKG_VERSION")).is_err(),
                );
            }
            Some("-q" | "--quiet") => quiet = true,
            Some("-s" | "--standard" | "-w" | "--warn" | "-i" | "--interactive") => {}
            Some("-l" | "--mathlib") => math = true,
            Some("--") => options = false,
            Some(option) if option.starts_with('-') => {
                let _ = writeln!(errors, "bc: invalid option '{option}'; try 'bc --help'");
                return 1;
            }
            Some(_) => files.push(argument.clone()),
            None => {
                let _ = writeln!(errors, "bc: invalid argument encoding");
                return 1;
            }
        }
    }
    if !quiet && std::io::stdin().is_terminal() {
        let _ = writeln!(output, "bc (wbash) {}", env!("CARGO_PKG_VERSION"));
    }
    let mut calculator = Calculator {
        variables: BTreeMap::new(),
        scale: if math { 20 } else { 0 },
        math,
    };
    for path in files {
        let file = match std::fs::File::open(crate::files::windows_path(&path)) {
            Ok(file) => file,
            Err(error) => {
                let _ = writeln!(errors, "bc: {}: {error}", path.to_string_lossy());
                return 1;
            }
        };
        match calculator.process(file, output) {
            Ok(false) => return 0,
            Ok(true) => (),
            Err(error) => {
                let _ = writeln!(errors, "bc: {error}");
                return 1;
            }
        }
    }
    match calculator.process(input, output) {
        Ok(_) => 0,
        Err(error) => {
            let _ = writeln!(errors, "bc: {error}");
            1
        }
    }
}

struct Calculator {
    variables: BTreeMap<String, Decimal>,
    scale: u32,
    math: bool,
}

impl Calculator {
    fn process(&mut self, input: impl Read, output: &mut dyn Write) -> Result<bool, String> {
        let mut reader = BufReader::new(input);
        let mut line = String::new();
        let mut statement = String::new();
        let mut comment = false;
        loop {
            line.clear();
            if reader
                .read_line(&mut line)
                .map_err(|error| error.to_string())?
                == 0
            {
                if comment {
                    return Err("unterminated comment".into());
                }
                return self.emit(&statement, output);
            }
            let line = line.replace("\r\n", "\n");
            let mut characters = line.chars().peekable();
            while let Some(character) = characters.next() {
                if comment {
                    if character == '*' && characters.peek() == Some(&'/') {
                        characters.next();
                        comment = false;
                    }
                } else if character == '/' && characters.peek() == Some(&'*') {
                    characters.next();
                    statement.push(' ');
                    comment = true;
                } else if character == '#' {
                    for remaining in characters.by_ref() {
                        if remaining == '\n' {
                            break;
                        }
                    }
                    if !self.emit(&statement, output)? {
                        return Ok(false);
                    }
                    statement.clear();
                } else if character == '\\' && characters.peek() == Some(&'\n') {
                    characters.next();
                } else if matches!(character, '\n' | ';') {
                    if !self.emit(&statement, output)? {
                        return Ok(false);
                    }
                    statement.clear();
                } else {
                    statement.push(character);
                }
                if statement.len() > 1_000_000 {
                    return Err("expression too long".into());
                }
            }
        }
    }

    fn emit(&mut self, source: &str, output: &mut dyn Write) -> Result<bool, String> {
        let source = source.trim();
        if source == "quit" {
            return Ok(false);
        }
        if !source.is_empty()
            && let Some(value) = self.statement(source)?
        {
            writeln!(output, "{}", value.format()).map_err(|error| error.to_string())?;
            output.flush().map_err(|error| error.to_string())?;
        }
        Ok(true)
    }

    fn statement(&mut self, source: &str) -> Result<Option<Decimal>, String> {
        if let Some((name, expression)) = assignment(source) {
            let value = self.expression(expression)?;
            if name == "scale" {
                self.scale = value
                    .clone()
                    .rescale(0)
                    .value
                    .to_u32()
                    .filter(|scale| *scale <= 1000)
                    .ok_or("scale out of range")?;
            } else {
                self.variables.insert(name.to_owned(), value.clone());
            }
            return Ok(None);
        }
        self.expression(source).map(Some)
    }

    fn expression(&mut self, source: &str) -> Result<Decimal, String> {
        let tokens = lex(source)?;
        let mut parser = Parser {
            tokens: &tokens,
            index: 0,
            calculator: self,
        };
        let value = parser.parse(0)?;
        if parser.index != tokens.len() {
            return Err("syntax error".into());
        }
        Ok(value)
    }
}

fn assignment(source: &str) -> Option<(&str, &str)> {
    let (name, expression) = source.split_once('=')?;
    let name = name.trim();
    (valid_name(name) && !expression.starts_with('=') && !source.contains("=="))
        .then_some((name, expression))
}

fn valid_name(name: &str) -> bool {
    let mut characters = name.chars();
    characters
        .next()
        .is_some_and(|character| character.is_ascii_alphabetic() || character == '_')
        && characters.all(|character| character.is_ascii_alphanumeric() || character == '_')
}

#[derive(Clone, Debug, PartialEq)]
enum Token {
    Number(Decimal),
    Name(String),
    Operator(char),
    Left,
    Right,
    Comma,
}

fn lex(source: &str) -> Result<Vec<Token>, String> {
    let characters: Vec<char> = source.chars().collect();
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < characters.len() {
        let character = characters[index];
        if character.is_whitespace() {
            index += 1;
            continue;
        }
        if character.is_ascii_digit() || character == '.' {
            let start = index;
            let mut dot = false;
            while index < characters.len()
                && (characters[index].is_ascii_digit() || characters[index] == '.' && !dot)
            {
                if characters[index] == '.' {
                    dot = true;
                }
                index += 1;
            }
            let text: String = characters[start..index].iter().collect();
            let (whole, fraction) = text.split_once('.').unwrap_or((&text, ""));
            let digits = format!("{}{}", if whole.is_empty() { "0" } else { whole }, fraction);
            let value = digits.parse::<BigInt>().map_err(|_| "invalid number")?;
            tokens.push(Token::Number(Decimal {
                value,
                scale: fraction.len() as u32,
            }));
            if fraction.len() > 100_000 {
                return Err("number scale too large".into());
            }
            continue;
        }
        if character.is_ascii_alphabetic() || character == '_' {
            let start = index;
            index += 1;
            while index < characters.len()
                && (characters[index].is_ascii_alphanumeric() || characters[index] == '_')
            {
                index += 1;
            }
            tokens.push(Token::Name(characters[start..index].iter().collect()));
            continue;
        }
        tokens.push(match character {
            '(' => Token::Left,
            ')' => Token::Right,
            ',' => Token::Comma,
            '+' | '-' | '*' | '/' | '%' | '^' => Token::Operator(character),
            _ => return Err(format!("illegal character '{character}'")),
        });
        index += 1;
        if tokens.len() > 512 {
            return Err("expression too complex".into());
        }
    }
    Ok(tokens)
}

struct Parser<'a, 'b> {
    tokens: &'a [Token],
    index: usize,
    calculator: &'b mut Calculator,
}

impl Parser<'_, '_> {
    fn parse(&mut self, minimum: u8) -> Result<Decimal, String> {
        let token = self.tokens.get(self.index).cloned().ok_or("syntax error")?;
        self.index += 1;
        let mut left = match token {
            Token::Number(value) => value,
            Token::Operator('-') => {
                let mut value = self.parse(6)?;
                value.value = -value.value;
                value
            }
            Token::Operator('+') => self.parse(6)?,
            Token::Left => {
                let value = self.parse(0)?;
                if self.tokens.get(self.index) != Some(&Token::Right) {
                    return Err("missing closing parenthesis".into());
                }
                self.index += 1;
                value
            }
            Token::Name(name) => {
                if self.tokens.get(self.index) == Some(&Token::Left) {
                    self.index += 1;
                    let value = self.parse(0)?;
                    let second = if self.tokens.get(self.index) == Some(&Token::Comma) {
                        self.index += 1;
                        Some(self.parse(0)?)
                    } else {
                        None
                    };
                    if self.tokens.get(self.index) != Some(&Token::Right) {
                        return Err("missing closing parenthesis".into());
                    }
                    self.index += 1;
                    self.function(&name, value, second)?
                } else if name == "scale" {
                    Decimal::integer(self.calculator.scale)
                } else if name == "ibase" || name == "obase" {
                    Decimal::integer(10)
                } else {
                    self.calculator
                        .variables
                        .get(&name)
                        .cloned()
                        .unwrap_or_else(|| Decimal::integer(0))
                }
            }
            _ => return Err("syntax error".into()),
        };
        while let Some(Token::Operator(operator)) = self.tokens.get(self.index) {
            let (precedence, right_associative) = match operator {
                '+' | '-' => (1, false),
                '*' | '/' | '%' => (2, false),
                '^' => (3, true),
                _ => break,
            };
            if precedence < minimum {
                break;
            }
            let operator = *operator;
            self.index += 1;
            let right = self.parse(precedence + u8::from(!right_associative))?;
            left = match operator {
                '+' => left.add(&right, false),
                '-' => left.add(&right, true),
                '*' => left.multiply(&right, self.calculator.scale),
                '/' => left.divide(&right, self.calculator.scale)?,
                '%' => left.remainder(&right, self.calculator.scale)?,
                '^' => left.exponent(&right, self.calculator.scale)?,
                _ => unreachable!(),
            };
        }
        Ok(left)
    }

    fn function(
        &self,
        name: &str,
        value: Decimal,
        second: Option<Decimal>,
    ) -> Result<Decimal, String> {
        if self.calculator.math && matches!(name, "s" | "c" | "a" | "l" | "e" | "j") {
            return self.math_function(name, value, second);
        }
        if second.is_some() {
            return Err("unexpected argument".into());
        }
        match name {
            "scale" => Ok(Decimal::integer(value.scale)),
            "length" => Ok(Decimal::integer(value.value.abs().to_string().len())),
            "sqrt" => {
                if value.value.is_negative() {
                    return Err("square root of a negative number".into());
                }
                let scale = self.calculator.scale.max(value.scale);
                let exponent = scale as i64 * 2 - value.scale as i64;
                let radicand = if exponent >= 0 {
                    value.value * Decimal::ten_pow(exponent as u32)
                } else {
                    value.value / Decimal::ten_pow((-exponent) as u32)
                };
                let mut root = BigInt::zero();
                let mut bit = BigInt::from(1u8) << radicand.bits().div_ceil(2);
                while !bit.is_zero() {
                    let candidate = &root + &bit;
                    if &candidate * &candidate <= radicand {
                        root = candidate;
                    }
                    bit >>= 1;
                }
                Ok(Decimal { value: root, scale })
            }
            _ => Err(format!("undefined function '{name}'")),
        }
    }

    fn math_function(
        &self,
        name: &str,
        value: Decimal,
        second: Option<Decimal>,
    ) -> Result<Decimal, String> {
        let scale = self.calculator.scale;
        let integer_digits = value.clone().rescale(0).value.abs().to_string().len();
        if integer_digits > 5 {
            return Err("math argument out of range".into());
        }
        let magnitude = value
            .clone()
            .rescale(0)
            .value
            .abs()
            .to_usize()
            .ok_or("math argument out of range")?;
        if magnitude > 10_000 {
            return Err("math argument out of range".into());
        }
        let precision = scale as usize + 32 + magnitude + integer_digits;
        let input = value.float(precision)?;
        let result = match name {
            "s" if second.is_none() => input.sin(),
            "c" if second.is_none() => input.cos(),
            "a" if second.is_none() => input.atan(),
            "l" if second.is_none() => {
                if value.value <= BigInt::zero() {
                    return Err("logarithm of a nonpositive number".into());
                }
                input.ln()
            }
            "e" if second.is_none() => input.exp(),
            "j" => {
                let order = value
                    .rescale(0)
                    .value
                    .to_i32()
                    .filter(|order| order.unsigned_abs() <= 1000)
                    .ok_or("Bessel order out of range")?;
                let argument = second.ok_or("j requires two arguments")?.float(precision)?;
                bessel(order, argument, precision)?
            }
            _ => return Err("unexpected argument".into()),
        };
        Decimal::from_float(result, scale)
    }
}

fn bessel(order: i32, argument: DBig, precision: usize) -> Result<DBig, String> {
    let order_abs = order.unsigned_abs();
    let half = argument / DBig::from(2).with_precision(precision).value();
    let square = -(&half * &half);
    let mut term = DBig::from(1).with_precision(precision).value();
    for index in 1..=order_abs {
        term = term * &half / DBig::from(index).with_precision(precision).value();
    }
    let mut sum = term.clone();
    for index in 1..=100_000u32 {
        term = term * &square
            / DBig::from(index as u64 * (index as u64 + order_abs as u64))
                .with_precision(precision)
                .value();
        let next = &sum + &term;
        if next == sum {
            return Ok(if order < 0 && order_abs % 2 == 1 {
                -sum
            } else {
                sum
            });
        }
        sum = next;
    }
    Err("Bessel series did not converge".into())
}
