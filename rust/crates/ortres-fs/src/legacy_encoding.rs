//! Legacy text decoding for source, CSV and log files that are not UTF-8: UTF-16 with a BOM,
//! GBK/GB18030 and CP949/EUC-KR. The CJK byte-pair tables are the ones RTF uses.

use std::sync::LazyLock;

use serde_json::Value;

include!("legacy_encoding_tables.rs");

const GBK: &str = include_str!("../../ortresd/src/provider/document_text/code_pages/gbk.json");
const EUC_KR: &str =
    include_str!("../../ortresd/src/provider/document_text/code_pages/euc_kr.json");
const INVALID: char = char::REPLACEMENT_CHARACTER;
const FIRST_PAIR: u8 = 0x81;
const FIRST_IN_PAIR: u8 = 0x40;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyEncoding {
    Utf8,
    Utf16Le,
    Utf16Be,
    Gb18030,
    Cp949,
}

impl LegacyEncoding {
    pub fn name(self) -> &'static str {
        match self {
            Self::Utf8 => "utf-8",
            Self::Utf16Le => "utf-16le",
            Self::Utf16Be => "utf-16be",
            Self::Gb18030 => "gb18030",
            Self::Cp949 => "euc-kr",
        }
    }
}

struct Table {
    single: Vec<char>,
    pairs: Vec<Vec<char>>,
}

impl Table {
    fn load(source: &str) -> Self {
        let Ok(value) = serde_json::from_str::<Value>(source) else {
            return Self {
                single: Vec::new(),
                pairs: Vec::new(),
            };
        };
        let single = value
            .get("single")
            .and_then(Value::as_str)
            .map(|single| single.chars().collect())
            .unwrap_or_default();
        let pairs = value
            .get("pairs")
            .and_then(Value::as_array)
            .map(|rows| {
                rows.iter()
                    .map(|row| row.as_str().unwrap_or("").chars().collect())
                    .collect()
            })
            .unwrap_or_default();
        Self { single, pairs }
    }

    fn single(&self, byte: u8) -> Option<char> {
        let index = byte.checked_sub(0x80).map(usize::from)?;
        let character = *self.single.get(index)?;
        (character != INVALID && character != '\0').then_some(character)
    }

    fn pair(&self, first: u8, second: u8) -> Option<char> {
        let row = self
            .pairs
            .get(usize::from(first.checked_sub(FIRST_PAIR)?))?;
        let character = *row.get(usize::from(second.checked_sub(FIRST_IN_PAIR)?))?;
        (character != INVALID && character != '\0').then_some(character)
    }

    /// Strict decode: an invalid byte pair is an error unless it is the split end of a truncated
    /// file.
    fn decode(&self, bytes: &[u8], truncated: bool) -> Option<String> {
        let mut text = String::with_capacity(bytes.len());
        let mut rest = bytes;
        while let Some((byte, behind)) = rest.split_first() {
            rest = behind;
            if byte.is_ascii() {
                text.push(char::from(*byte));
                continue;
            }
            if let Some(character) = self.single(*byte) {
                text.push(character);
                continue;
            }
            let Some((second, behind)) = rest.split_first() else {
                return truncated.then_some(text);
            };
            match self.pair(*byte, *second) {
                Some(character) => {
                    text.push(character);
                    rest = behind;
                }
                None => return None,
            }
        }
        Some(text)
    }
}

static GBK_TABLE: LazyLock<Table> = LazyLock::new(|| Table::load(GBK));
static EUC_KR_TABLE: LazyLock<Table> = LazyLock::new(|| Table::load(EUC_KR));

/// `new TextDecoder(label, { fatal: true }).decode(bytes, { stream: truncated })` for the formats
/// Ortres accepts as text. `None` is the binary-file failure.
pub fn decode(bytes: &[u8], truncated: bool) -> Option<(String, LegacyEncoding)> {
    if let Some(rest) = bytes.strip_prefix(b"\xEF\xBB\xBF") {
        return decode_utf8(rest, truncated).map(|text| (text, LegacyEncoding::Utf8));
    }
    if let Some(rest) = bytes.strip_prefix(b"\xFF\xFE") {
        return decode_utf16(rest, truncated, false).map(|text| (text, LegacyEncoding::Utf16Le));
    }
    if let Some(rest) = bytes.strip_prefix(b"\xFE\xFF") {
        return decode_utf16(rest, truncated, true).map(|text| (text, LegacyEncoding::Utf16Be));
    }
    if bytes.contains(&0) {
        return None;
    }
    if let Some(text) = decode_utf8(bytes, truncated) {
        return Some((text, LegacyEncoding::Utf8));
    }
    let gbk = GBK_TABLE.decode(bytes, truncated);
    let korean = EUC_KR_TABLE.decode(bytes, truncated);
    match (gbk, korean) {
        (Some(gbk), Some(korean)) => {
            if is_korean(&korean, &gbk) {
                Some((korean, LegacyEncoding::Cp949))
            } else {
                Some((gbk, LegacyEncoding::Gb18030))
            }
        }
        (Some(gbk), None) => Some((gbk, LegacyEncoding::Gb18030)),
        (None, Some(korean)) => Some((korean, LegacyEncoding::Cp949)),
        (None, None) => None,
    }
}

fn decode_utf8(bytes: &[u8], truncated: bool) -> Option<String> {
    match std::str::from_utf8(bytes) {
        Ok(text) => Some(text.to_string()),
        Err(error) if truncated && error.error_len().is_none() => {
            std::str::from_utf8(&bytes[..error.valid_up_to()])
                .ok()
                .map(str::to_string)
        }
        Err(_) => None,
    }
}

fn decode_utf16(bytes: &[u8], truncated: bool, big_endian: bool) -> Option<String> {
    let mut units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|pair| {
            if big_endian {
                u16::from_be_bytes([pair[0], pair[1]])
            } else {
                u16::from_le_bytes([pair[0], pair[1]])
            }
        })
        .collect();
    if bytes.len() % 2 == 1 {
        if !truncated {
            return None;
        }
        // The byte limit split the last code unit.
    }
    if truncated
        && units
            .last()
            .is_some_and(|unit| (0xD800..=0xDBFF).contains(unit))
    {
        units.pop();
    }
    let mut text = String::new();
    for character in char::decode_utf16(units) {
        text.push(character.ok()?);
    }
    Some(text)
}

/// CP949 and GBK share almost every byte pair, so compare how many ordinary Hangul syllables the
/// Korean decode has against ordinary Hanzi the Chinese decode has. A tie keeps GBK.
fn is_korean(korean: &str, chinese: &str) -> bool {
    let hangul = korean
        .chars()
        .filter(|character| COMMON_HANGUL.contains(*character))
        .count();
    let hanzi = korean
        .chars()
        .filter(|character| {
            let code = u32::from(*character);
            (0x4E00..=0x9FFF).contains(&code) || (0xF900..=0xFAFF).contains(&code)
        })
        .count()
        + chinese
            .chars()
            .filter(|character| COMMON_HANZI.contains(*character))
            .count();
    hangul > 1 && hangul > hanzi
}
