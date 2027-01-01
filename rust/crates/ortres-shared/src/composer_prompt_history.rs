//! What ArrowUp recalls into an empty message box, from
//! `apps/web/src/components/chat/composerPromptHistory.ts`.

use std::sync::LazyLock;

use regex::Regex;

use crate::composer_context_references::{
    ATTACHMENT_ONLY_BOOTSTRAP_PROMPT, collect_composer_context_references,
};
use crate::js_text::{is_js_space, js_trim};

const CLAUDE_ULTRATHINK_PREFIX: &str = "Ultrathink:\n";
const PLAN_IMPLEMENTATION_PROMPT_PREFIX: &str = "PLEASE IMPLEMENT THIS PLAN:\n";
const PREVIEW: &str = "preview_annotation";
const TERMINAL: &str = "terminal_context";

fn pattern(text: &str) -> Option<Regex> {
    Regex::new(text).ok()
}

static REVIEW_COMMENT: LazyLock<Option<Regex>> =
    LazyLock::new(|| pattern(r"<review_comment\b[^>]*>[\s\S]*?</review_comment>"));
static LEGACY_CONTEXTS: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    [TERMINAL, "element_context", PREVIEW]
        .into_iter()
        .filter_map(|kind| {
            let block = format!(r"\n*<{kind}>\n([\s\S]*?)\n</{kind}>\s*$");
            Some((kind, pattern(&block)?))
        })
        .collect()
});
static NESTED_PREVIEW: LazyLock<Option<Regex>> =
    LazyLock::new(|| pattern(r"(?m)^<preview_annotation>\s*$"));
static PREVIEW_FIELD: LazyLock<Option<Regex>> =
    LazyLock::new(|| pattern(r"(?m)^(?:Id|Page|Comment|Targets): "));
static HEADER: LazyLock<Option<Regex>> = LazyLock::new(|| pattern(r"(?m)^- (.+):$"));
static TERMINAL_HEADER: LazyLock<Option<Regex>> =
    LazyLock::new(|| pattern(r"^(.+?) lines? ([0-9]+(?:-[0-9]+)?)$"));

fn is_match(pattern: &LazyLock<Option<Regex>>, text: &str) -> bool {
    pattern.as_ref().is_some_and(|regex| regex.is_match(text))
}

fn trim_end(text: &mut String) {
    text.truncate(text.trim_end_matches(is_js_space).len());
}

/// Removes a part with the space after it, or else the one before it.
fn cut(text: &mut String, start: usize, end: usize) {
    if text[end..].starts_with(' ') {
        text.replace_range(start..end + 1, "");
    } else if text[..start].ends_with(' ') {
        text.replace_range(start - 1..end, "");
    } else {
        text.replace_range(start..end, "");
    }
}

/// Returns whether it removed any.
fn strip_trailing_review_comments(prompt: &mut String) -> bool {
    let Some(pattern) = REVIEW_COMMENT.as_ref() else {
        return false;
    };
    let mut end = prompt.len();
    let blocks: Vec<_> = pattern
        .find_iter(prompt)
        .map(|block| block.range())
        .collect();
    for block in blocks.into_iter().rev() {
        if !js_trim(&prompt[block.end..end]).is_empty() {
            break;
        }
        end = block.start;
    }
    if end == prompt.len() {
        return false;
    }
    prompt.truncate(end);
    trim_end(prompt);
    true
}

/// The name the prompt gave the terminal lines, removed once for each header.
fn strip_inline_terminal_labels(prompt: &mut String, headers: &[String]) {
    for header in headers {
        let Some(found) = TERMINAL_HEADER.as_ref().and_then(|p| p.captures(header)) else {
            continue;
        };
        let words: Vec<&str> = found[1].split_whitespace().collect();
        let label = format!("@{}:{}", words.join("-").to_lowercase(), &found[2]);
        let place = prompt.match_indices(&label).find(|(start, _)| {
            let before = prompt[..*start].chars().next_back();
            let after = prompt[start + label.len()..].chars().next();
            let joins =
                |ch: char| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '@' | '.' | '-');
            !before.is_some_and(joins) && !after.is_some_and(|ch| ch.is_ascii_digit() || ch == '-')
        });
        if let Some((start, _)) = place {
            cut(prompt, start, start + label.len());
        }
    }
}

/// Returns whether it removed a block.
fn strip_trailing_legacy_context(prompt: &mut String) -> bool {
    let found = LEGACY_CONTEXTS.iter().filter_map(|(kind, pattern)| {
        let found = pattern.captures(prompt)?;
        let start = found.get(0)?.start();
        Some((start, *kind, found.get(1)?.as_str().to_owned()))
    });
    let Some((start, kind, body)) = found.min_by_key(|(start, ..)| *start) else {
        return false;
    };
    if kind == PREVIEW && is_match(&NESTED_PREVIEW, &body) && !is_match(&PREVIEW_FIELD, &body) {
        return false;
    }
    let headers: Vec<String> = HEADER
        .iter()
        .flat_map(|pattern| pattern.captures_iter(&body))
        .map(|found| found[1].to_owned())
        .collect();
    if kind != PREVIEW && headers.is_empty() {
        return false;
    }
    prompt.truncate(start);
    trim_end(prompt);
    if kind == TERMINAL {
        strip_inline_terminal_labels(prompt, &headers);
    }
    true
}

/// `rewindComposerPrompt`: what a rewound message puts back, keeping every chip it carried.
pub fn rewindable_composer_prompt(text: &str) -> String {
    let text = js_trim(text);
    let prompt = text.strip_prefix(CLAUDE_ULTRATHINK_PREFIX).unwrap_or(text);
    let trimmed = js_trim(prompt);
    if trimmed == ATTACHMENT_ONLY_BOOTSTRAP_PROMPT
        || trimmed.starts_with(PLAN_IMPLEMENTATION_PROMPT_PREFIX)
    {
        return String::new();
    }
    trimmed.to_owned()
}

/// `recallableComposerPrompt`: what the user typed, without what sending added. `keeps` says
/// which context records the box can hold; other references would name nothing.
pub fn recallable_composer_prompt(text: &str, keeps: impl Fn(&str) -> bool) -> String {
    let text = js_trim(text);
    let mut prompt = text
        .strip_prefix(CLAUDE_ULTRATHINK_PREFIX)
        .unwrap_or(text)
        .to_owned();
    while !prompt.is_empty()
        && (strip_trailing_review_comments(&mut prompt)
            || strip_trailing_legacy_context(&mut prompt))
    {}
    for reference in collect_composer_context_references(&prompt)
        .into_iter()
        .rev()
    {
        if !keeps(&reference.context_id) {
            cut(&mut prompt, reference.range.start, reference.range.end);
        }
    }
    let trimmed = js_trim(&prompt);
    if trimmed == ATTACHMENT_ONLY_BOOTSTRAP_PROMPT
        || trimmed.starts_with(PLAN_IMPLEMENTATION_PROMPT_PREFIX)
    {
        return String::new();
    }
    trimmed.to_owned()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryEntry<R> {
    pub id: String,
    pub prompt: String,
    /// The context records the prompt refers to.
    pub records: Vec<R>,
}

/// Adds the next message; one that repeats the last takes its place.
pub fn push_history_entry<R>(entries: &mut Vec<HistoryEntry<R>>, entry: HistoryEntry<R>) {
    if entry.prompt.is_empty() {
        return;
    }
    if entries
        .last()
        .is_some_and(|last| last.prompt == entry.prompt)
    {
        entries.pop();
    }
    entries.push(entry);
}

/// `ComposerPromptHistoryPosition`
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryPosition {
    pub entry_id: String,
    pub recalled: String,
}

/// Where a key press leads. `Clear` is past the newest entry.
#[derive(Debug, PartialEq, Eq)]
pub enum HistoryStep<'a, R> {
    Recall(&'a HistoryEntry<R>),
    Clear,
}

/// `stepComposerPromptHistory`
pub fn step_prompt_history<'a, R>(
    backward: bool,
    entries: &'a [HistoryEntry<R>],
    position: Option<&HistoryPosition>,
    current: &str,
) -> Option<HistoryStep<'a, R>> {
    let active = position
        .filter(|position| position.recalled == current)
        .and_then(|position| {
            let by_id = entries
                .iter()
                .position(|entry| entry.id == position.entry_id);
            by_id.or_else(|| {
                entries
                    .iter()
                    .rposition(|entry| entry.prompt == position.recalled)
            })
        });
    if backward {
        let index = match active {
            Some(active) => active.checked_sub(1)?,
            None if current.is_empty() => entries.len().checked_sub(1)?,
            None => return None,
        };
        return entries.get(index).map(HistoryStep::Recall);
    }
    let next = entries.get(active? + 1);
    Some(next.map_or(HistoryStep::Clear, HistoryStep::Recall))
}

#[cfg(test)]
#[allow(clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn recall(text: &str) -> String {
        recallable_composer_prompt(text, |_| false)
    }

    fn entries(prompts: &[(&str, &str)]) -> Vec<HistoryEntry<()>> {
        let mut entries = Vec::new();
        for (id, prompt) in prompts {
            let entry = HistoryEntry {
                id: (*id).to_owned(),
                prompt: (*prompt).to_owned(),
                records: Vec::new(),
            };
            push_history_entry(&mut entries, entry);
        }
        entries
    }

    fn at(id: &str, recalled: &str) -> Option<HistoryPosition> {
        Some(HistoryPosition {
            entry_id: id.to_owned(),
            recalled: recalled.to_owned(),
        })
    }

    fn step(
        backward: bool,
        entries: &[HistoryEntry<()>],
        position: Option<HistoryPosition>,
        current: &str,
    ) -> Option<String> {
        match step_prompt_history(backward, entries, position.as_ref(), current)? {
            HistoryStep::Recall(entry) => Some(entry.prompt.clone()),
            HistoryStep::Clear => Some(String::new()),
        }
    }

    #[test]
    fn strips_an_annotation_whose_comment_contains_an_opening_tag() {
        for comment in [
            "Render <preview_annotation>",
            "Render\n<preview_annotation>\nhere",
            "Render &lt;preview_annotation&gt;",
        ] {
            let sent =
                format!("Prompt\n<preview_annotation>\nComment: {comment}\n</preview_annotation>");
            assert_eq!(recall(&sent), "Prompt");
        }
        let malformed = "Prompt\n<preview_annotation>\nouter literal\n<preview_annotation>\ninner\n</preview_annotation>";
        assert_eq!(recall(malformed), malformed);
    }

    #[test]
    fn strips_what_older_versions_appended() {
        assert_eq!(
            recall(
                "email@build:7\n<terminal_context>\n- Build line 7:\n  output\n</terminal_context>"
            ),
            "email@build:7"
        );
        let sent = "Ultrathink:\nInvestigate this\n\n<terminal_context>\n- Terminal 1 lines 12-13:\n  12 | git status\n  13 | On branch main\n</terminal_context>\n\n<element_context>\n- <button>:\n  url: https://example.com\n</element_context>";
        assert_eq!(recall(sent), "Investigate this");
        for (typed, expected) in [
            ("Look at @terminal-1:4 please", "Look at please"),
            (
                "@terminal-1:4 typed twice: @terminal-1:4\n    indented  code",
                "typed twice: @terminal-1:4\n    indented  code",
            ),
            (
                "see @terminal-1:40 and @terminal-1:4-12 then @terminal-1:4",
                "see @terminal-1:40 and @terminal-1:4-12 then",
            ),
        ] {
            let block = "<terminal_context>\n- Terminal 1 line 4:\n  4 | ls\n</terminal_context>";
            assert_eq!(recall(&format!("{typed}\n\n{block}")), expected);
        }
    }

    #[test]
    fn strips_only_review_comments_at_the_end() {
        let block =
            r#"<review_comment filePath="src/app.ts">Keep this configurable.</review_comment>"#;
        assert_eq!(
            recall(&format!("Please update this.\n\n{block}")),
            "Please update this."
        );
        let middle = format!("Before\n\n{block}\n\nAfter");
        assert_eq!(recall(&middle), middle);
        assert_eq!(recall(&format!("{middle}\n\n{block}")), middle);
    }

    #[test]
    fn removes_references_the_box_cannot_hold() {
        let sent = "Look at [Terminal](t3-context://v1/terminal/term-1) please\n    indented  code\n![image](t3-context://v1/image/img-1)";
        assert_eq!(recall(sent), "Look at please\n    indented  code");
        assert_eq!(recall("![image](t3-context://v1/image/img-1)"), "");
        let kept = "Ask [Bo](t3-context://v1/thread/t-1) now";
        assert_eq!(recallable_composer_prompt(kept, |id| id == "t-1"), kept);
    }

    #[test]
    fn recalls_no_text_the_app_wrote() {
        assert_eq!(recall(ATTACHMENT_ONLY_BOOTSTRAP_PROMPT), "");
        assert_eq!(recall("PLEASE IMPLEMENT THIS PLAN:\n# Plan"), "");
    }

    #[test]
    fn repeated_messages_become_one_entry() {
        let entries = entries(&[
            ("m1", "same"),
            ("m2", "same"),
            ("m3", "other"),
            ("m4", "same"),
        ]);
        let ids: Vec<&str> = entries.iter().map(|entry| &*entry.id).collect();
        assert_eq!(ids, ["m2", "m3", "m4"]);
    }

    #[test]
    fn walks_back_and_forward() {
        let entries = entries(&[("m1", "first"), ("m2", "second"), ("m3", "third")]);
        assert_eq!(step(true, &entries, None, "").unwrap(), "third");
        assert_eq!(
            step(true, &entries, at("m3", "third"), "third").unwrap(),
            "second"
        );
        assert_eq!(step(true, &entries, at("m1", "first"), "first"), None);
        assert_eq!(
            step(false, &entries, at("m2", "second"), "second").unwrap(),
            "third"
        );
        assert_eq!(
            step_prompt_history(false, &entries, at("m3", "third").as_ref(), "third"),
            Some(HistoryStep::Clear)
        );
        assert_eq!(step(false, &entries, None, ""), None);
    }

    #[test]
    fn an_edited_recall_is_a_new_draft() {
        let entries = entries(&[("m2", "second"), ("m3", "third")]);
        for backward in [true, false] {
            let edited = step(backward, &entries, at("m3", "third"), "third edited");
            assert_eq!(edited, None);
        }
        assert_eq!(
            step(true, &entries, at("m3", "third"), "").unwrap(),
            "third"
        );
    }

    #[test]
    fn follows_the_entry_when_the_list_changes() {
        let grown = entries(&[("m0", "zeroth"), ("m1", "A"), ("m2", "B"), ("m3", "A")]);
        assert_eq!(step(true, &grown, at("m1", "A"), "A").unwrap(), "zeroth");
        assert_eq!(
            step(false, &grown, at("gone", "not sent"), "not sent"),
            None
        );
        let collapsed = entries(&[("m1", "first"), ("m3", "A")]);
        assert_eq!(step(true, &collapsed, at("m2", "A"), "A").unwrap(), "first");
    }
}
