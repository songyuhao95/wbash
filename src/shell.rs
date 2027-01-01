use std::env;
use std::ffi::{OsStr, OsString};
use std::io;
use std::iter::Peekable;
use std::ops::Range;

use crate::aliases::Aliases;
use crate::glob::PatternLocale;
use crate::shell_state::{DEFAULT_IFS, Invocation};
use crate::shell_text;
use crate::shell_text::FieldSeparators;

thread_local! {
    static PARSER_POSIX: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static PARSER_EXTQUOTE: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

pub(crate) fn set_parser_options(posix: bool, extquote: bool) {
    PARSER_POSIX.with(|mode| mode.set(posix));
    PARSER_EXTQUOTE.with(|mode| mode.set(extquote));
}

fn parser_posix() -> bool {
    PARSER_POSIX.with(std::cell::Cell::get)
}

fn parser_extquote() -> bool {
    PARSER_EXTQUOTE.with(std::cell::Cell::get)
}

#[derive(Clone, Default)]
pub struct Word {
    pub text: String,
    pub wildcards: Vec<usize>,
    pub pattern_literals: Vec<usize>,
    pub pattern_escapes: Vec<usize>,
    split_positions: Vec<usize>,
    field_split_candidates: Vec<usize>,
    field_boundaries: Vec<(usize, bool)>,
    quoted_empty_positions: Vec<usize>,
    quoted_expansion_in_region: bool,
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
    empty_field: EmptyField,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EmptyField {
    Drop,
    Preserve,
    Unchanged,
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
    CaseModification(Box<CaseModification>),
    Substring(Box<ParameterSubstring>),
    Positional(usize),
    PositionalAt,
    PositionalStar,
    JoinedPositionalStar,
    JoinedPositionalAt,
    QuoteTransform {
        name: String,
        selector: String,
    },
    VariableNames {
        prefix: String,
        joined: bool,
    },
    ParameterCount,
    ParameterLength(String),
    Status,
    ShellPid,
    LastBackgroundPid,
    DirectoryStack {
        from_end: bool,
        index: usize,
        marker: String,
    },
    Home {
        after_equals: bool,
    },
    Command(String),
    ProcessSubstitution {
        source: String,
        input: bool,
    },
    Arithmetic(String),
    BadSubstitution(String),
    AnsiUnicode(u32),
}

#[derive(Clone)]
struct ParameterExpansion {
    name: String,
    indirect: bool,
    null_is_unset: bool,
    alternate: bool,
    assign: bool,
    required: bool,
    word: Word,
}

#[derive(Clone)]
struct PatternRemoval {
    name: String,
    prefix: bool,
    longest: bool,
    pattern: Word,
    indirect: bool,
}

#[derive(Clone)]
struct PatternReplacement {
    name: String,
    all: bool,
    prefix: bool,
    suffix: bool,
    pattern: Word,
    replacement: Word,
    indirect: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CaseMode {
    Upper,
    Lower,
    Toggle,
}

#[derive(Clone)]
struct CaseModification {
    name: String,
    mode: CaseMode,
    all: bool,
    pattern: Word,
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
    fn nameref_target(&self, _name: &str) -> Option<String> {
        None
    }
    fn array_entries(&self, name: &str) -> Option<Vec<(usize, OsString)>>;
    fn array_has_value(&self, name: &str) -> bool;
    fn array_values(&self, name: &str) -> Option<Vec<OsString>>;
    fn array_keys(&self, name: &str) -> Vec<OsString>;
    fn variable_names(&self, _prefix: &str) -> Vec<String> {
        Vec::new()
    }
    fn array_element(&self, name: &str, index: i64) -> Option<OsString>;
    fn is_associative_array(&self, name: &str) -> bool;
    fn attribute_transform(&self, _name: &str) -> Option<String> {
        None
    }
    fn declaration_transform(&self, _name: &str) -> Option<String> {
        None
    }
    fn associative_array_element(&self, name: &str, key: &str) -> Option<OsString>;
    fn nounset(&self) -> bool;
    fn assign(&mut self, name: &str, value: &str) -> io::Result<()>;
    fn substitute(&mut self, source: &str, status: i32) -> io::Result<(String, i32)>;
    fn process_substitution(&mut self, source: &str, input: bool) -> io::Result<OsString>;
    fn arithmetic(&mut self, expression: &str) -> io::Result<i64>;
    fn fail_expansion(&mut self, message: String) -> io::Error;
    fn posix(&self) -> bool;
    fn pattern_locale(&self) -> PatternLocale;
    fn pattern_case_insensitive(&self) -> bool {
        false
    }
    fn pattern_matches(&self, pattern: &Word, text: &[u8]) -> bool;
    fn pattern_matcher(&self, pattern: &Word) -> crate::glob::PatternMatcher;
    fn shell_pid(&self) -> u32;
    fn last_background_pid(&self) -> Option<u32>;
}

#[derive(Debug)]
pub(crate) enum UnboundParameter {
    Value(String),
    ArrayLength(String),
}

impl UnboundParameter {
    pub(crate) fn error(name: impl Into<String>) -> io::Error {
        io::Error::other(Self::Value(name.into()))
    }

    fn array_length(name: &str) -> io::Error {
        io::Error::other(Self::ArrayLength(name.to_owned()))
    }

    pub(crate) fn is(error: &io::Error) -> bool {
        error.get_ref().is_some_and(|source| source.is::<Self>())
    }

    pub(crate) fn is_array_length(error: &io::Error) -> bool {
        matches!(
            error.get_ref().and_then(|source| source.downcast_ref()),
            Some(Self::ArrayLength(_))
        )
    }
}

impl std::fmt::Display for UnboundParameter {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (Self::Value(name) | Self::ArrayLength(name)) = self;
        write!(formatter, "{name}: unbound variable")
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
    pub(crate) fn redirection_text(&self) -> String {
        let mut text = String::new();
        let mut cursor = 0;
        for expansion in &self.expansions {
            text.push_str(&self.text[cursor..expansion.start]);
            match &expansion.kind {
                ExpansionKind::Command(source) => {
                    text.push_str("$(");
                    text.push_str(source);
                    text.push(')');
                }
                ExpansionKind::Arithmetic(expression)
                    if &self.text[expansion.start..expansion.end] == "$()" =>
                {
                    text.push_str("$(");
                    text.push_str(expression);
                    text.push(')');
                }
                _ => text.push_str(&self.text[expansion.start..expansion.end]),
            }
            cursor = expansion.end;
        }
        text.push_str(&self.text[cursor..]);
        text
    }

    pub fn split(self) -> Vec<Self> {
        let word = self;
        if word.text.is_empty()
            && word.drop_if_empty
            && !word.preserve_empty
            && word.field_boundaries.is_empty()
            && word.quoted_empty_positions.is_empty()
        {
            return Vec::new();
        }
        let mut fields = Vec::new();
        let mut start = 0;
        for (boundary, preserve_empty) in &word.field_boundaries {
            let mut part = word.slice(start, *boundary);
            part.drop_if_empty = word.drop_if_empty;
            part.preserve_empty = *preserve_empty;
            let previous_count = fields.len();
            fields.extend(part.split_fields());
            if *preserve_empty && fields.len() == previous_count {
                let mut empty = word.slice(*boundary, *boundary);
                empty.preserve_empty = true;
                fields.push(empty);
            }
            start = *boundary;
        }
        let mut part = word.slice(start, word.text.len());
        part.drop_if_empty = word.drop_if_empty;
        // A field boundary marking a separator at the very end of the value
        // terminates the last field without creating a trailing empty one.
        part.preserve_empty = word.preserve_empty;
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
        // The name and `=` must be unquoted and unescaped.  A word such as
        // `abc\=def` is a command name that merely resolves to text containing
        // an equals sign, not an assignment prefix.
        if let Some(equals) = self.text.find('=')
            && self
                .pattern_literals
                .first()
                .is_some_and(|&position| position <= equals)
        {
            return false;
        }
        scalar_assignment(&self.text).is_some() || indexed_assignment(&self.text).is_some()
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

    fn without_field_splitting_preserving_patterns(mut self) -> Self {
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
        self.split_positions.clear();
        self.field_split_candidates.clear();
        self
    }

    pub(crate) fn without_splitting_or_globbing(mut self) -> Self {
        self.disable_splitting_and_globbing();
        self.field_boundaries.clear();
        self.preserve_empty = true;
        self
    }

    /// Like [`Self::without_splitting_or_globbing`], but keeps the field
    /// boundaries produced by a quoted `"$@"` in the substituted word: inside
    /// double quotes such an expansion still contributes one argument per
    /// positional parameter, and `"${x:-$@}"` inherits that split even though
    /// the substituted text itself is not split any further.
    pub(crate) fn without_splitting_or_globbing_keeping_boundaries(mut self) -> Self {
        self.disable_splitting_and_globbing();
        self.preserve_empty = true;
        self
    }

    fn join_positional_stars_when_ifs_empty(mut self, ifs: &FieldSeparators) -> Self {
        if ifs.is_empty() {
            for expansion in &mut self.expansions {
                if matches!(expansion.kind, ExpansionKind::PositionalStar) {
                    expansion.kind = ExpansionKind::JoinedPositionalStar;
                }
            }
        }
        self
    }

    fn disable_splitting_and_globbing(&mut self) {
        for expansion in &mut self.expansions {
            expansion.split_fields = false;
            expansion.expand_globs = false;
        }
        self.pattern_literals.append(&mut self.wildcards);
        self.pattern_literals.sort_unstable();
        self.split_positions.clear();
        self.field_split_candidates.clear();
    }

    pub(crate) fn join_conditional_fields(mut self) -> Self {
        let boundaries = std::mem::take(&mut self.field_boundaries)
            .into_iter()
            .map(|(position, _)| position)
            .collect::<Vec<_>>();
        if !boundaries.is_empty() {
            let source = std::mem::take(&mut self.text);
            let mut joined = String::with_capacity(source.len() + boundaries.len());
            let mut boundary = 0;
            for (position, character) in source.char_indices() {
                while boundaries.get(boundary) == Some(&position) {
                    joined.push(' ');
                    boundary += 1;
                }
                joined.push(character);
            }
            while boundaries.get(boundary) == Some(&source.len()) {
                joined.push(' ');
                boundary += 1;
            }
            self.text = joined;
            let remap = |position: usize| {
                position + boundaries.partition_point(|boundary| *boundary <= position)
            };
            for position in self.wildcards.iter_mut().chain(&mut self.pattern_literals) {
                *position = remap(*position);
            }
            for expansion in &mut self.expansions {
                expansion.start = remap(expansion.start);
                expansion.end = remap(expansion.end);
            }
        }
        self.split_positions.clear();
        self.field_split_candidates.clear();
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
                    ExpansionKind::CaseModification(modification) => {
                        array_parameter(&modification.name).is_some()
                            || modification.pattern.needs_expansion_worker()
                    }
                    _ => false,
                }
            })
    }

    fn slice(&self, start: usize, end: usize) -> Self {
        let expansions: Vec<_> = self
            .expansions
            .iter()
            .filter(|expansion| expansion.start >= start && expansion.end <= end)
            .map(|expansion| Expansion {
                start: expansion.start - start,
                end: expansion.end - start,
                ..expansion.clone()
            })
            .collect();
        let drop_if_empty = expansions
            .iter()
            .any(|expansion| expansion.empty_field == EmptyField::Drop);
        let preserve_empty = expansions
            .iter()
            .any(|expansion| expansion.empty_field == EmptyField::Preserve);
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
            quoted_empty_positions: self
                .quoted_empty_positions
                .iter()
                .filter(|position| (start..=end).contains(position))
                .map(|position| position - start)
                .collect(),
            quoted_expansion_in_region: self.quoted_expansion_in_region,
            expansions,
            drop_if_empty,
            preserve_empty,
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
        self.quoted_empty_positions.extend(
            word.quoted_empty_positions
                .iter()
                .map(|position| position + offset),
        );
        self.expansions
            .extend(word.expansions.iter().map(|expansion| Expansion {
                start: expansion.start + offset,
                end: expansion.end + offset,
                ..expansion.clone()
            }));
        self.drop_if_empty |= word.drop_if_empty;
        self.preserve_empty |= word.preserve_empty || !word.quoted_empty_positions.is_empty();
    }

    fn expand_brace_sequences(self) -> Vec<Self> {
        let Some((open, close, alternatives)) = brace_expansion(&self) else {
            return vec![self];
        };
        self.expand_brace_alternatives(open, close, alternatives)
    }

    pub(crate) fn expand_array_initializer(mut self) -> Vec<(Self, bool)> {
        let explicit_subscript = (self.wildcards.first() == Some(&0))
            .then(|| array_element_assignment(&self.text))
            .flatten()
            .map(|(subscript, _, _)| subscript.len() + 1);
        let Some((open, close, alternatives)) = brace_expansion(&self) else {
            return vec![(self, explicit_subscript.is_some())];
        };
        if let Some(end) = explicit_subscript {
            self.wildcards.remove(0);
            self.pattern_literals.extend([0, end]);
            self.pattern_literals.sort_unstable();
        }
        self.expand_brace_alternatives(open, close, alternatives)
            .into_iter()
            .filter(|word| !word.text.is_empty() || word.preserve_empty)
            .map(|word| (word, false))
            .collect()
    }

    pub(crate) fn associative_initializer_element(&self) -> Option<(&str, Self, bool)> {
        if self.wildcards.first() != Some(&0) {
            return None;
        }
        let (key, value, append) = array_element_assignment(&self.text)?;
        Some((
            key,
            self.slice(self.text.len() - value.len(), self.text.len()),
            append,
        ))
    }

    fn expand_brace_alternatives(
        self,
        open: usize,
        close: usize,
        alternatives: Vec<Self>,
    ) -> Vec<Self> {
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
            preserve_empty: self.preserve_empty || !self.quoted_empty_positions.is_empty(),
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
                ExpansionKind::CaseModification(modification) => {
                    array_parameter(&modification.name).map(|(_, index)| index)
                }
                ExpansionKind::Substring(substring) => {
                    array_parameter(&substring.name).map(|(_, index)| index)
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
            let mut split_ifs = None;
            let variable_expansion = matches!(
                &expansion.kind,
                ExpansionKind::Variable(_)
                    | ExpansionKind::Indirect(_)
                    | ExpansionKind::ArrayElement(_, _)
                    | ExpansionKind::ArrayElementLength(_, _)
                    | ExpansionKind::ArrayLength(_)
                    | ExpansionKind::QuoteTransform { .. }
                    | ExpansionKind::DefaultValue { .. }
                    | ExpansionKind::PatternRemoval { .. }
                    | ExpansionKind::PatternReplacement { .. }
                    | ExpansionKind::CaseModification(_)
                    | ExpansionKind::ParameterLength(_)
                    | ExpansionKind::Substring(_)
                    | ExpansionKind::Positional(_)
                    | ExpansionKind::Status
                    | ExpansionKind::LastBackgroundPid
                    | ExpansionKind::Command(_)
                    | ExpansionKind::Arithmetic(_)
                    | ExpansionKind::DirectoryStack { .. }
            );
            let value = match &expansion.kind {
                ExpansionKind::Variable(name) => {
                    let value = if let Some(target) = context.nameref_target(name) {
                        if target == *name && expansion.expand_globs {
                            let _ = context.variable(name);
                            None
                        } else if let Some((array_name, index)) = array_parameter(&target)
                            && !matches!(index, "@" | "*")
                        {
                            resolve_array_element(
                                array_name,
                                index,
                                assignment,
                                status,
                                substitution_status,
                                invocation,
                                context,
                            )?
                            .1
                        } else {
                            scalar_parameter_value(name, status, invocation, context)
                        }
                    } else {
                        scalar_parameter_value(name, status, invocation, context)
                    };
                    match value {
                        Some(value) => Some(value),
                        None if context.nounset() => return Err(UnboundParameter::error(name)),
                        None => None,
                    }
                }
                ExpansionKind::Indirect(name) => {
                    if let Some((base, _)) = array_parameter(name)
                        && let Some(target) = context.nameref_target(base)
                        && array_parameter(&target).is_none()
                    {
                        cursor = expansion.end;
                        continue;
                    }
                    let nameref = context.nameref_target(name);
                    let target = match &nameref {
                        Some(target) => target.clone(),
                        None => {
                            let Some(target) =
                                scalar_parameter_value(name, status, invocation, context)
                            else {
                                if context.nounset() {
                                    return Err(UnboundParameter::error(name));
                                }
                                cursor = expansion.end;
                                continue;
                            };
                            parameter_text(name, &target, context)?.to_owned()
                        }
                    };
                    if !is_scalar_parameter(&target)
                        && !valid_variable_name(&target)
                        && array_parameter(&target).is_none()
                    {
                        return Err(context.fail_expansion(format!("{target}: bad substitution")));
                    }
                    if matches!(target.as_str(), "@" | "*") {
                        let ifs = parameter_ifs(context);
                        let values =
                            positional_values(invocation, 1..invocation.arguments.len() + 1);
                        if target == "@" {
                            append_positional_at(
                                &mut resolved,
                                values,
                                expansion.expand_globs,
                                expansion.split_fields,
                                &ifs,
                            )?;
                        } else {
                            append_positional_star(
                                &mut resolved,
                                values,
                                ifs.first().as_ref(),
                                expansion.expand_globs,
                                expansion.split_fields,
                                &ifs,
                            )?;
                        }
                        cursor = expansion.end;
                        continue;
                    }
                    if let Some((array_name, selector)) = array_parameter(&target)
                        && matches!(selector, "@" | "*")
                    {
                        let values = context.array_values(array_name).unwrap_or_default();
                        let values = values
                            .iter()
                            .enumerate()
                            .map(|(index, value)| (index, value.as_os_str()));
                        let ifs = parameter_ifs(context);
                        if selector == "*" {
                            append_positional_star(
                                &mut resolved,
                                values,
                                ifs.first().as_ref(),
                                expansion.expand_globs,
                                expansion.split_fields,
                                &ifs,
                            )?;
                        } else {
                            append_positional_at(
                                &mut resolved,
                                values,
                                expansion.expand_globs,
                                expansion.split_fields,
                                &ifs,
                            )?;
                        }
                        cursor = expansion.end;
                        continue;
                    }
                    let value = if nameref.is_some() {
                        Some(OsString::from(target.clone()))
                    } else if let Some((array_name, index)) = array_parameter(&target) {
                        if matches!(index, "@" | "*") {
                            None
                        } else {
                            resolve_array_element(
                                array_name,
                                index,
                                assignment,
                                status,
                                substitution_status,
                                invocation,
                                context,
                            )?
                            .1
                        }
                    } else {
                        scalar_parameter_value(&target, status, invocation, context)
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
                    let (key, value) = resolve_array_element(
                        name,
                        index,
                        assignment,
                        status,
                        substitution_status,
                        invocation,
                        context,
                    )?;
                    match value {
                        Some(value) => Some(value),
                        None if context.nounset() => {
                            return Err(UnboundParameter::error(format!("{name}[{key}]")));
                        }
                        None => None,
                    }
                }
                ExpansionKind::ArrayElementLength(name, index) => {
                    if context.nounset() && !context.array_has_value(name) {
                        return Err(UnboundParameter::array_length(name));
                    }
                    let (key, value) = resolve_array_element(
                        name,
                        index,
                        assignment,
                        status,
                        substitution_status,
                        invocation,
                        context,
                    )?;
                    let length = match value {
                        Some(value) => parameter_unit_length(
                            parameter_text(&format!("{name}[{key}]"), &value, context)?,
                            context.pattern_locale(),
                        ),
                        None => 0,
                    };
                    Some(length.to_string().into())
                }
                ExpansionKind::ArrayValues(name, joined)
                | ExpansionKind::ArrayIndices(name, joined) => {
                    let indices = matches!(expansion.kind, ExpansionKind::ArrayIndices(..));
                    let values = if indices {
                        context.array_keys(name)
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
                        let first = ifs.first();
                        let separator = if *joined { first.as_ref() } else { " " };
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
                ExpansionKind::QuoteTransform { name, selector } => {
                    if selector == "a" {
                        let value = context.attribute_transform(name).unwrap_or_default();
                        resolved.append_word(&Word::literal(&value));
                        cursor = expansion.end;
                        continue;
                    }
                    if let Some((name, array_selector)) = array_parameter(name)
                        && matches!(array_selector, "@" | "*")
                    {
                        let values = context.array_values(name).unwrap_or_default();
                        let ifs = parameter_ifs(context);
                        let quoted = values
                            .iter()
                            .map(|value| {
                                let text = value.to_str().ok_or_else(|| {
                                    io::Error::new(
                                        io::ErrorKind::InvalidData,
                                        format!("parameter {name} is not valid Unicode"),
                                    )
                                })?;
                                let text = match selector.as_str() {
                                    "E" => quote_transform_escape(text),
                                    "Q" => quote_q_value(text),
                                    "P" => quote_transform_prompt(
                                        text,
                                        status,
                                        substitution_status,
                                        invocation,
                                        context,
                                    )?,
                                    _ => text.to_owned(),
                                };
                                Ok(OsString::from(text))
                            })
                            .collect::<io::Result<Vec<_>>>()?;
                        let values = quoted
                            .iter()
                            .enumerate()
                            .map(|(index, value)| (index, value.as_os_str()));
                        if selector == "A" {
                            let text = quote_transform_assignment(name, context);
                            resolved.append_word(&Word::literal(&text));
                            cursor = expansion.end;
                            continue;
                        }
                        let expand_globs = expansion.expand_globs && !assignment;
                        let split_fields = expansion.split_fields
                            && !assignment
                            && !matches!(expansion.kind, ExpansionKind::JoinedPositionalStar);
                        if array_selector == "@" {
                            append_positional_at(
                                &mut resolved,
                                values,
                                expand_globs,
                                split_fields,
                                &ifs,
                            )?;
                        } else {
                            let first = ifs.first();
                            append_positional_star(
                                &mut resolved,
                                values,
                                first.as_ref(),
                                expand_globs,
                                split_fields,
                                &ifs,
                            )?;
                        }
                        cursor = expansion.end;
                        continue;
                    }
                    if let Some((array_name, array_selector)) = array_parameter(name)
                        && !matches!(array_selector, "@" | "*")
                    {
                        let value = resolve_array_element(
                            array_name,
                            array_selector,
                            assignment,
                            status,
                            substitution_status,
                            invocation,
                            context,
                        )?
                        .1;
                        let Some(value) = value else {
                            if context.nounset() {
                                return Err(UnboundParameter::error(name));
                            }
                            cursor = expansion.end;
                            continue;
                        };
                        let text = parameter_text(name, &value, context)?;
                        let transformed = match selector.as_str() {
                            "Q" => quote_q_value(text),
                            "P" => quote_transform_prompt(
                                text,
                                status,
                                substitution_status,
                                invocation,
                                context,
                            )?,
                            "A" => context.declaration_transform(name).unwrap_or_else(|| {
                                format!("{name}={}", crate::shell_state::quote_set_value(&value))
                            }),
                            "E" => quote_transform_escape(text),
                            _ => text.to_owned(),
                        };
                        resolved.append_word(&Word::literal(&transformed));
                        cursor = expansion.end;
                        continue;
                    }
                    if matches!(name.as_str(), "@" | "*") {
                        let values =
                            positional_values(invocation, 1..invocation.arguments.len() + 1)
                                .map(|(_, value)| value.to_os_string())
                                .collect::<Vec<_>>();
                        let transformed = values
                            .iter()
                            .map(|value| {
                                let text = value.to_string_lossy();
                                match selector.as_str() {
                                    "A" => Ok(OsString::from(quote_reusable(&text))),
                                    "E" => Ok(OsString::from(quote_transform_escape(&text))),
                                    "Q" => Ok(OsString::from(quote_q_value(&text))),
                                    "P" => Ok(OsString::from(quote_transform_prompt(
                                        &text,
                                        status,
                                        substitution_status,
                                        invocation,
                                        context,
                                    )?)),
                                    _ => Ok(value.clone()),
                                }
                            })
                            .collect::<io::Result<Vec<_>>>()?;
                        let values = if selector == "A" {
                            vec![OsString::from(
                                std::iter::once("set --".to_owned())
                                    .chain(
                                        transformed
                                            .iter()
                                            .map(|value| value.to_string_lossy().into_owned()),
                                    )
                                    .collect::<Vec<_>>()
                                    .join(" "),
                            )]
                        } else {
                            transformed
                        };
                        let values = values
                            .iter()
                            .enumerate()
                            .map(|(index, value)| (index, value.as_os_str()));
                        let ifs = parameter_ifs(context);
                        if name == "@" {
                            append_positional_at(
                                &mut resolved,
                                values,
                                expansion.expand_globs,
                                expansion.split_fields,
                                &ifs,
                            )?;
                        } else {
                            append_positional_star(
                                &mut resolved,
                                values,
                                ifs.first().as_ref(),
                                expansion.expand_globs,
                                expansion.split_fields,
                                &ifs,
                            )?;
                        }
                        cursor = expansion.end;
                        continue;
                    }
                    let value = match scalar_parameter_value(name, status, invocation, context) {
                        Some(value) => value,
                        None if context.nounset() => {
                            return Err(UnboundParameter::error(name));
                        }
                        None => {
                            cursor = expansion.end;
                            continue;
                        }
                    };
                    Some(match selector.as_str() {
                        "Q" => parameter_text(name, &value, context)
                            .map(quote_q_value)?
                            .into(),
                        "P" => quote_transform_prompt(
                            parameter_text(name, &value, context)?,
                            status,
                            substitution_status,
                            invocation,
                            context,
                        )?
                        .into(),
                        "A" => context
                            .declaration_transform(name)
                            .unwrap_or_else(|| {
                                format!("{name}={}", crate::shell_state::quote_set_value(&value))
                            })
                            .into(),
                        "E" => {
                            quote_transform_escape(parameter_text(name, &value, context)?).into()
                        }
                        _ => value,
                    })
                }
                ExpansionKind::VariableNames { prefix, joined } => {
                    let values = context
                        .variable_names(prefix)
                        .into_iter()
                        .map(OsString::from)
                        .collect::<Vec<_>>();
                    let ifs = parameter_ifs(context);
                    if *joined {
                        append_positional_star(
                            &mut resolved,
                            values
                                .iter()
                                .enumerate()
                                .map(|(index, value)| (index, value.as_os_str())),
                            ifs.first().as_ref(),
                            expansion.expand_globs,
                            expansion.split_fields,
                            &ifs,
                        )?;
                    } else {
                        append_positional_at(
                            &mut resolved,
                            values
                                .iter()
                                .enumerate()
                                .map(|(index, value)| (index, value.as_os_str())),
                            expansion.expand_globs,
                            expansion.split_fields,
                            &ifs,
                        )?;
                    }
                    cursor = expansion.end;
                    continue;
                }
                ExpansionKind::ArrayLength(name) => {
                    if context.nounset() && !context.array_has_value(name) {
                        return Err(UnboundParameter::array_length(name));
                    }
                    let values = context.array_values(name);
                    Some(values.map_or(0, |values| values.len()).to_string().into())
                }
                ExpansionKind::DefaultValue(parameter) => {
                    let ParameterExpansion {
                        name,
                        indirect,
                        null_is_unset,
                        alternate,
                        assign,
                        required,
                        word,
                    } = parameter.as_ref();
                    if matches!(name.as_str(), "@" | "*") {
                        let ifs = parameter_ifs(context);
                        let set = !invocation.arguments.is_empty();
                        let is_set = set
                            && (!*null_is_unset || {
                                let separator = if name == "*" {
                                    ifs.first().into_owned()
                                } else {
                                    " ".to_owned()
                                };
                                let mut joined = OsString::new();
                                for (index, argument) in invocation.arguments.iter().enumerate() {
                                    if index > 0 {
                                        joined.push(&separator);
                                    }
                                    joined.push(shell_text::from_native(argument));
                                }
                                !joined.is_empty()
                            });
                        if *required && !is_set {
                            let message = word.clone().resolve(
                                assignment,
                                previous_status,
                                substitution_status,
                                invocation,
                                context,
                            )?;
                            return Err(
                                context.fail_expansion(required_message(name, &message.text))
                            );
                        }
                        let expand_globs = expansion.expand_globs && !assignment;
                        let split_fields = expansion.split_fields && !assignment;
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
                            let values =
                                positional_values(invocation, 1..invocation.arguments.len() + 1);
                            if name == "@" {
                                append_positional_at(
                                    &mut resolved,
                                    values,
                                    expand_globs,
                                    split_fields,
                                    &ifs,
                                )?;
                            } else {
                                let first = ifs.first();
                                append_positional_star(
                                    &mut resolved,
                                    values,
                                    first.as_ref(),
                                    expand_globs,
                                    split_fields,
                                    &ifs,
                                )?;
                            }
                            cursor = expansion.end;
                            continue;
                        } else {
                            let fallback = word
                                .clone()
                                .join_positional_stars_when_ifs_empty(&parameter_ifs(context))
                                .resolve(
                                    assignment,
                                    previous_status,
                                    substitution_status,
                                    invocation,
                                    context,
                                )?;
                            parameter_word = Some(fallback);
                            None
                        }
                    } else if let Some((array_name, selector)) = array_parameter(name)
                        && matches!(selector, "@" | "*")
                    {
                        let values = context.array_values(array_name).unwrap_or_default();
                        let is_set = context.array_has_value(array_name)
                            && (!*null_is_unset || values.iter().any(|value| !value.is_empty()));
                        if *required && !is_set {
                            let message = word.clone().resolve(
                                assignment,
                                previous_status,
                                substitution_status,
                                invocation,
                                context,
                            )?;
                            return Err(
                                context.fail_expansion(required_message(name, &message.text))
                            );
                        }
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
                            let values = values
                                .iter()
                                .enumerate()
                                .map(|(index, value)| (index, value.as_os_str()));
                            let ifs = parameter_ifs(context);
                            if selector == "*" || assignment {
                                let first = ifs.first();
                                append_positional_star(
                                    &mut resolved,
                                    values,
                                    first.as_ref(),
                                    expansion.expand_globs && !assignment,
                                    expansion.split_fields && !assignment,
                                    &ifs,
                                )?;
                            } else {
                                append_positional_at(
                                    &mut resolved,
                                    values,
                                    expansion.expand_globs && !assignment,
                                    expansion.split_fields && !assignment,
                                    &ifs,
                                )?;
                            }
                            cursor = expansion.end;
                            continue;
                        } else {
                            let fallback = word
                                .clone()
                                .join_positional_stars_when_ifs_empty(&parameter_ifs(context))
                                .resolve(
                                    assignment || *assign,
                                    previous_status,
                                    substitution_status,
                                    invocation,
                                    context,
                                )?;
                            if *assign {
                                context.assign(array_name, &fallback.text)?;
                            }
                            parameter_word = Some(fallback);
                            None
                        }
                    } else {
                        let value = if *indirect {
                            let target = context.nameref_target(name).or_else(|| {
                                scalar_parameter_value(name, status, invocation, context)
                                    .and_then(|value| value.into_string().ok())
                            });
                            target.and_then(|target| {
                                if let Some((array_name, selector)) = array_parameter(&target) {
                                    if matches!(selector, "@" | "*") {
                                        None
                                    } else {
                                        resolve_array_element(
                                            array_name,
                                            selector,
                                            assignment,
                                            status,
                                            substitution_status,
                                            invocation,
                                            context,
                                        )
                                        .ok()
                                        .and_then(|(_, value)| value)
                                    }
                                } else {
                                    scalar_parameter_value(&target, status, invocation, context)
                                }
                            })
                        } else if let Some((array_name, selector)) = array_parameter(name) {
                            resolve_array_element(
                                array_name,
                                selector,
                                assignment,
                                status,
                                substitution_status,
                                invocation,
                                context,
                            )?
                            .1
                        } else {
                            scalar_parameter_value(name, status, invocation, context)
                        };
                        let is_set = value.is_some()
                            && (!null_is_unset
                                || value.as_ref().is_some_and(|value| !value.is_empty()));
                        if *required && !is_set {
                            let message = word.clone().resolve(
                                assignment,
                                previous_status,
                                substitution_status,
                                invocation,
                                context,
                            )?;
                            return Err(
                                context.fail_expansion(required_message(name, &message.text))
                            );
                        }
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
                            // The word of an assigning expansion is expanded
                            // like an assignment right-hand side: `$*` joins
                            // with the first IFS character and `$@` with a
                            // space, without being split into separate words.
                            let ifs_before = parameter_ifs(context);
                            let fallback = word
                                .clone()
                                .join_positional_stars_when_ifs_empty(&ifs_before)
                                .resolve(
                                    assignment || *assign,
                                    previous_status,
                                    substitution_status,
                                    invocation,
                                    context,
                                )?;
                            if *assign {
                                if !*indirect {
                                    context.assign(name, &fallback.text)?;
                                }
                                // Bash splits the substituted text with the IFS
                                // that was current before the assignment took
                                // place, so `${IFS:=-}` still contributes its
                                // word instead of turning into a separator.
                                split_ifs = Some(ifs_before);
                            }
                            // An unquoted default word that resolves to nothing
                            // only through a quoted list expansion (for example
                            // ${x:-"""$@"}) produces no word at all. Unquoted
                            // list expansions and quoted empty literals still
                            // leave a null field behind.
                            let quoted_list = word.expansions.iter().any(|expansion| {
                                !expansion.split_fields && expansion.empty_field == EmptyField::Drop
                            });
                            // A quoted positional list that actually has elements
                            // still produces a null field here even though the
                            // joined text is empty (dollars/iquote exercise
                            // `set ""; ${x-"$@"}`). Only a list with no elements
                            // disappears completely.
                            let quoted_positional = word.expansions.iter().any(|expansion| {
                                !expansion.split_fields
                                    && matches!(
                                        expansion.kind,
                                        ExpansionKind::PositionalAt
                                            | ExpansionKind::PositionalStar
                                            | ExpansionKind::JoinedPositionalAt
                                    )
                            });
                            let positional_present = !invocation.arguments.is_empty();
                            if !*assign && expansion.split_fields && quoted_list {
                                let mut fallback = fallback;
                                if fallback.text.is_empty()
                                    && !(quoted_positional && positional_present)
                                {
                                    fallback.preserve_empty = false;
                                    fallback.drop_if_empty = true;
                                }
                                parameter_word = Some(fallback);
                            } else {
                                parameter_word = Some(fallback);
                            }
                            None
                        }
                    }
                }
                ExpansionKind::PatternRemoval(removal) => {
                    let PatternRemoval {
                        name,
                        prefix,
                        longest,
                        pattern,
                        indirect,
                    } = removal.as_ref();
                    let indirect_name = if *indirect {
                        scalar_parameter_value(name, status, invocation, context)
                            .and_then(|value| value.to_str().map(str::to_owned))
                    } else {
                        None
                    };
                    let name = indirect_name.as_deref().unwrap_or(name.as_str());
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
                    // A pattern is never field split, even when it appears
                    // inside double quotes: unquoted expansions in the pattern
                    // still contribute pattern metacharacters.
                    let pattern = pattern
                        .clone()
                        .without_field_splitting_preserving_patterns()
                        .resolve(
                            false,
                            previous_status,
                            substitution_status,
                            invocation,
                            context,
                        )?
                        .without_field_splitting_preserving_patterns();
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
                        indirect,
                    } = replacement.as_ref();
                    let indirect_name = if *indirect {
                        scalar_parameter_value(name, status, invocation, context)
                            .and_then(|value| value.to_str().map(str::to_owned))
                    } else {
                        None
                    };
                    let name = indirect_name.as_deref().unwrap_or(name.as_str());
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
                    // A pattern is never field split, even when it appears
                    // inside double quotes: unquoted expansions in the pattern
                    // still contribute pattern metacharacters.
                    let pattern = pattern
                        .clone()
                        .without_field_splitting_preserving_patterns()
                        .resolve(
                            false,
                            previous_status,
                            substitution_status,
                            invocation,
                            context,
                        )?
                        .without_field_splitting_preserving_patterns();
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
                    let case_insensitive = context.pattern_case_insensitive();
                    let matcher = context.pattern_matcher(&pattern);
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
                                &matcher,
                                &replacement.text,
                                mode,
                                context.pattern_locale(),
                                case_insensitive,
                            )
                            .ok_or_else(|| context.fail_expansion("bad substitution".to_owned()))
                        },
                    )?
                }
                ExpansionKind::CaseModification(modification) => {
                    let name = &modification.name;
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
                    let pattern = modification.pattern.clone().resolve(
                        assignment,
                        previous_status,
                        substitution_status,
                        invocation,
                        context,
                    )?;
                    let locale = context.pattern_locale();
                    input.apply(
                        name,
                        &mut resolved,
                        expansion,
                        assignment,
                        &parameter_ifs(context),
                        |value| Ok(modification.apply(value, &pattern, locale, context)),
                    )?
                }
                ExpansionKind::Substring(substring) => match substring.resolve(
                    assignment,
                    previous_status,
                    substitution_status,
                    invocation,
                    context,
                )? {
                    SubstringValue::Scalar(value) => Some(value),
                    SubstringValue::Positionals(range) => {
                        let ifs = parameter_ifs(context);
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
                        let name = if self.text[expansion.start..expansion.end].starts_with("${") {
                            index.to_string()
                        } else {
                            format!("${index}")
                        };
                        return Err(UnboundParameter::error(name));
                    }
                    value => value.map(Into::into),
                },
                ExpansionKind::PositionalAt => {
                    let ifs = parameter_ifs(context);
                    let values = positional_values(invocation, 1..invocation.arguments.len() + 1);
                    if assignment {
                        append_positional_star(&mut resolved, values, " ", false, false, &ifs)?;
                    } else {
                        append_positional_at(
                            &mut resolved,
                            values,
                            expansion.expand_globs,
                            expansion.split_fields,
                            &ifs,
                        )?;
                    }
                    cursor = expansion.end;
                    continue;
                }
                ExpansionKind::PositionalStar
                | ExpansionKind::JoinedPositionalStar
                | ExpansionKind::JoinedPositionalAt => {
                    let ifs = parameter_ifs(context);
                    let first = ifs.first();
                    let separator = match expansion.kind {
                        ExpansionKind::JoinedPositionalAt => " ",
                        ExpansionKind::JoinedPositionalStar => "",
                        _ => first.as_ref(),
                    };
                    let omit_empty =
                        assignment && expansion.split_fields && context.variable("IFS").is_none();
                    append_positional_star(
                        &mut resolved,
                        positional_values(invocation, 1..invocation.arguments.len() + 1)
                            .filter(|(_, value)| !omit_empty || !value.is_empty()),
                        separator,
                        expansion.expand_globs && !assignment,
                        expansion.split_fields
                            && !assignment
                            && !matches!(expansion.kind, ExpansionKind::JoinedPositionalStar),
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
                ExpansionKind::LastBackgroundPid => match context.last_background_pid() {
                    Some(pid) => Some(pid.to_string().into()),
                    None if context.nounset() => return Err(UnboundParameter::error("!")),
                    None => None,
                },
                ExpansionKind::Home { after_equals: true } if context.posix() && !assignment => {
                    Some("~".into())
                }
                ExpansionKind::Home { .. } => context
                    .variable("HOME")
                    .or_else(|| home_directory().map(|value| shell_text::from_native(&value)))
                    .or_else(|| Some("~".into())),
                ExpansionKind::DirectoryStack {
                    from_end,
                    index,
                    marker,
                } => {
                    let entries = context.array_entries("DIRSTACK").unwrap_or_default();
                    let selected = if *from_end {
                        entries.len().checked_sub(index + 1)
                    } else {
                        Some(*index)
                    };
                    selected
                        .and_then(|selected| {
                            entries
                                .into_iter()
                                .find(|(entry, _)| *entry == selected)
                                .map(|(_, value)| value)
                        })
                        .or_else(|| Some(OsString::from(marker)))
                }
                ExpansionKind::Command(source) => {
                    let (output, status) = context.substitute(source, status)?;
                    *substitution_status = Some(status);
                    Some(output.into())
                }
                ExpansionKind::ProcessSubstitution { source, input } => {
                    Some(context.process_substitution(source, *input)?)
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
                ExpansionKind::BadSubstitution(message) => {
                    return Err(context.fail_expansion(message.clone()));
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
                            .map_or_else(String::new, |character| character.to_string())
                    };
                    Some(shell_text::encode(&value).as_ref().into())
                }
            };
            if let Some(mut parameter_word) = parameter_word {
                let assigning_default = matches!(
                    &expansion.kind,
                    ExpansionKind::DefaultValue(parameter) if parameter.assign
                );
                if !expansion.split_fields {
                    parameter_word = if parameter_word.field_boundaries.is_empty() {
                        parameter_word.without_splitting_or_globbing()
                    } else {
                        parameter_word.without_splitting_or_globbing_keeping_boundaries()
                    };
                } else if !assignment {
                    // The result of an unquoted parameter expansion splits on
                    // every IFS character from the substituted text, but quoted
                    // or escaped IFS whitespace inside the inner word stays
                    // literal for field splitting purposes. Assigning defaults
                    // (`=` and `:=`) are the exception: Bash removes their
                    // escaping before splitting the assigned value.
                    let ifs = split_ifs.take().unwrap_or_else(|| parameter_ifs(context));
                    for range in ifs.ranges(parameter_word.text.as_bytes()) {
                        let position = range.start;
                        let quoted = !assigning_default
                            && parameter_word
                                .pattern_literals
                                .binary_search(&position)
                                .is_ok();
                        if !quoted {
                            parameter_word.split_positions.push(position);
                        }
                    }
                    parameter_word.split_positions.sort_unstable();
                    parameter_word.split_positions.dedup();
                }
                parameter_word.field_split_candidates.clear();
                resolved.append_word(&parameter_word);
            } else if let Some(value) = value {
                let value = value.to_string_lossy();
                let expand_globs = expansion.expand_globs && !assignment;
                let split_fields = expansion.split_fields && !assignment;
                if variable_expansion {
                    let ifs = parameter_ifs(context);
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
        ifs: &FieldSeparators,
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
                if assignment && !joined && expansion.split_fields {
                    if ifs.is_empty() {
                        let space = name != "@"
                            && !matches!(expansion.kind, ExpansionKind::PatternRemoval(_));
                        append_positional_star(
                            word,
                            values.filter(|(_, value)| !space || !value.is_empty()),
                            if space { " " } else { "" },
                            false,
                            false,
                            ifs,
                        )?;
                    } else {
                        let mut expanded = Word {
                            drop_if_empty: true,
                            ..Word::default()
                        };
                        append_positional_at(&mut expanded, values, false, true, ifs)?;
                        let fields: Vec<_> = expanded
                            .split()
                            .into_iter()
                            .map(|field| field.text)
                            .collect();
                        word.text.push_str(&fields.join(" "));
                    }
                } else if split_fields && name == "@" && ifs.is_empty() {
                    append_positional_star(word, values, "", expand_globs, false, ifs)?;
                } else if joined || assignment {
                    let first = ifs.first();
                    let separator = if joined { first.as_ref() } else { " " };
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

impl CaseModification {
    fn apply(
        &self,
        value: &str,
        pattern: &Word,
        locale: PatternLocale,
        context: &impl ExpansionContext,
    ) -> String {
        let default_pattern = pattern.text.is_empty() && !pattern.preserve_empty;
        let bytes = shell_text::bytes(value);
        let boundaries = parameter_boundaries(&bytes, locale);
        let mut output = Vec::with_capacity(bytes.len());
        for pair in boundaries.windows(2) {
            let unit = &bytes[pair[0]..pair[1]];
            if (self.all || pair[0] == 0)
                && let Some(character) = std::str::from_utf8(unit)
                    .ok()
                    .and_then(|text| text.chars().next())
                && (default_pattern || context.pattern_matches(pattern, unit))
            {
                let mut storage = [0; 4];
                let mapped = match self.mode {
                    CaseMode::Upper => locale.map_case(character, true),
                    CaseMode::Lower => locale.map_case(character, false),
                    CaseMode::Toggle => {
                        let upper = locale.map_case(character, true);
                        if upper != character {
                            upper
                        } else {
                            locale.map_case(character, false)
                        }
                    }
                };
                output.extend_from_slice(mapped.encode_utf8(&mut storage).as_bytes());
            } else {
                output.extend_from_slice(unit);
            }
        }
        shell_text::from_bytes(&output).into_owned()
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
        assignment: bool,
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
            if context.is_associative_array(name)
                && let Some(values) = context.array_values(name)
            {
                let entries = values.into_iter().enumerate().collect();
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
        } else if let Some((name, selector)) = array_parameter(&self.name) {
            resolve_array_element(
                name,
                selector,
                assignment,
                status,
                substitution_status,
                invocation,
                context,
            )?
            .1
        } else {
            scalar_parameter_value(&self.name, status, invocation, context)
        };
        let Some(value) = value else {
            if context.nounset() {
                return Err(UnboundParameter::error(unbound_parameter_name(&self.name)));
            }
            return Ok(SubstringValue::Scalar(OsString::new()));
        };
        let value = shell_text::bytes(parameter_text(&self.name, &value, context)?);
        let locale = context.pattern_locale();
        let boundaries =
            (locale != PatternLocale::C).then(|| shell_text::character_boundaries(&value));
        let length = boundaries
            .as_ref()
            .map_or_else(|| value.len(), |positions| positions.len() - 1);
        let range = self.bounds(
            length,
            previous_status,
            substitution_status,
            invocation,
            context,
        )?;
        if range.is_empty() {
            return Ok(SubstringValue::Scalar(OsString::new()));
        }
        let start = boundaries
            .as_ref()
            .map_or(range.start, |positions| positions[range.start]);
        let end = boundaries
            .as_ref()
            .map_or(range.end, |positions| positions[range.end]);
        Ok(SubstringValue::Scalar(
            shell_text::from_bytes(&value[start..end]).as_ref().into(),
        ))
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
        )
        .map_err(|error| {
            if crate::shell_arithmetic::ArithmeticSyntaxError::is(&error) {
                crate::shell_arithmetic::ArithmeticSyntaxError::prefixed_error(
                    &error,
                    &format!("{}: ", self.name),
                )
            } else {
                error
            }
        })?;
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
        )
        .map_err(|error| {
            if crate::shell_arithmetic::ArithmeticSyntaxError::is(&error) {
                crate::shell_arithmetic::ArithmeticSyntaxError::prefixed_error(
                    &error,
                    &format!("{}: ", self.name),
                )
            } else {
                error
            }
        })?;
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
        )
        .map_err(|error| {
            if crate::shell_arithmetic::ArithmeticSyntaxError::is(&error) {
                crate::shell_arithmetic::ArithmeticSyntaxError::prefixed_error(
                    &error,
                    &format!("{}: ", self.name),
                )
            } else {
                error
            }
        })?;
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
            )
            .map_err(|error| {
                if crate::shell_arithmetic::ArithmeticSyntaxError::is(&error) {
                    crate::shell_arithmetic::ArithmeticSyntaxError::prefixed_error(
                        &error,
                        &format!("{}: ", self.name),
                    )
                } else {
                    error
                }
            })?;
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
        ifs: &FieldSeparators,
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
        let separator = ifs.first();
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
    pub array_assignments: Vec<(usize, ArrayAssignment)>,
    pub prefix_assignments: Vec<(String, String, bool)>,
    pub redirects: Vec<Redirect>,
    pub pipe_stderr: bool,
    pub substitution_source: Option<String>,
    pub source: Option<String>,
    pub compound: Option<CompoundCommand>,
    pub line: usize,
    pub start_line: usize,
    function_end: Option<usize>,
}

#[derive(Clone)]
pub struct ArrayAssignment {
    pub name: String,
    pub values: Vec<ArrayInitializerWord>,
    pub append: bool,
}

#[derive(Clone)]
pub struct ArrayInitializerWord {
    pub word: Word,
    pub source: String,
}

#[derive(Clone)]
pub enum CompoundCommand {
    Arithmetic(String),
    ArithmeticFor(ArithmeticForCommand),
    FunctionDefinition {
        name: String,
        body: String,
        redirects: String,
    },
    Coproc {
        name: String,
        source: String,
    },
    Group(Vec<Pipeline>),
    Conditional(ConditionalCommand),
    Subshell {
        body: String,
        first_line: usize,
    },
    If(IfCommand),
    For(ForCommand),
    Select(SelectCommand),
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
    pub start_line: usize,
    pub branch_line_starts: Vec<usize>,
    pub fallback_line_start: Option<usize>,
}

#[derive(Clone)]
pub struct ForCommand {
    pub variable: String,
    pub variable_valid: bool,
    pub words: Option<Vec<Word>>,
    pub debug_command: String,
    pub trace_words: String,
    pub line_offset: usize,
    pub header_line: usize,
    pub body: Vec<Pipeline>,
}

#[derive(Clone)]
pub struct SelectCommand {
    pub variable: String,
    pub variable_valid: bool,
    pub words: Option<Vec<Word>>,
    pub body: Vec<Pipeline>,
}

#[derive(Clone)]
pub struct ArithmeticForCommand {
    pub initializer: String,
    pub condition: String,
    pub step: String,
    pub line_offset: usize,
    pub header_line: usize,
    pub body: Vec<Pipeline>,
}

#[derive(Clone)]
pub struct WhileCommand {
    pub until: bool,
    pub line_offset: usize,
    pub condition: Vec<Pipeline>,
    pub body: Vec<Pipeline>,
}

#[derive(Clone)]
pub struct CaseCommand {
    pub subject: Word,
    pub subject_source: String,
    pub clauses: Vec<CaseClause>,
    pub start_line: usize,
    pub clause_line_starts: Vec<usize>,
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

    fn record_source(&mut self, source: &str, line: usize, start: usize) {
        if let Some(end) = self.function_end.take()
            && let Some(CompoundCommand::FunctionDefinition { redirects, .. }) = &mut self.compound
            && !self.redirects.is_empty()
            && let Some(suffix) = end
                .checked_sub(start)
                .and_then(|offset| source.get(offset..))
        {
            *redirects = suffix.trim().to_owned();
            self.redirects.clear();
        }
        self.line = line;
        self.start_line = line.saturating_sub(source.bytes().filter(|byte| *byte == b'\n').count());
        self.source = Some(source.to_owned());
        if self.compound.is_some()
            || self.words.iter().any(Word::needs_expansion_worker)
            || !self.array_assignments.is_empty()
            || self.redirects.iter().any(|redirect| {
                let fd = match redirect {
                    Redirect::File(fd, _, paths) => {
                        if paths.iter().any(Word::needs_expansion_worker) {
                            return true;
                        }
                        fd
                    }
                    Redirect::AllOutput(_, paths) => {
                        return paths.iter().any(Word::needs_expansion_worker);
                    }
                    Redirect::HereString(fd, word) => {
                        if word.needs_expansion_worker() {
                            return true;
                        }
                        fd
                    }
                    Redirect::Duplicate(fd, _, words) => {
                        if words.iter().any(Word::needs_expansion_worker) {
                            return true;
                        }
                        fd
                    }
                    Redirect::HereDocument(fd, _, _) => fd,
                };
                matches!(fd, RedirectFd::Variable(_))
            })
        {
            self.substitution_source = Some(source.to_owned());
        }
    }
}

#[derive(Clone)]
pub enum Redirect {
    File(RedirectFd, RedirectFile, Vec<Word>),
    AllOutput(RedirectFile, Vec<Word>),
    HereDocument(RedirectFd, String, bool),
    HereString(RedirectFd, Word),
    Duplicate(RedirectFd, bool, Vec<Word>),
}

#[derive(Clone)]
pub enum RedirectFd {
    Number(u32),
    Variable(String),
}

#[derive(Clone, Copy)]
pub enum RedirectFile {
    Input,
    ReadWrite,
    Output,
    Clobber,
    Append,
}

#[derive(Clone)]
enum Token {
    Word(Word),
    ArrayElement(ArrayInitializerWord),
    ArrayAssignment(ArrayAssignment),
    FunctionDefinition {
        name: String,
        body: String,
        start: usize,
        end: usize,
    },
    Coproc {
        name: String,
        source: String,
        start: usize,
        end: usize,
        body_start: usize,
    },
    CoprocPrefix(usize),
    Conditional(ConditionalCommand),
    BraceGroup {
        body: String,
        start: usize,
        end: usize,
    },
    Subshell {
        body: String,
        start: usize,
    },
    Reserved(ReservedWord, Range<usize>),
    File(RedirectFd, RedirectFile),
    AllOutput(RedirectFile),
    Duplicate(RedirectFd, bool),
    HereDocumentStart(RedirectFd),
    HereStringStart(RedirectFd),
    HereDocument(RedirectFd, String, bool),
    Operator(Range<usize>, Option<Condition>),
    PipeAnd(Range<usize>),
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
    Select,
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
pub const UNEXPECTED_EOF_COMSUB: &str = "unexpected EOF while looking for matching \u{60})'";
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
        let mut original = source.clone();
        let mut complete_line = false;
        let mut truncated = false;
        let commands = prepare_here_documents(&mut source)
            .and_then(|prepared| {
                truncated = prepared.truncated;
                tokenize_with_original(&mut source, &mut original, aliases, extglob)
                    .map(|tokens| (tokens, prepared.documents))
            })
            .and_then(|(tokens, documents)| {
                let tokens = attach_here_documents(tokens, &documents)?;
                let tokens = restore_compound_bodies(tokens, &original, aliases, extglob, &documents)?;
                complete_line = matches!(tokens.last(), Some(Token::LineBreak(position)) if position + 1 == source.len());
                parse_tokens(&original, tokens, true, aliases, extglob)
            });
        let commands = if end >= remaining.len() && truncated {
            match &commands {
                Ok(commands) if contains_subshell_command(commands) => {
                    Err("expected here-document terminator")
                }
                _ => commands,
            }
        } else {
            commands
        };
        if end < remaining.len()
            && (truncated
                || match commands {
                    Ok(_) => !complete_line,
                    Err(error) => needs_more_input(error),
                })
        {
            continue;
        }
        *remaining = &remaining[end..];
        return Some(commands.map_err(script_error));
    }
    unreachable!()
}

fn background_source_with_here_documents(
    source: &str,
    start: usize,
    operator_start: usize,
) -> String {
    let header = source[start..operator_start].trim_end();
    let mut documents = Vec::new();
    let mut index = 0usize;
    while index < header.len() {
        if header[index..].starts_with("<<<") {
            index += 3;
            continue;
        }
        if header[index..].starts_with("<<") {
            let (delimiter, strip_tabs, end) = heredoc_delimiter(header, index + 2);
            if !delimiter.is_empty() {
                documents.push((delimiter, strip_tabs));
                index = end;
                continue;
            }
        }
        index += header[index..].chars().next().unwrap().len_utf8();
    }
    if documents.is_empty() {
        return header.to_owned();
    }
    let Some(offset) = source[operator_start..].find('\n') else {
        return header.to_owned();
    };
    let mut cursor = operator_start + offset + 1;
    let body_start = cursor;
    for (delimiter, strip_tabs) in documents {
        while cursor < source.len() {
            let line_end = source[cursor..]
                .find('\n')
                .map_or(source.len(), |offset| cursor + offset);
            let line = &source[cursor..line_end];
            let comparison = if strip_tabs {
                line.trim_start_matches('\t')
            } else {
                line
            };
            cursor = if line_end < source.len() {
                line_end + 1
            } else {
                source.len()
            };
            if comparison == delimiter {
                break;
            }
        }
    }
    let mut result = header.to_owned();
    if cursor > body_start {
        result.push('\n');
        result.push_str(&source[body_start..cursor]);
    }
    result
}

fn contains_subshell_command(commands: &[Pipeline]) -> bool {
    commands.iter().any(|pipeline| {
        pipeline
            .stages
            .iter()
            .any(|stage| match stage.compound.as_ref() {
                Some(CompoundCommand::Subshell { .. }) => true,
                Some(CompoundCommand::Group(commands)) => contains_subshell_command(commands),
                _ => false,
            })
    })
}

/// One step of incremental script parsing, as used when the shell reads its
/// script from standard input. Unlike next_script_input, a command that looks
/// complete only because the currently buffered text ends there is not executed
/// until the line break (or end of input) that terminates it has been seen.
pub enum ScriptInput {
    Command(Vec<Pipeline>),
    Error(&'static str),
    NeedMore,
}

/// Parse the next command from the text read so far. On Command and Error the
/// consumed prefix is removed from the input; on NeedMore it is untouched so
/// the caller can append more input and try again. The eof flag says no more
/// text will arrive.
pub fn next_script_input_incremental(
    remaining: &mut &str,
    aliases: &Aliases,
    extglob: bool,
    eof: bool,
) -> Option<ScriptInput> {
    if remaining.is_empty() {
        return None;
    }
    let mut end = 0;
    for line in remaining.split_inclusive('\n') {
        end += line.len();
        let mut source = remaining[..end].to_owned();
        let mut original = source.clone();
        let mut complete_line = false;
        let mut truncated = false;
        let commands = prepare_here_documents(&mut source)
            .and_then(|prepared| {
                truncated = prepared.truncated;
                tokenize_with_original(&mut source, &mut original, aliases, extglob)
                    .map(|tokens| (tokens, prepared.documents))
            })
            .and_then(|(tokens, documents)| {
                let tokens = attach_here_documents(tokens, &documents)?;
                let tokens = restore_compound_bodies(tokens, &original, aliases, extglob, &documents)?;
                complete_line = matches!(tokens.last(), Some(Token::LineBreak(position)) if position + 1 == source.len());
                parse_tokens(&original, tokens, true, aliases, extglob)
            });
        let at_end = end >= remaining.len();
        if !at_end
            && (truncated
                || match &commands {
                    Ok(_) => !complete_line,
                    Err(error) => needs_more_input(error),
                })
        {
            continue;
        }
        if at_end && !eof {
            if truncated || !line.ends_with('\n') {
                return Some(ScriptInput::NeedMore);
            }
            match &commands {
                Ok(_) if !complete_line => return Some(ScriptInput::NeedMore),
                Err(error) if needs_more_input(error) => return Some(ScriptInput::NeedMore),
                _ => {}
            }
        }
        *remaining = &remaining[end..];
        return Some(match commands {
            Ok(commands) => ScriptInput::Command(commands),
            Err(error) => ScriptInput::Error(script_error(error)),
        });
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
            | UNEXPECTED_EOF_COMSUB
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
            [Redirect::File(
                RedirectFd::Number(0),
                RedirectFile::Input,
                _
            )]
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
    let mut original = source.to_owned();
    let mut source = original.clone();
    let prepared = prepare_here_documents(&mut source)?;
    if prepared.truncated {
        return Err("expected here-document terminator");
    }
    let allow_newlines = allow_newlines || !prepared.documents.is_empty();
    let tokens = attach_here_documents(
        tokenize_with_original(&mut source, &mut original, aliases, extglob)?,
        &prepared.documents,
    )?;
    let tokens = restore_compound_bodies(tokens, &original, aliases, extglob, &prepared.documents)?;
    parse_tokens(&original, tokens, allow_newlines, aliases, extglob).map_err(script_error)
}

fn restore_compound_bodies(
    tokens: Vec<Token>,
    original: &str,
    aliases: &Aliases,
    extglob: bool,
    documents: &[HereDocument],
) -> Result<Vec<Token>, &'static str> {
    tokens
        .into_iter()
        .map(|token| match token {
            Token::FunctionDefinition {
                name,
                body: _,
                start,
                end,
            } => {
                let definition = original
                    .get(start..end)
                    .ok_or("invalid function definition")?;
                let definition = definition.trim_start();
                let definition = definition
                    .strip_prefix("function ")
                    .or_else(|| definition.strip_prefix("function\t"))
                    .unwrap_or(definition)
                    .trim_start();
                let definition = definition
                    .strip_prefix(&name)
                    .ok_or("invalid function definition")?
                    .trim_start();
                let definition = definition
                    .strip_prefix("()")
                    .unwrap_or(definition)
                    .trim_start();
                let body = match definition.strip_prefix('{') {
                    Some(body) => body
                        .strip_suffix('}')
                        .ok_or("invalid function definition")?
                        .trim(),
                    None => definition,
                }
                .to_owned();
                let body = restore_deferred_documents(body, original, start, end, documents);
                parse(&body, true, aliases, extglob)?;
                Ok(Token::FunctionDefinition {
                    name,
                    body,
                    start,
                    end,
                })
            }
            Token::Subshell { body, start } => {
                let body = original
                    .get(start + 1..start + 1 + body.len())
                    .ok_or("invalid subshell command")?
                    .to_owned();
                let end = start + body.len() + 2;
                let body = restore_deferred_documents(body, original, start, end, documents);
                Ok(Token::Subshell { body, start })
            }
            Token::BraceGroup { start, end, .. } => {
                let body = original
                    .get(start + 1..end - 1)
                    .ok_or("invalid brace group")?
                    .trim()
                    .to_owned();
                let body = restore_deferred_documents(body, original, start, end, documents);
                Ok(Token::BraceGroup { body, start, end })
            }
            Token::Coproc {
                name,
                start,
                end,
                body_start,
                ..
            } => {
                let source = original
                    .get(body_start..end)
                    .ok_or("invalid coprocess command")?
                    .to_owned();
                Ok(Token::Coproc {
                    name,
                    source,
                    start,
                    end,
                    body_start,
                })
            }
            token => Ok(token),
        })
        .collect()
}

fn restore_deferred_documents(
    mut body: String,
    source: &str,
    start: usize,
    end: usize,
    documents: &[HereDocument],
) -> String {
    for document in documents
        .iter()
        .filter(|document| (start..end).contains(&document.position) && document.raw_start >= end)
    {
        if !body.ends_with('\n') {
            body.push('\n');
        }
        if let Some(raw) = source.get(document.raw_start..document.raw_end) {
            body.push_str(raw);
        }
    }
    body
}

struct PreparedHereDocuments {
    documents: Vec<HereDocument>,
    truncated: bool,
}

struct HereDocument {
    body: String,
    expand: bool,
    position: usize,
    raw_start: usize,
    raw_end: usize,
}

fn here_header_end(source: &str, start: usize) -> usize {
    let bytes = source.as_bytes();
    let mut index = start;
    let mut quote = None;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' if quote != Some(b'\'') && index + 1 < bytes.len() => index += 2,
            b'\n' => return index,
            b'\'' | b'"' if quote == Some(bytes[index]) => {
                quote = None;
                index += 1;
            }
            b'\'' | b'"' if quote.is_none() => {
                quote = Some(bytes[index]);
                index += 1;
            }
            b'#' if quote.is_none()
                && (index == start || bytes[index - 1].is_ascii_whitespace()) =>
            {
                return source[index..]
                    .find('\n')
                    .map_or(source.len(), |offset| index + offset);
            }
            _ => index += 1,
        }
    }
    source.len()
}

fn here_document_line(
    source: &str,
    start: usize,
    strip_tabs: bool,
    expand: bool,
) -> (String, usize) {
    let mut current = start;
    let mut line = String::new();
    loop {
        let end = source[current..]
            .find('\n')
            .map_or(source.len(), |offset| current + offset);
        let part = &source[current..end];
        let part = if strip_tabs {
            part.trim_start_matches('\t')
        } else {
            part
        };
        let part = part.strip_suffix('\r').unwrap_or(part);
        let slashes = part.bytes().rev().take_while(|byte| *byte == b'\\').count();
        if expand && end < source.len() && slashes % 2 == 1 {
            line.push_str(&part[..part.len() - 1]);
            current = end + 1;
        } else {
            line.push_str(part);
            return (line, end);
        }
    }
}

fn here_document_terminator_end(line: &str, delimiter: &str) -> Option<usize> {
    if line == delimiter || line.strip_prefix(delimiter) == Some(")") {
        Some(delimiter.len())
    } else {
        None
    }
}

fn inside_command_substitution(source: &str, end: usize) -> bool {
    let mut depth = 0usize;
    let mut quote = Quote::Unquoted;
    let mut escaped = false;
    let mut characters = source[..end].chars().peekable();
    while let Some(character) = characters.next() {
        if escaped {
            escaped = false;
            continue;
        }
        if character == '\\' && quote != Quote::Single {
            escaped = true;
            continue;
        }
        match quote {
            Quote::Single => {
                if character == '\'' {
                    quote = Quote::Unquoted;
                }
            }
            Quote::Double => {
                if character == '"' {
                    quote = Quote::Unquoted;
                }
            }
            Quote::Unquoted => {
                if character == '\'' {
                    quote = Quote::Single;
                } else if character == '"' {
                    quote = Quote::Double;
                } else if character == '$' && characters.peek() == Some(&'(') {
                    characters.next();
                    depth += 1;
                } else if character == ')' && depth > 0 {
                    depth -= 1;
                }
            }
        }
    }
    depth > 0
}

fn prepare_here_documents(source: &mut String) -> Result<PreparedHereDocuments, &'static str> {
    let mut documents = Vec::new();
    let mut truncated = false;
    let mut skip_until = 0usize;
    let mut line_start = 0;
    while line_start < source.len() {
        if line_start < skip_until {
            match source[skip_until..].find('\n') {
                Some(offset) => line_start = skip_until + offset + 1,
                None => break,
            }
            continue;
        }
        let line_end = here_header_end(source, line_start);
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
            if quote.is_none() {
                let arithmetic_start = if header[index..].starts_with("$((") {
                    Some(index + 3)
                } else if header[index..].starts_with("((")
                    && (index == 0
                        || !header.as_bytes()[index - 1].is_ascii_alphanumeric()
                            && header.as_bytes()[index - 1] != b'_')
                {
                    Some(index + 2)
                } else {
                    None
                };
                if let Some(mut cursor) = arithmetic_start {
                    let mut depth = 1usize;
                    while cursor < header.len() && depth > 0 {
                        let character = header[cursor..].chars().next().unwrap();
                        match character {
                            '(' => depth += 1,
                            ')' => depth -= 1,
                            _ => {}
                        }
                        cursor += character.len_utf8();
                    }
                    if depth == 0 {
                        index = cursor;
                        continue;
                    }
                }
            }
            if quote != Some('\'') {
                if character == '\u{60}' {
                    let end = backtick_end(source, line_start + index + 1)?;
                    skip_until = skip_until.max(end);
                    index = if end <= line_end {
                        end - line_start
                    } else {
                        header.len()
                    };
                    continue;
                }
                if character == '$' && header[index..].starts_with("$((") {
                    let end = arithmetic_substitution_end(source, line_start + index + 3)?;
                    skip_until = skip_until.max(end);
                    index = if end <= line_end {
                        end - line_start
                    } else {
                        header.len()
                    };
                    continue;
                }
                if character == '$' && header[index..].starts_with("$(") {
                    let end = command_substitution_end(
                        source,
                        &mut indexed(source, line_start + index + 2).peekable(),
                        1,
                    )? + 1;
                    skip_until = skip_until.max(end);
                    index = if end <= line_end {
                        end - line_start
                    } else {
                        header.len()
                    };
                    continue;
                }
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
                        cursor += next.len_utf8();
                        if cursor < header.len() {
                            let escaped = header[cursor..].chars().next().unwrap();
                            if escaped != '\n' {
                                delimiter_was_quoted = true;
                                delimiter.push(escaped);
                            }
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
                delimiters.push((
                    delimiter,
                    delimiter_was_quoted,
                    strip_tabs,
                    line_start + index,
                    source[line_start..line_start + index].contains("$("),
                ));
                index = cursor;
                continue;
            }
            index += character.len_utf8();
        }
        let mut body_start = (line_end < source.len()).then_some(line_end + 1);
        for (delimiter, delimiter_was_quoted, strip_tabs, position, allow_closing_parenthesis) in
            delimiters
        {
            if truncated {
                break;
            }
            if documents.len() >= 16 {
                return Err("maximum here-document count exceeded");
            }
            let Some(mut current) = body_start else {
                return Err("expected here-document terminator");
            };
            let mut body = String::new();
            loop {
                if current > source.len() {
                    return Err("expected here-document terminator");
                }
                let (line, end) =
                    here_document_line(source, current, strip_tabs, !delimiter_was_quoted);
                let comparison = line.as_str();
                let comparison_delimiter = if strip_tabs {
                    delimiter.trim_start_matches('\t')
                } else {
                    delimiter.as_str()
                };
                if let Some(terminator_end) =
                    here_document_terminator_end(comparison, comparison_delimiter).filter(
                        |terminator_end| {
                            *terminator_end == comparison.len() || allow_closing_parenthesis
                        },
                    )
                {
                    let mask_start = body_start.unwrap();
                    let mask_end = if terminator_end == comparison.len() {
                        end
                    } else {
                        source[current..end]
                            .find(&delimiter)
                            .map_or(end, |offset| current + offset + delimiter.len())
                    };
                    documents.push(HereDocument {
                        body,
                        expand: !delimiter_was_quoted,
                        position,
                        raw_start: mask_start,
                        raw_end: (end + 1).min(source.len()),
                    });
                    source.replace_range(mask_start..mask_end, &" ".repeat(mask_end - mask_start));
                    body_start = (end < source.len()).then_some(end + 1);
                    break;
                }
                body.push_str(&line);
                if end < source.len() {
                    body.push('\n');
                    current = end + 1;
                } else {
                    let mask_start = body_start.unwrap();
                    let mask_length = source.len().saturating_sub(mask_start);
                    source.replace_range(mask_start..source.len(), &" ".repeat(mask_length));
                    documents.push(HereDocument {
                        body,
                        expand: !delimiter_was_quoted,
                        position,
                        raw_start: mask_start,
                        raw_end: source.len(),
                    });
                    truncated = true;
                    body_start = None;
                    break;
                }
            }
        }
        line_start = if truncated {
            source.len()
        } else {
            body_start.unwrap_or_else(|| {
                if line_end < source.len() {
                    line_end + 1
                } else {
                    source.len()
                }
            })
        };
        if line_start == 0 {
            break;
        }
    }
    Ok(PreparedHereDocuments {
        documents,
        truncated,
    })
}

fn attach_here_documents(
    tokens: Vec<Token>,
    documents: &[HereDocument],
) -> Result<Vec<Token>, &'static str> {
    let compound_ranges = tokens
        .iter()
        .filter_map(|token| match token {
            Token::FunctionDefinition { start, end, .. } => Some((*start, *end)),
            Token::BraceGroup { start, end, .. } => Some((*start, *end)),
            Token::Coproc { start, end, .. } => Some((*start, *end)),
            Token::Subshell { body, start } => Some((*start, start + body.len() + 2)),
            _ => None,
        })
        .collect::<Vec<_>>();
    let mut documents = documents.iter().filter(|document| {
        !compound_ranges
            .iter()
            .any(|(start, end)| document.position >= *start && document.position < *end)
    });
    let mut tokens = tokens.into_iter();
    let mut result = Vec::new();
    while let Some(token) = tokens.next() {
        if let Token::HereDocumentStart(fd) = token {
            if !matches!(tokens.next(), Some(Token::Word(_))) {
                return Err("redirection requires a here-document delimiter");
            }
            let document = documents
                .next()
                .ok_or("expected here-document terminator")?;
            result.push(Token::HereDocument(
                fd,
                document.body.clone(),
                document.expand,
            ));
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
    let mut coproc_start = None;
    let mut pipeline_start = 0;
    let mut condition = Condition::Always;
    let mut inverted = false;
    let mut negated_command = false;
    while let Some(token) = tokens.next() {
        match token {
            Token::ArrayElement(_) => return Err("unexpected array initializer element"),
            Token::CoprocPrefix(start) if stage.is_empty() && coproc_start.is_none() => {
                coproc_start = Some(start);
            }
            Token::CoprocPrefix(_) => return Err("unexpected coprocess command"),
            Token::Negate if stage.is_empty() && pipeline.is_empty() => {
                inverted = !inverted;
                negated_command = true;
            }
            Token::Negate
                if pipeline.is_empty()
                    && stage.words.len() <= 3
                    && stage.words.first().is_some_and(|word| word.text == "time")
                    && stage.words[1..]
                        .iter()
                        .all(|word| word.text == "-p" || word.text == "--") =>
            {
                stage.words.push(Word::literal("!"));
            }
            Token::Negate => return Err("unexpected '!'"),
            Token::FunctionDefinition {
                name, body, end, ..
            } if stage.is_empty() => {
                stage.function_end = Some(end);
                stage.compound = Some(CompoundCommand::FunctionDefinition {
                    name,
                    body,
                    redirects: String::new(),
                });
            }
            Token::FunctionDefinition { .. } => return Err("unexpected function definition"),
            Token::Coproc { name, source, .. } if stage.is_empty() => {
                stage.compound = Some(CompoundCommand::Coproc { name, source });
            }
            Token::Coproc { .. } => return Err("unexpected coprocess command"),
            Token::Conditional(compound) if stage.is_empty() => {
                stage.compound = Some(CompoundCommand::Conditional(compound));
            }
            Token::Conditional(_) => return Err("unexpected conditional expression"),
            Token::BraceGroup { body, .. } if stage.is_empty() => {
                stage.compound = Some(CompoundCommand::Group(parse(
                    &body,
                    allow_newlines,
                    aliases,
                    extglob,
                )?));
            }
            Token::BraceGroup { .. } => return Err("unexpected brace group"),
            Token::Subshell { body, start } if stage.is_empty() => {
                stage.compound = Some(CompoundCommand::Subshell {
                    body,
                    first_line: line_at(start),
                });
            }
            Token::Subshell { .. } => return Err("unexpected subshell command"),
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
            Token::ArrayAssignment(assignment) => {
                if stage.compound.is_some() {
                    return Err("unexpected array assignment after compound command");
                }
                stage
                    .array_assignments
                    .push((stage.words.len(), assignment));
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
            Token::Reserved(ReservedWord::For, start) => {
                if !stage.words.is_empty() || stage.compound.is_some() {
                    return Err("unexpected 'for'");
                }
                stage.compound = Some(parse_for(
                    source,
                    start,
                    &mut tokens,
                    allow_newlines,
                    aliases,
                    extglob,
                )?);
            }
            Token::Reserved(ReservedWord::Select, start) => {
                if !stage.words.is_empty() || stage.compound.is_some() {
                    return Err("unexpected 'select'");
                }
                stage.compound = Some(parse_select(
                    source,
                    start,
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
            Token::Reserved(ReservedWord::Case, start) => {
                if !stage.is_empty() {
                    return Err(INVALID_CASE);
                }
                stage.compound = Some(CompoundCommand::Case(parse_case(
                    source,
                    start.end,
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
            Token::File(fd, mode) => match tokens.next() {
                Some(Token::Word(path)) => {
                    stage.redirects.push(Redirect::File(fd, mode, vec![path]))
                }
                _ => return Err("redirection requires a file"),
            },
            Token::AllOutput(mode) => match tokens.next() {
                Some(Token::Word(path)) => {
                    stage.redirects.push(Redirect::AllOutput(mode, vec![path]))
                }
                _ => return Err("redirection requires a file"),
            },
            Token::HereDocumentStart(_) => {
                return Err("redirection requires a here-document delimiter");
            }
            Token::HereStringStart(fd) => match tokens.next() {
                Some(Token::Word(word)) => stage.redirects.push(Redirect::HereString(fd, word)),
                _ => return Err("redirection requires a here-string word"),
            },
            Token::HereDocument(fd, body, expand) => {
                stage
                    .redirects
                    .push(Redirect::HereDocument(fd, body, expand));
            }
            Token::Duplicate(fd, output) => match tokens.next() {
                Some(Token::Word(target)) => {
                    stage
                        .redirects
                        .push(Redirect::Duplicate(fd, output, vec![target]))
                }
                _ => return Err("redirection requires a file descriptor"),
            },
            Token::Operator(operator, next) => {
                finish_coproc(&mut stage, &mut coproc_start, source, operator.start)?;
                if stage.is_empty() {
                    return Err("expected a command before the operator");
                }
                stage.record_source(
                    &source[stage_start..operator.start],
                    line_at(operator.start),
                    stage_start,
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
                    negated_command = false;
                    pipeline_start = operator.end;
                }
            }
            Token::PipeAnd(operator) => {
                finish_coproc(&mut stage, &mut coproc_start, source, operator.start)?;
                if stage.is_empty() {
                    return Err("expected a command before the operator");
                }
                stage.pipe_stderr = true;
                stage.record_source(
                    &source[stage_start..operator.start],
                    line_at(operator.start),
                    stage_start,
                );
                stage_start = operator.end;
                pipeline.push(std::mem::take(&mut stage));
                pipeline_start = operator.end;
            }
            Token::Background(operator) => {
                finish_coproc(&mut stage, &mut coproc_start, source, operator.start)?;
                if stage.is_empty() {
                    return Err("expected a command before '&'");
                }
                stage.record_source(
                    &source[stage_start..operator.start],
                    line_at(operator.start),
                    stage_start,
                );
                pipeline.push(std::mem::take(&mut stage));
                sequence.push(Pipeline {
                    condition,
                    stages: std::mem::take(&mut pipeline),
                    input_end: false,
                    inverted: std::mem::replace(&mut inverted, false),
                    background: true,
                    source: Some(background_source_with_here_documents(
                        source,
                        pipeline_start,
                        operator.start,
                    )),
                });
                condition = Condition::Always;
                negated_command = false;
                stage_start = operator.end;
                pipeline_start = operator.end;
            }
            Token::LineBreak(position) if stage.is_empty() && coproc_start.is_none() => {
                if pipeline.is_empty() && matches!(condition, Condition::Always) {
                    if negated_command {
                        sequence.push(Pipeline {
                            condition,
                            stages: Vec::new(),
                            input_end: true,
                            inverted: std::mem::replace(&mut inverted, false),
                            background: false,
                            source: None,
                        });
                        negated_command = false;
                    }
                    if let Some(previous) = sequence.last_mut() {
                        previous.input_end = true;
                    }
                    stage_start = position + 1;
                    pipeline_start = position + 1;
                }
            }
            Token::LineBreak(position) if allow_newlines => {
                finish_coproc(&mut stage, &mut coproc_start, source, position)?;
                stage.record_source(
                    &source[stage_start..position],
                    line_at(position),
                    stage_start,
                );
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
                negated_command = false;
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
    finish_coproc(&mut stage, &mut coproc_start, source, source.len())?;
    if !stage.is_empty() {
        stage.record_source(
            &source[stage_start..],
            line_at(source.trim_end().len()),
            stage_start,
        );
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
    } else if negated_command {
        sequence.push(Pipeline {
            condition,
            stages: Vec::new(),
            input_end: true,
            inverted,
            background: false,
            source: None,
        });
    } else if !matches!(condition, Condition::Always) {
        return Err("expected a command after '&&' or '||'");
    }
    Ok(expand_brace_sequences(sequence))
}

fn finish_coproc(
    stage: &mut Stage,
    start: &mut Option<usize>,
    source: &str,
    end: usize,
) -> Result<(), &'static str> {
    if let Some(start) = start.take() {
        if stage.is_empty() {
            return Err("expected a command after 'coproc'");
        }
        *stage = Stage {
            compound: Some(CompoundCommand::Coproc {
                name: "COPROC".to_owned(),
                source: source[start..end].trim().to_owned(),
            }),
            ..Stage::default()
        };
    }
    Ok(())
}

fn expand_brace_sequences(mut commands: Vec<Pipeline>) -> Vec<Pipeline> {
    for command in &mut commands {
        for stage in &mut command.stages {
            let assignment_prefix = stage
                .words
                .iter()
                .take_while(|word| word.is_assignment())
                .count();
            let mut arrays = stage.array_assignments.iter_mut().peekable();
            for (index, word) in std::mem::take(&mut stage.words).into_iter().enumerate() {
                while let Some((position, _)) = arrays.next_if(|(position, _)| *position == index) {
                    *position = stage.words.len();
                }
                if index < assignment_prefix {
                    stage.words.push(word);
                } else {
                    stage.words.extend(word.expand_brace_sequences());
                }
            }
            for (position, _) in arrays {
                *position = stage.words.len();
            }
            for redirect in &mut stage.redirects {
                if let Redirect::File(_, _, paths) | Redirect::Duplicate(_, _, paths) = redirect {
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
                Some(CompoundCommand::Select(compound)) => {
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
                    | CompoundCommand::Coproc { .. }
                    | CompoundCommand::FunctionDefinition { .. }
                    | CompoundCommand::Subshell { .. },
                )
                | None => {}
            }
        }
    }
    commands
}

fn brace_expansion(word: &Word) -> Option<(usize, usize, Vec<Word>)> {
    for (open, character) in word.text.char_indices() {
        if character != '{' || !brace_syntax_allowed(word, open) {
            continue;
        }
        let mut depth = 0;
        let mut commas = Vec::new();
        for (offset, character) in word.text[open + 1..].char_indices() {
            let position = open + 1 + offset;
            if !brace_syntax_allowed(word, position) {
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

fn brace_syntax_allowed(word: &Word, position: usize) -> bool {
    let index = word
        .expansions
        .partition_point(|expansion| expansion.end <= position);
    word.expansions
        .get(index)
        .is_none_or(|expansion| position < expansion.start)
        && word.pattern_literals.binary_search(&position).is_err()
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
        || !alternative.quoted_empty_positions.is_empty()
        || word.quoted_empty_positions.binary_search(&open).is_ok()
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
        empty_field: expansion.empty_field,
    });
    result.drop_if_empty |= expansion.empty_field == EmptyField::Drop;
    result.preserve_empty |= expansion.empty_field == EmptyField::Preserve;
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
    subject_start: usize,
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
    let subject_end = match tokens.next() {
        Some(Token::Reserved(ReservedWord::CaseIn, range)) => range.start,
        Some(_) => return Err(INVALID_CASE),
        None => return Err(INCOMPLETE_CASE),
    };
    let subject_source = source[subject_start..subject_end].trim().to_owned();
    let mut clauses = Vec::new();
    let mut clause_line_starts = Vec::new();
    loop {
        skip_line_breaks(&mut tokens);
        if matches!(tokens.peek(), Some(Token::Reserved(ReservedWord::Esac, _))) {
            tokens.next();
            break;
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
        let body_line = source[body_start..body_end]
            .find(|character: char| !character.is_whitespace())
            .map_or_else(
                || {
                    source[..body_start]
                        .bytes()
                        .filter(|byte| *byte == b'\n')
                        .count()
                        + 1
                },
                |offset| {
                    source[..body_start + offset]
                        .bytes()
                        .filter(|byte| *byte == b'\n')
                        .count()
                        + 1
                },
            );
        clause_line_starts.push(body_line);
        clauses.push(CaseClause {
            patterns,
            commands,
            terminator,
        });
        if closed {
            break;
        }
    }
    Ok(CaseCommand {
        subject,
        subject_source,
        clauses,
        start_line: source[..subject_start]
            .bytes()
            .filter(|byte| *byte == b'\n')
            .count()
            + 1,
        clause_line_starts,
    })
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
    let mut branch_line_starts = Vec::new();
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
        let body_line = source[body_start..body_end]
            .find(|character: char| !character.is_whitespace())
            .map_or_else(
                || {
                    source[..body_start]
                        .bytes()
                        .filter(|byte| *byte == b'\n')
                        .count()
                        + 1
                },
                |offset| {
                    source[..body_start + offset]
                        .bytes()
                        .filter(|byte| *byte == b'\n')
                        .count()
                        + 1
                },
            );
        branch_line_starts.push(body_line);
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

    let fallback_line_start = fallback.as_ref().and_then(|_| {
        delimiters
            .iter()
            .rev()
            .find_map(|(_, word, range)| (*word == ReservedWord::Else).then_some(range.end))
            .map(|body_start| {
                source[body_start..closing.start]
                    .find(|character: char| !character.is_whitespace())
                    .map_or_else(
                        || {
                            source[..body_start]
                                .bytes()
                                .filter(|byte| *byte == b'\n')
                                .count()
                                + 1
                        },
                        |offset| {
                            source[..body_start + offset]
                                .bytes()
                                .filter(|byte| *byte == b'\n')
                                .count()
                                + 1
                        },
                    )
            })
    });
    Ok(IfCommand {
        branches,
        fallback,
        start_line: source[..start.start]
            .bytes()
            .filter(|byte| *byte == b'\n')
            .count()
            + 1,
        branch_line_starts,
        fallback_line_start,
    })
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
    start: Range<usize>,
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
            Some(Token::BraceGroup { body, .. }) if !in_body => {
                brace_body = Some(body);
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

    let (header_tokens, body, line_offset) = if let Some(body) = brace_body {
        let body = parse(&body, allow_newlines, aliases, extglob)?;
        let line = source[..source.find('{').unwrap_or(0) + 1]
            .bytes()
            .filter(|byte| *byte == b'\n')
            .count()
            + 1;
        let end_line = source.bytes().filter(|byte| *byte == b'\n').count() + 1;
        (&header[..], body, end_line.saturating_sub(line))
    } else {
        let Some(Token::Reserved(ReservedWord::Do, do_range)) = header.last() else {
            return Err(MISSING_FOR_DO);
        };
        let body_range = do_range.end..closing.start;
        let body_source = source[body_range.clone()].trim();
        let body = parse(body_source, allow_newlines, aliases, extglob)?;
        let body_start = body_range.start
            + source[body_range.clone()]
                .find(|character: char| !character.is_whitespace())
                .unwrap_or(body_range.len());
        let body_line = source[..body_start]
            .bytes()
            .filter(|byte| *byte == b'\n')
            .count()
            + 1;
        let closing_line = source[..closing.start]
            .bytes()
            .filter(|byte| *byte == b'\n')
            .count()
            + 1;
        (
            &header[..header.len() - 1],
            body,
            closing_line.saturating_sub(body_line),
        )
    };
    let mut header_tokens = header_tokens;
    while header_tokens.last().is_some_and(|token| {
        matches!(
            token,
            Token::Operator(_, Some(Condition::Always)) | Token::LineBreak(_)
        )
    }) {
        header_tokens = &header_tokens[..header_tokens.len() - 1];
    }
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
            line_offset,
            header_line: source[..start.start]
                .bytes()
                .filter(|byte| *byte == b'\n')
                .count()
                + 1,
            body,
        }));
    }
    let Some(Token::Word(variable)) = header.first() else {
        return Err("expected a variable name after 'for'");
    };
    let variable_valid = variable.variable_name().is_some();
    let variable = variable.text.clone();
    let mut trace_words = "\"$@\"".to_owned();
    let words = match header_tokens.get(1) {
        Some(Token::Reserved(ReservedWord::In, range)) => {
            let list = &header_tokens[2..];
            let words_end = header[2..]
                .iter()
                .find_map(|token| match token {
                    Token::Operator(range, _) | Token::Reserved(ReservedWord::Do, range) => {
                        Some(range.start)
                    }
                    Token::LineBreak(position) => Some(*position),
                    _ => None,
                })
                .unwrap_or(range.end);
            trace_words = source[range.end..words_end].trim().to_owned();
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
    let debug_command = header
        .last()
        .and_then(|token| match token {
            Token::Reserved(ReservedWord::Do, range) => Some(range.start),
            _ => None,
        })
        .map(|end| {
            source[start.start..end]
                .trim()
                .trim_end_matches(';')
                .trim_end()
                .to_owned()
        })
        .unwrap_or_else(|| format!("for {variable}"));

    Ok(CompoundCommand::For(ForCommand {
        variable,
        variable_valid,
        words,
        debug_command,
        trace_words,
        line_offset,
        header_line: source[..start.start]
            .bytes()
            .filter(|byte| *byte == b'\n')
            .count()
            + 1,
        body,
    }))
}

fn parse_select(
    source: &str,
    start: Range<usize>,
    tokens: &mut impl Iterator<Item = Token>,
    allow_newlines: bool,
    aliases: &Aliases,
    extglob: bool,
) -> Result<CompoundCommand, &'static str> {
    let compound = parse_for(source, start, tokens, allow_newlines, aliases, extglob)?;
    let CompoundCommand::For(compound) = compound else {
        return Err("invalid select command");
    };
    Ok(CompoundCommand::Select(SelectCommand {
        variable: compound.variable,
        variable_valid: compound.variable_valid,
        words: compound.words,
        body: compound.body,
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
    let line = source[..start.start]
        .bytes()
        .filter(|byte| *byte == b'\n')
        .count()
        + 1;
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
    let end_line = source[..closing.start]
        .bytes()
        .filter(|byte| *byte == b'\n')
        .count()
        + 1;
    Ok(CompoundCommand::While(WhileCommand {
        until,
        line_offset: end_line.saturating_sub(line),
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
    let mode = if arithmetic {
        LexMode::Arithmetic
    } else {
        LexMode::Command
    };
    tokenize_in_mode(source, aliases, extglob_enabled, mode)
}

fn tokenize_with_original(
    source: &mut String,
    original: &mut String,
    aliases: &Aliases,
    extglob_enabled: bool,
) -> Result<Vec<Token>, &'static str> {
    tokenize_in_mode_with_original(
        source,
        aliases,
        extglob_enabled,
        LexMode::Command,
        Some(original),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LexMode {
    ConditionalRegex,
    Command,
    Arithmetic,
    ArraySubscript,
    ArrayElements,
    ArrayKey,
    Parameter,
    QuotedParameter,
    Prompt,
}

fn redirect_variable_end(source: &str) -> Option<usize> {
    let name_start = source.strip_prefix('{')?;
    let name_len = name_start
        .bytes()
        .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
        .count();
    if !valid_variable_name(&name_start[..name_len]) {
        return None;
    }
    let mut end = name_len + 1;
    if source[end..].starts_with('[') {
        end = array_subscript_end(source, end)?;
    }
    let suffix = source[end..].strip_prefix('}')?;
    suffix.starts_with(['<', '>']).then_some(end + 1)
}

fn tokenize_in_mode(
    source: &mut String,
    aliases: &Aliases,
    extglob_enabled: bool,
    mode: LexMode,
) -> Result<Vec<Token>, &'static str> {
    tokenize_in_mode_with_original(source, aliases, extglob_enabled, mode, None)
}

fn tokenize_in_mode_with_original(
    source: &mut String,
    aliases: &Aliases,
    extglob_enabled: bool,
    mode: LexMode,
    mut original: Option<&mut String>,
) -> Result<Vec<Token>, &'static str> {
    let arithmetic = matches!(mode, LexMode::Arithmetic | LexMode::ArraySubscript);
    let conditional_regex = mode == LexMode::ConditionalRegex;
    let array_subscript = mode == LexMode::ArraySubscript;
    let array_elements = mode == LexMode::ArrayElements;
    let array_key = mode == LexMode::ArrayKey;
    let quoted_parameter = mode == LexMode::QuotedParameter;
    let prompt = mode == LexMode::Prompt;
    let mut tokens = Vec::new();
    let mut word = Word::default();
    let mut active_word = false;
    let mut literal_word = true;
    let mut word_start = 0;
    let mut characters = indexed(source, 0).peekable();
    let mut quote = if arithmetic || quoted_parameter || prompt {
        Quote::Double
    } else {
        Quote::Unquoted
    };
    let mut embedded_double_quotes = false;
    let mut quote_start = 0;
    let mut for_header = None;
    let mut cases = CaseLex::default();
    let mut extglob_depth = 0;
    let mut extglob_bracket_depth = 0usize;
    let mut extglob_bracket_first = false;
    let command_syntax = mode == LexMode::Command;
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
            && let Some((end, name, body_start)) = coproc_compound_at(source, position)?
        {
            tokens.push(Token::Coproc {
                name,
                source: source[body_start..end].to_owned(),
                start: position,
                end,
                body_start,
            });
            aliases.operator();
            while characters.peek().is_some_and(|(index, _)| *index < end) {
                characters.next();
            }
            continue;
        }
        if command_syntax
            && !active_word
            && quote == Quote::Unquoted
            && aliases.command_position
            && let Some(rest) = source[position..].strip_prefix("coproc")
            && rest.chars().next().is_none_or(|character| {
                character.is_whitespace() || matches!(character, ';' | '|' | '&')
            })
        {
            let mut body_start = position + "coproc".len();
            while source[body_start..].starts_with([' ', '\t']) {
                body_start += 1;
            }
            tokens.push(Token::CoprocPrefix(body_start));
            aliases.operator();
            while characters
                .peek()
                .is_some_and(|(index, _)| *index < body_start)
            {
                characters.next();
            }
            continue;
        }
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
            && let Some((name, append)) = word
                .text
                .strip_suffix('=')
                .map(|left| (left.strip_suffix('+').unwrap_or(left), left.ends_with('+')))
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
                    word.append_word(&value.word);
                }
                word.text.push(')');
                literal_word = false;
            } else {
                tokens.push(Token::ArrayAssignment(ArrayAssignment {
                    name: name.to_owned(),
                    values,
                    append,
                }));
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
            tokens.push(Token::FunctionDefinition {
                name,
                body,
                start: position,
                end,
            });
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
            tokens.push(Token::BraceGroup {
                body,
                start: position,
                end,
            });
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
            tokens.push(Token::BraceGroup {
                body,
                start: position,
                end,
            });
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
            && let Ok(end) = arithmetic_command_end(source, position + 2)
        {
            let expression = source[position + 2..end].trim_start().to_owned();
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
        {
            let (end, body) = parenthesized_group_at(source, position)?;
            aliases.operator();
            tokens.push(Token::Subshell {
                body,
                start: position,
            });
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
            && let Some((end, append)) = indexed_assignment_subscript_end(source, position)
        {
            let end = end + if append { 2 } else { 1 };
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
            && extglob_bracket_depth == 0
            && next.is_none_or(|(_, character)| {
                matches!(character, ' ' | '\t' | '\n')
                    || matches!(character, ';' | '|' | '&' | '<' | '>' | '(' | ')')
            });
        let descriptor = active_word
            && literal_word
            && !aliases.redirect_target
            && next.is_some_and(|(_, character)| matches!(character, '<' | '>'))
            && (word.text.parse::<u32>().is_ok()
                || command_syntax && redirect_variable_end(&source[word_start..]).is_some());
        if active_word
            && quote == Quote::Unquoted
            && boundary
            && !descriptor
            && !array_key
            && !conditional_regex
        {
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
                        "select" => Some(ReservedWord::Select),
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
                    ReservedWord::For | ReservedWord::Select => Some(0),
                    ReservedWord::In => Some(2),
                    ReservedWord::Do => None,
                    _ => for_header,
                };
                aliases.operator();
                if matches!(
                    reserved,
                    ReservedWord::For
                        | ReservedWord::Select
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
                    if let Some(original) = original.as_deref_mut() {
                        original.replace_range(word_start..position, value);
                    }
                    source.replace_range(word_start..position, value);
                    characters = indexed(source, word_start).peekable();
                    word = Word::default();
                    active_word = false;
                    literal_word = true;
                    continue;
                }
                if array_elements {
                    tokens.push(Token::ArrayElement(ArrayInitializerWord {
                        word: std::mem::take(&mut word),
                        source: source[word_start..position].to_owned(),
                    }));
                } else {
                    tokens.push(Token::Word(std::mem::take(&mut word)));
                }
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
        if command_syntax
            && !active_word
            && quote == Quote::Unquoted
            && !aliases.redirect_target
            && let Some(length) = redirect_variable_end(&source[position..])
        {
            let end = position + length;
            word.text.push_str(&source[position..end]);
            active_word = true;
            while characters
                .peek()
                .is_some_and(|(position, _)| *position < end)
            {
                characters.next();
            }
            continue;
        }
        match (quote, character) {
            (
                Quote::Unquoted,
                ' ' | '\t' | '\n' | ';' | '|' | '&' | '<' | '>' | '(' | ')' | '#',
            ) if conditional_regex => {
                word.push_pattern_character(character, false);
                active_word = true;
                literal_word = false;
            }
            (
                Quote::Unquoted,
                ' ' | '\t' | '\n' | ';' | '|' | '&' | '<' | '>' | '(' | ')' | '#',
            ) if array_key => {
                word.push_pattern_character(character, true);
                active_word = true;
            }
            (Quote::Double, '"') if arithmetic => {}
            (Quote::Double, '"') if prompt => {
                word.push_pattern_character(character, true);
                active_word = true;
            }
            (Quote::Double, '"') if quoted_parameter => {
                embedded_double_quotes = !embedded_double_quotes;
            }
            (Quote::Single, '\'') | (Quote::Double, '"') => {
                if word.text.len() == quote_start {
                    word.quoted_empty_positions.push(quote_start);
                }
                word.quoted_expansion_in_region = false;
                quote = Quote::Unquoted;
            }
            (Quote::Unquoted, '\'') => {
                quote = Quote::Single;
                quote_start = word.text.len();
                active_word = true;
                literal_word = false;
            }
            (Quote::Unquoted, '"') => {
                quote = Quote::Double;
                quote_start = word.text.len();
                active_word = true;
                literal_word = false;
            }
            (Quote::Unquoted, '[')
                if extglob_depth > 0
                    && source[position + 1..]
                        .split('\n')
                        .next()
                        .is_some_and(|rest| rest.contains(']')) =>
            {
                word.push_pattern_character('[', false);
                extglob_bracket_depth = 1;
                extglob_bracket_first = true;
                literal_word = false;
            }
            (Quote::Unquoted, character) if extglob_depth > 0 && extglob_bracket_depth > 0 => {
                if extglob_bracket_first && matches!(character, '!' | '^') {
                } else if extglob_bracket_first && character == ']' {
                    extglob_bracket_first = false;
                } else if character == '[' {
                    extglob_bracket_first = false;
                    if characters
                        .peek()
                        .is_some_and(|(_, next)| matches!(next, ':' | '.' | '='))
                    {
                        extglob_bracket_depth += 1;
                    }
                } else if character == ']' {
                    extglob_bracket_first = false;
                    extglob_bracket_depth -= 1;
                } else {
                    extglob_bracket_first = false;
                }
                word.push_pattern_character(character, false);
                literal_word = false;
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
                    '|' if characters.next_if(|(_, next)| *next == '&').is_some() => {
                        tokens.push(Token::PipeAnd(position..position + 2));
                    }
                    '&' if characters.next_if(|(_, next)| *next == '&').is_some() => {
                        tokens.push(Token::Operator(
                            position..position + 2,
                            Some(Condition::OnSuccess),
                        ));
                    }
                    '&' if characters.peek().is_some_and(|(_, next)| *next == '>') => {
                        characters.next();
                        let mode = if characters.next_if(|(_, next)| *next == '>').is_some() {
                            RedirectFile::Append
                        } else {
                            RedirectFile::Output
                        };
                        tokens.push(Token::AllOutput(mode));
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
            (Quote::Unquoted, '#') if !active_word && mode != LexMode::Parameter => {
                while characters.peek().is_some_and(|(_, next)| *next != '\n') {
                    characters.next();
                }
            }
            (Quote::Unquoted, '<') if characters.peek().is_some_and(|(_, next)| *next == '(') => {
                characters.next();
                let begin = characters
                    .peek()
                    .map_or(source.len(), |(position, _)| *position);
                let end = command_substitution_end(source, &mut characters, 1)?;
                record_expansion(
                    &mut word,
                    "<(...)",
                    ExpansionKind::ProcessSubstitution {
                        source: source[begin..end].to_owned(),
                        input: true,
                    },
                    quote,
                );
                if let Some(expansion) = word.expansions.last_mut() {
                    expansion.expand_globs = false;
                    expansion.split_fields = false;
                    expansion.empty_field = EmptyField::Preserve;
                }
                active_word = true;
                literal_word = false;
            }
            (Quote::Unquoted, '>') if characters.peek().is_some_and(|(_, next)| *next == '(') => {
                characters.next();
                let begin = characters
                    .peek()
                    .map_or(source.len(), |(position, _)| *position);
                let end = command_substitution_end(source, &mut characters, 1)?;
                record_expansion(
                    &mut word,
                    ">(...)",
                    ExpansionKind::ProcessSubstitution {
                        source: source[begin..end].to_owned(),
                        input: false,
                    },
                    quote,
                );
                if let Some(expansion) = word.expansions.last_mut() {
                    expansion.expand_globs = false;
                    expansion.split_fields = false;
                    expansion.empty_field = EmptyField::Preserve;
                }
                active_word = true;
                literal_word = false;
            }
            (Quote::Unquoted, '<' | '>') => {
                let fd = if descriptor {
                    let text = std::mem::take(&mut word).text;
                    if let Some(name) = text
                        .strip_prefix('{')
                        .and_then(|name| name.strip_suffix('}'))
                    {
                        RedirectFd::Variable(name.to_owned())
                    } else {
                        RedirectFd::Number(
                            text.parse()
                                .map_err(|_| "unsupported redirection descriptor")?,
                        )
                    }
                } else {
                    RedirectFd::Number(u32::from(character == '>'))
                };
                active_word = false;
                literal_word = true;
                let token = match (character, characters.peek().map(|(_, next)| *next)) {
                    ('>' | '<', Some('&')) => {
                        characters.next();
                        Token::Duplicate(fd, character == '>')
                    }
                    ('>', Some('>')) => {
                        characters.next();
                        Token::File(fd, RedirectFile::Append)
                    }
                    ('<', Some('<')) => {
                        characters.next();
                        if characters.next_if(|(_, next)| *next == '<').is_some() {
                            Token::HereStringStart(fd)
                        } else {
                            characters.next_if(|(_, next)| *next == '-');
                            Token::HereDocumentStart(fd)
                        }
                    }
                    ('>', Some('|')) => {
                        characters.next();
                        Token::File(fd, RedirectFile::Clobber)
                    }
                    ('<', Some('>')) => {
                        characters.next();
                        Token::File(fd, RedirectFile::ReadWrite)
                    }
                    ('>', _) => Token::File(fd, RedirectFile::Output),
                    _ => Token::File(fd, RedirectFile::Input),
                };
                aliases.redirect_target = matches!(
                    token,
                    Token::File(_, _)
                        | Token::AllOutput(_)
                        | Token::Duplicate(_, _)
                        | Token::HereDocumentStart(_)
                        | Token::HereStringStart(_)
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
                    if quote == Quote::Unquoted {
                        word.push_pattern_character('\\', true);
                        active_word = true;
                        literal_word = false;
                        continue;
                    }
                    return Err("unfinished escape");
                };
                if escapes(quote, next)
                    || quoted_parameter && (embedded_double_quotes || next == '}')
                {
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
                let (_, mut command) = backquoted_command(&mut characters)?;
                if quote == Quote::Double {
                    command = command.replace("\\\"", "\"");
                }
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
                    let open = characters
                        .peek()
                        .map_or(source.len(), |(position, _)| *position);
                    let arithmetic = characters.peek().is_some_and(|(_, next)| *next == '(')
                        && source[open + 1..].starts_with('(');
                    let (end, kind) = if arithmetic {
                        let arithmetic_end =
                            substitution_end(source, &mut indexed(source, open + 2).peekable(), 1)
                                .ok()
                                .filter(|end| {
                                    source
                                        .get(end.saturating_add(1)..)
                                        .is_some_and(|rest| rest.starts_with(')'))
                                });
                        if let Some(end) = arithmetic_end {
                            (
                                end + 2,
                                ExpansionKind::Arithmetic(source[open + 2..end].to_owned()),
                            )
                        } else {
                            let end = command_substitution_end(
                                source,
                                &mut indexed(source, open + 1).peekable(),
                                1,
                            )?;
                            (
                                end + 1,
                                ExpansionKind::Command(source[open + 1..end].to_owned()),
                            )
                        }
                    } else {
                        let end = command_substitution_end(
                            source,
                            &mut indexed(source, open + 1).peekable(),
                            1,
                        )?;
                        (
                            end + 1,
                            ExpansionKind::Command(source[open + 1..end].to_owned()),
                        )
                    };
                    while characters
                        .peek()
                        .is_some_and(|(position, _)| *position < end)
                    {
                        characters.next();
                    }
                    record_expansion(&mut word, "$()", kind, quote);
                    active_word = true;
                    literal_word = false;
                    continue;
                }
                if next == '[' {
                    let begin = characters.next().unwrap().0 + 1;
                    let end = old_arithmetic_substitution_end(&mut characters)?;
                    record_expansion(
                        &mut word,
                        "$[]",
                        ExpansionKind::Arithmetic(source[begin..end].to_owned()),
                        quote,
                    );
                    active_word = true;
                    literal_word = false;
                    continue;
                }
                if next == '\''
                    && (quote == Quote::Unquoted
                        || arithmetic
                        || quoted_parameter && !embedded_double_quotes && parser_extquote())
                {
                    characters.next();
                    ansi_c_quoted_characters(&mut characters, &mut word)?;
                    word.preserve_empty = true;
                    active_word = true;
                    literal_word = false;
                    continue;
                }
                if next == '"'
                    && (quote == Quote::Unquoted
                        || quoted_parameter && !embedded_double_quotes && parser_extquote())
                {
                    characters.next();
                    quote = Quote::Double;
                    quote_start = word.text.len();
                    active_word = true;
                    literal_word = false;
                    word.preserve_empty = true;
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
                    let begin = characters.next().unwrap().0 + 1;
                    let end = parameter_expansion_end(source, &mut characters, 1, quote)?;
                    let parameter = &source[begin..end];
                    if parameter == "!" {
                        record_expansion(
                            &mut word,
                            "${!}",
                            ExpansionKind::LastBackgroundPid,
                            quote,
                        );
                        active_word = true;
                        literal_word = false;
                        continue;
                    }
                    if invalid_length_substitution(parameter) {
                        record_expansion(
                            &mut word,
                            &format!("${{{parameter}}}"),
                            ExpansionKind::BadSubstitution(format!(
                                "${{{parameter}}}: bad substitution"
                            )),
                            quote,
                        );
                        active_word = true;
                        literal_word = false;
                        continue;
                    }
                    if invalid_assignment_substitution(parameter) {
                        let name = parameter
                            .split_once(['=', ':'])
                            .map_or(parameter, |(name, _)| name);
                        record_expansion(
                            &mut word,
                            &format!("${{{parameter}}}"),
                            ExpansionKind::BadSubstitution(format!(
                                "${name}: cannot assign in this way"
                            )),
                            quote,
                        );
                        active_word = true;
                        literal_word = false;
                        continue;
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
                    if let Some(rest) = parameter.strip_prefix('!')
                        && let Some(selector) = rest.chars().last()
                        && matches!(selector, '@' | '*')
                    {
                        let prefix = &rest[..rest.len() - selector.len_utf8()];
                        if !prefix.is_empty() && valid_variable_name(prefix) {
                            record_list_expansion(
                                &mut word,
                                &format!("${{{parameter}}}"),
                                ExpansionKind::VariableNames {
                                    prefix: prefix.to_owned(),
                                    joined: selector == '*',
                                },
                                quote,
                                selector == '@',
                            );
                            active_word = true;
                            literal_word = false;
                            continue;
                        }
                    }
                    if let Some(name) = parameter.strip_prefix('!')
                        && is_indirect_parameter_name(name)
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
                    if let Some((name, selector)) = array_parameter(parameter) {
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
                    if let Some((base, selector)) = parameter.rsplit_once('@')
                        && !base.is_empty()
                        && matches!(selector, "A" | "E" | "P" | "Q" | "a")
                        && (array_parameter(base).is_some()
                            || valid_variable_name(base)
                            || is_positional_parameter(base)
                            || matches!(base, "@" | "*")
                            || matches!(base, "?" | "$" | "#" | "-"))
                    {
                        record_expansion(
                            &mut word,
                            &format!("${{{parameter}}}"),
                            ExpansionKind::QuoteTransform {
                                name: base.to_owned(),
                                selector: selector.to_owned(),
                            },
                            quote,
                        );
                        active_word = true;
                        literal_word = false;
                        continue;
                    }
                    if let Some(mut substring) = parameter_substring(parameter)? {
                        substring.join_with_space = arithmetic && substring.is_positional_list();
                        let preserves_boundaries = !arithmetic
                            && (substring.name == "@"
                                || substring.array_list().is_some_and(|(_, at)| at));
                        record_list_expansion(
                            &mut word,
                            &format!("${{{parameter}}}"),
                            ExpansionKind::Substring(Box::new(substring)),
                            quote,
                            preserves_boundaries,
                        );
                        active_word = true;
                        literal_word = false;
                        continue;
                    }
                    if let Some(pattern_removal) =
                        parameter_pattern_removal(parameter, aliases.aliases, extglob_enabled)?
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
                        parameter_pattern_replacement(parameter, aliases.aliases, extglob_enabled)?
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
                    if let Some(modification) =
                        parameter_case_modification(parameter, aliases.aliases, extglob_enabled)?
                    {
                        let list_at = pattern_list_at(&modification.name);
                        record_list_expansion(
                            &mut word,
                            &format!("${{{parameter}}}"),
                            ExpansionKind::CaseModification(Box::new(modification)),
                            quote,
                            list_at,
                        );
                        active_word = true;
                        literal_word = false;
                        continue;
                    }
                    if let Some(parameter_expansion) =
                        parameter_default(parameter, aliases.aliases, extglob_enabled, quote)?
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
                    } else if is_positional_parameter(name) {
                        let index = name.parse().unwrap_or(usize::MAX);
                        record_expansion(
                            &mut word,
                            &format!("${{{name}}}"),
                            ExpansionKind::Positional(index),
                            quote,
                        );
                    } else if valid_variable_name(name) || name == "-" {
                        record_expansion(
                            &mut word,
                            &format!("${{{name}}}"),
                            ExpansionKind::Variable(name.to_owned()),
                            quote,
                        );
                    } else {
                        record_expansion(
                            &mut word,
                            &format!("${{{name}}}"),
                            ExpansionKind::BadSubstitution(format!(
                                "${{{name}}}: bad substitution"
                            )),
                            quote,
                        );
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
                if !active_word && {
                    let rest = &source[position + 1..];
                    (rest.starts_with('-') || rest.starts_with('+'))
                        && rest[1..].chars().next().is_none_or(|next| {
                            matches!(
                                next,
                                '/' | ':' | ' ' | '\t' | '\n' | ';' | '|' | '&' | '<' | '>' | ')'
                            )
                        })
                } =>
            {
                let sign = characters.next().unwrap().1;
                let name = if sign == '-' { "OLDPWD" } else { "PWD" };
                record_expansion(
                    &mut word,
                    &format!("~{sign}"),
                    ExpansionKind::Variable(name.to_owned()),
                    quote,
                );
                active_word = true;
                literal_word = false;
            }
            (Quote::Unquoted, '~')
                if !active_word && {
                    let rest = &source[position + 1..];
                    let offset = usize::from(rest.starts_with('+') || rest.starts_with('-'));
                    {
                        let digits = &rest[offset..];
                        let digit_end = digits
                            .char_indices()
                            .take_while(|(_, character)| character.is_ascii_digit())
                            .last()
                            .map_or(0, |(index, character)| index + character.len_utf8());
                        digit_end > 0
                            && digits[digit_end..].chars().next().is_none_or(|next| {
                                matches!(
                                    next,
                                    '/' | ':'
                                        | ' '
                                        | '\t'
                                        | '\n'
                                        | ';'
                                        | '|'
                                        | '&'
                                        | '<'
                                        | '>'
                                        | ')'
                                )
                            })
                    }
                } =>
            {
                let mut sign = None;
                if characters
                    .peek()
                    .is_some_and(|(_, character)| matches!(character, '+' | '-'))
                {
                    sign = Some(characters.next().unwrap().1);
                }
                let mut digits = String::new();
                while characters
                    .peek()
                    .is_some_and(|(_, character)| character.is_ascii_digit())
                {
                    digits.push(characters.next().unwrap().1);
                }
                let index = digits.parse::<usize>().unwrap_or(0);
                let from_end = sign == Some('-');
                let marker = format!("~{}{}", sign.unwrap_or(' '), digits).replace("~ ", "~");
                record_expansion(
                    &mut word,
                    &marker,
                    ExpansionKind::DirectoryStack {
                        from_end,
                        index,
                        marker: marker.clone(),
                    },
                    quote,
                );
                active_word = true;
                literal_word = false;
            }
            (Quote::Unquoted, '~') | (Quote::Double, '~')
                if (quote == Quote::Unquoted || array_subscript)
                    && (!arithmetic || array_subscript)
                    && characters.peek().is_none_or(|(_, next)| {
                        matches!(
                            next,
                            '/' | ':' | ' ' | '\t' | '\n' | ';' | '|' | '&' | '<' | '>' | ')'
                        )
                    }) =>
            {
                let assignment_position = (active_word && (command_syntax || array_elements))
                    .then(|| {
                        assignment_tilde_position(
                            &word,
                            &source[word_start..position],
                            array_elements,
                        )
                    })
                    .flatten();
                if !active_word || assignment_position.is_some() {
                    append_home(&mut word, assignment_position.unwrap_or(false));
                    literal_word = false;
                } else {
                    word.push_pattern_character('~', quote != Quote::Unquoted);
                }
                active_word = true;
            }
            (_, character) => {
                word.push_pattern_character(character, quote != Quote::Unquoted);
                active_word = true;
            }
        }
    }
    if (array_key || conditional_regex) && quote != Quote::Unquoted {
        return Err("unterminated quote");
    }
    if arithmetic || quoted_parameter || array_key || prompt || conditional_regex {
        tokens.push(Token::Word(word));
    } else if quote != Quote::Unquoted {
        return Err("unterminated quote");
    }
    Ok(tokens)
}

fn conditional_command_at(
    source: &str,
    start: usize,
    _extglob_enabled: bool,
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
                cursor = command_substitution_end(
                    source,
                    &mut indexed(source, cursor + 1).peekable(),
                    1,
                )? + 1;
            }
            (Quote::Unquoted | Quote::Double, '$') if source[cursor..].starts_with('{') => {
                parameter_depth += 1;
            }
            (Quote::Unquoted | Quote::Double, '}') if parameter_depth > 0 => parameter_depth -= 1,
            (Quote::Unquoted | Quote::Double, '`') => {
                (cursor, _) = backquoted_command(&mut indexed(source, cursor).peekable())?;
            }
            _ => {}
        }
    }
    let Some((close_start, end)) = close else {
        return Err("expected ']]'");
    };
    let body = source[start + 2..close_start].trim();
    let tokens = conditional_tokens(body, true)?;
    Ok(Some((end, ConditionalCommand { tokens })))
}

fn conditional_tokens(
    source: &str,
    extglob_enabled: bool,
) -> Result<Vec<ConditionalToken>, &'static str> {
    let (mut source, patterns) = conditional_regex_words(source)?;
    conditional_tokens_prepared(&mut source, extglob_enabled, &patterns)
}

fn conditional_tokens_prepared(
    source: &mut String,
    extglob_enabled: bool,
    patterns: &[(String, Word)],
) -> Result<Vec<ConditionalToken>, &'static str> {
    let tokens = tokenize(source, &Aliases::default(), false, extglob_enabled)?;
    let mut converted = Vec::with_capacity(tokens.len());
    for token in tokens {
        match token {
            Token::Word(word) => {
                let word = patterns
                    .iter()
                    .find(|(marker, _)| *marker == word.text)
                    .map_or(word, |(_, pattern)| pattern.clone());
                converted.push(ConditionalToken::Word(word));
            }
            Token::Subshell { mut body, .. } => {
                converted.push(ConditionalToken::Group(conditional_tokens_prepared(
                    &mut body,
                    extglob_enabled,
                    patterns,
                )?));
            }
            Token::Negate => converted.push(ConditionalToken::Not),
            Token::Operator(_, Some(Condition::OnSuccess)) => {
                converted.push(ConditionalToken::And);
            }
            Token::Operator(_, Some(Condition::OnFailure)) => {
                converted.push(ConditionalToken::Or);
            }
            Token::File(_, RedirectFile::Input) => {
                converted.push(ConditionalToken::Less);
            }
            Token::File(_, RedirectFile::Output) => {
                converted.push(ConditionalToken::Greater);
            }
            Token::File(
                _,
                RedirectFile::ReadWrite | RedirectFile::Clobber | RedirectFile::Append,
            )
            | Token::AllOutput(_) => return Err("unsupported conditional expression"),
            Token::LineBreak(_) => {}
            _ => return Err("unsupported conditional expression"),
        }
    }
    Ok(converted)
}

type ConditionalRegexWords = (String, Vec<(String, Word)>);

fn conditional_regex_words(source: &str) -> Result<ConditionalRegexWords, &'static str> {
    let mut rewritten = String::new();
    let mut patterns = Vec::new();
    let mut cursor = 0;
    let mut copied = 0;
    let mut quote = Quote::Unquoted;
    let mut escaped = false;
    while let Some(character) = source[cursor..].chars().next() {
        let position = cursor;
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
                cursor = command_substitution_end(
                    source,
                    &mut indexed(source, cursor + 1).peekable(),
                    1,
                )? + 1;
            }
            (Quote::Unquoted | Quote::Double, '$') if source[cursor..].starts_with('{') => {
                cursor = parameter_expansion_end(
                    source,
                    &mut indexed(source, cursor + 1).peekable(),
                    1,
                    quote,
                )? + 1;
            }
            (Quote::Unquoted | Quote::Double, '`') => {
                (cursor, _) = backquoted_command(&mut indexed(source, cursor).peekable())?;
            }
            (Quote::Unquoted, '=')
                if source[position..].starts_with("=~")
                    && source[..position]
                        .chars()
                        .next_back()
                        .is_some_and(char::is_whitespace)
                    && source[position + 2..]
                        .chars()
                        .next()
                        .is_some_and(char::is_whitespace) =>
            {
                let mut start = position + 2;
                while source[start..].starts_with([' ', '\t', '\n']) {
                    start += 1;
                }
                let end = conditional_regex_end(source, start)?;
                if start == end {
                    continue;
                }
                let mut regex_source = source[start..end].to_owned();
                let mut tokens = tokenize_in_mode(
                    &mut regex_source,
                    &Aliases::default(),
                    false,
                    LexMode::ConditionalRegex,
                )?;
                let Some(Token::Word(pattern)) = tokens.pop() else {
                    return Err("invalid conditional regular expression");
                };
                if !tokens.is_empty() {
                    return Err("invalid conditional regular expression");
                }
                let mut marker = format!("__WBASH_CONDITIONAL_REGEX_{}__", patterns.len());
                while source.contains(&marker) {
                    marker.push('_');
                }
                rewritten.push_str(&source[copied..start]);
                rewritten.push_str(&marker);
                patterns.push((marker, pattern));
                copied = end;
                cursor = end;
            }
            _ => {}
        }
    }
    rewritten.push_str(&source[copied..]);
    Ok((rewritten, patterns))
}

fn conditional_regex_end(source: &str, start: usize) -> Result<usize, &'static str> {
    let mut cursor = start;
    let mut depth = 0usize;
    let mut bracket = false;
    let mut quote = Quote::Unquoted;
    let mut escaped = false;
    while let Some(character) = source[cursor..].chars().next() {
        let position = cursor;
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
                cursor = command_substitution_end(
                    source,
                    &mut indexed(source, cursor + 1).peekable(),
                    1,
                )? + 1;
            }
            (Quote::Unquoted | Quote::Double, '$') if source[cursor..].starts_with('{') => {
                cursor = parameter_expansion_end(
                    source,
                    &mut indexed(source, cursor + 1).peekable(),
                    1,
                    quote,
                )? + 1;
            }
            (Quote::Unquoted | Quote::Double, '`') => {
                (cursor, _) = backquoted_command(&mut indexed(source, cursor).peekable())?;
            }
            (Quote::Unquoted, '[') => bracket = true,
            (Quote::Unquoted, ']') => bracket = false,
            (Quote::Unquoted, '(') if !bracket => depth += 1,
            (Quote::Unquoted, ')') if !bracket && depth > 0 => depth -= 1,
            (Quote::Unquoted, ')') if !bracket => return Ok(position),
            (Quote::Unquoted, character) if character.is_whitespace() && depth == 0 => {
                return Ok(position);
            }
            _ => {}
        }
    }
    Ok(cursor)
}

fn coproc_compound_at(
    source: &str,
    start: usize,
) -> Result<Option<(usize, String, usize)>, &'static str> {
    let Some(rest) = source[start..].strip_prefix("coproc") else {
        return Ok(None);
    };
    if !rest.starts_with([' ', '\t']) {
        return Ok(None);
    }
    let mut cursor = start + "coproc".len();
    while source[cursor..].starts_with([' ', '\t']) {
        cursor += 1;
    }
    let mut name = "COPROC".to_owned();
    if !source[cursor..].starts_with(['{', '(']) {
        let name_start = cursor;
        while source[cursor..]
            .chars()
            .next()
            .is_some_and(|character| !character.is_whitespace() && !matches!(character, '{' | '('))
        {
            cursor += 1;
        }
        if cursor == name_start {
            return Ok(None);
        }
        name = source[name_start..cursor].to_owned();
        if !source[cursor..].starts_with([' ', '\t']) {
            return Ok(None);
        }
        while source[cursor..].starts_with([' ', '\t']) {
            cursor += 1;
        }
    }
    let end = if source[cursor..].starts_with('{') {
        brace_group_at(source, cursor)?.0
    } else if source[cursor..].starts_with('(') {
        parenthesized_group_at(source, cursor)?.0
    } else {
        return Ok(None);
    };
    Ok(Some((end, name, cursor)))
}

pub(crate) fn valid_exported_function_name(name: &str) -> bool {
    let mut characters = name.chars();
    characters
        .next()
        .is_some_and(|first| first == '_' || first.is_ascii_alphabetic())
        && characters.all(|character| {
            character == '_'
                || character == '-'
                || character == '.'
                || character == '%'
                || character.is_ascii_alphanumeric()
        })
}

pub(crate) fn parse_exported_function(name: &str, value: &str) -> Option<(String, String)> {
    if !valid_exported_function_name(name) || !value.starts_with("() ") {
        return None;
    }
    let source = format!("{name}{value}");
    let mut pipelines = script_commands_with_extglob(&source, false).ok()?;
    if pipelines.len() != 1 {
        return None;
    }
    let pipeline = pipelines.pop()?;
    if pipeline.background || pipeline.inverted || pipeline.stages.len() != 1 {
        return None;
    }
    let stage = pipeline.stages.into_iter().next()?;
    if !stage.redirects.is_empty()
        || !stage.words.is_empty()
        || !stage.prefix_assignments.is_empty()
    {
        return None;
    }
    match stage.compound? {
        CompoundCommand::FunctionDefinition {
            name: parsed,
            body,
            redirects,
        } if parsed == name => Some((body, redirects)),
        _ => None,
    }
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
    let name = if function_keyword {
        while let Some(character) = source[cursor..].chars().next()
            && !matches!(character, ' ' | '\t' | '\n' | '(')
        {
            cursor += character.len_utf8();
        }
        if cursor == name_start {
            return Err("invalid function name");
        }
        source[name_start..cursor].to_owned()
    } else {
        let Some(first) = source[cursor..].chars().next() else {
            return Ok(None);
        };
        if !(first == '_' || first.is_ascii_alphabetic()) {
            return Ok(None);
        }
        cursor += first.len_utf8();
        while let Some(character) = source[cursor..].chars().next()
            && (character == '_'
                || character == '-'
                || character == '.'
                || character == '%'
                || character.is_ascii_alphanumeric())
        {
            cursor += character.len_utf8();
        }
        source[name_start..cursor].to_owned()
    };
    while source[cursor..].starts_with([' ', '\t', '\n']) {
        let Some(character) = source[cursor..].chars().next() else {
            return Err(INCOMPLETE_COMPOUND_COMMAND);
        };
        cursor += character.len_utf8();
    }
    if source[cursor..].starts_with("()") {
        cursor += 2;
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
        if source[cursor..].starts_with("((") {
            let end = arithmetic_command_end(source, compound_start + 2)? + 2;
            return Ok(Some((end, name, source[compound_start..end].to_owned())));
        }
        if source[cursor..].starts_with('(') {
            let (end, _) = parenthesized_group_at(source, compound_start)?;
            return Ok(Some((end, name, source[compound_start..end].to_owned())));
        }
        if function_keyword {
            let mut body_source = source[compound_start..].to_owned();
            let _prepared = prepare_here_documents(&mut body_source)?;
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
                cursor = command_substitution_end(
                    source,
                    &mut indexed(source, cursor + 1).peekable(),
                    1,
                )? + 1;
                word_start = false;
            }
            (Quote::Unquoted | Quote::Double, '$') if source[cursor..].starts_with('{') => {
                cursor = parameter_expansion_end(
                    source,
                    &mut indexed(source, cursor + 1).peekable(),
                    1,
                    quote,
                )? + 1;
                word_start = false;
            }
            (Quote::Unquoted, '{') => {
                brace_depth += 1;
                word_start = true;
            }
            (Quote::Unquoted, '}') => {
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
            (Quote::Unquoted | Quote::Double, '$') if source[cursor..].starts_with('{') => {
                cursor = parameter_expansion_end(
                    source,
                    &mut indexed(source, cursor + 1).peekable(),
                    1,
                    quote,
                )? + 1;
                word_start = false;
            }
            (Quote::Unquoted | Quote::Double, '$') if source[cursor..].starts_with('(') => {
                cursor = command_substitution_end(
                    source,
                    &mut indexed(source, cursor + 1).peekable(),
                    1,
                )? + 1;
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
    Ok((end, body.to_owned()))
}

pub(crate) fn is_complete_subshell(source: &str) -> bool {
    let mut source = source.trim().to_owned();
    source.starts_with('(')
        && prepare_here_documents(&mut source).is_ok()
        && parenthesized_body(&source, 0, false).is_ok_and(|(end, _)| end == source.len())
}

pub(crate) fn compound_redirect_source<'source>(
    source: &'source str,
    closing: &str,
) -> Option<&'source str> {
    let end = match closing {
        "}" if source.starts_with('{') => brace_group_at(source, 0).ok()?.0,
        ")" if source.starts_with('(') => parenthesized_group_at(source, 0).ok()?.0,
        "fi" | "done" | "esac" => source.rmatch_indices(closing).find_map(|(start, _)| {
            let before = &source[..start];
            let after = source[start + closing.len()..].trim_start();
            (before.ends_with(char::is_whitespace)
                && after.starts_with(|character: char| {
                    matches!(character, '<' | '>' | '{') || character.is_ascii_digit()
                }))
            .then_some(start + closing.len())
        })?,
        _ => return None,
    };
    let suffix = source[end..].trim();
    (!suffix.is_empty()).then_some(suffix)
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
        false,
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
) -> Result<Option<Vec<ArrayInitializerWord>>, &'static str> {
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
) -> Result<Vec<ArrayInitializerWord>, &'static str> {
    tokenize_in_mode(
        &mut source,
        aliases,
        extglob_enabled,
        LexMode::ArrayElements,
    )?
    .into_iter()
    .filter(|token| !matches!(token, Token::LineBreak(_)))
    .map(|token| match token {
        Token::ArrayElement(element) => Ok(element),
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

pub(crate) fn decode_ansi_c_quote(source: &str) -> Option<(String, usize)> {
    let mut characters = source.char_indices().peekable();
    let mut word = Word::default();
    ansi_c_quoted_characters(&mut characters, &mut word).ok()?;
    let consumed = characters.peek().map_or(source.len(), |(index, _)| *index);
    Some((word.text, consumed))
}

fn ansi_c_quoted_characters(
    characters: &mut Peekable<impl Iterator<Item = (usize, char)>>,
    word: &mut Word,
) -> Result<(), &'static str> {
    let start = word.text.len();
    loop {
        let Some((_, character)) = characters.next() else {
            return Err("unterminated ANSI-C quote");
        };
        match character {
            '\'' => {
                if let Some(offset) = word.text[start..].find('\0') {
                    let end = start + offset;
                    word.text.truncate(end);
                    word.pattern_literals.retain(|&position| position < end);
                    word.expansions.retain(|expansion| expansion.end <= end);
                }
                if word.text.len() == start {
                    word.quoted_empty_positions.push(start);
                }
                return Ok(());
            }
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
                        if control == '\\' {
                            characters.next_if(|(_, next)| *next == '\\');
                        }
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
                        word.push_pattern_character(shell_text::byte_character(value as u8), true);
                    }
                    'x' => {
                        let mut value = 0u32;
                        if characters.next_if(|(_, next)| *next == '{').is_some() {
                            while let Some((_, next)) =
                                characters.next_if(|(_, next)| next.is_ascii_hexdigit())
                            {
                                value = value
                                    .wrapping_mul(16)
                                    .wrapping_add(next.to_digit(16).unwrap());
                            }
                            characters.next_if(|(_, next)| *next == '}');
                            word.push_pattern_character(
                                shell_text::byte_character(value as u8),
                                true,
                            );
                        } else {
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
                                    shell_text::byte_character(value as u8),
                                    true,
                                );
                            }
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

pub(crate) fn prompt_word(source: &str) -> io::Result<Word> {
    let mut tokens = tokenize_in_mode(
        &mut source.to_owned(),
        &Aliases::default(),
        false,
        LexMode::Prompt,
    )
    .map_err(io::Error::other)?;
    match tokens.pop() {
        Some(Token::Word(word)) if tokens.is_empty() => Ok(word),
        _ => Err(io::Error::other("invalid prompt expansion")),
    }
}

pub(crate) fn array_subscript_word(source: &str) -> io::Result<Word> {
    let mut input = source.to_owned();
    let mut tokens = tokenize_in_mode(
        &mut input,
        &Aliases::default(),
        false,
        LexMode::ArraySubscript,
    )
    .map_err(io::Error::other)?;
    match tokens.pop() {
        Some(Token::Word(word)) if tokens.is_empty() => Ok(word),
        _ => Err(io::Error::other("invalid array subscript")),
    }
}

pub(crate) fn associative_key_word(source: &str) -> io::Result<Word> {
    let mut tokens = tokenize_in_mode(
        &mut source.to_owned(),
        &Aliases::default(),
        false,
        LexMode::ArrayKey,
    )
    .map_err(io::Error::other)?;
    match tokens.pop() {
        Some(Token::Word(word)) if tokens.is_empty() => Ok(word),
        _ => Err(io::Error::other("invalid associative array subscript")),
    }
}

fn resolve_array_element(
    name: &str,
    source: &str,
    assignment: bool,
    previous_status: i32,
    substitution_status: &mut Option<i32>,
    invocation: &Invocation,
    context: &mut impl ExpansionContext,
) -> io::Result<(String, Option<OsString>)> {
    if context.is_associative_array(name) {
        let key = associative_key_word(source)?
            .resolve(
                true,
                previous_status,
                substitution_status,
                invocation,
                context,
            )?
            .text;
        if key.is_empty() {
            return Err(context.fail_expansion(format!("{name}: bad array subscript")));
        }
        let value = context.associative_array_element(name, &key);
        return Ok((key, value));
    }
    let expression = array_subscript_word(source)?.resolve(
        assignment,
        previous_status,
        substitution_status,
        invocation,
        context,
    )?;
    let index = context.arithmetic(&expression.text)?;
    Ok((index.to_string(), context.array_element(name, index)))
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
                expressions.push(source[expression_start..position].trim_start().to_owned());
                expression_start = position + 1;
            }
            ';' if depth == 0 => {
                return Err("arithmetic for loop accepts exactly three expressions");
            }
            ')' if characters.next_if(|(_, next)| *next == ')').is_some() => {
                if expressions.len() != 2 {
                    return Err("arithmetic for loop requires three expressions");
                }
                expressions.push(source[expression_start..position].trim_start().to_owned());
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
    balanced_parenthesis_end(source, characters, depth, false, false)
}

fn command_substitution_end(
    source: &str,
    characters: &mut Peekable<impl Iterator<Item = (usize, char)>>,
    depth: usize,
) -> Result<usize, &'static str> {
    let open_position = characters
        .peek()
        .map_or(source.len(), |(position, _)| *position);
    match balanced_parenthesis_end(source, characters, depth, false, true) {
        Ok(position) => Ok(position),
        Err("unterminated command substitution") => {
            let line = 1 + source[..open_position.saturating_sub(1)]
                .matches('\n')
                .count();
            COMSUB_FAILURE_LINE.with(|cell| cell.set(Some(line)));
            Err(UNEXPECTED_EOF_COMSUB)
        }
        Err(error) => Err(error),
    }
}

fn backtick_end(source: &str, after_open: usize) -> Result<usize, &'static str> {
    let (end, _) = backquoted_command(&mut indexed(source, after_open).peekable())?;
    Ok(end)
}

fn arithmetic_substitution_end(
    source: &str,
    after_double_open: usize,
) -> Result<usize, &'static str> {
    let end = substitution_end(
        source,
        &mut indexed(source, after_double_open).peekable(),
        1,
    )?;
    let close = end + 1;
    if !source[close..].starts_with(')') {
        return Err("missing closing parentheses in arithmetic expansion");
    }
    Ok(close + 1)
}

fn old_arithmetic_substitution_end(
    characters: &mut Peekable<impl Iterator<Item = (usize, char)>>,
) -> Result<usize, &'static str> {
    let mut depth = 0usize;
    for (position, character) in characters.by_ref() {
        match character {
            '[' => depth += 1,
            ']' if depth == 0 => return Ok(position),
            ']' => depth -= 1,
            _ => {}
        }
    }
    Err("missing closing bracket in arithmetic expansion")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DolBraceState {
    Param,
    Op,
    Word,
    Quote,
    Quote2,
}

fn parameter_expansion_end(
    source: &str,
    characters: &mut Peekable<impl Iterator<Item = (usize, char)>>,
    depth: usize,
    outer_quote: Quote,
) -> Result<usize, &'static str> {
    if depth > 32 {
        return Err("parameter expansion nested too deeply");
    }
    let mut quote = Quote::Unquoted;
    let mut state = DolBraceState::Param;
    let mut content = 0usize;
    let posix = parser_posix();
    let double_quoted = outer_quote == Quote::Double;
    while let Some((position, character)) = characters.next() {
        match (quote, character) {
            (Quote::Unquoted, '}') => return Ok(position),
            (Quote::Unquoted | Quote::Double, '\\') => {
                characters.next();
                content += 2;
                continue;
            }
            (Quote::Unquoted | Quote::Double, '`') => {
                backquoted_command(characters)?;
                content += 1;
                continue;
            }
            (Quote::Unquoted | Quote::Double, '$') => {
                match characters.peek() {
                    Some((_, '{')) => {
                        characters.next();
                        parameter_expansion_end(source, characters, depth + 1, outer_quote)?;
                        content += 2;
                    }
                    Some((_, '(')) => {
                        characters.next();
                        command_substitution_end(source, characters, depth + 1)?;
                        content += 2;
                    }
                    Some((_, '\''))
                        if quote == Quote::Unquoted
                            && (outer_quote != Quote::Double || parser_extquote()) =>
                    {
                        characters.next();
                        ansi_c_quoted_characters(characters, &mut Word::default())?;
                        content += 2;
                    }
                    _ => {}
                }
                continue;
            }
            (Quote::Single, '\'') | (Quote::Double, '"') => quote = Quote::Unquoted,
            (Quote::Unquoted, '\'') => {
                // POSIX interp 221: single quotes are literal inside a
                // double-quoted parameter expansion except in a pattern word.
                if !(posix
                    && double_quoted
                    && !matches!(state, DolBraceState::Quote | DolBraceState::Quote2))
                {
                    quote = Quote::Single;
                }
            }
            (Quote::Unquoted, '"') => quote = Quote::Double,
            _ => {}
        }
        content += 1;
        if quote == Quote::Unquoted {
            state = match (state, character) {
                (DolBraceState::Param, '%' | '#' | '/' | '^' | ',') if content > 1 => {
                    if character == '/' {
                        DolBraceState::Quote2
                    } else {
                        DolBraceState::Quote
                    }
                }
                (
                    DolBraceState::Param,
                    '#' | '%' | '^' | ',' | '~' | ':' | '-' | '=' | '?' | '+' | '/',
                ) => DolBraceState::Op,
                (DolBraceState::Op, '#')
                | (DolBraceState::Op, '%')
                | (DolBraceState::Op, '^')
                | (DolBraceState::Op, ',')
                | (DolBraceState::Op, '~')
                | (DolBraceState::Op, ':')
                | (DolBraceState::Op, '-')
                | (DolBraceState::Op, '=')
                | (DolBraceState::Op, '?')
                | (DolBraceState::Op, '+')
                | (DolBraceState::Op, '/') => DolBraceState::Op,
                (DolBraceState::Op, _) => DolBraceState::Word,
                (other, _) => other,
            };
        }
    }
    Err("unterminated variable expansion")
}

fn balanced_parenthesis_end(
    source: &str,
    characters: &mut Peekable<impl Iterator<Item = (usize, char)>>,
    depth: usize,
    array_elements: bool,
    heredoc_enabled: bool,
) -> Result<usize, &'static str> {
    if depth > 32 {
        return Err("command substitution nested too deeply");
    }
    let mut active_heredoc: Option<(String, bool)> = None;
    let mut pending_heredoc: Option<(String, bool)> = None;
    let mut line_start: Option<usize> = None;
    let mut quote = Quote::Unquoted;
    let mut word_start = None;
    let mut command_position = true;
    let mut redirect_target = false;
    let mut cases = CaseLex::default();
    let mut extglob_depth = 0;
    let mut extglob_operator = false;
    while let Some((position, character)) = characters.next() {
        if active_heredoc.is_some() {
            if character == '\n' {
                let ended = {
                    let (delimiter, strip_tabs) = active_heredoc.as_ref().unwrap();
                    let start = line_start.unwrap_or(0);
                    let line = &source[start..position];
                    let line = if *strip_tabs {
                        line.trim_start_matches('\t')
                    } else {
                        line
                    };
                    let delimiter = if *strip_tabs {
                        delimiter.trim_start_matches('\t')
                    } else {
                        delimiter.as_str()
                    };
                    line.starts_with(delimiter)
                };
                if ended {
                    active_heredoc = None;
                }
                line_start = Some(position + 1);
                command_position = true;
                continue;
            }
            if character == ')' && depth == 1 {
                let matched = {
                    let (delimiter, strip_tabs) = active_heredoc.as_ref().unwrap();
                    let start = line_start.unwrap_or(0);
                    let line = &source[start..position];
                    let line = if *strip_tabs {
                        line.trim_start_matches('\t')
                    } else {
                        line
                    };
                    let delimiter = if *strip_tabs {
                        delimiter.trim_start_matches('\t')
                    } else {
                        delimiter.as_str()
                    };
                    here_document_terminator_end(line, delimiter).is_some()
                };
                if matched {
                    return Ok(position);
                }
            }
            continue;
        }
        if quote == Quote::Unquoted
            && character == '\n'
            && let Some((delimiter, strip_tabs)) = pending_heredoc.take()
        {
            active_heredoc = Some((delimiter, strip_tabs));
            line_start = Some(position + 1);
            command_position = true;
            word_start = None;
            continue;
        }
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
        if matches!(quote, Quote::Unquoted | Quote::Double)
            && character == '$'
            && characters.next_if(|(_, next)| *next == '{').is_some()
        {
            parameter_expansion_end(source, characters, depth + 1, quote)?;
            word_start.get_or_insert(position);
            continue;
        }
        if heredoc_enabled
            && depth == 1
            && quote == Quote::Unquoted
            && character == '<'
            && characters.peek().is_some_and(|(_, next)| *next == '<')
        {
            characters.next();
            let strip_tabs = characters.next_if(|(_, next)| *next == '-').is_some();
            while characters
                .peek()
                .is_some_and(|(_, next)| matches!(*next, ' ' | '\t'))
            {
                characters.next();
            }
            let mut delimiter = String::new();
            while let Some(&(_, next)) = characters.peek() {
                if next == '\\' {
                    characters.next();
                    if let Some((_, escaped)) = characters.next()
                        && escaped != '\n'
                    {
                        delimiter.push(escaped);
                    }
                } else if matches!(next, '\'' | '"') {
                    characters.next();
                    while let Some((_, quoted)) = characters.next() {
                        if quoted == next {
                            break;
                        }
                        if quoted == '\\' && next == '"' {
                            if let Some((_, escaped)) = characters.next() {
                                delimiter.push(escaped);
                            }
                            continue;
                        }
                        delimiter.push(quoted);
                    }
                } else if matches!(
                    next,
                    ' ' | '\t' | '\n' | ';' | '|' | '&' | '<' | '>' | '(' | ')'
                ) {
                    break;
                } else {
                    characters.next();
                    delimiter.push(next);
                }
            }
            if !delimiter.is_empty() {
                pending_heredoc = Some((delimiter, strip_tabs));
            }
            word_start = None;
            continue;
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
                command_substitution_end(source, characters, depth + 1)?;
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
                balanced_parenthesis_end(
                    source,
                    characters,
                    depth + 1,
                    array_elements,
                    heredoc_enabled,
                )?;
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

thread_local! {
    static COMSUB_FAILURE_LINE: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

pub fn clear_comsub_failure_line() {
    COMSUB_FAILURE_LINE.with(|cell| cell.set(None));
}

pub fn comsub_failure_line() -> Option<usize> {
    COMSUB_FAILURE_LINE.with(|cell| cell.get())
}

fn heredoc_warning(at_line: usize, delimiter: &str) -> String {
    format!(
        "warning: here-document at line {} delimited by end-of-file (wanted \u{60}{}')",
        at_line, delimiter
    )
}

pub(crate) fn heredoc_delimiter(source: &str, start: usize) -> (String, bool, usize) {
    let mut index = start;
    let strip_tabs = source[index..].starts_with('-');
    if strip_tabs {
        index += 1;
    }
    while index < source.len() {
        let character = source[index..].chars().next().unwrap();
        if character == ' ' || character == '\t' {
            index += character.len_utf8();
        } else {
            break;
        }
    }
    let mut delimiter = String::new();
    while index < source.len() {
        let character = source[index..].chars().next().unwrap();
        if character == '\\' {
            index += character.len_utf8();
            if index < source.len() {
                let escaped = source[index..].chars().next().unwrap();
                if escaped != '\n' {
                    delimiter.push(escaped);
                }
                index += escaped.len_utf8();
            }
        } else if character == '\'' || character == '"' {
            let quote = character;
            index += character.len_utf8();
            while index < source.len() {
                let quoted = source[index..].chars().next().unwrap();
                index += quoted.len_utf8();
                if quoted == quote {
                    break;
                }
                if quoted == '\\' && quote == '"' && index < source.len() {
                    let escaped = source[index..].chars().next().unwrap();
                    delimiter.push(escaped);
                    index += escaped.len_utf8();
                    continue;
                }
                delimiter.push(quoted);
            }
        } else if matches!(
            character,
            ' ' | '\t' | '\n' | ';' | '|' | '&' | '<' | '>' | '(' | ')'
        ) {
            break;
        } else {
            delimiter.push(character);
            index += character.len_utf8();
        }
    }
    (delimiter, strip_tabs, index)
}

pub fn heredoc_eof_warnings(source: &str, first_line: usize) -> Vec<(usize, String)> {
    let mut warnings = Vec::new();
    let t_line = first_line + source.matches('\n').count();
    scan_top_level_warnings(source, first_line, t_line, &mut warnings);
    warnings
}

fn scan_top_level_warnings(
    source: &str,
    first_line: usize,
    t_line: usize,
    warnings: &mut Vec<(usize, String)>,
) {
    let mut index = 0usize;
    let mut quote = Quote::Unquoted;
    let mut word_start = true;
    while index < source.len() {
        let character = source[index..].chars().next().unwrap();
        let width = character.len_utf8();
        match quote {
            Quote::Single => {
                if character == '\'' {
                    quote = Quote::Unquoted;
                    word_start = true;
                }
                index += width;
                continue;
            }
            Quote::Double => {
                match character {
                    '"' => {
                        quote = Quote::Unquoted;
                        word_start = false;
                        index += width;
                    }
                    '\\' => {
                        index += width;
                        if index < source.len() {
                            index += source[index..].chars().next().unwrap().len_utf8();
                        }
                    }
                    '$' if source[index..].starts_with("$((") => {
                        match arithmetic_substitution_end(source, index + 3) {
                            Ok(end) => index = end,
                            Err(_) => return,
                        }
                    }
                    '$' if source[index..].starts_with("$(") => {
                        match comsub_warnings(source, index + 2, t_line, warnings) {
                            Some(end) => index = end + 1,
                            None => return,
                        }
                    }
                    '\u{60}' => match backtick_end(source, index + 1) {
                        Ok(end) => index = end,
                        Err(_) => return,
                    },
                    _ => index += width,
                }
                continue;
            }
            Quote::Unquoted => {}
        }
        match character {
            '\\' => {
                index += width;
                if index < source.len() {
                    index += source[index..].chars().next().unwrap().len_utf8();
                }
            }
            '\'' => {
                quote = Quote::Single;
                index += width;
            }
            '"' => {
                quote = Quote::Double;
                index += width;
            }
            '\u{60}' => match backtick_end(source, index + 1) {
                Ok(end) => index = end,
                Err(_) => return,
            },
            '#' if word_start => {
                while index < source.len() && source.as_bytes()[index] != b'\n' {
                    index += source[index..].chars().next().unwrap().len_utf8();
                }
            }
            '$' if source[index..].starts_with("$((") => {
                match arithmetic_substitution_end(source, index + 3) {
                    Ok(end) => index = end,
                    Err(_) => return,
                }
            }
            '$' if source[index..].starts_with("$(") => {
                match comsub_warnings(source, index + 2, t_line, warnings) {
                    Some(end) => index = end + 1,
                    None => return,
                }
            }
            '(' if source[index..].starts_with("((") => {
                match arithmetic_command_end(source, index + 2) {
                    Ok(end) => index = end + 2,
                    Err(_) => return,
                }
            }
            '<' if source[index..].starts_with("<<<") => index += 3,
            '<' if source[index..].starts_with("<<") => {
                let header_line = first_line + source[..index].matches('\n').count();
                let (delimiter, strip_tabs, after) = heredoc_delimiter(source, index + 2);
                if delimiter.is_empty() {
                    index += 2;
                    continue;
                }
                let delimiter_source = source[index + 2..after].replace("\\\n", "");
                let expand = !delimiter_source.contains(['\\', '\'', '"']);
                let Some(offset) = source[after..].find('\n') else {
                    warnings.push((header_line, heredoc_warning(header_line, &delimiter)));
                    return;
                };
                let mut line_begin = after + offset + 1;
                let mut body_lines = 0usize;
                let mut terminated = false;
                loop {
                    if line_begin >= source.len() {
                        warnings.push((
                            header_line + body_lines,
                            heredoc_warning(header_line, &delimiter),
                        ));
                        index = source.len();
                        break;
                    }
                    let (line, line_end) =
                        here_document_line(source, line_begin, strip_tabs, expand);
                    let comparison_delimiter = if strip_tabs {
                        delimiter.trim_start_matches('\t')
                    } else {
                        delimiter.as_str()
                    };
                    if here_document_terminator_end(&line, comparison_delimiter)
                        .filter(|terminator_end| {
                            *terminator_end == line.len()
                                || inside_command_substitution(source, line_begin)
                        })
                        .is_some()
                    {
                        terminated = true;
                        index = if line_end < source.len() {
                            line_end + 1
                        } else {
                            source.len()
                        };
                        break;
                    }
                    body_lines += source[line_begin..line_end].matches('\n').count() + 1;
                    if line_end >= source.len() {
                        warnings.push((
                            header_line + body_lines,
                            heredoc_warning(header_line, &delimiter),
                        ));
                        index = source.len();
                        break;
                    }
                    line_begin = line_end + 1;
                }
                if !terminated {
                    return;
                }
            }
            '\n' | ' ' | '\t' | ';' | '|' | '&' => {
                word_start = matches!(character, '\n' | ';' | '|' | '&');
                index += width;
            }
            _ => {
                word_start = false;
                index += width;
            }
        }
    }
}

fn comsub_warnings(
    source: &str,
    open: usize,
    t_line: usize,
    warnings: &mut Vec<(usize, String)>,
) -> Option<usize> {
    let end = command_substitution_end(source, &mut indexed(source, open).peekable(), 1).ok()?;
    let text = &source[open..end];
    let mut leading = 0usize;
    let mut position = 0usize;
    while text[position..].starts_with('\n') {
        leading += 1;
        position += 1;
    }
    let at_line = t_line + leading;
    let mut index = 0usize;
    let mut quote = Quote::Unquoted;
    while index < text.len() {
        let character = text[index..].chars().next().unwrap();
        let width = character.len_utf8();
        match quote {
            Quote::Single => {
                if character == '\'' {
                    quote = Quote::Unquoted;
                }
                index += width;
                continue;
            }
            Quote::Double => {
                match character {
                    '"' => {
                        quote = Quote::Unquoted;
                        index += width;
                    }
                    '\\' => {
                        index += width;
                        if index < text.len() {
                            index += text[index..].chars().next().unwrap().len_utf8();
                        }
                    }
                    '$' if text[index..].starts_with("$(") => {
                        match command_substitution_end(
                            source,
                            &mut indexed(source, open + index + 2).peekable(),
                            1,
                        ) {
                            Ok(nested) => index = nested - open + 1,
                            Err(_) => return Some(end),
                        }
                    }
                    _ => index += width,
                }
                continue;
            }
            Quote::Unquoted => {}
        }
        match character {
            '\\' => {
                index += width;
                if index < text.len() {
                    index += text[index..].chars().next().unwrap().len_utf8();
                }
            }
            '\'' => {
                quote = Quote::Single;
                index += width;
            }
            '"' => {
                quote = Quote::Double;
                index += width;
            }
            '\u{60}' => {
                let end = backtick_end(source, open + index + 1).ok()?;
                index = end - open;
            }
            '$' if text[index..].starts_with("$(") => {
                match command_substitution_end(
                    source,
                    &mut indexed(source, open + index + 2).peekable(),
                    1,
                ) {
                    Ok(nested) => index = nested - open + 1,
                    Err(_) => return Some(end),
                }
            }
            '(' if text[index..].starts_with("((") => {
                match arithmetic_command_end(text, index + 2) {
                    Ok(end) => index = end + 2,
                    Err(_) => return Some(end),
                }
            }
            '<' if text[index..].starts_with("<<<") => index += 3,
            '<' if text[index..].starts_with("<<") => {
                let (delimiter, strip_tabs, after) = heredoc_delimiter(text, index + 2);
                if delimiter.is_empty() {
                    index += 2;
                    continue;
                }
                let Some(offset) = text[after..].find('\n') else {
                    index = text.len();
                    continue;
                };
                let body_start = after + offset + 1;
                let mut line_begin = body_start;
                loop {
                    let line_end = text[line_begin..]
                        .find('\n')
                        .map_or(text.len(), |offset| line_begin + offset);
                    let line = &text[line_begin..line_end];
                    let line = if strip_tabs {
                        line.trim_start_matches('\t')
                    } else {
                        line
                    };
                    let comparison_delimiter = if strip_tabs {
                        delimiter.trim_start_matches('\t')
                    } else {
                        delimiter.as_str()
                    };
                    if here_document_terminator_end(line, comparison_delimiter).is_some() {
                        if line_end >= text.len() {
                            let body = &text[body_start..text.len()];
                            let body_lines = body.matches('\n').count()
                                + usize::from(!body.is_empty() && !body.ends_with('\n'));
                            warnings
                                .push((at_line + body_lines, heredoc_warning(at_line, &delimiter)));
                        }
                        index = if line_end < text.len() {
                            line_end + 1
                        } else {
                            text.len()
                        };
                        break;
                    }
                    if line_end >= text.len() {
                        index = text.len();
                        break;
                    }
                    line_begin = line_end + 1;
                }
            }
            _ => index += width,
        }
    }
    Some(end)
}

fn escape_parameter_word_operators(source: &str, extglob_enabled: bool) -> String {
    let mut escaped_source = String::with_capacity(source.len());
    let mut characters = source.chars().peekable();
    let mut quote = Quote::Unquoted;
    let mut command_depth = 0usize;
    let mut extglob_depth = 0usize;
    let mut escaped = false;
    while let Some(character) = characters.next() {
        let extglob_operator = extglob_enabled
            && quote == Quote::Unquoted
            && character == '('
            && escaped_source
                .chars()
                .next_back()
                .is_some_and(|previous| matches!(previous, '?' | '*' | '+' | '@' | '!'));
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
        } else if extglob_operator
            || extglob_depth > 0 && quote == Quote::Unquoted && character == '('
        {
            extglob_depth += 1;
        } else if extglob_depth > 0 && quote == Quote::Unquoted && character == ')' {
            extglob_depth -= 1;
        } else if command_depth == 0
            && extglob_depth == 0
            && quote == Quote::Unquoted
            && matches!(character, ';' | '|' | '&' | '<' | '>')
        {
            escaped_source.insert(escaped_source.len() - character.len_utf8(), '\\');
        }
    }
    escaped_source
}

const PROTECTED_SPACE: char = '\u{1c}';
const PROTECTED_TAB: char = '\u{1d}';
const PROTECTED_NEWLINE: char = '\u{1f}';

/// Keep the original whitespace characters of an unquoted parameter word.
/// They are still ordinary unquoted whitespace for field splitting later, but
/// the lexer must not collapse or discard them while tokenizing the word.
fn protect_parameter_whitespace(source: &str) -> String {
    let mut protected = String::with_capacity(source.len());
    let mut quote = Quote::Unquoted;
    let mut escaped = false;
    let mut characters = source.chars().peekable();
    let mut in_backtick = false;
    let mut command_depth = 0usize;
    let mut command_quote = Quote::Unquoted;
    let mut command_escaped = false;
    while let Some(character) = characters.next() {
        if in_backtick {
            protected.push(character);
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '`' {
                in_backtick = false;
            }
            continue;
        }
        if command_depth > 0 {
            protected.push(character);
            if command_escaped {
                command_escaped = false;
                continue;
            }
            if character == '\\' && command_quote != Quote::Single {
                command_escaped = true;
                continue;
            }
            if character == '\'' && command_quote != Quote::Double {
                command_quote = if command_quote == Quote::Single {
                    Quote::Unquoted
                } else {
                    Quote::Single
                };
                continue;
            }
            if character == '"' && command_quote != Quote::Single {
                command_quote = if command_quote == Quote::Double {
                    Quote::Unquoted
                } else {
                    Quote::Double
                };
                continue;
            }
            if command_quote == Quote::Unquoted {
                if character == '(' {
                    command_depth += 1;
                } else if character == ')' {
                    command_depth -= 1;
                }
            }
            continue;
        }
        if escaped {
            protected.push(character);
            escaped = false;
            continue;
        }
        if character == '\\' && quote != Quote::Single {
            protected.push(character);
            escaped = true;
            continue;
        }
        if character == '`' && quote != Quote::Single {
            protected.push(character);
            in_backtick = true;
            continue;
        }
        if character == '$' && quote != Quote::Single && characters.peek() == Some(&'(') {
            protected.push(character);
            protected.push(characters.next().unwrap());
            command_depth = 1;
            command_quote = Quote::Unquoted;
            command_escaped = false;
            continue;
        }
        if character == '\'' && quote != Quote::Double {
            quote = if quote == Quote::Single {
                Quote::Unquoted
            } else {
                Quote::Single
            };
            protected.push(character);
            continue;
        }
        if character == '"' && quote != Quote::Single {
            quote = if quote == Quote::Double {
                Quote::Unquoted
            } else {
                Quote::Double
            };
            protected.push(character);
            continue;
        }
        if quote == Quote::Unquoted {
            match character {
                ' ' => {
                    protected.push(PROTECTED_SPACE);
                    continue;
                }
                '\t' => {
                    protected.push(PROTECTED_TAB);
                    continue;
                }
                '\n' => {
                    protected.push(PROTECTED_NEWLINE);
                    continue;
                }
                _ => {}
            }
        }
        protected.push(character);
    }
    protected
}

fn restore_parameter_whitespace(word: &mut Word) {
    if !word
        .text
        .contains([PROTECTED_SPACE, PROTECTED_TAB, PROTECTED_NEWLINE])
    {
        return;
    }
    word.text = word
        .text
        .chars()
        .map(|character| match character {
            PROTECTED_SPACE => ' ',
            PROTECTED_TAB => '\t',
            PROTECTED_NEWLINE => '\n',
            _ => character,
        })
        .collect();
}

fn parameter_default(
    parameter: &str,
    aliases: &Aliases,
    extglob_enabled: bool,
    quote: Quote,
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
        if nested != 0 || !matches!(character, ':' | '-' | '+' | '=' | '?') {
            continue;
        }
        let (null_is_unset, alternate, assign, required, operator_end) = match character {
            ':' if parameter[position..].starts_with(":-") => {
                (true, false, false, false, position + 2)
            }
            ':' if parameter[position..].starts_with(":+") => {
                (true, true, false, false, position + 2)
            }
            ':' if parameter[position..].starts_with(":=") => {
                (true, false, true, false, position + 2)
            }
            ':' if parameter[position..].starts_with(":?") => {
                (true, false, false, true, position + 2)
            }
            '-' => (false, false, false, false, position + 1),
            '+' => (false, true, false, false, position + 1),
            '=' => (false, false, true, false, position + 1),
            '?' => (false, false, false, true, position + 1),
            _ => continue,
        };
        let mut name = &parameter[..position];
        let indirect = name
            .strip_prefix('!')
            .is_some_and(is_indirect_parameter_name);
        if indirect {
            name = &name[1..];
        }
        if (!is_scalar_parameter(name) && array_parameter(name).is_none())
            || (assign && (!valid_variable_name(name) || matches!(name, "@" | "*")))
        {
            continue;
        }
        let source = &parameter[operator_end..];
        let tokens = if quote == Quote::Double {
            tokenize_in_mode(
                &mut source.to_owned(),
                aliases,
                extglob_enabled,
                LexMode::QuotedParameter,
            )?
        } else {
            let mut protected = protect_parameter_whitespace(&escape_parameter_word_operators(
                source,
                extglob_enabled,
            ));
            tokenize_in_mode(&mut protected, aliases, extglob_enabled, LexMode::Parameter)?
        };
        let mut word = Word::default();
        let mut has_word = false;
        for token in tokens {
            match token {
                Token::Word(mut next) => {
                    if quote != Quote::Double {
                        restore_parameter_whitespace(&mut next);
                    }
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
            indirect,
            null_is_unset,
            alternate,
            assign,
            required,
            word,
        }));
    }
    Ok(None)
}

fn parameter_substring(parameter: &str) -> Result<Option<ParameterSubstring>, &'static str> {
    let Some((operator, _)) = parameter
        .match_indices(':')
        .find(|(position, _)| is_pattern_parameter(&parameter[..*position]))
    else {
        return Ok(None);
    };
    let name = &parameter[..operator];
    let expression = &parameter[operator + 1..];
    if expression.starts_with(['-', '+', '=', '?']) {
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
        let mut name = &parameter[..position];
        let indirect = name
            .strip_prefix('!')
            .is_some_and(is_indirect_parameter_name);
        if indirect {
            name = &name[1..];
        }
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
            indirect,
        }));
    }
    Ok(None)
}

fn parameter_pattern_replacement(
    parameter: &str,
    aliases: &Aliases,
    extglob_enabled: bool,
) -> Result<Option<PatternReplacement>, &'static str> {
    let Some((slash, _)) = parameter.match_indices('/').find(|(position, _)| {
        let name = parameter[..*position]
            .strip_prefix('!')
            .unwrap_or(&parameter[..*position]);
        is_pattern_parameter(name)
    }) else {
        return Ok(None);
    };
    let mut name = &parameter[..slash];
    let indirect = name
        .strip_prefix('!')
        .is_some_and(is_indirect_parameter_name);
    if indirect {
        name = &name[1..];
    }
    let mut expression = &parameter[slash + 1..];
    let all = expression.starts_with('/');
    if all {
        expression = &expression[1..];
    }
    let prefix = !all && expression.starts_with('#');
    let suffix = expression.starts_with('%');
    if prefix || suffix {
        expression = &expression[1..];
    }
    let (pattern_source, replacement_source) =
        split_parameter_replacement(expression, all).unwrap_or((expression, ""));
    let pattern = parameter_word(pattern_source, aliases, extglob_enabled)?;
    let replacement = parameter_word(replacement_source, aliases, extglob_enabled)?;
    Ok(Some(PatternReplacement {
        name: name.to_owned(),
        all,
        prefix,
        suffix,
        indirect,
        pattern,
        replacement,
    }))
}

fn is_pattern_parameter(name: &str) -> bool {
    is_scalar_parameter(name) || matches!(name, "@" | "*") || array_parameter(name).is_some()
}

fn is_indirect_parameter_name(name: &str) -> bool {
    valid_variable_name(name)
        || is_positional_parameter(name)
        || array_parameter(name).is_some()
        || name == "#"
}

fn parameter_case_modification(
    parameter: &str,
    aliases: &Aliases,
    extglob_enabled: bool,
) -> Result<Option<CaseModification>, &'static str> {
    let Some((position, operator)) = parameter.char_indices().find(|(position, operator)| {
        matches!(operator, '^' | ',' | '~') && is_pattern_parameter(&parameter[..*position])
    }) else {
        return Ok(None);
    };
    let pattern = &parameter[position + 1..];
    let all = pattern.starts_with(operator);
    Ok(Some(CaseModification {
        name: parameter[..position].to_owned(),
        mode: match operator {
            '^' => CaseMode::Upper,
            '~' => CaseMode::Toggle,
            _ => CaseMode::Lower,
        },
        all,
        pattern: parameter_word(&pattern[usize::from(all)..], aliases, extglob_enabled)?,
    }))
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
        resolve_array_element(
            array,
            selector,
            assignment,
            status,
            substitution_status,
            invocation,
            context,
        )?
        .1
    } else {
        scalar_parameter_value(name, status, invocation, context)
    };
    if value.is_none() && context.nounset() {
        return Err(UnboundParameter::error(unbound_parameter_name(name)));
    }
    Ok(value.map(PatternInput::Scalar))
}

fn required_message(name: &str, word: &str) -> String {
    if word.is_empty() {
        format!("{name}: parameter not set")
    } else {
        format!("{name}: {word}")
    }
}

fn parameter_ifs(context: &impl ExpansionContext) -> FieldSeparators {
    let value = context
        .variable("IFS")
        .and_then(|value| value.into_string().ok())
        .unwrap_or_else(|| DEFAULT_IFS.to_owned());
    FieldSeparators::new(&value, context.pattern_locale() == PatternLocale::C)
}

fn split_parameter_replacement(source: &str, global: bool) -> Option<(&str, &str)> {
    let skip_leading_slash = global && source.starts_with('/');
    let mut quote = Quote::Unquoted;
    let mut escaped = false;
    let mut ansi_c = false;
    let mut ansi_quote = false;
    let mut parameter_depth = 0usize;
    let mut command_depth = 0usize;
    for (position, character) in source.char_indices() {
        if escaped {
            escaped = false;
        } else if ansi_quote {
            ansi_quote = false;
            if character == '\'' {
                ansi_c = true;
            }
        } else if ansi_c {
            if character == '\\' {
                escaped = true;
            } else if character == '\'' {
                ansi_c = false;
            }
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
                Some('\'') if quote == Quote::Unquoted => ansi_quote = true,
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
            && !(skip_leading_slash && position == 0)
            && quote == Quote::Unquoted
            && parameter_depth == 0
            && command_depth == 0
        {
            return Some((&source[..position], &source[position + 1..]));
        }
    }
    if skip_leading_slash {
        return Some(("", &source[1..]));
    }
    None
}

fn parameter_word(
    source: &str,
    aliases: &Aliases,
    extglob_enabled: bool,
) -> Result<Word, &'static str> {
    let original = source;
    let mut source =
        protect_parameter_whitespace(&escape_parameter_word_operators(source, extglob_enabled));
    let tokens = tokenize_in_mode(&mut source, aliases, extglob_enabled, LexMode::Parameter)?;
    let mut word = Word::default();
    let mut has_word = false;
    for token in tokens {
        match token {
            Token::Word(mut next) => {
                restore_parameter_whitespace(&mut next);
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
    if !has_word && !original.is_empty() {
        word.append_word(&Word::literal(original));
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
    let bytes = shell_text::bytes(value);
    let locale = pattern_locale_for_bytes(pattern, locale);
    let boundaries = parameter_boundaries(&bytes, locale);
    if prefix {
        let positions = if longest {
            boundaries.iter().rev().copied().collect::<Vec<_>>()
        } else {
            boundaries
        };
        for end in positions {
            if context.pattern_matches(pattern, &bytes[..end]) {
                return shell_text::from_bytes(&bytes[end..]).into_owned();
            }
        }
    } else {
        let positions = if longest {
            boundaries
        } else {
            boundaries.iter().rev().copied().collect::<Vec<_>>()
        };
        for start in positions {
            if context.pattern_matches(pattern, &bytes[start..]) {
                return shell_text::from_bytes(&bytes[..start]).into_owned();
            }
        }
    }
    value.to_owned()
}

fn replace_parameter_pattern(
    value: &str,
    pattern: &Word,
    matcher: &crate::glob::PatternMatcher,
    replacement: &str,
    mode: PatternReplacementMode,
    locale: PatternLocale,
    case_insensitive: bool,
) -> Option<String> {
    let value = shell_text::bytes(value);
    let replacement = shell_text::bytes(replacement);
    let locale = pattern_locale_for_bytes(pattern, locale);
    if !mode.prefix
        && !mode.suffix
        && pattern.text.is_empty()
        && pattern.wildcards.is_empty()
        && pattern.pattern_escapes.is_empty()
    {
        return Some(shell_text::from_bytes(&value).into_owned());
    }
    if mode.suffix
        && pattern.text.is_empty()
        && pattern.wildcards.is_empty()
        && pattern.pattern_escapes.is_empty()
    {
        let mut output = Vec::with_capacity(value.len() + replacement.len());
        output.extend_from_slice(&value);
        output.extend_from_slice(&replacement);
        return Some(shell_text::from_bytes(&output).into_owned());
    }
    let boundaries = parameter_boundaries(&value, locale);
    if !case_insensitive
        && !pattern.text.is_empty()
        && pattern.wildcards.is_empty()
        && pattern.pattern_escapes.is_empty()
    {
        let pattern = shell_text::bytes(&pattern.text);
        let mut output = Vec::with_capacity(value.len() + replacement.len());
        if mode.prefix {
            if value.starts_with(&pattern) {
                output.extend_from_slice(&replacement);
                output.extend_from_slice(&value[pattern.len()..]);
                return Some(shell_text::from_bytes(&output).into_owned());
            }
            return Some(shell_text::from_bytes(&value).into_owned());
        }
        if mode.suffix {
            if value.ends_with(&pattern) {
                output.extend_from_slice(&value[..value.len() - pattern.len()]);
                output.extend_from_slice(&replacement);
                return Some(shell_text::from_bytes(&output).into_owned());
            }
            return Some(shell_text::from_bytes(&value).into_owned());
        }
        let mut search_from = 0;
        let mut replaced = false;
        while let Some(relative) = value[search_from..]
            .windows(pattern.len())
            .position(|window| window == pattern.as_ref())
        {
            let start = search_from + relative;
            output.extend_from_slice(&value[search_from..start]);
            output.extend_from_slice(&replacement);
            let end = start + pattern.len();
            if !mode.all {
                output.extend_from_slice(&value[end..]);
                replaced = true;
                break;
            }
            search_from = end;
            replaced = true;
        }
        if !replaced {
            return Some(shell_text::from_bytes(&value).into_owned());
        }
        if mode.all && search_from < value.len() {
            output.extend_from_slice(&value[search_from..]);
        }
        return Some(shell_text::from_bytes(&output).into_owned());
    }
    let mut output = Vec::with_capacity(value.len() + replacement.len());
    let mut search_from = 0usize;
    loop {
        let Some((start, end)) =
            find_parameter_pattern(&value, &boundaries, matcher, search_from, mode)
        else {
            output.extend_from_slice(&value[search_from..]);
            break;
        };
        output.extend_from_slice(&value[search_from..start]);
        output.extend_from_slice(&replacement);
        if !mode.all {
            output.extend_from_slice(&value[end..]);
            break;
        }
        search_from = end;
        if start == end {
            if end >= value.len() {
                break;
            }
            let Some(next) =
                boundaries.get(boundaries.partition_point(|&boundary| boundary <= end))
            else {
                break;
            };
            search_from = *next;
            output.extend_from_slice(&value[end..search_from]);
        }
        if search_from >= value.len() {
            break;
        }
    }
    Some(shell_text::from_bytes(&output).into_owned())
}

fn find_parameter_pattern(
    bytes: &[u8],
    boundaries: &[usize],
    matcher: &crate::glob::PatternMatcher,
    search_from: usize,
    mode: PatternReplacementMode,
) -> Option<(usize, usize)> {
    if !matcher.is_valid() {
        return None;
    }
    if mode.prefix && search_from > 0 {
        return None;
    }
    if let Some(length) = matcher.fixed_length(bytes) {
        if mode.suffix {
            let end = bytes.len();
            let end_index = boundaries.partition_point(|position| *position < end);
            let start_index = end_index.checked_sub(length)?;
            let start = *boundaries.get(start_index)?;
            return matcher
                .matches_bytes(&bytes[start..end])
                .then_some((start, end));
        }
        let start_index = boundaries.partition_point(|position| *position < search_from);
        let starts = if mode.prefix {
            &boundaries[..1]
        } else {
            &boundaries[start_index..]
        };
        for &start in starts {
            let start_index = boundaries.partition_point(|position| *position < start);
            let end = *boundaries.get(start_index + length)?;
            if matcher.matches_bytes(&bytes[start..end]) {
                return Some((start, end));
            }
        }
        return None;
    }
    let start_index = boundaries.partition_point(|position| *position < search_from);
    let starts = if mode.prefix {
        &boundaries[..1]
    } else {
        &boundaries[start_index..]
    };
    for &start in starts {
        if mode.suffix {
            if matcher.matches_bytes(&bytes[start..]) {
                return Some((start, bytes.len()));
            }
        } else {
            for &end in boundaries.iter().rev().take_while(|end| **end >= start) {
                if matcher.matches_bytes(&bytes[start..end]) {
                    return Some((start, end));
                }
            }
        }
        if mode.prefix {
            break;
        }
    }
    None
}

fn parameter_boundaries(bytes: &[u8], locale: PatternLocale) -> Vec<usize> {
    if locale == PatternLocale::C {
        (0..=bytes.len()).collect()
    } else {
        shell_text::character_boundaries(bytes)
    }
}

fn pattern_locale_for_bytes(pattern: &Word, locale: PatternLocale) -> PatternLocale {
    if locale != PatternLocale::C && std::str::from_utf8(&shell_text::bytes(&pattern.text)).is_err()
    {
        PatternLocale::C
    } else {
        locale
    }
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

pub(crate) fn scalar_assignment(operand: &str) -> Option<(&str, &str, bool)> {
    let (left, value) = operand.split_once('=')?;
    let name = left.strip_suffix('+').unwrap_or(left);
    valid_variable_name(name).then_some((name, value, left.ends_with('+')))
}

pub(crate) fn indexed_assignment(value: &str) -> Option<(&str, &str, &str, bool)> {
    let open = value.find('[')?;
    let name = &value[..open];
    if !valid_variable_name(name) {
        return None;
    }
    let (index, element, append) = array_element_assignment(&value[open..])?;
    Some((name, index, element, append))
}

pub(crate) fn array_element_assignment(value: &str) -> Option<(&str, &str, bool)> {
    if !value.starts_with('[') {
        return None;
    }
    let (end, append) = indexed_assignment_subscript_end(value, 0)?;
    let value_start = end + if append { 2 } else { 1 };
    Some((&value[1..end - 1], &value[value_start..], append))
}

fn indexed_assignment_subscript_end(source: &str, start: usize) -> Option<(usize, bool)> {
    let end = array_subscript_end(source, start)?;
    let suffix = &source[end..];
    if suffix.starts_with("+=") {
        Some((end, true))
    } else {
        suffix.starts_with('=').then_some((end, false))
    }
}

fn array_subscript_end(source: &str, start: usize) -> Option<usize> {
    let mut depth = 0usize;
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
            '$' => match characters.peek() {
                Some((_, '{')) => {
                    characters.next();
                    parameter_expansion_end(source, &mut characters, 1, Quote::Unquoted).ok()?;
                }
                Some((_, '(')) => {
                    characters.next();
                    substitution_end(source, &mut characters, 1).ok()?;
                }
                _ => {}
            },
            '`' => {
                backquoted_command(&mut characters).ok()?;
            }
            '[' => depth += 1,
            ']' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(position + character.len_utf8());
                }
            }
            _ => {}
        }
    }
    None
}

fn unbound_parameter_name(name: &str) -> String {
    name.to_owned()
}

fn is_scalar_parameter(name: &str) -> bool {
    valid_variable_name(name)
        || is_positional_parameter(name)
        || matches!(name, "?" | "#" | "-" | "$" | "@" | "*" | "!")
}

fn invalid_length_substitution(parameter: &str) -> bool {
    let Some(rest) = parameter.strip_prefix('#') else {
        return false;
    };
    rest.starts_with(['/', '%', '=', '+'])
        || rest.starts_with(|character: char| character.is_ascii_digit())
            && !is_positional_parameter(rest)
}

fn invalid_assignment_substitution(parameter: &str) -> bool {
    let Some(operator) = parameter.find(['=', ':']) else {
        return false;
    };
    let name = &parameter[..operator];
    let operator = &parameter[operator..];
    (operator.starts_with('=') || operator.starts_with(":=")) && is_positional_parameter(name)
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
    let bytes = shell_text::bytes(value);
    if locale == PatternLocale::C {
        bytes.len()
    } else {
        shell_text::character_boundaries(&bytes).len() - 1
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
        "!" => context
            .last_background_pid()
            .map(|pid| pid.to_string().into()),
        "#" => Some(invocation.arguments.len().to_string().into()),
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
        empty_field: if expand_globs {
            EmptyField::Drop
        } else {
            EmptyField::Preserve
        },
    });
    word.drop_if_empty |= expand_globs;
    word.preserve_empty |= quote == Quote::Double;
    word.quoted_expansion_in_region |= quote == Quote::Double;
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
    let preserve_before = word.preserve_empty;
    let same_region = word.quoted_expansion_in_region;
    record_expansion(word, marker, kind, quote);
    if at {
        word.expansions.last_mut().unwrap().empty_field = EmptyField::Drop;
        word.drop_if_empty = true;
        // A quoted list expansion with no elements contributes no word of its
        // own, so it neither creates nor removes an empty field. An unquoted
        // one discards empty fields produced by *expansions*, but a quoted
        // empty literal earlier in the word still stands. A quoted list that
        // shares its quoted region with an earlier empty expansion cancels
        // that field (bash tracks the field per quoted region).
        if quote == Quote::Double {
            word.preserve_empty = if same_region {
                false
            } else {
                preserve_before || !word.quoted_empty_positions.is_empty()
            };
        } else {
            word.preserve_empty = !word.quoted_empty_positions.is_empty();
        }
    }
}

fn positional_values(
    invocation: &Invocation,
    range: Range<usize>,
) -> impl Iterator<Item = (usize, &OsStr)> {
    range.filter_map(|index| invocation.positional(index).map(|value| (index, value)))
}

fn quote_transform_assignment(name: &str, context: &impl ExpansionContext) -> String {
    if let Some(value) = context.declaration_transform(name) {
        return value;
    }
    if context.is_associative_array(name) {
        let elements = context
            .array_keys(name)
            .into_iter()
            .filter_map(|key| {
                let key_text = key.to_str()?;
                let value = context.associative_array_element(name, key_text)?;
                Some(format!(
                    "[{}]={} ",
                    quote_associative_key(&key),
                    crate::shell_state::quote_parameter_assignment_value(&value)
                ))
            })
            .collect::<String>();
        return format!("declare -A {name}=({elements})");
    }
    if let Some(entries) = context.array_entries(name) {
        let elements = entries
            .into_iter()
            .map(|(index, value)| {
                format!(
                    "[{index}]={}",
                    crate::shell_state::quote_declaration_value(&value)
                )
            })
            .collect::<Vec<_>>()
            .join(" ");
        return format!("declare -a {name}=({elements})");
    }
    context
        .variable(name)
        .map(|value| format!("{name}={}", crate::shell_state::quote_set_value(&value)))
        .unwrap_or_else(|| format!("{name}="))
}

fn quote_associative_key(value: &OsStr) -> String {
    let text = value.to_string_lossy();
    if valid_variable_name(&text) {
        text.into_owned()
    } else {
        crate::shell_state::quote_parameter_assignment_value(value)
    }
}

fn quote_transform_escape(value: &str) -> String {
    let bytes = shell_text::bytes(value);
    let mut input = bytes.as_ref();
    let mut output = Vec::with_capacity(bytes.len());
    while let Some(position) = input.iter().position(|byte| *byte == b'\\') {
        output.extend_from_slice(&input[..position]);
        input = &input[position + 1..];
        if input.is_empty() {
            output.push(b'\\');
            break;
        }
        let before = output.len();
        if crate::printf::write_escape(&mut input, &mut output, crate::printf::EscapeMode::Echo)
            .unwrap_or(false)
        {
            break;
        }
        if output.len() == before && !input.is_empty() {
            output.push(b'\\');
        }
    }
    output.extend_from_slice(input);
    shell_text::from_bytes(&output).into_owned()
}

fn quote_transform_prompt(
    value: &str,
    status: i32,
    substitution_status: &mut Option<i32>,
    invocation: &Invocation,
    context: &mut impl ExpansionContext,
) -> io::Result<String> {
    let word = prompt_word(value).map_err(io::Error::other)?;
    let resolved = word.resolve(true, status, substitution_status, invocation, context)?;
    let mut output = String::with_capacity(resolved.text.len());
    let mut characters = resolved.text.chars().peekable();
    while let Some(character) = characters.next() {
        if character != '\\' {
            output.push(character);
            continue;
        }
        let Some(escape) = characters.next() else {
            output.push('\\');
            break;
        };
        match escape {
            '[' | ']' => {}
            'a' => output.push('\x07'),
            'e' => output.push('\x1b'),
            'n' => output.push('\n'),
            'r' => output.push('\r'),
            't' => output.push('\t'),
            'v' => {
                let version = context
                    .variable("BASH_VERSION")
                    .and_then(|value| value.into_string().ok())
                    .unwrap_or_default();
                output.push_str(&version.split('.').take(2).collect::<Vec<_>>().join("."));
            }
            _ => {
                output.push('\\');
                output.push(escape);
            }
        }
    }
    Ok(output)
}

pub(crate) fn quote_reusable(value: &str) -> String {
    if value
        .chars()
        .any(|character| shell_text::escaped_byte(character).is_some())
    {
        return crate::printf::ansi_c_quote(&shell_text::bytes(value));
    }
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('\'');
    for character in value.chars() {
        if character == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(character);
        }
    }
    quoted.push('\'');
    quoted
}

pub(crate) fn display_word(value: &str) -> String {
    if value
        .chars()
        .any(|character| shell_text::escaped_byte(character).is_some())
    {
        crate::printf::ansi_c_quote(&shell_text::bytes(value))
    } else {
        value.to_owned()
    }
}

fn quote_q_value(value: &str) -> String {
    let bytes = shell_text::bytes(value);
    if bytes.iter().any(|byte| *byte < 0x20 || *byte == 0x7f) {
        crate::printf::ansi_c_quote(&bytes)
    } else {
        quote_reusable(value)
    }
}

fn append_positional_at<'value>(
    word: &mut Word,
    values: impl Iterator<Item = (usize, &'value OsStr)>,
    expand_globs: bool,
    split_fields: bool,
    ifs: &FieldSeparators,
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
            let preserve_empty = !split_fields || (value.is_empty() && ifs.has_nonwhitespace());
            word.field_boundaries
                .push((word.text.len(), preserve_empty));
            let bytes = shell_text::bytes(value);
            let separators = ifs.ranges(&bytes);
            if split_fields
                && ifs.has_nonwhitespace()
                && let Some(separator) = separators.last()
                && !matches!(bytes[separator.start], b' ' | b'\t' | b'\n')
                && bytes[separator.end..]
                    .iter()
                    .all(|byte| matches!(byte, b' ' | b'\t' | b'\n'))
                && (separator.start == 0
                    || !bytes[..separator.start]
                        .iter()
                        .all(|byte| matches!(byte, b' ' | b'\t' | b'\n')))
            {
                word.field_boundaries.push((word.text.len(), true));
            }
        } else if split_fields && value.is_empty() && ifs.has_nonwhitespace() {
            word.preserve_empty = true;
        }
    }
    Ok(())
}

fn append_positional_star<'value>(
    word: &mut Word,
    values: impl Iterator<Item = (usize, &'value OsStr)>,
    separator: &str,
    expand_globs: bool,
    split_fields: bool,
    ifs: &FieldSeparators,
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
            let separator_start = word.text.len();
            append_positional_value(word, separator, expand_globs, split_fields, ifs);
            if !split_fields {
                word.pattern_literals
                    .extend(separator_start..word.text.len());
            }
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
    ifs: &FieldSeparators,
) {
    if !split_fields || ifs.is_empty() {
        append_expansion(word, value, expand_globs, false);
        return;
    }
    let bytes = shell_text::bytes(value);
    let separators = ifs.ranges(&bytes);
    if separators.is_empty() {
        append_expansion(word, value, expand_globs, false);
        return;
    }
    let mut start = 0;
    for separator in separators {
        append_expansion(
            word,
            &shell_text::from_bytes(&bytes[start..separator.start]),
            expand_globs,
            false,
        );
        if let [byte @ (b' ' | b'\t' | b'\n')] = bytes[separator.clone()]
            && !(separator.start == 0 && word.text.is_empty() && word.preserve_empty)
        {
            word.split_positions.push(word.text.len());
            word.text.push(char::from(byte));
        } else if separator.start == 0
            && word.text.is_empty()
            && word.preserve_empty
            && matches!(bytes[separator.start], b' ' | b'\t' | b'\n')
        {
            word.pattern_literals.push(word.text.len());
            word.text.push(char::from(bytes[separator.start]));
        } else {
            word.field_boundaries.push((word.text.len(), true));
        }
        start = separator.end;
    }
    append_expansion(
        word,
        &shell_text::from_bytes(&bytes[start..]),
        expand_globs,
        false,
    );
}

fn assignment_tilde_position(
    word: &Word,
    source_prefix: &str,
    array_elements: bool,
) -> Option<bool> {
    let offset = word.text.len().checked_sub(1)?;
    let delimiter = word.text.as_bytes()[offset];
    if !matches!(delimiter, b'=' | b':') || word.pattern_literals.contains(&offset) {
        return None;
    }
    let value = scalar_assignment(source_prefix)
        .map(|(_, value, _)| value)
        .or_else(|| indexed_assignment(source_prefix).map(|(_, _, value, _)| value))
        .or_else(|| {
            if array_elements {
                array_element_assignment(source_prefix).map(|(_, value, _)| value)
            } else {
                None
            }
        })?;
    if delimiter == b':' {
        Some(false)
    } else {
        value.is_empty().then_some(true)
    }
}

fn append_home(word: &mut Word, after_equals: bool) {
    let start = word.text.len();
    word.text.push('~');
    word.expansions.push(Expansion {
        start,
        end: word.text.len(),
        kind: ExpansionKind::Home { after_equals },
        expand_globs: false,
        split_fields: false,
        empty_field: EmptyField::Unchanged,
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
