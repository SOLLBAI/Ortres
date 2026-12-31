//! Prompts set aside for later, from `ComposerStashMenu.tsx`. They live as long as the app.

use gpui_kit::*;
use ortres_shared::js_text::js_trim;
use serde_json::Value;

use super::state::plain_words;
use super::strings as copy;
use crate::screens::thread::composer::draft::DraftAttachment;
use crate::screens::thread::composer::state::{BoxId, Composer, now_ms};

const SNIPPET_MAX_CHARS: usize = 90;

pub struct Stashed {
    pub id: u64,
    pub text: String,
    pub attachments: Vec<DraftAttachment>,
    contexts: Vec<Value>,
    fresh_session: bool,
    /// Milliseconds since 1970.
    pub at: i64,
}

/// `stashEntrySnippet`
pub fn snippet(entry: &Stashed) -> String {
    let words = plain_words(&entry.text);
    let words = words.split_whitespace().collect::<Vec<_>>().join(" ");
    if !words.is_empty() {
        let mut kept: String = words.chars().take(SNIPPET_MAX_CHARS).collect();
        if kept.len() < words.len() {
            kept.push('…');
        }
        return kept;
    }
    let count = entry.attachments.len();
    let images = entry
        .attachments
        .iter()
        .filter(|held| held.is_image)
        .count();
    let noun = match images {
        _ if count == 0 => return copy::EMPTY_PROMPT.to_owned(),
        0 => "file",
        images if images == count => "image",
        _ => "attachment",
    };
    let plural = if count == 1 { "" } else { "s" };
    format!("({count} {noun}{plural})")
}

impl Composer {
    /// Whether the thread's box holds something that can be set aside.
    pub fn can_stash(&self, cx: &App) -> bool {
        self.active_box() == BoxId::Thread
            && self.drafts.get(&BoxId::Thread).is_some_and(|draft| {
                draft.sending.is_none() && draft.preparing.is_empty() && !draft.is_blank(cx)
            })
    }

    pub fn stash(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_stash(cx) {
            return;
        }
        let draft = self.draft(&BoxId::Thread, window, cx);
        let text = draft.text(cx).to_string();
        let attachments = std::mem::take(&mut draft.attachments);
        let contexts = std::mem::take(&mut draft.contexts);
        let fresh_session = std::mem::take(&mut draft.fresh_session);
        draft.notice = None;
        draft.set_text("", window, cx);
        self.queue.next_stashed += 1;
        let entry = Stashed {
            id: self.queue.next_stashed,
            text,
            attachments,
            contexts,
            fresh_session,
            at: now_ms(),
        };
        self.queue.stash.insert(0, entry);
        self.edited(&BoxId::Thread, window, cx);
        self.focus(window, cx);
    }

    /// Puts a stashed prompt back. What the box holds is set aside in its place.
    pub fn restore_stashed(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.queue.stash.len() || self.active_box() != BoxId::Thread {
            return;
        }
        let entry = self.queue.stash.remove(index);
        let held = self.drafts.get(&BoxId::Thread);
        if held.is_some_and(|draft| !js_trim(&draft.text(cx)).is_empty() || !draft.has_no_files()) {
            self.stash(window, cx);
        }
        let draft = self.draft(&BoxId::Thread, window, cx);
        draft.set_text(entry.text, window, cx);
        draft.attachments = entry.attachments;
        draft.contexts = entry.contexts;
        draft.fresh_session = entry.fresh_session;
        self.close_popup(window, cx);
        self.edited(&BoxId::Thread, window, cx);
    }

    pub fn delete_stashed(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index < self.queue.stash.len() {
            self.queue.stash.remove(index);
        }
        if self.queue.stash.is_empty() {
            self.close_popup(window, cx);
        }
        cx.notify();
    }
}
