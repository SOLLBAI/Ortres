//! `TextDecoder` for the code pages of RTF. `apps/server/scripts/rust-document-text-tables.ts`
//! takes the tables from Node. They are read when a document needs them and dropped with it.
//!
//! Unlike there, no four bytes make up one character in `gbk`: RTF writes such a character as `\u`.

use std::collections::HashMap;

use serde::Deserialize;

const SINGLE_BYTE: &str = include_str!("code_pages/single_byte.json");
const SHIFT_JIS: &str = include_str!("code_pages/shift_jis.json");
const GBK: &str = include_str!("code_pages/gbk.json");
const EUC_KR: &str = include_str!("code_pages/euc_kr.json");
const BIG5: &str = include_str!("code_pages/big5.json");

const INVALID: char = char::REPLACEMENT_CHARACTER;
const FIRST_PAIR: u8 = 0x81;
const FIRST_IN_PAIR: u8 = 0x40;

/// Named as for `TextDecoder`.
pub type CodePage = &'static str;

/// `\fcharset`
pub fn of_font(charset: f64) -> Option<CodePage> {
    Some(match whole(charset)? {
        0 => "windows-1252",
        77 => "macintosh",
        128 => "shift_jis",
        129 => "euc-kr",
        134 => "gbk",
        136 => "big5",
        161 => "windows-1253",
        162 => "windows-1254",
        163 => "windows-1258",
        177 => "windows-1255",
        178 => "windows-1256",
        186 => "windows-1257",
        204 => "windows-1251",
        222 => "windows-874",
        238 => "windows-1250",
        255 => "ibm866",
        _ => return None,
    })
}

/// `\ansicpg` and `\cpg`
pub fn of_number(number: f64) -> Option<CodePage> {
    Some(match whole(number)? {
        0 | 1252 => "windows-1252",
        866 => "ibm866",
        874 => "windows-874",
        932 => "shift_jis",
        936 => "gbk",
        949 => "euc-kr",
        950 => "big5",
        1250 => "windows-1250",
        1251 => "windows-1251",
        1253 => "windows-1253",
        1254 => "windows-1254",
        1255 => "windows-1255",
        1256 => "windows-1256",
        1257 => "windows-1257",
        1258 => "windows-1258",
        10_000 => "macintosh",
        65_001 => "utf-8",
        _ => return None,
    })
}

fn whole(number: f64) -> Option<u32> {
    let whole = number.fract() == 0.0 && (0.0..=f64::from(u32::MAX)).contains(&number);
    whole.then_some(number as u32)
}

#[derive(Deserialize)]
struct DoubleByte {
    single: String,
    pairs: Vec<String>,
}

#[derive(Default)]
struct Table {
    /// From 0x80. A byte that is invalid alone can still start a pair.
    single: Vec<char>,
    /// By the first byte from 0x81 and the second one from 0x40. NUL where only the first byte is
    /// invalid and the second one counts by itself.
    pairs: Vec<Vec<char>>,
}

impl Table {
    fn load(page: CodePage) -> Self {
        let source = match page {
            "shift_jis" => SHIFT_JIS,
            "gbk" => GBK,
            "euc-kr" => EUC_KR,
            "big5" => BIG5,
            _ => {
                let pages: HashMap<String, String> =
                    serde_json::from_str(SINGLE_BYTE).unwrap_or_default();
                return Self {
                    single: pages
                        .get(page)
                        .map(|page| page.chars().collect())
                        .unwrap_or_default(),
                    pairs: Vec::new(),
                };
            }
        };
        let Ok(DoubleByte { single, pairs }) = serde_json::from_str(source) else {
            return Self::default();
        };
        Self {
            single: single.chars().collect(),
            pairs: pairs.iter().map(|row| row.chars().collect()).collect(),
        }
    }

    fn single(&self, byte: u8) -> char {
        let index = byte.checked_sub(0x80).map(usize::from);
        let char = index.and_then(|index| self.single.get(index));
        char.copied().unwrap_or(INVALID)
    }

    /// `None` if only the first byte is invalid.
    fn pair(&self, first: u8, second: u8) -> Option<char> {
        let row = self
            .pairs
            .get(usize::from(first.checked_sub(FIRST_PAIR)?))?;
        let char = row.get(usize::from(second.checked_sub(FIRST_IN_PAIR)?))?;
        (*char != '\0').then_some(*char)
    }
}

#[derive(Default)]
pub struct Decoders {
    tables: HashMap<CodePage, Table>,
}

impl Decoders {
    pub fn decode(&mut self, page: CodePage, bytes: &[u8]) -> String {
        if page == "utf-8" {
            let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
            return String::from_utf8_lossy(bytes).into_owned();
        }
        let table = self.tables.entry(page);
        let table = table.or_insert_with(|| Table::load(page));
        let mut text = String::with_capacity(bytes.len());
        let mut rest = bytes;
        while let Some((byte, behind)) = rest.split_first() {
            rest = behind;
            // As the converter that Node has for this code page.
            if *byte == 0x7f && page == "shift_jis" {
                text.push('\u{1a}');
                continue;
            }
            if byte.is_ascii() {
                text.push(char::from(*byte));
                continue;
            }
            let mut char = table.single(*byte);
            if char == INVALID
                && let Some((second, behind)) = rest.split_first()
                && let Some(pair) = table.pair(*byte, *second)
            {
                char = pair;
                rest = behind;
            }
            text.push(char);
        }
        text
    }
}
