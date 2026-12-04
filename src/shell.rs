use std::env;
use std::ffi::{OsStr, OsString};
use std::io;
use std::iter::Peekable;
use std::ops::Range;

use crate::aliases::Aliases;
use crate::glob::PatternLocale;
use crate::shell_state::Invocation;

#[derive(Clone, Default)]
pub struct Word {
    pub text: String,
    pub wildcards: Vec<usize>,
    pub pattern_literals: Vec<usize>,
    pub pattern_escapes: Vec<usize>,
    split_positions: Vec<usize>,
    field_split_candidates: Vec<usize>,
    field_boundaries: Vec<(usize, bool)>,
    expansions: Vec<Expansion>,
    drop_if_empty: bool,
    preserve_empty: bool,
}

#[derive(Clone)]
struct Expansion {
    start: usize,
    end: usize,
    kind: ExpansionKind,
    expand_globs: bool,
    split_fields: bool,
}

#[derive(Clone)]
enum ExpansionKind {
    Variable(String),
    Indirect(String),
    ArrayElement(String, String),
    ArrayElementLength(String, String),
    ArrayValues(String, bool),
    ArrayIndices(String, bool),
    ArrayLength(String),
    DefaultValue(Box<ParameterExpansion>),
    PatternRemoval(Box<PatternRemoval>),
    PatternReplacement(Box<PatternReplacement>),
    Substring(Box<ParameterSubstring>),
    Positional(usize),
    PositionalAt,
    PositionalStar,
    JoinedPositionalAt,
    ParameterCount,
    ParameterLength(String),
    Status,
    ShellPid,
    LastBackgroundPid,
    Home,
    Command(String),
    Arithmetic(String),
    AnsiUnicode(u32),
}

#[derive(Clone)]
struct ParameterExpansion {
    name: String,
    null_is_unset: bool,
    alternate: bool,
    assign: bool,
    word: Word,
}

#[derive(Clone)]
struct PatternRemoval {
    name: String,
    prefix: bool,
    longest: bool,
    pattern: Word,
}

#[derive(Clone)]
struct PatternReplacement {
    name: String,
    all: bool,
    prefix: bool,
    suffix: bool,
    pattern: Word,
    replacement: Word,
}

#[derive(Clone, Copy)]
struct PatternReplacementMode {
    all: bool,
    prefix: bool,
    suffix: bool,
}

enum PatternInput {
    Scalar(OsString),
    Elements(Vec<OsString>, bool),
}

#[derive(Clone)]
struct ParameterSubstring {
    name: String,
    offset: String,
    length: Option<String>,
    join_with_space: bool,
}

enum SubstringValue {
    Scalar(OsString),
    Positionals(Range<usize>),
    Array(Vec<(usize, OsString)>, bool),
}

pub trait ExpansionContext {
    fn variable(&self, name: &str) -> Option<OsString>;
    fn array_entries(&self, name: &str) -> Option<Vec<(usize, OsString)>>;
    fn array_values(&self, name: &str) -> Option<Vec<OsString>> {
        self.array_entries(name)
            .map(|entries| entries.into_iter().map(|(_, value)| value).collect())
            .or_else(|| self.variable(name).map(|value| vec![value]))
    }
    fn array_element(&self, name: &str, index: i64) -> Option<OsString>;
    fn nounset(&self) -> bool;
    fn assign(&mut self, name: &str, value: &str) -> io::Result<()>;
    fn substitute(&mut self, source: &str, status: i32) -> io::Result<(String, i32)>;
    fn arithmetic(&mut self, expression: &str) -> io::Result<i64>;
    fn fail_expansion(&mut self, message: String) -> io::Error;
    fn pattern_locale(&self) -> PatternLocale;
    fn pattern_matches(&self, pattern: &Word, text: &[u8]) -> bool;
    fn shell_pid(&self) -> u32;
    fn last_background_pid(&self) -> Option<u32>;
}

#[derive(Debug)]
pub(crate) struct UnboundParameter(String);

impl UnboundParameter {
    pub(crate) fn error(name: impl Into<String>) -> io::Error {
        io::Error::other(Self(name.into()))
    }

    pub(crate) fn is(error: &io::Error) -> bool {
        error.get_ref().is_some_and(|source| source.is::<Self>())
    }
}

impl std::fmt::Display for UnboundParameter {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: unbound variable", self.0)
    }
}

impl std::error::Error for UnboundParameter {}

#[derive(Debug)]
pub(crate) struct BadArraySubstitution(String);

impl std::fmt::Display for BadArraySubstitution {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: bad substitution", self.0)
    }
}

impl std::error::Error for BadArraySubstitution {}

impl Word {
    pub fn split(self) -> Vec<Self> {
        let word = self;
        if word.text.is_empty()
            && word.drop_if_empty
            && !word.preserve_empty
            && word.field_boundaries.is_empty()
        {
            return Vec::new();
        }
        let mut fields = Vec::new();
        let mut start = 0;
        for (boundary, preserve_empty) in &word.field_boundaries {
            let mut part = word.slice(start, *boundary);
            part.drop_if_empty = word.drop_if_empty;
            part.preserve_empty = *preserve_empty;
            fields.extend(part.split_fields());
            start = *boundary;
        }
        let mut part = word.slice(start, word.text.len());
        part.drop_if_empty = word.drop_if_empty;
        part.preserve_empty = word.preserve_empty
            || word
                .field_boundaries
                .last()
                .is_some_and(|(position, preserve)| *position == word.text.len() && *preserve);
        fields.extend(part.split_fields());
        fields
    }

    fn split_fields(self) -> Vec<Self> {
        if self.split_positions.is_empty() {
            if self.text.is_empty() && self.drop_if_empty && !self.preserve_empty {
                return Vec::new();
            }
            return vec![self];
        }
        let mut fields = Vec::new();
        let mut start = 0;
        for separator in &self.split_positions {
            if *separator > start {
                fields.push(self.slice(start, *separator));
            }
            start = *separator + 1;
        }
        if start < self.text.len() {
            fields.push(self.slice(start, self.text.len()));
        }
        fields
    }

    pub fn is_assignment(&self) -> bool {
        self.text.split_once('=').is_some_and(|(name, _)| {
            valid_variable_name(name) || indexed_assignment(&self.text).is_some()
        })
    }

    pub(crate) fn has_expansions(&self) -> bool {
        !self.expansions.is_empty()
    }

    fn variable_name(&self) -> Option<&str> {
        (self.expansions.is_empty() && valid_variable_name(&self.text))
            .then_some(self.text.as_str())
    }

    pub fn literal(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            ..Self::default()
        }
    }

    pub fn without_field_splitting(mut self) -> Self {
        for expansion in &mut self.expansions {
            expansion.split_fields = false;
            match &mut expansion.kind {
                ExpansionKind::PositionalAt => expansion.kind = ExpansionKind::JoinedPositionalAt,
                ExpansionKind::Substring(substring) if substring.name == "@" => {
                    substring.join_with_space = true;
                }
                _ => {}
            }
        }
        self
    }

    pub(crate) fn without_splitting_or_globbing(mut self) -> Self {
        for expansion in &mut self.expansions {
            expansion.split_fields = false;
            expansion.expand_globs = false;
        }
        self.pattern_literals.append(&mut self.wildcards);
        self.pattern_literals.sort_unstable();
        self.split_positions.clear();
        self.field_split_candidates.clear();
        self.field_boundaries.clear();
        self.preserve_empty = true;
        self
    }

    pub(crate) fn without_field_split_metadata(mut self) -> Self {
        self.split_positions.clear();
        self.field_split_candidates.clear();
        self.field_boundaries.clear();
        self.preserve_empty = true;
        self
    }

    fn needs_expansion_worker(&self) -> bool {
        indexed_assignment(&self.text).is_some()
            || self.expansions.iter().any(|expansion| {
                matches!(
                    expansion.kind,
                    ExpansionKind::Command(_)
                        | ExpansionKind::Arithmetic(_)
                        | ExpansionKind::Indirect(_)
                        | ExpansionKind::ArrayElement(_, _)
                        | ExpansionKind::ArrayElementLength(_, _)
                        | ExpansionKind::Substring(_)
                ) || matches!(
                    &expansion.kind,
                    ExpansionKind::DefaultValue(parameter)
                        if parameter.word.needs_expansion_worker()
                ) || match &expansion.kind {
                    ExpansionKind::PatternRemoval(removal) => {
                        array_parameter(&removal.name).is_some()
                            || removal.pattern.needs_expansion_worker()
                    }
                    ExpansionKind::PatternReplacement(replacement) => {
                        array_parameter(&replacement.name).is_some()
                            || replacement.pattern.needs_expansion_worker()
                            || replacement.replacement.needs_expansion_worker()
                    }
                    _ => false,
                }
            })
    }

    fn slice(&self, start: usize, end: usize) -> Self {
        Self {
            text: self.text[start..end].to_owned(),
            wildcards: self
                .wildcards
                .iter()
                .filter(|position| (start..end).contains(position))
                .map(|position| position - start)
                .collect(),
            pattern_literals: self
                .pattern_literals
                .iter()
                .filter(|position| (start..end).contains(position))
                .map(|position| position - start)
                .collect(),
            pattern_escapes: Vec::new(),
            split_positions: self
                .split_positions
                .iter()
                .filter(|position| (start..end).contains(position))
                .map(|position| position - start)
                .collect(),
            field_split_candidates: self
                .field_split_candidates
                .iter()
                .filter(|position| (start..end).contains(position))
                .map(|position| position - start)
                .collect(),
            field_boundaries: Vec::new(),
            expansions: self
                .expansions
                .iter()
                .filter(|expansion| expansion.start >= start && expansion.end <= end)
                .map(|expansion| Expansion {
                    start: expansion.start - start,
                    end: expansion.end - start,
                    kind: expansion.kind.clone(),
                    expand_globs: expansion.expand_globs,
                    split_fields: expansion.split_fields,
                })
                .collect(),
            drop_if_empty: false,
            preserve_empty: false,
        }
    }

    fn append_word(&mut self, word: &Self) {
        let offset = self.text.len();
        self.text.push_str(&word.text);
        self.wildcards
            .extend(word.wildcards.iter().map(|position| position + offset));
        self.pattern_literals.extend(
            word.pattern_literals
                .iter()
                .map(|position| position + offset),
        );
        self.pattern_escapes.extend(
            word.pattern_escapes
                .iter()
                .map(|position| position + offset),
        );
        self.split_positions.extend(
            word.split_positions
                .iter()
                .map(|position| position + offset),
        );
        self.field_split_candidates.extend(
            word.field_split_candidates
                .iter()
                .map(|position| position + offset),
        );
        self.field_boundaries.extend(
            word.field_boundaries
                .iter()
                .map(|(position, preserve_empty)| (position + offset, *preserve_empty)),
        );
        self.expansions
            .extend(word.expansions.iter().map(|expansion| Expansion {
                start: expansion.start + offset,
                end: expansion.end + offset,
                kind: expansion.kind.clone(),
                expand_globs: expansion.expand_globs,
                split_fields: expansion.split_fields,
            }));
        self.drop_if_empty |= word.drop_if_empty;
        self.preserve_empty |= word.preserve_empty;
    }

    fn expand_brace_sequences(self) -> Vec<Self> {
        let Some((open, close, alternatives)) = brace_expansion(&self) else {
            return vec![self];
        };
        let mut expanded = Vec::new();
        for alternative in alternatives {
            let word = expand_unbraced_parameter_brace(&self, open, close, &alternative)
                .unwrap_or_else(|| {
                    let mut word = Self::default();
                    word.append_word(&self.slice(0, open));
                    word.append_word(&alternative);
                    word.append_word(&self.slice(close + 1, self.text.len()));
                    word
                });
            expanded.extend(word.expand_brace_sequences());
        }
        expanded
    }

    pub fn resolve(
        self,
        assignment: bool,
        previous_status: i32,
        substitution_status: &mut Option<i32>,
        invocation: &Invocation,
        context: &mut impl ExpansionContext,
    ) -> io::Result<Self> {
        if self.expansions.is_empty() {
            return Ok(self);
        }
        let mut resolved = Self {
            drop_if_empty: self.drop_if_empty,
            preserve_empty: self.preserve_empty,
            ..Self::default()
        };
        let mut cursor = 0;
        for expansion in &self.expansions {
            self.append_literal(&mut resolved, cursor, expansion.start);
            let array_index = match &expansion.kind {
                ExpansionKind::ArrayElement(_, index)
                | ExpansionKind::ArrayElementLength(_, index) => Some(index.as_str()),
                ExpansionKind::PatternRemoval(removal) => {
                    array_parameter(&removal.name).map(|(_, index)| index)
                }
                ExpansionKind::PatternReplacement(replacement) => {
                    array_parameter(&replacement.name).map(|(_, index)| index)
                }
                _ => None,
            };
            if array_index.is_some_and(|index| index.trim().is_empty()) {
                return Err(io::Error::other(BadArraySubstitution(
                    self.text[expansion.start..expansion.end].to_owned(),
                )));
            }
            let status = substitution_status.unwrap_or(previous_status);
            let mut parameter_word = None;
            let variable_expansion = matches!(
                &expansion.kind,
                ExpansionKind::Variable(_)
                    | ExpansionKind::Indirect(_)
                    | ExpansionKind::ArrayElement(_, _)
                    | ExpansionKind::ArrayElementLength(_, _)
                    | ExpansionKind::ArrayLength(_)
                    | ExpansionKind::DefaultValue { .. }
                    | ExpansionKind::PatternRemoval { .. }
                    | ExpansionKind::PatternReplacement { .. }
                    | ExpansionKind::ParameterLength(_)
                    | ExpansionKind::Substring(_)
                    | ExpansionKind::Positional(_)
                    | ExpansionKind::Status
                    | ExpansionKind::LastBackgroundPid
                    | ExpansionKind::Command(_)
                    | ExpansionKind::Arithmetic(_)
            );
            let value = match &expansion.kind {
                ExpansionKind::Variable(name) => {
                    match scalar_parameter_value(name, status, invocation, context) {
                        Some(value) => Some(value),
                        None if context.nounset() => return Err(UnboundParameter::error(name)),
                        None => None,
                    }
                }
                ExpansionKind::Indirect(name) => {
                    let Some(target) = scalar_parameter_value(name, status, invocation, context)
                    else {
                        if context.nounset() {
                            return Err(UnboundParameter::error(name));
                        }
                        cursor = expansion.end;
                        continue;
                    };
                    let target = parameter_text(name, &target, context)?;
                    let value = if let Some((array_name, index)) = array_parameter(target) {
                        if matches!(index, "@" | "*") {
                            None
                        } else {
                            let index = resolve_array_index(
                                index,
                                assignment,
                                status,
                                substitution_status,
                                invocation,
                                context,
                            )?;
                            context.array_element(array_name, index)
                        }
                    } else {
                        scalar_parameter_value(target, status, invocation, context)
                    };
                    match value {
                        Some(value) => Some(value),
                        None if context.nounset() => {
                            return Err(UnboundParameter::error(target));
                        }
                        None => None,
                    }
                }
                ExpansionKind::ArrayElement(name, index) => {
                    let index = resolve_array_index(
                        index,
                        assignment,
                        status,
                        substitution_status,
                        invocation,
                        context,
                    )?;
                    match context.array_element(name, index) {
                        Some(value) => Some(value),
                        None if context.nounset() => {
                            return Err(UnboundParameter::error(format!("{name}[{index}]")));
                        }
                        None => None,
                    }
                }
                ExpansionKind::ArrayElementLength(name, index) => {
                    let index = resolve_array_index(
                        index,
                        assignment,
                        status,
                        substitution_status,
                        invocation,
                        context,
                    )?;
                    let value = context.array_element(name, index);
                    let length = match value {
                        Some(value) => parameter_unit_length(
                            parameter_text(&format!("{name}[{index}]"), &value, context)?,
                            context.pattern_locale(),
                        ),
                        None if context.nounset() => {
                            return Err(UnboundParameter::error(format!("{name}[{index}]")));
                        }
                        None => 0,
                    };
                    Some(length.to_string().into())
                }
                ExpansionKind::ArrayValues(name, joined)
                | ExpansionKind::ArrayIndices(name, joined) => {
                    let indices = matches!(expansion.kind, ExpansionKind::ArrayIndices(..));
                    let values = if indices {
                        if let Some(entries) = context.array_entries(name) {
                            entries
                                .into_iter()
                                .map(|(index, _)| OsString::from(index.to_string()))
                                .collect::<Vec<_>>()
                        } else {
                            context
                                .variable(name)
                                .map(|_| OsString::from("0"))
                                .into_iter()
                                .collect()
                        }
                    } else {
                        context.array_values(name).unwrap_or_default()
                    };
                    let ifs = parameter_ifs(context);
                    let values = values
                        .iter()
                        .enumerate()
                        .map(|(index, value)| (index, value.as_os_str()));
                    let expand_globs = expansion.expand_globs && !assignment;
                    let split_fields = expansion.split_fields && !assignment;
                    if indices && *joined && split_fields && ifs.is_empty() {
                        append_positional_star(
                            &mut resolved,
                            values,
                            " ",
                            expand_globs,
                            false,
                            &ifs,
                        )?;
                    } else if *joined || assignment {
                        let separator = if *joined {
                            &ifs[..ifs.chars().next().map_or(0, char::len_utf8)]
                        } else {
                            " "
                        };
                        append_positional_star(
                            &mut resolved,
                            values,
                            separator,
                            expand_globs,
                            split_fields,
                            &ifs,
                        )?;
                    } else {
                        append_positional_at(
                            &mut resolved,
                            values,
                            expand_globs,
                            split_fields,
                            &ifs,
                        )?;
                    }
                    cursor = expansion.end;
                    continue;
                }
                ExpansionKind::ArrayLength(name) => {
                    let values = context.array_values(name);
                    if values.is_none() && context.nounset() {
                        return Err(UnboundParameter::error(name));
                    }
                    Some(values.map_or(0, |values| values.len()).to_string().into())
                }
                ExpansionKind::DefaultValue(parameter) => {
                    let ParameterExpansion {
                        name,
                        null_is_unset,
                        alternate,
                        assign,
                        word,
                    } = parameter.as_ref();
                    let value = scalar_parameter_value(name, status, invocation, context);
                    let is_set = value.is_some()
                        && (!null_is_unset
                            || value.as_ref().is_some_and(|value| !value.is_empty()));
                    if *alternate {
                        if is_set {
                            let alternate = word.clone().resolve(
                                assignment,
                                previous_status,
                                substitution_status,
                                invocation,
                                context,
                            )?;
                            parameter_word = Some(alternate);
                            None
                        } else {
                            Some(String::new().into())
                        }
                    } else if is_set {
                        value
                    } else {
                        let fallback = word.clone().resolve(
                            assignment,
                            previous_status,
                            substitution_status,
                            invocation,
                            context,
                        )?;
                        if *assign {
                            context.assign(name, &fallback.text)?;
                        }
                        parameter_word = Some(fallback);
                        None
                    }
                }
                ExpansionKind::PatternRemoval(removal) => {
                    let PatternRemoval {
                        name,
                        prefix,
                        longest,
                        pattern,
                    } = removal.as_ref();
                    let Some(input) = pattern_input(
                        name,
                        assignment,
                        status,
                        substitution_status,
                        invocation,
                        context,
                    )?
                    else {
                        cursor = expansion.end;
                        continue;
                    };
                    let pattern = pattern
                        .clone()
                        .resolve(
                            assignment,
                            previous_status,
                            substitution_status,
                            invocation,
                            context,
                        )?
                        .without_field_splitting();
                    input.apply(
                        name,
                        &mut resolved,
                        expansion,
                        assignment,
                        &parameter_ifs(context),
                        |value| {
                            Ok(remove_parameter_pattern(
                                value,
                                &pattern,
                                *prefix,
                                *longest,
                                context.pattern_locale(),
                                context,
                            ))
                        },
                    )?
                }
                ExpansionKind::PatternReplacement(replacement) => {
                    let PatternReplacement {
                        name,
                        all,
                        prefix,
                        suffix,
                        pattern,
                        replacement,
                    } = replacement.as_ref();
                    let Some(input) = pattern_input(
                        name,
                        assignment,
                        status,
                        substitution_status,
                        invocation,
                        context,
                    )?
                    else {
                        cursor = expansion.end;
                        continue;
                    };
                    let pattern = pattern
                        .clone()
                        .resolve(
                            assignment,
                            previous_status,
                            substitution_status,
                            invocation,
                            context,
                        )?
                        .without_field_splitting();
                    let replacement = replacement
                        .clone()
                        .resolve(
                            assignment,
                            previous_status,
                            substitution_status,
                            invocation,
                            context,
                        )?
                        .without_field_splitting();
                    let mode = PatternReplacementMode {
                        all: *all,
                        prefix: *prefix,
                        suffix: *suffix,
                    };
                    input.apply(
                        name,
                        &mut resolved,
                        expansion,
                        assignment,
                        &parameter_ifs(context),
                        |value| {
                            replace_parameter_pattern(
                                value,
                                &pattern,
                                &replacement.text,
                                mode,
                                context.pattern_locale(),
                                context,
                            )
                            .ok_or_else(|| context.fail_expansion("bad substitution".to_owned()))
                        },
                    )?
                }
                ExpansionKind::Substring(substring) => match substring.resolve(
                    previous_status,
                    substitution_status,
                    invocation,
                    context,
                )? {
                    SubstringValue::Scalar(value) => Some(value),
                    SubstringValue::Positionals(range) => {
                        let ifs = context
                            .variable("IFS")
                            .and_then(|value| value.into_string().ok())
                            .unwrap_or_else(|| " \t\n".to_owned());
                        substring.append_positionals(
                            &mut resolved,
                            positional_values(invocation, range),
                            substring.name == "@",
                            &ifs,
                            expansion,
                            assignment,
                        )?;
                        cursor = expansion.end;
                        continue;
                    }
                    SubstringValue::Array(values, at) => {
                        substring.append_positionals(
                            &mut resolved,
                            values
                                .iter()
                                .map(|(index, value)| (*index, value.as_os_str())),
                            at,
                            &parameter_ifs(context),
                            expansion,
                            assignment,
                        )?;
                        cursor = expansion.end;
                        continue;
                    }
                },
                ExpansionKind::Positional(index) => match invocation.positional(*index) {
                    Some(value) if value.to_str().is_none() => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("positional parameter {index} is not valid Unicode"),
                        ));
                    }
                    None if context.nounset() => {
                        return Err(UnboundParameter::error(format!("${index}")));
                    }
                    value => value.map(Into::into),
                },
                ExpansionKind::PositionalAt => {
                    let ifs = context
                        .variable("IFS")
                        .and_then(|value| value.into_string().ok())
                        .unwrap_or_else(|| " \t\n".to_owned());
                    append_positional_at(
                        &mut resolved,
                        positional_values(invocation, 1..invocation.arguments.len() + 1),
                        expansion.expand_globs,
                        expansion.split_fields,
                        &ifs,
                    )?;
                    cursor = expansion.end;
                    continue;
                }
                ExpansionKind::PositionalStar | ExpansionKind::JoinedPositionalAt => {
                    let ifs = context
                        .variable("IFS")
                        .and_then(|value| value.into_string().ok())
                        .unwrap_or_else(|| " ".to_owned());
                    let separator = if matches!(expansion.kind, ExpansionKind::JoinedPositionalAt) {
                        " ".to_owned()
                    } else {
                        ifs.chars()
                            .next()
                            .map_or_else(String::new, |value| value.to_string())
                    };
                    let ifs = context
                        .variable("IFS")
                        .and_then(|value| value.into_string().ok())
                        .unwrap_or_else(|| " \t\n".to_owned());
                    append_positional_star(
                        &mut resolved,
                        positional_values(invocation, 1..invocation.arguments.len() + 1),
                        &separator,
                        expansion.expand_globs,
                        expansion.split_fields,
                        &ifs,
                    )?;
                    cursor = expansion.end;
                    continue;
                }
                ExpansionKind::ParameterCount => {
                    Some(invocation.arguments.len().to_string().into())
                }
                ExpansionKind::ParameterLength(name) => {
                    let length = match name.as_str() {
                        "@" | "*" => invocation.arguments.len(),
                        _ => match scalar_parameter_value(name, status, invocation, context) {
                            Some(value) => parameter_unit_length(
                                parameter_text(name, &value, context)?,
                                context.pattern_locale(),
                            ),
                            None if context.nounset() => {
                                return Err(UnboundParameter::error(unbound_parameter_name(name)));
                            }
                            None => 0,
                        },
                    };
                    Some(length.to_string().into())
                }
                ExpansionKind::Status => Some(status.to_string().into()),
                ExpansionKind::ShellPid => Some(context.shell_pid().to_string().into()),
                ExpansionKind::LastBackgroundPid => context
                    .last_background_pid()
                    .map(|pid| pid.to_string().into()),
                ExpansionKind::Home => context
                    .variable("HOME")
                    .or_else(home_directory)
                    .or_else(|| Some("~".into())),
                ExpansionKind::Command(source) => {
                    let (output, status) = context.substitute(source, status)?;
                    *substitution_status = Some(status);
                    Some(output.into())
                }
                ExpansionKind::Arithmetic(source) => {
                    let value = resolve_arithmetic(
                        source,
                        previous_status,
                        substitution_status,
                        invocation,
                        context,
                    )?;
                    Some(value.to_string().into())
                }
                ExpansionKind::AnsiUnicode(value) => {
                    let value = if context.pattern_locale() == PatternLocale::C && *value > 0x7f {
                        if *value < 0x10000 {
                            format!("\\u{value:04X}")
                        } else {
                            format!("\\u{value:08X}")
                        }
                    } else {
                        char::from_u32(*value)
                            .ok_or_else(|| io::Error::other("invalid ANSI-C Unicode escape"))?
                            .to_string()
                    };
                    Some(value.into())
                }
            };
            if let Some(mut parameter_word) = parameter_word {
                if !expansion.split_fields {
                    parameter_word = parameter_word.without_splitting_or_globbing();
                } else if !assignment {
                    let ifs = context
                        .variable("IFS")
                        .and_then(|value| value.into_string().ok())
                        .unwrap_or_else(|| " \t\n".to_owned());
                    let split_positions = parameter_word
                        .field_split_candidates
                        .iter()
                        .filter(|position| {
                            parameter_word.text[**position..]
                                .chars()
                                .next()
                                .is_some_and(|character| ifs.contains(character))
                        })
                        .copied()
                        .collect::<Vec<_>>();
                    parameter_word.split_positions.extend(split_positions);
                }
                parameter_word.field_split_candidates.clear();
                resolved.append_word(&parameter_word);
            } else if let Some(value) = value {
                let value = value.to_string_lossy();
                let expand_globs = expansion.expand_globs && !assignment;
                let split_fields = expansion.split_fields && !assignment;
                if variable_expansion {
                    let ifs = context
                        .variable("IFS")
                        .and_then(|value| value.into_string().ok())
                        .unwrap_or_else(|| " \t\n".to_owned());
                    append_positional_value(
                        &mut resolved,
                        &value,
                        expand_globs,
                        split_fields,
                        &ifs,
                    );
                } else {
                    append_expansion(&mut resolved, &value, expand_globs, split_fields);
                }
            }
            cursor = expansion.end;
        }
        self.append_literal(&mut resolved, cursor, self.text.len());
        Ok(resolved)
    }

    fn append_literal(&self, target: &mut Self, start: usize, end: usize) {
        for (offset, character) in self.text[start..end].char_indices() {
            let source_position = start + offset;
            if self.wildcards.binary_search(&source_position).is_ok() {
                target.wildcards.push(target.text.len());
            }
            if self
                .pattern_literals
                .binary_search(&source_position)
                .is_ok()
            {
                target.pattern_literals.push(target.text.len());
            }
            target.text.push(character);
        }
    }

    fn push_pattern_character(&mut self, character: char, literal: bool) {
        if literal {
            self.pattern_literals.push(self.text.len());
        } else if matches!(character, '*' | '?' | '[') {
            self.wildcards.push(self.text.len());
        }
        self.text.push(character);
    }
}

impl PatternInput {
    fn apply(
        self,
        name: &str,
        word: &mut Word,
        expansion: &Expansion,
        assignment: bool,
        ifs: &str,
        mut transform: impl FnMut(&str) -> io::Result<String>,
    ) -> io::Result<Option<OsString>> {
        let mut transform_value = |value: OsString| {
            let value = value.into_string().map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("parameter {name} is not valid Unicode"),
                )
            })?;
            transform(&value).map(OsString::from)
        };
        match self {
            Self::Scalar(value) => transform_value(value).map(Some),
            Self::Elements(values, joined) => {
                let values = values
                    .into_iter()
                    .map(transform_value)
                    .collect::<io::Result<Vec<_>>>()?;
                let values = values
                    .iter()
                    .enumerate()
                    .map(|(index, value)| (index, value.as_os_str()));
                let split_fields = expansion.split_fields && !assignment;
                let expand_globs = expansion.expand_globs && !assignment;
                if joined || assignment {
                    let separator = if joined {
                        &ifs[..ifs.chars().next().map_or(0, char::len_utf8)]
                    } else {
                        " "
                    };
                    append_positional_star(
                        word,
                        values,
                        separator,
                        expand_globs,
                        split_fields && !separator.is_empty(),
                        ifs,
                    )?;
                } else {
                    append_positional_at(word, values, expand_globs, split_fields, ifs)?;
                }
                Ok(None)
            }
        }
    }
}

impl ParameterSubstring {
    fn is_positional_list(&self) -> bool {
        matches!(self.name.as_str(), "@" | "*")
    }

    fn array_list(&self) -> Option<(&str, bool)> {
        let (name, selector) = array_parameter(&self.name)?;
        matches!(selector, "@" | "*").then_some((name, selector == "@"))
    }

    fn resolve(
        &self,
        previous_status: i32,
        substitution_status: &mut Option<i32>,
        invocation: &Invocation,
        context: &mut impl ExpansionContext,
    ) -> io::Result<SubstringValue> {
        if self.offset.is_empty() && self.length.is_none() {
            return Err(context.fail_expansion(format!("${{{}:}}: bad substitution", self.name)));
        }
        if self.is_positional_list() {
            return self
                .bounds(
                    invocation.arguments.len() + 1,
                    previous_status,
                    substitution_status,
                    invocation,
                    context,
                )
                .map(SubstringValue::Positionals);
        }
        let status = substitution_status.unwrap_or(previous_status);
        let value = if let Some((name, at)) = self.array_list() {
            if let Some(entries) = context.array_entries(name) {
                return self
                    .slice_indexed_array(
                        entries,
                        previous_status,
                        substitution_status,
                        invocation,
                        context,
                    )
                    .map(|values| SubstringValue::Array(values, at));
            }
            let Some(value) = context.variable(name) else {
                return Ok(SubstringValue::Array(Vec::new(), at));
            };
            Some(value)
        } else {
            scalar_parameter_value(&self.name, status, invocation, context)
        };
        let Some(value) = value else {
            if context.nounset() {
                return Err(UnboundParameter::error(unbound_parameter_name(&self.name)));
            }
            return Ok(SubstringValue::Scalar(OsString::new()));
        };
        let value = parameter_text(&self.name, &value, context)?;
        let locale = context.pattern_locale();
        let range = self.bounds(
            parameter_unit_length(value, locale),
            previous_status,
            substitution_status,
            invocation,
            context,
        )?;
        if range.is_empty() {
            return Ok(SubstringValue::Scalar(OsString::new()));
        }
        let start = parameter_byte_offset(value, range.start, locale);
        let end = parameter_byte_offset(value, range.end, locale);
        let Some(substring) = value.get(start..end) else {
            return Err(
                context.fail_expansion(format!("{}: substring is not valid UTF-8", self.name))
            );
        };
        Ok(SubstringValue::Scalar(substring.into()))
    }

    fn slice_indexed_array(
        &self,
        entries: Vec<(usize, OsString)>,
        previous_status: i32,
        substitution_status: &mut Option<i32>,
        invocation: &Invocation,
        context: &mut impl ExpansionContext,
    ) -> io::Result<Vec<(usize, OsString)>> {
        let offset = resolve_arithmetic(
            &self.offset,
            previous_status,
            substitution_status,
            invocation,
            context,
        )?;
        let offset = if offset < 0 {
            let distance = usize::try_from(offset.unsigned_abs() - 1).ok();
            entries
                .last()
                .and_then(|(index, _)| index.checked_sub(distance?))
        } else {
            usize::try_from(offset).ok()
        };
        let Some(offset) = offset else {
            return Ok(Vec::new());
        };
        let start = entries.partition_point(|(index, _)| *index < offset);
        let Some(expression) = &self.length else {
            return Ok(entries.into_iter().skip(start).collect());
        };
        if start == entries.len() {
            return Ok(Vec::new());
        }
        let length = resolve_arithmetic(
            expression,
            previous_status,
            substitution_status,
            invocation,
            context,
        )?;
        if length < 0 {
            return Err(context.fail_expansion(format!("{expression}: substring expression < 0")));
        }
        let length = usize::try_from(length).unwrap_or(usize::MAX);
        Ok(entries.into_iter().skip(start).take(length).collect())
    }

    fn bounds(
        &self,
        total: usize,
        previous_status: i32,
        substitution_status: &mut Option<i32>,
        invocation: &Invocation,
        context: &mut impl ExpansionContext,
    ) -> io::Result<Range<usize>> {
        let offset = resolve_arithmetic(
            &self.offset,
            previous_status,
            substitution_status,
            invocation,
            context,
        )?;
        let total = total as i64;
        let start = if offset < 0 { total + offset } else { offset };
        if !(0..=total).contains(&start) {
            return Ok(0..0);
        }
        let end = if let Some(expression) = &self.length {
            let length = resolve_arithmetic(
                expression,
                previous_status,
                substitution_status,
                invocation,
                context,
            )?;
            if length < 0 {
                let end = total + length;
                if end < start || self.is_positional_list() {
                    return Err(
                        context.fail_expansion(format!("{expression}: substring expression < 0"))
                    );
                }
                end
            } else {
                start.saturating_add(length).min(total)
            }
        } else {
            total
        };
        Ok(start as usize..end as usize)
    }

    fn append_positionals<'value>(
        &self,
        word: &mut Word,
        values: impl Iterator<Item = (usize, &'value OsStr)>,
        at: bool,
        ifs: &str,
        expansion: &Expansion,
        assignment: bool,
    ) -> io::Result<()> {
        let expand_globs = expansion.expand_globs && !assignment;
        let split_fields = expansion.split_fields;
        if self.join_with_space || (at && assignment && !split_fields) {
            return append_positional_star(word, values, " ", expand_globs, false, ifs);
        }
        if at && !split_fields {
            return append_positional_at(word, values, expand_globs, false, ifs);
        }
        let separator = ifs
            .chars()
            .next()
            .map_or_else(String::new, |value| value.to_string());
        if assignment && at {
            let mut expanded = Word {
                drop_if_empty: true,
                ..Word::default()
            };
            append_positional_star(&mut expanded, values, &separator, false, true, ifs)?;
            let fields: Vec<_> = expanded
                .split()
                .into_iter()
                .map(|field| field.text)
                .collect();
            word.text.push_str(&fields.join(" "));
            return Ok(());
        }
        append_positional_star(
            word,
            values,
            &separator,
            expand_globs,
            split_fields && !assignment,
            ifs,
        )
    }
}

#[derive(Clone, Default)]
pub struct Stage {
    pub words: Vec<Word>,
    pub array_assignments: Vec<(String, Vec<Word>)>,
    pub prefix_assignments: Vec<(String, String)>,
    pub redirects: Vec<Redirect>,
    pub substitution_source: Option<String>,
    pub source: Option<String>,
    pub compound: Option<CompoundCommand>,
    pub line: usize,
}

#[derive(Clone)]
pub enum CompoundCommand {
    Arithmetic(String),
    ArithmeticFor(ArithmeticForCommand),
    FunctionDefinition { name: String, body: String },
    Group(Vec<Pipeline>),
    Conditional(ConditionalCommand),
    Subshell(String),
    If(IfCommand),
    For(ForCommand),
    While(WhileCommand),
    Case(CaseCommand),
}

#[derive(Clone)]
pub struct Pipeline {
    pub condition: Condition,
    pub stages: Vec<Stage>,
    pub input_end: bool,
    pub inverted: bool,
    pub background: bool,
    pub source: Option<String>,
}

#[derive(Clone)]
pub struct IfCommand {
    pub branches: Vec<(Vec<Pipeline>, Vec<Pipeline>)>,
    pub fallback: Option<Vec<Pipeline>>,
}

#[derive(Clone)]
pub struct ForCommand {
    pub variable: String,
    pub words: Option<Vec<Word>>,
    pub body: Vec<Pipeline>,
}

#[derive(Clone)]
pub struct ArithmeticForCommand {
    pub initializer: String,
    pub condition: String,
    pub step: String,
    pub body: Vec<Pipeline>,
}

#[derive(Clone)]
pub struct WhileCommand {
    pub until: bool,
    pub condition: Vec<Pipeline>,
    pub body: Vec<Pipeline>,
}

#[derive(Clone)]
pub struct CaseCommand {
    pub subject: Word,
    pub clauses: Vec<CaseClause>,
}

#[derive(Clone)]
pub struct CaseClause {
    pub patterns: Vec<Word>,
    pub commands: Vec<Pipeline>,
    pub terminator: CaseTerminator,
}

#[derive(Clone)]
pub struct ConditionalCommand {
    pub tokens: Vec<ConditionalToken>,
}

#[derive(Clone)]
pub enum ConditionalToken {
    Word(Word),
    And,
    Or,
    Not,
    Less,
    Greater,
    Group(Vec<ConditionalToken>),
}

#[derive(Clone, Copy)]
pub enum CaseTerminator {
    Stop,
    FallThrough,
    Retest,
}

#[derive(Clone, Copy)]
pub enum Condition {
    Always,
    OnSuccess,
    OnFailure,
}

impl Stage {
    fn is_empty(&self) -> bool {
        self.words.is_empty()
            && self.array_assignments.is_empty()
            && self.redirects.is_empty()
            && self.compound.is_none()
    }

    fn record_source(&mut self, source: &str, line: usize) {
        self.line = line;
        self.source = Some(source.to_owned());
        if self.compound.is_some()
            || self.words.iter().any(Word::needs_expansion_worker)
            || self
                .array_assignments
                .iter()
                .flat_map(|(_, words)| words)
                .any(Word::needs_expansion_worker)
            || self.redirects.iter().any(|redirect| {
                matches!(
                    redirect,
                    Redirect::File(_, paths)
                        if paths.iter().any(Word::needs_expansion_worker)
                ) || matches!(redirect, Redirect::HereString(word) if word.needs_expansion_worker())
            })
        {
            self.substitution_source = Some(source.to_owned());
        }
    }
}

#[derive(Clone)]
pub enum Redirect {
    File(RedirectFile, Vec<Word>),
    HereDocument(String, bool),
    HereString(Word),
    ErrorToOutput,
    OutputToError,
}

#[derive(Clone, Copy)]
pub enum RedirectFile {
    Input,
    Output,
    Append,
    Error,
}

#[derive(Clone)]
enum Token {
    Word(Word),
    ArrayAssignment {
        name: String,
        values: Vec<Word>,
    },
    FunctionDefinition {
        name: String,
        body: String,
    },
    Conditional(ConditionalCommand),
    BraceGroup(String),
    Subshell(String),
    Reserved(ReservedWord, Range<usize>),
    File(RedirectFile),
    ErrorToOutput,
    OutputToError,
    HereDocumentStart,
    HereStringStart,
    HereDocument(String, bool),
    Operator(Range<usize>, Option<Condition>),
    Negate,
    ArithmeticCommand(String),
    ArithmeticFor {
        initializer: String,
        condition: String,
        step: String,
    },
    LineBreak(usize),
    CasePatternStart,
    CasePatternEnd(usize),
    CaseTerminator(Range<usize>, CaseTerminator),
    Background(Range<usize>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReservedWord {
    If,
    Then,
    Elif,
    Else,
    Fi,
    For,
    While,
    Until,
    In,
    Do,
    Done,
    Case,
    CaseIn,
    Esac,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Quote {
    Unquoted,
    Single,
    Double,
}

pub const MISSING_PIPELINE_COMMAND: &str = "expected a command after '|'";
pub const INCOMPLETE_COMPOUND_COMMAND: &str = "unexpected end of file";
pub const MISSING_FOR_DO: &str = "expected 'do'";
pub const EMPTY_LOOP_BODY: &str = "expected a command in loop body";
pub const INVALID_CASE: &str = "invalid 'case' command";
pub const UNEXPECTED_LEFT_PAREN: &str = "unexpected '('";
pub const UNEXPECTED_RIGHT_PAREN: &str = "unexpected ')'";
const INCOMPLETE_CASE: &str = "incomplete 'case' command";

pub(crate) fn array_operator_token(error: &str) -> Option<&str> {
    error.strip_prefix("unexpected array operator: ")
}

pub fn commands_with_extglob(
    source: &str,
    aliases: &Aliases,
    extglob: bool,
) -> Result<Vec<Pipeline>, &'static str> {
    parse(source, false, aliases, extglob)
}

pub fn script_commands_with_extglob(
    source: &str,
    extglob: bool,
) -> Result<Vec<Pipeline>, &'static str> {
    parse(source, true, &Aliases::default(), extglob)
}

pub fn eval_commands_with_extglob(
    source: &str,
    aliases: &Aliases,
    extglob: bool,
) -> Result<Vec<Pipeline>, &'static str> {
    parse(source, true, aliases, extglob)
}

pub fn next_script_input(
    remaining: &mut &str,
    aliases: &Aliases,
    extglob: bool,
) -> Option<Result<Vec<Pipeline>, &'static str>> {
    if remaining.is_empty() {
        return None;
    }
    let mut end = 0;
    for line in remaining.split_inclusive('\n') {
        end += line.len();
        let mut source = remaining[..end].to_owned();
        let mut complete_line = false;
        let commands = prepare_here_documents(&mut source)
            .and_then(|documents| tokenize(&mut source, aliases, false, extglob).map(|tokens| (tokens, documents)))
            .and_then(|(tokens, documents)| {
            let tokens = attach_here_documents(tokens, documents)?;
            complete_line = matches!(tokens.last(), Some(Token::LineBreak(position)) if position + 1 == source.len());
            parse_tokens(&source, tokens, true, aliases, extglob)
        });
        if end < remaining.len()
            && match commands {
                Ok(_) => !complete_line,
                Err(error) => needs_more_input(error),
            }
        {
            continue;
        }
        *remaining = &remaining[end..];
        return Some(commands.map_err(script_error));
    }
    unreachable!()
}

pub fn needs_more_input(error: &str) -> bool {
    matches!(
        error,
        INCOMPLETE_CASE
            | INCOMPLETE_COMPOUND_COMMAND
            | MISSING_PIPELINE_COMMAND
            | "expected 'fi'"
            | "expected a command after '&&' or '||'"
            | "unterminated quote"
            | "unterminated command substitution"
            | "unterminated backquoted command substitution"
            | "unterminated variable expansion"
            | "expected closing '))' in arithmetic command"
            | "expected closing '))' in arithmetic for loop"
            | "expected here-document terminator"
    )
}

fn script_error(error: &'static str) -> &'static str {
    if error == INCOMPLETE_CASE {
        INVALID_CASE
    } else {
        error
    }
}

pub fn substitution_commands(
    source: &str,
    aliases: &Aliases,
    extglob: bool,
) -> Result<Vec<Pipeline>, &'static str> {
    let mut commands = parse(source, true, aliases, extglob)?;
    if let [command] = commands.as_mut_slice()
        && let [stage] = command.stages.as_mut_slice()
        && stage.words.is_empty()
        && matches!(
            stage.redirects.as_slice(),
            [Redirect::File(RedirectFile::Input, _)]
        )
    {
        stage.words.push(Word::literal("cat"));
    }
    Ok(commands)
}

fn parse(
    source: &str,
    allow_newlines: bool,
    aliases: &Aliases,
    extglob: bool,
) -> Result<Vec<Pipeline>, &'static str> {
    let mut source = source.to_owned();
    let documents = prepare_here_documents(&mut source)?;
    let allow_newlines = allow_newlines || !documents.is_empty();
    let tokens = attach_here_documents(tokenize(&mut source, aliases, false, extglob)?, documents)?;
    parse_tokens(&source, tokens, allow_newlines, aliases, extglob).map_err(script_error)
}

fn prepare_here_documents(source: &mut String) -> Result<Vec<(String, bool)>, &'static str> {
    let mut documents = Vec::new();
    let mut line_start = 0;
    while line_start < source.len() {
        let line_end = source[line_start..]
            .find('\n')
            .map_or(source.len(), |offset| line_start + offset);
        let header = &source[line_start..line_end];
        let mut delimiters = Vec::new();
        let mut quote = None;
        let mut index = 0;
        while index < header.len() {
            let character = header[index..].chars().next().unwrap();
            if character == '\\' && quote != Some('\'') {
                index += character.len_utf8();
                if index < header.len() {
                    index += header[index..].chars().next().unwrap().len_utf8();
                }
                continue;
            }
            if matches!(character, '\'' | '"') {
                if quote == Some(character) {
                    quote = None;
                } else if quote.is_none() {
                    quote = Some(character);
                }
                index += character.len_utf8();
                continue;
            }
            if quote.is_none()
                && character == '#'
                && (index == 0 || header.as_bytes()[index - 1].is_ascii_whitespace())
            {
                break;
            }
            if quote.is_none() && header[index..].starts_with("<<<") {
                index += 3;
                continue;
            }
            if quote.is_none() && header[index..].starts_with("<<") {
                let strip_tabs = header[index..].starts_with("<<-");
                let mut delimiter = String::new();
                let mut cursor = index + 2;
                if strip_tabs {
                    cursor += 1;
                }
                while cursor < header.len() && matches!(header.as_bytes()[cursor], b' ' | b'\t') {
                    cursor += 1;
                }
                let mut delimiter_quote = None;
                let mut delimiter_was_quoted = false;
                while cursor < header.len() {
                    let next = header[cursor..].chars().next().unwrap();
                    if next == '\\' && delimiter_quote != Some('\'') {
                        delimiter_was_quoted = true;
                        cursor += next.len_utf8();
                        if cursor < header.len() {
                            let escaped = header[cursor..].chars().next().unwrap();
                            delimiter.push(escaped);
                            cursor += escaped.len_utf8();
                        }
                    } else if matches!(next, '\'' | '"') {
                        delimiter_was_quoted = true;
                        if delimiter_quote == Some(next) {
                            delimiter_quote = None;
                        } else if delimiter_quote.is_none() {
                            delimiter_quote = Some(next);
                        } else {
                            delimiter.push(next);
                        }
                        cursor += next.len_utf8();
                    } else if delimiter_quote.is_none()
                        && matches!(next, ' ' | '\t' | ';' | '|' | '&' | '<' | '>')
                    {
                        break;
                    } else {
                        delimiter.push(next);
                        cursor += next.len_utf8();
                    }
                }
                if delimiter.is_empty() || delimiter_quote.is_some() {
                    return Err("redirection requires a here-document delimiter");
                }
                delimiters.push((delimiter, delimiter_was_quoted, strip_tabs));
                index = cursor;
                continue;
            }
            index += character.len_utf8();
        }
        let mut body_start = (line_end < source.len()).then_some(line_end + 1);
        for (delimiter, delimiter_was_quoted, strip_tabs) in delimiters {
            let Some(mut current) = body_start else {
                return Err("expected here-document terminator");
            };
            let mut body = String::new();
            loop {
                if current > source.len() {
                    return Err("expected here-document terminator");
                }
                let end = source[current..]
                    .find('\n')
                    .map_or(source.len(), |offset| current + offset);
                let source_line = &source[current..end];
                let line = if strip_tabs {
                    source_line.trim_start_matches('\t')
                } else {
                    source_line
                };
                let comparison = line.strip_suffix('\r').unwrap_or(line);
                if comparison == delimiter {
                    let mask_start = body_start.unwrap();
                    source.replace_range(mask_start..end, &" ".repeat(end - mask_start));
                    documents.push((body, !delimiter_was_quoted));
                    body_start = (end < source.len()).then_some(end + 1);
                    break;
                }
                body.push_str(line);
                if end < source.len() {
                    body.push('\n');
                    current = end + 1;
                } else {
                    return Err("expected here-document terminator");
                }
            }
        }
        line_start = body_start.unwrap_or_else(|| {
            if line_end < source.len() {
                line_end + 1
            } else {
                source.len()
            }
        });
        if line_start == 0 {
            break;
        }
    }
    Ok(documents)
}

fn attach_here_documents(
    tokens: Vec<Token>,
    documents: Vec<(String, bool)>,
) -> Result<Vec<Token>, &'static str> {
    let mut documents = documents.into_iter();
    let mut tokens = tokens.into_iter();
    let mut result = Vec::new();
    while let Some(token) = tokens.next() {
        if matches!(token, Token::HereDocumentStart) {
            if !matches!(tokens.next(), Some(Token::Word(_))) {
                return Err("redirection requires a here-document delimiter");
            }
            let (body, expand) = documents
                .next()
                .ok_or("expected here-document terminator")?;
            result.push(Token::HereDocument(body, expand));
        } else {
            result.push(token);
        }
    }
    if documents.next().is_some() {
        return Err("expected here-document terminator");
    }
    Ok(result)
}

fn parse_tokens(
    source: &str,
    tokens: Vec<Token>,
    allow_newlines: bool,
    aliases: &Aliases,
    extglob: bool,
) -> Result<Vec<Pipeline>, &'static str> {
    let mut tokens = tokens.into_iter();
    let line_breaks: Vec<_> = source.match_indices('\n').map(|(index, _)| index).collect();
    let line_at = |position| line_breaks.partition_point(|index| *index < position) + 1;
    let mut sequence = Vec::new();
    let mut pipeline = Vec::new();
    let mut stage = Stage::default();
    let mut stage_start = 0;
    let mut pipeline_start = 0;
    let mut condition = Condition::Always;
    let mut inverted = false;
    while let Some(token) = tokens.next() {
        match token {
            Token::Negate if stage.is_empty() && pipeline.is_empty() => inverted = !inverted,
            Token::Negate => return Err("unexpected '!'"),
            Token::FunctionDefinition { name, body } if stage.is_empty() => {
                stage.compound = Some(CompoundCommand::FunctionDefinition { name, body });
            }
            Token::FunctionDefinition { .. } => return Err("unexpected function definition"),
            Token::Conditional(compound) if stage.is_empty() => {
                stage.compound = Some(CompoundCommand::Conditional(compound));
            }
            Token::Conditional(_) => return Err("unexpected conditional expression"),
            Token::BraceGroup(source) if stage.is_empty() => {
                stage.compound = Some(CompoundCommand::Group(parse(
                    &source,
                    allow_newlines,
                    aliases,
                    extglob,
                )?));
            }
            Token::BraceGroup(_) => return Err("unexpected brace group"),
            Token::Subshell(body) if stage.is_empty() => {
                stage.compound = Some(CompoundCommand::Subshell(body));
            }
            Token::Subshell(_) => return Err("unexpected subshell command"),
            Token::ArithmeticCommand(expression) if stage.is_empty() => {
                stage.compound = Some(CompoundCommand::Arithmetic(expression));
            }
            Token::ArithmeticCommand(_) => return Err("unexpected arithmetic command"),
            Token::ArithmeticFor { .. } => return Err("unexpected arithmetic for loop header"),
            Token::Word(word) => {
                if stage.compound.is_some() {
                    return Err("unexpected word after compound command");
                }
                stage.words.push(word);
            }
            Token::ArrayAssignment { name, values } => {
                if stage.compound.is_some() {
                    return Err("unexpected array assignment after compound command");
                }
                stage.array_assignments.push((name, values));
            }
            Token::Reserved(ReservedWord::If, start) => {
                if !stage.words.is_empty() || stage.compound.is_some() {
                    return Err("unexpected 'if'");
                }
                stage.compound = Some(CompoundCommand::If(parse_if(
                    source,
                    start,
                    &mut tokens,
                    allow_newlines,
                    aliases,
                    extglob,
                )?));
            }
            Token::Reserved(ReservedWord::For, _) => {
                if !stage.words.is_empty() || stage.compound.is_some() {
                    return Err("unexpected 'for'");
                }
                stage.compound = Some(parse_for(
                    source,
                    &mut tokens,
                    allow_newlines,
                    aliases,
                    extglob,
                )?);
            }
            Token::Reserved(ReservedWord::While | ReservedWord::Until, start) => {
                if !stage.words.is_empty() || stage.compound.is_some() {
                    return Err("unexpected loop command");
                }
                stage.compound = Some(parse_while(
                    source,
                    start,
                    &mut tokens,
                    allow_newlines,
                    aliases,
                    extglob,
                )?);
            }
            Token::Reserved(ReservedWord::Case, _) => {
                if !stage.is_empty() {
                    return Err(INVALID_CASE);
                }
                stage.compound = Some(CompoundCommand::Case(parse_case(
                    source,
                    &mut tokens,
                    allow_newlines,
                    aliases,
                    extglob,
                )?));
            }
            Token::CasePatternStart | Token::CasePatternEnd(_) | Token::CaseTerminator(_, _) => {
                return Err(INVALID_CASE);
            }
            Token::Reserved(_, _) => return Err("unexpected reserved word"),
            Token::File(mode) => match tokens.next() {
                Some(Token::Word(path)) => stage.redirects.push(Redirect::File(mode, vec![path])),
                _ => return Err("redirection requires a file"),
            },
            Token::HereDocumentStart => {
                return Err("redirection requires a here-document delimiter");
            }
            Token::HereStringStart => match tokens.next() {
                Some(Token::Word(word)) => stage.redirects.push(Redirect::HereString(word)),
                _ => return Err("redirection requires a here-string word"),
            },
            Token::HereDocument(body, expand) => {
                stage.redirects.push(Redirect::HereDocument(body, expand));
            }
            Token::ErrorToOutput => stage.redirects.push(Redirect::ErrorToOutput),
            Token::OutputToError => stage.redirects.push(Redirect::OutputToError),
            Token::Operator(operator, next) => {
                if stage.is_empty() {
                    return Err("expected a command before the operator");
                }
                stage.record_source(
                    &source[stage_start..operator.start],
                    line_at(operator.start),
                );
                stage_start = operator.end;
                pipeline.push(std::mem::take(&mut stage));
                if let Some(next) = next {
                    sequence.push(Pipeline {
                        condition,
                        stages: std::mem::take(&mut pipeline),
                        input_end: false,
                        inverted: std::mem::replace(&mut inverted, false),
                        background: false,
                        source: None,
                    });
                    condition = next;
                    pipeline_start = operator.end;
                }
            }
            Token::Background(operator) => {
                if stage.is_empty() {
                    return Err("expected a command before '&'");
                }
                stage.record_source(
                    &source[stage_start..operator.start],
                    line_at(operator.start),
                );
                pipeline.push(std::mem::take(&mut stage));
                sequence.push(Pipeline {
                    condition,
                    stages: std::mem::take(&mut pipeline),
                    input_end: false,
                    inverted: std::mem::replace(&mut inverted, false),
                    background: true,
                    source: Some(source[pipeline_start..operator.start].trim().to_owned()),
                });
                condition = Condition::Always;
                stage_start = operator.end;
                pipeline_start = operator.end;
            }
            Token::LineBreak(position) if stage.is_empty() => {
                if inverted {
                    return Err("expected a command after '!'");
                }
                if pipeline.is_empty() && matches!(condition, Condition::Always) {
                    if let Some(previous) = sequence.last_mut() {
                        previous.input_end = true;
                    }
                    stage_start = position + 1;
                    pipeline_start = position + 1;
                }
            }
            Token::LineBreak(position) if allow_newlines => {
                stage.record_source(&source[stage_start..position], line_at(position));
                stage_start = position + 1;
                pipeline.push(std::mem::take(&mut stage));
                sequence.push(Pipeline {
                    condition,
                    stages: std::mem::take(&mut pipeline),
                    input_end: true,
                    inverted: std::mem::replace(&mut inverted, false),
                    background: false,
                    source: None,
                });
                condition = Condition::Always;
                pipeline_start = position + 1;
            }
            Token::LineBreak(_) => {
                if !tokens.all(|token| matches!(token, Token::LineBreak(_))) {
                    return Err("newline command separator is not supported");
                }
                break;
            }
        }
    }
    if !stage.is_empty() {
        stage.record_source(&source[stage_start..], line_at(source.trim_end().len()));
        pipeline.push(stage);
        sequence.push(Pipeline {
            condition,
            stages: pipeline,
            input_end: true,
            inverted,
            background: false,
            source: None,
        });
    } else if !pipeline.is_empty() {
        return Err(MISSING_PIPELINE_COMMAND);
    } else if inverted {
        return Err("expected a command after '!'");
    } else if !matches!(condition, Condition::Always) {
        return Err("expected a command after '&&' or '||'");
    }
    Ok(expand_brace_sequences(sequence))
}

fn expand_brace_sequences(mut commands: Vec<Pipeline>) -> Vec<Pipeline> {
    for command in &mut commands {
        for stage in &mut command.stages {
            let assignment_prefix = stage
                .words
                .iter()
                .take_while(|word| word.is_assignment())
                .count();
            stage.words = std::mem::take(&mut stage.words)
                .into_iter()
                .enumerate()
                .flat_map(|(index, word)| {
                    if index < assignment_prefix {
                        vec![word]
                    } else {
                        word.expand_brace_sequences()
                    }
                })
                .collect();
            for redirect in &mut stage.redirects {
                if let Redirect::File(_, paths) = redirect {
                    *paths = std::mem::take(paths)
                        .into_iter()
                        .flat_map(Word::expand_brace_sequences)
                        .collect();
                }
            }
            match &mut stage.compound {
                Some(CompoundCommand::If(compound)) => {
                    for (condition, body) in &mut compound.branches {
                        *condition = expand_brace_sequences(std::mem::take(condition));
                        *body = expand_brace_sequences(std::mem::take(body));
                    }
                    if let Some(fallback) = &mut compound.fallback {
                        *fallback = expand_brace_sequences(std::mem::take(fallback));
                    }
                }
                Some(CompoundCommand::For(compound)) => {
                    if let Some(words) = &mut compound.words {
                        *words = std::mem::take(words)
                            .into_iter()
                            .flat_map(Word::expand_brace_sequences)
                            .collect();
                    }
                    compound.body = expand_brace_sequences(std::mem::take(&mut compound.body));
                }
                Some(CompoundCommand::While(compound)) => {
                    compound.condition =
                        expand_brace_sequences(std::mem::take(&mut compound.condition));
                    compound.body = expand_brace_sequences(std::mem::take(&mut compound.body));
                }
                Some(CompoundCommand::Case(compound)) => {
                    for clause in &mut compound.clauses {
                        clause.commands =
                            expand_brace_sequences(std::mem::take(&mut clause.commands));
                    }
                }
                Some(CompoundCommand::Group(commands)) => {
                    *commands = expand_brace_sequences(std::mem::take(commands));
                }
                Some(CompoundCommand::Conditional(_)) => {}
                Some(
                    CompoundCommand::Arithmetic(_)
                    | CompoundCommand::ArithmeticFor(_)
                    | CompoundCommand::FunctionDefinition { .. }
                    | CompoundCommand::Subshell(_),
                )
                | None => {}
            }
        }
    }
    commands
}

fn brace_expansion(word: &Word) -> Option<(usize, usize, Vec<Word>)> {
    for (open, character) in word.text.char_indices() {
        if character != '{' || word.pattern_literals.binary_search(&open).is_ok() {
            continue;
        }
        let mut depth = 0;
        let mut commas = Vec::new();
        for (offset, character) in word.text[open + 1..].char_indices() {
            let position = open + 1 + offset;
            if word.pattern_literals.binary_search(&position).is_ok() {
                continue;
            }
            match character {
                '{' => depth += 1,
                '}' => {
                    if depth == 0 {
                        if !commas.is_empty() {
                            let mut alternatives = Vec::new();
                            let mut start = open + 1;
                            for comma in commas {
                                alternatives.push(word.slice(start, comma));
                                start = comma + 1;
                            }
                            alternatives.push(word.slice(start, position));
                            return Some((open, position, alternatives));
                        }
                        let content = &word.text[open + 1..position];
                        let has_quoted_character = word
                            .pattern_literals
                            .iter()
                            .any(|literal| (open + 1..position).contains(literal));
                        if !has_quoted_character && let Some(values) = parse_brace_sequence(content)
                        {
                            return Some((
                                open,
                                position,
                                values
                                    .into_iter()
                                    .map(|value| Word::literal(&value))
                                    .collect(),
                            ));
                        }
                        break;
                    }
                    depth -= 1;
                }
                ',' if depth == 0 => commas.push(position),
                _ => {}
            }
        }
    }
    None
}

fn expand_unbraced_parameter_brace(
    word: &Word,
    open: usize,
    close: usize,
    alternative: &Word,
) -> Option<Word> {
    if !alternative.expansions.is_empty()
        || !alternative.wildcards.is_empty()
        || !alternative.pattern_literals.is_empty()
        || !alternative.pattern_escapes.is_empty()
        || !alternative
            .text
            .chars()
            .all(|character| character == '_' || character.is_ascii_alphanumeric())
    {
        return None;
    }
    let expansion = word.expansions.iter().find(|expansion| {
        expansion.end == open
            && expansion.expand_globs
            && matches!(&expansion.kind, ExpansionKind::Variable(_))
    })?;
    let ExpansionKind::Variable(name) = &expansion.kind else {
        return None;
    };
    if word.text[expansion.start..expansion.end] != format!("${name}") {
        return None;
    }
    let name = format!("{name}{}", alternative.text);
    if !valid_variable_name(&name) {
        return None;
    }
    let mut result = Word::default();
    result.append_word(&word.slice(0, expansion.start));
    let marker = format!("${name}");
    let start = result.text.len();
    result.text.push_str(&marker);
    result.expansions.push(Expansion {
        start,
        end: result.text.len(),
        kind: ExpansionKind::Variable(name),
        expand_globs: expansion.expand_globs,
        split_fields: expansion.split_fields,
    });
    result.drop_if_empty = expansion.expand_globs;
    result.preserve_empty = !expansion.expand_globs;
    result.append_word(&word.slice(close + 1, word.text.len()));
    Some(result)
}

fn parse_brace_sequence(source: &str) -> Option<Vec<String>> {
    let mut parts = source.split("..");
    let start_source = parts.next()?;
    let end_source = parts.next()?;
    let step = match parts.next() {
        Some(step) => step.parse::<i64>().ok()?.checked_abs()?,
        None => 1,
    };
    if parts.next().is_some() || step == 0 {
        return None;
    }
    let start_number = start_source.parse::<i64>().ok();
    let end_number = end_source.parse::<i64>().ok();
    if start_number.is_some() != end_number.is_some() {
        return None;
    }
    if let (Some(start), Some(end)) = (start_number, end_number) {
        let start_digits = start_source.trim_start_matches('-');
        let end_digits = end_source.trim_start_matches('-');
        let zero_pad = (start_digits.len() > 1 && start_digits.starts_with('0'))
            || (end_digits.len() > 1 && end_digits.starts_with('0'));
        let width = if zero_pad {
            start_digits.len().max(end_digits.len())
        } else {
            0
        };
        let direction = if start <= end { 1 } else { -1 };
        let mut current = start;
        let mut values = Vec::new();
        loop {
            let digits = format!("{:0width$}", current.unsigned_abs(), width = width);
            values.push(if current < 0 {
                format!("-{digits}")
            } else {
                digits
            });
            if current == end {
                break;
            }
            let next = current.checked_add(direction * step)?;
            if (direction > 0 && next > end) || (direction < 0 && next < end) {
                break;
            }
            current = next;
        }
        return Some(values);
    }
    let mut start_char = start_source.chars();
    let start = start_char.next()?;
    let mut end_char = end_source.chars();
    let end = end_char.next()?;
    if start_char.next().is_some()
        || end_char.next().is_some()
        || !start.is_ascii()
        || !end.is_ascii()
    {
        return None;
    }
    let start = i64::from(start as u8);
    let end = i64::from(end as u8);
    let direction = if start <= end { 1 } else { -1 };
    let mut current = start;
    let mut values = Vec::new();
    loop {
        values.push(if current == i64::from(b'\\') {
            String::new()
        } else {
            char::from(u8::try_from(current).ok()?).to_string()
        });
        if current == end {
            break;
        }
        let next = current.checked_add(direction * step)?;
        if (direction > 0 && next > end) || (direction < 0 && next < end) {
            break;
        }
        current = next;
    }
    Some(values)
}

pub fn script_prefix_commands(source: &str) -> Vec<Pipeline> {
    source
        .char_indices()
        .filter_map(|(index, character)| matches!(character, ';' | '\n').then_some(index + 1))
        .filter_map(|end| {
            parse(&source[..end], true, &Aliases::default(), false)
                .ok()
                .map(|parsed| (end, parsed))
        })
        .max_by_key(|(end, _)| *end)
        .map(|(_, parsed)| parsed)
        .unwrap_or_default()
}

pub fn arithmetic_for_recovery_end(source: &str, line_end: usize) -> Option<usize> {
    let line_start = source[..line_end].rfind('\n').map_or(0, |index| index + 1);
    let error_line = &source[line_start..line_end];
    if contains_word(error_line, "done") {
        return Some(line_end);
    }
    let mut depth = 1;
    let mut offset = line_end;
    for line in source[line_end..].split_inclusive('\n') {
        let mut line_source = line.to_owned();
        if let Ok(tokens) = tokenize(&mut line_source, &Aliases::default(), false, false) {
            for token in tokens {
                match token {
                    Token::Reserved(
                        ReservedWord::For | ReservedWord::While | ReservedWord::Until,
                        _,
                    ) => depth += 1,
                    Token::Reserved(ReservedWord::Done, _) => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(offset + line.len());
                        }
                    }
                    _ => {}
                }
            }
        }
        offset += line.len();
    }
    None
}

fn contains_word(source: &str, word: &str) -> bool {
    source
        .split(|character: char| !character.is_ascii_alphanumeric() && character != '_')
        .any(|part| part == word)
}

fn parse_case(
    source: &str,
    tokens: &mut impl Iterator<Item = Token>,
    allow_newlines: bool,
    aliases: &Aliases,
    extglob: bool,
) -> Result<CaseCommand, &'static str> {
    let mut tokens = tokens.peekable();
    let Some(Token::Word(subject)) = tokens.next() else {
        return Err(INVALID_CASE);
    };
    skip_line_breaks(&mut tokens);
    match tokens.next() {
        Some(Token::Reserved(ReservedWord::CaseIn, _)) => {}
        Some(_) => return Err(INVALID_CASE),
        None => return Err(INCOMPLETE_CASE),
    }
    let mut clauses = Vec::new();
    loop {
        skip_line_breaks(&mut tokens);
        if matches!(tokens.peek(), Some(Token::Reserved(ReservedWord::Esac, _))) {
            tokens.next();
            return Ok(CaseCommand { subject, clauses });
        }
        if tokens.peek().is_none() {
            return Err(INCOMPLETE_CASE);
        }
        if matches!(tokens.peek(), Some(Token::CasePatternStart)) {
            tokens.next();
        }
        let mut patterns = Vec::new();
        let body_start = loop {
            let Some(Token::Word(pattern)) = tokens.next() else {
                return Err(INVALID_CASE);
            };
            patterns.push(pattern);
            match tokens.next() {
                Some(Token::Operator(_, None)) => {}
                Some(Token::CasePatternEnd(position)) => break position + 1,
                _ => return Err(INVALID_CASE),
            }
        };

        let mut nested = 0;
        let (body_end, terminator, closed) = loop {
            match tokens.next() {
                Some(Token::Reserved(ReservedWord::Case, _)) => nested += 1,
                Some(Token::Reserved(ReservedWord::Esac, range)) if nested == 0 => {
                    break (range.start, CaseTerminator::Stop, true);
                }
                Some(Token::Reserved(ReservedWord::Esac, _)) => nested -= 1,
                Some(Token::CaseTerminator(range, terminator)) if nested == 0 => {
                    break (range.start, terminator, false);
                }
                Some(_) => {}
                None => return Err(INCOMPLETE_CASE),
            }
        };
        let commands = parse(
            source[body_start..body_end].trim(),
            allow_newlines,
            aliases,
            extglob,
        )
        .map_err(|_| INVALID_CASE)?;
        clauses.push(CaseClause {
            patterns,
            commands,
            terminator,
        });
        if closed {
            return Ok(CaseCommand { subject, clauses });
        }
    }
}

fn skip_line_breaks(tokens: &mut Peekable<impl Iterator<Item = Token>>) {
    while tokens
        .next_if(|token| matches!(token, Token::LineBreak(_)))
        .is_some()
    {}
}

fn parse_if(
    source: &str,
    start: Range<usize>,
    tokens: &mut impl Iterator<Item = Token>,
    allow_newlines: bool,
    aliases: &Aliases,
    extglob: bool,
) -> Result<IfCommand, &'static str> {
    let mut nested = 1;
    let mut body = Vec::new();
    let closing = loop {
        match tokens.next() {
            Some(token @ Token::Reserved(ReservedWord::If, _)) => {
                nested += 1;
                body.push(token);
            }
            Some(Token::Reserved(ReservedWord::Fi, range)) => {
                nested -= 1;
                if nested == 0 {
                    break range;
                }
                body.push(Token::Reserved(ReservedWord::Fi, range));
            }
            Some(token) => body.push(token),
            None => return Err("expected 'fi'"),
        }
    };

    let mut depth = 1;
    let mut delimiters = Vec::new();
    for (index, token) in body.iter().enumerate() {
        match token {
            Token::Reserved(ReservedWord::If, _) => depth += 1,
            Token::Reserved(ReservedWord::Fi, _) => depth -= 1,
            Token::Reserved(
                word @ (ReservedWord::Then | ReservedWord::Elif | ReservedWord::Else),
                range,
            ) if depth == 1 => {
                delimiters.push((index, *word, range.clone()));
            }
            _ => {}
        }
    }

    let mut branches = Vec::new();
    let mut condition_start = start.end;
    let mut delimiter_index = 0;
    let mut fallback = None;
    loop {
        let Some((_, ReservedWord::Then, then_range)) = delimiters.get(delimiter_index) else {
            return Err("expected 'then'");
        };
        let condition = parse_if_part(
            &source[condition_start..then_range.start],
            allow_newlines,
            aliases,
            extglob,
        )?;
        if condition.is_empty() {
            return Err("expected a command in 'if' condition");
        }
        let body_start = then_range.end;
        delimiter_index += 1;
        let next = delimiters.get(delimiter_index);
        let body_end = next.map_or(closing.start, |(_, _, range)| range.start);
        let commands = parse_if_part(
            &source[body_start..body_end],
            allow_newlines,
            aliases,
            extglob,
        )?;
        branches.push((condition, commands));

        match next {
            Some((_, ReservedWord::Elif, range)) => {
                condition_start = range.end;
                delimiter_index += 1;
            }
            Some((_, ReservedWord::Else, range)) => {
                delimiter_index += 1;
                if delimiter_index != delimiters.len() {
                    return Err("unexpected reserved word after 'else'");
                }
                fallback = Some(parse_if_part(
                    &source[range.end..closing.start],
                    allow_newlines,
                    aliases,
                    extglob,
                )?);
                break;
            }
            None => break,
            _ => return Err("unexpected reserved word in 'if' command"),
        }
    }

    Ok(IfCommand { branches, fallback })
}

fn parse_if_part(
    source: &str,
    allow_newlines: bool,
    aliases: &Aliases,
    extglob: bool,
) -> Result<Vec<Pipeline>, &'static str> {
    parse(source.trim(), allow_newlines, aliases, extglob)
}

fn parse_for(
    source: &str,
    tokens: &mut impl Iterator<Item = Token>,
    allow_newlines: bool,
    aliases: &Aliases,
    extglob: bool,
) -> Result<CompoundCommand, &'static str> {
    let mut depth = 1;
    let mut header = Vec::new();
    let mut body = Vec::new();
    let mut brace_body = None;
    let mut in_body = false;
    let closing = loop {
        match tokens.next() {
            Some(Token::BraceGroup(source)) if !in_body => {
                brace_body = Some(source);
                break Range { start: 0, end: 0 };
            }
            Some(
                token @ Token::Reserved(
                    ReservedWord::For | ReservedWord::While | ReservedWord::Until,
                    _,
                ),
            ) => {
                if in_body {
                    depth += 1;
                    body.push(token);
                } else {
                    header.push(token);
                }
            }
            Some(Token::Reserved(ReservedWord::Do, range)) if !in_body => {
                in_body = true;
                header.push(Token::Reserved(ReservedWord::Do, range));
            }
            Some(Token::Reserved(ReservedWord::Done, _)) if !in_body => {
                return Err(MISSING_FOR_DO);
            }
            Some(Token::Reserved(ReservedWord::Done, range)) if in_body => {
                depth -= 1;
                if depth == 0 {
                    break range;
                }
                body.push(Token::Reserved(ReservedWord::Done, range));
            }
            Some(token) if in_body => body.push(token),
            Some(token) => header.push(token),
            None => return Err(INCOMPLETE_COMPOUND_COMMAND),
        }
    };

    let (header_tokens, body) = if let Some(body) = brace_body {
        let body = parse(&body, allow_newlines, aliases, extglob)?;
        (&header[..], body)
    } else {
        let Some(Token::Reserved(ReservedWord::Do, do_range)) = header.last() else {
            return Err(MISSING_FOR_DO);
        };
        let body_source = source[do_range.end..closing.start].trim();
        let body = parse(body_source, allow_newlines, aliases, extglob)?;
        (&header[..header.len() - 1], body)
    };
    let header_tokens = if header_tokens.last().is_some_and(|token| {
        matches!(
            token,
            Token::Operator(_, Some(Condition::Always)) | Token::LineBreak(_)
        )
    }) {
        &header_tokens[..header_tokens.len() - 1]
    } else {
        header_tokens
    };
    if let [
        Token::ArithmeticFor {
            initializer,
            condition,
            step,
        },
    ] = header_tokens
    {
        return Ok(CompoundCommand::ArithmeticFor(ArithmeticForCommand {
            initializer: initializer.clone(),
            condition: condition.clone(),
            step: step.clone(),
            body,
        }));
    }
    let Some(Token::Word(variable)) = header.first() else {
        return Err("expected a variable name after 'for'");
    };
    let Some(variable) = variable.variable_name() else {
        return Err("invalid loop variable name");
    };
    let variable = variable.to_owned();
    let words = match header.get(1) {
        Some(Token::Reserved(ReservedWord::In, _)) => {
            let mut list = &header[2..header.len() - 1];
            if list.last().is_some_and(|token| {
                matches!(
                    token,
                    Token::Operator(_, Some(Condition::Always)) | Token::LineBreak(_)
                )
            }) {
                list = &list[..list.len() - 1];
            }
            if list.iter().any(|token| !matches!(token, Token::Word(_))) {
                return Err("invalid word list in 'for' command");
            }
            Some(
                list.iter()
                    .filter_map(|token| match token {
                        Token::Word(word) => Some(word.clone()),
                        _ => None,
                    })
                    .collect(),
            )
        }
        Some(Token::LineBreak(_)) | Some(Token::Operator(_, Some(Condition::Always))) => {
            if header.len() != 3 {
                return Err("unexpected word before 'do'");
            }
            None
        }
        None => None,
        _ => return Err("expected 'in' or a command separator after loop variable"),
    };

    Ok(CompoundCommand::For(ForCommand {
        variable,
        words,
        body,
    }))
}

fn parse_while(
    source: &str,
    start: Range<usize>,
    tokens: &mut impl Iterator<Item = Token>,
    allow_newlines: bool,
    aliases: &Aliases,
    extglob: bool,
) -> Result<CompoundCommand, &'static str> {
    let until = source[start.clone()].starts_with("until");
    let mut nested_loops = 0;
    let do_range = loop {
        match tokens.next() {
            Some(Token::Reserved(
                ReservedWord::For | ReservedWord::While | ReservedWord::Until,
                _,
            )) => nested_loops += 1,
            Some(Token::Reserved(ReservedWord::Do, range)) if nested_loops == 0 => break range,
            Some(Token::Reserved(ReservedWord::Done, _)) if nested_loops == 0 => {
                return Err(MISSING_FOR_DO);
            }
            Some(Token::Reserved(ReservedWord::Done, _)) => nested_loops -= 1,
            Some(_) => {}
            None => return Err(INCOMPLETE_COMPOUND_COMMAND),
        }
    };
    let condition = parse_if_part(
        &source[start.end..do_range.start],
        allow_newlines,
        aliases,
        extglob,
    )?;
    if condition.is_empty() {
        return Err("expected a command in loop condition");
    }

    let mut depth = 1;
    let closing = loop {
        match tokens.next() {
            Some(Token::Reserved(
                ReservedWord::For | ReservedWord::While | ReservedWord::Until,
                _,
            )) => {
                depth += 1;
            }
            Some(Token::Reserved(ReservedWord::Done, range)) => {
                depth -= 1;
                if depth == 0 {
                    break range;
                }
            }
            Some(_) => {}
            None => return Err(INCOMPLETE_COMPOUND_COMMAND),
        }
    };
    let body = parse_if_part(
        &source[do_range.end..closing.start],
        allow_newlines,
        aliases,
        extglob,
    )?;
    if body.is_empty() {
        return Err(EMPTY_LOOP_BODY);
    }
    Ok(CompoundCommand::While(WhileCommand {
        until,
        condition,
        body,
    }))
}

struct AliasFrame {
    name: String,
    end: usize,
    trailing_blank: bool,
}

#[derive(Clone, Copy)]
enum ArrayArguments {
    None,
    Declaration,
    Expanded,
}

struct AliasExpansion<'a> {
    aliases: &'a Aliases,
    frames: Vec<AliasFrame>,
    command_position: bool,
    redirect_target: bool,
    expand_next: bool,
    array_arguments: ArrayArguments,
}

impl AliasExpansion<'_> {
    fn advance(&mut self, position: usize) {
        while self
            .frames
            .last()
            .is_some_and(|frame| frame.end <= position)
        {
            self.expand_next |= self.frames.pop().unwrap().trailing_blank;
        }
    }

    fn word(&mut self, name: &str, range: Range<usize>, assignment_prefix: bool) -> Option<&str> {
        if std::mem::take(&mut self.redirect_target) {
            return None;
        }
        if self.command_position && assignment_prefix {
            return None;
        }
        let eligible = std::mem::take(&mut self.expand_next) || self.command_position;
        if eligible
            && let Some(value) = self.aliases.get(name)
            && !self.frames.iter().any(|frame| frame.name == name)
        {
            for frame in &mut self.frames {
                frame.end = frame.end.max(range.end) - range.len() + value.len();
            }
            self.frames.push(AliasFrame {
                name: name.to_owned(),
                end: range.start + value.len(),
                trailing_blank: value.ends_with([' ', '\t']),
            });
            self.expand_next = !self.command_position && !value.is_empty();
            return Some(value);
        }
        if self.command_position {
            self.array_arguments = match name {
                "declare" | "typeset" | "local" | "readonly" | "export" => {
                    ArrayArguments::Declaration
                }
                "eval" | "let" => ArrayArguments::Expanded,
                _ => ArrayArguments::None,
            };
        }
        self.command_position = false;
        None
    }

    fn operator(&mut self) {
        self.command_position = true;
        self.redirect_target = false;
        self.expand_next = false;
        self.array_arguments = ArrayArguments::None;
    }
}

fn indexed(source: &str, offset: usize) -> impl Iterator<Item = (usize, char)> {
    source[offset..]
        .char_indices()
        .map(move |(position, character)| (offset + position, character))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CasePosition {
    Subject,
    In,
    Pattern { first: bool },
    Body,
}

#[derive(Default)]
struct CaseLex {
    stack: Vec<CasePosition>,
}

impl CaseLex {
    fn in_header(&self) -> bool {
        self.stack
            .last()
            .is_some_and(|position| *position != CasePosition::Body)
    }

    fn in_pattern(&self) -> bool {
        matches!(self.stack.last(), Some(CasePosition::Pattern { .. }))
    }

    fn keyword(&self, name: &str, command_position: bool) -> Option<ReservedWord> {
        match (self.stack.last(), name) {
            (Some(CasePosition::In), "in") => Some(ReservedWord::CaseIn),
            (Some(CasePosition::Pattern { first: true }), "esac") => Some(ReservedWord::Esac),
            (Some(CasePosition::Body), "esac") if command_position => Some(ReservedWord::Esac),
            (_, "case") if command_position && !self.in_header() => Some(ReservedWord::Case),
            _ => None,
        }
    }

    fn word(&mut self, reserved: Option<ReservedWord>) {
        match reserved {
            Some(ReservedWord::Case) => self.stack.push(CasePosition::Subject),
            Some(ReservedWord::CaseIn) => self.expect_pattern(),
            Some(ReservedWord::Esac) => {
                self.stack.pop();
            }
            _ => match self.stack.last_mut() {
                Some(position @ CasePosition::Subject) => *position = CasePosition::In,
                Some(CasePosition::Pattern { first }) => *first = false,
                _ => {}
            },
        }
    }

    fn close_pattern(&mut self) {
        *self.stack.last_mut().unwrap() = CasePosition::Body;
    }

    fn expect_pattern(&mut self) {
        *self.stack.last_mut().unwrap() = CasePosition::Pattern { first: true };
    }

    fn terminator(
        &mut self,
        characters: &mut Peekable<impl Iterator<Item = (usize, char)>>,
    ) -> Option<(usize, CaseTerminator)> {
        if self.stack.last() != Some(&CasePosition::Body) {
            return None;
        }
        let (_, next) = characters.next_if(|(_, next)| matches!(next, ';' | '&'))?;
        self.expect_pattern();
        Some(match next {
            '&' => (2, CaseTerminator::FallThrough),
            _ if characters.next_if(|(_, next)| *next == '&').is_some() => {
                (3, CaseTerminator::Retest)
            }
            _ => (2, CaseTerminator::Stop),
        })
    }
}

fn tokenize(
    source: &mut String,
    aliases: &Aliases,
    arithmetic: bool,
    extglob_enabled: bool,
) -> Result<Vec<Token>, &'static str> {
    tokenize_with_array_elements(source, aliases, arithmetic, extglob_enabled, false)
}

fn tokenize_with_array_elements(
    source: &mut String,
    aliases: &Aliases,
    arithmetic: bool,
    extglob_enabled: bool,
    array_elements: bool,
) -> Result<Vec<Token>, &'static str> {
    let mut tokens = Vec::new();
    let mut word = Word::default();
    let mut active_word = false;
    let mut literal_word = true;
    let mut word_start = 0;
    let mut characters = indexed(source, 0).peekable();
    let mut quote = if arithmetic {
        Quote::Double
    } else {
        Quote::Unquoted
    };
    let mut for_header = None;
    let mut cases = CaseLex::default();
    let mut extglob_depth = 0;
    let command_syntax = !arithmetic && !array_elements;
    let mut aliases = AliasExpansion {
        aliases,
        frames: Vec::new(),
        command_position: true,
        redirect_target: false,
        expand_next: false,
        array_arguments: ArrayArguments::None,
    };

    loop {
        let next = characters.peek().copied();
        let position = next.map_or(source.len(), |(position, _)| position);
        if command_syntax
            && !active_word
            && quote == Quote::Unquoted
            && aliases.command_position
            && let Some((end, compound)) =
                conditional_command_at(source, position, extglob_enabled)?
        {
            tokens.push(Token::Conditional(compound));
            aliases.operator();
            while characters
                .peek()
                .is_some_and(|(character_position, _)| *character_position < end)
            {
                characters.next();
            }
            continue;
        }
        if command_syntax
            && active_word
            && literal_word
            && quote == Quote::Unquoted
            && next.is_some_and(|(_, character)| character == '(')
            && let Some(name) = word.text.strip_suffix('=')
            && (valid_variable_name(name) || array_parameter(name).is_some())
        {
            if aliases.redirect_target
                || cases.in_header()
                || for_header.is_some()
                || !aliases.command_position
                    && matches!(aliases.array_arguments, ArrayArguments::None)
            {
                return Err(UNEXPECTED_LEFT_PAREN);
            }
            let (end, body) = parenthesized_body(source, position, true)?;
            let values =
                tokenize_array_elements(body.to_owned(), aliases.aliases, extglob_enabled)?;
            let suffix = source[end..].chars().next().is_some_and(|character| {
                !matches!(
                    character,
                    ' ' | '\t' | '\n' | ';' | '|' | '&' | '<' | '>' | '(' | ')'
                )
            });
            if suffix || matches!(aliases.array_arguments, ArrayArguments::Expanded) {
                word.text.push('(');
                for (index, value) in values.iter().enumerate() {
                    if index > 0 {
                        word.text.push(' ');
                    }
                    word.append_word(value);
                }
                word.text.push(')');
                literal_word = false;
            } else {
                tokens.push(Token::ArrayAssignment {
                    name: name.to_owned(),
                    values,
                });
                word = Word::default();
                active_word = false;
                literal_word = true;
            }
            while characters
                .peek()
                .is_some_and(|(character_position, _)| *character_position < end)
            {
                characters.next();
            }
            continue;
        }
        if command_syntax
            && !active_word
            && quote == Quote::Unquoted
            && aliases.command_position
            && let Some((end, name, body)) =
                function_definition_at(source, position, extglob_enabled)?
        {
            parse(&body, true, aliases.aliases, extglob_enabled)?;
            tokens.push(Token::FunctionDefinition { name, body });
            aliases.operator();
            while characters
                .peek()
                .is_some_and(|(character_position, _)| *character_position < end)
            {
                characters.next();
            }
            continue;
        }
        if command_syntax
            && !active_word
            && quote == Quote::Unquoted
            && matches!(for_header, Some(3))
            && source[position..].starts_with('{')
        {
            let (end, body) = brace_group_at(source, position)?;
            for_header = None;
            aliases.operator();
            tokens.push(Token::BraceGroup(body));
            while characters
                .peek()
                .is_some_and(|(character_position, _)| *character_position < end)
            {
                characters.next();
            }
            continue;
        }
        if command_syntax
            && !active_word
            && quote == Quote::Unquoted
            && aliases.command_position
            && source[position..].starts_with('{')
            && source[position + 1..]
                .chars()
                .next()
                .is_some_and(|character| matches!(character, ' ' | '\t' | '\n'))
        {
            let (end, body) = brace_group_at(source, position)?;
            aliases.operator();
            tokens.push(Token::BraceGroup(body));
            while characters
                .peek()
                .is_some_and(|(character_position, _)| *character_position < end)
            {
                characters.next();
            }
            continue;
        }
        if command_syntax
            && !active_word
            && quote == Quote::Unquoted
            && aliases.command_position
            && source[position..].starts_with("((")
        {
            let end = arithmetic_command_end(source, position + 2)?;
            let expression = source[position + 2..end].trim().to_owned();
            aliases.advance(position);
            aliases.operator();
            tokens.push(Token::ArithmeticCommand(expression));
            while characters
                .peek()
                .is_some_and(|(character_position, _)| *character_position <= end + 1)
            {
                characters.next();
            }
            continue;
        }
        if command_syntax
            && !active_word
            && quote == Quote::Unquoted
            && for_header.is_none()
            && !cases.in_pattern()
            && source[position..].starts_with('(')
            && !source[position..].starts_with("((")
        {
            let (end, body) = parenthesized_group_at(source, position)?;
            aliases.operator();
            tokens.push(Token::Subshell(body));
            while characters
                .peek()
                .is_some_and(|(character_position, _)| *character_position < end)
            {
                characters.next();
            }
            continue;
        }
        if !arithmetic
            && quote == Quote::Unquoted
            && word.expansions.is_empty()
            && (active_word && valid_variable_name(&word.text) || !active_word && array_elements)
            && source[position..].starts_with('[')
            && let Some(end) = indexed_assignment_subscript_end(source, position)
        {
            if !active_word {
                word_start = position;
                word.wildcards.push(0);
                active_word = true;
            }
            word.text.push_str(&source[position..end]);
            while characters
                .peek()
                .is_some_and(|(character_position, _)| *character_position < end)
            {
                characters.next();
            }
            continue;
        }
        let case_header = cases.in_header();
        let extglob_open = extglob_enabled
            && active_word
            && next.is_some_and(|(_, character)| character == '(')
            && trailing_extglob_operator(&word);
        let extglob_continuation = extglob_open
            || extglob_enabled
                && extglob_depth > 0
                && next.is_some_and(|(_, character)| matches!(character, '|' | ')'));
        let boundary = !extglob_continuation
            && next.is_none_or(|(_, character)| {
                matches!(character, ' ' | '\t' | '\n')
                    || matches!(character, ';' | '|' | '&' | '<' | '>' | '(' | ')')
            });
        let numbered = active_word
            && literal_word
            && next.is_some_and(|(_, character)| matches!(character, '<' | '>'))
            && word.text.bytes().all(|byte| byte.is_ascii_digit());
        if active_word && quote == Quote::Unquoted && boundary && !numbered {
            let name = if literal_word { word.text.as_str() } else { "" };
            let reserved = if !command_syntax || !literal_word || aliases.redirect_target {
                None
            } else if case_header {
                cases.keyword(name, aliases.command_position)
            } else {
                match for_header {
                    Some(0 | 2) => None,
                    Some(1) if name == "in" => Some(ReservedWord::In),
                    Some(3) if name == "do" => Some(ReservedWord::Do),
                    Some(3) if name == "done" => Some(ReservedWord::Done),
                    Some(_) => None,
                    None if aliases.command_position => cases.keyword(name, true).or(match name {
                        "if" => Some(ReservedWord::If),
                        "then" => Some(ReservedWord::Then),
                        "elif" => Some(ReservedWord::Elif),
                        "else" => Some(ReservedWord::Else),
                        "fi" => Some(ReservedWord::Fi),
                        "for" => Some(ReservedWord::For),
                        "while" => Some(ReservedWord::While),
                        "until" => Some(ReservedWord::Until),
                        "do" => Some(ReservedWord::Do),
                        "done" => Some(ReservedWord::Done),
                        _ => None,
                    }),
                    None => None,
                }
            };
            if reserved == Some(ReservedWord::Esac)
                && matches!(tokens.last(), Some(Token::CasePatternStart))
            {
                return Err(INVALID_CASE);
            }
            cases.word(reserved);
            if let Some(reserved) = reserved {
                for_header = match reserved {
                    ReservedWord::For => Some(0),
                    ReservedWord::In => Some(2),
                    ReservedWord::Do => None,
                    _ => for_header,
                };
                aliases.operator();
                if matches!(
                    reserved,
                    ReservedWord::For
                        | ReservedWord::In
                        | ReservedWord::Case
                        | ReservedWord::CaseIn
                        | ReservedWord::Esac
                ) {
                    aliases.command_position = false;
                }
                tokens.push(Token::Reserved(reserved, word_start..position));
                word = Word::default();
                active_word = false;
                literal_word = true;
            } else {
                if for_header == Some(0) {
                    for_header = Some(1);
                }
                let assignment_prefix = source[word_start..position]
                    .split_once('=')
                    .is_some_and(|(name, _)| valid_variable_name(name));
                if command_syntax
                    && !case_header
                    && let Some(value) = aliases.word(name, word_start..position, assignment_prefix)
                {
                    drop(characters);
                    source.replace_range(word_start..position, value);
                    characters = indexed(source, word_start).peekable();
                    word = Word::default();
                    active_word = false;
                    literal_word = true;
                    continue;
                }
                tokens.push(Token::Word(std::mem::take(&mut word)));
                active_word = false;
                literal_word = true;
            }
        }
        let Some((position, character)) = characters.next() else {
            break;
        };
        if !active_word {
            word_start = position;
            aliases.advance(position);
        }
        match (quote, character) {
            (Quote::Double, '"') if arithmetic => {}
            (Quote::Single, '\'') | (Quote::Double, '"') => quote = Quote::Unquoted,
            (Quote::Unquoted, '\'') => {
                quote = Quote::Single;
                active_word = true;
                literal_word = false;
                word.preserve_empty = true;
            }
            (Quote::Unquoted, '"') => {
                quote = Quote::Double;
                active_word = true;
                literal_word = false;
                word.preserve_empty = true;
            }
            (Quote::Unquoted, '(' | ';' | '|' | '&' | '<' | '>')
                if array_elements && !extglob_open && extglob_depth == 0 =>
            {
                return Err(array_operator_error(&source[position..]));
            }
            (Quote::Unquoted, ' ' | '\t' | '\n' | ';' | '|' | '&')
                if !(character == '|' && extglob_depth > 0) =>
            {
                if !matches!(character, ' ' | '\t') {
                    aliases.operator();
                }
                if matches!(character, '\n' | ';') && matches!(for_header, Some(1 | 2)) {
                    for_header = Some(3);
                }
                match character {
                    ';' => tokens.push(match cases.terminator(&mut characters) {
                        Some((length, terminator)) => {
                            Token::CaseTerminator(position..position + length, terminator)
                        }
                        None => Token::Operator(position..position + 1, Some(Condition::Always)),
                    }),
                    '|' if characters.next_if(|(_, next)| *next == '|').is_some() => {
                        tokens.push(Token::Operator(
                            position..position + 2,
                            Some(Condition::OnFailure),
                        ));
                    }
                    '&' if characters.next_if(|(_, next)| *next == '&').is_some() => {
                        tokens.push(Token::Operator(
                            position..position + 2,
                            Some(Condition::OnSuccess),
                        ));
                    }
                    '&' if !cases.stack.is_empty() => return Err(INVALID_CASE),
                    '&' => tokens.push(Token::Background(position..position + 1)),
                    '|' => tokens.push(Token::Operator(position..position + 1, None)),
                    '\n' => tokens.push(Token::LineBreak(position)),
                    _ => {}
                }
            }
            (Quote::Unquoted, '!')
                if command_syntax
                    && !active_word
                    && aliases.command_position
                    && characters.peek().is_none_or(|(_, next)| {
                        matches!(next, ' ' | '\t' | '\n' | ';' | '|' | '&')
                    }) =>
            {
                tokens.push(Token::Negate);
                aliases.operator();
            }
            (Quote::Unquoted, '#') if !active_word => {
                while characters.peek().is_some_and(|(_, next)| *next != '\n') {
                    characters.next();
                }
            }
            (Quote::Unquoted, '<' | '>') => {
                let descriptor = if numbered {
                    let number = std::mem::take(&mut word).text;
                    if number != "2" || character != '>' {
                        return Err("unsupported redirection descriptor");
                    }
                    true
                } else {
                    false
                };
                active_word = false;
                literal_word = true;
                let token = match (
                    character,
                    descriptor,
                    characters.peek().map(|(_, next)| *next),
                ) {
                    ('>', true, Some('&')) => {
                        characters.next();
                        if !matches!(characters.next(), Some((_, '1')))
                            || characters.peek().is_some_and(|(_, next)| {
                                !matches!(
                                    next,
                                    ' ' | '\t' | '\n' | ';' | '|' | '&' | '<' | '>' | ')'
                                )
                            })
                        {
                            return Err("only '2>&1' descriptor duplication is supported");
                        }
                        Token::ErrorToOutput
                    }
                    ('>', false, Some('>')) => {
                        characters.next();
                        Token::File(RedirectFile::Append)
                    }
                    ('<', false, Some('<')) => {
                        characters.next();
                        if characters.next_if(|(_, next)| *next == '<').is_some() {
                            Token::HereStringStart
                        } else {
                            Token::HereDocumentStart
                        }
                    }
                    ('>', false, Some('&')) if source[position..].starts_with(">&2") => {
                        characters.next();
                        if !matches!(characters.next(), Some((_, '2')))
                            || characters.peek().is_some_and(|(_, next)| {
                                !matches!(
                                    next,
                                    ' ' | '\t' | '\n' | ';' | '|' | '&' | '<' | '>' | ')'
                                )
                            })
                        {
                            return Err("only '>&2' descriptor duplication is supported");
                        }
                        Token::OutputToError
                    }
                    ('>', _, Some('>' | '&' | '|')) | ('<', _, Some('>' | '&')) => {
                        return Err("unsupported redirection operator");
                    }
                    ('>', true, _) => Token::File(RedirectFile::Error),
                    ('>', false, _) => Token::File(RedirectFile::Output),
                    _ => Token::File(RedirectFile::Input),
                };
                aliases.redirect_target = matches!(
                    token,
                    Token::File(_) | Token::HereDocumentStart | Token::HereStringStart
                );
                aliases.expand_next = false;
                tokens.push(token);
            }
            (Quote::Unquoted, '(') if extglob_open => {
                word.push_pattern_character('(', false);
                extglob_depth += 1;
                literal_word = false;
            }
            (Quote::Unquoted, '(') if cases.in_pattern() => tokens.push(Token::CasePatternStart),
            (Quote::Unquoted, '(')
                if matches!(for_header, Some(0))
                    && characters.next_if(|(_, next)| *next == '(').is_some() =>
            {
                let (end, expressions) = arithmetic_for_header(source, position + 2)?;
                for_header = Some(3);
                aliases.operator();
                tokens.push(Token::ArithmeticFor {
                    initializer: expressions[0].clone(),
                    condition: expressions[1].clone(),
                    step: expressions[2].clone(),
                });
                while characters
                    .peek()
                    .is_some_and(|(character_position, _)| *character_position <= end + 1)
                {
                    characters.next();
                }
            }
            (Quote::Unquoted, ')') if extglob_depth > 0 => {
                word.push_pattern_character(')', false);
                extglob_depth -= 1;
                literal_word = false;
            }
            (Quote::Unquoted, '|') if extglob_depth > 0 => {
                word.push_pattern_character('|', false);
                literal_word = false;
            }
            (Quote::Unquoted, ')') if cases.in_pattern() => {
                cases.close_pattern();
                aliases.operator();
                tokens.push(Token::CasePatternEnd(position));
            }
            (Quote::Unquoted, '(' | ')') if !cases.stack.is_empty() => {
                return Err(INVALID_CASE);
            }
            (Quote::Unquoted, ')') => return Err(UNEXPECTED_RIGHT_PAREN),
            (Quote::Unquoted, '(') => return Err(UNEXPECTED_LEFT_PAREN),
            (Quote::Unquoted | Quote::Double, '\\') => {
                let Some(&(_, next)) = characters.peek() else {
                    return Err("unfinished escape");
                };
                if escapes(quote, next) {
                    characters.next();
                    if next == '\n' {
                        continue;
                    }
                    word.push_pattern_character(next, true);
                } else {
                    word.push_pattern_character('\\', true);
                }
                active_word = true;
                literal_word = false;
            }
            (Quote::Unquoted | Quote::Double, '`') => {
                let (_, command) = backquoted_command(&mut characters)?;
                record_expansion(&mut word, "$()", ExpansionKind::Command(command), quote);
                active_word = true;
                literal_word = false;
            }
            (Quote::Unquoted | Quote::Double, '$') => {
                let Some(&(_, next)) = characters.peek() else {
                    word.push_pattern_character('$', quote != Quote::Unquoted);
                    active_word = true;
                    literal_word = false;
                    continue;
                };
                if next == '(' {
                    let begin = characters.next().unwrap().0 + 1;
                    let kind = if characters.next_if(|(_, next)| *next == '(').is_some() {
                        let end = substitution_end(source, &mut characters, 1)?;
                        characters
                            .next_if(|(_, next)| *next == ')')
                            .ok_or("missing closing parentheses in arithmetic expansion")?;
                        ExpansionKind::Arithmetic(source[begin + 1..end].to_owned())
                    } else {
                        let end = substitution_end(source, &mut characters, 1)?;
                        ExpansionKind::Command(source[begin..end].to_owned())
                    };
                    record_expansion(&mut word, "$()", kind, quote);
                    active_word = true;
                    literal_word = false;
                    continue;
                }
                if next == '\'' && quote == Quote::Unquoted {
                    characters.next();
                    ansi_c_quoted_characters(&mut characters, &mut word)?;
                    word.preserve_empty = true;
                    active_word = true;
                    literal_word = false;
                    continue;
                }
                if matches!(next, '?' | '$') {
                    characters.next();
                    let (marker, kind) = if next == '?' {
                        ("$?", ExpansionKind::Status)
                    } else {
                        ("$$", ExpansionKind::ShellPid)
                    };
                    record_expansion(&mut word, marker, kind, quote);
                    active_word = true;
                    literal_word = false;
                    continue;
                }
                if next == '{' {
                    characters.next();
                    let mut parameter = String::new();
                    let mut nested = 0usize;
                    let mut command_depth = 0usize;
                    let mut fallback_quote = Quote::Unquoted;
                    let mut escaped = false;
                    let mut closed = false;
                    while let Some((_, character)) = characters.next() {
                        if escaped {
                            parameter.push(character);
                            escaped = false;
                        } else if character == '\\' && fallback_quote != Quote::Single {
                            parameter.push(character);
                            escaped = true;
                        } else if character == '\'' && fallback_quote != Quote::Double {
                            parameter.push(character);
                            fallback_quote = if fallback_quote == Quote::Single {
                                Quote::Unquoted
                            } else {
                                Quote::Single
                            };
                        } else if character == '"' && fallback_quote != Quote::Single {
                            parameter.push(character);
                            fallback_quote = if fallback_quote == Quote::Double {
                                Quote::Unquoted
                            } else {
                                Quote::Double
                            };
                        } else if fallback_quote != Quote::Single
                            && character == '$'
                            && characters.peek().is_some_and(|(_, next)| *next == '(')
                        {
                            characters.next();
                            parameter.push_str("$(");
                            command_depth += 1;
                        } else if fallback_quote != Quote::Single
                            && character == '$'
                            && characters.peek().is_some_and(|(_, next)| *next == '{')
                        {
                            characters.next();
                            parameter.push_str("${");
                            nested += 1;
                        } else if command_depth > 0 && character == '(' {
                            parameter.push(character);
                            command_depth += 1;
                        } else if command_depth > 0 && character == ')' {
                            parameter.push(character);
                            command_depth -= 1;
                        } else if command_depth == 0
                            && fallback_quote != Quote::Single
                            && character == '}'
                        {
                            if nested == 0 {
                                closed = true;
                                break;
                            }
                            nested -= 1;
                            parameter.push(character);
                        } else {
                            parameter.push(character);
                        }
                    }
                    if !closed {
                        return Err("unterminated variable expansion");
                    }
                    if let Some((name, selector)) =
                        parameter.strip_prefix('!').and_then(array_parameter)
                        && matches!(selector, "@" | "*")
                    {
                        record_list_expansion(
                            &mut word,
                            &format!("${{{parameter}}}"),
                            ExpansionKind::ArrayIndices(name.to_owned(), selector == "*"),
                            quote,
                            selector == "@",
                        );
                        active_word = true;
                        literal_word = false;
                        continue;
                    }
                    if let Some(name) = parameter.strip_prefix('!')
                        && (valid_variable_name(name)
                            || is_positional_parameter(name)
                            || matches!(name, "?" | "#"))
                    {
                        record_expansion(
                            &mut word,
                            &format!("${{{parameter}}}"),
                            ExpansionKind::Indirect(name.to_owned()),
                            quote,
                        );
                        active_word = true;
                        literal_word = false;
                        continue;
                    }
                    if let Some(name) = parameter.strip_prefix('#')
                        && let Some((name, selector)) = array_parameter(name)
                        && matches!(selector, "@" | "*")
                    {
                        record_expansion(
                            &mut word,
                            &format!("${{{parameter}}}"),
                            ExpansionKind::ArrayLength(name.to_owned()),
                            quote,
                        );
                        active_word = true;
                        literal_word = false;
                        continue;
                    }
                    if let Some(name) = parameter.strip_prefix('#')
                        && let Some((name, selector)) = array_parameter(name)
                        && !matches!(selector, "@" | "*")
                    {
                        record_expansion(
                            &mut word,
                            &format!("${{{parameter}}}"),
                            ExpansionKind::ArrayElementLength(name.to_owned(), selector.to_owned()),
                            quote,
                        );
                        active_word = true;
                        literal_word = false;
                        continue;
                    }
                    if let Some(name) = parameter.strip_prefix('#')
                        && (is_scalar_parameter(name) || matches!(name, "@" | "*"))
                    {
                        record_expansion(
                            &mut word,
                            &format!("${{{parameter}}}"),
                            ExpansionKind::ParameterLength(name.to_owned()),
                            quote,
                        );
                        active_word = true;
                        literal_word = false;
                        continue;
                    }
                    if let Some((name, selector)) = array_parameter(&parameter) {
                        let kind = match selector {
                            "@" => ExpansionKind::ArrayValues(name.to_owned(), false),
                            "*" => ExpansionKind::ArrayValues(name.to_owned(), true),
                            index => ExpansionKind::ArrayElement(name.to_owned(), index.to_owned()),
                        };
                        record_list_expansion(
                            &mut word,
                            &format!("${{{parameter}}}"),
                            kind,
                            quote,
                            selector == "@",
                        );
                        active_word = true;
                        literal_word = false;
                        continue;
                    }
                    if let Some(mut substring) = parameter_substring(&parameter)? {
                        substring.join_with_space = arithmetic && substring.is_positional_list();
                        let preserves_boundaries = !arithmetic
                            && (substring.name == "@"
                                || substring.array_list().is_some_and(|(_, at)| at));
                        record_expansion(
                            &mut word,
                            &format!("${{{parameter}}}"),
                            ExpansionKind::Substring(Box::new(substring)),
                            quote,
                        );
                        if preserves_boundaries {
                            word.drop_if_empty = true;
                            if quote == Quote::Double {
                                word.preserve_empty = false;
                            }
                        }
                        active_word = true;
                        literal_word = false;
                        continue;
                    }
                    if let Some(pattern_removal) =
                        parameter_pattern_removal(&parameter, aliases.aliases, extglob_enabled)?
                    {
                        let list_at = pattern_list_at(&pattern_removal.name);
                        record_list_expansion(
                            &mut word,
                            &format!("${{{parameter}}}"),
                            ExpansionKind::PatternRemoval(Box::new(pattern_removal)),
                            quote,
                            list_at,
                        );
                        active_word = true;
                        literal_word = false;
                        continue;
                    }
                    if let Some(pattern_replacement) =
                        parameter_pattern_replacement(&parameter, aliases.aliases, extglob_enabled)?
                    {
                        let list_at = pattern_list_at(&pattern_replacement.name);
                        record_list_expansion(
                            &mut word,
                            &format!("${{{parameter}}}"),
                            ExpansionKind::PatternReplacement(Box::new(pattern_replacement)),
                            quote,
                            list_at,
                        );
                        active_word = true;
                        literal_word = false;
                        continue;
                    }
                    if let Some(parameter_expansion) =
                        parameter_default(&parameter, aliases.aliases, extglob_enabled)?
                    {
                        record_expansion(
                            &mut word,
                            &format!("${{{parameter}}}"),
                            ExpansionKind::DefaultValue(Box::new(parameter_expansion)),
                            quote,
                        );
                        active_word = true;
                        literal_word = false;
                        continue;
                    }
                    let name = parameter;
                    if name == "?" {
                        record_expansion(&mut word, "${?}", ExpansionKind::Status, quote);
                    } else if name == "$" {
                        record_expansion(&mut word, "${$}", ExpansionKind::ShellPid, quote);
                    } else if name == "#" {
                        record_expansion(&mut word, "${#}", ExpansionKind::ParameterCount, quote);
                    } else if name == "@" {
                        record_positional_at(&mut word, quote);
                    } else if name == "*" {
                        record_expansion(&mut word, "${*}", ExpansionKind::PositionalStar, quote);
                    } else if is_positional_parameter(&name) {
                        let index = name.parse().unwrap_or(usize::MAX);
                        record_expansion(
                            &mut word,
                            &format!("${{{name}}}"),
                            ExpansionKind::Positional(index),
                            quote,
                        );
                    } else if valid_variable_name(&name) || name == "-" {
                        record_expansion(
                            &mut word,
                            &format!("${{{name}}}"),
                            ExpansionKind::Variable(name),
                            quote,
                        );
                    } else {
                        return Err("bad variable name");
                    }
                    active_word = true;
                    literal_word = false;
                    continue;
                }
                if next == '_' || next.is_ascii_alphabetic() {
                    let mut name = String::new();
                    while characters.peek().is_some_and(|(_, character)| {
                        *character == '_' || character.is_ascii_alphanumeric()
                    }) {
                        name.push(characters.next().unwrap().1);
                    }
                    record_variable(&mut word, name, quote);
                    active_word = true;
                    literal_word = false;
                    continue;
                }
                if next.is_ascii_digit() || next == '#' {
                    characters.next();
                    let kind = if next == '#' {
                        ExpansionKind::ParameterCount
                    } else {
                        ExpansionKind::Positional((next as u8 - b'0').into())
                    };
                    record_expansion(&mut word, &format!("${next}"), kind, quote);
                    active_word = true;
                    literal_word = false;
                    continue;
                }
                if next == '@' {
                    characters.next();
                    record_positional_at(&mut word, quote);
                    active_word = true;
                    literal_word = false;
                    continue;
                }
                if next == '*' {
                    characters.next();
                    record_expansion(&mut word, "$*", ExpansionKind::PositionalStar, quote);
                    active_word = true;
                    literal_word = false;
                    continue;
                }
                if next == '!' {
                    characters.next();
                    record_expansion(&mut word, "$!", ExpansionKind::LastBackgroundPid, quote);
                    active_word = true;
                    literal_word = false;
                    continue;
                }
                if next == '-' {
                    characters.next();
                    record_expansion(
                        &mut word,
                        "$-",
                        ExpansionKind::Variable("-".to_owned()),
                        quote,
                    );
                    active_word = true;
                    literal_word = false;
                    continue;
                }
                if next == '@' {
                    return Err("special parameter expansion is not supported");
                }
                word.push_pattern_character('$', quote != Quote::Unquoted);
                active_word = true;
                literal_word = false;
            }
            (Quote::Unquoted, '~')
                if !active_word
                    && characters.peek().is_none_or(|(_, next)| {
                        matches!(
                            next,
                            '/' | ' ' | '\t' | '\n' | ';' | '|' | '&' | '<' | '>' | ')'
                        )
                    }) =>
            {
                append_home(&mut word);
                active_word = true;
                literal_word = false;
            }
            (_, character) => {
                word.push_pattern_character(character, quote != Quote::Unquoted);
                active_word = true;
            }
        }
    }
    if arithmetic {
        tokens.push(Token::Word(word));
    } else if quote != Quote::Unquoted {
        return Err("unterminated quote");
    }
    Ok(tokens)
}

fn conditional_command_at(
    source: &str,
    start: usize,
    extglob_enabled: bool,
) -> Result<Option<(usize, ConditionalCommand)>, &'static str> {
    if !source[start..].starts_with("[[")
        || !source[start + 2..]
            .chars()
            .next()
            .is_some_and(|character| matches!(character, ' ' | '\t' | '\n'))
    {
        return Ok(None);
    }
    let mut cursor = start + 2;
    let mut quote = Quote::Unquoted;
    let mut escaped = false;
    let mut parameter_depth = 0;
    let mut close = None;
    while let Some(character) = source[cursor..].chars().next() {
        let position = cursor;
        if quote == Quote::Unquoted
            && parameter_depth == 0
            && source[position..].starts_with("]]")
            && position > start + 2
            && source[..position]
                .chars()
                .next_back()
                .is_some_and(char::is_whitespace)
        {
            let end = position + 2;
            if source[end..]
                .chars()
                .next()
                .is_none_or(|next| matches!(next, ' ' | '\t' | '\n' | ';' | '|' | '&' | ')'))
            {
                close = Some((position, end));
                break;
            }
        }
        cursor += character.len_utf8();
        if escaped {
            escaped = false;
            continue;
        }
        if character == '\\' && quote != Quote::Single {
            escaped = true;
            continue;
        }
        match (quote, character) {
            (Quote::Unquoted, '\'') => quote = Quote::Single,
            (Quote::Unquoted, '"') => quote = Quote::Double,
            (Quote::Single, '\'') | (Quote::Double, '"') => quote = Quote::Unquoted,
            (Quote::Unquoted | Quote::Double, '$') if source[cursor..].starts_with('(') => {
                cursor =
                    substitution_end(source, &mut indexed(source, cursor + 1).peekable(), 1)? + 1;
            }
            (Quote::Unquoted | Quote::Double, '$') if source[cursor..].starts_with('{') => {
                parameter_depth += 1;
            }
            (Quote::Unquoted, '}') if parameter_depth > 0 => parameter_depth -= 1,
            (Quote::Unquoted | Quote::Double, '`') => {
                (cursor, _) = backquoted_command(&mut indexed(source, cursor).peekable())?;
            }
            _ => {}
        }
    }
    let Some((close_start, end)) = close else {
        return Err("expected ']]'");
    };
    let mut body = source[start + 2..close_start].trim().to_owned();
    let tokens = conditional_tokens(&mut body, extglob_enabled)?;
    Ok(Some((end, ConditionalCommand { tokens })))
}

fn conditional_tokens(
    source: &mut String,
    extglob_enabled: bool,
) -> Result<Vec<ConditionalToken>, &'static str> {
    let tokens = tokenize(source, &Aliases::default(), false, extglob_enabled)?;
    let mut converted = Vec::with_capacity(tokens.len());
    for token in tokens {
        match token {
            Token::Word(word) => converted.push(ConditionalToken::Word(word)),
            Token::Subshell(mut body) => {
                converted.push(ConditionalToken::Group(conditional_tokens(
                    &mut body,
                    extglob_enabled,
                )?));
            }
            Token::Negate => converted.push(ConditionalToken::Not),
            Token::Operator(_, Some(Condition::OnSuccess)) => {
                converted.push(ConditionalToken::And);
            }
            Token::Operator(_, Some(Condition::OnFailure)) => {
                converted.push(ConditionalToken::Or);
            }
            Token::File(RedirectFile::Input) => {
                converted.push(ConditionalToken::Less);
            }
            Token::File(RedirectFile::Output) => {
                converted.push(ConditionalToken::Greater);
            }
            Token::LineBreak(_) => {}
            _ => return Err("unsupported conditional expression"),
        }
    }
    Ok(converted)
}

fn function_definition_at(
    source: &str,
    start: usize,
    extglob_enabled: bool,
) -> Result<Option<(usize, String, String)>, &'static str> {
    let mut cursor = start;
    let function_keyword = source[cursor..]
        .strip_prefix("function")
        .is_some_and(|suffix| {
            suffix.is_empty()
                || suffix
                    .chars()
                    .next()
                    .is_some_and(|character| matches!(character, ' ' | '\t' | '\n'))
        });
    if function_keyword {
        cursor += "function".len();
        while source[cursor..].starts_with([' ', '\t', '\n']) {
            let Some(character) = source[cursor..].chars().next() else {
                return Err(INCOMPLETE_COMPOUND_COMMAND);
            };
            cursor += character.len_utf8();
        }
        if source[cursor..].is_empty() {
            return Err(INCOMPLETE_COMPOUND_COMMAND);
        }
    }
    let name_start = cursor;
    let Some(first) = source[cursor..].chars().next() else {
        return if function_keyword {
            Err(INCOMPLETE_COMPOUND_COMMAND)
        } else {
            Ok(None)
        };
    };
    if !(first == '_' || first.is_ascii_alphabetic()) {
        return if function_keyword {
            Err("invalid function name")
        } else {
            Ok(None)
        };
    }
    cursor += first.len_utf8();
    while let Some(character) = source[cursor..].chars().next()
        && (character == '_' || character.is_ascii_alphanumeric())
    {
        cursor += character.len_utf8();
    }
    let name = source[name_start..cursor].to_owned();
    while source[cursor..].starts_with([' ', '\t', '\n']) {
        let Some(character) = source[cursor..].chars().next() else {
            return Err(INCOMPLETE_COMPOUND_COMMAND);
        };
        cursor += character.len_utf8();
    }
    let mut function_header_parentheses = false;
    if source[cursor..].starts_with("()") {
        cursor += 2;
        function_header_parentheses = true;
        while source[cursor..].starts_with([' ', '\t', '\n']) {
            let Some(character) = source[cursor..].chars().next() else {
                return Err(INCOMPLETE_COMPOUND_COMMAND);
            };
            cursor += character.len_utf8();
        }
    } else if !function_keyword {
        return Ok(None);
    }
    let compound_start = cursor;
    if !source[cursor..].starts_with('{') {
        if source[cursor..].is_empty() {
            return Err(INCOMPLETE_COMPOUND_COMMAND);
        }
        if function_keyword {
            if source[cursor..].starts_with("((") {
                let end = arithmetic_command_end(source, compound_start + 2)? + 2;
                return Ok(Some((end, name, source[compound_start..end].to_owned())));
            }
            if source[cursor..].starts_with('(') && function_header_parentheses {
                let (end, _) = parenthesized_group_at(source, compound_start)?;
                return Ok(Some((end, name, source[compound_start..end].to_owned())));
            }
            let mut body_source = source[compound_start..].to_owned();
            let _documents = prepare_here_documents(&mut body_source)?;
            let body_tokens = tokenize(
                &mut body_source,
                &Aliases::default(),
                false,
                extglob_enabled,
            )?;
            let mut closers = Vec::new();
            for token in body_tokens {
                if let Token::Reserved(word, range) = token {
                    if let Some(closer) = compound_closer(word) {
                        closers.push(closer);
                    } else if closers.last() == Some(&word) {
                        closers.pop();
                        if closers.is_empty() {
                            let end = compound_start + range.end;
                            return Ok(Some((end, name, source[compound_start..end].to_owned())));
                        }
                    }
                }
            }
            return Err(INCOMPLETE_COMPOUND_COMMAND);
        }
        return Ok(None);
    }
    let body_start = cursor + 1;
    cursor = body_start;
    let mut brace_depth = 1;
    let mut substitution_depth = 0;
    let mut substitution_parens = Vec::new();
    let mut quote = Quote::Unquoted;
    let mut escaped = false;
    let mut comment = false;
    let mut word_start = true;
    while let Some(character) = source[cursor..].chars().next() {
        let position = cursor;
        cursor += character.len_utf8();
        if comment {
            if character == '\n' {
                comment = false;
                word_start = true;
            }
            continue;
        }
        if escaped {
            escaped = false;
            word_start = false;
            continue;
        }
        if character == '\\' && quote != Quote::Single {
            escaped = true;
            continue;
        }
        match (quote, character) {
            (Quote::Unquoted, '\'') => quote = Quote::Single,
            (Quote::Unquoted, '"') => quote = Quote::Double,
            (Quote::Single, '\'') | (Quote::Double, '"') => quote = Quote::Unquoted,
            (Quote::Unquoted, '#') if word_start => comment = true,
            (Quote::Unquoted | Quote::Double, '`') => {
                (cursor, _) = backquoted_command(&mut indexed(source, cursor).peekable())?;
                word_start = false;
            }
            (Quote::Unquoted | Quote::Double, '$') if source[cursor..].starts_with('(') => {
                cursor += 1;
                if source[cursor..].starts_with('(') {
                    cursor += 1;
                    substitution_parens.push(2);
                } else {
                    substitution_parens.push(1);
                }
                substitution_depth += 1;
                word_start = false;
            }
            (Quote::Unquoted, '(') if substitution_depth > 0 => {
                *substitution_parens
                    .last_mut()
                    .ok_or(INCOMPLETE_COMPOUND_COMMAND)? += 1;
                word_start = true;
            }
            (Quote::Unquoted, ')') if substitution_depth > 0 => {
                let depth = substitution_parens
                    .last_mut()
                    .ok_or(INCOMPLETE_COMPOUND_COMMAND)?;
                *depth -= 1;
                if *depth == 0 {
                    substitution_parens.pop();
                    substitution_depth -= 1;
                }
                word_start = false;
            }
            (Quote::Unquoted, '{') if substitution_depth == 0 => {
                brace_depth += 1;
                word_start = true;
            }
            (Quote::Unquoted, '}') if substitution_depth == 0 => {
                brace_depth -= 1;
                if brace_depth == 0 {
                    return Ok(Some((
                        cursor,
                        name,
                        source[body_start..position].trim().to_owned(),
                    )));
                }
                word_start = false;
            }
            (Quote::Unquoted, ' ' | '\t' | '\n' | ';' | '|' | '&') => word_start = true,
            _ => word_start = false,
        }
    }
    Err(INCOMPLETE_COMPOUND_COMMAND)
}

fn compound_closer(word: ReservedWord) -> Option<ReservedWord> {
    match word {
        ReservedWord::If => Some(ReservedWord::Fi),
        ReservedWord::For | ReservedWord::While | ReservedWord::Until => Some(ReservedWord::Done),
        ReservedWord::Case => Some(ReservedWord::Esac),
        _ => None,
    }
}

fn brace_group_at(source: &str, start: usize) -> Result<(usize, String), &'static str> {
    let mut cursor = start + 1;
    let body_start = cursor;
    let mut depth = 1;
    let mut quote = Quote::Unquoted;
    let mut escaped = false;
    let mut comment = false;
    let mut word_start = true;
    while let Some(character) = source[cursor..].chars().next() {
        let position = cursor;
        cursor += character.len_utf8();
        if comment {
            if character == '\n' {
                comment = false;
                word_start = true;
            }
            continue;
        }
        if escaped {
            escaped = false;
            word_start = false;
            continue;
        }
        if character == '\\' && quote != Quote::Single {
            escaped = true;
            continue;
        }
        match (quote, character) {
            (Quote::Unquoted, '\'') => quote = Quote::Single,
            (Quote::Unquoted, '"') => quote = Quote::Double,
            (Quote::Single, '\'') | (Quote::Double, '"') => quote = Quote::Unquoted,
            (Quote::Unquoted, '#') if word_start => comment = true,
            (Quote::Unquoted | Quote::Double, '`') => {
                (cursor, _) = backquoted_command(&mut indexed(source, cursor).peekable())?;
                word_start = false;
            }
            (Quote::Unquoted, '{') => depth += 1,
            (Quote::Unquoted, '}') => {
                depth -= 1;
                if depth == 0 {
                    return Ok((cursor, source[body_start..position].trim().to_owned()));
                }
                word_start = false;
            }
            (Quote::Unquoted, ' ' | '\t' | '\n' | ';' | '|' | '&') => word_start = true,
            _ => word_start = false,
        }
    }
    Err(INCOMPLETE_COMPOUND_COMMAND)
}

fn parenthesized_group_at(source: &str, start: usize) -> Result<(usize, String), &'static str> {
    let (end, body) = parenthesized_body(source, start, false)?;
    Ok((end, body.trim().to_owned()))
}

fn parenthesized_body(
    source: &str,
    start: usize,
    array_elements: bool,
) -> Result<(usize, &str), &'static str> {
    let body_start = start + 1;
    let end = balanced_parenthesis_end(
        source,
        &mut indexed(source, body_start).peekable(),
        1,
        array_elements,
    )
    .map_err(|error| match error {
        "unterminated command substitution" => INCOMPLETE_COMPOUND_COMMAND,
        error => error,
    })?;
    Ok((end + 1, &source[body_start..end]))
}

pub(crate) fn array_initializer_words(
    source: &str,
    aliases: &Aliases,
    extglob_enabled: bool,
) -> Result<Option<Vec<Word>>, &'static str> {
    let source = source.trim();
    if !source.starts_with('(') {
        return Ok(None);
    }
    let (end, body) = parenthesized_body(source, 0, true)?;
    if !source[end..].trim().is_empty() {
        return Err("invalid indexed array assignment");
    }
    tokenize_array_elements(body.to_owned(), aliases, extglob_enabled).map(Some)
}

fn tokenize_array_elements(
    mut source: String,
    aliases: &Aliases,
    extglob_enabled: bool,
) -> Result<Vec<Word>, &'static str> {
    tokenize_with_array_elements(&mut source, aliases, false, extglob_enabled, true)?
        .into_iter()
        .filter(|token| !matches!(token, Token::LineBreak(_)))
        .map(|token| match token {
            Token::Word(word) => Ok(word),
            _ => Err("invalid indexed array assignment"),
        })
        .collect()
}

fn array_operator_error(source: &str) -> &'static str {
    match source.as_bytes() {
        [b'<', b'>', ..] => "unexpected array operator: <>",
        [b'<', b'<', b'<', ..] => "unexpected array operator: <<<",
        [b'<', b'<', ..] => "unexpected array operator: <<",
        [b'<', b'&', ..] => "unexpected array operator: <&",
        [b'<', ..] => "unexpected array operator: <",
        [b'>', b'>', ..] => "unexpected array operator: >>",
        [b'>', b'|', ..] => "unexpected array operator: >|",
        [b'>', b'&', ..] => "unexpected array operator: >&",
        [b'>', ..] => "unexpected array operator: >",
        [b'|', b'|', ..] => "unexpected array operator: ||",
        [b'|', b'&', ..] => "unexpected array operator: |&",
        [b'|', ..] => "unexpected array operator: |",
        [b'&', b'&', ..] => "unexpected array operator: &&",
        [b'&', b'>', b'>', ..] => "unexpected array operator: &>>",
        [b'&', b'>', ..] => "unexpected array operator: &>",
        [b'&', ..] => "unexpected array operator: &",
        [b';', b';', b'&', ..] => "unexpected array operator: ;;&",
        [b';', b';', ..] => "unexpected array operator: ;;",
        [b';', b'&', ..] => "unexpected array operator: ;&",
        [b';', ..] => "unexpected array operator: ;",
        [b'(', ..] => "unexpected array operator: (",
        _ => unreachable!(),
    }
}

fn escapes(quote: Quote, character: char) -> bool {
    quote == Quote::Unquoted || matches!(character, '$' | '`' | '"' | '\\' | '\n')
}

fn ansi_c_quoted_characters(
    characters: &mut Peekable<impl Iterator<Item = (usize, char)>>,
    word: &mut Word,
) -> Result<(), &'static str> {
    loop {
        let Some((_, character)) = characters.next() else {
            return Err("unterminated ANSI-C quote");
        };
        match character {
            '\'' => return Ok(()),
            '\\' => {
                let Some((_, escape)) = characters.next() else {
                    return Err("unterminated ANSI-C quote");
                };
                match escape {
                    'a' => word.push_pattern_character('\x07', true),
                    'b' => word.push_pattern_character('\x08', true),
                    'e' | 'E' => word.push_pattern_character('\x1b', true),
                    'f' => word.push_pattern_character('\x0c', true),
                    'n' => word.push_pattern_character('\n', true),
                    'r' => word.push_pattern_character('\r', true),
                    't' => word.push_pattern_character('\t', true),
                    'v' => word.push_pattern_character('\x0b', true),
                    '\\' => word.push_pattern_character('\\', true),
                    '\'' => word.push_pattern_character('\'', true),
                    '"' => word.push_pattern_character('"', true),
                    '?' => word.push_pattern_character('?', true),
                    'c' => {
                        if characters.peek().is_some_and(|(_, next)| *next == '\'') {
                            word.push_pattern_character('\\', true);
                            word.push_pattern_character('c', true);
                            continue;
                        }
                        let Some((_, control)) = characters.next() else {
                            return Err("incomplete ANSI-C control escape");
                        };
                        let control = match control {
                            '?' => '\x7f',
                            control if control.is_ascii() => char::from((control as u8) & 0x1f),
                            _ => return Err("invalid ANSI-C control escape"),
                        };
                        word.push_pattern_character(control, true);
                    }
                    '0'..='7' => {
                        let mut value = escape.to_digit(8).unwrap();
                        for _ in 0..2 {
                            let Some((_, next @ '0'..='7')) =
                                characters.next_if(|(_, next)| matches!(next, '0'..='7'))
                            else {
                                break;
                            };
                            value = value * 8 + next.to_digit(8).unwrap();
                        }
                        word.push_pattern_character(
                            char::from_u32(value).ok_or("invalid ANSI-C octal escape")?,
                            true,
                        );
                    }
                    'x' => {
                        let mut value = 0;
                        let mut digits = 0;
                        while digits < 2 {
                            let Some((_, next)) =
                                characters.next_if(|(_, next)| next.is_ascii_hexdigit())
                            else {
                                break;
                            };
                            value = value * 16 + next.to_digit(16).unwrap();
                            digits += 1;
                        }
                        if digits == 0 {
                            word.push_pattern_character('\\', true);
                            word.push_pattern_character('x', true);
                        } else {
                            word.push_pattern_character(
                                char::from_u32(value).ok_or("invalid ANSI-C hexadecimal escape")?,
                                true,
                            );
                        }
                    }
                    'u' | 'U' => {
                        let digits = if escape == 'u' { 4 } else { 8 };
                        let mut value = 0u32;
                        let mut count = 0;
                        while count < digits {
                            let Some((_, next)) =
                                characters.next_if(|(_, next)| next.is_ascii_hexdigit())
                            else {
                                break;
                            };
                            value = value * 16 + next.to_digit(16).unwrap();
                            count += 1;
                        }
                        if count == 0 {
                            word.push_pattern_character('\\', true);
                            word.push_pattern_character(escape, true);
                        } else if value <= 0x7f {
                            word.push_pattern_character(char::from(value as u8), true);
                        } else {
                            record_expansion(
                                word,
                                &format!("\\{escape}{value:X}"),
                                ExpansionKind::AnsiUnicode(value),
                                Quote::Double,
                            );
                        }
                    }
                    _ => {
                        word.push_pattern_character('\\', true);
                        word.push_pattern_character(escape, true);
                    }
                }
            }
            character => word.push_pattern_character(character, true),
        }
    }
}

pub(crate) fn arithmetic_word(source: &str) -> io::Result<Word> {
    let mut input = source.to_owned();
    let mut tokens =
        tokenize(&mut input, &Aliases::default(), true, false).map_err(io::Error::other)?;
    match tokens.pop() {
        Some(Token::Word(word)) if tokens.is_empty() => Ok(word),
        _ => Err(io::Error::other("invalid arithmetic expansion")),
    }
}

fn resolve_array_index(
    source: &str,
    assignment: bool,
    previous_status: i32,
    substitution_status: &mut Option<i32>,
    invocation: &Invocation,
    context: &mut impl ExpansionContext,
) -> io::Result<i64> {
    let expression = arithmetic_word(source)?.resolve(
        assignment,
        previous_status,
        substitution_status,
        invocation,
        context,
    )?;
    context.arithmetic(&expression.text)
}

fn resolve_arithmetic(
    source: &str,
    previous_status: i32,
    substitution_status: &mut Option<i32>,
    invocation: &Invocation,
    context: &mut impl ExpansionContext,
) -> io::Result<i64> {
    if source.trim().is_empty() {
        return Ok(0);
    }
    let expression = arithmetic_word(source)?.resolve(
        true,
        previous_status,
        substitution_status,
        invocation,
        context,
    )?;
    context.arithmetic(&expression.text)
}

fn arithmetic_command_end(source: &str, start: usize) -> Result<usize, &'static str> {
    let mut quote = None;
    let mut escaped = false;
    let mut depth = 0;
    let mut characters = indexed(source, start).peekable();
    while let Some((position, character)) = characters.next() {
        if escaped {
            escaped = false;
            continue;
        }
        if character == '\\' && quote != Some('\'') {
            escaped = true;
            continue;
        }
        if character == '`' && quote != Some('\'') {
            backquoted_command(&mut characters)?;
            continue;
        }
        if let Some(delimiter) = quote {
            if character == delimiter {
                quote = None;
            }
            continue;
        }
        if matches!(character, '\'' | '"') {
            quote = Some(character);
            continue;
        }
        match character {
            '(' => depth += 1,
            ')' if depth > 0 => depth -= 1,
            ')' if characters.next_if(|(_, next)| *next == ')').is_some() => {
                return Ok(position);
            }
            _ => {}
        }
    }
    Err("expected closing '))' in arithmetic command")
}

fn arithmetic_for_header(source: &str, start: usize) -> Result<(usize, [String; 3]), &'static str> {
    let mut expressions = Vec::with_capacity(3);
    let mut expression_start = start;
    let mut depth = 0;
    let mut quote = None;
    let mut escaped = false;
    let mut characters = indexed(source, start).peekable();
    while let Some((position, character)) = characters.next() {
        if escaped {
            escaped = false;
            continue;
        }
        if character == '\\' && quote != Some('\'') {
            escaped = true;
            continue;
        }
        if character == '`' && quote != Some('\'') {
            backquoted_command(&mut characters)?;
            continue;
        }
        if let Some(delimiter) = quote {
            if character == delimiter {
                quote = None;
            }
            continue;
        }
        if matches!(character, '\'' | '"') {
            quote = Some(character);
            continue;
        }
        match character {
            '(' => depth += 1,
            ')' if depth > 0 => depth -= 1,
            ';' if depth == 0 && expressions.len() < 2 => {
                expressions.push(source[expression_start..position].trim().to_owned());
                expression_start = position + 1;
            }
            ';' if depth == 0 => {
                return Err("arithmetic for loop accepts exactly three expressions");
            }
            ')' if characters.next_if(|(_, next)| *next == ')').is_some() => {
                if expressions.len() != 2 {
                    return Err("arithmetic for loop requires three expressions");
                }
                expressions.push(source[expression_start..position].trim().to_owned());
                return Ok((position, expressions.try_into().unwrap()));
            }
            _ => {}
        }
    }
    Err("expected closing '))' in arithmetic for loop")
}

fn backquoted_command(
    characters: &mut Peekable<impl Iterator<Item = (usize, char)>>,
) -> Result<(usize, String), &'static str> {
    let mut command = String::new();
    while let Some((position, character)) = characters.next() {
        match character {
            '`' => return Ok((position + 1, command)),
            '\\' => match characters.next_if(|(_, next)| matches!(next, '$' | '`' | '\\' | '\n')) {
                Some((_, '\n')) => {}
                Some((_, escaped)) => command.push(escaped),
                None => command.push('\\'),
            },
            _ => command.push(character),
        }
    }
    Err("unterminated backquoted command substitution")
}

fn substitution_end(
    source: &str,
    characters: &mut Peekable<impl Iterator<Item = (usize, char)>>,
    depth: usize,
) -> Result<usize, &'static str> {
    balanced_parenthesis_end(source, characters, depth, false)
}

fn balanced_parenthesis_end(
    source: &str,
    characters: &mut Peekable<impl Iterator<Item = (usize, char)>>,
    depth: usize,
    array_elements: bool,
) -> Result<usize, &'static str> {
    if depth > 32 {
        return Err("command substitution nested too deeply");
    }
    let mut quote = Quote::Unquoted;
    let mut word_start = None;
    let mut command_position = true;
    let mut redirect_target = false;
    let mut cases = CaseLex::default();
    let mut extglob_depth = 0;
    let mut extglob_operator = false;
    while let Some((position, character)) = characters.next() {
        let extglob_open =
            quote == Quote::Unquoted && cases.in_pattern() && extglob_operator && character == '(';
        if quote == Quote::Unquoted
            && matches!(
                character,
                ' ' | '\t' | '\n' | ';' | '|' | '&' | '<' | '>' | '(' | ')'
            )
            && let Some(start) = word_start.take()
        {
            let name = &source[start..position];
            let at_command =
                !array_elements && command_position && !std::mem::take(&mut redirect_target);
            let reserved = cases.keyword(name, at_command);
            cases.word(reserved);
            command_position = at_command
                && matches!(
                    name,
                    "if" | "then" | "else" | "elif" | "while" | "until" | "do"
                );
        }
        match (quote, character) {
            (Quote::Single, '\'') | (Quote::Double, '"') => quote = Quote::Unquoted,
            (Quote::Unquoted, '\'' | '"') => {
                quote = if character == '\'' {
                    Quote::Single
                } else {
                    Quote::Double
                };
                word_start.get_or_insert(position);
            }
            (Quote::Unquoted | Quote::Double, '\\') => {
                let Some(&(_, next)) = characters.peek() else {
                    break;
                };
                if escapes(quote, next) {
                    characters.next();
                    if next == '\n' {
                        continue;
                    }
                }
                word_start.get_or_insert(position);
            }
            (Quote::Unquoted | Quote::Double, '$')
                if characters.next_if(|(_, next)| *next == '(').is_some() =>
            {
                substitution_end(source, characters, depth + 1)?;
                word_start.get_or_insert(position);
            }
            (Quote::Unquoted | Quote::Double, '`') => {
                backquoted_command(characters)?;
                word_start.get_or_insert(position);
            }
            (Quote::Unquoted, '(') if cases.in_pattern() && extglob_open => {
                extglob_depth += 1;
            }
            (Quote::Unquoted, '(') if cases.in_pattern() => {}
            (Quote::Unquoted, '(') => {
                substitution_end(source, characters, depth + 1)?;
                command_position = false;
            }
            (Quote::Unquoted, ')') if cases.in_pattern() && extglob_depth > 0 => {
                extglob_depth -= 1;
            }
            (Quote::Unquoted, ')') if cases.in_pattern() => {
                cases.close_pattern();
                command_position = true;
            }
            (Quote::Unquoted, ')') => return Ok(position),
            (Quote::Unquoted, '#') if word_start.is_none() => {
                while characters.peek().is_some_and(|(_, next)| *next != '\n') {
                    characters.next();
                }
            }
            (Quote::Unquoted, ';') => {
                cases.terminator(characters);
                command_position = true;
            }
            (Quote::Unquoted, '\n' | '|' | '&') => command_position = true,
            (Quote::Unquoted, '<' | '>') => redirect_target = true,
            (Quote::Unquoted, ' ' | '\t') => {}
            _ => {
                word_start.get_or_insert(position);
            }
        }
        extglob_operator = quote == Quote::Unquoted
            && cases.in_pattern()
            && matches!(character, '@' | '?' | '*' | '+' | '!');
    }
    Err("unterminated command substitution")
}

fn escape_parameter_word_operators(source: &str) -> String {
    let mut escaped_source = String::with_capacity(source.len());
    let mut characters = source.chars().peekable();
    let mut quote = Quote::Unquoted;
    let mut command_depth = 0usize;
    let mut escaped = false;
    while let Some(character) = characters.next() {
        escaped_source.push(character);
        if escaped {
            escaped = false;
        } else if character == '\\' && quote != Quote::Single {
            escaped = true;
        } else if character == '\'' && quote != Quote::Double {
            quote = if quote == Quote::Single {
                Quote::Unquoted
            } else {
                Quote::Single
            };
        } else if character == '"' && quote != Quote::Single {
            quote = if quote == Quote::Double {
                Quote::Unquoted
            } else {
                Quote::Double
            };
        } else if quote != Quote::Single
            && character == '$'
            && characters.peek().is_some_and(|next| *next == '(')
        {
            escaped_source.push(characters.next().unwrap());
            command_depth += 1;
        } else if command_depth > 0 && character == '(' {
            command_depth += 1;
        } else if command_depth > 0 && character == ')' {
            command_depth -= 1;
        } else if command_depth == 0
            && quote == Quote::Unquoted
            && matches!(character, ';' | '|' | '&' | '<' | '>')
        {
            escaped_source.insert(escaped_source.len() - character.len_utf8(), '\\');
        }
    }
    escaped_source
}

fn parameter_default(
    parameter: &str,
    aliases: &Aliases,
    extglob_enabled: bool,
) -> Result<Option<ParameterExpansion>, &'static str> {
    let mut nested = 0usize;
    let mut characters = parameter.char_indices().peekable();
    while let Some((position, character)) = characters.next() {
        if character == '$' && characters.peek().is_some_and(|(_, next)| *next == '{') {
            characters.next();
            nested += 1;
            continue;
        }
        if character == '}' && nested > 0 {
            nested -= 1;
            continue;
        }
        if nested != 0 || !matches!(character, ':' | '-' | '+' | '=') {
            continue;
        }
        let (null_is_unset, alternate, assign, operator_end) = match character {
            ':' if parameter[position..].starts_with(":-") => (true, false, false, position + 2),
            ':' if parameter[position..].starts_with(":+") => (true, true, false, position + 2),
            ':' if parameter[position..].starts_with(":=") => (true, false, true, position + 2),
            '-' => (false, false, false, position + 1),
            '+' => (false, true, false, position + 1),
            '=' => (false, false, true, position + 1),
            _ => continue,
        };
        let name = &parameter[..position];
        if !is_scalar_parameter(name) || (assign && !valid_variable_name(name)) {
            continue;
        }
        let mut source = escape_parameter_word_operators(&parameter[operator_end..]);
        let tokens = tokenize(&mut source, aliases, false, extglob_enabled)?;
        let mut word = Word::default();
        let mut has_word = false;
        for token in tokens {
            match token {
                Token::Word(next) => {
                    if has_word {
                        let position = word.text.len();
                        word.append_word(&Word::literal(" "));
                        word.field_split_candidates.push(position);
                    }
                    word.append_word(&next);
                    has_word = true;
                }
                Token::LineBreak(_) if has_word => {
                    let position = word.text.len();
                    word.append_word(&Word::literal("\n"));
                    word.field_split_candidates.push(position);
                }
                Token::LineBreak(_) => {}
                _ => return Err("bad substitution"),
            }
        }
        return Ok(Some(ParameterExpansion {
            name: name.to_owned(),
            null_is_unset,
            alternate,
            assign,
            word,
        }));
    }
    Ok(None)
}

fn parameter_substring(parameter: &str) -> Result<Option<ParameterSubstring>, &'static str> {
    let Some((name, expression)) = parameter.split_once(':') else {
        return Ok(None);
    };
    let array_list =
        array_parameter(name).is_some_and(|(_, selector)| matches!(selector, "@" | "*"));
    if !(is_scalar_parameter(name) || matches!(name, "@" | "*") || array_list)
        || expression.starts_with(['-', '+', '=', '?'])
    {
        return Ok(None);
    }
    let mut characters = expression.char_indices().peekable();
    let mut quote = Quote::Unquoted;
    let mut nested = 0usize;
    let mut parentheses = 0usize;
    let mut conditionals = 0usize;
    let mut length = None;
    let mut offset = expression;
    while let Some((position, character)) = characters.next() {
        match (quote, character) {
            (Quote::Single, '\'') | (Quote::Double, '"') => quote = Quote::Unquoted,
            (Quote::Unquoted, '\'') => quote = Quote::Single,
            (Quote::Unquoted, '"') => quote = Quote::Double,
            (Quote::Unquoted | Quote::Double, '\\') => {
                characters.next_if(|(_, next)| escapes(quote, *next));
            }
            (Quote::Unquoted | Quote::Double, '`') => {
                backquoted_command(&mut characters)?;
            }
            (Quote::Unquoted | Quote::Double, '$') => {
                if characters.next_if(|(_, next)| *next == '(').is_some() {
                    substitution_end(expression, &mut characters, 1)?;
                } else if characters.next_if(|(_, next)| *next == '{').is_some() {
                    nested += 1;
                }
            }
            (Quote::Unquoted | Quote::Double, '}') if nested > 0 => nested -= 1,
            _ if nested > 0 => {}
            (Quote::Unquoted, '(') => parentheses += 1,
            (Quote::Unquoted, ')') if parentheses > 0 => parentheses -= 1,
            (Quote::Unquoted, '?') if parentheses == 0 => conditionals += 1,
            (Quote::Unquoted, ':') if parentheses == 0 && conditionals == 0 => {
                offset = &expression[..position];
                length = Some(expression[position + 1..].to_owned());
                break;
            }
            (Quote::Unquoted, ':') if parentheses == 0 => conditionals -= 1,
            _ => {}
        }
    }
    Ok(Some(ParameterSubstring {
        name: name.to_owned(),
        offset: offset.to_owned(),
        length,
        join_with_space: false,
    }))
}

fn parameter_pattern_removal(
    parameter: &str,
    aliases: &Aliases,
    extglob_enabled: bool,
) -> Result<Option<PatternRemoval>, &'static str> {
    for (position, operator) in parameter.char_indices() {
        if !matches!(operator, '#' | '%') {
            continue;
        }
        let name = &parameter[..position];
        if !is_pattern_parameter(name) {
            continue;
        }
        let rest = &parameter[position + operator.len_utf8()..];
        let longest = rest.starts_with(operator);
        let pattern_source = &rest[usize::from(longest)..];
        let pattern = parameter_word(pattern_source, aliases, extglob_enabled)?;
        return Ok(Some(PatternRemoval {
            name: name.to_owned(),
            prefix: operator == '#',
            longest,
            pattern,
        }));
    }
    Ok(None)
}

fn parameter_pattern_replacement(
    parameter: &str,
    aliases: &Aliases,
    extglob_enabled: bool,
) -> Result<Option<PatternReplacement>, &'static str> {
    let Some((slash, _)) = parameter
        .match_indices('/')
        .find(|(position, _)| is_pattern_parameter(&parameter[..*position]))
    else {
        return Ok(None);
    };
    let name = &parameter[..slash];
    let mut expression = &parameter[slash + 1..];
    let all = expression.starts_with('/');
    if all {
        expression = &expression[1..];
    }
    let prefix = expression.starts_with('#');
    let suffix = expression.starts_with('%');
    if prefix || suffix {
        expression = &expression[1..];
    }
    let (pattern_source, replacement_source) =
        split_parameter_replacement(expression).unwrap_or((expression, ""));
    let pattern = parameter_word(pattern_source, aliases, extglob_enabled)?;
    let replacement = parameter_word(replacement_source, aliases, extglob_enabled)?;
    Ok(Some(PatternReplacement {
        name: name.to_owned(),
        all,
        prefix,
        suffix,
        pattern,
        replacement,
    }))
}

fn is_pattern_parameter(name: &str) -> bool {
    is_scalar_parameter(name) || matches!(name, "@" | "*") || array_parameter(name).is_some()
}

fn pattern_list_at(name: &str) -> bool {
    name == "@" || array_parameter(name).is_some_and(|(_, selector)| selector == "@")
}

fn pattern_input(
    name: &str,
    assignment: bool,
    status: i32,
    substitution_status: &mut Option<i32>,
    invocation: &Invocation,
    context: &mut impl ExpansionContext,
) -> io::Result<Option<PatternInput>> {
    if matches!(name, "@" | "*") {
        return Ok(Some(PatternInput::Elements(
            invocation.arguments.clone(),
            name == "*",
        )));
    }
    let value = if let Some((array, selector)) = array_parameter(name) {
        if matches!(selector, "@" | "*") {
            let values = context.array_values(array).unwrap_or_default();
            return Ok(Some(PatternInput::Elements(values, selector == "*")));
        }
        let index = resolve_array_index(
            selector,
            assignment,
            status,
            substitution_status,
            invocation,
            context,
        )?;
        context.array_element(array, index)
    } else {
        scalar_parameter_value(name, status, invocation, context)
    };
    if value.is_none() && context.nounset() {
        return Err(UnboundParameter::error(unbound_parameter_name(name)));
    }
    Ok(value.map(PatternInput::Scalar))
}

fn parameter_ifs(context: &impl ExpansionContext) -> String {
    context
        .variable("IFS")
        .and_then(|value| value.into_string().ok())
        .unwrap_or_else(|| " \t\n".to_owned())
}

fn split_parameter_replacement(source: &str) -> Option<(&str, &str)> {
    let mut quote = Quote::Unquoted;
    let mut escaped = false;
    let mut parameter_depth = 0usize;
    let mut command_depth = 0usize;
    for (position, character) in source.char_indices() {
        if escaped {
            escaped = false;
        } else if character == '\\' && quote != Quote::Single {
            escaped = true;
        } else if character == '\'' && quote != Quote::Double {
            quote = if quote == Quote::Single {
                Quote::Unquoted
            } else {
                Quote::Single
            };
        } else if character == '"' && quote != Quote::Single {
            quote = if quote == Quote::Double {
                Quote::Unquoted
            } else {
                Quote::Double
            };
        } else if quote != Quote::Single && character == '$' {
            let next = source[position + character.len_utf8()..].chars().next();
            match next {
                Some('{') => parameter_depth += 1,
                Some('(') => command_depth += 1,
                _ => {}
            }
        } else if parameter_depth > 0 && character == '}' {
            parameter_depth -= 1;
        } else if command_depth > 0 && character == '(' && !source[..position].ends_with('$') {
            command_depth += 1;
        } else if command_depth > 0 && character == ')' {
            command_depth -= 1;
        } else if character == '/'
            && quote == Quote::Unquoted
            && parameter_depth == 0
            && command_depth == 0
        {
            return Some((&source[..position], &source[position + 1..]));
        }
    }
    None
}

fn parameter_word(
    source: &str,
    aliases: &Aliases,
    extglob_enabled: bool,
) -> Result<Word, &'static str> {
    let mut source = escape_parameter_word_operators(source);
    let tokens = tokenize(&mut source, aliases, false, extglob_enabled)?;
    let mut word = Word::default();
    let mut has_word = false;
    for token in tokens {
        match token {
            Token::Word(next) => {
                if has_word {
                    word.append_word(&Word::literal(" "));
                }
                word.append_word(&next);
                has_word = true;
            }
            Token::LineBreak(_) => {
                word.append_word(&Word::literal("\n"));
                has_word = true;
            }
            _ => return Err("bad substitution"),
        }
    }
    Ok(word)
}

fn remove_parameter_pattern(
    value: &str,
    pattern: &Word,
    prefix: bool,
    longest: bool,
    locale: PatternLocale,
    context: &impl ExpansionContext,
) -> String {
    let boundaries = if locale == PatternLocale::C {
        (0..=value.len()).collect::<Vec<_>>()
    } else {
        let mut boundaries = value
            .char_indices()
            .map(|(position, _)| position)
            .collect::<Vec<_>>();
        boundaries.push(value.len());
        boundaries
    };
    let bytes = value.as_bytes();
    if prefix {
        let positions = if longest {
            boundaries.iter().rev().copied().collect::<Vec<_>>()
        } else {
            boundaries
        };
        for end in positions {
            if context.pattern_matches(pattern, &bytes[..end])
                && let Ok(result) = String::from_utf8(bytes[end..].to_vec())
            {
                return result;
            }
        }
    } else {
        let positions = if longest {
            boundaries
        } else {
            boundaries.iter().rev().copied().collect::<Vec<_>>()
        };
        for start in positions {
            if context.pattern_matches(pattern, &bytes[start..])
                && let Ok(result) = String::from_utf8(bytes[..start].to_vec())
            {
                return result;
            }
        }
    }
    value.to_owned()
}

fn replace_parameter_pattern(
    value: &str,
    pattern: &Word,
    replacement: &str,
    mode: PatternReplacementMode,
    locale: PatternLocale,
    context: &impl ExpansionContext,
) -> Option<String> {
    let mut output = String::with_capacity(value.len() + replacement.len());
    let mut search_from = 0usize;
    loop {
        let Some((start, end)) =
            find_parameter_pattern(value, pattern, search_from, mode, locale, context)
        else {
            output.push_str(&value[search_from..]);
            break;
        };
        output.push_str(&value[search_from..start]);
        output.push_str(replacement);
        if !mode.all {
            output.push_str(&value[end..]);
            break;
        }
        search_from = end;
        if start == end {
            let next = value[end..].chars().next()?;
            output.push(next);
            search_from += next.len_utf8();
        }
        if search_from >= value.len() {
            break;
        }
    }
    Some(output)
}

fn find_parameter_pattern(
    value: &str,
    pattern: &Word,
    search_from: usize,
    mode: PatternReplacementMode,
    locale: PatternLocale,
    context: &impl ExpansionContext,
) -> Option<(usize, usize)> {
    let boundaries = if locale == PatternLocale::C {
        (0..=value.len()).collect::<Vec<_>>()
    } else {
        let mut boundaries = value
            .char_indices()
            .map(|(position, _)| position)
            .collect::<Vec<_>>();
        boundaries.push(value.len());
        boundaries
    };
    let bytes = value.as_bytes();
    let starts = if mode.prefix {
        vec![0]
    } else {
        boundaries
            .iter()
            .copied()
            .filter(|position| *position >= search_from)
            .collect()
    };
    for start in starts {
        let ends = if mode.suffix {
            vec![value.len()]
        } else {
            boundaries
                .iter()
                .copied()
                .filter(|position| *position >= start)
                .rev()
                .collect()
        };
        for end in ends {
            if context.pattern_matches(pattern, &bytes[start..end]) {
                return Some((start, end));
            }
        }
        if mode.prefix {
            break;
        }
    }
    None
}

fn is_positional_parameter(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_digit())
}

pub(crate) fn array_parameter(parameter: &str) -> Option<(&str, &str)> {
    let open = parameter.find('[')?;
    let name = &parameter[..open];
    let end = array_subscript_end(parameter, open)?;
    (valid_variable_name(name) && end == parameter.len())
        .then_some((name, &parameter[open + 1..end - 1]))
}

pub(crate) fn indexed_assignment(value: &str) -> Option<(&str, &str, &str)> {
    let open = value.find('[')?;
    let name = &value[..open];
    if !valid_variable_name(name) {
        return None;
    }
    let (index, element) = array_element_assignment(&value[open..])?;
    Some((name, index, element))
}

pub(crate) fn array_element_assignment(value: &str) -> Option<(&str, &str)> {
    if !value.starts_with('[') {
        return None;
    }
    let end = indexed_assignment_subscript_end(value, 0)?;
    Some((&value[1..end - 2], &value[end..]))
}

fn indexed_assignment_subscript_end(source: &str, start: usize) -> Option<usize> {
    let end = array_subscript_end(source, start)?;
    source[end..].starts_with('=').then_some(end + 1)
}

fn array_subscript_end(source: &str, start: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut quote = None;
    let mut escaped = false;
    for (offset, character) in source[start..].char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if character == '\\' && quote != Some('\'') {
            escaped = true;
            continue;
        }
        if let Some(delimiter) = quote {
            if character == delimiter {
                quote = None;
            }
            continue;
        }
        if matches!(character, '\'' | '"') {
            quote = Some(character);
            continue;
        }
        match character {
            '[' => depth += 1,
            ']' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(start + offset + character.len_utf8());
                }
            }
            _ => {}
        }
    }
    None
}

fn unbound_parameter_name(name: &str) -> String {
    if is_positional_parameter(name) {
        format!("${name}")
    } else {
        name.to_owned()
    }
}

fn is_scalar_parameter(name: &str) -> bool {
    valid_variable_name(name)
        || is_positional_parameter(name)
        || matches!(name, "?" | "#" | "-" | "$")
}

fn parameter_text<'value>(
    name: &str,
    value: &'value OsStr,
    context: &mut impl ExpansionContext,
) -> io::Result<&'value str> {
    value
        .to_str()
        .ok_or_else(|| context.fail_expansion(format!("parameter {name} is not valid Unicode")))
}

fn parameter_unit_length(value: &str, locale: PatternLocale) -> usize {
    if locale == PatternLocale::C {
        value.len()
    } else {
        value.chars().count()
    }
}

fn parameter_byte_offset(value: &str, offset: usize, locale: PatternLocale) -> usize {
    if locale == PatternLocale::C {
        offset
    } else {
        value
            .char_indices()
            .nth(offset)
            .map_or(value.len(), |(index, _)| index)
    }
}

fn scalar_parameter_value(
    name: &str,
    status: i32,
    invocation: &Invocation,
    context: &impl ExpansionContext,
) -> Option<OsString> {
    match name {
        "?" => Some(status.to_string().into()),
        "$" => Some(context.shell_pid().to_string().into()),
        "#" => Some(invocation.arguments.len().to_string().into()),
        "-" => Some("hB".into()),
        _ if is_positional_parameter(name) => invocation
            .positional(name.parse().unwrap_or(usize::MAX))
            .map(OsStr::to_os_string),
        _ => context.variable(name),
    }
}

pub(crate) fn valid_variable_name(name: &str) -> bool {
    let mut characters = name.chars();
    characters
        .next()
        .is_some_and(|character| character == '_' || character.is_ascii_alphabetic())
        && characters.all(|character| character == '_' || character.is_ascii_alphanumeric())
}

fn trailing_extglob_operator(word: &Word) -> bool {
    let Some((position, character)) = word.text.char_indices().next_back() else {
        return false;
    };
    matches!(character, '@' | '?' | '*' | '+' | '!')
        && word.pattern_literals.binary_search(&position).is_err()
}

fn record_variable(word: &mut Word, name: String, quote: Quote) {
    let marker = format!("${name}");
    record_expansion(word, &marker, ExpansionKind::Variable(name), quote);
}

fn record_expansion(word: &mut Word, marker: &str, kind: ExpansionKind, quote: Quote) {
    let start = word.text.len();
    word.text.push_str(marker);
    let end = word.text.len();
    let expand_globs = quote == Quote::Unquoted;
    word.expansions.push(Expansion {
        start,
        end,
        kind,
        expand_globs,
        split_fields: expand_globs,
    });
    word.drop_if_empty |= expand_globs;
    word.preserve_empty |= quote == Quote::Double;
}

fn record_positional_at(word: &mut Word, quote: Quote) {
    record_list_expansion(word, "$@", ExpansionKind::PositionalAt, quote, true);
}

fn record_list_expansion(
    word: &mut Word,
    marker: &str,
    kind: ExpansionKind,
    quote: Quote,
    at: bool,
) {
    record_expansion(word, marker, kind, quote);
    if at {
        word.drop_if_empty = true;
        if quote == Quote::Double {
            word.preserve_empty = false;
        }
    }
}

fn positional_values(
    invocation: &Invocation,
    range: Range<usize>,
) -> impl Iterator<Item = (usize, &OsStr)> {
    range.filter_map(|index| invocation.positional(index).map(|value| (index, value)))
}

fn append_positional_at<'value>(
    word: &mut Word,
    values: impl Iterator<Item = (usize, &'value OsStr)>,
    expand_globs: bool,
    split_fields: bool,
    ifs: &str,
) -> io::Result<()> {
    let mut values = values.peekable();
    if values.peek().is_some() && !split_fields {
        word.preserve_empty = true;
    }
    while let Some((index, argument)) = values.next() {
        let Some(value) = argument.to_str() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("positional parameter {index} is not valid Unicode"),
            ));
        };
        append_positional_value(word, value, expand_globs, split_fields, ifs);
        if values.peek().is_some() {
            let preserve_empty = !split_fields || (value.is_empty() && has_nonwhitespace_ifs(ifs));
            word.field_boundaries
                .push((word.text.len(), preserve_empty));
        } else if split_fields && value.is_empty() && has_nonwhitespace_ifs(ifs) {
            word.preserve_empty = true;
        }
    }
    Ok(())
}

fn has_nonwhitespace_ifs(ifs: &str) -> bool {
    ifs.chars()
        .any(|character| !matches!(character, ' ' | '\t' | '\n'))
}

fn append_positional_star<'value>(
    word: &mut Word,
    values: impl Iterator<Item = (usize, &'value OsStr)>,
    separator: &str,
    expand_globs: bool,
    split_fields: bool,
    ifs: &str,
) -> io::Result<()> {
    if split_fields && separator.is_empty() {
        return append_positional_at(word, values, expand_globs, split_fields, ifs);
    }
    for (index, (position, argument)) in values.enumerate() {
        let Some(value) = argument.to_str() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("positional parameter {position} is not valid Unicode"),
            ));
        };
        if index > 0 {
            append_positional_value(word, separator, expand_globs, split_fields, ifs);
        }
        append_positional_value(word, value, expand_globs, split_fields, ifs);
    }
    Ok(())
}

fn append_positional_value(
    word: &mut Word,
    value: &str,
    expand_globs: bool,
    split_fields: bool,
    ifs: &str,
) {
    if !split_fields {
        append_expansion(word, value, expand_globs, false);
        return;
    }
    for character in value.chars() {
        if ifs.contains(character) {
            if matches!(character, ' ' | '\t' | '\n') {
                word.split_positions.push(word.text.len());
                word.text.push(character);
            } else {
                word.field_boundaries.push((word.text.len(), true));
            }
        } else {
            append_expansion(word, &character.to_string(), expand_globs, false);
        }
    }
}

fn append_home(word: &mut Word) {
    let start = word.text.len();
    word.text.push('~');
    word.expansions.push(Expansion {
        start,
        end: word.text.len(),
        kind: ExpansionKind::Home,
        expand_globs: false,
        split_fields: false,
    });
}

fn append_expansion(word: &mut Word, value: &str, expand_globs: bool, split_fields: bool) {
    for character in value.chars() {
        if split_fields && matches!(character, ' ' | '\t' | '\n') {
            word.split_positions.push(word.text.len());
        }
        if expand_globs && character == '\\' {
            word.pattern_escapes.push(word.text.len());
        }
        word.push_pattern_character(character, !expand_globs);
    }
}

pub(crate) fn home_directory() -> Option<OsString> {
    env::var_os("HOME").or_else(|| {
        if cfg!(windows) {
            env::var_os("USERPROFILE")
        } else {
            None
        }
    })
}
