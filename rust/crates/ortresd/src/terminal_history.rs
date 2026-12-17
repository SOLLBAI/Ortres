#![allow(dead_code)]

//! Bounded terminal history and inherited-history neutralization, ported from
//! `apps/server/src/terminal/Manager.ts`.

use crate::terminal_sequence::{GROUND, sequence_end, state_after};

pub const DEFAULT_HISTORY_LINE_LIMIT: usize = 5_000;
pub const DEFAULT_HISTORY_BYTE_LIMIT: usize = 8 * 1024 * 1024;
/// In UTF-16 code units, like Node.
pub const MAX_HISTORY_CHUNK_LENGTH: usize = 16 * 1024;
/// `INHERITED_INPUT_RESET`, byte for byte.
pub const INHERITED_INPUT_RESET: &str = "\u{1b}[?1049h\u{1b}[<100u\u{1b}[=0;1u\u{1b}[?1049l\u{1b}[?1;9;66;67;1000;1002;1003;1004;1005;1006;1015;2004l\u{1b}[?25;1035;1036h\u{1b}[<100u\u{1b}[=0;1u\u{1b}[>4m";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PersistenceCursor {
    pub generation: u64,
    /// Bytes appended since the last `clear`.
    pub offset: usize,
    pub file_bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistenceUpdate {
    pub data: String,
    pub append: bool,
    pub cursor: PersistenceCursor,
}

pub struct BoundedHistory {
    max_lines: usize,
    max_bytes: usize,
    buffer: String,
    start: usize,
    byte_len: usize,
    line_breaks: usize,
    last_byte: Option<u8>,
    state: u8,
    generation: u64,
    appended: usize,
}

fn count_line_breaks(text: &str) -> usize {
    text.bytes().filter(|byte| *byte == b'\n').count()
}

impl BoundedHistory {
    /// `new BoundedTerminalHistory(maxLines, initial, maxBytes)`.
    pub fn new(max_lines: usize, initial: &str, max_bytes: usize) -> Self {
        let mut history = Self {
            max_lines,
            max_bytes,
            buffer: String::new(),
            start: 0,
            byte_len: 0,
            line_breaks: 0,
            last_byte: None,
            state: GROUND,
            generation: 0,
            appended: 0,
        };
        history.append(initial);
        history
    }

    fn append_chunk(&mut self, data: &str) {
        self.buffer.push_str(data);
        self.byte_len += data.len();
        self.line_breaks += count_line_breaks(data);
        self.last_byte = data.as_bytes().last().copied();
    }

    fn remove_prefix(&mut self, bytes: usize) {
        if bytes == 0 {
            return;
        }
        let start = self.start;
        let (new_state, removed_newlines) =
            match self.buffer.get(start..start.saturating_add(bytes)) {
                Some(removed) => (state_after(self.state, removed), count_line_breaks(removed)),
                None => (self.state, 0),
            };
        self.state = new_state;
        self.byte_len = self.byte_len.saturating_sub(bytes);
        self.line_breaks = self.line_breaks.saturating_sub(removed_newlines);
        self.start = start.saturating_add(bytes).min(self.buffer.len());
        if self.byte_len == 0 {
            self.buffer.clear();
            self.start = 0;
            self.last_byte = None;
        }
    }

    fn trim(&mut self) {
        let trailing_newline = self.last_byte == Some(b'\n');
        let lines_to_drop =
            self.line_breaks as i128 + i128::from(!trailing_newline) - self.max_lines as i128;
        if lines_to_drop > 0 {
            let mut remaining = lines_to_drop;
            let mut cut = 0_usize;
            if let Some(kept) = self.buffer.get(self.start..) {
                for (index, byte) in kept.bytes().enumerate() {
                    if byte == b'\n' {
                        remaining -= 1;
                        if remaining == 0 {
                            cut = index + 1;
                            break;
                        }
                    }
                }
                if remaining > 0 {
                    cut = kept.len();
                }
            }
            self.remove_prefix(cut);
        }

        while self.byte_len > self.max_bytes {
            let excess = self.byte_len - self.max_bytes;
            let Some(kept) = self.buffer.get(self.start..) else {
                break;
            };
            let mut cut = 0_usize;
            let mut bytes = 0_usize;
            for character in kept.chars() {
                if bytes >= excess {
                    break;
                }
                let len = character.len_utf8();
                cut += len;
                bytes += len;
            }
            if cut == 0 {
                break;
            }
            self.remove_prefix(cut);
        }

        if self.state != GROUND && self.byte_len > 0 {
            let Some(kept) = self.buffer.get(self.start..) else {
                return;
            };
            let end = sequence_end(self.state, kept);
            let ended = kept
                .get(..end)
                .map(|removed| state_after(self.state, removed) == GROUND)
                .unwrap_or(false);
            if ended {
                self.remove_prefix(end);
            } else {
                let length = kept.len();
                self.remove_prefix(length);
            }
        }

        if self.byte_len == 0 {
            self.buffer.clear();
            self.start = 0;
            self.last_byte = None;
        } else if self.start > 0 && self.start >= self.buffer.len().div_ceil(2) {
            self.buffer.drain(..self.start);
            self.start = 0;
        }
    }

    pub fn append(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.appended += text.len();
        if self.max_bytes == 0 || self.max_lines == 0 {
            self.clear();
            if self.max_bytes > 0 && text.ends_with('\n') {
                self.buffer.clear();
                self.buffer.push('\n');
                self.byte_len = 1;
                self.line_breaks = 1;
                self.last_byte = Some(b'\n');
                self.state = GROUND;
            }
            return;
        }
        let mut chunk_start = 0_usize;
        let mut units = 0_usize;
        for (index, character) in text.char_indices() {
            let length = character.len_utf16();
            if units + length > MAX_HISTORY_CHUNK_LENGTH && index > chunk_start {
                if let Some(piece) = text.get(chunk_start..index) {
                    self.append_chunk(piece);
                    self.trim();
                }
                chunk_start = index;
                units = 0;
            }
            units += length;
        }
        if chunk_start < text.len()
            && let Some(piece) = text.get(chunk_start..)
        {
            self.append_chunk(piece);
            self.trim();
        }
    }

    pub fn clear(&mut self) {
        self.generation += 1;
        self.appended = 0;
        self.buffer.clear();
        self.start = 0;
        self.byte_len = 0;
        self.line_breaks = 0;
        self.last_byte = None;
        self.state = GROUND;
    }

    pub fn value(&self) -> &str {
        self.buffer.get(self.start..).unwrap_or("")
    }

    pub fn persistence_update(&self, previous: Option<&PersistenceCursor>) -> PersistenceUpdate {
        let offset = self.appended;
        let value = self.value();
        let mut data: Option<String> = None;
        if let Some(previous) = previous
            && previous.generation == self.generation
            && let Some(remaining) = offset.checked_sub(previous.offset)
            && remaining <= value.len()
        {
            data = value
                .get(value.len().saturating_sub(remaining)..)
                .map(str::to_string);
        }
        let append = match (data.as_ref(), previous) {
            (Some(data), Some(previous)) => {
                previous.file_bytes.saturating_add(data.len()) <= self.max_bytes.saturating_mul(2)
            }
            _ => false,
        };
        let output = match (&data, append) {
            (Some(data), true) => data.clone(),
            _ => value.to_string(),
        };
        let previous_file_bytes = if append {
            previous.map_or(0, |previous| previous.file_bytes)
        } else {
            0
        };
        PersistenceUpdate {
            data: output.clone(),
            append,
            cursor: PersistenceCursor {
                generation: self.generation,
                offset,
                file_bytes: previous_file_bytes.saturating_add(output.len()),
            },
        }
    }
}

fn scan_csi_params(bytes: &[u8]) -> Option<(usize, u8)> {
    let mut index = 0_usize;
    while bytes
        .get(index)
        .is_some_and(|byte| byte.is_ascii_digit() || *byte == b';')
    {
        index += 1;
    }
    if index == 0 {
        return None;
    }
    match bytes.get(index).copied() {
        Some(action @ (b'h' | b'l')) => Some((index, action)),
        _ => None,
    }
}

fn scan_alternate_screen(history: &str) -> Option<u32> {
    let mut alternate: Option<u32> = None;
    let mut search_from = 0_usize;
    while let Some(relative) = history
        .get(search_from..)
        .and_then(|rest| rest.find('\u{1b}'))
    {
        let escape_index = search_from.saturating_add(relative);
        let after_start = escape_index.saturating_add(1);
        let Some(after) = history.get(after_start..) else {
            break;
        };
        if after.starts_with('c') {
            alternate = None;
            search_from = after_start.saturating_add(1);
            continue;
        }
        if after.starts_with("[?")
            && let Some(params_and_action) = after.get(2..)
            && let bytes = params_and_action.as_bytes()
            && let Some((index, action)) = scan_csi_params(bytes)
            && let Some(params) = params_and_action.get(..index)
        {
            for parameter in params.split(';') {
                let mode = if parameter.is_empty() {
                    0
                } else {
                    parameter.parse::<u32>().unwrap_or(u32::MAX)
                };
                if mode == 47 || mode == 1047 || mode == 1049 {
                    if action == b'h' {
                        alternate.get_or_insert(mode);
                    } else {
                        alternate = None;
                    }
                }
            }
            search_from = after_start
                .saturating_add(2)
                .saturating_add(index)
                .saturating_add(1);
            continue;
        }
        search_from = after_start;
    }
    alternate
}

/// `neutralizeInheritedHistory`.
pub fn neutralize_inherited_history(history: &str, max_lines: usize, max_bytes: usize) -> String {
    let reset_bytes = if history.contains('\u{1b}') {
        INHERITED_INPUT_RESET.len() + "\u{1b}7\u{1b}[?1049l".len()
    } else {
        0
    };
    let lines = if reset_bytes > 0 && history.ends_with('\n') {
        max_lines.saturating_sub(1)
    } else {
        max_lines
    };
    let bounded = BoundedHistory::new(lines, history, max_bytes.saturating_sub(reset_bytes));
    let mut history = bounded.value().to_string();
    if !history.contains('\u{1b}') {
        return history;
    }
    if let Some(alternate) = scan_alternate_screen(&history) {
        history.push_str("\u{1b}7\u{1b}[?");
        history.push_str(&alternate.to_string());
        history.push('l');
    }
    history.push_str(INHERITED_INPUT_RESET);
    history
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    const MAX: usize = usize::MAX;

    fn v(lines: usize, init: &str, bytes: usize) -> String {
        BoundedHistory::new(lines, init, bytes).value().to_string()
    }

    #[test]
    fn trims_lines_and_bytes() {
        assert_eq!(v(3, "1\n2\n3\n4\n5\n", MAX), "3\n4\n5\n");
        assert_eq!(v(3, "1\n2\n3\n4\n5", MAX), "3\n4\n5");
        assert_eq!(v(3, "1\n2\n3\n4\n5", 4), "\n4\n5");

        assert_eq!(v(5000, "hello world", 5), "world");
        assert_eq!(v(5000, "aé€😀", 5), "😀");
        assert_eq!(v(5000, "aé€😀", 6), "😀");

        assert_eq!(v(0, "abc\n", MAX), "\n");
        assert_eq!(v(0, "abc", MAX), "");
        assert_eq!(v(3, "abc\n", 0), "");
    }

    #[test]
    fn skips_a_sequence_cut_through_by_a_trim() {
        assert_eq!(v(5000, "prefix\u{1b}[31mOK", 6), "OK");
        assert_eq!(v(5000, "prefix\u{1b}]0;HIDDEN\u{7}OK", 10), "OK");
        assert_eq!(v(5000, "prefix\u{1b}]0;🙂HIDDEN\u{7}OK", 9), "OK");
        assert_eq!(
            v(5000, "prefix\u{1b}P🙂HELLO\u{1b}\\OK", 9),
            "HELLO\u{1b}\\OK"
        );
    }

    #[test]
    fn appends_and_clears() {
        let mut h = BoundedHistory::new(2, "", 1000);
        h.append("a\nb");
        assert_eq!(h.value(), "a\nb");
        h.append("\nc\n");
        assert_eq!(h.value(), "b\nc\n");
        h.append("d");
        assert_eq!(h.value(), "c\nd");
        h.clear();
        assert_eq!(h.value(), "");
        h.append("x\n");
        assert_eq!(h.value(), "x\n");
    }

    #[test]
    fn chunks_large_inputs_by_utf16_units() {
        let mut h = BoundedHistory::new(5000, "", 20_000);
        let input = format!("{}😀{}", "a".repeat(16_383), "b".repeat(30_000));
        h.append(&input);
        assert_eq!(h.value().len(), 20_000);
        assert!(h.value().bytes().all(|byte| byte == b'b'));
    }

    #[test]
    fn drops_an_unfinished_sequence() {
        let mut h = BoundedHistory::new(5000, "", 20_000);
        let input = format!("x\u{1b}]0;{}\u{7}tail", "t".repeat(19_999));
        h.append(&input);
        assert_eq!(h.value(), "tail");
    }

    #[test]
    fn tracks_persistence_cursors() {
        let mut p = BoundedHistory::new(3, "", 16);
        let mut cur: Option<PersistenceCursor> = None;
        let step = |p: &BoundedHistory, cur: &mut Option<PersistenceCursor>| {
            let update = p.persistence_update(cur.as_ref());
            *cur = Some(update.cursor);
            (update.data, update.append, update.cursor.file_bytes)
        };
        assert_eq!(step(&p, &mut cur), (String::new(), false, 0));
        p.append("ab\n");
        assert_eq!(step(&p, &mut cur), ("ab\n".to_string(), true, 3));
        p.append("cd\n");
        assert_eq!(step(&p, &mut cur), ("cd\n".to_string(), true, 6));
        p.append("ef\n");
        assert_eq!(step(&p, &mut cur), ("ef\n".to_string(), true, 9));
        p.append("gh\n");
        assert_eq!(step(&p, &mut cur), ("gh\n".to_string(), true, 12));
        p.append("ijklmnopqrstu\n");
        assert_eq!(
            step(&p, &mut cur),
            ("ijklmnopqrstu\n".to_string(), true, 26)
        );
        p.clear();
        assert_eq!(step(&p, &mut cur), (String::new(), false, 0));
        p.append("z");
        assert_eq!(step(&p, &mut cur), ("z".to_string(), true, 1));
    }

    #[test]
    fn neutralizes_inherited_history() {
        let r = INHERITED_INPUT_RESET;
        assert_eq!(r.len(), 118);
        let cases: [(&str, usize, usize, String); 11] = [
            ("plain\n", 5000, 1000, "plain\n".to_string()),
            ("a\u{1b}[31mb\n", 5000, 1000, format!("a\u{1b}[31mb\n{r}")),
            (
                "x\u{1b}[?1049hvim",
                5000,
                1000,
                format!("x\u{1b}[?1049hvim\u{1b}7\u{1b}[?1049l{r}"),
            ),
            (
                "x\u{1b}[?1049hvim\u{1b}[?1049lback",
                5000,
                1000,
                format!("x\u{1b}[?1049hvim\u{1b}[?1049lback{r}"),
            ),
            (
                "x\u{1b}[?47hA\u{1b}[?1047;1049h",
                5000,
                1000,
                format!("x\u{1b}[?47hA\u{1b}[?1047;1049h\u{1b}7\u{1b}[?47l{r}"),
            ),
            (
                "x\u{1b}[?1049h\u{1b}cafter",
                5000,
                1000,
                format!("x\u{1b}[?1049h\u{1b}cafter{r}"),
            ),
            ("1\n2\n3\n\u{1b}[1m", 3, 1000, format!("2\n3\n\u{1b}[1m{r}")),
            (
                "1\n2\n3\n\u{1b}[1m\n",
                3,
                1000,
                format!("3\n\u{1b}[1m\n{r}"),
            ),
            ("abcdef\u{1b}[1m", 5000, 134, format!("ef\u{1b}[1m{r}")),
            ("abcdef", 5000, 3, "def".to_string()),
            ("abcdef\u{1b}[1m", 5000, 127, String::new()),
        ];
        for (history, lines, bytes, expected) in cases {
            assert_eq!(
                neutralize_inherited_history(history, lines, bytes),
                expected,
                "{history:?}"
            );
        }
    }
}
