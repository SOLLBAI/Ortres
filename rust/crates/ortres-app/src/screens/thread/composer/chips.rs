//! The chips in the text: files, threads, skills and models, each one unit for the caret.

use gpui_kit::component::input::{InlineToken, InputContent};
use gpui_kit::*;
use ortres_client::provider_skills::{find_provider, text, user_invocable_skills};
use ortres_shared::inline_skills::InlineSkill;
use serde_json::Value;

use super::state::{BoxId, Composer};
use crate::ui::markdown::chips::{MarkdownChip, chip_labels, model_chips, skill_chips};

/// The chips of `text`, in order and without two that overlap.
pub(super) fn chips(text: &str, skills: &[InlineSkill]) -> Vec<MarkdownChip> {
    let mut found = chip_labels(text);
    found.extend(model_chips(text));
    found.extend(skill_chips(text, skills));
    found.sort_by_key(|chip| chip.start);
    let mut end = 0;
    found.retain(|chip| {
        let is_free = chip.start >= end && chip.start < chip.end;
        if is_free {
            end = chip.end;
        }
        is_free
    });
    found
}

impl Composer {
    fn inline_skills(&self, cx: &App) -> Vec<InlineSkill> {
        let (config, selection) = (self.config(cx), self.selection(cx));
        let catalog = config
            .as_deref()
            .zip(selection.as_ref())
            .and_then(|(config, held)| find_provider(config, text(held, "instanceId")?));
        let skills = catalog.map(user_invocable_skills).unwrap_or_default();
        let named = skills.into_iter().filter_map(|skill: &Value| {
            Some(InlineSkill {
                name: text(skill, "name")?.to_owned(),
                display_name: text(skill, "displayName").map(str::to_owned),
            })
        });
        named.collect()
    }

    pub fn show_chips(&mut self, id: &BoxId, cx: &mut Context<Self>) {
        let skills = self.inline_skills(cx);
        let Some(draft) = self.drafts.get(id) else {
            return;
        };
        let value = draft.text(cx);
        let mut content = InputContent::new(value.clone());
        for (index, chip) in chips(&value, &skills).into_iter().enumerate() {
            let range = chip.start..chip.end;
            let Some(source) = value.get(range.clone()) else {
                continue;
            };
            let token =
                InlineToken::new(format!("chip-{index}"), source.to_owned()).with_label(chip.label);
            match content.clone().with_token(range, token) {
                Ok(next) => content = next,
                Err(_) => continue,
            }
        }
        draft.input.update(cx, |input, cx| {
            if input.tokens() != content.tokens() {
                // Refused while the caret is inside a chip; the next key tries again.
                let _ = input.set_tokens(content, cx);
            }
        });
    }
}
