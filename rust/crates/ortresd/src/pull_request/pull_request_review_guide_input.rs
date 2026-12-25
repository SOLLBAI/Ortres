#![allow(dead_code)]

//! Port of `apps/server/src/pullRequest/pullRequestReviewGuideInput.ts`, over the wire JSON of
//! `PullRequestDetail` and `PullRequestActivity`.

use ortres_provider::provider_core::server_text_generation_prompts::ReviewGuidePromptInput;
use serde_json::Value;

const SETTLED_REMARK_CHARS: usize = 200;

/// JavaScript's `\s`, which has U+FEFF and not U+0085.
fn is_js_space(character: char) -> bool {
    character == '\u{feff}' || (character.is_whitespace() && character != '\u{85}')
}

fn without_html_comments(text: &str) -> String {
    let mut kept = String::new();
    let mut rest = text;
    while let Some((before, comment)) = rest.split_once("<!--") {
        let Some((_, after)) = comment.split_once("-->") else {
            break;
        };
        kept.push_str(before);
        rest = after;
    }
    kept.push_str(rest);
    kept
}

/// `oneLine`. The limit counts UTF-16 units, as `String.length` does.
fn one_line(text: &str) -> String {
    let flat = without_html_comments(text)
        .split(is_js_space)
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let units: Vec<u16> = flat.encode_utf16().collect();
    match units.get(..SETTLED_REMARK_CHARS) {
        Some(kept) if units.len() > SETTLED_REMARK_CHARS => {
            format!("{}…", String::from_utf16_lossy(kept))
        }
        _ => flat,
    }
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

/// `settledReviewSummary`.
fn settled_review_summary(activity: &Value) -> String {
    activity["reviewThreads"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|thread| thread["isResolved"] == true || thread["isOutdated"] == true)
        .filter_map(|thread| {
            let opener = thread["comments"].get(0)?;
            let who = opener["author"]["login"].as_str().unwrap_or("ghost");
            let state = if thread["isResolved"] == true {
                "resolved"
            } else {
                "outdated"
            };
            Some(format!(
                "- {} ({state}, {who}): {}",
                text(thread, "path"),
                one_line(text(opener, "body"))
            ))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `reviewGuideInputFromPullRequest`. The caller adds the instructions and the stack.
pub fn review_guide_input_from_pull_request(
    detail: &Value,
    activity: &Value,
    base_commit: String,
) -> ReviewGuidePromptInput {
    ReviewGuidePromptInput {
        number: detail["number"].as_i64().unwrap_or_default(),
        title: text(detail, "title").to_owned(),
        description: text(detail, "body").to_owned(),
        base_branch: text(detail, "baseBranch").to_owned(),
        base_commit,
        settled_review: settled_review_summary(activity),
        instructions: None,
        stack: None,
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    #[test]
    fn a_remark_becomes_one_line_without_its_comments() {
        assert_eq!(one_line(" a <!-- x\n-->\n b\u{feff}c "), "a b c");
        assert_eq!(one_line("a <!-- never closed"), "a <!-- never closed");
        assert_eq!(one_line("a\u{85}b"), "a\u{85}b");
    }

    #[test]
    fn a_long_remark_is_cut_by_utf_16_units() {
        assert_eq!(one_line(&"x".repeat(200)), "x".repeat(200));
        assert_eq!(
            one_line(&"😀".repeat(101)),
            format!("{}…", "😀".repeat(100))
        );
    }

    #[test]
    fn only_settled_threads_with_a_comment_are_summarized() {
        let activity = json!({ "reviewThreads": [
            { "path": "a.ts", "isResolved": true, "isOutdated": true,
              "comments": [{ "author": { "login": "ann" }, "body": "fix\nthis" }, { "body": "done" }] },
            { "path": "b.ts", "isResolved": false, "isOutdated": true,
              "comments": [{ "author": null, "body": "old" }] },
            { "path": "c.ts", "isResolved": false, "isOutdated": false,
              "comments": [{ "author": null, "body": "open" }] },
            { "path": "d.ts", "isResolved": true, "isOutdated": false, "comments": [] },
        ] });
        let detail = json!({ "number": 7, "title": "T", "body": "B", "baseBranch": "main" });
        let input = review_guide_input_from_pull_request(&detail, &activity, "abc".to_owned());
        assert_eq!(
            input,
            ReviewGuidePromptInput {
                number: 7,
                title: "T".to_owned(),
                description: "B".to_owned(),
                base_branch: "main".to_owned(),
                base_commit: "abc".to_owned(),
                settled_review: "- a.ts (resolved, ann): fix this\n- b.ts (outdated, ghost): old"
                    .to_owned(),
                instructions: None,
                stack: None,
            }
        );
    }
}
