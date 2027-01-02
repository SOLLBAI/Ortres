//! ArrowUp and ArrowDown through the messages the user sent before, from
//! `navigatePromptHistory` in `composerCommandKey.ts`.

use std::sync::Arc;

use gpui_kit::*;
use ortres_client::store::{Row, ThreadProjection};
use ortres_shared::composer_context_references::collect_composer_context_references;
use ortres_shared::composer_prompt_history::{
    HistoryEntry, HistoryPosition, HistoryStep, push_history_entry, recallable_composer_prompt,
    step_prompt_history,
};
use serde_json::Value;

use super::draft::DraftAttachment;
use super::state::{BoxId, Composer};
use crate::screens::thread::attachments::intake::image_format;
use ortres_shared::composer_context_legacy::upgrade_legacy_context_message::format_composer_context_reference;
use ortres_shared::composer_prompt_history::rewindable_composer_prompt;
use ortres_shared::js_text::js_trim;

/// The recalled message the box still shows.
pub struct Recalled(HistoryPosition);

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

/// `rewindComposerMessage`: the prompt and every record a rewound message carried.
fn rewind_entry(message: &Row) -> (HistoryEntry<Value>, Option<Value>) {
    let all: Vec<Value> = message
        .get("context")
        .and_then(|context| context.get("records")?.as_array())
        .cloned()
        .unwrap_or_default();
    let text = message.str("text").unwrap_or_default();
    let mut prompt = rewindable_composer_prompt(text);
    let response = all
        .iter()
        .find(|record| {
            record["kind"] == "response"
                && collect_composer_context_references(&prompt)
                    .iter()
                    .any(|reference| {
                        Some(reference.context_id.as_str()) == record["contextId"].as_str()
                    })
        })
        .cloned();
    if let Some(reply) = &response {
        let id = reply["contextId"].as_str().unwrap_or_default();
        for reference in collect_composer_context_references(&prompt)
            .into_iter()
            .rev()
        {
            if reference.context_id != id {
                continue;
            }
            let start = if reference.range.start > 0
                && prompt.as_bytes().get(reference.range.start - 1) == Some(&b' ')
            {
                reference.range.start - 1
            } else {
                reference.range.start
            };
            let end = if prompt.as_bytes().get(reference.range.end) == Some(&b' ') {
                reference.range.end + 1
            } else {
                reference.range.end
            };
            prompt.replace_range(start..end, "");
        }
    }
    let records: Vec<Value> = all
        .into_iter()
        .filter(|record| record["kind"] != "response")
        .collect();
    let mut referenced: Vec<String> = collect_composer_context_references(&prompt)
        .into_iter()
        .map(|reference| reference.context_id)
        .collect();
    for record in &records {
        let kind = record["kind"].as_str().unwrap_or_default();
        if matches!(kind, "image" | "file") {
            continue;
        }
        let Some(id) = record["contextId"].as_str() else {
            continue;
        };
        if referenced.iter().any(|held| held == id) {
            continue;
        }
        if !prompt.is_empty() && !prompt.ends_with(char::is_whitespace) {
            prompt.push(' ');
        }
        prompt.push_str(&format_composer_context_reference(record));
        prompt.push(' ');
        referenced.push(id.to_owned());
    }
    (
        HistoryEntry {
            id: message.str("messageId").unwrap_or_default().to_owned(),
            prompt: js_trim(&prompt).to_owned(),
            records,
        },
        response,
    )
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
    /// Puts a message that was rewound back into the box, after what is written there.
    pub fn restore_rewound(
        &mut self,
        message: &Row,
        files: Vec<(Value, Vec<u8>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (restored, reply) = rewind_entry(message);
        let mut number = self.next_attachment;
        let files: Vec<DraftAttachment> = files
            .into_iter()
            .map(|(file, bytes)| {
                number += 1;
                let word = |key: &str| file[key].as_str().unwrap_or_default().to_owned();
                let mime_type = word("mimeType");
                let preview = image_format(&mime_type)
                    .map(|format| Arc::new(Image::from_bytes(format, bytes.clone())));
                DraftAttachment {
                    id: number,
                    is_image: word("type") == "image",
                    name: word("name"),
                    mime_type,
                    bytes: Arc::new(bytes),
                    pasted_text: false,
                    preview,
                    stored: None,
                }
            })
            .collect();
        self.next_attachment = number;
        let draft = self.draft(&BoxId::Thread, window, cx);
        let held = draft.text(cx);
        let text = if held.trim().is_empty() {
            restored.prompt
        } else {
            format!("{held}\n\n{}", restored.prompt)
        };
        for record in restored.records {
            draft.add_context(record);
        }
        if draft.reply_to.is_none() {
            draft.reply_to = reply;
        }
        draft.attachments.extend(files);
        draft.set_text(text, window, cx);
        self.edited(&BoxId::Thread, window, cx);
        // Without a page there is no box to type in, and the keys stay where they are.
        if self.context().is_some() {
            self.focus(window, cx);
        }
    }

    /// Whether an arrow may leave the text for the history.
    fn can_recall(&self, cx: &App) -> bool {
        let Some(draft) = self.drafts.get(&BoxId::Thread) else {
            return false;
        };
        let text = draft.text(cx);
        self.active_box() == BoxId::Thread
            && draft.has_no_files()
            && draft.contexts.iter().all(is_mention)
            && (text.is_empty()
                || (self.recalled.as_ref())
                    .is_some_and(|Recalled(position)| *position.recalled == *text))
    }

    /// Returns whether there was a message to recall.
    pub fn recall(&mut self, backward: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.can_recall(cx) {
            return false;
        }
        let Some(draft) = self.drafts.get(&BoxId::Thread) else {
            return false;
        };
        let text = draft.text(cx);
        let caret = draft.input.read(cx).cursor();
        let between = if backward {
            &text[..caret]
        } else {
            &text[caret..]
        };
        let seen = self.seen.as_ref();
        let Some(projection) = seen.and_then(|state| state.projection.as_ref()) else {
            return false;
        };
        if between.contains('\n') {
            return false;
        }
        let entries = entries(projection);
        let position = self.recalled.as_ref().map(|Recalled(position)| position);
        let Some(step) = step_prompt_history(backward, &entries, position, &text) else {
            return false;
        };
        let (next, contexts, entry_id) = match step {
            HistoryStep::Recall(entry) => {
                (entry.prompt.clone(), entry.records.clone(), Some(&entry.id))
            }
            HistoryStep::Clear => Default::default(),
        };
        self.recalled = entry_id.map(|entry_id| {
            Recalled(HistoryPosition {
                entry_id: entry_id.clone(),
                recalled: next.clone(),
            })
        });
        draft.replace(0..text.len(), &next, next.len(), window, cx);
        if let Some(draft) = self.drafts.get_mut(&BoxId::Thread) {
            draft.contexts = contexts;
        }
        self.edited(&BoxId::Thread, window, cx);
        true
    }
}
