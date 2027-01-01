use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::PathBuf;

use crate::file_management::is_reparse_point;
use crate::files::windows_path;
use crate::shell::Word;
use crate::shell_text;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PatternLocale {
    Native,
    C,
    CUtf8,
}

impl PatternLocale {
    fn characters(self, text: &str) -> Vec<(usize, char)> {
        if self != Self::C {
            let bytes = shell_text::bytes(text);
            if let std::borrow::Cow::Borrowed(_) = bytes {
                return text.char_indices().collect();
            }
            if let Ok(decoded) = std::str::from_utf8(&bytes) {
                let positions: Vec<_> = shell_text::byte_indices(text)
                    .map(|(position, _)| position)
                    .collect();
                return decoded
                    .char_indices()
                    .map(|(index, character)| (positions[index], character))
                    .collect();
            }
        }
        shell_text::byte_indices(text)
            .map(|(position, byte)| (position, char::from(byte)))
            .collect()
    }

    pub(crate) fn map_case(self, character: char, uppercase: bool) -> char {
        if character.is_ascii() {
            return if uppercase {
                character.to_ascii_uppercase()
            } else {
                character.to_ascii_lowercase()
            };
        }
        let source_class = if uppercase {
            CharacterClass::Lower
        } else {
            CharacterClass::Upper
        };
        if self == Self::C || !source_class.matches(character, Self::CUtf8) {
            return character;
        }
        const MAPS: &[[u8; 12]] = include_bytes!("pattern-case.bin").as_chunks().0;
        let Ok(index) = MAPS.binary_search_by_key(&u32::from(character), |entry| {
            let [first, second, third, fourth, ..] = *entry;
            u32::from_le_bytes([first, second, third, fourth])
        }) else {
            return character;
        };
        let offset = if uppercase { 4 } else { 8 };
        let mapped = u32::from_le_bytes(MAPS[index][offset..offset + 4].try_into().unwrap());
        char::from_u32(mapped).unwrap_or(character)
    }
}

pub(crate) struct PathnameOptions {
    pub locale: PatternLocale,
    pub ascii_ranges: bool,
    pub case_insensitive: bool,
    pub nullglob: bool,
    pub dotglob: bool,
    pub failglob: bool,
    pub extglob: bool,
    pub globstar: bool,
    pub globignore: Vec<String>,
}

pub fn expand(word: Word, options: PathnameOptions) -> io::Result<Vec<OsString>> {
    let mut expanded = Vec::new();
    for field in word.split() {
        expanded.extend(expand_field(field, &options)?);
    }
    Ok(expanded)
}

pub fn matches_word(
    pattern: &Word,
    text: &str,
    locale: PatternLocale,
    extglob: bool,
    ascii_ranges: bool,
) -> bool {
    matches_word_with_case(pattern, text, locale, false, extglob, ascii_ranges)
}

pub fn matches_word_case_insensitive(
    pattern: &Word,
    text: &str,
    locale: PatternLocale,
    extglob: bool,
    ascii_ranges: bool,
) -> bool {
    matches_word_with_case(pattern, text, locale, true, extglob, ascii_ranges)
}

pub fn matches_word_bytes(
    pattern: &Word,
    text: &[u8],
    locale: PatternLocale,
    extglob: bool,
    ascii_ranges: bool,
) -> bool {
    matches_word_against_bytes(pattern, text, locale, false, extglob, ascii_ranges)
}

pub(crate) struct PatternMatcher {
    locale: PatternLocale,
    pattern_utf8: bool,
    native: Option<Vec<Atom>>,
    c: Option<Vec<Atom>>,
    native_fixed_length: Option<usize>,
    c_fixed_length: Option<usize>,
    case_insensitive: bool,
}

impl PatternMatcher {
    pub(crate) fn new(
        pattern: &Word,
        locale: PatternLocale,
        extglob: bool,
        case_insensitive: bool,
        ascii_ranges: bool,
    ) -> Self {
        let pattern_utf8 = std::str::from_utf8(&shell_text::bytes(&pattern.text)).is_ok();
        let native = compile_word(pattern, locale, extglob, ascii_ranges);
        let c = compile_word(pattern, PatternLocale::C, extglob, ascii_ranges);
        let native_fixed_length = native.as_deref().and_then(fixed_atom_length);
        let c_fixed_length = c.as_deref().and_then(fixed_atom_length);
        Self {
            locale,
            pattern_utf8,
            native,
            c,
            native_fixed_length,
            c_fixed_length,
            case_insensitive,
        }
    }

    pub(crate) fn matches_bytes(&self, text: &[u8]) -> bool {
        let utf8 = std::str::from_utf8(text).ok();
        let use_c = self.locale == PatternLocale::C || !self.pattern_utf8 || utf8.is_none();
        let (locale, pattern, name) = if use_c {
            (
                PatternLocale::C,
                self.c.as_deref(),
                text.iter().copied().map(char::from).collect::<Vec<_>>(),
            )
        } else {
            (
                self.locale,
                self.native.as_deref(),
                utf8.unwrap().chars().collect::<Vec<_>>(),
            )
        };
        pattern.is_some_and(|pattern| {
            match_ends(pattern, &name, 0, locale, self.case_insensitive, false)
                .contains(&name.len())
        })
    }

    pub(crate) fn fixed_length(&self, text: &[u8]) -> Option<usize> {
        if self.locale == PatternLocale::C
            || !self.pattern_utf8
            || std::str::from_utf8(text).is_err()
        {
            self.c_fixed_length
        } else {
            self.native_fixed_length
        }
    }

    pub(crate) fn is_valid(&self) -> bool {
        self.native.is_some() || self.c.is_some()
    }
}

fn fixed_atom_length(atoms: &[Atom]) -> Option<usize> {
    atoms.iter().try_fold(0, |length, atom| match atom {
        Atom::Literal(_) | Atom::Character | Atom::Class { .. } => Some(length + 1),
        Atom::Sequence | Atom::Extended(_, _) => None,
    })
}

fn matches_word_with_case(
    pattern: &Word,
    text: &str,
    locale: PatternLocale,
    case_insensitive: bool,
    extglob: bool,
    ascii_ranges: bool,
) -> bool {
    matches_word_against_bytes(
        pattern,
        &shell_text::bytes(text),
        locale,
        case_insensitive,
        extglob,
        ascii_ranges,
    )
}

fn matches_word_against_bytes(
    pattern: &Word,
    text: &[u8],
    locale: PatternLocale,
    case_insensitive: bool,
    extglob: bool,
    ascii_ranges: bool,
) -> bool {
    let utf8 = std::str::from_utf8(text).ok().filter(|_| {
        locale != PatternLocale::C && std::str::from_utf8(&shell_text::bytes(&pattern.text)).is_ok()
    });
    let (locale, name): (_, Vec<_>) = if let Some(text) = utf8 {
        (locale, text.chars().collect())
    } else {
        (
            PatternLocale::C,
            text.iter().copied().map(char::from).collect(),
        )
    };
    let Some(pattern_atoms) = compile_word(pattern, locale, extglob, ascii_ranges) else {
        return false;
    };
    match_ends(&pattern_atoms, &name, 0, locale, case_insensitive, false).contains(&name.len())
}

fn compile_word(
    pattern: &Word,
    locale: PatternLocale,
    extglob: bool,
    ascii_ranges: bool,
) -> Option<Vec<Atom>> {
    if pattern.pattern_escapes.is_empty() {
        return Some(compile(
            &pattern.text,
            &pattern.wildcards,
            &pattern.pattern_literals,
            0,
            locale,
            extglob,
            ascii_ranges,
        ));
    }
    let mut literal = String::new();
    let mut wildcards = Vec::new();
    let mut literals = Vec::new();
    let mut characters = pattern.text.char_indices();
    while let Some((index, character)) = characters.next() {
        if pattern.pattern_escapes.binary_search(&index).is_ok() {
            if let Some((_, escaped)) = characters.next() {
                literals.push(literal.len());
                literal.push(escaped);
                continue;
            }
            return None;
        }
        if pattern.wildcards.binary_search(&index).is_ok() {
            wildcards.push(literal.len());
        }
        if pattern.pattern_literals.binary_search(&index).is_ok() {
            literals.push(literal.len());
        }
        literal.push(character);
    }
    Some(compile(
        &literal,
        &wildcards,
        &literals,
        0,
        locale,
        extglob,
        ascii_ranges,
    ))
}

fn expand_field(word: Word, options: &PathnameOptions) -> io::Result<Vec<OsString>> {
    // `[` is both the bracket-test builtin name and the start of a bracket
    // expression.  An unterminated `[` is an ordinary literal rather than a
    // pattern that nullglob may remove from the command position.
    if word.text == "[" {
        return Ok(vec![word.text.into()]);
    }
    let first_wildcard = word
        .wildcards
        .first()
        .copied()
        .into_iter()
        .chain(extglob_positions(
            &word.text,
            &word.pattern_literals,
            0,
            options.extglob,
        ))
        .min();
    let Some(first_wildcard) = first_wildcard else {
        return Ok(vec![word.text.into()]);
    };
    let drive_prefix = if cfg!(windows)
        && matches!(word.text.as_bytes(), [drive, b':', ..] if drive.is_ascii_alphabetic())
    {
        2
    } else {
        0
    };
    let mut offset = word.text[..first_wildcard]
        .rfind(is_separator)
        .map_or(drive_prefix, |index| index + 1);
    let mut paths = vec![shell_text::to_native(OsStr::new(&word.text[..offset])).into_owned()];
    while offset < word.text.len() && !paths.is_empty() {
        if options.globstar
            && let Some(mut end) = globstar_end(&word, offset)
        {
            let mut component_start = offset;
            while let Some(next_end) = globstar_end(&word, end) {
                component_start = end;
                end = next_end;
            }
            let separators = &word.text[component_start + 2..end];
            let mut next = Vec::new();
            for path in paths {
                append_globstar_matches(
                    path,
                    separators,
                    end == word.text.len(),
                    options.dotglob,
                    &mut next,
                );
            }
            paths = next;
            offset = end;
            continue;
        }

        let remaining = &word.text[offset..];
        let component_length = remaining.find(is_separator).unwrap_or(remaining.len());
        let suffix_end = remaining[component_length..]
            .find(|character| !is_separator(character))
            .map_or(remaining.len(), |index| component_length + index);
        let component = &remaining[..component_length];
        let separators = &remaining[component_length..suffix_end];

        let first = word.wildcards.partition_point(|index| *index < offset);
        let last = word
            .wildcards
            .partition_point(|index| *index < offset + component_length);
        if first == last && !has_extglob(component, &word.pattern_literals, offset, options.extglob)
        {
            let literal = shell_text::to_native(OsStr::new(&remaining[..suffix_end]));
            for path in &mut paths {
                path.push(&literal);
            }
        } else {
            let atoms = compile(
                component,
                &word.wildcards[first..last],
                &word.pattern_literals,
                offset,
                options.locale,
                options.extglob,
                options.ascii_ranges,
            );
            let mut next = Vec::new();
            let include_hidden =
                component.starts_with('.') || options.extglob && atoms_begin_with_dot(&atoms);
            let effective_dotglob = options.dotglob || !options.globignore.is_empty();
            for path in paths {
                let Ok(entries) = fs::read_dir(glob_directory(&path)) else {
                    continue;
                };
                let names = entries
                    .filter_map(|entry| entry.ok().map(|entry| entry.file_name()))
                    .chain(
                        include_hidden
                            .then(|| [OsString::from("."), OsString::from("..")])
                            .into_iter()
                            .flatten(),
                    );
                for name in names {
                    let name_text = name.to_string_lossy();
                    let hidden = name_text.starts_with('.');
                    let matched = if hidden && !effective_dotglob {
                        include_hidden
                            && matches_hidden(
                                &atoms,
                                &name_text,
                                options.locale,
                                options.case_insensitive,
                            )
                    } else {
                        matches(&atoms, &name_text, options.locale, options.case_insensitive)
                    };
                    if matched {
                        let mut child = path.clone();
                        child.push(&name);
                        child.push(separators);
                        next.push(child);
                    }
                }
            }
            paths = next;
        }
        offset += suffix_end;
    }

    let directory_only = word.text.ends_with(is_separator);
    let strip_trailing_separator =
        options.globstar && !directory_only && globstar_group_count(&word) > 1;
    if strip_trailing_separator {
        for path in &mut paths {
            if let Some(text) = path.to_str() {
                let trimmed = text.trim_end_matches(is_separator);
                if trimmed.len() != text.len() {
                    *path = OsString::from(trimmed);
                }
            }
        }
    }
    if !options.globignore.is_empty() {
        paths.retain(|path| {
            let text = path.to_string_lossy();
            text != "."
                && text != ".."
                && !options
                    .globignore
                    .iter()
                    .any(|pattern| matches_pattern(pattern, &text))
        });
    }
    paths.retain(|path| {
        let path = windows_path(path);
        if directory_only {
            fs::metadata(path).is_ok_and(|metadata| metadata.is_dir())
        } else {
            fs::symlink_metadata(path).is_ok()
        }
    });
    if paths.is_empty() {
        return if options.failglob {
            Err(io::Error::other(format!("no match: {}", word.text)))
        } else if options.nullglob {
            Ok(Vec::new())
        } else {
            Ok(vec![word.text.into()])
        };
    }
    paths.sort_unstable();
    Ok(paths
        .iter()
        .map(|path| shell_text::from_native(path))
        .collect())
}

fn atoms_can_be_empty(atoms: &[Atom]) -> bool {
    atoms.iter().all(|atom| match atom {
        Atom::Literal(_) | Atom::Character | Atom::Class { .. } => false,
        Atom::Sequence => true,
        Atom::Extended(operator, alternatives) => {
            matches!(
                operator,
                ExtendedOperator::ZeroOrOne | ExtendedOperator::ZeroOrMore
            ) || alternatives
                .iter()
                .any(|alternative| atoms_can_be_empty(alternative))
        }
    })
}

fn atoms_begin_with_dot(atoms: &[Atom]) -> bool {
    let Some((first, rest)) = atoms.split_first() else {
        return false;
    };
    match first {
        Atom::Literal('.') => true,
        Atom::Literal(_) | Atom::Character | Atom::Sequence => false,
        Atom::Class { .. } => false,
        Atom::Extended(operator, alternatives) => {
            let alternative_starts_dot = alternatives
                .iter()
                .any(|alternative| atoms_begin_with_dot(alternative));
            match operator {
                ExtendedOperator::ExactlyOne | ExtendedOperator::Negate => alternative_starts_dot,
                ExtendedOperator::ZeroOrOne | ExtendedOperator::ZeroOrMore => {
                    alternative_starts_dot || atoms_begin_with_dot(rest)
                }
                ExtendedOperator::OneOrMore => {
                    alternative_starts_dot
                        || alternatives
                            .iter()
                            .any(|alternative| atoms_can_be_empty(alternative))
                            && atoms_begin_with_dot(rest)
                }
            }
        }
    }
}

fn globstar_end(word: &Word, offset: usize) -> Option<usize> {
    let remainder = word.text[offset..].strip_prefix("**")?;
    if (!remainder.is_empty() && !remainder.starts_with(is_separator))
        || word.wildcards.binary_search(&offset).is_err()
        || word.wildcards.binary_search(&(offset + 1)).is_err()
        || word.pattern_literals.binary_search(&offset).is_ok()
        || word.pattern_literals.binary_search(&(offset + 1)).is_ok()
    {
        return None;
    }
    Some(
        remainder
            .find(|character| !is_separator(character))
            .map_or(word.text.len(), |index| offset + 2 + index),
    )
}

fn globstar_group_count(word: &Word) -> usize {
    let mut groups = 0;
    let mut offset = 0;
    while offset < word.text.len() {
        if globstar_end(word, offset).is_some() {
            groups += 1;
        }
        offset += word.text[offset..].chars().next().map_or(1, char::len_utf8);
    }
    groups
}

fn append_globstar_matches(
    base: OsString,
    separators: &str,
    final_component: bool,
    include_hidden: bool,
    paths: &mut Vec<OsString>,
) {
    if !glob_directory(&base).is_dir() {
        return;
    }
    if !final_component || !base.is_empty() {
        paths.push(base.clone());
    }
    let include_files = separators.is_empty();
    let separator = separators.get(..1).unwrap_or("/");
    let mut pending = vec![base];
    while let Some(directory) = pending.pop() {
        let Ok(entries) = fs::read_dir(glob_directory(&directory)) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            if !include_hidden && name.to_string_lossy().starts_with('.') {
                continue;
            }
            let mut child = directory.clone();
            child.push(name);
            if include_files {
                paths.push(child.clone());
            }
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            let linked = is_reparse_point(&metadata);
            let traversable = !linked && metadata.is_dir();
            let directory_match =
                !include_files && (traversable || linked && windows_path(&child).is_dir());
            if directory_match || traversable {
                child.push(separator);
            }
            if directory_match {
                paths.push(child.clone());
            }
            if traversable {
                pending.push(child);
            }
        }
    }
}

fn glob_directory(path: &OsStr) -> PathBuf {
    windows_path(if path.is_empty() {
        OsStr::new(".")
    } else {
        path
    })
}

fn is_separator(character: char) -> bool {
    character == '/' || cfg!(windows) && character == '\\'
}

fn extglob_positions<'a>(
    text: &'a str,
    literals: &'a [usize],
    offset: usize,
    enabled: bool,
) -> impl Iterator<Item = usize> + 'a {
    text.char_indices().filter_map(move |(position, operator)| {
        let end = position + operator.len_utf8();
        (enabled
            && matches!(operator, '@' | '?' | '*' | '+' | '!')
            && literals.binary_search(&(offset + position)).is_err()
            && text[end..].starts_with('(')
            && literals.binary_search(&(offset + end)).is_err())
        .then_some(offset + position)
    })
}

fn has_extglob(text: &str, literals: &[usize], offset: usize, enabled: bool) -> bool {
    extglob_positions(text, literals, offset, enabled)
        .next()
        .is_some()
}

pub fn matches_pattern(pattern: &str, text: &str) -> bool {
    let mut literal = String::new();
    let mut wildcards = Vec::new();
    let mut literals = Vec::new();
    let pattern = shell_text::encode(pattern);
    let mut characters = pattern.chars();
    while let Some(character) = characters.next() {
        match character {
            '\\' => {
                literals.push(literal.len());
                literal.push(characters.next().unwrap_or('\\'));
                continue;
            }
            '*' | '?' | '[' => wildcards.push(literal.len()),
            _ => {}
        }
        literal.push(character);
    }
    matches(
        &compile(
            &literal,
            &wildcards,
            &literals,
            0,
            PatternLocale::Native,
            false,
            false,
        ),
        text,
        PatternLocale::Native,
        false,
    )
}

enum Atom {
    Literal(char),
    Character,
    Sequence,
    Extended(ExtendedOperator, Vec<Vec<Atom>>),
    Class {
        ranges: Vec<(char, char)>,
        classes: Vec<CharacterClass>,
        negated: bool,
        valid: bool,
        ascii_ranges: bool,
    },
}

#[derive(Clone, Copy)]
enum ExtendedOperator {
    ExactlyOne,
    ZeroOrOne,
    ZeroOrMore,
    OneOrMore,
    Negate,
}

fn compile(
    component: &str,
    wildcards: &[usize],
    literals: &[usize],
    offset: usize,
    locale: PatternLocale,
    extglob: bool,
    ascii_ranges: bool,
) -> Vec<Atom> {
    let characters = locale.characters(component);
    let mut atoms = Vec::new();
    let mut index = 0;
    while let Some(&(position, character)) = characters.get(index) {
        index += 1;
        let operator = if extglob && literals.binary_search(&(offset + position)).is_err() {
            match character {
                '@' => Some(ExtendedOperator::ExactlyOne),
                '?' => Some(ExtendedOperator::ZeroOrOne),
                '*' => Some(ExtendedOperator::ZeroOrMore),
                '+' => Some(ExtendedOperator::OneOrMore),
                '!' => Some(ExtendedOperator::Negate),
                _ => None,
            }
        } else {
            None
        };
        if let Some(operator) = operator
            && characters.get(index).is_some_and(|(opening, next)| {
                *next == '(' && literals.binary_search(&(offset + opening)).is_err()
            })
            && let Some((closing, alternatives)) =
                extended_alternatives(component, &characters, index, literals, offset)
        {
            atoms.push(Atom::Extended(
                operator,
                alternatives
                    .into_iter()
                    .map(|(start, end)| {
                        compile(
                            &component[start..end],
                            wildcards,
                            literals,
                            offset + start,
                            locale,
                            true,
                            ascii_ranges,
                        )
                    })
                    .collect(),
            ));
            index = closing + 1;
            continue;
        }
        let atom = if wildcards.binary_search(&(offset + position)).is_ok() {
            match character {
                '*' => Atom::Sequence,
                '?' => Atom::Character,
                '[' => {
                    if let Some((class, consumed)) =
                        compile_class(&characters[index..], literals, offset, locale, ascii_ranges)
                    {
                        index += consumed;
                        class
                    } else {
                        Atom::Literal('[')
                    }
                }
                _ => unreachable!(),
            }
        } else {
            Atom::Literal(character)
        };
        atoms.push(atom);
    }
    atoms
}

fn extended_alternatives(
    component: &str,
    characters: &[(usize, char)],
    opening: usize,
    literals: &[usize],
    offset: usize,
) -> Option<(usize, Vec<(usize, usize)>)> {
    let mut alternatives = Vec::new();
    let mut alternative_start = opening + 1;
    let mut nested = 0;
    let mut bracket = false;
    let mut index = opening + 1;
    while let Some(&(position, character)) = characters.get(index) {
        let literal = literals.binary_search(&(offset + position)).is_ok();
        if !literal {
            match character {
                '[' if !bracket => bracket = true,
                ']' if bracket => bracket = false,
                '(' if !bracket
                    && index > 0
                    && matches!(characters[index - 1].1, '@' | '?' | '*' | '+' | '!')
                    && literals
                        .binary_search(&(offset + characters[index - 1].0))
                        .is_err() =>
                {
                    nested += 1;
                    index += 1;
                }
                ')' if !bracket && nested > 0 => nested -= 1,
                ')' if !bracket => {
                    let start = characters
                        .get(alternative_start)
                        .map_or(component.len(), |(start, _)| *start);
                    alternatives.push((start, position));
                    return Some((index, alternatives));
                }
                '|' if !bracket && nested == 0 => {
                    let start = characters
                        .get(alternative_start)
                        .map_or(component.len(), |(start, _)| *start);
                    alternatives.push((start, position));
                    alternative_start = index + 1;
                }
                _ => {}
            }
        }
        index += 1;
    }
    None
}

fn compile_class(
    characters: &[(usize, char)],
    literals: &[usize],
    offset: usize,
    locale: PatternLocale,
    ascii_ranges: bool,
) -> Option<(Atom, usize)> {
    let is_literal = |position| literals.binary_search(&(offset + position)).is_ok();
    let negated = characters.first().is_some_and(|&(position, character)| {
        matches!(character, '!' | '^') && !is_literal(position)
    });
    let start = usize::from(negated);
    let mut remaining = &characters[start..];
    let mut ranges = Vec::new();
    let mut classes = Vec::new();
    let mut valid = true;
    let mut first_element = true;
    while let Some(&(position, character)) = remaining.first() {
        if character == ']' && !is_literal(position) && !first_element {
            let consumed = characters.len() - remaining.len() + 1;
            return Some((
                Atom::Class {
                    ranges,
                    classes,
                    negated,
                    valid,
                    ascii_ranges,
                },
                consumed,
            ));
        }
        first_element = false;
        let (element, rest) = bracket_element(remaining, &is_literal, locale);
        remaining = rest;
        match element {
            BracketElement::Character(first)
                if matches!(rest, [(dash, '-'), (end, next), ..]
                    if !is_literal(*dash) && (*next != ']' || is_literal(*end))) =>
            {
                let (end, rest) = bracket_element(&rest[1..], &is_literal, locale);
                remaining = rest;
                match end {
                    BracketElement::Character(last) => {
                        if valid {
                            ranges.push((first, last));
                        }
                    }
                    BracketElement::Ignored => {}
                    _ => {
                        valid = false;
                    }
                }
            }
            BracketElement::Character(character) | BracketElement::Equivalent(character)
                if valid =>
            {
                ranges.push((character, character));
            }
            BracketElement::Named(predicate) if valid => classes.push(predicate),
            BracketElement::Ignored => {}
            BracketElement::Invalid => valid = false,
            _ => {}
        }
    }
    None
}

enum BracketElement {
    Character(char),
    Equivalent(char),
    Named(CharacterClass),
    Ignored,
    Invalid,
}

fn bracket_element<'a>(
    characters: &'a [(usize, char)],
    is_literal: &impl Fn(usize) -> bool,
    locale: PatternLocale,
) -> (BracketElement, &'a [(usize, char)]) {
    if let [
        (opening, '['),
        (delimiter, kind @ (':' | '.' | '=')),
        content @ ..,
    ] = characters
        && !is_literal(*opening)
        && !is_literal(*delimiter)
        && let Some(end) = content.windows(2).position(|pair| {
            let [(separator, symbol), (closing, bracket)] = [pair[0], pair[1]];
            symbol == *kind && bracket == ']' && !is_literal(separator) && !is_literal(closing)
        })
        && content[..end]
            .iter()
            .all(|&(position, _)| !is_literal(position))
        && (*kind != '=' || end == 1)
    {
        let name: String = content[..end]
            .iter()
            .map(|&(_, character)| character)
            .collect();
        let element = match kind {
            ':' => CharacterClass::from_name(&name, locale).map(BracketElement::Named),
            '.' if locale == PatternLocale::CUtf8 && end == 1 => {
                Some(BracketElement::Character(content[0].1))
            }
            '.' => Some(
                collating_symbol(&name)
                    .map(BracketElement::Character)
                    .unwrap_or(BracketElement::Ignored),
            ),
            '=' if locale == PatternLocale::CUtf8 || content[0].1.is_ascii() => {
                Some(BracketElement::Equivalent(content[0].1))
            }
            '=' => None,
            _ => unreachable!(),
        };
        if element.is_none() {
            // Bash 4.4 treats an unknown class as an invalid element when the
            // bracket expression has another `]` to close it. Without that
            // closing bracket, the inner `[` is just a literal member and its
            // `]` closes the surrounding expression (e.g. `[[:al:]`).
            let rest = &content[end + 2..];
            if rest
                .iter()
                .any(|&(position, character)| character == ']' && !is_literal(position))
            {
                return (BracketElement::Invalid, rest);
            }
            return (BracketElement::Character(characters[0].1), &characters[1..]);
        }
        return (
            element.unwrap_or(BracketElement::Invalid),
            &content[end + 2..],
        );
    }
    (BracketElement::Character(characters[0].1), &characters[1..])
}

#[derive(Clone, Copy)]
enum CharacterClass {
    Upper,
    Lower,
    Alpha,
    Digit,
    Xdigit,
    Space,
    Print,
    Graph,
    Blank,
    Control,
    Punctuation,
    Alnum,
    Combining,
    CombiningLevel3,
    Ascii,
    Word,
}

impl CharacterClass {
    fn from_name(name: &str, locale: PatternLocale) -> Option<Self> {
        Some(match name {
            "upper" => Self::Upper,
            "lower" => Self::Lower,
            "alpha" => Self::Alpha,
            "digit" => Self::Digit,
            "xdigit" => Self::Xdigit,
            "space" => Self::Space,
            "print" => Self::Print,
            "graph" => Self::Graph,
            "blank" => Self::Blank,
            "cntrl" => Self::Control,
            "punct" => Self::Punctuation,
            "alnum" => Self::Alnum,
            "combining" if locale == PatternLocale::CUtf8 => Self::Combining,
            "combining_level3" if locale == PatternLocale::CUtf8 => Self::CombiningLevel3,
            "ascii" => Self::Ascii,
            "word" => Self::Word,
            _ => return None,
        })
    }

    fn matches(self, character: char, locale: PatternLocale) -> bool {
        if locale == PatternLocale::CUtf8 {
            return match self {
                Self::Ascii => character.is_ascii(),
                Self::Word => Self::Alnum.matches(character, locale) || character == '_',
                class => utf8_character_classes(character) & (1 << class as u16) != 0,
            };
        }
        match self {
            Self::Upper => character.is_ascii_uppercase(),
            Self::Lower => character.is_ascii_lowercase(),
            Self::Alpha => character.is_ascii_alphabetic(),
            Self::Digit => character.is_ascii_digit(),
            Self::Xdigit => character.is_ascii_hexdigit(),
            Self::Space => character.is_ascii_whitespace() || character == '\x0b',
            Self::Print => character.is_ascii_graphic() || character == ' ',
            Self::Graph => character.is_ascii_graphic(),
            Self::Blank => matches!(character, ' ' | '\t'),
            Self::Control => character.is_ascii_control(),
            Self::Punctuation => character.is_ascii_punctuation(),
            Self::Alnum => character.is_ascii_alphanumeric(),
            Self::Ascii => character.is_ascii(),
            Self::Word => character.is_ascii_alphanumeric() || character == '_',
            Self::Combining | Self::CombiningLevel3 => false,
        }
    }
}

fn utf8_character_classes(character: char) -> u16 {
    const RANGES: &[[u8; 6]] = include_bytes!("pattern-ctype.bin").as_chunks().0;
    let index = RANGES.partition_point(|range| {
        let [first, second, third, fourth, ..] = *range;
        u32::from_le_bytes([first, second, third, fourth]) <= u32::from(character)
    });
    let [.., low, high] = RANGES[index - 1];
    u16::from_le_bytes([low, high])
}

fn collating_symbol(name: &str) -> Option<char> {
    match name.as_bytes() {
        [byte] if byte.is_ascii() => return Some(char::from(*byte)),
        _ => {}
    }
    const CONTROLS: [&str; 32] = [
        "NUL",
        "SOH",
        "STX",
        "ETX",
        "EOT",
        "ENQ",
        "ACK",
        "alert",
        "backspace",
        "tab",
        "newline",
        "vertical-tab",
        "form-feed",
        "carriage-return",
        "SO",
        "SI",
        "DLE",
        "DC1",
        "DC2",
        "DC3",
        "DC4",
        "NAK",
        "SYN",
        "ETB",
        "CAN",
        "EM",
        "SUB",
        "ESC",
        "IS4",
        "IS3",
        "IS2",
        "IS1",
    ];
    if let Some(index) = CONTROLS.iter().position(|&label| label == name) {
        return char::from_u32(index as u32);
    }
    Some(match name {
        "BS" => '\x08',
        "HT" => '\t',
        "LF" => '\n',
        "VT" => '\x0b',
        "FF" => '\x0c',
        "CR" => '\r',
        "FS" => '\x1c',
        "GS" => '\x1d',
        "RS" => '\x1e',
        "US" => '\x1f',
        "space" => ' ',
        "exclamation-mark" => '!',
        "quotation-mark" => '"',
        "number-sign" => '#',
        "dollar-sign" => '$',
        "percent-sign" => '%',
        "ampersand" => '&',
        "apostrophe" => '\'',
        "left-parenthesis" => '(',
        "right-parenthesis" => ')',
        "asterisk" => '*',
        "plus-sign" => '+',
        "comma" => ',',
        "hyphen" | "hyphen-minus" | "minus" | "dash" => '-',
        "period" | "full-stop" => '.',
        "slash" | "solidus" => '/',
        "zero" => '0',
        "one" => '1',
        "two" => '2',
        "three" => '3',
        "four" => '4',
        "five" => '5',
        "six" => '6',
        "seven" => '7',
        "eight" => '8',
        "nine" => '9',
        "colon" => ':',
        "semicolon" => ';',
        "less-than-sign" => '<',
        "equals-sign" => '=',
        "greater-than-sign" => '>',
        "question-mark" => '?',
        "commercial-at" => '@',
        "left-square-bracket" => '[',
        "backslash" | "reverse-solidus" => '\\',
        "right-square-bracket" => ']',
        "circumflex" | "circumflex-accent" => '^',
        "underscore" => '_',
        "grave-accent" => '`',
        "left-brace" | "left-curly-bracket" => '{',
        "vertical-line" => '|',
        "right-brace" | "right-curly-bracket" => '}',
        "tilde" => '~',
        "DEL" => '\x7f',
        _ => return None,
    })
}

fn matches(pattern: &[Atom], name: &str, locale: PatternLocale, case_insensitive: bool) -> bool {
    let name: Vec<_> = if locale == PatternLocale::C {
        name.bytes().map(char::from).collect()
    } else {
        name.chars().collect()
    };
    match_ends(pattern, &name, 0, locale, case_insensitive, false).contains(&name.len())
}

fn matches_hidden(
    pattern: &[Atom],
    name: &str,
    locale: PatternLocale,
    case_insensitive: bool,
) -> bool {
    let name: Vec<_> = if locale == PatternLocale::C {
        name.bytes().map(char::from).collect()
    } else {
        name.chars().collect()
    };
    match_ends(pattern, &name, 0, locale, case_insensitive, true).contains(&name.len())
}

fn match_ends(
    pattern: &[Atom],
    name: &[char],
    start: usize,
    locale: PatternLocale,
    case_insensitive: bool,
    require_explicit_dot: bool,
) -> Vec<usize> {
    let mut positions = vec![start];
    for atom in pattern {
        let mut next = Vec::new();
        for position in positions {
            let explicit_dot = require_explicit_dot && position == 0 && name.first() == Some(&'.');
            match atom {
                Atom::Literal(literal)
                    if name.get(position).is_some_and(|character| {
                        *literal == *character
                            || case_insensitive && equal_ignoring_case(*literal, *character, locale)
                    }) =>
                {
                    next.push(position + 1);
                }
                Atom::Character if position < name.len() && !explicit_dot => {
                    next.push(position + 1);
                }
                Atom::Class {
                    ranges,
                    classes,
                    negated,
                    valid,
                    ascii_ranges,
                } if !explicit_dot
                    && name.get(position).is_some_and(|character| {
                        (!negated || *valid)
                            && (range_matches(ranges, *character, *ascii_ranges)
                                || case_insensitive
                                    && range_matches_case_insensitively(
                                        ranges,
                                        *character,
                                        locale,
                                        *ascii_ranges,
                                    )
                                || classes
                                    .iter()
                                    .any(|class| class.matches(*character, locale)))
                                != *negated
                    }) =>
                {
                    next.push(position + 1);
                }
                Atom::Sequence => {
                    if explicit_dot {
                        next.push(position);
                    } else {
                        next.extend(position..=name.len());
                    }
                }
                Atom::Extended(operator, alternatives) => {
                    next.extend(match_extended(
                        *operator,
                        alternatives,
                        name,
                        position,
                        locale,
                        case_insensitive,
                        require_explicit_dot,
                    ));
                }
                _ => {}
            }
        }
        next.sort_unstable();
        next.dedup();
        if next.is_empty() {
            return next;
        }
        positions = next;
    }
    positions
}

fn match_extended(
    operator: ExtendedOperator,
    alternatives: &[Vec<Atom>],
    name: &[char],
    position: usize,
    locale: PatternLocale,
    case_insensitive: bool,
    require_explicit_dot: bool,
) -> Vec<usize> {
    match operator {
        ExtendedOperator::ExactlyOne => alternatives
            .iter()
            .flat_map(|alternative| {
                match_ends(
                    alternative,
                    name,
                    position,
                    locale,
                    case_insensitive,
                    require_explicit_dot,
                )
            })
            .collect(),
        ExtendedOperator::ZeroOrOne => std::iter::once(position)
            .chain(alternatives.iter().flat_map(|alternative| {
                match_ends(
                    alternative,
                    name,
                    position,
                    locale,
                    case_insensitive,
                    require_explicit_dot,
                )
            }))
            .collect(),
        ExtendedOperator::ZeroOrMore | ExtendedOperator::OneOrMore => {
            let require_one = matches!(operator, ExtendedOperator::OneOrMore);
            let mut positions = Vec::new();
            let mut frontier = Vec::new();
            if !require_one {
                positions.push(position);
                frontier.push(position);
            } else {
                for alternative in alternatives {
                    frontier.extend(match_ends(
                        alternative,
                        name,
                        position,
                        locale,
                        case_insensitive,
                        require_explicit_dot,
                    ));
                }
                positions.extend(frontier.iter().copied());
            }
            let mut visited = positions.clone();
            while let Some(previous) = frontier.pop() {
                for alternative in alternatives {
                    for next in match_ends(
                        alternative,
                        name,
                        previous,
                        locale,
                        case_insensitive,
                        require_explicit_dot,
                    ) {
                        if !visited.contains(&next) {
                            visited.push(next);
                            frontier.push(next);
                            positions.push(next);
                        }
                    }
                }
            }
            positions
        }
        ExtendedOperator::Negate => {
            if require_explicit_dot && position == 0 && name.first() == Some(&'.') {
                return vec![position];
            }
            let excluded: Vec<_> = alternatives
                .iter()
                .flat_map(|alternative| {
                    match_ends(
                        alternative,
                        name,
                        position,
                        locale,
                        case_insensitive,
                        require_explicit_dot,
                    )
                })
                .collect();
            (position..=name.len())
                .filter(|end| !excluded.contains(end))
                .collect()
        }
    }
}

fn equal_ignoring_case(left: char, right: char, locale: PatternLocale) -> bool {
    if locale == PatternLocale::C {
        left.eq_ignore_ascii_case(&right)
    } else {
        left.to_lowercase().eq(right.to_lowercase())
    }
}

fn range_matches(ranges: &[(char, char)], character: char, ascii_ranges: bool) -> bool {
    ranges.iter().any(|&(start, end)| {
        !ascii_ranges || (start.is_ascii() && end.is_ascii() && character.is_ascii())
    } && start <= character && character <= end)
}

fn range_matches_case_insensitively(
    ranges: &[(char, char)],
    character: char,
    locale: PatternLocale,
    ascii_ranges: bool,
) -> bool {
    let normalize = |character: char| {
        if locale == PatternLocale::C {
            character.to_ascii_lowercase()
        } else {
            character.to_lowercase().next().unwrap_or(character)
        }
    };
    let character = normalize(character);
    ranges.iter().any(|&(start, end)| {
        let start = normalize(start);
        let end = normalize(end);
        (!ascii_ranges || (start.is_ascii() && end.is_ascii() && character.is_ascii()))
            && start <= character
            && character <= end
    })
}
