//! Labels for inline citations, composer context references, skills and model mentions, reusing
//! the shared parsers from `ortres-shared`.

use ortres_client::composer_model_mentions::{
    collect_composer_model_mentions, format_composer_model_mention,
};
use ortres_shared::assistant_citations::{
    assistant_citation_label, assistant_citations_to_plain_text, collect_assistant_citations,
};
use ortres_shared::composer_context_references::{
    ContextReference, collect_composer_context_references,
};
use ortres_shared::inline_skills::{
    InlineSkill, format_provider_skill_display_name, match_inline_skills,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MarkdownChipKind {
    Citation,
    Context,
    Skill,
    Model,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarkdownChip {
    pub kind: MarkdownChipKind,
    pub label: String,
    pub start: usize,
    pub end: usize,
}

/// Labels of citations and composer context references in a Markdown message.
pub fn chip_labels(text: &str) -> Vec<MarkdownChip> {
    let mut chips = Vec::new();
    for citation in collect_assistant_citations(text) {
        chips.push(MarkdownChip {
            kind: MarkdownChipKind::Citation,
            label: assistant_citation_label(&citation.citation),
            start: citation.start,
            end: citation.end,
        });
    }
    for ContextReference { label, range, .. } in collect_composer_context_references(text) {
        chips.push(MarkdownChip {
            kind: MarkdownChipKind::Context,
            label,
            start: range.start,
            end: range.end,
        });
    }
    chips.sort_by_key(|chip| chip.start);
    chips
}

/// Labels for inline skill mentions in text.
pub fn skill_chips(text: &str, skills: &[InlineSkill]) -> Vec<MarkdownChip> {
    match_inline_skills(text, skills)
        .into_iter()
        .map(|matched| MarkdownChip {
            kind: MarkdownChipKind::Skill,
            label: format_provider_skill_display_name(
                &matched.skill.name,
                matched.skill.display_name.as_deref(),
            ),
            start: matched.start,
            end: matched.end,
        })
        .collect()
}

/// Labels for `model:<instance>/<model>` composer mentions (`composer_model_mentions.ts`).
pub fn model_chips(text: &str) -> Vec<MarkdownChip> {
    collect_composer_model_mentions(text)
        .into_iter()
        .map(|mention| MarkdownChip {
            kind: MarkdownChipKind::Model,
            label: format_composer_model_mention(&mention.instance_id, &mention.model),
            start: mention.start,
            end: mention.end,
        })
        .collect()
}

/// What a message shows when citations and context chips are drawn as labels.
pub fn message_with_labels(text: &str) -> String {
    let context =
        ortres_shared::composer_context_references::composer_context_references_to_labels(text);
    assistant_citations_to_plain_text(&context)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn citation_href() -> String {
        ortres_shared::assistant_citations::format_assistant_citation_href(
            &ortres_shared::assistant_citations::AssistantCitation {
                version: 1,
                environment_id: "env-1".to_owned(),
                thread_id: "thread-1".to_owned(),
                message_id: "msg-1".to_owned(),
                text: "Where this came from".to_owned(),
                comment: None,
                prefix: None,
                suffix: None,
                start_offset: None,
                end_offset: None,
            },
        )
    }

    #[test]
    fn labels_citations_and_context_references() {
        let href = citation_href();
        let text = format!("before [Where this came from]({href}) after");
        let chips = chip_labels(&text);
        assert_eq!(chips.len(), 1);
        assert_eq!(chips[0].kind, MarkdownChipKind::Citation);
        assert_eq!(chips[0].label, "Where this came from");
        assert_eq!(
            &text[chips[0].start..chips[0].end],
            format!("[Where this came from]({href})")
        );
        assert_eq!(
            message_with_labels(&text),
            "before Where this came from after"
        );
    }

    #[test]
    fn labels_model_mentions_from_the_shared_parser() {
        let chips = model_chips("use model:codex/gpt-5.2 for this");
        assert_eq!(chips.len(), 1);
        assert_eq!(chips[0].kind, MarkdownChipKind::Model);
        assert_eq!(chips[0].label, "model:codex/gpt-5.2");
        assert_eq!(
            &"use model:codex/gpt-5.2 for this"[chips[0].start..chips[0].end],
            "model:codex/gpt-5.2"
        );
    }
}
