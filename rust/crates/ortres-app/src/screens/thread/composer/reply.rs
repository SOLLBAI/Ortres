//! Replying to one response: the record the message carries and the card above the box
//! (`responseContextRecord` and the `reply-to` banner of `ChatComposer.tsx`).

use std::collections::HashMap;

use gpui_kit::assets::IconName;
use gpui_kit::*;
use ortres_client::store::ThreadProjection;
use ortres_shared::assistant_citations::{
    AssistantCitation, assistant_citation_label, create_assistant_text_selector,
};
use ortres_shared::composer_context_legacy::upgrade_legacy_context_message::sanitize_composer_context_label;
use ortres_shared::composer_context_references::to_kind_scoped_composer_context_id;
use serde_json::{Value, json};

use super::banner::{Banner, NoticeCard, Tone};
use super::state::{BoxId, Composer};
use super::strings as copy;
use crate::screens::thread::page::ThreadEvent;
use crate::ui::{Button, ButtonSize, ButtonVariant, IconButton};

/// `RESPONSE_OPENING_LENGTH`, in UTF-16 units.
const OPENING: usize = 300;
/// `RESPONSE_LABEL_MAX_CHARS`
const LABEL: usize = 64;

/// What a reply needs of the response it answers.
pub struct Response<'a> {
    pub environment_id: &'a str,
    pub thread_id: &'a str,
    pub message_id: &'a str,
    pub item_id: &'a str,
    pub text: &'a str,
}

/// `None` for a response without words.
pub fn record(response: &Response) -> Option<Value> {
    let text = response.text;
    let units: Vec<u16> = text.encode_utf16().collect();
    let count = |part: &str| part.encode_utf16().count();
    let start = units.len() - count(text.trim_start());
    let mut end = count(text.trim_end()).min(start + OPENING);
    // A pair is not cut in half.
    if end > 0 && (0xd800..=0xdbff).contains(units.get(end - 1)?) && end < units.len() {
        end -= 1;
    }
    let selector = create_assistant_text_selector(text, start, end)?;
    let mut units = 0;
    let head: String = selector
        .text
        .chars()
        .take_while(|letter| {
            units += letter.len_utf16();
            units <= LABEL
        })
        .collect();
    let citation = AssistantCitation {
        version: 1,
        environment_id: response.environment_id.to_owned(),
        thread_id: response.thread_id.to_owned(),
        message_id: response.message_id.to_owned(),
        text: selector.text,
        comment: None,
        start: selector.start as u64,
        end: selector.end as u64,
        prefix: selector.prefix,
        suffix: selector.suffix,
    };
    Some(json!({
        "version": 1,
        "kind": "response",
        "contextId": to_kind_scoped_composer_context_id("response", response.message_id),
        "label": sanitize_composer_context_label(&head, "response"),
        "citation": citation,
        "itemId": response.item_id,
    }))
}

/// A subagent the response answers, as the record names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Subagent {
    pub thread_id: String,
    /// Of a task that runs on a linked environment.
    pub environment_id: Option<String>,
    pub title: String,
}

/// `RESPONSE_SUBAGENTS`
const SUBAGENTS: usize = 20;

/// Adds the subagents the response answers to its record.
pub fn with_subagents(mut record: Value, subagents: &[Subagent]) -> Value {
    if subagents.is_empty() {
        return record;
    }
    let named = subagents.iter().take(SUBAGENTS).map(|child| {
        let mut entry = json!({
            "threadId": child.thread_id,
            "title": sanitize_composer_context_label(&child.title, "response"),
        });
        if let Some(environment) = &child.environment_id {
            entry["environmentId"] = json!(environment);
        }
        entry
    });
    record["subagents"] = named.collect();
    record
}

/// `readResponseSubagents`: the children whose results or messages the response of `item_id`
/// answers. `title_of` names a child thread that the projection does not.
pub fn answered_subagents(
    projection: &ThreadProjection,
    item_id: &str,
    title_of: impl Fn(&str) -> Option<String>,
) -> Vec<Subagent> {
    let items = &projection.visible_turn_items;
    let Some(at) = items.iter().position(|row| &*row.source_item_id == item_id) else {
        return Vec::new();
    };
    let is_input = |index: &usize| {
        let kind = items[*index].item.str("type");
        matches!(kind, Some("user_message" | "notification"))
    };
    let Some(last) = (0..at).rev().find(is_input) else {
        return Vec::new();
    };

    // By task, and by the thread of a child that runs here; the title may come later.
    let mut by_task: HashMap<&str, (Subagent, Option<&str>)> = HashMap::new();
    let mut local: HashMap<&str, Option<&str>> = HashMap::new();
    let listed = items
        .iter()
        .filter(|row| row.item.str("type") == Some("subagent"))
        .map(|row| (&row.item, "subagentId", None));
    let loaded = projection.subagents.iter();
    let loaded = loaded.map(|subagent| (subagent, "id", subagent.str("title")));
    for (row, key, title) in listed.chain(loaded) {
        let Some(task) = row.str(key) else {
            continue;
        };
        if let Some(thread) = row.str("childThreadId") {
            by_task.insert(task, (child_of(thread, None), title));
            local.insert(thread, title);
        } else if let Some(remote) = row.get("remoteChild")
            && let Some(thread) = remote["threadId"].as_str()
        {
            let child = child_of(thread, remote["environmentId"].as_str());
            by_task.insert(task, (child, title.or(remote["title"].as_str())));
        }
    }

    let mut answered: Vec<(Subagent, Option<&str>)> = Vec::new();
    for index in (0..=last).rev().take_while(is_input) {
        let item = &items[index].item;
        let is_notice = item.str("type") == Some("notification");
        let tasks = if is_notice {
            let source = item.get("source");
            // A notice names its child itself, so it counts when the task is not loaded.
            if let Some(thread) = source.and_then(|source| source["childThreadId"].as_str()) {
                let title = local.get(thread).copied().flatten();
                answered.push((child_of(thread, None), title));
            }
            source.and_then(|source| source.get("taskIds"))
        } else {
            let id = item.str("messageId");
            let message = projection.messages.iter().find(|row| Some(row.id()) == id);
            let done = message.and_then(|message| message.get("delegatedCompletion"));
            done.and_then(|done| done.get("taskIds"))
        };
        let tasks = tasks.and_then(Value::as_array).into_iter().flatten();
        let named = tasks.filter_map(|task| by_task.get(task.as_str()?));
        answered.extend(named.cloned());
        // A sender counts only as this thread's subagent: a child's first message comes from
        // its parent.
        if !is_notice
            && let Some(sender) = item.str("senderThreadId")
            && let Some(title) = local.get(sender)
        {
            answered.push((child_of(sender, None), *title));
        }
    }
    let mut found: Vec<(Subagent, Option<&str>)> = Vec::new();
    for (child, title) in answered {
        let is_new = !found.iter().any(|(held, _)| {
            held.thread_id == child.thread_id && held.environment_id == child.environment_id
        });
        if is_new {
            found.push((child, title));
        }
    }
    found
        .into_iter()
        .map(|(mut child, title)| {
            let named = title.map(str::trim).filter(|title| !title.is_empty());
            child.title = named
                .map(str::to_owned)
                .or_else(|| title_of(&child.thread_id))
                .map(|title| title.trim().to_owned())
                .filter(|title| !title.is_empty())
                .unwrap_or_else(|| "Agent".to_owned());
            child
        })
        .collect()
}

fn child_of(thread_id: &str, environment_id: Option<&str>) -> Subagent {
    Subagent {
        thread_id: thread_id.to_owned(),
        environment_id: environment_id.map(str::to_owned),
        title: String::new(),
    }
}

/// The title of the card above the box.
fn replying_title(record: &Value) -> SharedString {
    let named = record["subagents"].as_array().into_iter().flatten();
    let titles: Vec<&str> = named.filter_map(|child| child["title"].as_str()).collect();
    if titles.is_empty() {
        copy::REPLYING_TO.into()
    } else {
        format!("Replying to {}", titles.join(", ")).into()
    }
}

impl Composer {
    /// Makes the next message a reply. An open question owns the box, and its answer would not
    /// carry the reply.
    pub fn reply(&mut self, record: Value, window: &mut Window, cx: &mut Context<Self>) {
        if self.open_question().is_some() {
            return;
        }
        self.draft(&BoxId::Thread, window, cx).reply_to = Some(record);
        self.focus(window, cx);
        cx.notify();
    }

    pub(super) fn reply_card(&self, record: &Value, cx: &mut Context<Self>) -> Banner {
        let citation: Option<AssistantCitation> =
            serde_json::from_value(record["citation"].clone()).ok();
        let show = citation.map(|citation| {
            let label = assistant_citation_label(&citation);
            Button::new("reply-source")
                .label(label)
                .variant(ButtonVariant::GhostMuted)
                .size(ButtonSize::Xs)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(context) = this.context() {
                        let id = citation.message_id.clone();
                        context.update(cx, |_, cx| cx.emit(ThreadEvent::Reveal(id)));
                    }
                }))
                .into_any_element()
        });
        let cancel = IconButton::new("reply-cancel", IconName::X)
            .label(copy::CANCEL_REPLY)
            .tooltip(copy::CANCEL_REPLY)
            .variant(ButtonVariant::GhostMuted)
            .size(ButtonSize::IconXs)
            .on_click(cx.listener(|this, _, _, cx| {
                if let Some(draft) = this.drafts.get_mut(&BoxId::Thread) {
                    draft.reply_to = None;
                }
                cx.notify();
            }))
            .into_any_element();
        NoticeCard {
            id: "reply-to",
            icon: IconName::Reply,
            tone: Tone::Neutral,
            title: replying_title(record),
            description: None,
            actions: show.into_iter().chain([cancel]).collect(),
        }
        .banner(cx)
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn a_reply_quotes_the_start_of_the_response() {
        let text = format!("  Done. [See]\n{}", "x".repeat(400));
        let record = record(&Response {
            environment_id: "e",
            thread_id: "t",
            message_id: "m-1",
            item_id: "i",
            text: &text,
        })
        .unwrap();
        assert_eq!(record["contextId"], "response_m-1");
        assert_eq!(record["citation"]["text"].as_str().unwrap().len(), 300);
        assert!(record["label"].as_str().unwrap().starts_with("Done. See x"));
    }

    #[test]
    fn an_empty_response_cannot_be_quoted() {
        let response = Response {
            environment_id: "e",
            thread_id: "t",
            message_id: "m",
            item_id: "i",
            text: " \n ",
        };
        assert_eq!(record(&response), None);
    }
}
