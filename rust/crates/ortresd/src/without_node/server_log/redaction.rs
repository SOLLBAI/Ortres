//! What must not reach the server log: credentials, sign-in links, the environment, prompts, bodies
//! and what programs printed. The calls themselves should not name such things. This is for the ones
//! that do by mistake, and for errors that quote what they failed on.

use std::borrow::Cow;
use std::sync::LazyLock;

use ortres_provider::provider_failure_text::redact_provider_failure_text;
use regex::{Captures, Regex};
use serde_json::{Value, json};

const MAX_CHARACTERS: usize = 1000;
/// A longer quoted text is content and not a name or a path.
const MAX_QUOTED: usize = 200;
const REDACTED: &str = "[REDACTED]";

/// Parts of a name, as [`plain_name`] writes it.
const CREDENTIALS: [&str; 9] = [
    "token",
    "secret",
    "password",
    "credential",
    "authorization",
    "cookie",
    "apikey",
    "privatekey",
    "pairingurl",
];

/// Whole names, as [`plain_name`] writes them.
const CONTENT: [&str; 24] = [
    "answer",
    "args",
    "arguments",
    "body",
    "bodytext",
    "content",
    "data",
    "env",
    "environment",
    "environmentvariables",
    "headers",
    "html",
    "input",
    "output",
    "params",
    "payload",
    "prompt",
    "rawbody",
    "request",
    "response",
    "result",
    "stderr",
    "stdout",
    "text",
];

/// What [`redact_provider_failure_text`] does not know.
static PATTERNS: [(&str, &str); 8] = [
    (
        r"(?s)-----BEGIN [A-Z ]*PRIVATE KEY-----.*?(?:-----END [A-Z ]*PRIVATE KEY-----|$)",
        REDACTED,
    ),
    // `"name": "value"`, also as Rust's `Debug` writes it and inside another quoted text.
    (
        r#"(?i)([\w-]*(?:token|api[_-]?key|authorization|credential|password|secret|cookie|private[_-]?key)s?\\*["']?\s*[:=]\s*(?:Some\(|Redacted\(|String\()*)(?:\\+"[^"]*"|"(?:[^"\\]|\\.)*")"#,
        "${1}\"[REDACTED]\"",
    ),
    (
        r#"(?i)((?:set-)?cookie\s*[:=]\s*)[^\s"][^\r\n"]*"#,
        "${1}[REDACTED]",
    ),
    // ASCII, as these tokens are: each repeat of a Unicode `\w` keeps tens of kilobytes in memory.
    (
        r"\b(?-u:gh[a-z]_\w{16,}|github_pat_\w{16,}|glpat-[\w-]{16,}|xox[a-z]-[\w-]{10,}|npm_\w{20,}|lin_[a-z]+_\w{16,}|tskey-[\w-]{10,}|AKIA[0-9A-Z]{16}|AIza[\w-]{30,}|eyJ[\w-]{8,}\.[\w-]{8,}(?:\.[\w-]*)?)",
        REDACTED,
    ),
    // An argument of a command.
    (
        r"(?i)(--?[\w-]*(?:token|key|credential|password|secret)\s+)[^\s-]\S*",
        "${1}[REDACTED]",
    ),
    (r#"://[^\s/@"'<>]+@"#, "://[REDACTED]@"),
    // The end of a link, where a sign-in link has its secret.
    (r#"(://[^\s"'<>?#\\]+)[?#][^\s"'<>\\]*"#, "${1}"),
    // serde's errors quote the value that did not fit.
    (
        r#"(?s)((?:invalid (?:type|value): (?:string|character)|unknown (?:variant|field)) )(?:"(?:[^"\\]|\\.)*"|`[^`]*`)"#,
        "${1}[REDACTED]",
    ),
];

static RULES: LazyLock<Vec<(Regex, &str)>> = LazyLock::new(|| {
    let rules = PATTERNS.iter();
    rules
        .filter_map(|(pattern, with)| Some((Regex::new(pattern).ok()?, *with)))
        .collect()
});

static QUOTED: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r#"(?s)"(?:[^"\\]|\\.)*"|`[^`]*`"#).ok());

/// `apiKey`, `api_key` and `api-key` as `apikey`.
fn plain_name(name: &str) -> String {
    let letters = name.chars().filter(char::is_ascii_alphanumeric);
    letters.map(|letter| letter.to_ascii_lowercase()).collect()
}

/// What to write in place of the value of a field with this name.
fn withheld(name: &str, length: usize) -> Option<Value> {
    let name = plain_name(name);
    if CREDENTIALS.iter().any(|part| name.contains(part)) {
        return Some(json!(REDACTED));
    }
    let content = CONTENT.contains(&name.as_str());
    content.then(|| json!(format!("[{length} bytes left out]")))
}

/// The value of a field of an event as the log has it.
pub fn field(name: &str, value: &str) -> Value {
    if let Some(withheld) = withheld(name, value.len()) {
        return withheld;
    }
    // Several calls hand the details of an adapter over as one JSON text.
    if value.starts_with(['{', '['])
        && let Ok(details) = serde_json::from_str(value)
    {
        return json!(cut(&inside(details).to_string()));
    }
    json!(text(value))
}

fn inside(value: Value) -> Value {
    match value {
        Value::String(value) => json!(text(&value)),
        Value::Array(values) => values.into_iter().map(inside).collect(),
        Value::Object(fields) => {
            let fields = fields.into_iter().map(|(name, value)| {
                let length = match &value {
                    Value::Null | Value::Bool(_) | Value::Number(_) => None,
                    Value::String(text) => Some(text.len()),
                    value => Some(value.to_string().len()),
                };
                let value = length
                    .and_then(|length| withheld(&name, length))
                    .unwrap_or_else(|| inside(value));
                (text(&name), value)
            });
            Value::Object(fields.collect())
        }
        value => value,
    }
}

pub fn text(value: &str) -> String {
    let mut value = Cow::Borrowed(value);
    for (rule, with) in RULES.iter() {
        value = Cow::Owned(rule.replace_all(&value, *with).into_owned());
    }
    let value = redact_provider_failure_text(&value);
    let value = match QUOTED.as_ref() {
        Some(quoted) => quoted.replace_all(&value, |found: &Captures<'_>| {
            let length = found[0].chars().count();
            if length > MAX_QUOTED {
                format!("\"[{length} characters left out]\"")
            } else {
                found[0].to_owned()
            }
        }),
        None => Cow::Borrowed(value.as_str()),
    };
    cut(&value.chars().map(visible).collect::<String>())
}

/// Characters that make a viewer show another line, another order or nothing.
fn visible(character: char) -> char {
    match character {
        '\n' | '\t' => character,
        '\u{200b}'..='\u{200f}'
        | '\u{2028}'..='\u{202e}'
        | '\u{2060}'..='\u{2069}'
        | '\u{feff}' => '\u{fffd}',
        character if character.is_control() => '\u{fffd}',
        character => character,
    }
}

fn cut(value: &str) -> String {
    match value.char_indices().nth(MAX_CHARACTERS) {
        Some((end, _)) => format!("{}…", &value[..end]),
        None => value.to_owned(),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn every_pattern_is_read() {
        assert_eq!(RULES.len(), PATTERNS.len());
        assert!(QUOTED.is_some());
    }

    #[test]
    fn every_pattern_is_small() {
        for (pattern, _) in &PATTERNS {
            let small = regex::RegexBuilder::new(pattern)
                .size_limit(1 << 20)
                .build();
            assert!(small.is_ok(), "{pattern}");
        }
    }

    #[test]
    fn takes_secrets_out_of_texts() {
        let debugged = format!("{:?}", r#"{"access_token":"sesame","n":1}"#);
        for leaking in [
            "https://host.example/pair#token=sesame",
            "https://host.example/pair?code=sesame then more",
            "wss://host.example/ws?ticket=sesame",
            "ssh://user:sesame@host.example/repo.git",
            "Authorization: Bearer sesame",
            "authorization: Basic sesame",
            "Cookie: a=sesame; b=sesame",
            "Set-Cookie: t3_session=sesame; Path=/",
            "OPENAI_API_KEY=sesame",
            "tool login --api-key sesame --yes",
            r#"{"password":"it's sesame","x":1}"#,
            r#"{"clientSecret": "a \"sesame\" b"}"#,
            r#"Login { token: Some("a sesame"), id: 1 }"#,
            debugged.as_str(),
            "ghp_sesame1234567890sesame",
            "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJzesame.sesame",
            "-----BEGIN PRIVATE KEY-----\nsesame\n-----END PRIVATE KEY-----",
            "-----BEGIN EC PRIVATE KEY-----\nsesame",
            r#"invalid type: string "sesame", expected u64 at line 1"#,
            "unknown variant `sesame`, expected one of `a`, `b`",
        ] {
            let written = text(leaking);
            assert!(!written.contains("sesame"), "{leaking}: {written}");
        }
    }

    #[test]
    fn keeps_what_a_fault_is_found_with() {
        for kept in [
            "No such file or directory (os error 2)",
            "could not open \"C:/work/repo/.git/index.lock\"",
            "http://127.0.0.1:3773/api",
            "thread:1f2e is not known",
            "max_tokens=4096",
        ] {
            assert_eq!(text(kept), kept);
        }
    }

    #[test]
    fn withholds_content_by_its_name() {
        assert_eq!(
            field("prompt", "write a poem"),
            json!("[12 bytes left out]")
        );
        assert_eq!(field("stderr", "abc"), json!("[3 bytes left out]"));
        assert_eq!(field("api_key", "abc"), json!(REDACTED));
        assert_eq!(field("error_tag", "NotFound"), json!("NotFound"));
        let details = json!({
            "threadId": "t1",
            "cause": { "headers": { "x": "sesame" }, "status": 500 },
            "items": [{ "refreshToken": "sesame" }],
            "tokens": 12,
        });
        let written = field("annotations", &details.to_string());
        let written: Value = serde_json::from_str(written.as_str().unwrap()).unwrap();
        assert_eq!(
            written,
            json!({
                "threadId": "t1",
                "cause": { "headers": "[14 bytes left out]", "status": 500 },
                "items": [{ "refreshToken": REDACTED }],
                "tokens": 12,
            })
        );
    }

    #[test]
    fn leaves_long_quoted_texts_out() {
        let written = text(&format!("failed on {:?} here", "word ".repeat(100)));
        assert_eq!(written, "failed on \"[502 characters left out]\" here");
    }

    #[test]
    fn cuts_long_values() {
        let written = text(&"é ".repeat(2000));
        assert_eq!(written.chars().count(), MAX_CHARACTERS + 1);
    }

    #[test]
    fn shows_characters_that_hide_or_reorder_text() {
        let written = text("a\u{202e}b\u{2028}c\u{85}d\u{1b}[31me");
        assert!(!written.contains(['\u{202e}', '\u{2028}', '\u{85}', '\u{1b}']));
    }
}
