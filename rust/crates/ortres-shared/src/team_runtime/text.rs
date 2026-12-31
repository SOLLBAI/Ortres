//! Text helpers that count and cut the way the web does.

use crate::js_text::{is_js_space, js_trim, js_trim_end, js_trim_start};

pub fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// The first `units` UTF-16 units of a text, never half a character.
pub fn head(text: &str, units: usize) -> &str {
    let mut left = units;
    for (at, letter) in text.char_indices() {
        let size = letter.len_utf16();
        if size > left {
            return &text[..at];
        }
        left -= size;
    }
    text
}

/// A text longer than `limit`, cut to end in `…` within it.
pub fn clipped(text: &str, limit: usize) -> String {
    if utf16_len(text) > limit {
        format!("{}…", js_trim_end(head(text, limit - 1)))
    } else {
        text.to_owned()
    }
}

/// `taskHeadline`: a task's first line, cut to fit one roster line.
pub fn task_headline(title: &str) -> String {
    let first = js_trim(title).split('\n').next().unwrap_or_default();
    clipped(js_trim(first), 100)
}

/// A member's name as written in a call: without its `@`, for comparing.
pub fn plain_name(name: &str) -> String {
    let name = js_trim(name);
    js_trim(name.strip_prefix('@').unwrap_or(name)).to_lowercase()
}

pub fn same_key(left: &str, right: &str) -> bool {
    js_trim(left).to_lowercase() == js_trim(right).to_lowercase()
}

/// The non-empty parts, `between` them.
pub fn join_parts<I, S>(parts: I, between: &str) -> String
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut out = String::new();
    for part in parts {
        let part = part.as_ref();
        if part.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push_str(between);
        }
        out.push_str(part);
    }
    out
}

pub fn at_names<S: AsRef<str>>(names: impl IntoIterator<Item = S>) -> String {
    let names: Vec<String> = names
        .into_iter()
        .map(|name| format!("@{}", name.as_ref()))
        .collect();
    names.join(", ")
}

/// A text with every run of three or more line breaks cut to two, trimmed.
pub fn few_blank_lines(text: &str) -> String {
    let mut out = text.to_owned();
    while out.contains("\n\n\n") {
        out = out.replace("\n\n\n", "\n\n");
    }
    js_trim(&out).to_owned()
}

/// A ``` block of a text: where it stands, its language and its body.
pub struct Fence<'a> {
    pub start: usize,
    pub end: usize,
    pub lang: &'a str,
    pub body: &'a str,
}

/// The blocks `/```([^\n`]*)\n([\s\S]*?)```/g` finds.
pub fn fences(text: &str) -> Vec<Fence<'_>> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(found) = text[from..].find("```") {
        let start = from + found;
        let after = start + 3;
        let lang_end = text[after..].find(['\n', '`']).map(|at| after + at);
        let block = lang_end
            .filter(|end| text[*end..].starts_with('\n'))
            .and_then(|end| Some((end, end + 1 + text[end + 1..].find("```")?)));
        match block {
            Some((lang_end, close)) => {
                out.push(Fence {
                    start,
                    end: close + 3,
                    lang: &text[after..lang_end],
                    body: &text[lang_end + 1..close],
                });
                from = close + 3;
            }
            None => from = start + 1,
        }
    }
    out
}

/// `/^\s*(?:[-*]\s*)?@name: rest/`: the parts of an `@name: what to do` line of a tasks block.
pub fn at_line(line: &str) -> Option<(&str, &str)> {
    let line = js_trim_start(line);
    let line = line
        .strip_prefix(['-', '*'])
        .map_or(line, |rest| rest.trim_start_matches(is_js_space));
    let (name, rest) = line.strip_prefix('@')?.split_once(':')?;
    let name = js_trim(name);
    (!name.is_empty()).then(|| (name, js_trim(rest)))
}
