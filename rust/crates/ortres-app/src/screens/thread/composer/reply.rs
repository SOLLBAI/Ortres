//! Replying to one response: the record the message carries and the card above the box
//! (`responseContextRecord` and the `reply-to` banner of `ChatComposer.tsx`).

use gpui_kit::assets::IconName;
use gpui_kit::*;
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
            title: copy::REPLYING_TO.into(),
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
