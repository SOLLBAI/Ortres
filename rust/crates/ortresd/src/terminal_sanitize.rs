#![allow(dead_code)]

use std::cmp::max;

/// `MAX_HELD_SEQUENCE_LENGTH`, in UTF-16 code units like Node.
pub const MAX_HELD_SEQUENCE_LENGTH: usize = 512 * 1024;
pub const MAX_HELD_ESCAPE_LENGTH: usize = 5;
pub const OVERSIZED_SEQUENCE: &str = "\u{18}";
pub const STRING_TERMINATOR: &str = "\u{1b}\\";

const ESC: char = '\u{1b}';

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sanitized {
    pub visible_text: String,
    pub pending_control_sequence: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct C1Effect {
    next: String,
    query: bool,
    safe: String,
}

struct C1Hit {
    effect: C1Effect,
    index: usize,
}

struct StringEnd {
    end: usize,
    c1: Option<C1Hit>,
}

fn char_at(input: &str, index: usize) -> Option<char> {
    input.get(index..).and_then(|rest| rest.chars().next())
}

fn utf16_len(value: &str) -> usize {
    value.encode_utf16().count()
}

fn is_csi_final_byte(ch: char) -> bool {
    let code = ch as u32;
    (0x40..=0x7e).contains(&code)
}

fn is_control_sequence_cancel(ch: char) -> bool {
    matches!(ch as u32, 0x18 | 0x1a)
}

fn should_strip_csi_sequence(body: &str, final_byte: char) -> bool {
    if final_byte == 'n' {
        return true;
    }
    if final_byte == 'R' && body.chars().all(|ch| matches!(ch, '0'..='9' | ';' | '?')) {
        return true;
    }
    if final_byte == 'c'
        && body
            .chars()
            .all(|ch| matches!(ch, '>' | '=' | '0'..='9' | ';' | '?'))
    {
        return true;
    }
    // Strip DECRQM/DECRPM query traffic to prevent echoed replies during replay; $ guards preserve setters.
    if (final_byte == 'p' || final_byte == 'y')
        && body
            .strip_suffix('$')
            .is_some_and(|prefix| prefix.chars().all(|ch| matches!(ch, '0'..='9' | ';' | '?')))
    {
        return true;
    }
    // XTVERSION query (>q). DECSCUSR (space-intermediate q) stays.
    if final_byte == 'q'
        && body
            .strip_prefix('>')
            .is_some_and(|rest| rest.chars().all(|ch| matches!(ch, '0'..='9' | ';')))
    {
        return true;
    }
    // Kitty keyboard protocol query/reply (?u). Restore-cursor (bare u) stays.
    if final_byte == 'u' && body.starts_with('?') {
        return true;
    }
    false
}

// Strip DECRQSS/XTGETTCAP query traffic; replaying queries triggers fresh replies without visual value.
fn should_strip_dcs_sequence(content: &str) -> bool {
    let rest = content
        .strip_prefix('0')
        .or_else(|| content.strip_prefix('1'))
        .unwrap_or(content);
    let after_sign = rest.strip_prefix('$').or_else(|| rest.strip_prefix('+'));
    after_sign.is_some_and(|value| value.starts_with('q') || value.starts_with('r'))
}

// Ghostty reports colours as `rgb:rrrr/gggg/bbbb`; a lone shorter `rgb:` value only sets one.
fn is_lone_short_rgb_setter(content: &str) -> bool {
    let bytes = content.as_bytes();
    let digits_end = bytes
        .iter()
        .position(|byte| !byte.is_ascii_digit())
        .unwrap_or(bytes.len());
    if digits_end == 0 {
        return false;
    }
    let Some(rest) = content.get(digits_end..) else {
        return false;
    };
    if !rest
        .as_bytes()
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b";rgb:"))
    {
        return false;
    }
    let Some(tail) = rest.get(5..) else {
        return false;
    };
    let mut groups = tail.split('/');
    let (Some(first), Some(second), Some(third), None) =
        (groups.next(), groups.next(), groups.next(), groups.next())
    else {
        return false;
    };
    let is_hex_group = |group: &str| {
        (1..=4).contains(&group.len()) && group.bytes().all(|byte| byte.is_ascii_hexdigit())
    };
    if !is_hex_group(first) || !is_hex_group(second) || !is_hex_group(third) {
        return false;
    }
    !(first.len() == 4 && second.len() == 4 && third.len() == 4)
}

fn should_strip_osc_sequence(content: &str) -> bool {
    let rest = content
        .strip_prefix("10;")
        .or_else(|| content.strip_prefix("11;"))
        .or_else(|| content.strip_prefix("12;"));
    rest.is_some_and(|value| value.starts_with('?') || value.starts_with("rgb:"))
        && !is_lone_short_rgb_setter(content)
}

// An OSC 4 whose every colour is "?" reports palette entries and sets none. Ghostty skips C0
// controls inside an OSC, runs one that CAN or SUB ends, and reads the pairs past empty fields.
fn is_osc_palette_query(content: &str) -> bool {
    if !content
        .trim_start_matches(|ch: char| (ch as u32) <= 0x1f)
        .starts_with('4')
        || !content.contains('?')
    {
        return false;
    }
    let cleaned: String = content.chars().filter(|ch| (*ch as u32) > 0x1f).collect();
    let fields: Vec<&str> = cleaned
        .split(';')
        .filter(|field| !field.is_empty())
        .collect();
    let Some((code, pairs)) = fields.split_first() else {
        return false;
    };
    *code == "4"
        && pairs.len() > 1
        && pairs
            .iter()
            .enumerate()
            .all(|(at, field)| at % 2 == 0 || *field == "?")
}

fn strip_string_terminator(value: &str) -> &str {
    if let Some(rest) = value.strip_suffix("\u{1b}\\") {
        return rest;
    }
    if let Some(rest) = value.strip_suffix('\u{7}') {
        return rest;
    }
    if let Some(rest) = value.strip_suffix('\u{9c}') {
        return rest;
    }
    value
}

// Outside ground and OSC, libghostty parses a code point's UTF-8 bytes one at a time: 0x80-0x9F
// act as C1 controls, the rest are dropped. Bytes left over after a return to ground print U+FFFD.
fn c1_effect(code_point: char) -> Option<C1Effect> {
    let code = code_point as u32;
    let mut next: Option<String> = None;
    let mut query = false;
    let mut safe = String::new();
    let mut shift: i32 = if code > 0xffff {
        12
    } else if code > 0x7ff {
        6
    } else {
        0
    };
    while shift >= 0 {
        let byte = (0x80 | ((code >> (shift as u32)) & 0x3f)) as u8;
        if next.as_deref() == Some("") {
            safe.push('\u{fffd}');
        } else if next
            .as_deref()
            .is_some_and(|value| value.starts_with("\u{1b}]"))
        {
            if let Some(value) = next.as_mut() {
                value.push('\u{fffd}');
            }
        } else if byte == 0x9b {
            next = Some(String::from("\u{1b}["));
        } else if byte == 0x9d {
            next = Some(String::from("\u{1b}]"));
        } else if byte == 0x90 {
            next = Some(String::from("\u{1b}P"));
        } else if byte == 0x98 || byte == 0x9e || byte == 0x9f {
            next = Some(String::from("\u{1b}_"));
        } else if byte < 0xa0 {
            next = Some(String::new());
            query = byte == 0x9a;
            // Any other C1 control but ST runs as ESC plus the byte less 0x40.
            safe = if query || byte == 0x9c {
                String::new()
            } else {
                format!("\u{1b}{}", char::from(byte - 0x40))
            };
        }
        shift -= 6;
    }
    next.map(|next| C1Effect { next, query, safe })
}

// BEL ends only OSC; inside DCS, PM and APC it is payload. Non-ASCII is the reverse: libghostty
// keeps it inside OSC, while a C1 byte in it ends the other strings.
fn find_string_end(input: &str, start: usize, is_osc: bool) -> Option<StringEnd> {
    let mut index = start;
    while index < input.len() {
        let ch = char_at(input, index)?;
        let code = ch as u32;
        if (is_osc && code == 0x07) || is_control_sequence_cancel(ch) {
            return Some(StringEnd {
                end: index + 1,
                c1: None,
            });
        }
        // Like xterm.js, an ESC that does not start ST ends the string and begins the next sequence.
        if code == 0x1b {
            if index + 1 >= input.len() {
                return None;
            }
            let next_byte = input.as_bytes().get(index + 1).copied();
            return Some(StringEnd {
                end: if next_byte == Some(0x5c) {
                    index + 2
                } else {
                    index
                },
                c1: None,
            });
        }
        if code >= 0x80 && !is_osc {
            let end = index + ch.len_utf8();
            let Some(effect) = c1_effect(ch) else {
                index = end;
                continue;
            };
            return Some(StringEnd {
                end,
                c1: Some(C1Hit { effect, index }),
            });
        }
        index += ch.len_utf8();
    }
    None
}

fn is_escape_intermediate_byte(ch: char) -> bool {
    let code = ch as u32;
    (0x20..=0x2f).contains(&code)
}

fn is_escape_final_byte(ch: char) -> bool {
    let code = ch as u32;
    (0x30..=0x7e).contains(&code)
}

fn find_escape_sequence_end_index(input: &str, start: usize) -> Option<usize> {
    let mut cursor = start;
    while cursor < input.len() {
        let ch = char_at(input, cursor)?;
        if !is_escape_intermediate_byte(ch) {
            break;
        }
        cursor += ch.len_utf8();
    }
    if cursor >= input.len() {
        return None;
    }
    let ch = char_at(input, cursor)?;
    // A second ESC restarts the sequence, so leave it for the next pass.
    if ch == ESC {
        return Some(cursor);
    }
    if is_escape_final_byte(ch) {
        return Some(cursor + 1);
    }
    let start_ch = char_at(input, start)?;
    Some(start + start_ch.len_utf8())
}

/// `sanitizeTerminalHistoryChunk(pendingControlSequence, data)`.
pub fn sanitize_history_chunk(pending_control_sequence: &str, data: &str) -> Sanitized {
    if pending_control_sequence.is_empty() && !data.contains(ESC) {
        return Sanitized {
            visible_text: data.to_owned(),
            pending_control_sequence: String::new(),
        };
    }

    let resumes_oversized = pending_control_sequence.starts_with(OVERSIZED_SEQUENCE);
    let held = if resumes_oversized {
        pending_control_sequence
            .strip_prefix(OVERSIZED_SEQUENCE)
            .unwrap_or(pending_control_sequence)
    } else {
        pending_control_sequence
    };
    let input = format!("{held}{data}");
    // Only the held text's final character, an ESC or a high surrogate, can begin an end split
    // across chunks.
    let pending_scan_start = held.char_indices().next_back().map_or(0, |(at, _)| at);
    let mut visible_text = String::new();
    let mut index = 0usize;
    // Set when a C1 code point began the sequence at `index`: the ESC form that stands in for it.
    let mut c1_introducer = String::new();

    while index < input.len() {
        let Some(ch) = char_at(&input, index) else {
            break;
        };

        if !c1_introducer.is_empty() || ch == ESC {
            // Empty for a sequence the input introduces itself, which starts with ESC at `index`.
            let prefix = std::mem::take(&mut c1_introducer);
            let oversized = resumes_oversized && index == 0;
            let content_start = if prefix.is_empty() { index + 2 } else { index };
            let next_code = if prefix.is_empty() {
                input.get(index + 1..).and_then(|rest| rest.chars().next())
            } else {
                prefix.chars().nth(1)
            };
            let Some(next_code) = next_code else {
                return Sanitized {
                    visible_text,
                    pending_control_sequence: input.get(index..).unwrap_or("").to_owned(),
                };
            };

            if next_code == '[' {
                // A held CSI has not ended, so only its last code unit is scanned again.
                let mut cursor = if index == 0 {
                    max(content_start, pending_scan_start)
                } else {
                    content_start
                };
                // Inside a CSI Ghostty executes 0x00-0x0F and ignores DEL and 0x10-0x1F, which it would
                // print in ground state. None join the parameters; only executed ones survive a strip.
                let executed_controls = |end: usize| -> String {
                    input
                        .get(content_start..end)
                        .unwrap_or("")
                        .chars()
                        .filter(|value| (*value as u32) <= 0x0f)
                        .collect()
                };
                while cursor < input.len() {
                    let Some(cursor_ch) = char_at(&input, cursor) else {
                        break;
                    };
                    let cancelled = is_control_sequence_cancel(cursor_ch);
                    if cancelled || is_csi_final_byte(cursor_ch) {
                        let body: String = input
                            .get(content_start..cursor)
                            .unwrap_or("")
                            .chars()
                            .filter(|value| {
                                let code = *value as u32;
                                (0x20..=0x7e).contains(&code)
                            })
                            .collect();
                        if !oversized && (cancelled || !should_strip_csi_sequence(&body, cursor_ch))
                        {
                            visible_text.push_str(&prefix);
                            visible_text.push_str(input.get(index..cursor + 1).unwrap_or(""));
                        } else {
                            visible_text.push_str(&executed_controls(cursor));
                        }
                        index = cursor + 1;
                        break;
                    }
                    if (cursor_ch as u32) >= 0x80 {
                        let end = cursor + cursor_ch.len_utf8();
                        if let Some(c1) = c1_effect(cursor_ch) {
                            // The CSI ends here undispatched, so it is kept only when the terminal is back in
                            // ground with nothing to answer.
                            if !oversized && c1.next.is_empty() && !c1.query {
                                visible_text.push_str(&prefix);
                                visible_text.push_str(input.get(index..end).unwrap_or(""));
                            } else {
                                visible_text.push_str(&executed_controls(cursor));
                                visible_text.push_str(&c1.safe);
                            }
                            c1_introducer = c1.next;
                            index = end;
                            break;
                        }
                        cursor = end;
                        continue;
                    }
                    // An ESC abandons the CSI and starts the next sequence, which may be stripped.
                    if cursor_ch == ESC {
                        visible_text.push_str(&executed_controls(cursor));
                        index = cursor;
                        break;
                    }
                    cursor += 1;
                }
                if cursor >= input.len() {
                    let unfinished = format!("{prefix}{}", input.get(index..).unwrap_or(""));
                    if oversized || utf16_len(&unfinished) > MAX_HELD_SEQUENCE_LENGTH {
                        // The terminal has run these controls already, so history takes them as they come.
                        if !oversized {
                            visible_text.push_str(STRING_TERMINATOR);
                        }
                        visible_text.push_str(&executed_controls(cursor));
                        return Sanitized {
                            visible_text,
                            pending_control_sequence: format!("{OVERSIZED_SEQUENCE}\u{1b}["),
                        };
                    }
                    return Sanitized {
                        visible_text,
                        pending_control_sequence: unfinished,
                    };
                }
                continue;
            }

            if next_code == ']' || next_code == 'P' || next_code == '^' || next_code == '_' {
                let string_end = find_string_end(
                    &input,
                    max(content_start, pending_scan_start),
                    next_code == ']',
                );
                let Some(string_end) = string_end else {
                    let unfinished = format!("{prefix}{}", input.get(index..).unwrap_or(""));
                    if oversized || utf16_len(&unfinished) > MAX_HELD_SEQUENCE_LENGTH {
                        if !oversized {
                            visible_text.push_str(STRING_TERMINATOR);
                        }
                        let end_start = if unfinished.ends_with(ESC) {
                            "\u{1b}"
                        } else {
                            ""
                        };
                        let first_two = unfinished.get(..2).unwrap_or(&unfinished);
                        return Sanitized {
                            visible_text,
                            pending_control_sequence: format!(
                                "{OVERSIZED_SEQUENCE}{first_two}{end_start}"
                            ),
                        };
                    }
                    return Sanitized {
                        visible_text,
                        pending_control_sequence: unfinished,
                    };
                };
                let content_end = string_end
                    .c1
                    .as_ref()
                    .map_or(string_end.end, |hit| hit.index);
                let raw_content = format!(
                    "{}{}",
                    prefix.get(2..).unwrap_or(""),
                    input.get(content_start..content_end).unwrap_or("")
                );
                let content = strip_string_terminator(&raw_content);
                // ST ends what the query's ESC cut short and leaves ground state, as the query does when it
                // has its own terminator. Without one, the query ends at the next ESC, which history may
                // strip, so ST would not replay the same and the query stays.
                if !oversized && next_code == ']' && is_osc_palette_query(content) && {
                    let raw = input.get(index..string_end.end).unwrap_or("");
                    raw.ends_with('\u{7}')
                        || raw.ends_with('\u{18}')
                        || raw.ends_with('\u{1a}')
                        || raw.ends_with("\u{1b}\\")
                } {
                    visible_text.push_str(STRING_TERMINATOR);
                    index = string_end.end;
                    continue;
                }
                let strip = oversized
                    || (next_code == ']' && should_strip_osc_sequence(content))
                    || (next_code == 'P' && should_strip_dcs_sequence(content));
                if string_end.c1.is_none()
                    || (!strip
                        && string_end
                            .c1
                            .as_ref()
                            .is_some_and(|hit| hit.effect.next.is_empty() && !hit.effect.query))
                {
                    if !strip {
                        visible_text.push_str(&prefix);
                        visible_text.push_str(input.get(index..string_end.end).unwrap_or(""));
                    }
                } else {
                    // ST stands in for a code point that cannot be replayed as it came.
                    let closed = if strip {
                        String::new()
                    } else if let Some(hit) = string_end.c1.as_ref() {
                        format!(
                            "{}{}\u{9c}",
                            prefix,
                            input.get(index..hit.index).unwrap_or("")
                        )
                    } else {
                        String::new()
                    };
                    visible_text.push_str(&closed);
                    if let Some(hit) = string_end.c1.as_ref() {
                        visible_text.push_str(&hit.effect.safe);
                        c1_introducer = hit.effect.next.clone();
                    }
                }
                index = string_end.end;
                continue;
            }

            let escape_sequence_end_index = find_escape_sequence_end_index(&input, index + 1);
            let Some(escape_sequence_end_index) = escape_sequence_end_index else {
                let pending_end = (index + MAX_HELD_ESCAPE_LENGTH).min(input.len());
                return Sanitized {
                    visible_text,
                    pending_control_sequence: input
                        .get(index..pending_end)
                        .unwrap_or("")
                        .to_owned(),
                };
            };
            // ESC Z (DECID) is the legacy primary device attributes query.
            if next_code != 'Z' {
                visible_text.push_str(input.get(index..escape_sequence_end_index).unwrap_or(""));
            }
            index = escape_sequence_end_index;
            continue;
        }

        // One slice per printable run: every chunk of coloured output reaches this loop.
        let search_from = index + ch.len_utf8();
        let next_sequence_start = input
            .get(search_from..)
            .and_then(|rest| rest.find(ESC))
            .map_or(input.len(), |offset| search_from + offset);
        visible_text.push_str(input.get(index..next_sequence_start).unwrap_or(""));
        index = next_sequence_start;
    }

    Sanitized {
        visible_text,
        pending_control_sequence: c1_introducer,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn sanitizes_the_golden_table() {
        let cases: &[(&str, &str, &str, &str)] = &[
            ("", "plain text\u{d}\u{a}", "plain text\u{d}\u{a}", ""),
            ("", "a\u{1b}[31mred\u{1b}[0m", "a\u{1b}[31mred\u{1b}[0m", ""),
            ("", "x\u{1b}[6ny", "xy", ""),
            ("", "x\u{1b}[12;40Ry", "xy", ""),
            ("", "x\u{1b}[?1;2cy", "xy", ""),
            ("", "x\u{1b}[>0;276;0cy", "xy", ""),
            ("", "x\u{1b}[?2026$py", "xy", ""),
            ("", "x\u{1b}[2 qy", "x\u{1b}[2 qy", ""),
            ("", "x\u{1b}[>qy", "xy", ""),
            ("", "x\u{1b}[?uy", "xy", ""),
            ("", "x\u{1b}[uy", "x\u{1b}[uy", ""),
            ("", "x\u{1b}[1\u{18}y", "x\u{1b}[1\u{18}y", ""),
            ("", "x\u{1b}[1\u{1}\u{12}my", "x\u{1b}[1\u{1}\u{12}my", ""),
            ("", "x\u{1b}[1\u{1}\u{12}ny", "x\u{1}y", ""),
            ("", "x\u{1b}[3", "x", "\u{1b}[3"),
            ("\u{1b}[3", "1mok", "\u{1b}[31mok", ""),
            ("", "x\u{1b}]0;title\u{7}y", "x\u{1b}]0;title\u{7}y", ""),
            (
                "",
                "x\u{1b}]0;title\u{1b}\\y",
                "x\u{1b}]0;title\u{1b}\\y",
                "",
            ),
            ("", "x\u{1b}]11;?\u{7}y", "xy", ""),
            ("", "x\u{1b}]11;rgb:ffff/0000/0000\u{1b}\\y", "xy", ""),
            (
                "",
                "x\u{1b}]11;rgb:ff/00/00\u{7}y",
                "x\u{1b}]11;rgb:ff/00/00\u{7}y",
                "",
            ),
            ("", "x\u{1b}]4;1;?\u{7}y", "x\u{1b}\\y", ""),
            ("", "x\u{1b}]4;1;?;2;?\u{1b}\\y", "x\u{1b}\\y", ""),
            (
                "",
                "x\u{1b}]4;1;rgb:ff/00/00\u{7}y",
                "x\u{1b}]4;1;rgb:ff/00/00\u{7}y",
                "",
            ),
            ("", "x\u{1b}P$qm\u{1b}\\y", "xy", ""),
            ("", "x\u{1b}P+q544e\u{1b}\\y", "xy", ""),
            ("", "x\u{1b}Pq#0\u{1b}\\y", "x\u{1b}Pq#0\u{1b}\\y", ""),
            ("", "x\u{1b}_Gi=1\u{1b}\\y", "x\u{1b}_Gi=1\u{1b}\\y", ""),
            ("", "x\u{1b}]0;ti\u{1b}[31m", "x\u{1b}]0;ti\u{1b}[31m", ""),
            ("", "x\u{1b}]0;tiêu đề\u{7}y", "x\u{1b}]0;tiêu đề\u{7}y", ""),
            ("", "x\u{1b}Pab\u{85}cd", "x\u{1b}Pab\u{85}cd", ""),
            ("", "x\u{1b}Pab\u{9a}cd", "x\u{1b}Pab\u{9c}cd", ""),
            ("", "x\u{1b}Pab\u{9b}cd", "x\u{1b}Pab\u{9c}d", ""),
            ("", "x\u{1b}[1\u{85}y", "x\u{1b}[1\u{85}y", ""),
            ("", "x\u{1b}[1\u{9a}y", "xy", ""),
            ("", "x\u{1b}[1\u{9c}", "x\u{1b}[1\u{9c}", ""),
            ("", "x\u{1b}[1émy", "x\u{1b}[1émy", ""),
            ("", "x\u{1b}Zy", "xy", ""),
            ("", "x\u{1b}(By", "x\u{1b}(By", ""),
            ("", "x\u{1b}(\u{1b}[1my", "x\u{1b}(\u{1b}[1my", ""),
            ("", "x\u{1b}", "x", "\u{1b}"),
            ("\u{1b}", "[1mok", "\u{1b}[1mok", ""),
            ("", "x\u{1b}]0;t", "x", "\u{1b}]0;t"),
            ("\u{1b}]0;t", "itle\u{7}z", "\u{1b}]0;title\u{7}z", ""),
            ("\u{1b}]0;t\u{1b}", "\\z", "\u{1b}]0;t\u{1b}\\z", ""),
            ("", "OLD\u{1b}c\u{1b}[31mNEW", "OLD\u{1b}c\u{1b}[31mNEW", ""),
            (
                "",
                "abc\u{1b}7\u{1b}[2;5HB\u{1b}8Z",
                "abc\u{1b}7\u{1b}[2;5HB\u{1b}8Z",
                "",
            ),
            ("\u{1b}!\"#$", "%&", "", "\u{1b}!\"#$"),
            ("\u{1b}!\"#$", "%&B", "\u{1b}!\"#$%&B", ""),
            ("", "\u{9b}31m", "\u{9b}31m", ""),
            ("", "\u{1b}]0;😀\u{7}", "\u{1b}]0;😀\u{7}", ""),
            ("", "\u{1b}P😀x\u{1b}\\", "\u{1b}P😀x\u{1b}\\", ""),
        ];

        for (held, data, visible_text, pending_control_sequence) in cases {
            assert_eq!(
                sanitize_history_chunk(held, data),
                Sanitized {
                    visible_text: (*visible_text).to_owned(),
                    pending_control_sequence: (*pending_control_sequence).to_owned(),
                },
                "held={held:?} data={data:?}"
            );
        }
    }

    #[test]
    fn holds_and_releases_oversized_sequences() {
        let limit = MAX_HELD_SEQUENCE_LENGTH;
        for (intro, terminator) in [("\u{1b}]", "\u{7}"), ("\u{1b}[", "m")] {
            let mut at_limit = String::from(intro);
            at_limit.push_str(&"0".repeat(limit - intro.len()));
            assert_eq!(
                sanitize_history_chunk("", &at_limit),
                Sanitized {
                    visible_text: String::new(),
                    pending_control_sequence: at_limit.clone(),
                }
            );
            let ended = format!("{at_limit}0{terminator}");
            assert_eq!(
                sanitize_history_chunk("", &ended),
                Sanitized {
                    visible_text: ended.clone(),
                    pending_control_sequence: String::new(),
                }
            );
            let over = sanitize_history_chunk("", &format!("ab{at_limit}0"));
            assert_eq!(
                over,
                Sanitized {
                    visible_text: format!("ab{STRING_TERMINATOR}"),
                    pending_control_sequence: format!("{OVERSIZED_SEQUENCE}{intro}"),
                }
            );
            let resume =
                sanitize_history_chunk(&over.pending_control_sequence, "00\u{7}\u{1b}\\done");
            let expected_visible = if intro == "\u{1b}]" {
                "\u{1b}\\done".to_owned()
            } else {
                "\u{7}\u{1b}\\done".to_owned()
            };
            assert_eq!(
                resume,
                Sanitized {
                    visible_text: expected_visible,
                    pending_control_sequence: String::new(),
                }
            );
            let resume_ending = sanitize_history_chunk(&over.pending_control_sequence, "00\u{1b}");
            assert_eq!(
                resume_ending,
                Sanitized {
                    visible_text: String::new(),
                    pending_control_sequence: if intro == "\u{1b}]" {
                        format!("{OVERSIZED_SEQUENCE}\u{1b}]\u{1b}")
                    } else {
                        "\u{1b}".to_owned()
                    },
                }
            );
        }
    }

    #[test]
    fn keeps_line_feeds_executed_inside_an_oversized_csi() {
        let limit = MAX_HELD_SEQUENCE_LENGTH;
        let data = format!("\u{1b}[{}", "1\n".repeat(limit / 2));
        let sanitized = sanitize_history_chunk("", &data);
        assert_eq!(
            sanitized.pending_control_sequence,
            format!("{OVERSIZED_SEQUENCE}\u{1b}[")
        );
        assert_eq!(sanitized.visible_text.len(), 262146);
        assert!(sanitized.visible_text.starts_with("\u{1b}\\\n\n\n\n"));
    }
}
