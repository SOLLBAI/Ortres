//! The messages that wait for their turn: sending one now, removing it, and rewriting it in the
//! box, from `QueuedRunsControl.tsx` and `useQueuedRunEdit.ts`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui_kit::*;
use ortres_client::thread_commands::{EditQueued, QueuedAction};
use ortres_client::thread_workflows::QueuedRun;
use ortres_shared::assistant_citations::assistant_citations_to_plain_text;
use ortres_shared::composer_context_references::{
    collect_composer_context_references, composer_context_references_to_labels,
    is_attachment_only_bootstrap_prompt, restore_attachment_only_bootstrap_prompt,
    strip_attachment_only_bootstrap_prompt,
};
use ortres_shared::composer_inline_tokens::composer_file_links_to_plain_text;
use ortres_shared::js_text::js_trim;
use serde_json::Value;

use super::strings as copy;
use crate::screens::thread::composer::draft::{Draft, DraftAttachment, Notice, used_contexts};
use crate::screens::thread::composer::history::is_mention;
use crate::screens::thread::composer::send::{SendError, upload_all};
use crate::screens::thread::composer::state::{BoxId, Composer};
use crate::screens::thread::composer::submit::length_notice;
use crate::screens::thread::timeline::images::Picture;

#[derive(Default)]
pub struct Queue {
    pub editing: Option<Editing>,
    /// The run a command is on its way for.
    pub(super) busy: Option<String>,
    pub(super) show_all: bool,
    /// The messages of agents and automations that are open, by run.
    pub(super) open: HashSet<String>,
    /// The pictures of queued messages, by attachment.
    pub(super) pictures: HashMap<String, Picture>,
}

/// A queued message open in the box. Its text is a draft of its own, so the thread's stays.
pub struct Editing {
    pub run_id: String,
    original_text: String,
    original_attachments: usize,
    /// The records the box does not show, sent back as they were.
    context: Vec<Value>,
    /// Only for a message that does not follow the thread's model.
    model_selection: Option<Value>,
    saving: Option<Saving>,
}

/// What was sent, to see whether the user kept writing.
struct Saving {
    text: String,
    attachments: Vec<u64>,
    then_send: bool,
}

impl Editing {
    pub fn is_saving(&self) -> bool {
        self.saving.is_some()
    }

    fn is_changed(&self, draft: &Draft, cx: &App) -> bool {
        *draft.text(cx) != *self.original_text
            || draft.attachments.len() != self.original_attachments
            || draft.attachments.iter().any(|held| held.stored.is_none())
            || !draft.preparing.is_empty()
    }
}

/// The words of a prompt, without the marks of links and references.
pub fn plain_words(text: &str) -> String {
    if is_attachment_only_bootstrap_prompt(text) {
        return String::new();
    }
    let text = composer_context_references_to_labels(text);
    let text = assistant_citations_to_plain_text(&composer_file_links_to_plain_text(&text));
    js_trim(&text).to_owned()
}

fn stored_attachment(id: u64, stored: &Value) -> DraftAttachment {
    let field = |key| stored.get(key).and_then(Value::as_str).unwrap_or_default();
    DraftAttachment {
        id,
        is_image: field("type") == "image",
        name: field("name").to_owned(),
        mime_type: field("mimeType").to_owned(),
        bytes: Arc::default(),
        pasted_text: false,
        preview: None,
        stored: Some(stored.clone()),
    }
}

/// The message `run_id` has to stand before so that it gets the place `to`; `None` for a move
/// that changes nothing, `Some(None)` for the end.
pub(super) fn before_after_move<'a>(
    ids: &[&'a str],
    run_id: &str,
    to: usize,
) -> Option<Option<&'a str>> {
    let from = ids.iter().position(|id| *id == run_id)?;
    if to >= ids.len() || to == from {
        return None;
    }
    let others: Vec<&str> = ids.iter().copied().filter(|id| *id != run_id).collect();
    Some(others.get(to).copied())
}

/// Without the links to files that stay with the queued message.
pub(super) fn without_file_references(text: &str) -> String {
    let mut kept = text.to_owned();
    for reference in collect_composer_context_references(text).into_iter().rev() {
        if matches!(&*reference.kind, "image" | "file") {
            kept.replace_range(reference.range, "");
        }
    }
    kept
}

impl Composer {
    pub(super) fn queued_run(&self, run_id: &str) -> Option<&QueuedRun> {
        let mut runs = self.info.queue.runs.iter();
        runs.find(|run| run.run_id == run_id)
    }

    pub fn send_queued(&mut self, run_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let queue = &self.info.queue;
        if !self
            .queued_run(run_id)
            .is_some_and(|run| queue.can_send(run))
        {
            return;
        }
        let action = match &queue.active_run {
            _ if queue.can_send_now => QueuedAction::Start,
            Some(target) => QueuedAction::Promote {
                target_run_id: target.clone(),
            },
            None => return,
        };
        self.act_on_queued(run_id, action, copy::SEND_FAILED, window, cx);
    }

    pub(super) fn act_on_queued(
        &mut self,
        run_id: &str,
        action: QueuedAction,
        failure: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(thread_id) = self.thread_id().map(str::to_owned) else {
            return;
        };
        if self.queue.busy.is_some() {
            return;
        }
        if let Some(refusal) = self.refusal(cx) {
            self.report(refusal, window, cx);
            return;
        }
        let run_id = run_id.to_owned();
        self.queue.busy = Some(run_id.clone());
        cx.notify();
        self.ask(
            cx,
            |data| async move {
                let commands = data.thread_commands()?;
                Ok(commands.queued(&thread_id, &run_id, &action).await?)
            },
            move |this, result, window, cx| {
                this.queue.busy = None;
                if let Err(error) = result {
                    let notice = Notice::error(failure).detail(error.to_string());
                    this.report(notice, window, cx);
                }
                cx.notify();
            },
        );
    }

    /// Moves a queued message to the place `to` of the list.
    pub fn move_queued(
        &mut self,
        run_id: &str,
        to: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ids: Vec<&str> = (self.info.queue.runs.iter())
            .map(|run| &*run.run_id)
            .collect();
        let Some(before) = before_after_move(&ids, run_id, to) else {
            return;
        };
        let action = QueuedAction::Reorder {
            before_run_id: before.map(str::to_owned),
        };
        self.act_on_queued(run_id, action, copy::MOVE_FAILED, window, cx);
    }

    /// Whether the queue's messages can be opened in the box.
    pub(super) fn can_edit_queued(&self) -> bool {
        !self.info.question_pending && self.queue.editing.is_none() && self.queue.busy.is_none()
    }

    pub fn edit_queued(&mut self, run_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_edit_queued() {
            return;
        }
        let info = Arc::clone(&self.info);
        let run = info.queue.runs.iter().find(|run| run.run_id == run_id);
        let run = run.filter(|run| !run.is_from_guest());
        let Some((run, message)) = run.and_then(|run| Some((run, run.message.as_ref()?))) else {
            return;
        };
        let text = strip_attachment_only_bootstrap_prompt(message.str("text").unwrap_or_default());
        let records = message
            .get("context")
            .and_then(|context| context.get("records")?.as_array());
        let (mentions, others) = records
            .into_iter()
            .flatten()
            .cloned()
            .partition::<Vec<Value>, _>(is_mention);
        let first = self.next_attachment + 1;
        let attachments: Vec<DraftAttachment> = (first..)
            .zip(run.attachments())
            .map(|(id, stored)| stored_attachment(id, stored))
            .collect();
        self.next_attachment += attachments.len() as u64;
        let follows = message.get("followsThreadSelection") == Some(&Value::Bool(true));
        self.queue.editing = Some(Editing {
            run_id: run_id.to_owned(),
            original_text: text.to_owned(),
            original_attachments: attachments.len(),
            context: others,
            model_selection: run.model_selection.clone().filter(|_| !follows),
            saving: None,
        });
        self.drafts.remove(&BoxId::Queued);
        let draft = self.draft(&BoxId::Queued, window, cx);
        draft.set_text(text.to_owned(), window, cx);
        draft.attachments = attachments;
        draft.contexts = mentions;
        self.show_chips(&BoxId::Queued, cx);
        self.menu.close();
        self.queue.show_all = true;
        self.focus(window, cx);
        cx.notify();
    }

    /// Closes the edit; the thread's own draft comes back.
    pub fn cancel_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.queue.editing = None;
        self.drafts.remove(&BoxId::Queued);
        self.menu.close();
        self.focus(window, cx);
        cx.notify();
    }

    pub fn save_edit(&mut self, then_send: bool, cx: &mut Context<Self>) {
        let refusal = self.refusal(cx);
        let (Some(editing), Some(draft)) =
            (&mut self.queue.editing, self.drafts.get_mut(&BoxId::Queued))
        else {
            return;
        };
        if draft.is_blank(cx) || editing.is_saving() {
            return;
        }
        let text = draft.text(cx);
        let prompt = js_trim(&text);
        if let Some(notice) = length_notice(prompt).or(refusal) {
            draft.notice = Some(notice);
            cx.notify();
            return;
        }
        if !draft.preparing.is_empty() {
            draft.held_send = Some(then_send);
            return;
        }
        let is_kept = |record: &&Value| {
            record.get("attachmentId").is_none_or(|id| {
                let mut held = draft.attachments.iter();
                held.any(|held| held.stored.as_ref().and_then(|held| held.get("id")) == Some(id))
            })
        };
        let mut context: Vec<Value> = editing.context.iter().filter(is_kept).cloned().collect();
        for record in used_contexts(&draft.contexts, &text) {
            let id = record.get("contextId");
            if !context.iter().any(|held| held.get("contextId") == id) {
                context.push(record);
            }
        }
        let attachments = draft.attachments.clone();
        let restored = restore_attachment_only_bootstrap_prompt(prompt, !attachments.is_empty());
        let run_id = editing.run_id.clone();
        let model_selection = editing.model_selection.clone();
        draft.notice = None;
        editing.saving = Some(Saving {
            text: text.to_string(),
            attachments: attachments.iter().map(|held| held.id).collect(),
            then_send,
        });
        let Some(thread_id) = self.thread_id().map(str::to_owned) else {
            return;
        };
        cx.notify();
        self.ask(
            cx,
            |data| async move {
                let commands = data.thread_commands()?;
                let edit = EditQueued {
                    thread_id,
                    run_id,
                    text: restored,
                    attachments: upload_all(&commands, attachments).await?,
                    context,
                    model_selection,
                };
                Ok(commands.edit_queued(edit).await?)
            },
            Self::saved_edit,
        );
    }

    fn saved_edit(
        &mut self,
        result: Result<(), SendError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.notify();
        let (Some(editing), Some(draft)) =
            (&mut self.queue.editing, self.drafts.get_mut(&BoxId::Queued))
        else {
            return;
        };
        let Some(saving) = editing.saving.take() else {
            return;
        };
        if let Err(error) = result {
            draft.notice = Some(Notice::error(copy::SAVE_FAILED).detail(error.to_string()));
            return;
        }
        let same_files = (draft.attachments.iter().map(|held| held.id)).eq(saving.attachments);
        if *draft.text(cx) != *saving.text || !same_files || !draft.preparing.is_empty() {
            // Written on while it was saved: that part is still only here.
            editing.original_text = saving.text;
            return;
        }
        let run_id = editing.run_id.clone();
        self.cancel_edit(window, cx);
        if saving.then_send {
            self.send_queued(&run_id, window, cx);
        }
    }

    /// Ends the edit of a message that started or was removed meanwhile.
    pub fn settle_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editing) = self.queue.editing.as_ref() else {
            return;
        };
        let is_queued = self.queued_run(&editing.run_id).is_some();
        if !self.info.is_loaded() || is_queued || editing.is_saving() {
            return;
        }
        let edited = self.drafts.remove(&BoxId::Queued);
        let edited = edited.filter(|draft| editing.is_changed(draft, cx));
        self.cancel_edit(window, cx);
        let Some(edited) = edited else {
            return;
        };
        let text = without_file_references(&edited.text(cx));
        let attachments: Vec<DraftAttachment> = edited
            .attachments
            .into_iter()
            .filter(|held| held.stored.is_none())
            .collect();
        let has_content = !js_trim(&text).is_empty() || !attachments.is_empty();
        let draft = self.draft(&BoxId::Thread, window, cx);
        let outcome = if has_content && draft.is_blank(cx) {
            draft.set_text(text, window, cx);
            draft.attachments = attachments;
            draft.contexts = edited.contexts;
            copy::EDIT_KEPT
        } else {
            copy::EDIT_DISCARDED
        };
        draft.notice = Some(Notice::info(copy::NO_LONGER_QUEUED).detail(outcome));
        self.show_chips(&BoxId::Thread, cx);
    }
}
