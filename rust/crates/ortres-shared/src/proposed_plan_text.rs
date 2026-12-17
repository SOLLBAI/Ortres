use crate::js_text::{is_js_space, js_trim, js_trim_end};

fn is_line_terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// The heading matcher `H(s, i)` for `\s{0,3}#{1,6}\s+(.+)`, with JS backtracking order.
/// Returns the capture and the char index where it ends (before the line terminator or end).
fn heading_match(chars: &[char], start: usize) -> Option<(String, usize)> {
    let mut available = 0usize;
    while available < 3
        && chars
            .get(start + available)
            .is_some_and(|character| is_js_space(*character))
    {
        available += 1;
    }
    for a in (0..=available).rev() {
        let hash_start = start + a;
        if chars.get(hash_start) != Some(&'#') {
            continue;
        }
        let mut h = 0usize;
        while chars.get(hash_start + h) == Some(&'#') {
            h += 1;
        }
        if h > 6 {
            continue;
        }
        let space_start = hash_start + h;
        let mut k = 0usize;
        while chars
            .get(space_start + k)
            .is_some_and(|character| is_js_space(*character))
        {
            k += 1;
        }
        if k == 0 {
            continue;
        }
        for w in (1..=k).rev() {
            let capture_start = space_start + w;
            let Some(&first) = chars.get(capture_start) else {
                continue;
            };
            if is_line_terminator(first) {
                continue;
            }
            let mut capture_end = capture_start;
            while capture_end < chars.len() && !is_line_terminator(chars[capture_end]) {
                capture_end += 1;
            }
            let capture = chars
                .get(capture_start..capture_end)
                .map(|slice| slice.iter().collect())
                .unwrap_or_default();
            return Some((capture, capture_end));
        }
    }
    None
}

/// `^\s{0,3}#{1,6}\s+` at the start of a line (only the presence of the spaces matters).
fn starts_heading_prefix(chars: &[char]) -> bool {
    let mut available = 0usize;
    while available < 3
        && chars
            .get(available)
            .is_some_and(|character| is_js_space(*character))
    {
        available += 1;
    }
    for a in (0..=available).rev() {
        if chars.get(a) != Some(&'#') {
            continue;
        }
        let mut h = 0usize;
        while chars.get(a + h) == Some(&'#') {
            h += 1;
        }
        if h > 6 {
            continue;
        }
        let mut k = 0usize;
        while chars
            .get(a + h + k)
            .is_some_and(|character| is_js_space(*character))
        {
            k += 1;
        }
        if k >= 1 {
            return true;
        }
    }
    false
}

fn title_from_capture(capture: String) -> Option<String> {
    let trimmed = js_trim(&capture);
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

/// The first Markdown heading, taken as a proposed plan's title.
pub fn proposed_plan_title(plan_markdown: &str) -> Option<String> {
    let chars: Vec<char> = plan_markdown.chars().collect();
    if let Some((capture, _)) = heading_match(&chars, 0) {
        return title_from_capture(capture);
    }
    let mut at = 0usize;
    while at < chars.len() {
        if is_line_terminator(chars[at])
            && let Some((capture, _)) = heading_match(&chars, at + 1)
        {
            return title_from_capture(capture);
        }
        at += 1;
    }
    None
}

/// The plan without its leading heading and an empty or "Summary" section before the body.
pub fn strip_displayed_plan_markdown(plan_markdown: &str) -> String {
    let trimmed = js_trim_end(plan_markdown);
    let lines: Vec<&str> = trimmed
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect();
    let first_chars: Vec<char> = lines[0].chars().collect();
    let mut start = if starts_heading_prefix(&first_chars) {
        1
    } else {
        0
    };
    while start < lines.len() && js_trim(lines[start]).is_empty() {
        start += 1;
    }
    if start < lines.len() {
        let line_chars: Vec<char> = lines[start].chars().collect();
        if let Some((capture, end)) = heading_match(&line_chars, 0)
            && end == line_chars.len()
            && js_trim(&capture).to_lowercase() == "summary"
        {
            start += 1;
            while start < lines.len() && js_trim(lines[start]).is_empty() {
                start += 1;
            }
        }
    }
    if start >= lines.len() {
        String::new()
    } else {
        lines[start..].join("\n")
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn titles_and_strips_plans() {
        let cases: &[(&str, Option<&str>, &str)] = &[
            ("# Plan: ship it\n\nbody", Some("Plan: ship it"), "body"),
            (
                "intro\n   ## Second  \n",
                Some("Second"),
                "intro\n   ## Second",
            ),
            ("    # four spaces\n", None, "    # four spaces"),
            ("#NoSpace", None, "#NoSpace"),
            ("####### seven", None, "####### seven"),
            ("", None, ""),
            ("text\n#  \n# real", Some("# real"), "text\n#  \n# real"),
            ("\n\n## Summary\n\n- a\n- b\n", Some("Summary"), "- a\n- b"),
            ("# Title\n\n## Summary\n\nbody\n", Some("Title"), "body"),
            (
                "# Title\r\n\r\nbody\r\nmore  \n\n",
                Some("Title"),
                "body\nmore",
            ),
            ("## summary of work\nx", Some("summary of work"), "x"),
            ("   \n# T\n", Some("T"), "# T"),
            ("# T\n   \n\t\nrest", Some("T"), "rest"),
            ("\n\n# T", Some("T"), "# T"),
            ("#  \n", None, "#"),
            ("# T\u{2028}x", Some("T"), ""),
            ("x\r# Title", Some("Title"), "x\r# Title"),
            ("## \t Title  ", Some("Title"), ""),
            ("####### x\n# y", Some("y"), "####### x\n# y"),
            (" #\ttab", Some("tab"), ""),
            ("#\n\n\ntitle", Some("title"), "#\n\n\ntitle"),
        ];
        for (input, title, stripped) in cases {
            assert_eq!(
                proposed_plan_title(input),
                title.map(str::to_owned),
                "title input={input:?}"
            );
            assert_eq!(
                strip_displayed_plan_markdown(input),
                *stripped,
                "stripped input={input:?}"
            );
        }
    }
}
