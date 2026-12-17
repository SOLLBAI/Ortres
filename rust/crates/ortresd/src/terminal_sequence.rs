#![allow(dead_code)]
pub const DEFAULT_MAX_TERMINAL_BUFFER_BYTES: usize = 512 * 1024;

pub const GROUND: u8 = 0;
pub const ESCAPE: u8 = 1;
pub const ESCAPE_INTERMEDIATE: u8 = 2;
pub const CSI: u8 = 3;
pub const DCS: u8 = 4;
pub const SOS_PM_APC: u8 = 5;
pub const OSC: u8 = 6;

pub fn next_state(state: u8, ch: char) -> u8 {
    let u = ch as u32;
    if u == 0x1b {
        return ESCAPE;
    }
    if state == GROUND || u == 0x18 || u == 0x1a {
        return GROUND;
    }
    let mut mode = state;
    if u < 0x80 {
        match mode {
            ESCAPE => {
                if u < 0x20 || u == 0x7f {
                    return mode;
                }
                if u < 0x30 {
                    return ESCAPE_INTERMEDIATE;
                }
                match u {
                    0x5b => return CSI,
                    0x5d => return OSC,
                    0x50 => return DCS,
                    0x58 | 0x5e | 0x5f => return SOS_PM_APC,
                    _ => return GROUND,
                }
            }
            ESCAPE_INTERMEDIATE => {
                if u >= 0x30 && u != 0x7f {
                    return GROUND;
                } else {
                    return mode;
                }
            }
            CSI => {
                if u >= 0x40 && u != 0x7f {
                    return GROUND;
                } else {
                    return mode;
                }
            }
            OSC => {
                if u == 0x07 {
                    return GROUND;
                }
                return mode;
            }
            _ => return mode,
        }
    }
    if mode == OSC {
        return OSC;
    }
    // UTF-8 continuation bytes handling
    let mut shift: i32 = if u > 0xffff {
        12
    } else if u > 0x7ff {
        6
    } else {
        0
    };
    while shift >= 0 {
        let byte = 0x80 | ((u >> shift) & 0x3f);
        if byte >= 0xa0 {
            // continue
        } else if byte == 0x9d {
            return OSC;
        } else if byte == 0x90 {
            mode = DCS;
        } else if byte == 0x9b {
            mode = CSI;
        } else if byte == 0x98 || byte >= 0x9e {
            mode = SOS_PM_APC;
        } else {
            return GROUND;
        }
        shift -= 6;
    }
    mode
}

pub fn state_after(state: u8, text: &str) -> u8 {
    let mut cur = state;
    for ch in text.chars() {
        cur = next_state(cur, ch);
    }
    cur
}

pub fn sequence_end(state: u8, text: &str) -> usize {
    if state == GROUND {
        return 0;
    }
    let mut cur = state;
    for (byte_idx, ch) in text.char_indices() {
        let next = next_state(cur, ch);
        if next == GROUND {
            return byte_idx + ch.len_utf8();
        }
        cur = next;
    }
    text.len()
}

pub fn retained_history(history: &str, max_bytes: usize) -> &str {
    if max_bytes == 0 {
        return "";
    }
    if history.len() <= max_bytes {
        return history;
    }
    // start = smallest char boundary >= len - max_bytes, skipping UTF-8 continuation bytes forward
    let mut start = history.len().saturating_sub(max_bytes);
    // Move forward to next char boundary (skip continuation bytes)
    while start < history.len() && (history.as_bytes()[start] & 0xC0) == 0x80 {
        start += 1;
    }
    let retained = &history[start..];
    let state = state_after(GROUND, &history[..start]);
    let end_offset = sequence_end(state, retained);
    &retained[end_offset..]
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn state_after_cases() {
        let cases: Vec<(&str, u8)> = vec![
            ("hello", 0),
            ("a\u{1b}", 1),
            ("a\u{1b}[31", 3),
            ("a\u{1b}[31m", 0),
            ("\u{1b}]0;title", 6),
            ("\u{1b}]0;title\u{7}x", 0),
            ("\u{1b}]0;tiêu đề", 6),
            ("\u{1b}Pq", 4),
            ("\u{1b}_x", 5),
            ("\u{1b}X", 5),
            ("\u{1b}(", 2),
            ("\u{1b}(B", 0),
            ("\u{1b}\u{7}", 1),
            ("\u{1b}[3\u{18}", 0),
            ("\u{1b}[\u{9b}", 3),
            ("\u{1b}P\u{c2}", 0),
            ("\u{1b}[\u{e9}", 3),
            ("\u{1b}[€", 0),
            ("\u{1b}[😀", 0),
            ("\u{1b}P中", 4),
            ("\u{9b}", 0),
        ];
        for (s, expected) in cases {
            assert_eq!(state_after(GROUND, s), expected, "state_after({:?})", s);
        }
    }

    #[test]
    fn sequence_end_cases() {
        assert_eq!(sequence_end(CSI, "12;4mrest"), 5);
        assert_eq!(sequence_end(OSC, "abc\u{7}tail"), 4);
        assert_eq!(sequence_end(OSC, "abc"), 3);
        assert_eq!(sequence_end(GROUND, "x"), 0);
    }

    #[test]
    fn state_after_slices() {
        let t = "x\u{1b}[1mY\u{1b}[2";
        assert_eq!(state_after(GROUND, &t[..5]), 0);
        assert_eq!(state_after(GROUND, t), 3);
        assert_eq!(state_after(ESCAPE, ""), 1);
    }

    #[test]
    fn retained_history_cases() {
        assert_eq!(retained_history("hello world", 0), "");
        assert_eq!(retained_history("hello world", 5), "world");
        assert_eq!(retained_history("hello", 99), "hello");

        assert_eq!(retained_history("aé€😀", 4), "😀");
        assert_eq!(retained_history("aé€😀", 5), "😀");
        assert_eq!(retained_history("aé€😀", 8), "€😀");

        assert_eq!(
            retained_history("one\u{1b}]0;long title\u{7}two", 12),
            "two"
        );
        assert_eq!(retained_history("one\u{1b}[31mred", 5), "red");
        assert_eq!(retained_history("\u{1b}]0;x", 2), "");

        assert_eq!(retained_history("x\u{feff}y", 4), "\u{feff}y");
    }
}
