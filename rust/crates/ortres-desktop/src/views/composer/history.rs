//! ArrowUp and ArrowDown through the messages the user sent before, from
//! `navigatePromptHistory` in `apps/web/src/components/chat/composerCommandKey.ts`.

use eframe::egui::{Context, Key};
use ortres_client::store::{Row, ThreadProjection};
use ortres_shared::composer_context_references::collect_composer_context_references;
use ortres_shared::composer_prompt_history::{
    HistoryEntry, HistoryPosition, HistoryStep, push_history_entry, recallable_composer_prompt,
    step_prompt_history,
};
use serde_json::Value;

use super::backend::DraftKey;
use super::{Composer, editor, editor_id};

/// A recalled message the box still shows.
pub struct Recalled {
    pub key: DraftKey,
    pub position: HistoryPosition,
}

/// Whether the user typed it: `resolveUserMessagePresentation(message).attribution === null`.
fn is_typed(message: &Row) -> bool {
    let has = |key| message.get(key).is_some_and(|value| !value.is_null());
    let by_agent = message.str("createdBy") == Some("agent");
    let guest = message
        .get("context")
        .is_some_and(|context| context.get("guest").is_some());
    let id = message.str("messageId").unwrap_or_default();
    // Automations of older versions carry their task only in the text.
    let automation = id.starts_with("scheduled-task-message:")
        && message
            .str("text")
            .is_some_and(|text| text.starts_with("[Triggered by schedule task: "));
    !by_agent && !guest && !automation && !has("scheduledTaskId")
}

pub fn is_mention(record: &Value) -> bool {
    matches!(
        record.get("kind").and_then(Value::as_str),
        Some("thread" | "environment")
    )
}

/// `recallComposerMessage`
fn entry(message: &Row) -> HistoryEntry<Value> {
    let records = message
        .get("context")
        .and_then(|context| context.get("records")?.as_array());
    let mentions: Vec<&Value> = records
        .into_iter()
        .flatten()
        .filter(|record| is_mention(record))
        .collect();
    let named = |record: &Value, id: &str| record.get("contextId").is_some_and(|held| held == id);
    let text = message.str("text").unwrap_or_default();
    let prompt =
        recallable_composer_prompt(text, |id| mentions.iter().any(|record| named(record, id)));
    let references = collect_composer_context_references(&prompt);
    let records = mentions.into_iter().filter(|record| {
        references
            .iter()
            .any(|reference| named(record, &reference.context_id))
    });
    HistoryEntry {
        id: message.str("messageId").unwrap_or_default().to_owned(),
        records: records.cloned().collect(),
        prompt,
    }
}

fn entries(projection: &ThreadProjection) -> Vec<HistoryEntry<Value>> {
    let mut entries = Vec::new();
    for row in projection.visible_turn_items.iter() {
        if row.item.str("type") == Some("user_message") && is_typed(&row.item) {
            push_history_entry(&mut entries, entry(&row.item));
        }
    }
    entries
}

impl Composer {
    /// Whether an arrow may leave the text for the history. Cheap: it runs for every key.
    pub(super) fn can_recall(&self, key: &DraftKey) -> bool {
        if self.info().question_pending || self.editing().is_some() {
            return false;
        }
        let Some(draft) = self.drafts.get(key) else {
            return true;
        };
        let recalled = self.recalled.as_ref();
        draft.attachments.is_empty()
            && draft.preparing.is_empty()
            && draft.contexts.iter().all(is_mention)
            && (draft.text.is_empty()
                || recalled.is_some_and(|recalled| {
                    recalled.key == *key && recalled.position.recalled == draft.text
                }))
    }

    pub(super) fn recall(&mut self, ctx: &Context, key: &DraftKey, backward: bool) {
        if !self.step_history(ctx, key, backward) {
            self.router.give_back(if backward {
                Key::ArrowUp
            } else {
                Key::ArrowDown
            });
        }
    }

    /// Returns whether there was a message to recall.
    fn step_history(&mut self, ctx: &Context, key: &DraftKey, backward: bool) -> bool {
        let id = editor_id(key);
        let draft = self.drafts.entry(key.clone()).or_default();
        let galley = self.galley.as_deref();
        if !editor::caret_is_on_edge(ctx, id, &draft.text, galley, backward) {
            return false;
        }
        let seen = self.opened.as_ref().and_then(|opened| opened.seen.as_ref());
        let Some(projection) = seen.and_then(|state| state.projection.as_ref()) else {
            return false;
        };
        let position = self
            .recalled
            .as_ref()
            .filter(|recalled| recalled.key == *key)
            .map(|recalled| &recalled.position);
        let entries = entries(projection);
        let Some(step) = step_prompt_history(backward, &entries, position, &draft.text) else {
            return false;
        };
        let (text, contexts, entry_id) = match step {
            HistoryStep::Recall(entry) => {
                (entry.prompt.clone(), entry.records.clone(), Some(&entry.id))
            }
            HistoryStep::Clear => Default::default(),
        };
        self.recalled = entry_id.map(|entry_id| Recalled {
            key: key.clone(),
            position: HistoryPosition {
                entry_id: entry_id.clone(),
                recalled: text.clone(),
            },
        });
        let (end, caret) = (draft.text.len(), text.len());
        editor::replace(ctx, id, &mut draft.text, 0..end, &text, caret);
        draft.contexts = contexts;
        self.edited(key);
        true
    }
}
