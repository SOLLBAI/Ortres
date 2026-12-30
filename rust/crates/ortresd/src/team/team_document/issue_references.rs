//! Port of `apps/server/src/team/issueReferences.ts`: issue numbers a team task names together
//! with the issue's title, as in `Fix issue #303: 'Shared agent library ignores --base-dir'`.

use std::sync::LazyLock;

use ortres_shared::js_text::js_trim;
use regex::Regex;

// Only a colon or dash may sit between the number and the quote.
static QUOTED_ISSUE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new("#([0-9]{1,7})(?-u:\\b)\\s*(?:[:\\-–—]\\s*)?['\"“‘`]([^'\"”’`\\n]{8,300})").ok()
});
static BRANCH: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new("(?i)(?-u:\\b)branch\\s*:").ok());
static NOT_LETTER_OR_DIGIT: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new("[^\\p{L}\\p{N}]+").ok());

const MAX_REFERENCES: usize = 20;
const COMPARED_LENGTH: usize = 30;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuotedIssueReference {
    pub key: String,
    pub quoted_title: String,
}

/// Each issue number followed by a quoted title, once per number.
pub fn quoted_issue_references(text: &str) -> Vec<QuotedIssueReference> {
    let (Some(quoted), Some(branch)) = (QUOTED_ISSUE.as_ref(), BRANCH.as_ref()) else {
        return Vec::new();
    };
    let mut found: Vec<QuotedIssueReference> = Vec::new();
    for matched in quoted.captures_iter(text) {
        let (Some(all), Some(key), Some(title)) = (matched.get(0), matched.get(1), matched.get(2))
        else {
            continue;
        };
        // A `Branch:` line names a branch, not the issue's title.
        let line_start = text[..all.start()].rfind('\n').map_or(0, |at| at + 1);
        if branch.is_match(&text[line_start..all.end()]) {
            continue;
        }
        if !found.iter().any(|reference| reference.key == key.as_str()) {
            found.push(QuotedIssueReference {
                key: key.as_str().to_owned(),
                quoted_title: js_trim(title.as_str()).to_owned(),
            });
        }
        if found.len() >= MAX_REFERENCES {
            break;
        }
    }
    found
}

fn normalize(value: &str) -> String {
    let lower = value.to_lowercase();
    let spaced = NOT_LETTER_OR_DIGIT.as_ref().map_or_else(
        || lower.clone(),
        |other| other.replace_all(&lower, " ").into_owned(),
    );
    js_trim(&spaced).to_owned()
}

/// Whether a quoted title is the issue's title. The quote may be cut short, so its start is
/// compared.
pub fn quoted_title_matches(quoted_title: &str, issue_title: &str) -> bool {
    let quoted: Vec<u16> = normalize(quoted_title)
        .encode_utf16()
        .take(COMPARED_LENGTH)
        .collect();
    if quoted.len() < 8 {
        return true;
    }
    let title: Vec<u16> = normalize(issue_title).encode_utf16().collect();
    title.starts_with(&quoted)
}
