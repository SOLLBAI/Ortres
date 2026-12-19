#![allow(dead_code)]

//! Port of `packages/provider-opencode/src/server/providerErrorMessage.ts`.

use ortres_shared::js_text::{is_js_space, js_trim};

fn find_ascii_case_insensitive(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window.eq_ignore_ascii_case(needle))
}

fn collapse_whitespace(text: &str) -> String {
    let mut output = String::new();
    let mut in_whitespace = false;
    for character in text.chars() {
        if is_js_space(character) {
            if !in_whitespace {
                output.push(' ');
                in_whitespace = true;
            }
        } else {
            output.push(character);
            in_whitespace = false;
        }
    }
    output
}

fn title_from_body(body: &str) -> Option<String> {
    let bytes = body.as_bytes();
    let open = b"<title";
    let close = b"</title>";
    let mut search_from = 0usize;
    while search_from + open.len() <= bytes.len() {
        let relative = find_ascii_case_insensitive(bytes.get(search_from..)?, open)?;
        let start = search_from + relative;
        let after_name = start + open.len();
        let tag_end = bytes
            .get(after_name..)?
            .iter()
            .position(|byte| *byte == b'>')?;
        let content_start = after_name + tag_end + 1;
        let content_length = bytes
            .get(content_start..)?
            .iter()
            .position(|byte| *byte == b'<')?;
        let content_end = content_start + content_length;
        let is_close = bytes
            .get(content_end..)
            .and_then(|rest| rest.get(..close.len()))
            .is_some_and(|slice| slice.eq_ignore_ascii_case(close));
        if is_close {
            let raw = body.get(content_start..content_end)?;
            return Some(js_trim(&collapse_whitespace(raw)).to_owned());
        }
        search_from = after_name;
    }
    None
}

/// OpenCode stores `<none>` when it cannot read the provider body.
pub fn readable_provider_error_message(
    message: Option<&str>,
    status: Option<f64>,
    body: Option<&str>,
) -> Option<String> {
    let text = message.map(js_trim).unwrap_or("");
    if !text.is_empty() && text.to_lowercase() != "<none>" {
        return Some(text.to_owned());
    }
    if let Some(title) = body
        .and_then(title_from_body)
        .filter(|title| !title.is_empty())
    {
        return Some(match status {
            Some(status) => format!("{title} (HTTP {status})."),
            None => title,
        });
    }
    if let Some(status) = status {
        return Some(format!(
            "The model provider failed the request (HTTP {status})."
        ));
    }
    if !text.is_empty() {
        Some(
            "The model provider failed the request and did not include an error message."
                .to_owned(),
        )
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn returns_a_readable_message_trimmed() {
        assert_eq!(
            readable_provider_error_message(Some("  upstream failed  "), Some(500.0), None),
            Some("upstream failed".to_owned())
        );
    }

    #[test]
    fn reads_a_title_from_the_body_when_the_message_is_missing() {
        assert_eq!(
            readable_provider_error_message(
                None,
                Some(502.0),
                Some("<html><head><title>  Bad\n Gateway  </title></head></html>"),
            ),
            Some("Bad Gateway (HTTP 502).".to_owned())
        );
        assert_eq!(
            readable_provider_error_message(
                Some("<none>"),
                None,
                Some("<TITLE data-x=\"1\">Service &amp; unavailable</TITLE>"),
            ),
            Some("Service &amp; unavailable".to_owned())
        );
    }

    #[test]
    fn falls_back_to_status_and_generic_messages() {
        assert_eq!(
            readable_provider_error_message(None, Some(503.0), Some("<html>no title</html>")),
            Some("The model provider failed the request (HTTP 503).".to_owned())
        );
        assert_eq!(
            readable_provider_error_message(Some(" <NONE> "), None, Some("<title>  </title>")),
            Some(
                "The model provider failed the request and did not include an error message."
                    .to_owned()
            )
        );
        assert_eq!(
            readable_provider_error_message(Some(" "), None, Some("no title")),
            None
        );
    }
}
