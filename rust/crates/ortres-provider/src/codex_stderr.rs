#![allow(dead_code)]

pub const STDERR_TAIL_MAX_CHARS: usize = 8_192;
pub const STDERR_EXCERPT_MAX_CHARS: usize = 512;

fn js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n'
            | '\u{b}'
            | '\u{c}'
            | '\r'
            | ' '
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'
            | '\u{2001}'
            | '\u{2002}'
            | '\u{2003}'
            | '\u{2004}'
            | '\u{2005}'
            | '\u{2006}'
            | '\u{2007}'
            | '\u{2008}'
            | '\u{2009}'
            | '\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

fn utf16_len(s: &str) -> usize {
    s.chars().map(|c| c.len_utf16()).sum()
}

fn utf16_slice(s: &str, start_units: usize, end_units: usize) -> String {
    let mut out = String::new();
    let mut cur = 0usize;
    for ch in s.chars() {
        let len = ch.len_utf16();
        let next = cur + len;
        if cur < start_units && start_units < next {
            if start_units < end_units {
                out.push('\u{FFFD}');
            }
            cur = next;
            continue;
        }
        if cur >= end_units {
            break;
        }
        if cur >= start_units {
            if next <= end_units {
                out.push(ch);
            } else if end_units > cur {
                out.push('\u{FFFD}');
                break;
            }
        }
        cur = next;
    }
    out
}

fn utf16_last_n(s: &str, n: usize) -> String {
    let total = utf16_len(s);
    if total <= n {
        s.to_owned()
    } else {
        utf16_slice(s, total - n, total)
    }
}

fn is_intermediate(c: char) -> bool {
    matches!(c, '[' | ']' | '(' | ')' | '#' | ';' | '?')
}

fn is_final_char(c: char) -> bool {
    if c.is_ascii_digit() {
        return true;
    }
    matches!(
        c,
        'A'..='P' | 'R'..='T' | 'Z' | 'c' | 'f'..='n' | 'q'..='u' | 'y' | '=' | '>' | '<' | '~'
    )
}

fn param_group_possible_ends(chars: &[char], start: usize) -> Vec<usize> {
    let mut results = Vec::new();
    if start >= chars.len() || !chars[start].is_ascii_digit() {
        return results;
    }
    for first_len in (1..=4).rev() {
        if start + first_len > chars.len() {
            continue;
        }
        if !chars[start..start + first_len]
            .iter()
            .all(|c| c.is_ascii_digit())
        {
            continue;
        }
        let pos = start + first_len;
        let mut deeper = Vec::new();
        collect_repeat_ends(chars, pos, &mut deeper);
        results.extend(deeper);
        results.push(pos);
    }
    results
}

fn collect_repeat_ends(chars: &[char], pos: usize, out: &mut Vec<usize>) {
    if pos >= chars.len() {
        return;
    }
    let sep = chars[pos];
    if sep != ';' && sep != ':' {
        return;
    }
    for dlen in (0..=4).rev() {
        if pos + 1 + dlen > chars.len() {
            continue;
        }
        if dlen > 0
            && !chars[pos + 1..pos + 1 + dlen]
                .iter()
                .all(|c| c.is_ascii_digit())
        {
            continue;
        }
        let next_pos = pos + 1 + dlen;
        collect_repeat_ends(chars, next_pos, out);
        out.push(next_pos);
    }
}

fn param_group_possible_ends_ordered(chars: &[char], start: usize) -> Vec<usize> {
    let mut all = Vec::new();
    for first_len in (1..=4).rev() {
        if start + first_len > chars.len()
            || !chars[start..start + first_len]
                .iter()
                .all(|c| c.is_ascii_digit())
        {
            continue;
        }
        let pos = start + first_len;
        let mut deeper = Vec::new();
        collect_repeat_ends(chars, pos, &mut deeper);
        all.extend(deeper);
        all.push(pos);
    }
    all
}

fn match_b_pattern(chars: &[char], start: usize) -> Option<usize> {
    if chars[start] != '\u{1b}' && chars[start] != '\u{9b}' {
        return None;
    }
    let mut inter_end = start + 1;
    while inter_end < chars.len() && is_intermediate(chars[inter_end]) {
        inter_end += 1;
    }
    for p in (start + 1..=inter_end).rev() {
        let ends = param_group_possible_ends_ordered(chars, p);
        for end in ends {
            if end < chars.len() && is_final_char(chars[end]) {
                return Some(end + 1);
            }
        }
        if p < chars.len() && is_final_char(chars[p]) {
            return Some(p + 1);
        }
    }
    None
}

pub fn strip_vt_control_characters(text: &str) -> String {
    if !text.contains('\u{1b}') && !text.contains('\u{9b}') {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c == '\u{1b}' || c == '\u{9b}' {
            if c == '\u{1b}' && i + 1 < chars.len() && chars[i + 1] == ']' {
                let mut found = None;
                let mut k = i + 2;
                while k < chars.len() {
                    let ch = chars[k];
                    if ch == '\u{7}' || ch == '\u{9c}' {
                        found = Some(k + 1);
                        break;
                    }
                    if ch == '\u{1b}' && k + 1 < chars.len() && chars[k + 1] == '\\' {
                        found = Some(k + 2);
                        break;
                    }
                    k += 1;
                }
                if let Some(end) = found {
                    i = end;
                    continue;
                }
            }
            if let Some(end) = match_b_pattern(&chars, i) {
                i = end;
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
    out
}

pub fn append_stderr_tail(current: &str, chunk: &str) -> String {
    let combined = format!("{current}{chunk}");
    let len = utf16_len(&combined);
    if len <= STDERR_TAIL_MAX_CHARS {
        combined
    } else {
        utf16_slice(&combined, len - STDERR_TAIL_MAX_CHARS, len)
    }
}

fn is_error_line(line: &str) -> bool {
    if line.is_empty() {
        return false;
    }
    let chars: Vec<char> = line.chars().collect();
    let mut w_end = 0;
    while w_end < chars.len() && chars[w_end].is_ascii_alphabetic() {
        w_end += 1;
    }
    if w_end == 0 {
        return false;
    }
    let w: String = chars[..w_end].iter().collect();
    let wl = w.to_ascii_lowercase();
    if !(wl.ends_with("error") || wl == "fatal") {
        return false;
    }
    let after_w = &line[w_end..];
    let mut colon_pos = None;
    if after_w.starts_with(':') {
        colon_pos = Some(w_end + 1);
    } else {
        let mut pos = 0;
        if after_w.starts_with(' ') {
            pos = 1;
        }
        if pos < after_w.len() && after_w[pos..].starts_with('[') {
            let after_open = pos + 1;
            if after_open < after_w.len()
                && let Some(close_idx) = after_w[after_open..].find(']')
                && close_idx >= 1
            {
                let after_close = after_open + close_idx + 1;
                if after_close < after_w.len() && after_w[after_close..].starts_with(':') {
                    colon_pos = Some(w_end + after_close + 1);
                }
            }
        }
    }
    let colon_idx = match colon_pos {
        Some(p) => p,
        None => return false,
    };
    let after_colon = &line[colon_idx..];
    let mut i = 0;
    let ac: Vec<char> = after_colon.chars().collect();
    while i < ac.len() && js_space(ac[i]) {
        i += 1;
    }
    i < ac.len()
}

fn is_exit_summary(line: &str) -> bool {
    let mut s = line;
    if s.ends_with('.') {
        s = &s[..s.len() - 1];
    }
    let end = s.len();
    let mut digit_start = end;
    while digit_start > 0 && s.as_bytes()[digit_start - 1].is_ascii_digit() {
        digit_start -= 1;
    }
    if digit_start == end {
        return false;
    }
    let after_digits = &s[..digit_start];
    let after_chars: Vec<char> = after_digits.chars().collect();
    if after_chars.is_empty() {
        return false;
    }
    let mut space_start = after_chars.len();
    while space_start > 0 && js_space(after_chars[space_start - 1]) {
        space_start -= 1;
    }
    if space_start == after_chars.len() {
        return false;
    }
    let before_space = after_chars[..space_start].iter().collect::<String>();
    let lower = before_space.to_ascii_lowercase();
    let phrases = ["exit status", "exit code", "exited with code"];
    for phrase in phrases {
        if lower.ends_with(phrase) {
            if lower.len() == phrase.len() {
                return true;
            }
            let before: Vec<char> = before_space.chars().collect();
            let phrase_len = phrase.chars().count();
            if before.len() < phrase_len {
                continue;
            }
            if before.len() == phrase_len {
                return true;
            }
            let prev = before[before.len() - phrase_len - 1];
            if !(prev.is_ascii_alphanumeric() || prev == '_') {
                return true;
            }
        }
    }
    false
}

pub fn stderr_excerpt(tail: &str) -> Option<String> {
    let stripped = strip_vt_control_characters(tail);
    let mut lines: Vec<String> = Vec::new();
    for raw_line in stripped.split('\n') {
        let chars: Vec<char> = raw_line.chars().collect();
        let mut start = 0;
        while start < chars.len() && js_space(chars[start]) {
            start += 1;
        }
        let mut end = chars.len();
        while end > start && js_space(chars[end - 1]) {
            end -= 1;
        }
        let trimmed: String = chars[start..end].iter().collect();
        if trimmed.is_empty() {
            continue;
        }
        let mut collapsed = String::new();
        let mut in_space = false;
        for ch in trimmed.chars() {
            if js_space(ch) {
                if !in_space {
                    collapsed.push(' ');
                    in_space = true;
                }
            } else {
                collapsed.push(ch);
                in_space = false;
            }
        }
        if !collapsed.is_empty() {
            lines.push(collapsed);
        }
    }
    if lines.is_empty() {
        return None;
    }
    let error_index: Option<usize> = lines.iter().rposition(|line| is_error_line(line));
    let is_trailing_note = |line: &str| {
        line.get(..5)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("note:"))
            && line
                .get(5..)
                .and_then(|rest| rest.chars().next())
                .is_some_and(js_space)
    };
    let cause_index = lines.iter().rposition(|line| !is_trailing_note(line));
    let ends_with_note = cause_index.is_some_and(|cause| cause < lines.len() - 1);
    let last_line = lines.last()?;
    let last_is_exit_summary = is_exit_summary(last_line);
    let line_index = if error_index.is_none() || last_is_exit_summary {
        if ends_with_note {
            cause_index.unwrap_or(lines.len() - 1)
        } else {
            lines.len() - 1
        }
    } else {
        error_index.unwrap_or(lines.len() - 1)
    };
    let line = &lines[line_index];
    let context_lines = if is_exit_summary(line) {
        2
    } else if Some(line_index) == cause_index && ends_with_note {
        1
    } else {
        0
    };
    let excerpt = if context_lines > 0 {
        lines[line_index.saturating_sub(context_lines)..=line_index].join(" | ")
    } else {
        line.clone()
    };
    let len = utf16_len(&excerpt);
    if len <= STDERR_EXCERPT_MAX_CHARS {
        Some(excerpt)
    } else if excerpt != *line {
        let tail_part = utf16_last_n(&excerpt, STDERR_EXCERPT_MAX_CHARS - 1);
        Some(format!("…{tail_part}"))
    } else {
        let head = utf16_slice(&excerpt, 0, STDERR_EXCERPT_MAX_CHARS - 1);
        Some(format!("{head}…"))
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn excerpt_cases() {
        let cases = vec![
            (
                "node:internal/modules/esm/resolve:873\n  throw new ERR_MODULE_NOT_FOUND(\n\nError [ERR_MODULE_NOT_FOUND]: Cannot find package 'x'\n    at packageResolve (node:internal/modules/esm/resolve:873:9)\n",
                Some("Error [ERR_MODULE_NOT_FOUND]: Cannot find package 'x'"),
            ),
            (
                "error: unexpected argument 'app-server' found\n\nUsage: codex [OPTIONS]\n",
                Some("error: unexpected argument 'app-server' found"),
            ),
            (
                "ERROR: Missing dependency\nUsage: codex [OPTIONS]\n",
                Some("ERROR: Missing dependency"),
            ),
            (
                "WARNING: proceeding without PATH aliases\nMissing OpenAI API key.\n",
                Some("Missing OpenAI API key."),
            ),
            (
                "Starting provider\nпроверить токен LLM: Get \"https://llm-gateway.example/api/models\": dial tcp: lookup llm-gateway.example: no such host\nне удалось отправить метрики на сервер: no such host\nОшибка: ошибка запуска плагина: exit status 1",
                Some(
                    "проверить токен LLM: Get \"https://llm-gateway.example/api/models\": dial tcp: lookup llm-gateway.example: no such host | не удалось отправить метрики на сервер: no such host | Ошибка: ошибка запуска плагина: exit status 1",
                ),
            ),
            (
                "oauth2: \"invalid_request\" \"Errors.OIDCSession.RefreshTokenInvalid\"\nError: provider launcher exited with code 1.",
                Some(
                    "oauth2: \"invalid_request\" \"Errors.OIDCSession.RefreshTokenInvalid\" | Error: provider launcher exited with code 1.",
                ),
            ),
            (
                "Error: starting provider\nlookup failed: no such host\nОшибка: exit status 1",
                Some(
                    "Error: starting provider | lookup failed: no such host | Ошибка: exit status 1",
                ),
            ),
            (
                "Error: command failed with exit code 1\n",
                Some("Error: command failed with exit code 1"),
            ),
            (
                "\u{1b}[31m  Error:\t  config.toml   is invalid \u{1b}[0m\r\n",
                Some("Error: config.toml is invalid"),
            ),
            (
                "\u{9b}31mError: invalid config\u{9b}0m\nUsage: codex [OPTIONS]\n",
                Some("Error: invalid config"),
            ),
            ("\n \t\r\n\u{1b}[0m\n", None),
            ("Error []: x\nlast line", Some("last line")),
            ("TypeError: boom\n    at x", Some("TypeError: boom")),
            (
                "fatal: not a git repository\n    at x",
                Some("fatal: not a git repository"),
            ),
            ("myerror:\nnext", Some("next")),
            ("Error: a\nfooexit status 1", Some("Error: a")),
            ("Error: a\nb\nexit code 1.2", Some("Error: a")),
        ];
        for (input, expected) in cases {
            let got = stderr_excerpt(input);
            let exp = expected.map(|s| s.to_owned());
            assert_eq!(got, exp, "input {:?}", input);
            if let Some(ref e) = got {
                assert!(utf16_len(e) <= 512, "excerpt too long: {:?}", e);
            }
        }
    }

    #[test]
    fn bounded() {
        let input = format!(
            "{}\noauth2: invalid_request\nError: launcher exited with code 1\n",
            "x".repeat(1000)
        );
        let got = stderr_excerpt(&input).unwrap();
        assert_eq!(utf16_len(&got), 512);
        let base = format!(
            "{} | oauth2: invalid_request | Error: launcher exited with code 1",
            "x".repeat(1000)
        );
        let expected_tail = utf16_last_n(&base, 511);
        let expected = format!("…{expected_tail}");
        assert_eq!(got, expected);
    }

    #[test]
    fn oversized_line() {
        let input = format!("Error: {}", "x".repeat(1000));
        let got = stderr_excerpt(&input).unwrap();
        let expected = format!("Error: {}…", "x".repeat(504));
        assert_eq!(got, expected);
        assert_eq!(utf16_len(&got), 512);
    }

    #[test]
    fn tail() {
        let tail = append_stderr_tail(
            &"a".repeat(8000),
            &format!("{}\nError: last", "b".repeat(400)),
        );
        assert_eq!(utf16_len(&tail), 8192);
        assert!(tail.starts_with("aaa"));
        assert!(tail.ends_with("Error: last"));
        assert_eq!(stderr_excerpt(&tail), Some("Error: last".to_owned()));
    }

    #[test]
    fn rust_crash_excerpts_keep_the_cause_before_the_backtrace_note() {
        let cases = [
            (
                [
                    "thread 'tokio-rt-worker' (51304) has overflowed its stack",
                    "memory allocation of 45408 bytes failed",
                    "note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace",
                ]
                .join("\n"),
                "thread 'tokio-rt-worker' (51304) has overflowed its stack | memory allocation of 45408 bytes failed",
            ),
            (
                [
                    "thread 'main' panicked at codex-rs/core/src/codex.rs:120:5:",
                    "called `Option::unwrap()` on a `None` value",
                    "note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace",
                ]
                .join("\n"),
                "thread 'main' panicked at codex-rs/core/src/codex.rs:120:5: | called `Option::unwrap()` on a `None` value",
            ),
        ];
        for (tail, expected) in cases {
            assert_eq!(stderr_excerpt(&tail), Some(expected.to_owned()));
        }
    }

    #[test]
    fn strip_cases() {
        let cases = vec![
            ("a\u{1b}]0;title\u{7}b", "ab"),
            (
                "a\u{1b}]8;;http://x\u{1b}\\link\u{1b}]8;;\u{1b}\\b",
                "alinkb",
            ),
            ("a\u{1b}]0;title", "aitle"),
            ("a\u{1b}[1234", "a"),
            ("a\u{1b}[?25hb", "ab"),
            ("a\u{1b}[1;2;3mb", "ab"),
            ("a\u{1b}(Bb", "ab"),
            ("a\u{1b}xb", "a\u{1b}xb"),
            ("a\u{1b}[12;b", "a;b"),
            ("a\u{1b}[123456mb", "a6mb"),
            ("x\u{9c}\u{1b}]2;t\u{9c}y", "x\u{9c}y"),
            ("\u{1b}[38:2:255:0:0mz", "z"),
            ("a\u{9b}?1049hb", "ab"),
            ("\u{1b}]0;a\u{1b}]0;b\u{7}c", "c"),
            ("a\u{1b}[;mb", "ab"),
            ("a\u{1b}[5;:12Zb", "ab"),
            ("plain", "plain"),
        ];
        for (input, expected) in cases {
            let got = strip_vt_control_characters(input);
            assert_eq!(got, expected, "strip input {:?}", input);
        }
    }
}
