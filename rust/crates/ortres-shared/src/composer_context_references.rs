//! The `t3-context://` links a message names its context records by, from
//! `packages/shared/src/composerContextReferences.ts`. Offsets are UTF-8 byte offsets.

use std::ops::Range;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use crate::composer_context_legacy::upgrade_legacy_context_message::sanitize_composer_context_label;
use crate::js_text::js_trim;

const MAX_ID_SLUG: usize = 48;

pub const ATTACHMENT_ONLY_BOOTSTRAP_PROMPT: &str = "[User attached one or more files without additional text. Respond using the conversation context and the attached files.]";

static CONTEXT_LINK: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"!?\[([^\[\]\n]{0,512})\]\(t3-context://v1/([a-z][a-z0-9-]{0,39})/([A-Za-z0-9_-]{1,128})\)",
    )
    .ok()
});
static ULTRATHINK: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^(?i:Ultrathink):\s*").ok());

// The digest alone distinguishes producer ids sharing the truncated slug.
fn fnv1a64(value: &str) -> String {
    let units: Vec<u16> = value.encode_utf16().collect();
    let hash = |seed: u32, units: &mut dyn Iterator<Item = &u16>| {
        units.fold(seed, |hash, unit| {
            (hash ^ u32::from(*unit)).wrapping_mul(0x0100_0193)
        })
    };
    let forward = hash(0x811c_9dc5, &mut units.iter());
    let reverse = hash(0x9dc5_811c, &mut units.iter().rev());
    format!("{forward:08x}{reverse:08x}")
}

/// `toKindScopedComposerContextId`
pub fn to_kind_scoped_composer_context_id(kind: &str, producer_id: &str) -> String {
    let id = format!("{kind}_{producer_id}");
    let allowed = |ch: char| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-');
    if id.len() <= 128 && id.chars().all(allowed) {
        return id;
    }
    let mut slug = String::new();
    let mut skipped = false;
    for ch in id.chars() {
        if allowed(ch) {
            if std::mem::take(&mut skipped) {
                slug.push('-');
            }
            slug.push(ch);
        } else {
            skipped = true;
        }
    }
    let slug: String = slug.trim_matches('-').chars().take(MAX_ID_SLUG).collect();
    let slug = if slug.is_empty() { "ctx" } else { &slug };
    format!("{slug}-{}", fnv1a64(&id))
}

/// `ComposerContextReferenceOccurrence`
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextReference {
    pub kind: String,
    pub context_id: String,
    pub label: String,
    pub range: Range<usize>,
}

/// `collectComposerContextReferences`
pub fn collect_composer_context_references(text: &str) -> Vec<ContextReference> {
    let Some(pattern) = CONTEXT_LINK
        .as_ref()
        .filter(|_| text.contains("](t3-context:"))
    else {
        return Vec::new();
    };
    pattern
        .captures_iter(text)
        .filter_map(|found| {
            let kind = found.get(2)?.as_str();
            Some(ContextReference {
                kind: kind.to_owned(),
                context_id: found.get(3)?.as_str().to_owned(),
                label: sanitize_composer_context_label(found.get(1)?.as_str(), kind),
                range: found.get(0)?.range(),
            })
        })
        .collect()
}

/// `replaceComposerContextReferences`, writing each reference's label.
pub fn composer_context_references_to_labels(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for reference in collect_composer_context_references(text) {
        out.push_str(&text[at..reference.range.start]);
        out.push_str(&reference.label);
        at = reference.range.end;
    }
    out.push_str(&text[at..]);
    out
}

fn ultrathink_len(text: &str) -> usize {
    let found = ULTRATHINK.as_ref().and_then(|pattern| pattern.find(text));
    found.map_or(0, |found| found.end())
}

/// `isAttachmentOnlyBootstrapPrompt`: Claude's ultrathink effort may precede it.
pub fn is_attachment_only_bootstrap_prompt(text: &str) -> bool {
    text[ultrathink_len(text)..] == *ATTACHMENT_ONLY_BOOTSTRAP_PROMPT
}

/// `stripAttachmentOnlyBootstrapPrompt`
pub fn strip_attachment_only_bootstrap_prompt(text: &str) -> &str {
    if is_attachment_only_bootstrap_prompt(text) {
        text[..text.len() - ATTACHMENT_ONLY_BOOTSTRAP_PROMPT.len()].trim_end()
    } else {
        text
    }
}

/// `restoreAttachmentOnlyBootstrapPrompt`
pub fn restore_attachment_only_bootstrap_prompt(text: &str, has_attachments: bool) -> String {
    let trimmed = js_trim(text);
    if !has_attachments {
        text.to_owned()
    } else if trimmed.is_empty() {
        ATTACHMENT_ONLY_BOOTSTRAP_PROMPT.to_owned()
    } else if ultrathink_len(trimmed) == trimmed.len() {
        format!("Ultrathink:\n{ATTACHMENT_ONLY_BOOTSTRAP_PROMPT}")
    } else {
        text.to_owned()
    }
}

/// `remapComposerContextAttachments`: `before` and `after` are the same attachments, by position,
/// and `context` is an `OrchestrationMessageContext`.
pub fn remap_composer_context_attachments(
    context: &Value,
    before: &[Value],
    after: &[Value],
) -> Value {
    let mut context = context.clone();
    let records = context.get_mut("records").and_then(Value::as_array_mut);
    for record in records.into_iter().flatten() {
        if record["kind"] != "image" && record["kind"] != "file" {
            continue;
        }
        let Some(attachment_id) = record.get_mut("attachmentId") else {
            continue;
        };
        // `new Map(entries)`: a later attachment with the same id wins.
        let renamed = before
            .iter()
            .zip(after)
            .rfind(|(old, _)| old.get("id") == Some(&*attachment_id));
        if let Some(id) = renamed.and_then(|(_, new)| new.get("id")) {
            *attachment_id = id.clone();
        }
    }
    context
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn records_of_files_follow_them_to_their_new_ids() {
        let ids = |ids: [&str; 2]| ids.map(|id| json!({ "id": id }));
        let record = |kind: &str, id: &str| json!({"kind": kind, "attachmentId": id});
        let context = |records: Value| json!({"version": 1, "records": records});
        let before = context(json!([
            record("image", "a"),
            record("file", "b"),
            record("file", "elsewhere"),
            record("thread", "a"),
            {"kind": "image"},
        ]));
        let after = context(json!([
            record("image", "x"),
            record("file", "y"),
            record("file", "elsewhere"),
            record("thread", "a"),
            {"kind": "image"},
        ]));
        let remapped =
            remap_composer_context_attachments(&before, &ids(["a", "b"]), &ids(["x", "y"]));
        assert_eq!(remapped, after);
    }

    #[test]
    fn scopes_ids_by_kind_and_shortens_those_a_link_cannot_hold() {
        assert_eq!(
            to_kind_scoped_composer_context_id("thread", "thread-1"),
            "thread_thread-1"
        );
        // The value `toKindScopedComposerContextId` gives in the web app.
        assert_eq!(
            to_kind_scoped_composer_context_id(
                "review-comment",
                "pr-reference:https://github.com/owner/repo/pull/12"
            ),
            "review-comment_pr-reference-https-github-com-own-367b409aced5df49"
        );
    }

    #[test]
    fn finds_references_and_shows_their_labels() {
        let text = "See [#12](t3-context://v1/review-comment/a-b) and ![shot](t3-context://v1/image/i), not [x](t3-context://v2/image/i)";
        let found = collect_composer_context_references(text);
        let ids: Vec<&str> = found.iter().map(|found| &*found.context_id).collect();
        assert_eq!(ids, ["a-b", "i"]);
        assert_eq!(&text[found[1].range.clone()][..2], "![");
        assert_eq!(
            composer_context_references_to_labels(text),
            "See #12 and shot, not [x](t3-context://v2/image/i)"
        );
    }

    #[test]
    fn hides_the_text_of_a_message_with_only_attachments_and_puts_it_back() {
        for prefix in ["", "Ultrathink:\n", "ultrathink: \n"] {
            let text = format!("{prefix}{ATTACHMENT_ONLY_BOOTSTRAP_PROMPT}");
            assert!(is_attachment_only_bootstrap_prompt(&text));
            assert_eq!(
                strip_attachment_only_bootstrap_prompt(&text),
                prefix.trim_end()
            );
        }
        for text in ["", " \n"] {
            let restored = restore_attachment_only_bootstrap_prompt(text, true);
            assert_eq!(restored, ATTACHMENT_ONLY_BOOTSTRAP_PROMPT);
            assert_eq!(restore_attachment_only_bootstrap_prompt(text, false), text);
        }
        assert_eq!(
            restore_attachment_only_bootstrap_prompt("ultrathink:\n", true),
            format!("Ultrathink:\n{ATTACHMENT_ONLY_BOOTSTRAP_PROMPT}")
        );
        let text = " Ultrathink:\nDescribe the file ";
        assert_eq!(restore_attachment_only_bootstrap_prompt(text, true), text);
    }
}
