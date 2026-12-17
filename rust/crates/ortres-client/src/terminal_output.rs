//! Terminal output buffer and control-sequence parser, ported from
//! `packages/contracts/src/terminal.ts` and
//! `packages/client-runtime/src/state/terminalOutput.ts`.

pub const DEFAULT_MAX_TERMINAL_BUFFER_BYTES: usize = 512 * 1024;
pub const TERMINAL_SEQUENCE_GROUND: u32 = 0;
const SEQUENCE_ESCAPE: u32 = 1;
const SEQUENCE_ESCAPE_INTERMEDIATE: u32 = 2;
const SEQUENCE_CSI: u32 = 3;
const SEQUENCE_DCS: u32 = 4;
const SEQUENCE_SOS_PM_APC: u32 = 5;
const SEQUENCE_OSC: u32 = 6;

const DEFAULT_TERMINAL_CHUNK_BYTES: usize = 16 * 1024;
const MAX_TERMINAL_OUTPUT_CHUNKS: usize = 1024;
const CLEAR_TERMINAL_TEXT: &str = "\u{1b}[H\u{1b}[2J\u{1b}[3J";

/// UTF-16 code units, the unit JavaScript's `String.length` and offsets use.
fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// Converts a UTF-16 index into a UTF-8 byte index, rounding an index inside a
/// surrogate pair up past the whole character.
fn utf16_to_byte(text: &str, utf16_index: usize) -> usize {
    let mut units = 0;
    for (byte_index, ch) in text.char_indices() {
        if units >= utf16_index {
            return byte_index;
        }
        units += ch.len_utf16();
    }
    text.len()
}

fn slice_utf16(text: &str, start: usize) -> String {
    let byte = utf16_to_byte(text, start);
    text.get(byte..).unwrap_or("").to_string()
}

fn next_terminal_sequence_state(state: u32, unit: u16) -> u32 {
    let unit = u32::from(unit);
    if unit == 0x1b {
        return SEQUENCE_ESCAPE;
    }
    if state == TERMINAL_SEQUENCE_GROUND || unit == 0x18 || unit == 0x1a {
        return TERMINAL_SEQUENCE_GROUND;
    }
    let mut mode = state & 7;
    if unit < 0x80 {
        match mode {
            SEQUENCE_ESCAPE => {
                if unit < 0x20 || unit == 0x7f {
                    return mode;
                }
                if unit < 0x30 {
                    return SEQUENCE_ESCAPE_INTERMEDIATE;
                }
                if unit == 0x5b {
                    return SEQUENCE_CSI;
                }
                if unit == 0x5d {
                    return SEQUENCE_OSC;
                }
                if unit == 0x50 {
                    return SEQUENCE_DCS;
                }
                return if unit == 0x58 || unit == 0x5e || unit == 0x5f {
                    SEQUENCE_SOS_PM_APC
                } else {
                    TERMINAL_SEQUENCE_GROUND
                };
            }
            SEQUENCE_ESCAPE_INTERMEDIATE => {
                return if unit >= 0x30 && unit != 0x7f {
                    TERMINAL_SEQUENCE_GROUND
                } else {
                    mode
                };
            }
            SEQUENCE_CSI => {
                return if unit >= 0x40 && unit != 0x7f {
                    TERMINAL_SEQUENCE_GROUND
                } else {
                    mode
                };
            }
            SEQUENCE_OSC => {
                return if unit == 0x07 {
                    TERMINAL_SEQUENCE_GROUND
                } else {
                    mode
                };
            }
            _ => return mode,
        }
    }
    if mode == SEQUENCE_OSC {
        return mode;
    }
    if (0xd800..=0xdbff).contains(&unit) {
        return mode | (unit << 3);
    }
    let mut code_point = unit;
    if (0xdc00..=0xdfff).contains(&unit) {
        if state < 8 {
            return mode;
        }
        code_point = 0x10000 + (((state >> 3) - 0xd800) << 10) + (unit - 0xdc00);
    }
    // Outside ground and OSC the parser reads UTF-8 bytes one at a time, so a continuation
    // byte in 0x80-0x9F acts as a C1 control: most end the sequence, five start another.
    let mut shift: i32 = if code_point > 0xffff {
        12
    } else if code_point > 0x7ff {
        6
    } else {
        0
    };
    loop {
        let byte = 0x80 | ((code_point >> shift) & 0x3f);
        if byte >= 0xa0 {
            // A normal continuation byte keeps the current state.
        } else if byte == 0x9d {
            return SEQUENCE_OSC;
        } else if byte == 0x90 {
            mode = SEQUENCE_DCS;
        } else if byte == 0x9b {
            mode = SEQUENCE_CSI;
        } else if byte == 0x98 || byte >= 0x9e {
            mode = SEQUENCE_SOS_PM_APC;
        } else {
            return TERMINAL_SEQUENCE_GROUND;
        }
        if shift == 0 {
            break;
        }
        shift -= 6;
    }
    mode
}

/// `terminalSequenceStateAfter(state, text, start, end)`; `start`/`end` are UTF-16 indexes,
/// `None` = the TypeScript defaults (0 and `text.length`).
pub fn terminal_sequence_state_after(
    state: u32,
    text: &str,
    start: Option<usize>,
    end: Option<usize>,
) -> u32 {
    let start = start.unwrap_or(0);
    let end = end.unwrap_or_else(|| utf16_len(text));
    if end <= start {
        return state;
    }
    let mut state = state;
    let mut scan_start = start;
    // ESC enters the escape state from every state, so only what follows the last one matters.
    let mut last_escape: Option<usize> = None;
    for (index, unit) in text.encode_utf16().enumerate() {
        if index >= end {
            break;
        }
        if index >= start && unit == 0x1b {
            last_escape = Some(index);
        }
    }
    if let Some(escape) = last_escape {
        state = SEQUENCE_ESCAPE;
        scan_start = escape + 1;
    }
    for (index, unit) in text.encode_utf16().enumerate() {
        if index < scan_start {
            continue;
        }
        if index >= end || state == TERMINAL_SEQUENCE_GROUND {
            break;
        }
        state = next_terminal_sequence_state(state, unit);
    }
    state
}

/// `terminalSequenceEnd`: a UTF-16 index into `text`.
pub fn terminal_sequence_end(state: u32, text: &str) -> usize {
    let mut state = state;
    let mut index = 0;
    for unit in text.encode_utf16() {
        if state == TERMINAL_SEQUENCE_GROUND {
            break;
        }
        state = next_terminal_sequence_state(state, unit);
        index += 1;
    }
    index
}

/// `retainedTerminalHistory`.
pub fn retained_terminal_history(history: &str, max_bytes: i64) -> String {
    if max_bytes <= 0 {
        return String::new();
    }
    let encoded = history.as_bytes();
    if encoded.len() as i64 <= max_bytes {
        return history.to_string();
    }
    let max_bytes = usize::try_from(max_bytes).unwrap_or(usize::MAX);
    let mut start = encoded.len() - max_bytes;
    while start < encoded.len() {
        let byte = encoded[start];
        if (byte & 0b1100_0000) != 0b1000_0000 {
            break;
        }
        start += 1;
    }
    let retained = history.get(start..).unwrap_or("");
    let state = terminal_sequence_state_after(
        TERMINAL_SEQUENCE_GROUND,
        history,
        Some(0),
        Some(utf16_len(history) - utf16_len(retained)),
    );
    slice_utf16(retained, terminal_sequence_end(state, retained))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalOutputChunk {
    pub start_offset: usize,
    pub data: String,
    pub byte_length: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalOutputState {
    pub generation: i64,
    pub chunks: Vec<TerminalOutputChunk>,
    pub retained_bytes: usize,
    pub reset_version: i64,
    pub next_offset: usize,
    pub sequence_state: u32,
    pub text_start_offset: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalOutputCursor {
    pub generation: i64,
    pub reset_version: i64,
    pub offset: usize,
    pub sequence_state: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalOutputUpdate {
    None {
        cursor: TerminalOutputCursor,
    },
    Reset {
        data: String,
        cursor: TerminalOutputCursor,
    },
    Append {
        data: String,
        cursor: TerminalOutputCursor,
    },
}

pub const INITIAL_TERMINAL_OUTPUT_CURSOR: TerminalOutputCursor = TerminalOutputCursor {
    generation: -1,
    reset_version: -1,
    offset: 0,
    sequence_state: TERMINAL_SEQUENCE_GROUND,
};

pub const EMPTY_TERMINAL_OUTPUT_STATE: TerminalOutputState = TerminalOutputState {
    generation: 0,
    chunks: Vec::new(),
    retained_bytes: 0,
    reset_version: 0,
    next_offset: 0,
    sequence_state: TERMINAL_SEQUENCE_GROUND,
    text_start_offset: 0,
};

struct Utf8Chunk {
    data: String,
    byte_length: usize,
}

struct SplitOutput {
    chunks: Vec<TerminalOutputChunk>,
    next_offset: usize,
    byte_length: usize,
}

fn split_string_by_utf8_bytes(data: &str, max_bytes: usize) -> Vec<Utf8Chunk> {
    if data.is_empty() {
        return Vec::new();
    }
    let encoded = data.as_bytes();
    if encoded.len() <= max_bytes {
        return vec![Utf8Chunk {
            data: data.to_string(),
            byte_length: encoded.len(),
        }];
    }
    let mut chunks = Vec::new();
    let mut offset = 0;
    while offset < encoded.len() {
        let mut end = (offset + max_bytes).min(encoded.len());
        while end < encoded.len() && (encoded[end] & 0xc0) == 0x80 {
            end -= 1;
        }
        // A degenerate budget smaller than one code point still has to advance:
        // include the whole code point rather than looping forever.
        if end == offset {
            end = (offset + max_bytes).min(encoded.len());
            while end < encoded.len() && (encoded[end] & 0xc0) == 0x80 {
                end += 1;
            }
        }
        let chunk_data = data.get(offset..end).unwrap_or("");
        chunks.push(Utf8Chunk {
            data: chunk_data.to_string(),
            byte_length: end - offset,
        });
        offset = end;
    }
    chunks
}

fn split_output_chunks(data: &str, first_offset: usize, max_chunk_bytes: usize) -> SplitOutput {
    let split = split_string_by_utf8_bytes(data, max_chunk_bytes);
    let mut byte_length = 0;
    let mut next_offset = first_offset;
    let mut chunks = Vec::with_capacity(split.len());
    for chunk in split {
        byte_length += chunk.byte_length;
        let start_offset = next_offset;
        next_offset += utf16_len(&chunk.data);
        chunks.push(TerminalOutputChunk {
            start_offset,
            data: chunk.data,
            byte_length: chunk.byte_length,
        });
    }
    SplitOutput {
        chunks,
        next_offset,
        byte_length,
    }
}

fn compact_retained_chunks(chunks: Vec<TerminalOutputChunk>) -> Vec<TerminalOutputChunk> {
    let mut compacted: Vec<TerminalOutputChunk> = Vec::new();
    for chunk in chunks {
        if let Some(previous) = compacted.last_mut()
            && previous.start_offset + utf16_len(&previous.data) == chunk.start_offset
            && previous.byte_length + chunk.byte_length <= DEFAULT_TERMINAL_CHUNK_BYTES
        {
            previous.data.push_str(&chunk.data);
            previous.byte_length += chunk.byte_length;
            continue;
        }
        compacted.push(chunk);
    }
    compacted
}

fn trim_output_chunk_start(
    chunk: &TerminalOutputChunk,
    bytes_to_drop: usize,
) -> TerminalOutputChunk {
    let total_units = utf16_len(&chunk.data);
    let mut offset = 0;
    let mut dropped_bytes = 0;
    for ch in chunk.data.chars() {
        if dropped_bytes >= bytes_to_drop || offset >= total_units {
            break;
        }
        dropped_bytes += ch.len_utf8();
        offset += ch.len_utf16();
    }
    TerminalOutputChunk {
        start_offset: chunk.start_offset + offset,
        data: slice_utf16(&chunk.data, offset),
        byte_length: chunk.byte_length.saturating_sub(dropped_bytes),
    }
}

fn chunk_budget(max_buffer_bytes: i64) -> usize {
    let limited = max_buffer_bytes
        .max(1)
        .min(DEFAULT_TERMINAL_CHUNK_BYTES as i64);
    usize::try_from(limited).unwrap_or(DEFAULT_TERMINAL_CHUNK_BYTES)
}

pub fn append_output(
    current: &TerminalOutputState,
    data: &str,
    max_buffer_bytes: i64,
) -> TerminalOutputState {
    if data.is_empty() {
        return current.clone();
    }
    if max_buffer_bytes <= 0 {
        return TerminalOutputState {
            generation: current.generation,
            chunks: Vec::new(),
            retained_bytes: 0,
            reset_version: current.reset_version + 1,
            next_offset: current.next_offset + utf16_len(data),
            sequence_state: TERMINAL_SEQUENCE_GROUND,
            text_start_offset: current.text_start_offset,
        };
    }
    let max_bytes = usize::try_from(max_buffer_bytes).unwrap_or(usize::MAX);
    let appended = split_output_chunks(data, current.next_offset, chunk_budget(max_buffer_bytes));

    let mut chunks = current.chunks.clone();
    chunks.extend(appended.chunks);
    let mut retained_bytes = current.retained_bytes + appended.byte_length;
    let mut sequence_state = current.sequence_state;
    let mut first_retained_index = 0;
    while retained_bytes > max_bytes && first_retained_index < chunks.len() {
        let first = chunks[first_retained_index].clone();
        let bytes_to_drop = retained_bytes - max_bytes;
        if bytes_to_drop < first.byte_length {
            let trimmed = trim_output_chunk_start(&first, bytes_to_drop);
            sequence_state = terminal_sequence_state_after(
                sequence_state,
                &first.data,
                Some(0),
                Some(utf16_len(&first.data) - utf16_len(&trimmed.data)),
            );
            retained_bytes -= first.byte_length - trimmed.byte_length;
            if trimmed.byte_length > 0 {
                chunks[first_retained_index] = trimmed;
            } else {
                first_retained_index += 1;
            }
            break;
        }
        sequence_state = terminal_sequence_state_after(sequence_state, &first.data, None, None);
        retained_bytes -= first.byte_length;
        first_retained_index += 1;
    }

    let mut retained_chunks = if first_retained_index == 0 {
        chunks
    } else {
        chunks[first_retained_index..].to_vec()
    };
    if retained_chunks.len() > MAX_TERMINAL_OUTPUT_CHUNKS {
        retained_chunks = compact_retained_chunks(retained_chunks);
        let excess_chunks = retained_chunks
            .len()
            .saturating_sub(MAX_TERMINAL_OUTPUT_CHUNKS);
        if excess_chunks > 0 {
            for chunk in &retained_chunks[..excess_chunks] {
                sequence_state =
                    terminal_sequence_state_after(sequence_state, &chunk.data, None, None);
                retained_bytes -= chunk.byte_length;
            }
            retained_chunks = retained_chunks[excess_chunks..].to_vec();
        }
    }

    TerminalOutputState {
        generation: current.generation,
        chunks: retained_chunks,
        retained_bytes,
        reset_version: current.reset_version,
        next_offset: appended.next_offset,
        sequence_state,
        text_start_offset: current.text_start_offset,
    }
}

pub fn reset_output(
    current: &TerminalOutputState,
    data: &str,
    max_buffer_bytes: i64,
) -> TerminalOutputState {
    let retained = retained_terminal_history(data, max_buffer_bytes);
    let reset = split_output_chunks(&retained, 0, chunk_budget(max_buffer_bytes));
    TerminalOutputState {
        generation: current.generation,
        chunks: reset.chunks,
        retained_bytes: reset.byte_length,
        reset_version: current.reset_version + 1,
        next_offset: reset.next_offset,
        sequence_state: TERMINAL_SEQUENCE_GROUND,
        text_start_offset: 0,
    }
}

/// Erases the screen and scrollback only. A full emulator reset would drop the
/// screen and input modes the still-running program negotiated.
pub fn clear_output(current: &TerminalOutputState, max_buffer_bytes: i64) -> TerminalOutputState {
    let clear_units = i64::try_from(utf16_len(CLEAR_TERMINAL_TEXT)).unwrap_or(i64::MAX);
    let retained_plus_clear = i64::try_from(current.retained_bytes)
        .unwrap_or(i64::MAX)
        .saturating_add(clear_units);
    // The erase rides over the budget: trimming here would evict the output that set those modes.
    let budget = if max_buffer_bytes <= 0 {
        max_buffer_bytes
    } else {
        max_buffer_bytes.max(retained_plus_clear)
    };
    let cleared = append_output(current, CLEAR_TERMINAL_TEXT, budget);
    TerminalOutputState {
        text_start_offset: cleared.next_offset,
        ..cleared
    }
}

/// Everything a fresh emulator replays: retained output from outside any control sequence.
pub fn terminal_output_replay(output: &TerminalOutputState) -> String {
    let mut text = String::new();
    for chunk in &output.chunks {
        text.push_str(&chunk.data);
    }
    slice_utf16(&text, terminal_sequence_end(output.sequence_state, &text))
}

/// The output as plain text, for surfaces that do not interpret escape sequences.
pub fn terminal_output_text(output: &TerminalOutputState) -> String {
    let mut text = String::new();
    for chunk in &output.chunks {
        text.push_str(&chunk.data);
    }
    let first_offset = output
        .chunks
        .first()
        .map(|chunk| chunk.start_offset)
        .unwrap_or(output.next_offset);
    let text_start = i64::try_from(output.text_start_offset).unwrap_or(i64::MAX)
        - i64::try_from(first_offset).unwrap_or(i64::MAX);
    let start = i64::try_from(terminal_sequence_end(output.sequence_state, &text))
        .unwrap_or(i64::MAX)
        .max(text_start)
        .max(0);
    let start = usize::try_from(start).unwrap_or(usize::MAX);
    slice_utf16(&text, start)
}

pub fn read_terminal_output_update(
    output: &TerminalOutputState,
    cursor: &TerminalOutputCursor,
) -> TerminalOutputUpdate {
    let first_offset = output
        .chunks
        .first()
        .map(|chunk| chunk.start_offset)
        .unwrap_or(output.next_offset);
    if cursor.generation != output.generation
        || cursor.reset_version != output.reset_version
        || cursor.offset < first_offset
    {
        let mut text = String::new();
        for chunk in &output.chunks {
            text.push_str(&chunk.data);
        }
        let start = terminal_sequence_end(output.sequence_state, &text);
        return TerminalOutputUpdate::Reset {
            data: slice_utf16(&text, start),
            cursor: TerminalOutputCursor {
                generation: output.generation,
                reset_version: output.reset_version,
                offset: output.next_offset,
                sequence_state: terminal_sequence_state_after(
                    output.sequence_state,
                    &text,
                    Some(0),
                    Some(start),
                ),
            },
        };
    }

    // Appends and compaction preserve offset order, so unread chunks form a suffix.
    let mut first_unread = output.chunks.len();
    while first_unread > 0 {
        let Some(chunk) = output.chunks.get(first_unread - 1) else {
            break;
        };
        if !(chunk.start_offset + utf16_len(&chunk.data) > cursor.offset) {
            break;
        }
        first_unread -= 1;
    }
    let mut text = String::new();
    for chunk in &output.chunks[first_unread..] {
        let skip = cursor.offset.saturating_sub(chunk.start_offset);
        text.push_str(&slice_utf16(&chunk.data, skip));
    }
    let start = terminal_sequence_end(cursor.sequence_state, &text);
    let next_cursor = TerminalOutputCursor {
        generation: output.generation,
        reset_version: output.reset_version,
        offset: output.next_offset,
        sequence_state: terminal_sequence_state_after(
            cursor.sequence_state,
            &text,
            Some(0),
            Some(start),
        ),
    };
    if start == utf16_len(&text) {
        TerminalOutputUpdate::None {
            cursor: next_cursor,
        }
    } else {
        TerminalOutputUpdate::Append {
            data: slice_utf16(&text, start),
            cursor: next_cursor,
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn chunk_list(expected: &[(usize, &str, usize)]) -> Vec<TerminalOutputChunk> {
        expected
            .iter()
            .map(|(start_offset, data, byte_length)| TerminalOutputChunk {
                start_offset: *start_offset,
                data: (*data).to_string(),
                byte_length: *byte_length,
            })
            .collect()
    }

    fn assert_chunks(output: &TerminalOutputState, expected: &[(usize, &str, usize)]) {
        assert_eq!(output.chunks, chunk_list(expected));
    }

    fn cursor(
        generation: i64,
        reset_version: i64,
        offset: usize,
        sequence_state: u32,
    ) -> TerminalOutputCursor {
        TerminalOutputCursor {
            generation,
            reset_version,
            offset,
            sequence_state,
        }
    }

    #[test]
    fn terminal_sequence_state_after_cases() {
        let after = |state: u32, text: &str| terminal_sequence_state_after(state, text, None, None);
        assert_eq!(after(0, "abc"), 0);
        assert_eq!(after(0, "\u{1b}"), 1);
        assert_eq!(after(0, "\u{1b}["), 3);
        assert_eq!(after(0, "\u{1b}[31"), 3);
        assert_eq!(after(0, "\u{1b}[31m"), 0);
        assert_eq!(after(0, "\u{1b}]0;title"), 6);
        assert_eq!(after(0, "\u{1b}]0;title\u{7}"), 0);
        assert_eq!(after(0, "\u{1b}("), 2);
        assert_eq!(after(0, "\u{1b}(B"), 0);
        assert_eq!(after(0, "\u{1b}P"), 4);
        assert_eq!(after(0, "\u{1b}_x"), 5);
        assert_eq!(after(0, "\u{1b}\u{18}"), 0);
        assert_eq!(after(0, "\u{1b}[3\u{1a}"), 0);
        assert_eq!(after(0, "\u{1b}[\u{e9}"), 3);
        assert_eq!(after(0, "\u{1b}[\u{9b}"), 3);
        assert_eq!(after(0, "\u{1b}[\u{1f600}"), 0);
        assert_eq!(after(0, "\u{1b}]\u{1f600}"), 6);
        assert_eq!(after(0, "\u{1b}x"), 0);
        assert_eq!(after(0, "x\u{1b}[1;2"), 3);
        assert_eq!(after(3, "12m"), 0);
        assert_eq!(after(3, "12"), 3);
        assert_eq!(after(6, "abc\u{7}rest"), 0);
        assert_eq!(after(1, "["), 3);
        assert_eq!(
            terminal_sequence_state_after(0, "\u{1b}[31mOK", Some(0), Some(3)),
            3
        );
        assert_eq!(
            terminal_sequence_state_after(0, "ab\u{1b}[", Some(1), Some(2)),
            0
        );
        assert_eq!(
            terminal_sequence_state_after(3, "\u{1f600}", Some(0), Some(1)),
            442859
        );
        assert_eq!(terminal_sequence_state_after(3, "\u{1f600}", None, None), 0);
    }

    #[test]
    fn terminal_sequence_end_cases() {
        assert_eq!(terminal_sequence_end(0, "abc"), 0);
        assert_eq!(terminal_sequence_end(3, "31mOK"), 3);
        assert_eq!(terminal_sequence_end(6, "0;HIDDEN\u{7}OK"), 9);
        assert_eq!(terminal_sequence_end(1, "[31mOK"), 4);
        assert_eq!(terminal_sequence_end(3, "123"), 3);
        assert_eq!(terminal_sequence_end(4, "abc\u{1b}\\x"), 5);
        assert_eq!(terminal_sequence_end(3, "\u{9b}x"), 2);
        assert_eq!(terminal_sequence_end(1, "\u{1f600}x"), 2);
    }

    #[test]
    fn retained_terminal_history_cases() {
        assert_eq!(retained_terminal_history("hello", 10), "hello");
        assert_eq!(retained_terminal_history("hello", 3), "llo");
        assert_eq!(retained_terminal_history("hello", 0), "");
        assert_eq!(
            retained_terminal_history("\u{e9}\u{754c}\u{1f642}end", 12),
            "\u{e9}\u{754c}\u{1f642}end"
        );
        assert_eq!(
            retained_terminal_history("\u{e9}\u{754c}\u{1f642}end", 8),
            "\u{1f642}end"
        );
        assert_eq!(
            retained_terminal_history("\u{e9}\u{754c}\u{1f642}end", 4),
            "end"
        );
        assert_eq!(
            retained_terminal_history("discard\u{feff}tail", 7),
            "\u{feff}tail"
        );
        assert_eq!(retained_terminal_history("prefix\u{1b}[31mOK", 6), "OK");
        assert_eq!(
            retained_terminal_history("prefix\u{1b}]0;HIDDEN\u{7}OK", 10),
            "OK"
        );
        assert_eq!(
            retained_terminal_history("prefix\u{1b}]0;HIDDEN\u{7}OK", 4),
            "OK"
        );
        assert_eq!(retained_terminal_history("ab\u{1b}[1mcd", 3), "cd");
    }

    #[test]
    fn append_output_cases() {
        let a1 = append_output(&EMPTY_TERMINAL_OUTPUT_STATE, "hello", 100);
        assert_chunks(&a1, &[(0, "hello", 5)]);
        assert_eq!(a1.retained_bytes, 5);
        assert_eq!(a1.reset_version, 0);
        assert_eq!(a1.next_offset, 5);
        assert_eq!(a1.sequence_state, 0);
        assert_eq!(a1.text_start_offset, 0);

        let a2 = append_output(&a1, " world", 8);
        assert_chunks(&a2, &[(3, "lo", 2), (5, " world", 6)]);
        assert_eq!(a2.retained_bytes, 8);
        assert_eq!(a2.reset_version, 0);
        assert_eq!(a2.next_offset, 11);

        let dropped = append_output(&a2, "abc", 0);
        assert!(dropped.chunks.is_empty());
        assert_eq!(dropped.retained_bytes, 0);
        assert_eq!(dropped.reset_version, 1);
        assert_eq!(dropped.next_offset, 14);
        assert_eq!(dropped.sequence_state, 0);
        assert_eq!(dropped.text_start_offset, 0);

        assert_eq!(append_output(&a2, "", 8), a2);

        let four = append_output(&EMPTY_TERMINAL_OUTPUT_STATE, "abcdefghij", 4);
        assert_chunks(&four, &[(6, "gh", 2), (8, "ij", 2)]);
        assert_eq!(four.retained_bytes, 4);
        assert_eq!(four.next_offset, 10);

        let multibyte = append_output(&EMPTY_TERMINAL_OUTPUT_STATE, "\u{e9}\u{754c}\u{1f642}x", 4);
        assert_chunks(&multibyte, &[(4, "x", 1)]);
        assert_eq!(multibyte.retained_bytes, 1);
        assert_eq!(multibyte.next_offset, 5);

        let small_budget = append_output(&EMPTY_TERMINAL_OUTPUT_STATE, "\u{754c}a", 1);
        assert_chunks(&small_budget, &[(1, "a", 1)]);
        assert_eq!(small_budget.retained_bytes, 1);
        assert_eq!(small_budget.next_offset, 2);

        let with_sequence = append_output(
            &append_output(&EMPTY_TERMINAL_OUTPUT_STATE, "ab\u{1b}[31mOK", 100),
            "z",
            6,
        );
        assert_chunks(&with_sequence, &[(4, "31mOK", 5), (9, "z", 1)]);
        assert_eq!(with_sequence.retained_bytes, 6);
        assert_eq!(with_sequence.next_offset, 10);
        assert_eq!(with_sequence.sequence_state, 3);
        assert_eq!(terminal_output_text(&with_sequence), "OKz");
        assert_eq!(terminal_output_replay(&with_sequence), "OKz");
    }

    #[test]
    fn reset_output_cases() {
        let reset = reset_output(
            &append_output(&EMPTY_TERMINAL_OUTPUT_STATE, "zz", 100),
            "\u{e9}\u{754c}\u{1f642}end",
            12,
        );
        assert_chunks(&reset, &[(0, "\u{e9}\u{754c}\u{1f642}end", 12)]);
        assert_eq!(reset.retained_bytes, 12);
        assert_eq!(reset.reset_version, 1);
        assert_eq!(reset.next_offset, 7);
        assert_eq!(reset.sequence_state, 0);

        let trimmed = reset_output(&EMPTY_TERMINAL_OUTPUT_STATE, "prefix\u{1b}[31mOK", 6);
        assert_chunks(&trimmed, &[(0, "OK", 2)]);
        assert_eq!(trimmed.retained_bytes, 2);
        assert_eq!(trimmed.reset_version, 1);
        assert_eq!(trimmed.next_offset, 2);
    }

    #[test]
    fn clear_output_cases() {
        let cleared = clear_output(
            &append_output(&EMPTY_TERMINAL_OUTPUT_STATE, "hello", 100),
            100,
        );
        assert_chunks(
            &cleared,
            &[(0, "hello", 5), (5, "\u{1b}[H\u{1b}[2J\u{1b}[3J", 11)],
        );
        assert_eq!(cleared.retained_bytes, 16);
        assert_eq!(cleared.reset_version, 0);
        assert_eq!(cleared.next_offset, 16);
        assert_eq!(cleared.text_start_offset, 16);
        assert_eq!(terminal_output_text(&cleared), "");
        assert_eq!(
            terminal_output_replay(&cleared),
            "hello\u{1b}[H\u{1b}[2J\u{1b}[3J"
        );
        assert_eq!(
            terminal_output_text(&append_output(&cleared, "next", 100)),
            "next"
        );

        let small = clear_output(&append_output(&EMPTY_TERMINAL_OUTPUT_STATE, "hello", 8), 8);
        assert_eq!(small, cleared);

        let empty = clear_output(&append_output(&EMPTY_TERMINAL_OUTPUT_STATE, "hi", 5), 0);
        assert!(empty.chunks.is_empty());
        assert_eq!(empty.retained_bytes, 0);
        assert_eq!(empty.reset_version, 1);
        assert_eq!(empty.next_offset, 13);
        assert_eq!(empty.text_start_offset, 13);
    }

    #[test]
    fn compacts_long_output_and_caps_chunks() {
        let mut alternating = EMPTY_TERMINAL_OUTPUT_STATE.clone();
        for index in 0..1100 {
            alternating = append_output(
                &alternating,
                if index % 2 == 0 { "\u{e9}" } else { "x" },
                1_000_000,
            );
        }
        assert_eq!(alternating.chunks.len(), 76);
        assert_eq!(alternating.retained_bytes, 1650);
        assert_eq!(alternating.next_offset, 1100);
        let first = alternating.chunks.first().unwrap();
        assert_eq!(first.start_offset, 0);
        assert_eq!(first.byte_length, 1538);
        assert_eq!(utf16_len(&first.data), 1025);

        let large = "y".repeat(16384);
        let mut capped = EMPTY_TERMINAL_OUTPUT_STATE.clone();
        for _ in 0..1030 {
            capped = append_output(&capped, &large, 100_000_000);
        }
        assert_eq!(capped.chunks.len(), 1024);
        assert_eq!(capped.retained_bytes, 16_777_216);
        assert_eq!(capped.next_offset, 16_875_520);
        assert_eq!(capped.chunks.first().unwrap().start_offset, 98_304);
    }

    #[test]
    fn read_terminal_output_update_cases() {
        let r = append_output(&EMPTY_TERMINAL_OUTPUT_STATE, "hello", 100);
        let u1 = read_terminal_output_update(&r, &INITIAL_TERMINAL_OUTPUT_CURSOR);
        let u1_cursor = cursor(0, 0, 5, 0);
        assert_eq!(
            u1,
            TerminalOutputUpdate::Reset {
                data: "hello".to_string(),
                cursor: u1_cursor,
            }
        );
        assert_eq!(
            read_terminal_output_update(&r, &u1_cursor),
            TerminalOutputUpdate::None { cursor: u1_cursor }
        );

        let r2 = append_output(&r, "\u{1b}[3", 100);
        let u3 = read_terminal_output_update(&r2, &u1_cursor);
        let u3_cursor = cursor(0, 0, 8, 0);
        assert_eq!(
            u3,
            TerminalOutputUpdate::Append {
                data: "\u{1b}[3".to_string(),
                cursor: u3_cursor,
            }
        );

        let r3 = append_output(&r2, "1mX", 100);
        assert_eq!(
            read_terminal_output_update(&r3, &u3_cursor),
            TerminalOutputUpdate::Append {
                data: "1mX".to_string(),
                cursor: cursor(0, 0, 11, 0),
            }
        );

        let r4 = append_output(&r3, "abcdefgh", 6);
        assert_chunks(&r4, &[(13, "cdef", 4), (17, "gh", 2)]);
        assert_eq!(r4.retained_bytes, 6);
        assert_eq!(r4.next_offset, 19);
        assert_eq!(r4.sequence_state, 0);
        assert_eq!(
            read_terminal_output_update(&r4, &u1_cursor),
            TerminalOutputUpdate::Reset {
                data: "cdefgh".to_string(),
                cursor: cursor(0, 0, 19, 0),
            }
        );

        let mut incremented = r.clone();
        incremented.generation = 3;
        assert_eq!(
            read_terminal_output_update(&incremented, &u1_cursor),
            TerminalOutputUpdate::Reset {
                data: "hello".to_string(),
                cursor: cursor(3, 0, 5, 0),
            }
        );

        let m = append_output(&EMPTY_TERMINAL_OUTPUT_STATE, "\u{1b}]0;tit", 100);
        let mc = read_terminal_output_update(&m, &INITIAL_TERMINAL_OUTPUT_CURSOR);
        let mc_cursor = cursor(0, 0, 7, 0);
        assert_eq!(
            mc,
            TerminalOutputUpdate::Reset {
                data: "\u{1b}]0;tit".to_string(),
                cursor: mc_cursor,
            }
        );
        let m2 = append_output(&m, "le\u{7}OK", 100);
        assert_eq!(
            read_terminal_output_update(&m2, &mc_cursor),
            TerminalOutputUpdate::Append {
                data: "le\u{7}OK".to_string(),
                cursor: cursor(0, 0, 12, 0),
            }
        );
    }
}
