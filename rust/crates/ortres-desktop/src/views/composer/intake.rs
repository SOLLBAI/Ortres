//! Pasted and dropped content on its way into the draft.

use std::path::Path;
use std::sync::Arc;

use eframe::egui::{Context, TextureOptions};
use ortres_client::text_paste::{
    PastedTextDisposition, next_pasted_text_file_name, pasted_text_disposition,
    would_text_paste_exceed_limit,
};
use ortres_shared::composer_trigger::serialize_composer_file_link;

use super::attachments::{self, MAX_ATTACHMENTS, Source};
use super::backend::{Backend, DraftKey, Reply, not_connected};
use super::draft::{DraftAttachment, Notice};
use super::{Composer, MAX_INPUT_CHARS, editor, editor_id, file_limit, utf16_len};

/// How long the clipboard may take to answer Ctrl+Shift+V. An empty one never does, and the
/// next ordinary paste must not stay inline for it.
const INLINE_PASTE_SECONDS: f64 = 2.0;

impl Composer {
    pub(super) fn take_prepared(
        &mut self,
        ctx: &Context,
        key: DraftKey,
        id: u64,
        result: Result<attachments::Prepared, Notice>,
        backend: Option<&dyn Backend>,
    ) {
        let draft = self.drafts.entry(key.clone()).or_default();
        // Removed while it was being read.
        let Some(place) = draft.preparing.iter().position(|(held, _)| *held == id) else {
            return;
        };
        draft.preparing.remove(place);
        match result {
            Ok(prepared) => {
                let repeated = prepared.is_image
                    && draft.attachments.iter().any(|held| {
                        held.is_image
                            && held.name == prepared.name
                            && held.mime_type == prepared.mime_type
                            && *held.bytes == prepared.bytes
                    });
                if !repeated {
                    let thumbnail = prepared.thumbnail.map(|image| {
                        ctx.load_texture(&prepared.name, image, TextureOptions::LINEAR)
                    });
                    draft.attachments.push(DraftAttachment {
                        id,
                        is_image: prepared.is_image,
                        name: prepared.name,
                        mime_type: prepared.mime_type,
                        bytes: Arc::new(prepared.bytes),
                        pasted_text: prepared.pasted_text,
                        thumbnail,
                    });
                }
            }
            Err(notice) => {
                draft.notice = Some(notice);
                draft.held_send = None;
            }
        }
        if draft.preparing.is_empty()
            && let Some(alternate) = draft.held_send.take()
        {
            self.submit(ctx, &key, alternate, backend);
        }
    }

    /// Starts reading files. Each holds a place under the limit from now on.
    pub(super) fn attach(
        &mut self,
        ctx: &Context,
        key: &DraftKey,
        sources: Vec<(String, Source)>,
        backend: Option<&dyn Backend>,
    ) {
        let mailbox = self.mailbox(ctx);
        let draft = self.drafts.entry(key.clone()).or_default();
        let Some(backend) = backend else {
            draft.notice = Some(not_connected());
            return;
        };
        let limit = file_limit(backend.config().as_deref());
        for (name, source) in sources {
            if draft.attachments.len() + draft.preparing.len() >= MAX_ATTACHMENTS {
                draft.notice = Some(
                    Notice::error("You can attach up to {max} files per message.")
                        .var("max", MAX_ATTACHMENTS.to_string()),
                );
                return;
            }
            self.next_attachment += 1;
            let id = self.next_attachment;
            draft.preparing.push((id, name));
            let (key, mailbox) = (key.clone(), mailbox.clone());
            let decoding = Arc::clone(&self.decoding);
            backend.run_blocking(Box::new(move || {
                let result = {
                    let _one_at_a_time = decoding
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    attachments::prepare(source, limit)
                };
                mailbox.post(Reply::Prepared { key, id, result });
            }));
        }
    }

    pub(super) fn take_dropped_files(
        &mut self,
        ctx: &Context,
        key: &DraftKey,
        backend: Option<&dyn Backend>,
    ) {
        let dropped = ctx.input_mut(|input| std::mem::take(&mut input.raw.dropped_files));
        let mut files = Vec::new();
        for file in dropped {
            let path: &Path = file.path();
            if !path.is_dir() {
                files.push((attachments::file_name(path), Source::Path(path.to_owned())));
            } else if backend.is_some_and(Backend::is_local) {
                let link = serialize_composer_file_link(&path.to_string_lossy()) + " ";
                self.insert(ctx, key, &link);
            } else {
                self.drafts.entry(key.clone()).or_default().notice = Some(Notice::error(
                    "Folders can only be referenced on a server running on this computer",
                ));
            }
        }
        if !files.is_empty() {
            self.attach(ctx, key, files, backend);
        }
    }

    /// Text over the web app's threshold becomes a file instead.
    pub(super) fn paste_text(
        &mut self,
        ctx: &Context,
        key: &DraftKey,
        text: String,
        backend: Option<&dyn Backend>,
    ) {
        let now = ctx.input(|input| input.time);
        let asked_at = self.paste_inline.take();
        let bypass = asked_at.is_some_and(|asked_at| now - asked_at < INLINE_PASTE_SECONDS);
        let draft = self.drafts.entry(key.clone()).or_default();
        let range = editor::selection(ctx, editor_id(key), &draft.text);
        let offset = |byte: usize| utf16_len(&draft.text[..byte]) as i64;
        let would_exceed = would_text_paste_exceed_limit(
            utf16_len(&draft.text) as i64,
            offset(range.start),
            offset(range.end),
            utf16_len(&text) as i64,
            MAX_INPUT_CHARS as i64,
        );
        if pasted_text_disposition(&text, true, bypass, would_exceed)
            == PastedTextDisposition::Inline
        {
            return self.insert(ctx, key, &text);
        }
        let has_slot = draft.attachments.len() + draft.preparing.len() < MAX_ATTACHMENTS;
        let limit = backend
            .filter(|_| has_slot)
            .and_then(|backend| file_limit(backend.config().as_deref()));
        let refusal = match limit {
            None => Some(
                Notice::error("Pasted text is too large for this message")
                    .then("Remove some text or an attachment, then paste again."),
            ),
            Some(limit) if text.len() as u64 > limit => Some(
                Notice::error("Pasted text is too large to attach")
                    .then("Reduce the clipboard contents or save a smaller excerpt as a file."),
            ),
            Some(_) => None,
        };
        if let Some(refusal) = refusal {
            if would_exceed {
                draft.notice = Some(refusal);
            } else {
                self.insert(ctx, key, &text);
            }
            return;
        }
        let names: Vec<&str> = draft
            .attachments
            .iter()
            .map(|held| held.name.as_str())
            .chain(draft.preparing.iter().map(|(_, name)| name.as_str()))
            .collect();
        let name = next_pasted_text_file_name(&names);
        let shortcut = if cfg!(target_os = "macos") {
            "⌘⇧V"
        } else {
            "Ctrl+Shift+V"
        };
        draft.notice = Some(
            Notice::info("Large paste attached as {name}")
                .var("name", name.as_str())
                .then("{size} · Use {shortcut} to keep a large paste inline.")
                .var("size", attachments::format_attachment_size(text.len()))
                .var("shortcut", shortcut),
        );
        let source = Source::PastedText {
            name: name.clone(),
            text,
        };
        self.attach(ctx, key, vec![(name, source)], backend);
    }
}
