//! `extractDocumentText` of `apps/server/src/provider/documentTextWorker.ts`: what becomes of the
//! parts that a format gives.

use std::time::Instant;

use ortres_shared::js_text::is_js_space;

/// In UTF-16 units.
pub const MAX_OUTPUT: usize = 1_000_000;
const TRUNCATED: &str = "\n\n[Extracted text truncated at document extraction limits.]";

/// Why a document gives no more text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    /// A limit is reached: the text so far counts.
    Truncated,
    /// The document is broken. The reason goes to the log at most, without what the document holds.
    Rejected(&'static str),
    /// Node ends its worker process for this; a thread has to stop by itself.
    TimedOut,
}

/// Half a surrogate pair can come alone in RTF and in a workbook, and its other half in the next
/// part, so the text is one of UTF-16 units.
pub struct Output {
    result: Vec<u16>,
    remaining: usize,
    cell_depth: usize,
    started: bool,
    space: bool,
    deadline: Instant,
}

impl Output {
    pub fn new(deadline: Instant) -> Self {
        Self {
            result: Vec::new(),
            remaining: MAX_OUTPUT,
            cell_depth: 0,
            started: false,
            space: false,
            deadline,
        }
    }

    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    pub fn check_time(&self) -> Result<(), Stop> {
        if Instant::now() < self.deadline {
            Ok(())
        } else {
            Err(Stop::TimedOut)
        }
    }

    pub fn push(&mut self, part: &str) -> Result<(), Stop> {
        self.push_units(part.encode_utf16())
    }

    /// Counts the raw text, so that white space which a cell collapses also ends.
    pub fn push_units(&mut self, part: impl IntoIterator<Item = u16>) -> Result<(), Stop> {
        let units = part.into_iter().take(self.remaining);
        if self.cell_depth > 0 {
            self.push_in_cell(units);
        } else {
            for unit in units {
                self.remaining -= 1;
                if unit != 0 {
                    self.result.push(unit);
                }
            }
        }
        if self.remaining == 0 {
            Err(Stop::Truncated)
        } else {
            Ok(())
        }
    }

    fn push_in_cell(&mut self, units: impl Iterator<Item = u16>) {
        let mut empty = true;
        let mut space = false;
        let mut has_text = false;
        for unit in units {
            self.remaining -= 1;
            if unit == 0 {
                continue;
            }
            empty = false;
            if is_space(unit) {
                space = true;
                continue;
            }
            if space && has_text || self.started && !has_text && (space || self.space) {
                self.result.push(u16::from(b' '));
            }
            self.result.push(unit);
            self.started = true;
            has_text = true;
            space = false;
        }
        self.space = space || empty && self.space;
    }

    /// Only for a cell without other text.
    pub fn push_fallback(&mut self, part: &str) -> Result<(), Stop> {
        if self.started {
            Ok(())
        } else {
            self.push(part)
        }
    }

    pub fn start_cell(&mut self) {
        if self.cell_depth == 0 {
            self.started = false;
            self.space = false;
        } else if self.started {
            self.space = true;
        }
        self.cell_depth += 1;
    }

    pub fn end_cell(&mut self) {
        self.cell_depth = self.cell_depth.saturating_sub(1);
        if self.cell_depth > 0 && self.started {
            self.space = true;
        }
    }

    /// The whole text, given how the document ended.
    pub fn finish(self, ended: Result<(), Stop>) -> Result<String, Stop> {
        let truncated = match ended {
            Ok(()) => false,
            Err(Stop::Truncated) => true,
            Err(stop) => return Err(stop),
        };
        let mut result = trim(collapse_blank_lines(&self.result));
        if !truncated {
            return if result.is_empty() {
                Err(Stop::Rejected("No text extracted"))
            } else {
                Ok(String::from_utf16_lossy(&result))
            };
        }
        if matches!(result.last(), Some(0xd800..=0xdbff)) {
            result.pop();
        }
        trim_end(&mut result);
        Ok(String::from_utf16_lossy(&result) + TRUNCATED)
    }
}

fn is_space(unit: u16) -> bool {
    char::from_u32(u32::from(unit)).is_some_and(is_js_space)
}

fn trim_end(text: &mut Vec<u16>) {
    while text.last().is_some_and(|unit| is_space(*unit)) {
        text.pop();
    }
}

fn trim(mut text: Vec<u16>) -> Vec<u16> {
    trim_end(&mut text);
    let start = text.iter().take_while(|unit| is_space(**unit)).count();
    text.split_off(start)
}

/// `text.replaceAll(/\n(?:[ \t]*\n){2,}/g, "\n\n")`
fn collapse_blank_lines(text: &[u16]) -> Vec<u16> {
    const LINE_FEED: u16 = 10;
    let mut result = Vec::with_capacity(text.len());
    let mut at = 0;
    while let Some(unit) = text.get(at) {
        at += 1;
        result.push(*unit);
        if *unit != LINE_FEED {
            continue;
        }
        let mut end = at;
        let mut lines = 0;
        while let Some(blank) = text[end..].iter().position(|unit| !matches!(unit, 9 | 32)) {
            if text[end + blank] != LINE_FEED {
                break;
            }
            end += blank + 1;
            lines += 1;
        }
        if lines >= 2 {
            result.push(LINE_FEED);
            at = end;
        }
    }
    result
}
