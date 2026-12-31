//! What the user has written in one box and not sent.

use std::sync::Arc;

use gpui_kit::component::input::TextareaState;
use gpui_kit::*;
use ortres_shared::composer_context_references::collect_composer_context_references;
use ortres_shared::js_text::js_trim;
use serde_json::Value;

/// Something the composer tells the user: a sentence, and more about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub is_error: bool,
    pub title: SharedString,
    pub detail: Option<SharedString>,
}

impl Notice {
    pub fn error(title: impl Into<SharedString>) -> Self {
        Self {
            is_error: true,
            title: title.into(),
            detail: None,
        }
    }

    pub fn info(title: impl Into<SharedString>) -> Self {
        Self {
            is_error: false,
            ..Self::error(title)
        }
    }

    pub fn detail(mut self, detail: impl Into<SharedString>) -> Self {
        self.detail = Some(detail.into());
        self
    }
}

#[derive(Clone)]
pub struct DraftAttachment {
    pub id: u64,
    pub is_image: bool,
    pub name: String,
    pub mime_type: String,
    pub bytes: Arc<Vec<u8>>,
    pub pasted_text: bool,
    /// Decoded by the window when it is drawn.
    pub preview: Option<Arc<Image>>,
    /// The `ChatAttachment` of a queued message; its file is on the server and `bytes` is empty.
    pub stored: Option<Value>,
}

impl DraftAttachment {
    pub fn size(&self) -> usize {
        let stored = self.stored.as_ref();
        let size = stored.and_then(|stored| stored.get("sizeBytes")?.as_u64());
        size.map_or(self.bytes.len(), |size| size as usize)
    }
}

fn context_id(record: &Value) -> Option<&str> {
    record.get("contextId")?.as_str()
}

/// The records that `text` refers to.
pub fn used_contexts(records: &[Value], text: &str) -> Vec<Value> {
    let references = collect_composer_context_references(text);
    let used = records.iter().filter(|record| {
        references
            .iter()
            .any(|reference| Some(&*reference.context_id) == context_id(record))
    });
    used.cloned().collect()
}

/// A message on its way to the server.
#[derive(Clone, Default)]
pub struct Outgoing {
    pub text: String,
    pub attachments: Vec<DraftAttachment>,
    pub contexts: Vec<Value>,
    pub fresh_session: bool,
    /// A command from the menu or a banner, which the box never held.
    pub command: Option<&'static str>,
    /// The response it answers, as a `response` context record.
    pub reply_to: Option<Value>,
    /// Waits in the queue behind the running turn, so the queue shows it meanwhile.
    pub queued: bool,
}

pub struct Draft {
    pub input: Entity<TextareaState>,
    pub attachments: Vec<DraftAttachment>,
    /// Files still being read, as `(id, name)`. They hold their place under the limit.
    pub preparing: Vec<(u64, String)>,
    /// A send that waits for `preparing`, and whether it uses the alternate action.
    pub held_send: Option<bool>,
    pub sending: Option<Outgoing>,
    /// The `ComposerContextRecord`s the text can refer to.
    pub contexts: Vec<Value>,
    /// The next message starts a provider session without the earlier ones.
    pub fresh_session: bool,
    /// The response the next message replies to.
    pub reply_to: Option<Value>,
    pub notice: Option<Notice>,
    pub(super) _typed: Subscription,
}

impl Draft {
    pub fn text(&self, cx: &App) -> SharedString {
        self.input.read(cx).value()
    }

    pub fn set_text(&self, text: impl Into<SharedString>, window: &mut Window, cx: &mut App) {
        let text = text.into();
        let end = text.len();
        self.input.update(cx, |input, cx| {
            input.set_value(text, window, cx);
            input.set_selected_range(end..end, cx);
        });
    }

    /// Writes over `range` and puts the caret at `caret`. The user can undo it.
    pub fn replace(
        &self,
        range: std::ops::Range<usize>,
        text: &str,
        caret: usize,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.input.update(cx, |input, cx| {
            input.set_selected_range(range, cx);
            input.replace(text.to_owned(), window, cx);
            input.set_selected_range(caret..caret, cx);
        });
    }

    pub fn is_blank(&self, cx: &App) -> bool {
        self.has_no_files() && js_trim(&self.text(cx)).is_empty()
    }

    pub fn has_no_files(&self) -> bool {
        self.attachments.is_empty() && self.preparing.is_empty()
    }

    /// Whether dropping the draft loses nothing.
    pub fn is_disposable(&self, cx: &App) -> bool {
        self.has_no_files()
            && self.sending.is_none()
            && self.notice.is_none()
            && !self.fresh_session
            && self.reply_to.is_none()
            && self.text(cx).is_empty()
    }

    pub fn add_context(&mut self, record: Value) {
        let id = context_id(&record);
        if !self.contexts.iter().any(|held| context_id(held) == id) {
            self.contexts.push(record);
        }
    }

    /// The records a message with this text carries.
    pub fn used_contexts(&self, text: &str) -> Vec<Value> {
        used_contexts(&self.contexts, text)
    }

    /// Takes the message out of the draft, leaving the box empty for the next one.
    pub fn start_sending(&mut self, window: &mut Window, cx: &mut App) -> Outgoing {
        let outgoing = Outgoing {
            text: self.text(cx).to_string(),
            attachments: std::mem::take(&mut self.attachments),
            contexts: std::mem::take(&mut self.contexts),
            fresh_session: std::mem::take(&mut self.fresh_session),
            command: None,
            reply_to: self.reply_to.take(),
            queued: false,
        };
        self.set_text("", window, cx);
        self.sending = Some(outgoing.clone());
        self.notice = None;
        outgoing
    }

    /// Puts a message that did not go out back, after anything typed since.
    pub fn restore_failed(&mut self, notice: Notice, window: &mut Window, cx: &mut App) {
        self.notice = Some(notice);
        let Some(mut failed) = self.sending.take() else {
            return;
        };
        let typed = self.text(cx);
        if js_trim(&typed).is_empty() {
            self.set_text(failed.text, window, cx);
        } else if !failed.text.is_empty() {
            self.set_text(format!("{typed}\n\n{}", failed.text), window, cx);
        }
        self.fresh_session |= failed.fresh_session;
        self.reply_to = self.reply_to.take().or(failed.reply_to);
        for record in failed.contexts {
            self.add_context(record);
        }
        failed.attachments.append(&mut self.attachments);
        self.attachments = failed.attachments;
    }
}
