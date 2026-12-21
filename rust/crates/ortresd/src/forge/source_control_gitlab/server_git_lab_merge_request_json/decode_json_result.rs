#![allow(dead_code)]

//! Port of `packages/source-control-gitlab/src/server/gitLabMergeRequestJson.ts` lines 24–28.
//!
//! The slice closes the `@ortres/contracts` type import, imports
//! `TrimmedNonEmptyString` from `@ortres/contracts`, `quoteGitPatchPath` from
//! `@ortres/shared/gitPatchPath`, `decodeJsonResult` from
//! `@ortres/shared/schemaJson`, and the `ProviderChangeRequestWatchFingerprint`
//! type from `@ortres/source-control-core/server/PullRequestProvider`. The
//! primitives are ported here with the same behaviour: JS-whitespace trimming
//! with a non-blank check, git C-style path quoting, and lenient JSON decoding
//! (comments and trailing commas tolerated).

use serde::{Deserialize, Serialize};

fn is_js_space(character: char) -> bool {
    matches!(
        character,
        '\u{9}'..='\u{d}'
            | '\u{20}'
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

pub fn js_trim(value: &str) -> &str {
    value.trim_matches(is_js_space)
}

/// `TrimmedNonEmptyString`: a trimmed string that stays non-blank after trimming.
pub fn trimmed_non_empty_string(value: &str) -> Option<String> {
    let trimmed = js_trim(value);
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// `quoteGitPatchPath`: C-style quoting when the path needs it, Git's own form.
pub fn quote_git_patch_path(path: &str) -> String {
    let mut body = String::with_capacity(path.len());
    let mut quoting = false;
    for character in path.chars() {
        let escape = match character {
            '"' => Some("\\\""),
            '\\' => Some("\\\\"),
            '\u{7}' => Some("\\a"),
            '\u{8}' => Some("\\b"),
            '\t' => Some("\\t"),
            '\n' => Some("\\n"),
            '\u{b}' => Some("\\v"),
            '\u{c}' => Some("\\f"),
            '\r' => Some("\\r"),
            _ => None,
        };
        if let Some(escape) = escape {
            body.push_str(escape);
            quoting = true;
            continue;
        }
        let code = character as u32;
        if code < 0x20 || code == 0x7f {
            body.push_str(&format!("\\{:03o}", code));
            quoting = true;
            continue;
        }
        body.push(character);
    }
    if quoting {
        format!("\"{body}\"")
    } else {
        path.to_string()
    }
}

/// `decodeJsonResult(schema)`: lenient JSON decode (comments/trailing commas
/// stripped outside strings), returning the parsed value or an error message.
pub fn decode_json_result<T: serde::de::DeserializeOwned>(input: &str) -> Result<T, String> {
    let stripped = strip_lenient_json(input);
    serde_json::from_str(&stripped).map_err(|error| error.to_string())
}

fn strip_lenient_json(input: &str) -> String {
    // Match comments together so URLs stay inside blocks; whitespace keeps adjacent tokens apart.
    let mut out = String::with_capacity(input.len());
    let chars: Vec<char> = input.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        let character = chars[index];
        if character == '"' {
            // Copy the string literal verbatim.
            out.push(character);
            index += 1;
            while index < chars.len() {
                let inner = chars[index];
                out.push(inner);
                index += 1;
                if inner == '\\' && index < chars.len() {
                    out.push(chars[index]);
                    index += 1;
                } else if inner == '"' {
                    break;
                }
            }
            continue;
        }
        if character == '/' && chars.get(index + 1) == Some(&'/') {
            while index < chars.len() && chars[index] != '\n' && chars[index] != '\r' {
                index += 1;
            }
            out.push(' ');
            continue;
        }
        if character == '/' && chars.get(index + 1) == Some(&'*') {
            index += 2;
            while index + 1 < chars.len() && !(chars[index] == '*' && chars[index + 1] == '/') {
                index += 1;
            }
            index = (index + 2).min(chars.len());
            out.push(' ');
            continue;
        }
        if character == ',' {
            let mut ahead = index + 1;
            while ahead < chars.len()
                && (chars[ahead] == ' '
                    || chars[ahead] == '\t'
                    || chars[ahead] == '\n'
                    || chars[ahead] == '\r')
            {
                ahead += 1;
            }
            if ahead < chars.len() && (chars[ahead] == '}' || chars[ahead] == ']') {
                index += 1;
                continue;
            }
        }
        out.push(character);
        index += 1;
    }
    out
}

/// `ProviderChangeRequestWatchFingerprint` (PullRequestProvider.ts lines 76–81).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderChangeRequestWatchFingerprint {
    pub status: String,
    pub remarks: String,
    /// True when `status` changes with every check and mergeability change, so pending work needs no detail read.
    #[serde(
        rename = "coversDetail",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub covers_detail: Option<bool>,
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::Value;

    // TS schemaJson/gitPatchPath cases (slice primitives)
    #[test]
    fn trimmed_non_empty_string_trims_and_rejects_blank() {
        assert_eq!(
            trimmed_non_empty_string("  hello  ").as_deref(),
            Some("hello")
        );
        assert_eq!(
            trimmed_non_empty_string("\u{a0}hi\u{a0}").as_deref(),
            Some("hi")
        );
        assert_eq!(trimmed_non_empty_string(""), None);
        assert_eq!(trimmed_non_empty_string("   "), None);
        assert_eq!(trimmed_non_empty_string("\u{feff}"), None);
    }

    #[test]
    fn git_patch_paths_quote_only_when_needed() {
        assert_eq!(quote_git_patch_path("src/lib.rs"), "src/lib.rs");
        assert_eq!(quote_git_patch_path("with space.rs"), "with space.rs");
        assert_eq!(quote_git_patch_path("with\ttab.rs"), "\"with\\ttab.rs\"");
        assert_eq!(
            quote_git_patch_path("with\"quote.rs"),
            "\"with\\\"quote.rs\""
        );
        assert_eq!(
            quote_git_patch_path("back\\slash.rs"),
            "\"back\\\\slash.rs\""
        );
        assert_eq!(quote_git_patch_path("new\nline.rs"), "\"new\\nline.rs\"");
        assert_eq!(quote_git_patch_path("bell\u{7}.rs"), "\"bell\\a.rs\"");
        assert_eq!(quote_git_patch_path("ctrl\u{1}.rs"), "\"ctrl\\001.rs\"");
        assert_eq!(quote_git_patch_path("del\u{7f}.rs"), "\"del\\177.rs\"");
        // A leading U+FEFF is part of the filename, not an encoding marker.
        assert_eq!(quote_git_patch_path("\u{feff}file.rs"), "\u{feff}file.rs");
    }

    #[test]
    fn lenient_json_tolerates_comments_and_trailing_commas() {
        let value: Value = decode_json_result(
            "{\n  // comment with : colon\n  \"a\": 1, /* block */ \"b\": \"https://example.test/x\",}",
        )
        .expect("decodes");
        assert_eq!(value["a"], serde_json::json!(1));
        assert_eq!(value["b"], serde_json::json!("https://example.test/x"));

        let list: Vec<i64> = decode_json_result("[1, 2,]").expect("decodes");
        assert_eq!(list, [1, 2]);

        let kept: Value =
            decode_json_result(r#"{"url":"https://example.test//double","n":1}"#).expect("decodes");
        assert_eq!(
            kept["url"],
            serde_json::json!("https://example.test//double")
        );

        assert!(decode_json_result::<Value>("oops").is_err());
        assert!(decode_json_result::<Value>("{\"a\":}").is_err());

        let typed: Vec<String> = decode_json_result(r#"["a", /* mid */ "b",]"#).expect("decodes");
        assert_eq!(typed, ["a", "b"]);
    }

    #[test]
    fn watch_fingerprint_shape() {
        let fingerprint: ProviderChangeRequestWatchFingerprint =
            serde_json::from_str(r#"{"status":"s","remarks":"r","coversDetail":true}"#)
                .expect("decodes");
        assert_eq!(fingerprint.status, "s");
        assert_eq!(fingerprint.remarks, "r");
        assert_eq!(fingerprint.covers_detail, Some(true));
        let plain: ProviderChangeRequestWatchFingerprint =
            serde_json::from_str(r#"{"status":"s","remarks":"r"}"#).expect("decodes");
        assert_eq!(plain.covers_detail, None);
    }
}
