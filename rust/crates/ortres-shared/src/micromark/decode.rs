//! Character references and escapes in strings.
//!
//! Ported from decode-named-character-reference 1.3.0, micromark-util-decode-string 2.0.1,
//! micromark-util-decode-numeric-character-reference 2.0.2 (`index.js` of each) and
//! parse-entities 4.0.2, `lib/index.js` (with `attribute: true`).

use super::entities::{CHARACTER_ENTITIES, CHARACTER_ENTITIES_LEGACY};

pub fn decode_named_character_reference(name: &str) -> Option<&'static str> {
    CHARACTER_ENTITIES
        .binary_search_by(|(candidate, _)| (*candidate).cmp(name))
        .ok()
        .map(|index| CHARACTER_ENTITIES[index].1)
}

/// Whether more characters after `text` could still make it a named character reference.
pub fn starts_a_character_reference(text: &str) -> bool {
    let index = CHARACTER_ENTITIES.partition_point(|(candidate, _)| *candidate < text);
    let next = CHARACTER_ENTITIES.get(index);
    next.is_some_and(|(name, _)| name.starts_with(text))
}

fn is_noncharacter(code: u32) -> bool {
    (0xfdd0..=0xfdef).contains(&code) || code & 0xffff >= 0xfffe
}

pub fn decode_numeric_character_reference(value: &str, base: u32) -> char {
    u32::from_str_radix(value, base)
        .ok()
        .filter(|code| {
            !(*code < 9
                || *code == 11
                || (14..32).contains(code)
                || (127..160).contains(code)
                || is_noncharacter(*code))
        })
        .and_then(char::from_u32)
        .unwrap_or(char::REPLACEMENT_CHARACTER)
}

/// The name of the reference at the start of `text`, after its `&`, and what follows it.
fn terminated_reference(text: &str) -> Option<(&str, &str)> {
    let (name, rest) = text.split_once(';')?;
    let is = |digits: &str, max: usize, test: fn(&u8) -> bool| {
        (1..=max).contains(&digits.len()) && digits.as_bytes().iter().all(test)
    };
    let valid = match name.strip_prefix('#') {
        Some(numeric) => match numeric.strip_prefix(['x', 'X']) {
            Some(hex) => is(hex, 6, u8::is_ascii_hexdigit),
            None => is(numeric, 7, u8::is_ascii_digit),
        },
        None => is(name, 31, u8::is_ascii_alphanumeric),
    };
    valid.then_some((name, rest))
}

/// Decodes the escapes and references of Markdown.
pub fn decode_string(value: &str) -> String {
    let mut result = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(index) = rest.find(['\\', '&']) {
        result.push_str(&rest[..index]);
        let marker = &rest[index..=index];
        rest = &rest[index + 1..];
        if marker == "\\" {
            match rest.chars().next().filter(char::is_ascii_punctuation) {
                Some(escaped) => {
                    result.push(escaped);
                    rest = &rest[1..];
                }
                None => result.push_str(marker),
            }
            continue;
        }
        // Names have at most 31 characters, so a far `;` is not looked for.
        let near = rest
            .char_indices()
            .nth(33)
            .map_or(rest, |(end, _)| &rest[..end]);
        let Some((name, after)) = terminated_reference(near) else {
            result.push_str(marker);
            continue;
        };
        let decoded = match name.strip_prefix('#') {
            Some(numeric) => {
                let (digits, base) = match numeric.strip_prefix(['x', 'X']) {
                    Some(hex) => (hex, 16),
                    None => (numeric, 10),
                };
                result.push(decode_numeric_character_reference(digits, base));
                true
            }
            None => decode_named_character_reference(name)
                .map(|decoded| result.push_str(decoded))
                .is_some(),
        };
        if decoded {
            rest = &rest[near.len() - after.len()..];
        } else {
            result.push_str(marker);
        }
    }
    result.push_str(rest);
    result
}

/// What HTML shows for the numbers of Windows-1252 characters.
fn windows_1252(code: u32) -> Option<char> {
    const CHARACTERS: [char; 32] = [
        '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}', 'Ž',
        '\u{8f}', '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9d}',
        'ž', 'Ÿ',
    ];
    let index = usize::try_from(code.checked_sub(128)?).ok()?;
    CHARACTERS.get(index).copied()
}

/// The reference after a `&`, and how many bytes it takes.
fn attribute_reference(text: &str) -> Option<(String, usize)> {
    let bytes = text.as_bytes();
    let run = |from: usize, test: fn(&u8) -> bool| {
        bytes
            .iter()
            .skip(from)
            .take_while(|byte| test(byte))
            .count()
    };
    if bytes.first() == Some(&b'#') {
        let hex = matches!(bytes.get(1), Some(b'x' | b'X'));
        let (begin, size, base) = if hex {
            (2, run(2, u8::is_ascii_hexdigit), 16)
        } else {
            (1, run(1, u8::is_ascii_digit), 10)
        };
        if size == 0 {
            return None;
        }
        let end = begin + size;
        let code = u32::from_str_radix(&text[begin..end], base).unwrap_or(u32::MAX);
        let character = match code {
            0 => char::REPLACEMENT_CHARACTER,
            _ => windows_1252(code)
                .or_else(|| char::from_u32(code))
                .unwrap_or(char::REPLACEMENT_CHARACTER),
        };
        let terminated = bytes.get(end) == Some(&b';');
        return Some((character.to_string(), end + usize::from(terminated)));
    }

    let size = run(0, u8::is_ascii_alphanumeric);
    if bytes.get(size) == Some(&b';')
        && let Some(decoded) = decode_named_character_reference(&text[..size])
    {
        return Some((decoded.to_owned(), size + 1));
    }
    // Without its semicolon only an old name counts, and not when text goes on after it.
    let legacy = (1..=size)
        .rev()
        .map(|end| &text[..end])
        .find(|name| name.len() <= 6 && CHARACTER_ENTITIES_LEGACY.binary_search(name).is_ok())?;
    if bytes
        .get(legacy.len())
        .is_some_and(|byte| *byte == b'=' || byte.is_ascii_alphanumeric())
    {
        return None;
    }
    decode_named_character_reference(legacy).map(|decoded| (decoded.to_owned(), legacy.len()))
}

/// `parseEntities(value, {attribute: true})`.
pub fn parse_entities_in_attribute(value: &str) -> String {
    let mut result = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(index) = rest.find('&') {
        result.push_str(&rest[..index]);
        rest = &rest[index + 1..];
        match attribute_reference(rest) {
            Some((decoded, size)) => {
                result.push_str(&decoded);
                rest = &rest[size..];
            }
            None => result.push('&'),
        }
    }
    result.push_str(rest);
    result
}
