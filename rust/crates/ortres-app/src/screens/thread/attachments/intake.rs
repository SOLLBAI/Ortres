//! Pasted, dropped and picked content on its way into the draft, from
//! `useComposerAttachmentIntake.ts`.

use std::sync::Arc;

use gpui_kit::*;
use ortres_client::text_paste::{
    PastedTextDisposition, next_pasted_text_file_name, pasted_text_disposition,
    would_text_paste_exceed_limit,
};
use ortres_shared::composer_trigger::serialize_composer_file_link;
use serde_json::Value;

use super::prepare::{Prepared, Source, format_attachment_size, prepare};
use super::strings as copy;
use crate::data::LOCAL_ENVIRONMENT;
use crate::live::Live;
use crate::screens::thread::composer::draft::{DraftAttachment, Notice};
use crate::screens::thread::composer::state::{BoxId, Composer};
use crate::screens::thread::composer::submit::{MAX_INPUT_CHARS, capability};

const NO_ROOM: &str = "Make room for this message's attachments in the composer before rewinding.";
const STILL_PREPARING: &str = "Wait for attachments to finish preparing before rewinding.";

/// `PROVIDER_SEND_TURN_MAX_ATTACHMENTS`
const MAX_ATTACHMENTS: usize = 100;
/// `PROVIDER_SEND_TURN_MAX_FILE_BYTES`
const MAX_FILE_BYTES: u64 = 50 * 1024 * 1024;

pub(crate) fn image_format(mime_type: &str) -> Option<ImageFormat> {
    Some(match mime_type {
        "image/png" => ImageFormat::Png,
        "image/jpeg" => ImageFormat::Jpeg,
        "image/webp" => ImageFormat::Webp,
        "image/gif" => ImageFormat::Gif,
        _ => return None,
    })
}

fn clipboard_mime_type(format: ImageFormat) -> Option<&'static str> {
    Some(match format {
        ImageFormat::Png => "image/png",
        ImageFormat::Jpeg => "image/jpeg",
        ImageFormat::Webp => "image/webp",
        ImageFormat::Gif => "image/gif",
        _ => return None,
    })
}

impl Composer {
    /// Whether the box can take `count` files of a message that is rewound.
    pub fn room_for(&self, count: usize) -> Result<(), &'static str> {
        let Some(draft) = self.drafts.get(&BoxId::Thread) else {
            return Ok(());
        };
        if count > 0 && !draft.preparing.is_empty() {
            return Err(STILL_PREPARING);
        }
        if draft.attachments.len() + count > MAX_ATTACHMENTS {
            return Err(NO_ROOM);
        }
        Ok(())
    }

    /// The largest file the server takes; `None` when it takes images only.
    fn file_limit(&self, cx: &App) -> Option<u64> {
        let config = self.config(cx);
        let files = capability(config.as_deref(), "fileAttachments")?;
        let limit = files.get("maxUploadBytes").and_then(Value::as_u64)?;
        Some(limit.min(MAX_FILE_BYTES))
    }

    /// Starts reading files. Each holds a place under the limit from now on.
    pub fn attach_files(
        &mut self,
        sources: Vec<Source>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let limit = self.file_limit(cx);
        let id = self.active_box();
        for source in sources {
            self.next_attachment += 1;
            let number = self.next_attachment;
            let draft = self.draft(&id, window, cx);
            if draft.attachments.len() + draft.preparing.len() >= MAX_ATTACHMENTS {
                let words = format!("You can attach up to {MAX_ATTACHMENTS} files per message.");
                draft.notice = Some(Notice::error(words));
                break;
            }
            draft.preparing.push((number, source.name()));
            let read = cx.background_spawn(async move { prepare(source, limit) });
            let id = id.clone();
            cx.spawn_in(window, async move |this, cx| {
                let result = read.await;
                let _ = this.update_in(cx, |this, window, cx| {
                    this.take_prepared(&id, number, result, window, cx);
                });
            })
            .detach();
        }
        cx.notify();
    }

    fn take_prepared(
        &mut self,
        id: &BoxId,
        number: u64,
        result: Result<Prepared, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = self.drafts.get_mut(id) else {
            return;
        };
        // Removed while it was being read.
        let Some(place) = draft.preparing.iter().position(|(held, _)| *held == number) else {
            return;
        };
        draft.preparing.remove(place);
        cx.notify();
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
                    let format = image_format(&prepared.mime_type);
                    let preview = format
                        .map(|format| Arc::new(Image::from_bytes(format, prepared.bytes.clone())));
                    draft.attachments.push(DraftAttachment {
                        id: number,
                        is_image: prepared.is_image,
                        name: prepared.name,
                        mime_type: prepared.mime_type,
                        bytes: Arc::new(prepared.bytes),
                        pasted_text: prepared.pasted_text,
                        preview,
                        stored: None,
                    });
                }
            }
            Err(words) => {
                draft.notice = Some(Notice::error(words));
                draft.held_send = None;
            }
        }
        if draft.preparing.is_empty()
            && let Some(alternate) = draft.held_send.take()
            && self.active_box() == *id
        {
            self.submit(alternate, window, cx);
        }
    }

    pub fn remove_attachment(&mut self, number: u64, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.active_box();
        let draft = self.draft(&id, window, cx);
        draft.attachments.retain(|held| held.id != number);
        draft.preparing.retain(|(held, _)| *held != number);
        draft.held_send = None;
        cx.notify();
    }

    pub fn drop_files(
        &mut self,
        paths: &[std::path::PathBuf],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut files = Vec::new();
        for path in paths {
            if !path.is_dir() {
                files.push(Source::Path(path.clone()));
            } else if self.is_local(cx) {
                let link = serialize_composer_file_link(&path.to_string_lossy()) + " ";
                self.insert(&link, window, cx);
            } else {
                self.report(Notice::error(copy::LOCAL_FOLDERS), window, cx);
            }
        }
        self.attach_files(files, window, cx);
        self.focus(window, cx);
    }

    /// Whether the server runs on this computer and sees the same files.
    fn is_local(&self, cx: &App) -> bool {
        let data = Live::get(cx).and_then(Live::data);
        data.and_then(|data| data.environment(None).ok())
            .is_some_and(|environment| environment.id() == LOCAL_ENVIRONMENT)
    }

    /// The system's own dialog for picking files.
    pub fn pick_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(copy::ATTACH.into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.drop_files(&paths, window, cx);
            });
        })
        .detach();
    }

    /// Takes what the text field should not paste itself: files, images, and text over the web
    /// app's threshold, which becomes a file. Returns whether it did.
    pub fn paste(
        &mut self,
        item: &ClipboardItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut sources = Vec::new();
        for entry in item.entries() {
            match entry {
                ClipboardEntry::ExternalPaths(paths) => {
                    let paths = paths.paths().to_vec();
                    self.drop_files(&paths, window, cx);
                    return true;
                }
                ClipboardEntry::Image(image) => {
                    if let Some(mime_type) = clipboard_mime_type(image.format) {
                        sources.push(Source::Image {
                            mime_type,
                            bytes: image.bytes.clone(),
                        });
                    }
                }
                ClipboardEntry::String(_) => {}
            }
        }
        match item.text() {
            Some(text) if !text.is_empty() => self.paste_text(text, window, cx),
            _ if !sources.is_empty() => {
                self.attach_files(sources, window, cx);
                true
            }
            _ => false,
        }
    }

    fn paste_text(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let limit = self.file_limit(cx);
        let id = self.active_box();
        let draft = self.draft(&id, window, cx);
        let held = draft.text(cx);
        let range = draft.input.read(cx).selected_range();
        let length = |text: &str| text.encode_utf16().count() as i64;
        let would_exceed = would_text_paste_exceed_limit(
            length(&held),
            length(&held[..range.start]),
            length(&held[..range.end]),
            length(&text),
            MAX_INPUT_CHARS as i64,
        );
        if pasted_text_disposition(&text, true, false, would_exceed)
            == PastedTextDisposition::Inline
        {
            return false;
        }
        let has_slot = draft.attachments.len() + draft.preparing.len() < MAX_ATTACHMENTS;
        let refusal = match limit.filter(|_| has_slot) {
            None => Some(Notice::error(copy::PASTE_NO_ROOM).detail(copy::PASTE_NO_ROOM_DETAIL)),
            Some(limit) if text.len() as u64 > limit => {
                Some(Notice::error(copy::PASTE_TOO_LARGE).detail(copy::PASTE_TOO_LARGE_DETAIL))
            }
            Some(_) => None,
        };
        if let Some(refusal) = refusal {
            if would_exceed {
                draft.notice = Some(refusal);
                cx.notify();
            }
            // Text that still fits is pasted as text.
            return would_exceed;
        }
        let names = draft.attachments.iter().map(|held| held.name.as_str());
        let reading = draft.preparing.iter().map(|(_, name)| name.as_str());
        let name = next_pasted_text_file_name(&names.chain(reading).collect::<Vec<_>>());
        draft.notice = Some(
            Notice::info(format!("Large paste attached as {name}"))
                .detail(format_attachment_size(text.len())),
        );
        self.attach_files(vec![Source::PastedText { name, text }], window, cx);
        true
    }
}
