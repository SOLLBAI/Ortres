#![allow(dead_code)]

//! Port of `apps/server/src/device/easProjectId.ts`: read Expo's project id from static
//! config literals without executing code.

use std::path::{Path, PathBuf};

use serde_json::Value;

const CONFIG_FILES: [&str; 5] = [
    "app.config.ts",
    "app.config.mts",
    "app.config.js",
    "app.config.mjs",
    "app.config.cjs",
];
const JSON_CONFIG_FILES: [&str; 2] = ["app.config.json", "app.json"];
const UUID: &str = r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$";
const QUOTED_PROJECT_ID: &str = r##"\bprojectId["']?\s*:\s*["'`]([^"'`\n]*)["'`](?=(?:\s|\/\/[^\n\r\u2028\u2029]*(?:[\n\r\u2028\u2029]|$)|\/\*(?:[^*]|\*(?!\/))*\*\/)*(?:[,;})\]]|$))"##;
const PROJECT_ID_MENTION: &str = r"\bprojectId\b";
const MAX_CONFIG_LENGTH: usize = 256 * 1024;
const MAX_MENTIONS: usize = 32;
const SPREAD_LATER: &str = r"\.\.\.";
const SPREAD_FILLER: &str = r"(?:\s+|\/\/[^\n\r\u2028\u2029]*|\/\*(?:[^*]|\*(?!\/))*\*\/|\()";
const EXTRA_OF_CONFIG: &str =
    r#"config(?:\s*\??\.\s*extra|\s*(?:\?\.)?\s*\[\s*["'`]extra["'`]\s*\])"#;
const EAS_OF_CONFIG: &str = r#"config(?:\s*\??\.\s*extra|\s*(?:\?\.)?\s*\[\s*["'`]extra["'`]\s*\])(?:\s*\??\.\s*eas|\s*(?:\?\.)?\s*\[\s*["'`]eas["'`]\s*\])"#;
const HOLDER_END: &str = r"(?![\p{ID_Continue}$\u200c\u200d\\]|\s*(?:[.\[(]|\?(?!\?)))";
const HOLDER_AT: [&str; 2] = [EXTRA_OF_CONFIG, EAS_OF_CONFIG];
const CONFIG_AT: &str = r"config(?![\p{ID_Continue}$\u200c\u200d\\]|\s*(?:[.\[(]|\?(?!\?)))";
const CONFIG_PART_AT: &str = r"config(?:\s*\??\.\s*(?!extra(?![\p{ID_Continue}$]))([\p{ID_Start}$_][\p{ID_Continue}$\u200c\u200d]*))+(?![\p{ID_Continue}$\u200c\u200d\\]|\s*(?:[.\[(]|\?(?!\?)))";
const PART_OPENER: &str =
    r#"(?<=[{,]\s*["']?([\p{ID_Start}$_][\p{ID_Continue}$\u200c\u200d]*)["']?\s*:\s*[[{]\s*)"#;
const ASSIGNS_OVER: &str = r"\bObject\s*\.\s*assign\b|\bassign\s*\(";
const REPLACES_HOLDER: &str = r#"(?:\.\s*(?:extra|eas)|\[\s*["'`](?:extra|eas)["'`]\s*\])\s*=(?!=)|\bdelete\b|\brequire\s*\(|\bimport\s*\((?!\s*(["'])expo\/config\1\s*\)\s*\.\s*[A-Z])"#;
const EXTRA_OR_EAS: &str = r#"(?:\b(extra|eas)|["'`](extra|eas)["'`]\s*\]?)\s*:\s*"#;
const SHORTHAND_EXTRA_OR_EAS: &str = r"(?<![.\p{ID_Continue}$])(?:extra|eas)\s*(?=[,}])";

#[derive(Debug, Clone, PartialEq, Eq)]
struct Eas {
    project_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Extra {
    eas: Option<Eas>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ExpoConfig {
    extra: Option<Extra>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DecodedAppJson {
    expo: Option<ExpoConfig>,
    extra: Option<Extra>,
}

fn is_js_whitespace(character: char) -> bool {
    matches!(
        character,
        '\u{0009}'..='\u{000D}'
            | ' '
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
            | '\u{FEFF}'
    )
}

fn char_at(text: &str, index: usize) -> Option<char> {
    text.get(index..).and_then(|rest| rest.chars().next())
}

fn char_before(text: &str, index: usize) -> Option<char> {
    text.get(..index)
        .and_then(|prefix| prefix.chars().next_back())
}

fn starts_with_at(text: &str, offset: usize, literal: &str) -> bool {
    text.get(offset..)
        .is_some_and(|rest| rest.starts_with(literal))
}

fn skip_whitespace(text: &str, mut index: usize) -> usize {
    while let Some(character) = char_at(text, index) {
        if !is_js_whitespace(character) {
            break;
        }
        index += character.len_utf8();
    }
    index
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn word_boundary_before(text: &str, index: usize) -> bool {
    let bytes = text.as_bytes();
    let current = bytes.get(index).is_some_and(|byte| is_word_byte(*byte));
    let previous = index
        .checked_sub(1)
        .and_then(|position| bytes.get(position))
        .is_some_and(|byte| is_word_byte(*byte));
    current != previous
}

fn word_boundary_after(text: &str, end: usize) -> bool {
    let bytes = text.as_bytes();
    let previous = end
        .checked_sub(1)
        .and_then(|position| bytes.get(position))
        .is_some_and(|byte| is_word_byte(*byte));
    let next = bytes.get(end).is_some_and(|byte| is_word_byte(*byte));
    previous != next
}

fn is_combining_mark(character: char) -> bool {
    matches!(
        character as u32,
        0x0300..=0x036F
            | 0x0483..=0x0489
            | 0x0591..=0x05BD
            | 0x0610..=0x061A
            | 0x064B..=0x065F
            | 0x0670
            | 0x06D6..=0x06ED
            | 0x0951..=0x0957
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x20D0..=0x20F0
            | 0xFE00..=0xFE0F
            | 0xFE20..=0xFE2F
    )
}

fn is_id_start_char(character: char) -> bool {
    character == '$' || character == '_' || character.is_alphabetic()
}

fn is_id_continue_char(character: char) -> bool {
    character == '$'
        || character == '_'
        || character.is_alphanumeric()
        || character == '\u{200c}'
        || character == '\u{200d}'
        || is_combining_mark(character)
}

fn parse_identifier(text: &str, offset: usize) -> Option<(String, usize)> {
    let first = char_at(text, offset)?;
    if !is_id_start_char(first) {
        return None;
    }
    let mut index = offset + first.len_utf8();
    while let Some(character) = char_at(text, index) {
        if !is_id_continue_char(character) {
            break;
        }
        index += character.len_utf8();
    }
    Some((text.get(offset..index)?.to_string(), index))
}

fn holder_end_ok(text: &str, offset: usize) -> bool {
    if let Some(character) = char_at(text, offset)
        && (character == '\\' || is_id_continue_char(character))
    {
        return false;
    }
    let after_space = skip_whitespace(text, offset);
    match char_at(text, after_space) {
        Some('.' | '[' | '(') => false,
        Some('?') => char_at(text, after_space + 1) == Some('?'),
        _ => true,
    }
}

fn matches_config_at(text: &str, offset: usize) -> bool {
    starts_with_at(text, offset, "config") && holder_end_ok(text, offset + 6)
}

fn matches_config_part_at(text: &str, offset: usize) -> Option<String> {
    if !starts_with_at(text, offset, "config") {
        return None;
    }
    let mut position = offset + 6;
    let mut last_name: Option<String> = None;
    loop {
        let saved = position;
        let mut cursor = skip_whitespace(text, position);
        if char_at(text, cursor) == Some('?') {
            cursor += 1;
        }
        if char_at(text, cursor) != Some('.') {
            position = saved;
            break;
        }
        cursor += 1;
        cursor = skip_whitespace(text, cursor);
        let Some((name, next)) = parse_identifier(text, cursor) else {
            position = saved;
            break;
        };
        if name == "extra" {
            return None;
        }
        last_name = Some(name);
        position = next;
    }
    let last_name = last_name?;
    if !holder_end_ok(text, position) {
        return None;
    }
    Some(last_name)
}

fn part_opener_capture(text: &str, spread_at: usize) -> Option<String> {
    let prefix = text.get(..spread_at)?;
    for (index, character) in prefix.char_indices() {
        if character != '{' && character != ',' {
            continue;
        }
        let mut cursor = index + 1;
        cursor = skip_whitespace(text, cursor);
        if matches!(char_at(text, cursor), Some('"' | '\'')) {
            cursor += 1;
        }
        let Some((name, next)) = parse_identifier(text, cursor) else {
            continue;
        };
        cursor = next;
        if matches!(char_at(text, cursor), Some('"' | '\'')) {
            cursor += 1;
        }
        cursor = skip_whitespace(text, cursor);
        if char_at(text, cursor) != Some(':') {
            continue;
        }
        cursor += 1;
        cursor = skip_whitespace(text, cursor);
        if !matches!(char_at(text, cursor), Some('[' | '{')) {
            continue;
        }
        cursor += 1;
        cursor = skip_whitespace(text, cursor);
        if cursor == spread_at {
            return Some(name);
        }
    }
    None
}

fn skip_spread_filler(text: &str, mut position: usize) -> usize {
    loop {
        let after_space = skip_whitespace(text, position);
        if after_space > position {
            position = after_space;
            continue;
        }
        if starts_with_at(text, position, "//") {
            let mut cursor = position + 2;
            while let Some(character) = char_at(text, cursor) {
                cursor += character.len_utf8();
                if matches!(character, '\n' | '\r' | '\u{2028}' | '\u{2029}') {
                    break;
                }
            }
            position = cursor;
            continue;
        }
        if starts_with_at(text, position, "/*") {
            match text.get(position + 2..).and_then(|rest| rest.find("*/")) {
                Some(relative) => {
                    position = position + 2 + relative + 2;
                    continue;
                }
                None => break,
            }
        }
        if char_at(text, position) == Some('(') {
            position += 1;
            continue;
        }
        break;
    }
    position
}

fn match_config_member(text: &str, position: usize, name: &str) -> Option<usize> {
    let mut cursor = skip_whitespace(text, position);
    if char_at(text, cursor) == Some('?') {
        cursor += 1;
    }
    if char_at(text, cursor) == Some('.') {
        cursor += 1;
        cursor = skip_whitespace(text, cursor);
        if starts_with_at(text, cursor, name) {
            return Some(cursor + name.len());
        }
    }
    let mut cursor = skip_whitespace(text, position);
    if starts_with_at(text, cursor, "?.") {
        cursor += 2;
    }
    cursor = skip_whitespace(text, cursor);
    if char_at(text, cursor) != Some('[') {
        return None;
    }
    cursor += 1;
    cursor = skip_whitespace(text, cursor);
    if !matches!(char_at(text, cursor), Some('"' | '\'' | '`')) {
        return None;
    }
    cursor += 1;
    if !starts_with_at(text, cursor, name) {
        return None;
    }
    cursor += name.len();
    if !matches!(char_at(text, cursor), Some('"' | '\'' | '`')) {
        return None;
    }
    cursor += 1;
    cursor = skip_whitespace(text, cursor);
    if char_at(text, cursor) != Some(']') {
        return None;
    }
    Some(cursor + 1)
}

fn matches_holder_at(text: &str, offset: usize, kind: &str) -> bool {
    if !starts_with_at(text, offset, "config") {
        return false;
    }
    let Some(mut position) = match_config_member(text, offset + 6, "extra") else {
        return false;
    };
    if kind == "eas" {
        let Some(next) = match_config_member(text, position, "eas") else {
            return false;
        };
        position = next;
    }
    holder_end_ok(text, position)
}

fn static_config_use(source: &str) -> &'static str {
    let mut spreads = 0_usize;
    let mut search_from = 0_usize;
    loop {
        let Some(relative) = source.get(search_from..).and_then(|rest| rest.find("...")) else {
            return if spreads > 0 { "spreads" } else { "unclear" };
        };
        let next = search_from + relative;
        let at = skip_spread_filler(source, next + 3);
        if matches_config_at(source, at) {
            spreads += 1;
            search_from = at;
            continue;
        }
        let part = matches_config_part_at(source, at);
        let opener = part_opener_capture(source, next);
        if let (Some(part_name), Some(opener_name)) = (&part, &opener)
            && opener_name == part_name
            && opener_name != "expo"
        {
            search_from = at;
            continue;
        }
        if !matches_holder_at(source, at, "extra") && !matches_holder_at(source, at, "eas") {
            return "replaces";
        }
        search_from = at;
    }
}

fn matches_assigns_over(source: &str) -> bool {
    let mut from = 0_usize;
    while let Some(relative) = source.get(from..).and_then(|rest| rest.find("Object")) {
        let position = from + relative;
        if word_boundary_before(source, position) {
            let mut cursor = skip_whitespace(source, position + 6);
            if char_at(source, cursor) == Some('.') {
                cursor += 1;
                cursor = skip_whitespace(source, cursor);
                if starts_with_at(source, cursor, "assign")
                    && word_boundary_after(source, cursor + 6)
                {
                    return true;
                }
            }
        }
        from = position + 1;
    }
    let mut from = 0_usize;
    while let Some(relative) = source.get(from..).and_then(|rest| rest.find("assign")) {
        let position = from + relative;
        if word_boundary_before(source, position) {
            let cursor = skip_whitespace(source, position + 6);
            if char_at(source, cursor) == Some('(') {
                return true;
            }
        }
        from = position + 1;
    }
    false
}

fn is_expo_config_type_import(text: &str, after_paren: usize) -> bool {
    let start = skip_whitespace(text, after_paren);
    let Some(quote) = char_at(text, start) else {
        return false;
    };
    if quote != '"' && quote != '\'' {
        return false;
    }
    let mut cursor = start + quote.len_utf8();
    if !starts_with_at(text, cursor, "expo/config") {
        return false;
    }
    cursor += "expo/config".len();
    if char_at(text, cursor) != Some(quote) {
        return false;
    }
    cursor += quote.len_utf8();
    cursor = skip_whitespace(text, cursor);
    if char_at(text, cursor) != Some(')') {
        return false;
    }
    cursor += 1;
    cursor = skip_whitespace(text, cursor);
    if char_at(text, cursor) != Some('.') {
        return false;
    }
    cursor += 1;
    cursor = skip_whitespace(text, cursor);
    matches!(char_at(text, cursor), Some('A'..='Z'))
}

fn matches_replaces_holder(source: &str) -> bool {
    let mut from = 0_usize;
    while let Some(relative) = source.get(from..).and_then(|rest| rest.find('.')) {
        let dot = from + relative;
        let mut cursor = skip_whitespace(source, dot + 1);
        let identifier = if starts_with_at(source, cursor, "extra") {
            Some("extra")
        } else if starts_with_at(source, cursor, "eas") {
            Some("eas")
        } else {
            None
        };
        if let Some(identifier) = identifier {
            cursor += identifier.len();
            cursor = skip_whitespace(source, cursor);
            if char_at(source, cursor) == Some('=') && char_at(source, cursor + 1) != Some('=') {
                return true;
            }
        }
        from = dot + 1;
    }
    let mut from = 0_usize;
    while let Some(relative) = source.get(from..).and_then(|rest| rest.find('[')) {
        let bracket = from + relative;
        let mut cursor = skip_whitespace(source, bracket + 1);
        if matches!(char_at(source, cursor), Some('"' | '\'' | '`')) {
            cursor += 1;
            let identifier = if starts_with_at(source, cursor, "extra") {
                Some("extra")
            } else if starts_with_at(source, cursor, "eas") {
                Some("eas")
            } else {
                None
            };
            if let Some(identifier) = identifier {
                cursor += identifier.len();
                if matches!(char_at(source, cursor), Some('"' | '\'' | '`')) {
                    cursor += 1;
                    cursor = skip_whitespace(source, cursor);
                    if char_at(source, cursor) == Some(']') {
                        cursor += 1;
                        cursor = skip_whitespace(source, cursor);
                        if char_at(source, cursor) == Some('=')
                            && char_at(source, cursor + 1) != Some('=')
                        {
                            return true;
                        }
                    }
                }
            }
        }
        from = bracket + 1;
    }
    for keyword in ["delete", "require", "import"] {
        let mut from = 0_usize;
        while let Some(relative) = source.get(from..).and_then(|rest| rest.find(keyword)) {
            let position = from + relative;
            if word_boundary_before(source, position) {
                if keyword == "delete" {
                    if word_boundary_after(source, position + keyword.len()) {
                        return true;
                    }
                } else {
                    let cursor = skip_whitespace(source, position + keyword.len());
                    if char_at(source, cursor) == Some('(') {
                        if keyword == "require" {
                            return true;
                        }
                        if !is_expo_config_type_import(source, cursor + 1) {
                            return true;
                        }
                    }
                }
            }
            from = position + 1;
        }
    }
    false
}

fn shorthand_extra_or_eas(source: &str) -> bool {
    for (index, _) in source.char_indices() {
        let literal_len = if starts_with_at(source, index, "extra") {
            Some("extra".len())
        } else if starts_with_at(source, index, "eas") {
            Some("eas".len())
        } else {
            None
        };
        let Some(length) = literal_len else {
            continue;
        };
        if let Some(previous) = char_before(source, index)
            && (previous == '.' || previous == '$' || is_id_continue_char(previous))
        {
            continue;
        }
        let cursor = skip_whitespace(source, index + length);
        if matches!(char_at(source, cursor), Some(',' | '}')) {
            return true;
        }
    }
    false
}

fn match_extra_or_eas_at(source: &str, index: usize) -> Option<(&'static str, usize)> {
    if word_boundary_before(source, index) {
        let name = if starts_with_at(source, index, "extra") {
            Some(("extra", 5_usize))
        } else if starts_with_at(source, index, "eas") {
            Some(("eas", 3_usize))
        } else {
            None
        };
        if let Some((name, length)) = name {
            let cursor = skip_whitespace(source, index + length);
            if char_at(source, cursor) == Some(':') {
                return Some((name, skip_whitespace(source, cursor + 1)));
            }
        }
    }
    if matches!(char_at(source, index), Some('"' | '\'' | '`')) {
        let mut cursor = index + 1;
        let name = if starts_with_at(source, cursor, "extra") {
            cursor += 5;
            Some("extra")
        } else if starts_with_at(source, cursor, "eas") {
            cursor += 3;
            Some("eas")
        } else {
            None
        };
        if let Some(name) = name
            && matches!(char_at(source, cursor), Some('"' | '\'' | '`'))
        {
            cursor += 1;
            cursor = skip_whitespace(source, cursor);
            if char_at(source, cursor) == Some(']') {
                cursor += 1;
                cursor = skip_whitespace(source, cursor);
            }
            if char_at(source, cursor) == Some(':') {
                return Some((name, skip_whitespace(source, cursor + 1)));
            }
        }
    }
    None
}

fn keeps_static_extra(source: &str) -> bool {
    if shorthand_extra_or_eas(source) {
        return false;
    }
    let mut entries = 0_usize;
    let mut index = 0_usize;
    while index < source.len() {
        if let Some((name, after_colon)) = match_extra_or_eas_at(source, index) {
            entries += 1;
            if entries > MAX_MENTIONS {
                return false;
            }
            let mut cursor = after_colon;
            if char_at(source, cursor) != Some('{') {
                return false;
            }
            cursor += 1;
            cursor = skip_spread_filler(source, cursor);
            if !starts_with_at(source, cursor, "...") {
                return false;
            }
            cursor += 3;
            cursor = skip_spread_filler(source, cursor);
            if !matches_holder_at(source, cursor, name) {
                return false;
            }
            index = after_colon;
            continue;
        }
        let Some(character) = char_at(source, index) else {
            break;
        };
        index += character.len_utf8();
    }
    true
}

fn is_uuid(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                *byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

fn find_project_id_ci(source: &str, from: usize, require_after_boundary: bool) -> Option<usize> {
    let bytes = source.as_bytes();
    let needle = b"projectid";
    let mut index = from;
    while let Some(window) = bytes.get(index..index.saturating_add(9)) {
        if window.eq_ignore_ascii_case(needle)
            && word_boundary_before(source, index)
            && (!require_after_boundary || word_boundary_after(source, index + 9))
        {
            return Some(index);
        }
        index += 1;
    }
    None
}

fn project_id_mention_count(source: &str) -> usize {
    let mut count = 0_usize;
    let mut from = 0_usize;
    while let Some(position) = find_project_id_ci(source, from, true) {
        count += 1;
        if count > MAX_MENTIONS {
            return count;
        }
        from = position + 1;
    }
    count
}

fn quoted_lookahead_ok(source: &str, mut position: usize) -> bool {
    loop {
        position = skip_whitespace(source, position);
        if starts_with_at(source, position, "//") {
            let mut cursor = position + 2;
            while let Some(character) = char_at(source, cursor) {
                cursor += character.len_utf8();
                if matches!(character, '\n' | '\r' | '\u{2028}' | '\u{2029}') {
                    break;
                }
            }
            position = cursor;
            continue;
        }
        if starts_with_at(source, position, "/*") {
            match source.get(position + 2..).and_then(|rest| rest.find("*/")) {
                Some(relative) => {
                    position = position + 2 + relative + 2;
                    continue;
                }
                None => return false,
            }
        }
        break;
    }
    match char_at(source, position) {
        None => true,
        Some(character) => matches!(character, ',' | ';' | '}' | ')' | ']'),
    }
}

struct QuotedMatch {
    id: String,
    end: usize,
}

fn parse_quoted_project_id_at(source: &str, start: usize) -> Option<QuotedMatch> {
    let mut cursor = start + 9;
    if matches!(char_at(source, cursor), Some('"' | '\'')) {
        cursor += 1;
    }
    cursor = skip_whitespace(source, cursor);
    if char_at(source, cursor) != Some(':') {
        return None;
    }
    cursor += 1;
    cursor = skip_whitespace(source, cursor);
    let quote = char_at(source, cursor)?;
    if !matches!(quote, '"' | '\'' | '`') {
        return None;
    }
    cursor += quote.len_utf8();
    let capture_start = cursor;
    let mut scan = cursor;
    loop {
        let character = char_at(source, scan)?;
        if matches!(character, '"' | '\'' | '`') {
            break;
        }
        if character == '\n' {
            return None;
        }
        scan += character.len_utf8();
    }
    let id = source.get(capture_start..scan)?.to_string();
    let closing = char_at(source, scan)?;
    let end = scan + closing.len_utf8();
    if !quoted_lookahead_ok(source, end) {
        return None;
    }
    Some(QuotedMatch { id, end })
}

fn find_quoted_project_ids(source: &str) -> Vec<QuotedMatch> {
    let mut matches = Vec::new();
    let mut from = 0_usize;
    while let Some(position) = find_project_id_ci(source, from, false) {
        match parse_quoted_project_id_at(source, position) {
            Some(found) => {
                from = found.end;
                matches.push(found);
            }
            None => from = position + 1,
        }
    }
    matches
}

fn decode_eas(value: &Value) -> Option<Eas> {
    let object = value.as_object()?;
    let project_id = match object.get("projectId") {
        None => None,
        Some(Value::String(text)) => Some(text.clone()),
        Some(_) => return None,
    };
    Some(Eas { project_id })
}

fn decode_extra(value: &Value) -> Option<Extra> {
    let object = value.as_object()?;
    let eas = match object.get("eas") {
        None => None,
        Some(value) => Some(decode_eas(value)?),
    };
    Some(Extra { eas })
}

fn decode_app_json(json: &str) -> Option<DecodedAppJson> {
    let value: Value = serde_json::from_str(json).ok()?;
    let object = value.as_object()?;
    let expo = match object.get("expo") {
        None => None,
        Some(value) => {
            let expo_object = value.as_object()?;
            let extra = match expo_object.get("extra") {
                None => None,
                Some(value) => Some(decode_extra(value)?),
            };
            Some(ExpoConfig { extra })
        }
    };
    let extra = match object.get("extra") {
        None => None,
        Some(value) => Some(decode_extra(value)?),
    };
    Some(DecodedAppJson { expo, extra })
}

/// `projectIdsOf`: `Some(ids)` or `None` when Node returns `null` (unknown).
pub fn project_ids_of(dir: &Path) -> Option<Vec<String>> {
    let mut ids: Vec<String> = Vec::new();
    if let Some(config_file) = CONFIG_FILES
        .iter()
        .find(|file| std::fs::metadata(dir.join(file)).is_ok())
    {
        let source = std::fs::read_to_string(dir.join(config_file))
            .unwrap_or_else(|_| "projectId".to_string());
        if source.encode_utf16().count() > MAX_CONFIG_LENGTH {
            return None;
        }
        let mentions = project_id_mention_count(&source);
        if mentions > MAX_MENTIONS {
            return None;
        }
        let entries = find_quoted_project_ids(&source);
        let quoted: Vec<&str> = entries.iter().map(|entry| entry.id.as_str()).collect();
        if quoted.len() != mentions
            || quoted.iter().any(|id| id.contains("${"))
            || matches_assigns_over(&source)
            || matches_replaces_holder(&source)
            || entries.iter().any(|entry| {
                source
                    .get(entry.end..)
                    .is_some_and(|rest| rest.contains("..."))
            })
        {
            return None;
        }
        if !quoted.iter().any(|id| is_uuid(id))
            && (static_config_use(&source) != "spreads" || !keeps_static_extra(&source))
        {
            return None;
        }
        for id in quoted {
            if is_uuid(id) {
                ids.push(id.to_ascii_lowercase());
            }
        }
    }
    for file in JSON_CONFIG_FILES {
        match std::fs::read_to_string(dir.join(file)) {
            Ok(content) => {
                let decoded = decode_app_json(&content)?;
                let extra = match decoded.expo.as_ref() {
                    Some(expo) => expo.extra.as_ref(),
                    None => decoded.extra.as_ref(),
                };
                if let Some(id) = extra
                    .and_then(|extra| extra.eas.as_ref())
                    .and_then(|eas| eas.project_id.as_deref())
                    && is_uuid(id)
                {
                    ids.push(id.to_ascii_lowercase());
                }
                break;
            }
            Err(error) => {
                if error.kind() == std::io::ErrorKind::NotFound {
                    continue;
                }
                return None;
            }
        }
    }
    Some(ids)
}

fn is_directory(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

fn child_directories(workspace_root: &Path, parent: &str) -> Vec<PathBuf> {
    let directory = workspace_root.join(parent);
    let Ok(read) = std::fs::read_dir(&directory) else {
        return Vec::new();
    };
    let mut children = Vec::new();
    for entry in read {
        let Ok(entry) = entry else {
            continue;
        };
        let path = entry.path();
        if is_directory(&path) {
            children.push(path);
        }
    }
    children
}

/// `findEasProjectId`: the one Expo project id a workspace names, or `None`.
pub fn find_eas_project_id(workspace_root: &Path) -> Option<String> {
    let mut directories = vec![workspace_root.to_path_buf()];
    directories.extend(child_directories(workspace_root, "apps"));
    directories.extend(child_directories(workspace_root, "packages"));
    let mut ids: Vec<Vec<String>> = Vec::with_capacity(directories.len());
    for directory in &directories {
        let found = project_ids_of(directory)?;
        ids.push(found);
    }
    let mut distinct: Vec<String> = Vec::new();
    for list in ids {
        for id in list {
            if !distinct.contains(&id) {
                distinct.push(id);
            }
        }
    }
    if distinct.len() == 1 {
        distinct.into_iter().next()
    } else {
        None
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use tempfile::tempdir;

    const ID_A: &str = "d763fcb8-d37c-41ea-a773-b54a0ab4a454";
    const ID_B: &str = "54d70eaf-b0a3-477a-a9cd-2cf81a5c84c9";

    fn app_json(id: &str) -> String {
        format!(r#"{{"expo":{{"extra":{{"eas":{{"projectId":"{id}"}}}}}}}}"#)
    }

    fn render(text: &str) -> String {
        text.replace("@A@", ID_A)
            .replace("@B@", ID_B)
            .replace("@REPEAT@", &"extra: { ...config.extra, ".repeat(40))
            .replace("@CLOSE@", &"}".repeat(40))
    }

    fn workspace(files: Vec<(&str, String)>) -> tempfile::TempDir {
        let dir = tempdir().unwrap();
        for (file, content) in files {
            let path = dir.path().join(file);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(path, content).unwrap();
        }
        dir
    }

    fn ws(files: &[(&str, String)]) -> tempfile::TempDir {
        workspace(files.to_vec())
    }

    #[test]
    fn reads_literal_project_id_without_running_config() {
        let dir = workspace(Vec::new());
        let root = dir.path();
        std::fs::create_dir_all(root.join("apps/mobile")).unwrap();
        std::fs::write(
            root.join("apps/mobile/app.config.ts"),
            format!(
                r#"import {{ writeFileSync }} from "node:fs";
      writeFileSync("config-ran", "");
      export default {{ extra: {{ eas: {{ projectId: "{ID_A}" }} }} }};"#
            ),
        )
        .unwrap();
        assert_eq!(find_eas_project_id(root), Some(ID_A.to_string()));
        assert!(!root.join("config-ran").exists());
    }

    #[test]
    fn falls_back_to_app_json_and_rejects_computed_id() {
        let static_only = ws(&[("app.json", app_json(ID_B))]);
        assert_eq!(
            find_eas_project_id(static_only.path()),
            Some(ID_B.to_string())
        );
        let computed = ws(&[(
            "app.config.ts",
            r#"const parts = ["d763fcb8", "d37c", "41ea", "a773", "b54a0ab4a454"];
        export default { extra: { eas: { projectId: parts.join("-") } } };"#
                .to_string(),
        )]);
        assert_eq!(find_eas_project_id(computed.path()), None);
    }

    type TableCase = (
        &'static str,
        Vec<(&'static str, String)>,
        Option<&'static str>,
    );

    #[test]
    fn handles_the_table_cases() {
        let cases: Vec<TableCase> = vec![
            (
                "reads the one project id a config names, whatever else it holds",
                vec![
                    (
                        "app.config.js",
                        render(r#"export default {
        assetBundlePatterns: ["**/*"],
        extra: { eas: { projectId: "@A@" }, firebase: { projectId: "my-app-12345" } },
      };
      /** docs */"#),
                    ),
                    ("app.json", app_json(ID_A)),
                ],
                Some(ID_A),
            ),
            (
                "gives no answer when a config names a project only some builds use",
                vec![
                    (
                        "app.config.ts",
                        render(r#"export default ({ config }) =>
        process.env.APP_VARIANT === "preview"
          ? { ...config, extra: { ...config.extra, eas: { projectId: "@B@" } } }
          : config;"#),
                    ),
                    ("app.json", app_json(ID_A)),
                ],
                None,
            ),
            (
                "gives no answer when a comment keeps an old project id",
                vec![(
                    "app.config.js",
                    render(r#"// projectId: "@B@" (the old production project)
        export default { extra: { eas: { projectId: "@A@" } } };"#),
                )],
                None,
            ),
            (
                "gives no answer when one app sets its project from a variable",
                vec![
                    (
                        "apps/mobile/app.config.ts",
                        r#"export default {
        extra: { eas: { projectId: process.env.EAS_PROJECT_ID } },
      };"#
                        .to_string(),
                    ),
                    ("apps/kiosk/app.json", app_json(ID_B)),
                ],
                None,
            ),
            (
                "gives no answer when a config changes the project id after naming it",
                vec![(
                    "app.config.js",
                    render(r#"export default ({ config }) => {
        config.extra = { eas: { projectId: "@A@" } };
        if (process.env.APP_ENV === "development") {
          config.extra.eas.projectId = process.env.DEV_PROJECT_ID;
        }
        return config;
      };"#),
                )],
                None,
            ),
            (
                "gives no answer when a spread after the project id may replace it",
                vec![(
                    "apps/mobile/app.config.js",
                    render(r#"import { eas } from "./app.shared.js";
        export default { extra: { eas: { projectId: "@A@", ...eas } } };"#),
                )],
                None,
            ),
            (
                "gives no answer when the config is assigned over after naming the project id",
                vec![(
                    "app.config.js",
                    render(r#"export default ({ config }) => {
        config.extra = { eas: { projectId: "@A@" } };
        Object.assign(config.extra.eas, JSON.parse(process.env.EAS_OVERRIDES ?? "{}"));
        return config;
      };"#),
                )],
                None,
            ),
            (
                "gives no answer when a config spreads another file over app.json's project id",
                vec![
                    (
                        "app.config.js",
                        r#"module.exports = ({ config }) => ({ ...config, ...require("./app.local.js") });"#
                            .to_string(),
                    ),
                    ("app.json", app_json(ID_A)),
                ],
                None,
            ),
            (
                "gives no answer when a dynamic config spreads nothing, which may or may not use app.json",
                vec![
                    (
                        "app.config.js",
                        r#"export default { name: "Mobile", slug: "mobile" };"#.to_string(),
                    ),
                    ("app.json", app_json(ID_A)),
                ],
                None,
            ),
            (
                "gives no answer when a config has more extra entries than are read",
                vec![
                    (
                        "app.config.js",
                        render(r#"module.exports = ({ config }) => ({ ...config, extra: { ...config.extra, @REPEAT@@CLOSE@ } });"#),
                    ),
                    ("app.json", app_json(ID_A)),
                ],
                None,
            ),
            (
                "reads app.json's id through extra and eas entries that spread their own",
                vec![
                    (
                        "app.config.js",
                        r#"module.exports = ({ config }) => ({
        ...config,
        extra: { ...config?.["extra"], eas: { ...config.extra?.eas, build: { experimental: true } }, other: 1 },
      });"#
                        .to_string(),
                    ),
                    ("app.json", app_json(ID_A)),
                ],
                Some(ID_A),
            ),
            (
                "reads app.json's id through a typed variant config that spreads parts of config",
                vec![
                    (
                        "app.config.js",
                        r#"/** @param {import('expo/config').ConfigContext} context */
      module.exports = ({ config }) => ({
        ...config,
        ios: { ...config.ios, infoPlist: { ...config?.ios.infoPlist, CFBundleDisplayName: "Dev" } },
        plugins: [...config.plugins, "expo-dev-client"],
      });"#
                        .to_string(),
                    ),
                    ("app.json", app_json(ID_A)),
                ],
                Some(ID_A),
            ),
            (
                "reads app.json's id through a config typed in a multi-line JSDoc or line comment",
                vec![
                    (
                        "app.config.js",
                        r#"// Types: import('expo/config').ExpoConfig
      /**
       * The dev variant of the app.
       * @param {import('expo/config').ConfigContext} context
       */
      module.exports = ({ config }) => ({ ...config, name: "Dev" });"#
                        .to_string(),
                    ),
                    ("app.json", app_json(ID_A)),
                ],
                Some(ID_A),
            ),
            (
                "gives no answer when a config spreads a part of config over the top, which may bring its own extra",
                vec![
                    (
                        "app.config.js",
                        r#"module.exports = ({ config }) => ({ ...config, ...config.preview });"#
                            .to_string(),
                    ),
                    (
                        "app.json",
                        format!(
                            r#"{{"expo":{{"extra":{{"eas":{{"projectId":"{ID_A}"}}}},"preview":{{"extra":{{"eas":{{"projectId":"{ID_B}"}}}}}}}}}}"#
                        ),
                    ),
                ],
                None,
            ),
            (
                "gives no answer when a config wraps a part of config under another key, as Expo reads expo",
                vec![
                    (
                        "app.config.js",
                        r#"module.exports = ({ config }) =>
        process.env.APP_VARIANT === "preview" ? { expo: { ...config.preview } } : { ...config };"#
                            .to_string(),
                    ),
                    (
                        "app.json",
                        format!(
                            r#"{{"expo":{{"extra":{{"eas":{{"projectId":"{ID_A}"}}}},"preview":{{"extra":{{"eas":{{"projectId":"{ID_B}"}}}}}}}}}}"#
                        ),
                    ),
                ],
                None,
            ),
            (
                "gives no answer when a config spreads a part into an expo entry, which Expo reads as the config",
                vec![
                    (
                        "app.config.js",
                        r#"module.exports = ({ config }) => ({ ...config, expo: { ...config.preview.expo } });"#
                            .to_string(),
                    ),
                    (
                        "app.json",
                        format!(
                            r#"{{"expo":{{"extra":{{"eas":{{"projectId":"{ID_A}"}}}},"preview":{{"expo":{{"extra":{{"eas":{{"projectId":"{ID_B}"}}}}}}}}}}}}"#
                        ),
                    ),
                ],
                None,
            ),
            (
                "gives no answer when a config spreads a part into a computed key",
                vec![
                    (
                        "app.config.js",
                        r#"module.exports = ({ config }) => ({ ...config, [[...config.keys]]: config.preview });"#
                            .to_string(),
                    ),
                    (
                        "app.json",
                        format!(
                            r#"{{"expo":{{"keys":["extra"],"extra":{{"eas":{{"projectId":"{ID_A}"}}}},"preview":{{"eas":{{"projectId":"{ID_B}"}}}}}}}}"#
                        ),
                    ),
                ],
                None,
            ),
            (
                "gives no answer when a template line that only looks like a comment replaces extra",
                vec![
                    (
                        "app.config.js",
                        render(r#"module.exports = ({ config }) => {
        const banner = `
/* ${(config.extra = config.preview.extra)} */`;
        return { ...config, name: banner };
      };"#),
                    ),
                    (
                        "app.json",
                        format!(
                            r#"{{"expo":{{"extra":{{"eas":{{"projectId":"{ID_A}"}}}},"preview":{{"extra":{{"eas":{{"projectId":"{ID_B}"}}}}}}}}}}"#
                        ),
                    ),
                ],
                None,
            ),
            (
                "reads a project id that follows spreads",
                vec![(
                    "app.config.js",
                    render(r#"export default ({ config }) => ({
        ...config,
        extra: { ...config.extra, eas: { ...(config.extra?.eas ?? {}), projectId: "@A@" } },
      });"#),
                )],
                Some(ID_A),
            ),
            (
                "gives no answer when an app.json Expo reads as JSON5 cannot be decoded here",
                vec![
                    (
                        "apps/mobile/app.json",
                        format!(
                            r#"{{
        // the mobile app
        "expo": {{ "extra": {{ "eas": {{ "projectId": "{ID_B}" }} }}, }},
      }}"#
                        ),
                    ),
                    ("apps/admin/app.json", app_json(ID_A)),
                ],
                None,
            ),
            (
                "reads only the first static config, like Expo",
                vec![
                    (
                        "app.config.json",
                        r#"{"expo":{"name":"Mobile"}}"#.to_string(),
                    ),
                    ("app.json", app_json(ID_A)),
                ],
                None,
            ),
            (
                "does not guess between an unwrapped static config and a wrapped one",
                vec![
                    (
                        "apps/mobile/app.config.json",
                        format!(r#"{{"extra":{{"eas":{{"projectId":"{ID_A}"}}}}}}"#),
                    ),
                    ("apps/kiosk/app.json", app_json(ID_B)),
                ],
                None,
            ),
            (
                "uses app.json when the config never mentions a project id",
                vec![
                    (
                        "app.config.js",
                        r#"export default ({ config }) => ({ ...config, name: "Mobile" });"#
                            .to_string(),
                    ),
                    ("app.json", app_json(ID_B)),
                ],
                Some(ID_B),
            ),
            (
                "does not fall back to root extra when expo exists without extra",
                vec![(
                    "app.json",
                    format!(
                        r#"{{"expo":{{}},"extra":{{"eas":{{"projectId":"{ID_A}"}}}}}}"#
                    ),
                )],
                None,
            ),
        ];
        assert_eq!(cases.len(), 24);
        for (name, files, expected) in cases {
            let dir = workspace(files);
            assert_eq!(
                find_eas_project_id(dir.path()).as_deref(),
                expected,
                "case: {name}"
            );
        }
    }

    #[test]
    fn rejects_comment_ending_in_non_lf_line_terminator() {
        let source = format!(
            r#"export default {{ extra: {{ eas: {{ projectId: "d763fcb8-" // prefix{} + "d37c-41ea-a773-b54a0ab4a454" }} }} }};"#,
            '\u{2028}'
        );
        let dir = workspace(vec![
            ("apps/mobile/app.config.ts", source),
            ("apps/kiosk/app.json", app_json(ID_B)),
        ]);
        assert_eq!(find_eas_project_id(dir.path()), None);
    }

    #[test]
    fn rejects_unreadable_config_and_disagreeing_apps() {
        for file in ["app.json", "app.config.json"] {
            let dir = workspace(vec![("apps/two/app.json", app_json(ID_B))]);
            std::fs::create_dir_all(dir.path().join("apps/one").join(file)).unwrap();
            assert_eq!(find_eas_project_id(dir.path()), None, "{file}");
        }
        let different = workspace(vec![
            ("apps/one/app.json", app_json(ID_A)),
            ("apps/two/app.json", app_json(ID_B)),
        ]);
        assert_eq!(find_eas_project_id(different.path()), None);
        let readme = workspace(vec![("README.md", "no app".to_string())]);
        assert_eq!(find_eas_project_id(readme.path()), None);
    }
}
