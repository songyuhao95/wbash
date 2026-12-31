use std::borrow::Cow;
use std::ffi::{OsStr, OsString};
use std::ops::Range;

const BYTE_ESCAPE: u32 = 0xe000;

pub(crate) fn escaped_byte(character: char) -> Option<u8> {
    let value = u32::from(character);
    (BYTE_ESCAPE + 0x80..=BYTE_ESCAPE + 0xff)
        .contains(&value)
        .then(|| (value - BYTE_ESCAPE) as u8)
}

pub(crate) fn byte_character(byte: u8) -> char {
    if byte.is_ascii() {
        char::from(byte)
    } else {
        char::from_u32(BYTE_ESCAPE + u32::from(byte)).unwrap()
    }
}

pub(crate) fn byte_indices(text: &str) -> impl Iterator<Item = (usize, u8)> {
    text.char_indices().flat_map(|(position, character)| {
        let mut storage = [0; 4];
        let length = if let Some(byte) = escaped_byte(character) {
            storage[0] = byte;
            1
        } else {
            character.encode_utf8(&mut storage).len()
        };
        storage
            .into_iter()
            .take(length)
            .map(move |byte| (position, byte))
    })
}

pub(crate) fn encode(text: &str) -> Cow<'_, str> {
    if !text
        .chars()
        .any(|character| escaped_byte(character).is_some())
    {
        return Cow::Borrowed(text);
    }
    let mut encoded = String::with_capacity(text.len());
    for character in text.chars() {
        if escaped_byte(character).is_some() {
            encoded.extend(
                character
                    .encode_utf8(&mut [0; 4])
                    .bytes()
                    .map(byte_character),
            );
        } else {
            encoded.push(character);
        }
    }
    Cow::Owned(encoded)
}

pub(crate) fn from_bytes(bytes: &[u8]) -> Cow<'_, str> {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return encode(text);
    }
    let mut encoded = String::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        encoded.push_str(&encode(chunk.valid()));
        encoded.extend(chunk.invalid().iter().copied().map(byte_character));
    }
    Cow::Owned(encoded)
}

pub(crate) fn bytes(text: &str) -> Cow<'_, [u8]> {
    if !text
        .chars()
        .any(|character| escaped_byte(character).is_some())
    {
        return Cow::Borrowed(text.as_bytes());
    }
    Cow::Owned(byte_indices(text).map(|(_, byte)| byte).collect())
}

pub(crate) fn decode_byte_markers(text: &str) -> String {
    text.chars()
        .map(|character| escaped_byte(character).map(char::from).unwrap_or(character))
        .collect()
}

pub(crate) fn native_bytes(argument: &OsStr) -> Cow<'_, [u8]> {
    #[cfg(windows)]
    if argument.to_str().is_none() {
        let encoded = from_native(argument);
        if let Some(text) = encoded.to_str() {
            return Cow::Owned(bytes(text).into_owned());
        }
    }
    Cow::Borrowed(argument.as_encoded_bytes())
}

pub(crate) fn from_native(argument: &OsStr) -> OsString {
    if let Some(text) = argument.to_str() {
        return encode(text).as_ref().into();
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;

        let mut bytes = Vec::new();
        for unit in char::decode_utf16(argument.encode_wide()) {
            match unit {
                Ok(character) => {
                    bytes.extend_from_slice(character.encode_utf8(&mut [0; 4]).as_bytes());
                }
                Err(error) if (0xdc80..=0xdcff).contains(&error.unpaired_surrogate()) => {
                    bytes.push((error.unpaired_surrogate() - 0xdc00) as u8);
                }
                Err(_) => return argument.to_owned(),
            }
        }
        from_bytes(&bytes).as_ref().into()
    }
    #[cfg(not(windows))]
    {
        from_bytes(argument.as_encoded_bytes()).as_ref().into()
    }
}

pub(crate) fn to_native(argument: &OsStr) -> Cow<'_, OsStr> {
    let Some(text) = argument.to_str() else {
        return Cow::Borrowed(argument);
    };
    let Cow::Owned(bytes) = bytes(text) else {
        return Cow::Borrowed(argument);
    };
    if let Ok(text) = std::str::from_utf8(&bytes) {
        return Cow::Owned(text.into());
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;

        let mut wide = Vec::new();
        for chunk in bytes.utf8_chunks() {
            wide.extend(chunk.valid().encode_utf16());
            wide.extend(chunk.invalid().iter().map(|byte| 0xdc00 + u16::from(*byte)));
        }
        Cow::Owned(OsString::from_wide(&wide))
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::ffi::OsStringExt;

        Cow::Owned(OsString::from_vec(bytes))
    }
}

pub(crate) fn character_boundaries(bytes: &[u8]) -> Vec<usize> {
    let mut boundaries = Vec::new();
    let mut offset = 0;
    for chunk in bytes.utf8_chunks() {
        boundaries.extend(
            chunk
                .valid()
                .char_indices()
                .map(|(index, _)| offset + index),
        );
        offset += chunk.valid().len();
        boundaries.extend(offset..offset + chunk.invalid().len());
        offset += chunk.invalid().len();
    }
    boundaries.push(bytes.len());
    boundaries
}

pub(crate) struct FieldSeparators {
    bytes: Vec<u8>,
    byte_locale: bool,
    boundaries: Vec<usize>,
}

impl FieldSeparators {
    pub(crate) fn new(text: &str, byte_locale: bool) -> Self {
        let bytes = bytes(text).into_owned();
        let boundaries = if byte_locale || bytes.is_ascii() {
            Vec::new()
        } else {
            character_boundaries(&bytes)
        };
        Self {
            bytes,
            byte_locale,
            boundaries,
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    pub(crate) fn has_nonwhitespace(&self) -> bool {
        self.bytes
            .iter()
            .any(|byte| !matches!(byte, b' ' | b'\t' | b'\n'))
    }

    pub(crate) fn first(&self) -> Cow<'_, str> {
        let end = self
            .boundaries
            .get(1)
            .copied()
            .unwrap_or_else(|| self.bytes.len().min(1));
        from_bytes(&self.bytes[..end])
    }

    pub(crate) fn contains(&self, unit: &[u8]) -> bool {
        if self.boundaries.is_empty() {
            return matches!(unit, [byte] if self.bytes.contains(byte));
        }
        self.boundaries
            .windows(2)
            .any(|ends| &self.bytes[ends[0]..ends[1]] == unit)
    }

    pub(crate) fn ranges(&self, input: &[u8]) -> Vec<Range<usize>> {
        if self.byte_locale || self.boundaries.is_empty() {
            return input
                .iter()
                .enumerate()
                .filter(|(_, byte)| self.bytes.contains(byte))
                .map(|(index, _)| index..index + 1)
                .collect();
        }
        character_boundaries(input)
            .windows(2)
            .map(|ends| ends[0]..ends[1])
            .filter(|range| self.contains(&input[range.clone()]))
            .collect()
    }
}
