#![allow(dead_code)]
//! Port of `packages/shared/src/threadLinks.ts` and `threadLinksCopy.ts`.
//!
//! `THREAD_LINK_OUTSIDE_CODE` needs backreferences and lookaround, which the `regex` crate does
//! not have, so `match_outside_code` matches its alternatives by hand. None of them can match a
//! shorter text after a longer one failed, except the code span's opening run.

use std::collections::HashSet;

use url::Url;

use crate::connect_auth::DEFAULT_HOSTED_APP_URL;
use crate::js_text::{is_js_space, js_trim};

pub const THREAD_LINK_PROTOCOL: &str = "t3-thread";
const V1_PREFIX: &str = "t3-thread://v1/";
const V2_PREFIX: &str = "t3-thread://v2/";
/// `${DEFAULT_HOSTED_APP_URL}/threads/`
const HOSTED_PREFIX: &str = "https://app.t3.codes/threads/";
const THREAD_HREF_PREFIXES: [&str; 2] = [V1_PREFIX, V2_PREFIX];

/// `ThreadLink`. A v1 link names no environment (`None`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadLink {
    pub environment_id: Option<String>,
    pub thread_id: String,
}

/// `ScopedThreadRef` from `packages/contracts/src/environment.ts`. Not in `ortres-types` yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopedThreadRef {
    pub environment_id: String,
    pub thread_id: String,
}

/// `Schema.decodeUnknownOption(ThreadId)`: trims, then rejects a blank id.
fn decode_thread_id(value: &str) -> Option<String> {
    non_blank_trimmed(value)
}

/// `Schema.decodeUnknownOption(EnvironmentId)`: trims, then rejects a blank id.
fn decode_environment_id(value: &str) -> Option<String> {
    non_blank_trimmed(value)
}

fn non_blank_trimmed(value: &str) -> Option<String> {
    let trimmed = js_trim(value);
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// `hostedSegment`: `encodeURIComponent` that also escapes `. ! ~ * ' ( )`.
fn hosted_segment(id: &str) -> String {
    let mut segment = String::with_capacity(id.len());
    for byte in id.bytes() {
        if byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_' {
            segment.push(char::from(byte));
        } else {
            segment.push_str(&format!("%{byte:02X}"));
        }
    }
    segment
}

/// `hostedThreadLink`. `origin` defaults to `DEFAULT_HOSTED_APP_URL` (`None`).
pub fn hosted_thread_link(
    reference: &ScopedThreadRef,
    origin: Option<&str>,
) -> Result<String, url::ParseError> {
    let path = format!(
        "/threads/{}/{}",
        hosted_segment(&reference.environment_id),
        hosted_segment(&reference.thread_id)
    );
    let base = Url::parse(origin.unwrap_or(DEFAULT_HOSTED_APP_URL))?;
    Ok(base.join(&path)?.to_string())
}

fn is_hosted_segment(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'%' | b'-'))
}

/// `HOSTED_PATH`, `^(seg)/(seg)$`: returns the environment and thread segments.
fn hosted_path(path: &str) -> Option<(&str, &str)> {
    let (environment, thread) = path.split_once('/')?;
    (is_hosted_segment(environment) && is_hosted_segment(thread)).then_some((environment, thread))
}

/// `decodeURIComponent`: `None` where JavaScript throws (malformed escape or invalid UTF-8).
pub fn decode_uri_component(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let high = hex_digit(*bytes.get(index + 1)?)?;
            let low = hex_digit(*bytes.get(index + 2)?)?;
            decoded.push((high << 4) | low);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

fn hex_digit(byte: u8) -> Option<u8> {
    char::from(byte).to_digit(16).map(|digit| digit as u8)
}

fn parse_hosted_thread_link(href: &str) -> Option<ThreadLink> {
    let rest = href.strip_prefix(HOSTED_PREFIX)?;
    let (environment, thread) = hosted_path(rest)?;
    let environment_id = decode_environment_id(&decode_uri_component(environment)?)?;
    let thread_id = decode_thread_id(&decode_uri_component(thread)?)?;
    Some(ThreadLink {
        environment_id: Some(environment_id),
        thread_id,
    })
}

/// `parseThreadLinkHref`. The ids are taken as written, except in a hosted link.
pub fn parse_thread_link_href(href: &str) -> Option<ThreadLink> {
    if href.starts_with(HOSTED_PREFIX) {
        return parse_hosted_thread_link(href);
    }
    if let Some(rest) = href.strip_prefix(V1_PREFIX) {
        return Some(ThreadLink {
            environment_id: None,
            thread_id: decode_thread_id(rest)?,
        });
    }
    let path = href.strip_prefix(V2_PREFIX)?;
    let (environment, thread) = path.split_once('/')?;
    Some(ThreadLink {
        environment_id: Some(decode_environment_id(environment)?),
        thread_id: decode_thread_id(thread)?,
    })
}

/// `percentDecodedThreadLinkId`: the decoded id, or `None` when decoding changes nothing or fails.
fn percent_decoded_thread_link_id(thread_id: &str) -> Option<String> {
    let decoded = decode_uri_component(thread_id)?;
    if decoded == thread_id {
        None
    } else {
        decode_thread_id(&decoded)
    }
}

/// `threadLinkCandidates`: the id as written, then its decoded form when that differs.
pub fn thread_link_candidates(
    link: &ThreadLink,
    message_environment_id: &str,
) -> Vec<ScopedThreadRef> {
    let environment_id = link
        .environment_id
        .clone()
        .unwrap_or_else(|| message_environment_id.to_string());
    let written = ScopedThreadRef {
        environment_id: environment_id.clone(),
        thread_id: link.thread_id.clone(),
    };
    match percent_decoded_thread_link_id(&link.thread_id) {
        None => vec![written],
        Some(thread_id) => vec![
            written,
            ScopedThreadRef {
                environment_id,
                thread_id,
            },
        ],
    }
}

/// `guessThreadLinkRef`: a v1 link resolves to the one ref with its id; an ambiguous id gives `None`.
pub fn guess_thread_link_ref(
    link: &ThreadLink,
    refs: &[ScopedThreadRef],
) -> Option<ScopedThreadRef> {
    if link.environment_id.is_some() {
        return None;
    }
    let decoded = percent_decoded_thread_link_id(&link.thread_id);
    let mut ids = vec![link.thread_id.as_str()];
    if let Some(decoded) = decoded.as_deref() {
        ids.push(decoded);
    }
    for thread_id in ids {
        let mut matched: Option<&ScopedThreadRef> = None;
        for reference in refs {
            if reference.thread_id != thread_id {
                continue;
            }
            if matched.is_some() {
                return None;
            }
            matched = Some(reference);
        }
        if let Some(found) = matched {
            return Some(found.clone());
        }
    }
    None
}

/// `threadLinkHref`
fn thread_link_href(link: &ThreadLink) -> String {
    match &link.environment_id {
        None => format!("{V1_PREFIX}{}", link.thread_id),
        Some(environment_id) => format!("{V2_PREFIX}{environment_id}/{}", link.thread_id),
    }
}

/// `linkLabel`: brackets, backslashes and newlines become spaces; whitespace runs collapse.
fn link_label(label: Option<&str>) -> Option<String> {
    let label = label?;
    let mut spaced = String::with_capacity(label.len());
    for character in label.chars() {
        if matches!(character, '[' | ']' | '\\' | '\r' | '\n') {
            spaced.push(' ');
        } else {
            spaced.push(character);
        }
    }
    let mut collapsed = String::with_capacity(spaced.len());
    let mut in_space = false;
    for character in spaced.chars() {
        if is_js_space(character) {
            if !in_space {
                collapsed.push(' ');
            }
            in_space = true;
        } else {
            collapsed.push(character);
            in_space = false;
        }
    }
    Some(js_trim(&collapsed).to_string())
}

/// `formatThreadLink`: a Markdown link, or an autolink when there is no label.
pub fn format_thread_link(reference: &ThreadLink, label: Option<&str>) -> String {
    let cleaned = link_label(label).filter(|text| !text.is_empty());
    let href = thread_link_href(reference);
    let destination = if href.contains(['(', ')']) {
        format!("<{href}>")
    } else {
        href.clone()
    };
    match cleaned {
        Some(text) => format!("[{text}]({destination})"),
        None => format!("<{href}>"),
    }
}

/// `formatHostedThreadLink`: a labeled Markdown link to the hosted app, or the bare URL.
pub fn format_hosted_thread_link(
    reference: &ScopedThreadRef,
    label: &str,
    origin: Option<&str>,
) -> Result<String, url::ParseError> {
    let href = hosted_thread_link(reference, origin)?;
    match link_label(Some(label)).filter(|text| !text.is_empty()) {
        Some(text) => Ok(format!("[{text}]({href})")),
        None => Ok(href),
    }
}

/// `hasThreadLinks`
pub fn has_thread_links(markdown: &str) -> bool {
    markdown.contains("t3-thread://v") || markdown.contains(HOSTED_PREFIX)
}

/// One match of `THREAD_LINK_OUTSIDE_CODE`; both groups are `None` for text that only claims its
/// range, such as code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OutsideCodeMatch<'a> {
    end: usize,
    /// The `label` group.
    label: Option<&'a str>,
    /// The `angleHref`, `href`, `autolink` or `bare` group.
    href: Option<&'a str>,
}

impl<'a> OutsideCodeMatch<'a> {
    fn claim(end: usize) -> Self {
        Self {
            end,
            label: None,
            href: None,
        }
    }

    fn link(end: usize, label: Option<&'a str>, href: &'a str) -> Self {
        Self {
            end,
            label,
            href: Some(href),
        }
    }
}

/// The length of `text`'s longest prefix whose characters all pass.
fn prefix_len(text: &str, passes: impl Fn(char) -> bool) -> usize {
    text.find(|character| !passes(character))
        .unwrap_or(text.len())
}

fn is_hosted_segment_char(character: char) -> bool {
    character.is_ascii_alphanumeric() || matches!(character, '_' | '%' | '-')
}

/// `HOSTED_LINK` at the start of `text`.
fn hosted_link_len(text: &str) -> Option<usize> {
    let rest = text.strip_prefix(HOSTED_PREFIX)?;
    let environment = prefix_len(rest, is_hosted_segment_char);
    let rest = rest[environment..].strip_prefix('/')?;
    let thread = prefix_len(rest, is_hosted_segment_char);
    (environment > 0 && thread > 0).then_some(HOSTED_PREFIX.len() + environment + 1 + thread)
}

/// `(THREAD_HREF[^\s…]+|HOSTED_LINK)` then `closer`, at the start of `text`: the link's length.
fn closed_href_len(text: &str, closer: char, excluded: [char; 2]) -> Option<usize> {
    let length = match THREAD_HREF_PREFIXES
        .iter()
        .find_map(|prefix| text.strip_prefix(prefix))
    {
        Some(id) => {
            let id_length = prefix_len(id, |character| {
                !is_js_space(character) && !excluded.contains(&character)
            });
            if id_length == 0 {
                return None;
            }
            text.len() - id.len() + id_length
        }
        None => hosted_link_len(text)?,
    };
    text[length..].starts_with(closer).then_some(length)
}

/// `(`+)[^\n]*?\4`: a code span, trying the longest opening run first.
fn code_span_len(text: &str) -> Option<usize> {
    let run = prefix_len(text, |character| character == '`');
    let line = &text[..text.find('\n').unwrap_or(text.len())];
    (1..=run).rev().find_map(|ticks| {
        let close = line[ticks..].find(&line[..ticks])?;
        Some(ticks + close + ticks)
    })
}

/// `[label](destination)` where the destination opens no thread. `text` starts at the destination.
fn other_destination_len(text: &str) -> Option<usize> {
    let angled = text.strip_prefix('<').and_then(|rest| {
        let inner = prefix_len(rest, |character| !matches!(character, '<' | '>' | '\n'));
        rest[inner..].starts_with('>').then_some(inner + 2)
    });
    angled
        .and_then(|length| Some(length + link_end_len(&text[length..])?))
        .or_else(|| {
            let length = plain_destination_len(text);
            Some(length + link_end_len(&text[length..])?)
        })
}

/// `[^\s()]*(?:\([^\s()]*\)[^\s()]*)*`
fn plain_destination_len(text: &str) -> usize {
    let is_plain = |character| !is_js_space(character) && !matches!(character, '(' | ')');
    let mut length = prefix_len(text, is_plain);
    while let Some(rest) = text[length..].strip_prefix('(') {
        let inner = prefix_len(rest, is_plain);
        if !rest[inner..].starts_with(')') {
            break;
        }
        length += inner + 2;
        length += prefix_len(&text[length..], is_plain);
    }
    length
}

/// An optional title, then `)`.
fn link_end_len(text: &str) -> Option<usize> {
    if text.starts_with(')') {
        return Some(1);
    }
    let spaces = prefix_len(text, |character| matches!(character, ' ' | '\t'));
    let quote = text[spaces..]
        .chars()
        .next()
        .filter(|character| spaces > 0 && matches!(character, '"' | '\''))?;
    let title = &text[spaces + 1..];
    let title_length = prefix_len(title, |character| character != quote && character != '\n');
    title[title_length..]
        .strip_prefix(quote)?
        .starts_with(')')
        .then_some(spaces + title_length + 3)
}

/// `THREAD_LINK_OUTSIDE_CODE` anchored at `start`. Earlier alternatives claim text so later ones
/// cannot match inside it: an escaped character opens nothing, code is literal, and a link to
/// anywhere else keeps a thread URL in its label or href.
fn match_outside_code(markdown: &str, start: usize) -> Option<OutsideCodeMatch<'_>> {
    let text = &markdown[start..];
    let first = text.chars().next()?;
    match first {
        '\\' => text[1..]
            .starts_with(|character: char| character.is_ascii_punctuation())
            .then(|| OutsideCodeMatch::claim(start + 2)),
        '`' | '~' => {
            let run = prefix_len(text, |character| character == first);
            if run >= 3 {
                let close = text[run..].find(&text[..run]);
                let length = close.map_or(text.len(), |close| run + close + run);
                return Some(OutsideCodeMatch::claim(start + length));
            }
            (first == '`')
                .then(|| code_span_len(text))?
                .map(|length| OutsideCodeMatch::claim(start + length))
        }
        '[' => {
            let label_length = prefix_len(&text[1..], |character| {
                !matches!(character, '[' | ']' | '\n')
            });
            let label = &text[1..=label_length];
            let destination = text[1 + label_length..].strip_prefix("](")?;
            let angled = destination.strip_prefix('<').and_then(|rest| {
                let length = closed_href_len(rest, '>', ['<', '>'])?;
                rest[length + 1..]
                    .starts_with(')')
                    .then(|| (length + 3, &rest[..length]))
            });
            let thread = angled.or_else(|| {
                let length = closed_href_len(destination, ')', ['>', ')'])?;
                Some((length + 1, &destination[..length]))
            });
            let destination_start = start + label_length + 3;
            if let Some((length, href)) = thread {
                return Some(OutsideCodeMatch::link(
                    destination_start + length,
                    Some(label),
                    href,
                ));
            }
            other_destination_len(destination)
                .map(|length| OutsideCodeMatch::claim(destination_start + length))
        }
        '<' => {
            let length = closed_href_len(&text[1..], '>', ['<', '>'])?;
            Some(OutsideCodeMatch::link(
                start + length + 2,
                None,
                &text[1..=length],
            ))
        }
        'h' => {
            let length = hosted_link_len(text)?;
            // After a URL character the hosted link is part of a longer URL, such as a redirect
            // target.
            let continues_url = markdown[..start].ends_with(|character: char| {
                character.is_ascii_alphanumeric() || "%/?#=&@+-".contains(character)
            });
            let goes_on = text[length..].starts_with(|character: char| {
                character.is_ascii_alphanumeric() || "_%/?#-".contains(character)
            });
            (!continues_url && !goes_on)
                .then(|| OutsideCodeMatch::link(start + length, None, &text[..length]))
        }
        _ => None,
    }
}

/// Every match of `THREAD_LINK_OUTSIDE_CODE` with its start, left to right.
fn outside_code_matches(markdown: &str) -> impl Iterator<Item = (usize, OutsideCodeMatch<'_>)> {
    let mut position = 0;
    std::iter::from_fn(move || {
        loop {
            let start = position + markdown[position..].find(['\\', '`', '~', '[', '<', 'h'])?;
            if let Some(found) = match_outside_code(markdown, start) {
                position = found.end;
                return Some((start, found));
            }
            position = start + 1;
        }
    })
}

/// `threadLinkRefs`: every thread the markdown's links can name, so their titles are keyed reads.
pub fn thread_link_refs(markdown: &str, message_environment_id: &str) -> Vec<ScopedThreadRef> {
    let mut refs: Vec<ScopedThreadRef> = Vec::new();
    let mut seen = HashSet::new();
    for (_, found) in outside_code_matches(markdown) {
        let Some(link) = found.href.and_then(parse_thread_link_href) else {
            continue;
        };
        for reference in thread_link_candidates(&link, message_environment_id) {
            if seen.insert(format!(
                "{}/{}",
                reference.environment_id, reference.thread_id
            )) {
                refs.push(reference);
            }
        }
    }
    refs
}

/// `replaceThreadLinks`: rewrites each link outside code `replace` answers for. The second
/// argument is a Markdown link's own text.
pub fn replace_thread_links(
    markdown: &str,
    mut replace: impl FnMut(&ThreadLink, Option<&str>) -> Option<String>,
) -> String {
    if !has_thread_links(markdown) {
        return markdown.to_string();
    }
    let mut output = String::with_capacity(markdown.len());
    let mut copied = 0;
    for (start, found) in outside_code_matches(markdown) {
        let replacement = found
            .href
            .and_then(parse_thread_link_href)
            .and_then(|link| replace(&link, found.label));
        if let Some(replacement) = replacement {
            output.push_str(&markdown[copied..start]);
            output.push_str(&replacement);
            copied = found.end;
        }
    }
    output.push_str(&markdown[copied..]);
    output
}

/// `unknownThreadLinkLabel`. `resolve` translates the English copy.
pub fn unknown_thread_link_label(
    link: &ThreadLink,
    message_environment_id: &str,
    resolve: impl Fn(&str) -> String,
) -> String {
    match link.environment_id.as_deref() {
        Some(environment_id) if environment_id != message_environment_id => {
            resolve("Thread on another machine")
        }
        _ => resolve("Thread no longer available"),
    }
}

/// `relabelThreadLinks`: writes each link with its thread's current title, a hosted link as a v2
/// link. A link `title` cannot resolve becomes plain text, its written label or a neutral one,
/// except a labeled v1 link, which may open elsewhere.
pub fn relabel_thread_links(
    markdown: &str,
    message_environment_id: &str,
    title: impl Fn(&ScopedThreadRef, Option<&str>) -> Option<String>,
    resolve: impl Fn(&str) -> String,
) -> String {
    let non_empty = |text: &str| (!text.is_empty()).then(|| text.to_string());
    replace_thread_links(markdown, |written, label| {
        for reference in thread_link_candidates(written, message_environment_id) {
            let Some(current) = title(&reference, label) else {
                continue;
            };
            let text = non_empty(js_trim(&current))
                .or_else(|| label.and_then(non_empty))
                .unwrap_or_else(|| reference.thread_id.clone());
            return Some(format_thread_link(
                &ThreadLink {
                    environment_id: written.environment_id.clone(),
                    thread_id: reference.thread_id,
                },
                Some(&text),
            ));
        }
        if label.is_some() && written.environment_id.is_none() {
            return None;
        }
        Some(
            label
                .and_then(|label| non_empty(js_trim(label)))
                .unwrap_or_else(|| {
                    unknown_thread_link_label(written, message_environment_id, &resolve)
                }),
        )
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn reference(environment_id: &str, thread_id: &str) -> ScopedThreadRef {
        ScopedThreadRef {
            environment_id: environment_id.to_string(),
            thread_id: thread_id.to_string(),
        }
    }

    fn link(environment_id: &str, thread_id: &str) -> ThreadLink {
        ThreadLink {
            environment_id: Some(environment_id.to_string()),
            thread_id: thread_id.to_string(),
        }
    }

    fn v1(thread_id: &str) -> ThreadLink {
        ThreadLink {
            environment_id: None,
            thread_id: thread_id.to_string(),
        }
    }

    #[test]
    fn hosted_prefix_is_the_default_hosted_app() {
        assert_eq!(HOSTED_PREFIX, format!("{DEFAULT_HOSTED_APP_URL}/threads/"));
    }

    #[test]
    fn names_a_v1_links_thread_in_the_messages_environment_as_written_and_then_decoded() {
        assert_eq!(
            thread_link_candidates(&v1("provider%3A1"), "local"),
            vec![
                reference("local", "provider%3A1"),
                reference("local", "provider:1")
            ]
        );
    }

    #[test]
    fn opens_the_unique_matching_chat_in_another_environment_for_a_v1_link() {
        let destination = reference("remote", "chat-1");
        assert_eq!(
            guess_thread_link_ref(
                &v1("chat-1"),
                &[reference("local", "other-chat"), destination.clone()]
            ),
            Some(destination)
        );
    }

    #[test]
    fn opens_a_v2_link_only_in_its_own_environment() {
        let there = link("there", "a%3A1");
        assert_eq!(
            thread_link_candidates(&there, "local"),
            vec![reference("there", "a%3A1"), reference("there", "a:1")]
        );
        assert_eq!(
            guess_thread_link_ref(
                &there,
                &[
                    reference("elsewhere", "a%3A1"),
                    reference("elsewhere", "a:1")
                ]
            ),
            None
        );
    }

    #[test]
    fn leaves_ambiguous_or_missing_destinations_unresolved() {
        let literal = reference("remote", "provider%3A1");
        let decoded = reference("remote", "provider:1");
        assert_eq!(
            guess_thread_link_ref(
                &v1("provider%3A1"),
                &[
                    literal.clone(),
                    reference("other-remote", "provider%3A1"),
                    decoded.clone()
                ]
            ),
            None
        );
        assert_eq!(
            guess_thread_link_ref(
                &v1("provider%3A1"),
                &[decoded.clone(), reference("other-remote", "provider:1")]
            ),
            None
        );
        assert_eq!(
            guess_thread_link_ref(&v1("provider%3A1"), &[reference("remote", "other-chat")]),
            None
        );
    }

    #[test]
    fn takes_the_ids_verbatim_percent_escapes_included() {
        assert_eq!(
            parse_thread_link_href("t3-thread://v1/mcp:1234"),
            Some(v1("mcp:1234"))
        );
        assert_eq!(
            parse_thread_link_href("t3-thread://v1/thread:delegated-task:mcp%3A1"),
            Some(v1("thread:delegated-task:mcp%3A1"))
        );
        assert_eq!(
            parse_thread_link_href("t3-thread://v2/env-1/thread:a/b%3A1"),
            Some(link("env-1", "thread:a/b%3A1"))
        );
    }

    #[test]
    fn rejects_other_links_and_an_empty_id() {
        assert_eq!(parse_thread_link_href("https://t3.codes"), None);
        assert_eq!(parse_thread_link_href("t3-thread://v1/"), None);
        assert_eq!(parse_thread_link_href("t3-thread://v1/ "), None);
        assert_eq!(parse_thread_link_href("t3-thread://v2/env-1"), None);
        assert_eq!(parse_thread_link_href("t3-thread://v2/env-1/"), None);
        assert_eq!(parse_thread_link_href("t3-thread://v2//chat-1"), None);
    }

    #[test]
    fn writes_a_titleless_autolink_that_opens_that_exact_thread() {
        let thread = link("env-1", "thread:delegated-task:mcp%3A1");
        let formatted = format_thread_link(&thread, None);
        assert_eq!(
            formatted,
            "<t3-thread://v2/env-1/thread:delegated-task:mcp%3A1>"
        );
        let inner = &formatted[1..formatted.len() - 1];
        assert_eq!(parse_thread_link_href(inner), Some(thread));
    }

    #[test]
    fn formats_a_label_that_would_otherwise_break_the_markdown_link() {
        assert_eq!(
            format_thread_link(&link("e", "t1"), Some("Fix [ci] \\ build")),
            "[Fix ci build](t3-thread://v2/e/t1)"
        );
        assert_eq!(
            format_thread_link(&link("e", "t1"), Some(" ] ")),
            "<t3-thread://v2/e/t1>"
        );
    }

    #[test]
    fn escapes_every_id_character_a_sentence_or_path_could_claim_and_reads_it_back() {
        let thread = reference("env.1", "thread:delegated/mcp%3A1.");
        let hosted = hosted_thread_link(&thread, None).unwrap();
        assert_eq!(
            hosted,
            "https://app.t3.codes/threads/env%2E1/thread%3Adelegated%2Fmcp%253A1%2E"
        );
        assert_eq!(
            parse_thread_link_href(&hosted),
            Some(link(&thread.environment_id, &thread.thread_id))
        );
        assert!(
            hosted_thread_link(&thread, Some("https://preview.t3.codes/"))
                .unwrap()
                .starts_with("https://preview.t3.codes/threads/")
        );
    }

    #[test]
    fn reads_only_a_bare_thread_path_on_the_hosted_app() {
        assert_eq!(
            parse_thread_link_href("https://app.t3.codes/threads/env-1/thread-1"),
            Some(link("env-1", "thread-1"))
        );
        assert_eq!(
            parse_thread_link_href("https://app.t3.codes/threads/env-1/thread-1?prompt=go"),
            None
        );
        assert_eq!(
            parse_thread_link_href("https://app.t3.codes/threads/env-1/thread-1/extra"),
            None
        );
        assert_eq!(
            parse_thread_link_href("https://app.t3.codes/threads/env-1"),
            None
        );
        assert_eq!(
            parse_thread_link_href("https://app.t3.codes/env-1/thread-1"),
            None
        );
        assert_eq!(
            parse_thread_link_href("https://evil.test/threads/env-1/thread-1"),
            None
        );
    }

    #[test]
    fn writes_a_copied_link_a_reader_can_follow_labeled_when_it_has_a_title() {
        assert_eq!(
            format_hosted_thread_link(&reference("e", "t1"), "Fix [ci]", None).unwrap(),
            "[Fix ci](https://app.t3.codes/threads/e/t1)"
        );
        assert_eq!(
            format_hosted_thread_link(&reference("e", "t1"), " ", None).unwrap(),
            "https://app.t3.codes/threads/e/t1"
        );
    }

    fn english(text: &str) -> String {
        text.to_string()
    }

    fn relabel(markdown: &str, titles: &[(&str, &str, &str)]) -> String {
        relabel_thread_links(
            markdown,
            "local",
            |reference, _| {
                titles
                    .iter()
                    .find(|(environment, thread, _)| {
                        *environment == reference.environment_id && *thread == reference.thread_id
                    })
                    .map(|(_, _, title)| (*title).to_string())
            },
            english,
        )
    }

    #[test]
    fn resolves_a_percent_encoded_id_when_the_id_as_written_names_no_thread() {
        assert_eq!(
            relabel(
                "[a](t3-thread://v1/thread%3Aproject%3A1) [b](t3-thread://v1/provider%3A1)",
                &[
                    ("local", "thread:project:1", "Decoded"),
                    ("local", "provider%3A1", "Literal")
                ],
            ),
            "[Decoded](t3-thread://v1/thread:project:1) [Literal](t3-thread://v1/provider%3A1)"
        );
        assert_eq!(
            relabel(
                "[Kept](t3-thread://v1/a%3A1)",
                &[("local", "a%3A1", ""), ("local", "a:1", "Other")],
            ),
            "[Kept](t3-thread://v1/a%3A1)"
        );
    }

    const HERE_AND_THERE: [(&str, &str, &str); 2] =
        [("local", "t1", "Here"), ("there", "t1", "There")];

    #[test]
    fn titles_a_v2_link_from_its_own_environment_and_writes_it_with_that_title() {
        assert_eq!(
            relabel(
                "<t3-thread://v2/there/t1> and [old](t3-thread://v2/local/t1)",
                &HERE_AND_THERE,
            ),
            "[There](t3-thread://v2/there/t1) and [Here](t3-thread://v2/local/t1)"
        );
    }

    #[test]
    fn reads_an_angle_bracketed_destination_as_the_labeled_link() {
        assert_eq!(
            relabel(
                "[old](<t3-thread://v2/there/t1>) and [older](<t3-thread://v2/local/t1>)",
                &HERE_AND_THERE,
            ),
            "[There](t3-thread://v2/there/t1) and [Here](t3-thread://v2/local/t1)"
        );
        assert_eq!(
            relabel("[Kept label](<t3-thread://v2/local/t1>)", &[]),
            "Kept label"
        );
        assert_eq!(
            thread_link_refs("[a](<t3-thread://v2/there/t2>)", "local"),
            vec![reference("there", "t2")]
        );
        for thread_id in ["mcp:launch:qa(1)", "mcp:launch:qa)"] {
            let markdown = format_thread_link(&link("there", thread_id), Some("Original"));
            assert_eq!(
                markdown,
                format!("[Original](<t3-thread://v2/there/{thread_id}>)")
            );
            assert_eq!(
                thread_link_refs(&markdown, "local"),
                vec![reference("there", thread_id)]
            );
            assert_eq!(
                relabel(&markdown, &[("there", thread_id, "Renamed")]),
                format!("[Renamed](<t3-thread://v2/there/{thread_id}>)")
            );
            assert_eq!(relabel(&markdown, &[]), "Original");
        }
    }

    #[test]
    fn turns_a_v2_link_it_cannot_resolve_into_plain_text() {
        assert_eq!(
            relabel(
                "<t3-thread://v2/there/t1>, <t3-thread://v2/local/t1>, [Old title](t3-thread://v2/there/t1)",
                &[],
            ),
            "Thread on another machine, Thread no longer available, Old title"
        );
        assert_eq!(
            relabel("[Old](t3-thread://v1/t1)", &[]),
            "[Old](t3-thread://v1/t1)"
        );
        let japanese = |text: &str| {
            if text == "Thread no longer available" {
                "スレッドは利用できなくなりました".to_string()
            } else {
                text.to_string()
            }
        };
        assert_eq!(
            relabel_thread_links("See <t3-thread://v1/gone>", "local", |_, _| None, japanese),
            "See スレッドは利用できなくなりました"
        );
    }

    #[test]
    fn leaves_links_inside_code_spans_and_fences_as_written() {
        let markdown = [
            "Live [old](t3-thread://v1/t1), literal `[old](t3-thread://v1/t1)`.",
            "```md",
            "<t3-thread://v2/local/t1>",
            "```",
            "After <t3-thread://v2/local/t1>",
        ]
        .join("\n");
        assert_eq!(
            relabel(&markdown, &[("local", "t1", "New")]),
            [
                "Live [New](t3-thread://v1/t1), literal `[old](t3-thread://v1/t1)`.",
                "```md",
                "<t3-thread://v2/local/t1>",
                "```",
                "After [New](t3-thread://v2/local/t1)",
            ]
            .join("\n")
        );
    }

    #[test]
    fn lists_the_threads_a_messages_links_can_name_outside_code() {
        assert_eq!(
            thread_link_refs(
                "<t3-thread://v2/there/t1> [a](t3-thread://v1/t%3A2) `<t3-thread://v2/code/t3>`",
                "local"
            ),
            vec![
                reference("there", "t1"),
                reference("local", "t%3A2"),
                reference("local", "t:2")
            ]
        );
    }

    // TS runs this one with Hermes' `matchAll`, which omits named groups; only its result applies.
    #[test]
    fn lists_an_autolink_then_a_labeled_link() {
        assert_eq!(
            thread_link_refs(
                "<t3-thread://v2/local/t1> [a](t3-thread://v2/there/t2)",
                "local"
            ),
            vec![reference("local", "t1"), reference("there", "t2")]
        );
    }

    #[test]
    fn titles_hosted_links_in_every_markdown_form_and_writes_them_as_v2_links() {
        assert_eq!(
            relabel(
                &[
                    "See https://app.t3.codes/threads/there/t1.",
                    "[old](https://app.t3.codes/threads/there/t1)",
                    "<https://app.t3.codes/threads/there/t1>",
                    "`https://app.t3.codes/threads/there/t1`",
                    "https://app.t3.codes/threads/there/t1?prompt=go",
                ]
                .join("\n"),
                &[("there", "t1", "There")],
            ),
            [
                "See [There](t3-thread://v2/there/t1).",
                "[There](t3-thread://v2/there/t1)",
                "[There](t3-thread://v2/there/t1)",
                "`https://app.t3.codes/threads/there/t1`",
                "https://app.t3.codes/threads/there/t1?prompt=go",
            ]
            .join("\n")
        );
        assert_eq!(
            relabel("https://app.t3.codes/threads/there/t1", &[]),
            "Thread on another machine"
        );
        assert_eq!(
            thread_link_refs("Open https://app.t3.codes/threads/there/t%3A1", "local"),
            vec![reference("there", "t:1")]
        );
    }

    #[test]
    fn leaves_a_hosted_link_that_is_part_of_another_link_as_written() {
        let hosted = "https://app.t3.codes/threads/there/t1";
        let relabeled = "[There](t3-thread://v2/there/t1)";
        let cases = [
            (format!("https://example.com/?next={hosted}"), None),
            (
                format!("[Example](https://example.com/?next={hosted})"),
                None,
            ),
            (format!("[ {hosted} ](https://example.com)"), None),
            (
                format!("[{hosted}](<https://example.com/a b> \"Title\")"),
                None,
            ),
            (
                format!("[a](https://example.com/x_(y)) {hosted}"),
                Some(format!("[a](https://example.com/x_(y)) {relabeled}")),
            ),
            (
                format!("({hosted}) **{hosted}**"),
                Some(format!("({relabeled}) **{relabeled}**")),
            ),
            (
                format!("[[[ [old]({hosted})"),
                Some(format!("[[[ {relabeled}")),
            ),
            (
                format!("\\\\[old]({hosted})"),
                Some(format!("\\\\{relabeled}")),
            ),
            (
                format!("\\\\\\\\[old]({hosted})"),
                Some(format!("\\\\\\\\{relabeled}")),
            ),
            (
                format!("\\[old]({hosted})"),
                Some(format!("\\[old]({relabeled})")),
            ),
            (
                format!("\\[ {hosted} ](https://example.com)"),
                Some(format!("\\[ {relabeled} ](https://example.com)")),
            ),
            (
                "\\[old](t3-thread://v2/there/t1) \\<t3-thread://v2/there/t1>".to_string(),
                None,
            ),
        ];
        for (markdown, expected) in cases {
            assert_eq!(
                relabel(&markdown, &[("there", "t1", "There")]),
                expected.clone().unwrap_or_else(|| markdown.clone())
            );
            assert_eq!(
                thread_link_refs(&markdown, "local"),
                if expected.is_none() {
                    vec![]
                } else {
                    vec![reference("there", "t1")]
                },
                "{markdown}"
            );
        }
    }

    // Branches of the TS pattern that its own test file does not reach.
    #[test]
    fn code_runs_and_unclosed_code_match_as_the_pattern_does() {
        let link = "<t3-thread://v2/there/t1>";
        let found = |markdown: String| !thread_link_refs(&markdown, "local").is_empty();
        assert!(!found(format!("~~~\n{link}")));
        assert!(!found(format!("``{link}``")));
        // Without a closing pair the two backticks are an empty span of their own.
        assert!(found(format!("``{link}")));
        assert!(found(format!("`{link}\n`")));
        assert!(found(format!("~{link}~")));
        assert!(!found(format!("[a](x '{link}')")));
        assert!(found(format!("[a](x '{link}'")));
    }
}
