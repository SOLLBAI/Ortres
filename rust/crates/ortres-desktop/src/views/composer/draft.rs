//! What the user has written for a thread and not sent.

use std::sync::Arc;

use eframe::egui::TextureHandle;
use ortres_shared::js_text::js_trim;

use crate::i18n::I18n;

/// Something the composer tells the user, translated when drawn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub is_error: bool,
    parts: Vec<Part>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Part {
    message: String,
    /// Text the user or server chose goes last, so a placeholder inside it stays as it is.
    vars: Vec<(&'static str, String)>,
}

impl Notice {
    pub fn error(message: impl Into<String>) -> Self {
        Self {
            is_error: true,
            parts: Vec::new(),
        }
        .then(message)
    }

    pub fn info(message: impl Into<String>) -> Self {
        Self {
            is_error: false,
            ..Self::error(message)
        }
    }

    /// A second sentence.
    pub fn then(mut self, message: impl Into<String>) -> Self {
        self.parts.push(Part {
            message: message.into(),
            vars: Vec::new(),
        });
        self
    }

    /// Fills `{name}` in the last sentence.
    pub fn var(mut self, name: &'static str, value: impl Into<String>) -> Self {
        if let Some(part) = self.parts.last_mut() {
            part.vars.push((name, value.into()));
        }
        self
    }

    pub fn text(&self, i18n: &I18n) -> String {
        let sentences: Vec<String> = self
            .parts
            .iter()
            .map(|part| {
                // The web app's messages are ICU, where '' is an apostrophe.
                let mut text = i18n.t(&part.message).replace("''", "'");
                for (name, value) in &part.vars {
                    text = text.replace(&format!("{{{name}}}"), value);
                }
                text
            })
            .collect();
        sentences.join("\n")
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
    pub thumbnail: Option<TextureHandle>,
}

/// A message on its way to the server.
#[derive(Clone, Default)]
pub struct Outgoing {
    pub text: String,
    pub attachments: Vec<DraftAttachment>,
}

#[derive(Default)]
pub struct Draft {
    pub text: String,
    pub attachments: Vec<DraftAttachment>,
    /// Files still being read, as `(id, name)`. They hold their place under the limit.
    pub preparing: Vec<(u64, String)>,
    /// A send that waits for `preparing`, and whether it uses the alternate action.
    pub held_send: Option<bool>,
    pub sending: Option<Outgoing>,
    pub notice: Option<Notice>,
}

impl Draft {
    pub fn is_blank(&self) -> bool {
        js_trim(&self.text).is_empty() && self.attachments.is_empty() && self.preparing.is_empty()
    }

    /// Whether leaving the thread loses nothing.
    pub fn is_disposable(&self) -> bool {
        self.text.is_empty()
            && self.attachments.is_empty()
            && self.preparing.is_empty()
            && self.sending.is_none()
            && self.notice.is_none()
    }

    /// Takes the message out of the draft, leaving the box empty for the next one.
    pub fn start_sending(&mut self) -> Outgoing {
        let outgoing = Outgoing {
            text: std::mem::take(&mut self.text),
            attachments: std::mem::take(&mut self.attachments),
        };
        self.sending = Some(outgoing.clone());
        self.notice = None;
        outgoing
    }

    /// Puts a message that did not go out back, after anything typed since.
    pub fn restore_failed(&mut self, notice: Notice) {
        self.notice = Some(notice);
        let Some(mut failed) = self.sending.take() else {
            return;
        };
        self.text = if js_trim(&self.text).is_empty() {
            failed.text
        } else if failed.text.is_empty() {
            std::mem::take(&mut self.text)
        } else {
            format!("{}\n\n{}", self.text, failed.text)
        };
        failed.attachments.append(&mut self.attachments);
        self.attachments = failed.attachments;
    }
}
