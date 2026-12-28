#![allow(dead_code)]
//! Wake-message text for pull request watches, ported from lines 309-564 of
//! `apps/server/src/orchestration-v2/pullRequestWatch.ts`. The `PROSE_MARKUP` regex uses
//! lookarounds, so tag/code-span matching is a hand-written scanner with the same
//! leftmost, first-alternative-wins semantics; `CANDIDATE` is a pre-check the scan subsumes.

use std::collections::HashMap;

use ortres_shared::js_text::{is_js_space, js_trim};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    Author, PULL_REQUEST_WATCH_WAKE_LIMIT, PullRequestCheck, PullRequestWatchChange,
    PullRequestWatchReport,
};

// GitHub renders these, so in a remark's prose they are presentation, not what the reviewer said.
// Lowercase only: `Promise<T>` is a type argument. `h[1-6]` expanded in place.
const TAG_NAMES: &[&str] = &[
    "a",
    "abbr",
    "b",
    "blockquote",
    "br",
    "caption",
    "cite",
    "code",
    "dd",
    "del",
    "details",
    "div",
    "dl",
    "dt",
    "em",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "hr",
    "i",
    "img",
    "ins",
    "kbd",
    "li",
    "mark",
    "ol",
    "p",
    "picture",
    "pre",
    "q",
    "s",
    "samp",
    "small",
    "source",
    "span",
    "strike",
    "strong",
    "sub",
    "summary",
    "sup",
    "table",
    "tbody",
    "td",
    "tfoot",
    "th",
    "thead",
    "tr",
    "tt",
    "ul",
    "var",
];

const LISTED_ITEMS: usize = 10;
const SNIPPET_LENGTH: usize = 200;

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

enum MarkupMatch {
    CodeSpan {
        end: usize,
    },
    Tag {
        name: String,
        closing: bool,
        end: usize,
    },
}

struct Scanner {
    chars: Vec<char>,
}

impl Scanner {
    fn new(text: &str) -> Self {
        Scanner {
            chars: text.chars().collect(),
        }
    }

    fn slice(&self, start: usize, end: usize) -> String {
        self.chars[start..end].iter().collect()
    }

    fn at(&self, index: usize) -> Option<char> {
        self.chars.get(index).copied()
    }

    fn run_end(&self, mut index: usize, accept: impl Fn(char) -> bool) -> usize {
        while index < self.chars.len() && accept(self.chars[index]) {
            index += 1;
        }
        index
    }

    /// Closing backtick run for an opener of `ticks` length at or after `from`.
    fn code_span_end(&self, ticks: usize, from: usize) -> Option<usize> {
        let mut pos = from;
        while pos < self.chars.len() {
            if self.chars[pos] == '\n' {
                // Content cannot cross a blank line: `\n[ \t\r]*\n`.
                let mut probe = pos + 1;
                while matches!(self.at(probe), Some(' ' | '\t' | '\r')) {
                    probe += 1;
                }
                if self.at(probe) == Some('\n') {
                    return None;
                }
            }
            if self.chars[pos] == '`' && self.at(pos.wrapping_sub(1)) != Some('`') {
                let run_end = self.run_end(pos, |c| c == '`');
                if run_end - pos == ticks {
                    return Some(run_end);
                }
            }
            pos += 1;
        }
        None
    }

    fn tag_at(&self, start: usize) -> Option<MarkupMatch> {
        let mut index = start + 1;
        let closing = if self.at(index) == Some('/') {
            index += 1;
            true
        } else {
            false
        };
        for name in TAG_NAMES {
            let name_end = index + name.len();
            if self.slice(index, name_end.min(self.chars.len())) != *name {
                continue;
            }
            if !self
                .at(name_end)
                .is_some_and(|c| is_js_space(c) || c == '>' || c == '/')
            {
                continue;
            }
            if let Some(end) = self.tag_body_end(name_end) {
                return Some(MarkupMatch::Tag {
                    name: (*name).to_string(),
                    closing,
                    end,
                });
            }
        }
        None
    }

    fn tag_body_end(&self, mut index: usize) -> Option<usize> {
        while index < self.chars.len() {
            match self.chars[index] {
                '>' => return Some(index + 1),
                '<' => return None,
                '"' | '\'' => {
                    let quote = self.chars[index];
                    index += 1;
                    while index < self.chars.len() && self.chars[index] != quote {
                        index += 1;
                    }
                    if index >= self.chars.len() {
                        return None;
                    }
                    index += 1;
                }
                _ => index += 1,
            }
        }
        None
    }

    fn markup_at(&self, start: usize) -> Option<MarkupMatch> {
        if self.at(start) == Some('`') && self.at(start.wrapping_sub(1)) != Some('`') {
            let ticks_end = self.run_end(start, |c| c == '`');
            if let Some(end) = self.code_span_end(ticks_end - start, ticks_end) {
                return Some(MarkupMatch::CodeSpan { end });
            }
        }
        if self.at(start) == Some('<') {
            return self.tag_at(start);
        }
        None
    }
}

fn without_tags(prose: &str) -> String {
    // An opener glued to an identifier is a type argument (`Vec<code>`); it and its closer stay.
    let scanner = Scanner::new(prose);
    let mut kept: HashMap<String, usize> = HashMap::new();
    let mut text = String::new();
    let mut from = 0;
    let mut index = 0;
    while index < scanner.chars.len() {
        let Some(markup) = scanner.markup_at(index) else {
            index += 1;
            continue;
        };
        let (end, name, closing) = match &markup {
            MarkupMatch::CodeSpan { end } => {
                index = *end;
                continue;
            }
            MarkupMatch::Tag { name, closing, end } => (*end, name.clone(), *closing),
        };
        let held = kept.get(&name).copied().unwrap_or(0);
        if closing {
            if held > 0 {
                kept.insert(name, held - 1);
                index = end;
                continue;
            }
        } else if index > 0 && is_word(scanner.chars[index - 1]) {
            kept.insert(name, held + 1);
            index = end;
            continue;
        }
        text.push_str(&scanner.slice(from, index));
        text.push(' ');
        from = end;
        index = end;
    }
    text.push_str(&scanner.slice(from, scanner.chars.len()));
    text
}

fn fence_opener(line: &str) -> Option<String> {
    let chars: Vec<char> = line.chars().collect();
    let mut index = 0;
    while index < chars.len() && chars[index] == ' ' && index < 3 {
        index += 1;
    }
    let fence_char = *chars.get(index)?;
    if fence_char != '`' && fence_char != '~' {
        return None;
    }
    let mut end = index;
    while end < chars.len() && chars[end] == fence_char {
        end += 1;
    }
    if end - index < 3 {
        return None;
    }
    let rest: String = chars[end..].iter().collect();
    if fence_char == '`' && rest.contains('`') {
        return None;
    }
    Some(chars[index..end].iter().collect())
}

fn is_indented_code(line: &str) -> bool {
    let rest = if let Some(rest) = line.strip_prefix("    ") {
        rest
    } else {
        let spaces = line.chars().take_while(|c| *c == ' ').count();
        if spaces > 3 {
            return false;
        }
        match line[spaces..].strip_prefix('\t') {
            Some(rest) => rest,
            None => return false,
        }
    };
    rest.chars().any(|c| !is_js_space(c))
}

// Drops HTML tags from Markdown prose. Fenced and indented code blocks pass through untouched.
fn without_markup(body: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut prose: Vec<&str> = Vec::new();
    let mut fence: Option<String> = None;
    let mut after_text = false;
    macro_rules! flush_code {
        ($line:expr) => {{
            if !prose.is_empty() {
                let joined = prose.join("\n");
                parts.push(without_tags(&joined));
                prose = Vec::new();
            }
            parts.push($line.to_string());
            after_text = false;
        }};
    }
    for line in body.split('\n') {
        if let Some(fence_run) = &fence {
            let closer = js_trim(line);
            let fence_char = fence_run.chars().next().unwrap_or('`');
            if closer.chars().count() >= fence_run.chars().count()
                && closer.chars().all(|c| c == fence_char)
            {
                fence = None;
            }
            flush_code!(line);
            continue;
        }
        if let Some(opener) = fence_opener(line) {
            fence = Some(opener);
            flush_code!(line);
        } else if !after_text && is_indented_code(line) {
            // Indented code needs a blank line before it; after text the indent is a continuation.
            flush_code!(line);
        } else {
            prose.push(line);
            after_text = !js_trim(line).is_empty();
        }
    }
    if !prose.is_empty() {
        let joined = prose.join("\n");
        parts.push(without_tags(&joined));
    }
    parts.join("\n")
}

fn snippet(body: &str) -> String {
    let uncommented = strip_html_comments(body);
    let collapsed = collapse_whitespace(&without_markup(&uncommented));
    let text = js_trim(&collapsed);
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.len() <= SNIPPET_LENGTH {
        return text.to_string();
    }
    // Half an emoji serializes to a lone surrogate escape, which provider JSON parsers reject.
    let last = units[SNIPPET_LENGTH - 4];
    let end = if (0xd800..=0xdbff).contains(&last) {
        SNIPPET_LENGTH - 4
    } else {
        SNIPPET_LENGTH - 3
    };
    let mut taken = String::new();
    let mut used = 0;
    for c in text.chars() {
        let width = c.len_utf16();
        if used + width > end {
            break;
        }
        used += width;
        taken.push(c);
    }
    format!("{taken}...")
}

fn strip_html_comments(body: &str) -> String {
    let mut out = String::new();
    let mut rest = body;
    loop {
        let Some(open) = rest.find("<!--") else {
            out.push_str(rest);
            return out;
        };
        out.push_str(&rest[..open]);
        let after = &rest[open + 4..];
        let Some(close) = after.find("-->") else {
            out.push_str(&rest[open..]);
            return out;
        };
        out.push(' ');
        rest = &after[close + 3..];
    }
}

fn collapse_whitespace(text: &str) -> String {
    let mut out = String::new();
    let mut in_whitespace = false;
    for c in text.chars() {
        if is_js_space(c) {
            if !in_whitespace {
                out.push(' ');
                in_whitespace = true;
            }
        } else {
            in_whitespace = false;
            out.push(c);
        }
    }
    out
}

fn listed<T>(items: &[T], line: impl Fn(&T) -> String) -> Vec<String> {
    let mut lines: Vec<String> = items.iter().take(LISTED_ITEMS).map(line).collect();
    if items.len() > LISTED_ITEMS {
        lines.push(format!("  - and {} more", items.len() - LISTED_ITEMS));
    }
    lines
}

fn failed_check_line(check: &PullRequestCheck) -> String {
    let status_suffix = if check.status == "failure" {
        String::new()
    } else {
        format!(" ({})", check.status)
    };
    let url_suffix = match &check.url {
        Some(url) if !url.is_empty() => format!(" {url}"),
        _ => String::new(),
    };
    format!("  - {}{status_suffix}{url_suffix}", check.name)
}

fn change_lines(change: &PullRequestWatchChange, base_branch: &str, commit: &str) -> Vec<String> {
    match change {
        PullRequestWatchChange::ChecksFailed { failed } => {
            let mut lines = vec![format!("- Checks failed{commit}:")];
            lines.extend(listed(failed, failed_check_line));
            lines
        }
        PullRequestWatchChange::ChecksFinished { passed, failing } => {
            let mut lines = vec![format!(
                "- Every check has finished{commit}: {passed} passed, {} still failing:",
                failing.len()
            )];
            lines.extend(listed(failing, failed_check_line));
            lines
        }
        PullRequestWatchChange::ChecksAwaitingApproval { checks } => {
            let mut lines = vec![format!(
                "- Checks are waiting for approval or action from a maintainer{commit}:"
            )];
            lines.extend(listed(checks, |check| {
                let url_suffix = match &check.url {
                    Some(url) if !url.is_empty() => format!(" {url}"),
                    _ => String::new(),
                };
                format!("  - {}{url_suffix}", check.name)
            }));
            lines
        }
        PullRequestWatchChange::ChecksPassed { count, required } => {
            vec![format!(
                "- All {count} {}{} passed{commit}.",
                if *required { "required " } else { "" },
                if *count == 1 { "check" } else { "checks" }
            )]
        }
        PullRequestWatchChange::Remarks { remarks } => {
            let mut lines = vec![format!(
                "- {} new {}:",
                remarks.len(),
                if remarks.len() == 1 {
                    "comment"
                } else {
                    "comments"
                }
            )];
            lines.extend(listed(remarks, |remark| {
                let where_suffix = match &remark.path {
                    Some(path) => format!(" on {path}"),
                    None => String::new(),
                };
                let body = snippet(&remark.body);
                let said = if body.is_empty() {
                    remark.review_state.as_deref().unwrap_or("reviewed")
                } else {
                    return format!(
                        "  - {}{where_suffix}: \"{body}\"{}{}",
                        remark
                            .author
                            .as_ref()
                            .map(|author| author.login.as_str())
                            .unwrap_or("someone"),
                        match &remark.url {
                            Some(url) if !url.is_empty() => format!(" {url}"),
                            _ => String::new(),
                        },
                        ""
                    );
                };
                format!(
                    "  - {}{where_suffix}: {said}{}",
                    remark
                        .author
                        .as_ref()
                        .map(|author| author.login.as_str())
                        .unwrap_or("someone"),
                    match &remark.url {
                        Some(url) if !url.is_empty() => format!(" {url}"),
                        _ => String::new(),
                    }
                )
            }));
            lines
        }
        PullRequestWatchChange::NoChecks { minutes } => {
            vec![format!(
                "- No checks have reported{commit} after {minutes} minutes. None may be configured to run on this change."
            )]
        }
        PullRequestWatchChange::Conflicting => {
            vec![format!("- The branch now conflicts with {base_branch}.")]
        }
        PullRequestWatchChange::NeedsRebase => {
            vec![format!(
                "- The branch requires a rebase onto {base_branch}."
            )]
        }
        PullRequestWatchChange::MergeQueueRemoved { reason } => {
            let reason_suffix = match reason {
                Some(reason) => format!(": {reason}"),
                None => String::new(),
            };
            vec![format!(
                "- It was removed from the merge queue without merging{reason_suffix}."
            )]
        }
    }
}

fn summary(change: &PullRequestWatchChange) -> &'static str {
    match change {
        PullRequestWatchChange::ChecksFailed { .. } => "checks failed",
        PullRequestWatchChange::ChecksPassed { .. } => "checks passed",
        PullRequestWatchChange::ChecksFinished { .. } => "checks finished",
        PullRequestWatchChange::ChecksAwaitingApproval { .. } => "checks await approval",
        PullRequestWatchChange::Remarks { .. } => "new comments",
        PullRequestWatchChange::NoChecks { .. } => "no checks reported",
        PullRequestWatchChange::Conflicting => "merge conflict",
        PullRequestWatchChange::NeedsRebase => "rebase required",
        PullRequestWatchChange::MergeQueueRemoved { .. } => "removed from merge queue",
    }
}

const WATCHING_CLOSING: &str = "Look into each item and act on it as your task requires. This PR stays linked and watched, so do not link, watch, or list it again. End your turn when you are done, and Ortres wakes you on the next change. When you hand the work back to the user, call unwatch_pull_request first so the thread returns to their inbox.";
const WATCHING_CLOSING_PLURAL: &str = "Look into each item and act on it as your task requires. Each PR Ortres still watches stays linked and watched, so do not link, watch, or list them again. End your turn when you are done, and Ortres wakes you on the next change. When you hand the work back to the user, call unwatch_pull_request for each first so the thread returns to their inbox.";

/// `OrchestrationV2NotificationOutcome`; only the outcomes these messages construct.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotificationOutcome {
    Completed,
    Failed,
    Updated,
}

impl NotificationOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            NotificationOutcome::Completed => "completed",
            NotificationOutcome::Failed => "failed",
            NotificationOutcome::Updated => "updated",
        }
    }
}

/// `OrchestrationV2NotificationSource`; only the monitor source these messages construct.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotificationSource {
    Monitor,
}

impl NotificationSource {
    pub fn as_str(self) -> &'static str {
        match self {
            NotificationSource::Monitor => "monitor",
        }
    }
}

/// `OrchestrationV2Notification` as these messages construct it (no detail, no stamp).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrchestrationV2Notification {
    pub source: NotificationSource,
    pub outcome: NotificationOutcome,
    pub summary: String,
}

/// `PullRequestWatchWake`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequestWatchWake {
    pub text: String,
    pub notification: OrchestrationV2Notification,
}

impl PullRequestWatchWake {
    /// The encoded `PullRequestWatchWake`.
    pub fn to_value(&self) -> Value {
        json!({
            "text": self.text,
            "notification": {
                "source": { "kind": self.notification.source.as_str() },
                "outcome": self.notification.outcome.as_str(),
                "summary": self.notification.summary,
            },
        })
    }
}

/// `combinePullRequestWatchWakes`: one wake for news on several pull requests, with the
/// closing instructions said once. `None` for no wakes (the TS tuple type requires at least one).
pub fn combine_pull_request_wakes(wakes: &[PullRequestWatchWake]) -> Option<PullRequestWatchWake> {
    match wakes {
        [] => None,
        [single] => Some(single.clone()),
        many => Some(multi(many)),
    }
}

fn multi(wakes: &[PullRequestWatchWake]) -> PullRequestWatchWake {
    let closing = format!("\n\n{WATCHING_CLOSING}");
    let watching = wakes.iter().any(|wake| wake.text.ends_with(&closing));
    let outcomes: Vec<NotificationOutcome> =
        wakes.iter().map(|wake| wake.notification.outcome).collect();
    let mut parts: Vec<String> = wakes
        .iter()
        .map(|wake| {
            wake.text
                .strip_suffix(&closing)
                .unwrap_or(&wake.text)
                .to_string()
        })
        .collect();
    if watching {
        parts.push(WATCHING_CLOSING_PLURAL.to_string());
    }
    PullRequestWatchWake {
        text: parts.join("\n\n"),
        notification: OrchestrationV2Notification {
            source: NotificationSource::Monitor,
            outcome: if outcomes.contains(&NotificationOutcome::Failed) {
                NotificationOutcome::Failed
            } else if outcomes
                .iter()
                .all(|outcome| *outcome == NotificationOutcome::Completed)
            {
                NotificationOutcome::Completed
            } else {
                NotificationOutcome::Updated
            },
            summary: wakes
                .iter()
                .map(|wake| wake.notification.summary.as_str())
                .collect::<Vec<_>>()
                .join("; "),
        },
    }
}

/// The `detail` fields `pullRequestWatchEndMessage` reads.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestWatchEndDetail {
    pub state: String,
    pub base_branch: String,
    pub merge_commit_sha: Option<String>,
    pub merged_by: Option<Author>,
}

/// `pullRequestWatchEndMessage`.
pub fn pull_request_watch_end_message(
    number: i64,
    url: &str,
    detail: &PullRequestWatchEndDetail,
) -> PullRequestWatchWake {
    let merged = detail.state == "merged";
    let how = if merged {
        let mut text = format!("was merged into {}", detail.base_branch);
        if let Some(merged_by) = &detail.merged_by {
            text.push_str(&format!(" by {}", merged_by.login));
        }
        if let Some(sha) = &detail.merge_commit_sha {
            text.push_str(&format!(" as {}", first_utf16_chars(sha, 7)));
        }
        text
    } else {
        "was closed without merging".to_string()
    };
    let mut text = format!("Pull request #{number} ({url}) {how}, so Ortres stopped watching it.");
    if !merged {
        text.push_str(" If it is reopened, call watch_pull_request to watch it again.");
    }
    PullRequestWatchWake {
        text,
        notification: OrchestrationV2Notification {
            source: NotificationSource::Monitor,
            outcome: if merged {
                NotificationOutcome::Completed
            } else {
                NotificationOutcome::Updated
            },
            summary: format!(
                "#{number}: {}, stopped watching",
                if merged { "merged" } else { "closed" }
            ),
        },
    }
}

fn first_utf16_chars(text: &str, limit: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        let width = c.len_utf16();
        if used + width > limit {
            break;
        }
        used += width;
        out.push(c);
    }
    out
}

/// `pullRequestWatchMessage`.
pub fn pull_request_watch_message(
    number: i64,
    url: &str,
    base_branch: &str,
    head_sha: Option<&str>,
    report: &PullRequestWatchReport,
) -> PullRequestWatchWake {
    let commit = match head_sha {
        Some(sha) => format!(" on {}", first_utf16_chars(sha, 7)),
        None => String::new(),
    };
    let mut parts: Vec<String> = vec![format!(
        "Update on pull request #{number} ({url}), which Ortres is watching for you:"
    )];
    for change in &report.changes {
        parts.extend(change_lines(change, base_branch, &commit));
    }
    parts.push(String::new());
    parts.push(if report.exhausted {
        format!(
            "Ortres stopped watching after {PULL_REQUEST_WATCH_WAKE_LIMIT} comment-only updates in a row. Call watch_pull_request to watch it again."
        )
    } else {
        WATCHING_CLOSING.to_string()
    });
    let failed = report.changes.iter().any(|change| {
        matches!(
            change,
            PullRequestWatchChange::ChecksFailed { .. }
                | PullRequestWatchChange::ChecksFinished { .. }
                | PullRequestWatchChange::Conflicting
                | PullRequestWatchChange::NeedsRebase
                | PullRequestWatchChange::MergeQueueRemoved { .. }
        )
    });
    let mut summaries: Vec<&str> = report.changes.iter().map(summary).collect();
    if report.exhausted {
        summaries.push("stopped watching");
    }
    PullRequestWatchWake {
        text: parts.join("\n"),
        notification: OrchestrationV2Notification {
            source: NotificationSource::Monitor,
            outcome: if failed {
                NotificationOutcome::Failed
            } else if report
                .changes
                .iter()
                .all(|change| matches!(change, PullRequestWatchChange::ChecksPassed { .. }))
            {
                NotificationOutcome::Completed
            } else {
                NotificationOutcome::Updated
            },
            summary: format!("#{number}: {}", summaries.join(", ")),
        },
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::pull_request_watch::{Author, PullRequestComment};

    fn remark(body: &str) -> PullRequestComment {
        PullRequestComment {
            id: "reviewer-2026-10-02T12:06:00Z".to_string(),
            author: Some(Author {
                login: "reviewer".to_string(),
            }),
            body: body.to_string(),
            created_at: "2026-10-02T12:06:00Z".to_string(),
            edited_at: None,
            url: Some("https://github.com/o/r/pull/1#reviewer".to_string()),
            path: Some("src/index.ts".to_string()),
            review_state: None,
        }
    }

    fn report_with(changes: Vec<PullRequestWatchChange>) -> PullRequestWatchReport {
        PullRequestWatchReport {
            changes,
            next: serde_json::Value::Null,
            exhausted: false,
        }
    }

    fn quoted(body: &str) -> String {
        let report = report_with(vec![PullRequestWatchChange::Remarks {
            remarks: vec![remark(body)],
        }]);
        pull_request_watch_message(1, "https://github.com/o/r/pull/1", "main", None, &report).text
    }

    // TS: cuts a long remark in the wake message without splitting an emoji.
    #[test]
    fn snippet_truncation_never_splits_an_emoji() {
        let body = format!("{}🚀 and more", "x".repeat(196));
        let text = quoted(&body);
        assert!(text.contains(&format!("\"{}...\"", "x".repeat(196))));
        assert!(text.is_char_boundary(text.len()));
    }

    // TS: quotes a remark's text without its HTML tags (five rows).
    #[test]
    fn remark_bodies_are_quoted_without_markup() {
        let cases: [(&str, &str); 5] = [
            (
                "<a href=\"https://app.coderabbit.ai/change-stack/o/r/pull/1?cs_source=review_comment\"><picture><source media=\"(prefers-color-scheme: dark)\" srcset=\"https://coderabbit.ai/badge-dark.svg\"><img alt=\"Severity > `Minor`\" src=\"https://coderabbit.ai/badge.svg\"></picture></a>\r\n\r\n_⚠️ Potential issue_ | _🟠 Major_\r\n\r\n**Guard the empty list.**",
                "_⚠️ Potential issue_ | _🟠 Major_ **Guard the empty list.**",
            ),
            (
                "<!-- state -->\n<details>\n<summary>Why</summary>\n\n<p>Guard this</p>, then <br/>retry.\n</details>",
                "Why Guard this , then retry.",
            ),
            (
                "Return Promise<void>, not Promise<A> or Vec<code>.",
                "Return Promise<void>, not Promise<A> or Vec<code>.",
            ),
            (
                "Replace `<div>` with ``<span>``:\n~~~html\n<p>Done</p>\n~~~\r\nor\r\n```html\r\n<b>Done</b>\r\n```",
                "Replace `<div>` with ``<span>``: ~~~html <p>Done</p> ~~~ or ```html <b>Done</b> ```",
            ),
            (
                "Use this replacement:\n\n    <div>\n      <span>Ready</span>\n    </div>\n\nKeep the <b>wrapper</b>.",
                "Use this replacement: <div> <span>Ready</span> </div> Keep the wrapper .",
            ),
        ];
        for (body, expected) in cases {
            assert!(
                quoted(body).contains(&format!(": \"{expected}\" ")),
                "{body:?}"
            );
        }
        assert!(quoted("<div>\n    <span>Ready</span>\n</div>").contains(": \"Ready\" "));
    }

    // TS: merge queue removal wake notification.
    #[test]
    fn merge_queue_removal_wake_notification() {
        let report = report_with(vec![PullRequestWatchChange::MergeQueueRemoved {
            reason: Some("Merge conflict".to_string()),
        }]);
        let wake = pull_request_watch_message(
            1,
            "https://github.com/o/r/pull/1",
            "main",
            Some("aaaaaaaaaa"),
            &report,
        );
        assert_eq!(
            wake.notification,
            OrchestrationV2Notification {
                source: NotificationSource::Monitor,
                outcome: NotificationOutcome::Failed,
                summary: "#1: removed from merge queue".to_string(),
            }
        );
        assert!(
            wake.text
                .contains("- It was removed from the merge queue without merging: Merge conflict.")
        );
    }

    // TS: checks-finished wake outcome is failed (asserted inside the evaluate case).
    #[test]
    fn checks_finished_wake_outcome_is_failed() {
        let check = PullRequestCheck {
            name: "labels".to_string(),
            status: "failure".to_string(),
            required: None,
            url: Some("https://ci.example/labels".to_string()),
            placeholder: None,
        };
        let report = report_with(vec![PullRequestWatchChange::ChecksFinished {
            passed: 1,
            failing: vec![check],
        }]);
        let wake = pull_request_watch_message(
            1,
            "https://github.com/o/r/pull/1",
            "main",
            Some("aaaaaaaaaa"),
            &report,
        );
        assert_eq!(wake.notification.outcome, NotificationOutcome::Failed);
        assert_eq!(wake.notification.summary, "#1: checks finished");
    }

    // TS: pullRequestWatchEndMessage describe block.
    #[test]
    fn end_message_reports_how_the_pull_request_ended() {
        let url = "https://git.cafe/pingdotgg/t3code/pull/7";
        let sha = "3b2f958603a51d8c42c4ede02eee7b8cb310b2d9";
        let merged = pull_request_watch_end_message(
            7,
            url,
            &PullRequestWatchEndDetail {
                state: "merged".to_string(),
                base_branch: "main".to_string(),
                merge_commit_sha: Some(sha.to_string()),
                merged_by: Some(Author {
                    login: "juliusmarminge".to_string(),
                }),
            },
        );
        assert_eq!(
            merged.text,
            format!(
                "Pull request #7 ({url}) was merged into main by juliusmarminge as 3b2f958, so Ortres stopped watching it."
            )
        );
        assert_eq!(
            merged.notification,
            OrchestrationV2Notification {
                source: NotificationSource::Monitor,
                outcome: NotificationOutcome::Completed,
                summary: "#7: merged, stopped watching".to_string(),
            }
        );
        let merged_without_merger = pull_request_watch_end_message(
            7,
            url,
            &PullRequestWatchEndDetail {
                state: "merged".to_string(),
                base_branch: "main".to_string(),
                merge_commit_sha: Some(sha.to_string()),
                merged_by: None,
            },
        );
        assert_eq!(
            merged_without_merger.text,
            format!(
                "Pull request #7 ({url}) was merged into main as 3b2f958, so Ortres stopped watching it."
            )
        );
        let closed = pull_request_watch_end_message(
            7,
            url,
            &PullRequestWatchEndDetail {
                state: "closed".to_string(),
                base_branch: "main".to_string(),
                merge_commit_sha: None,
                merged_by: None,
            },
        );
        assert_eq!(
            closed.text,
            format!(
                "Pull request #7 ({url}) was closed without merging, so Ortres stopped watching it. If it is reopened, call watch_pull_request to watch it again."
            )
        );
        assert_eq!(closed.notification.summary, "#7: closed, stopped watching");
        assert_eq!(closed.notification.outcome, NotificationOutcome::Updated);
    }

    #[test]
    fn combine_wakes_says_the_closing_once() {
        let closing = format!("\n\n{WATCHING_CLOSING}");
        let wake = |number: i64, failed: bool| PullRequestWatchWake {
            text: format!("Update on #{number}.{closing}"),
            notification: OrchestrationV2Notification {
                source: NotificationSource::Monitor,
                outcome: if failed {
                    NotificationOutcome::Failed
                } else {
                    NotificationOutcome::Completed
                },
                summary: format!("#{number}: checks passed"),
            },
        };
        let single = wake(1, false);
        assert_eq!(
            combine_pull_request_wakes(std::slice::from_ref(&single)),
            Some(single)
        );
        let combined =
            combine_pull_request_wakes(&[wake(1, false), wake(2, true)]).expect("combined wake");
        assert_eq!(
            combined.text,
            format!("Update on #1.\n\nUpdate on #2.\n\n{WATCHING_CLOSING_PLURAL}")
        );
        assert_eq!(combined.notification.outcome, NotificationOutcome::Failed);
        assert_eq!(
            combined.notification.summary,
            "#1: checks passed; #2: checks passed"
        );
        assert_eq!(combine_pull_request_wakes(&[]), None);
    }
}
