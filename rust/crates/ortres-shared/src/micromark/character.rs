//! Character codes and classes.
//!
//! Ported from micromark-util-character 2.1.1, micromark-util-symbol 2.0.1,
//! micromark-util-classify-character 2.0.1 and
//! micromark-util-normalize-identifier 2.0.1 (`index.js` of each).

use icu_properties::CodePointMapData;
use icu_properties::props::GeneralCategory;

use crate::js_text::is_js_space;

/// A UTF-16 code unit, or one of the negative codes below.
pub type Code = i32;

pub const CARRIAGE_RETURN: Code = -5;
pub const LINE_FEED: Code = -4;
pub const CARRIAGE_RETURN_LINE_FEED: Code = -3;
pub const TAB: Code = -2;
pub const VIRTUAL_SPACE: Code = -1;
/// `null` in the JavaScript. Larger than every code, so `code < x` is false like there.
pub const EOF: Code = i32::MAX;

fn ascii(code: Code) -> Option<u8> {
    u8::try_from(code).ok().filter(u8::is_ascii)
}

pub fn ascii_alpha(code: Code) -> bool {
    ascii(code).is_some_and(|byte| byte.is_ascii_alphabetic())
}

pub fn ascii_alphanumeric(code: Code) -> bool {
    ascii(code).is_some_and(|byte| byte.is_ascii_alphanumeric())
}

pub fn ascii_digit(code: Code) -> bool {
    ascii(code).is_some_and(|byte| byte.is_ascii_digit())
}

pub fn ascii_hex_digit(code: Code) -> bool {
    ascii(code).is_some_and(|byte| byte.is_ascii_hexdigit())
}

pub fn ascii_punctuation(code: Code) -> bool {
    ascii(code).is_some_and(|byte| byte.is_ascii_punctuation())
}

pub fn ascii_atext(code: Code) -> bool {
    ascii(code).is_some_and(|byte| {
        matches!(byte, b'#'..=b'\'' | b'*' | b'+' | b'-'..=b'9' | b'=' | b'?' | b'A'..=b'Z' | b'^'..=b'~')
    })
}

/// Also true for line endings, tabs and virtual spaces, whose codes are negative.
pub fn ascii_control(code: Code) -> bool {
    code < 32 || code == 127
}

pub fn markdown_line_ending(code: Code) -> bool {
    code < TAB
}

pub fn markdown_line_ending_or_space(code: Code) -> bool {
    code < 0 || code == 32
}

pub fn markdown_space(code: Code) -> bool {
    code == TAB || code == VIRTUAL_SPACE || code == 32
}

fn unit(code: Code) -> Option<char> {
    u16::try_from(code)
        .ok()
        .and_then(|unit| char::from_u32(u32::from(unit)))
}

/// `/\p{P}|\p{S}/u` on one UTF-16 unit: halves of astral characters never match.
pub fn unicode_punctuation(code: Code) -> bool {
    if let Some(byte) = ascii(code) {
        return byte.is_ascii_punctuation();
    }
    unit(code).is_some_and(|character| {
        matches!(
            CodePointMapData::<GeneralCategory>::new().get(character),
            GeneralCategory::ConnectorPunctuation
                | GeneralCategory::DashPunctuation
                | GeneralCategory::OpenPunctuation
                | GeneralCategory::ClosePunctuation
                | GeneralCategory::InitialPunctuation
                | GeneralCategory::FinalPunctuation
                | GeneralCategory::OtherPunctuation
                | GeneralCategory::MathSymbol
                | GeneralCategory::CurrencySymbol
                | GeneralCategory::ModifierSymbol
                | GeneralCategory::OtherSymbol
        )
    })
}

pub fn unicode_whitespace(code: Code) -> bool {
    unit(code).is_some_and(is_js_space)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CharacterGroup {
    Whitespace,
    Punctuation,
    Other,
}

pub fn classify_character(code: Code) -> CharacterGroup {
    if code == EOF || markdown_line_ending_or_space(code) || unicode_whitespace(code) {
        CharacterGroup::Whitespace
    } else if unicode_punctuation(code) {
        CharacterGroup::Punctuation
    } else {
        CharacterGroup::Other
    }
}

pub fn normalize_identifier(value: &str) -> String {
    let mut collapsed = String::with_capacity(value.len());
    for character in value.chars() {
        if !matches!(character, '\t' | '\n' | '\r' | ' ') {
            collapsed.push(character);
        } else if !collapsed.ends_with(' ') {
            collapsed.push(' ');
        }
    }
    let trimmed = collapsed.strip_prefix(' ').unwrap_or(&collapsed);
    let trimmed = trimmed.strip_suffix(' ').unwrap_or(trimmed);
    trimmed.to_lowercase().to_uppercase()
}
