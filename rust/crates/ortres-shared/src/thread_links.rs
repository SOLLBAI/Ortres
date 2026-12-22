#![allow(dead_code)]
//! Port of `packages/shared/src/threadLinks.ts`.
//!
//! `THREAD_LINK_OUTSIDE_CODE` (a regex with backreferences and lookaround) is not ported yet:
//! the `regex` crate cannot express it. Its only users, `threadLinkRefs` and
//! `replaceThreadLinks`, are outside this port.

use url::Url;

use crate::connect_auth::DEFAULT_HOSTED_APP_URL;
use crate::js_text::{is_js_space, js_trim};

pub const THREAD_LINK_PROTOCOL: &str = "t3-thread";
const V1_PREFIX: &str = "t3-thread://v1/";
const V2_PREFIX: &str = "t3-thread://v2/";
/// `${DEFAULT_HOSTED_APP_URL}/threads/`
const HOSTED_PREFIX: &str = "https://app.t3.codes/threads/";
const HOSTED_SEGMENT: &str = "[A-Za-z0-9_%-]+";
const HOSTED_LINK: &str = r"https://app\.t3\.codes/threads/[A-Za-z0-9_%-]+/[A-Za-z0-9_%-]+";
const THREAD_HREF: &str = r"t3-thread:\/\/v[12]\/";
const LABEL: &str = r"[^\[\]\n]*";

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
fn decode_uri_component(text: &str) -> Option<String> {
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
}
