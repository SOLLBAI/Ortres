//! `rtf` of `apps/server/src/provider/documentTextWorker.ts`.

use std::collections::HashMap;

use super::code_pages::{self, CodePage, Decoders};
use super::output::{MAX_OUTPUT, Output, Stop};

const MAX_DEPTH: usize = 128;
/// How far behind a backslash a control word is looked for.
const MAX_CONTROL: usize = 79;
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// Groups that hold no text of the document.
const SKIPPED: [&str; 15] = [
    "fonttbl",
    "colortbl",
    "stylesheet",
    "info",
    "pict",
    "object",
    "fldinst",
    "header",
    "headerf",
    "headerl",
    "headerr",
    "footer",
    "footerf",
    "footerl",
    "footerr",
];

#[derive(Clone, Copy)]
struct State {
    skip: bool,
    deleted: bool,
    hidden_text: bool,
    /// How many characters stand in for a `\u` in older readers.
    fallback: u64,
    font: Font,
    font_table: bool,
    font_file: bool,
    code_page: CodePage,
}

impl State {
    fn is_hidden(&self) -> bool {
        self.skip || self.deleted || self.hidden_text
    }
}

/// The bits of its number, since a control word can lack one.
type Font = u64;

fn font(number: f64) -> Font {
    if number.is_nan() {
        f64::NAN.to_bits()
    } else {
        // Makes one zero of both.
        (number + 0.0).to_bits()
    }
}

struct Reader<'o> {
    out: &'o mut Output,
    state: State,
    stack: Vec<State>,
    /// A font's `\cpg`, else its `\fcharset`, not the document code page, encodes the bytes written
    /// in that font. A `\cpg` inside `\fontfile` encodes the font's file name instead.
    fonts: HashMap<Font, CodePage>,
    default_font: Font,
    /// Bytes whose characters are not known yet.
    encoded: Vec<u8>,
    max_encoded: usize,
    decoders: Decoders,
    /// How many characters still stand in for the last `\u`.
    fallback: u64,
}

pub fn text(source: &[u8], out: &mut Output) -> Result<(), Stop> {
    if !source.starts_with(b"{\\rtf") {
        return Err(Stop::Rejected("Invalid RTF document"));
    }
    let mut reader = Reader {
        out,
        state: State {
            skip: false,
            deleted: false,
            hidden_text: false,
            fallback: 1,
            font: font(0.0),
            font_table: false,
            font_file: false,
            code_page: "windows-1252",
        },
        stack: Vec::new(),
        fonts: HashMap::new(),
        default_font: font(0.0),
        encoded: Vec::new(),
        max_encoded: source.len().min(MAX_OUTPUT * 3 + 4),
        decoders: Decoders::default(),
        fallback: 0,
    };
    let mut at = 0;
    while let Some(byte) = source.get(at) {
        at += 1;
        match byte {
            b'{' => {
                reader.flush()?;
                reader.fallback = 0;
                reader.stack.push(reader.state);
                if reader.stack.len() > MAX_DEPTH {
                    return Err(Stop::Truncated);
                }
            }
            b'}' => {
                reader.flush()?;
                reader.fallback = 0;
                if let Some(state) = reader.stack.pop() {
                    reader.state = state;
                }
            }
            b'\\' => {
                let end = source.len().min(at + MAX_CONTROL);
                at = at.saturating_add(reader.control(&source[at..end])?);
            }
            b'\n' | b'\r' => {}
            _ => reader.character(*byte)?,
        }
    }
    reader.flush()
}

impl Reader<'_> {
    fn flush(&mut self) -> Result<(), Stop> {
        if self.encoded.is_empty() {
            return Ok(());
        }
        let page = self.fonts.get(&self.state.font);
        let page = page.copied().unwrap_or(self.state.code_page);
        let text = self.decoders.decode(page, &self.encoded);
        self.encoded.clear();
        self.out.push(&text)
    }

    /// One written character, which can stand in for a `\u`.
    fn character(&mut self, byte: u8) -> Result<(), Stop> {
        if self.fallback > 0 {
            self.fallback -= 1;
            Ok(())
        } else if self.state.is_hidden() {
            Ok(())
        } else {
            self.push_byte(byte)
        }
    }

    fn push_byte(&mut self, byte: u8) -> Result<(), Stop> {
        // No supported multibyte code page uses bytes below 0x30 as trail bytes.
        let first_above = if self.encoded.is_empty() { 0x80 } else { 0x30 };
        if byte < first_above {
            self.flush()?;
            return self.out.push_units([u16::from(byte)]);
        }
        if self.encoded.len() == self.max_encoded {
            self.flush()?;
        }
        self.encoded.push(byte);
        Ok(())
    }

    /// Reads what follows a backslash, and gives how many bytes it takes.
    fn control(&mut self, rest: &[u8]) -> Result<usize, Stop> {
        if let [b'\'', high, low, ..] = rest
            && let (Some(high), Some(low)) = (hex_digit(*high), hex_digit(*low))
        {
            self.character(high * 16 + low)?;
            return Ok(3);
        }
        let letters = rest.iter().take_while(|byte| byte.is_ascii_alphabetic());
        let letters = letters.count();
        if letters > 0 {
            return self.control_word(rest, letters);
        }
        self.control_symbol(rest.first().copied())?;
        Ok(1)
    }

    fn control_symbol(&mut self, symbol: Option<u8>) -> Result<(), Stop> {
        if self.fallback > 0 {
            self.fallback -= 1;
            return Ok(());
        }
        let hidden = self.state.is_hidden();
        if let Some(byte @ (b'\\' | b'{' | b'}')) = symbol
            && !hidden
        {
            return self.push_byte(byte);
        }
        self.flush()?;
        match symbol {
            Some(b'*') => self.state.skip = true,
            _ if hidden => {}
            // A backslash before a line break is \par; TextEdit ends paragraphs this way.
            Some(b'\n' | b'\r') => self.out.push("\n")?,
            Some(b'~') => self.out.push("\u{a0}")?,
            Some(b'_') => self.out.push("\u{2011}")?,
            _ => {}
        }
        Ok(())
    }

    fn control_word(&mut self, rest: &[u8], letters: usize) -> Result<usize, Stop> {
        let (word, behind) = rest.split_at(letters);
        let word = std::str::from_utf8(word).unwrap_or_default();
        let sign = usize::from(behind.first() == Some(&b'-'));
        let digits = behind.iter().skip(sign);
        let digits = digits.take_while(|byte| byte.is_ascii_digit()).count();
        let number = if digits > 0 { sign + digits } else { 0 };
        let (number, behind) = behind.split_at(number);
        let value = std::str::from_utf8(number)
            .unwrap_or_default()
            .parse::<f64>();
        let value = value.unwrap_or(f64::NAN);
        let length = rest.len() - behind.len() + usize::from(behind.first() == Some(&b' '));

        let mut binary = 0;
        if word == "bin" {
            let count = count(value).ok_or(Stop::Rejected("Invalid RTF binary length"))?;
            binary = usize::try_from(count).unwrap_or(usize::MAX);
        }
        if self.fallback > 0 {
            self.fallback -= 1;
        } else {
            self.flush()?;
            self.apply(word, value)?;
        }
        Ok(length.saturating_add(binary))
    }

    fn apply(&mut self, word: &str, value: f64) -> Result<(), Stop> {
        let state = &mut self.state;
        if SKIPPED.contains(&word) {
            state.skip = true;
        }
        match word {
            "fonttbl" => state.font_table = true,
            "fontfile" => state.font_file = true,
            "deff" => {
                self.default_font = font(value);
                state.font = self.default_font;
            }
            "f" => {
                state.font = font(value);
                if state.font_table {
                    self.fonts.remove(&state.font);
                }
            }
            "fcharset" if state.font_table => {
                if value == 1.0 {
                    self.fonts.remove(&state.font);
                } else if let Some(page) = code_pages::of_font(value) {
                    self.fonts.insert(state.font, page);
                }
            }
            "cpg" if state.font_table && !state.font_file => {
                if let Some(page) = code_pages::of_number(value) {
                    self.fonts.insert(state.font, page);
                }
            }
            "deleted" => state.deleted = value != 0.0,
            "v" => state.hidden_text = value != 0.0,
            "plain" => {
                state.deleted = false;
                state.hidden_text = false;
                state.font = self.default_font;
            }
            "mac" => state.code_page = "macintosh",
            "ansicpg" => {
                let page = code_pages::of_number(value);
                state.code_page = page.ok_or(Stop::Rejected("Unsupported RTF code page"))?;
            }
            "uc" => {
                let count = count(value);
                state.fallback = count.ok_or(Stop::Rejected("Invalid RTF fallback count"))?;
            }
            "u" => {
                self.fallback = state.fallback;
                if !state.is_hidden() {
                    self.out.push_units([code_unit(value)])?;
                }
            }
            // Table structure survives tracked deletions; only the deleted cell text is dropped.
            "row" if !state.skip => self.out.push("\n")?,
            "cell" if !state.skip => self.out.push("\t")?,
            _ if state.is_hidden() => {}
            "par" | "line" | "sect" | "page" | "column" => self.out.push("\n")?,
            "tab" => self.out.push("\t")?,
            _ => {
                if let Some(symbol) = symbol(word) {
                    self.out.push(symbol)?;
                }
            }
        }
        Ok(())
    }
}

fn symbol(word: &str) -> Option<&'static str> {
    Some(match word {
        "endash" => "\u{2013}",
        "emdash" => "\u{2014}",
        "enspace" => "\u{2002}",
        "emspace" => "\u{2003}",
        "qmspace" => "\u{2005}",
        "lquote" => "\u{2018}",
        "rquote" => "\u{2019}",
        "ldblquote" => "\u{201c}",
        "rdblquote" => "\u{201d}",
        "bullet" => "\u{2022}",
        "zwj" => "\u{200d}",
        "zwnj" => "\u{200c}",
        "ltrmark" => "\u{200e}",
        "rtlmark" => "\u{200f}",
        _ => return None,
    })
}

fn hex_digit(byte: u8) -> Option<u8> {
    let digit = char::from(byte).to_digit(16)?;
    u8::try_from(digit).ok()
}

fn count(value: f64) -> Option<u64> {
    (0.0..=MAX_SAFE_INTEGER)
        .contains(&value)
        .then_some(value as u64)
}

/// `String.fromCharCode`, where a negative number counts from the end. Without a number it is 0.
fn code_unit(value: f64) -> u16 {
    let value = if value < 0.0 { value + 65_536.0 } else { value };
    // `as` makes 0 of what is no number.
    value.rem_euclid(65_536.0) as u16
}

#[cfg(test)]
#[path = "rtf_tests.rs"]
mod tests;
