use fancy_regex::{BytesMode, Regex, RegexBuilder};

pub(crate) fn compile_pattern(
    pattern: &str,
    extended: bool,
    insensitive: bool,
) -> Result<Regex, fancy_regex::Error> {
    let pattern = if extended {
        pattern.to_owned()
    } else {
        bre_to_ere(pattern)
    };
    byte_pattern_builder(&pattern, insensitive, false).build()
}

pub(crate) fn byte_pattern_builder(
    pattern: &str,
    insensitive: bool,
    dot_matches_new_line: bool,
) -> RegexBuilder {
    let mut builder = RegexBuilder::new(pattern);
    builder
        .bytes_mode(BytesMode::Ascii)
        .case_insensitive(insensitive)
        .dot_matches_new_line(dot_matches_new_line);
    builder
}

pub(crate) fn bre_to_ere(pattern: &str) -> String {
    let mut result = String::with_capacity(pattern.len());
    let mut characters = pattern.char_indices().peekable();
    while let Some((index, character)) = characters.next() {
        if character == '\\' {
            if let Some((_, next)) = characters.next() {
                if !matches!(next, '+' | '?' | '|' | '(' | ')' | '{' | '}') {
                    result.push('\\');
                }
                result.push(next);
            } else {
                result.push('\\');
            }
        } else if character == '['
            && let Some(end) = bracket_end(pattern.as_bytes(), index)
        {
            result.push_str(&pattern[index..end]);
            while characters.next_if(|&(index, _)| index < end).is_some() {}
        } else {
            if matches!(character, '+' | '?' | '|' | '(' | ')' | '{' | '}') {
                result.push('\\');
            }
            result.push(character);
        }
    }
    result
}

pub(crate) fn bracket_end(pattern: &[u8], start: usize) -> Option<usize> {
    let mut position = start + 1;
    if pattern.get(position) == Some(&b'^') {
        position += 1;
    }
    if pattern.get(position) == Some(&b']') {
        position += 1;
    }
    while let Some(&byte) = pattern.get(position) {
        match byte {
            b']' => return Some(position + 1),
            b'\\' if position + 1 < pattern.len() => position += 2,
            b'[' if matches!(pattern.get(position + 1), Some(b':' | b'.' | b'=')) => {
                let separator = pattern[position + 1];
                let tail = &pattern[position + 2..];
                let end = tail.windows(2).position(|pair| pair == [separator, b']'])?;
                position += end + 4;
            }
            _ => position += 1,
        }
    }
    None
}
