//! The messages that wait for their turn: sending one now, removing it, and rewriting it in the
//! box, from `QueuedRunsControl.tsx` and `useQueuedRunEdit.ts` in the web app.

use std::sync::Arc;

use eframe::egui::{Context, Event};
use ortres_client::thread_commands::{CommandError, QueuedAction};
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

use super::backend::{Backend, DraftKey, EditSubmission, not_connected};
use super::draft::{Draft, DraftAttachment, Notice};
use super::history::is_mention;
use super::thread_info::ThreadInfo;
use super::{Composer, editor, editor_id, length_notice};
use crate::shortcuts::WhenContext;

pub const SEND_QUEUED: &str = "thread.steerQueuedMessage";
pub const EDIT_QUEUED: &str = "thread.editQueuedMessage";

/// A queued message open in the box. Its text is a draft of its own, so the thread's stays.
pub struct Editing {
    pub key: DraftKey,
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

    fn is_changed(&self, draft: &Draft) -> bool {
        draft.text != self.original_text
            || draft.attachments.len() != self.original_attachments
            || draft.attachments.iter().any(|held| held.stored.is_none())
    }
}

/// The queue as last drawn.
#[derive(Default)]
pub struct QueueView {
    info: Option<Arc<ThreadInfo>>,
    /// The words of each message, on as many lines as they have.
    pub texts: Vec<String>,
    pub show_all: bool,
}

impl QueueView {
    pub fn follow(&mut self, info: &Arc<ThreadInfo>) {
        let same = |held: &Arc<ThreadInfo>| Arc::ptr_eq(held, info);
        if !self.info.as_ref().is_some_and(same) {
            self.texts = info.queue.runs.iter().map(preview).collect();
            self.info = Some(Arc::clone(info));
        }
    }
}

fn preview(run: &QueuedRun) -> String {
    let text = run.text().unwrap_or_default();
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
        thumbnail: None,
        stored: Some(stored.clone()),
    }
}

/// Without the links to files that stay with the queued message.
fn without_file_references(text: &str) -> String {
    let mut kept = text.to_owned();
    for reference in collect_composer_context_references(text).into_iter().rev() {
        if matches!(&*reference.kind, "image" | "file") {
            kept.replace_range(reference.range, "");
        }
    }
    kept
}

impl Composer {
    pub(super) fn thread_key(&self) -> DraftKey {
        let opened = self.opened.as_ref();
        opened.map(|opened| opened.key.clone()).unwrap_or_default()
    }

    pub(super) fn editing(&self) -> Option<&Editing> {
        self.editing.get(&self.opened.as_ref()?.key)
    }

    /// The draft in the box: the thread's, the queued message's, or a question's answer.
    pub(super) fn active_key(&self) -> DraftKey {
        if let Some(open) = self.open_question() {
            return open.key;
        }
        self.editing()
            .map_or_else(|| self.thread_key(), |editing| editing.key.clone())
    }

    pub(super) fn send_queued(
        &mut self,
        ctx: &Context,
        run_id: &str,
        backend: Option<&dyn Backend>,
    ) {
        let info = self.info();
        let queue = &info.queue;
        let run = queue.runs.iter().find(|run| run.run_id == run_id);
        if !run.is_some_and(|run| queue.can_send(run)) {
            return;
        }
        let action = match &queue.active_run {
            _ if queue.can_send_now => QueuedAction::Start,
            Some(target) => QueuedAction::Promote {
                target_run_id: target.clone(),
            },
            None => return,
        };
        self.act_on_queued(ctx, run_id, action, backend);
    }

    pub(super) fn act_on_queued(
        &mut self,
        ctx: &Context,
        run_id: &str,
        action: QueuedAction,
        backend: Option<&dyn Backend>,
    ) {
        if self.busy_run.is_some() {
            return;
        }
        let Some(backend) = backend.filter(|backend| backend.is_connected()) else {
            let key = self.active_key();
            self.drafts.entry(key).or_default().notice = Some(not_connected());
            return;
        };
        self.busy_run = Some(run_id.to_owned());
        let mailbox = self.mailbox(ctx);
        backend.queued(self.thread_key(), run_id.to_owned(), action, mailbox);
    }

    pub(super) fn take_queued(
        &mut self,
        key: DraftKey,
        run_id: &str,
        action: &QueuedAction,
        result: Result<(), CommandError>,
    ) {
        self.busy_run.take_if(|busy| *busy == run_id);
        if let Err(error) = result {
            let title = match action {
                QueuedAction::Cancel | QueuedAction::Reorder { .. } => "An error occurred.",
                QueuedAction::Start | QueuedAction::Promote { .. } => {
                    "Could not send queued message"
                }
            };
            let editing = self.editing.get(&key).map(|editing| editing.key.clone());
            let draft = self.drafts.entry(editing.unwrap_or(key)).or_default();
            draft.notice = Some(Notice::error(title).then(error.to_string()));
        }
    }

    /// Whether the queue's messages can be opened in the box.
    pub(super) fn can_edit_queued(&self) -> bool {
        !self.info().question_pending && self.editing().is_none() && self.busy_run.is_none()
    }

    pub(super) fn edit_queued(&mut self, ctx: &Context, run_id: &str) {
        let info = self.info();
        let run = info.queue.runs.iter().find(|run| run.run_id == run_id);
        let Some((run, message)) = run.and_then(|run| Some((run, run.message.as_ref()?))) else {
            return;
        };
        if !self.can_edit_queued() || run.is_from_guest() {
            return;
        }
        let thread = self.thread_key();
        let key = (
            thread.0.clone(),
            format!("{}\0queued-edit:{run_id}", thread.1),
        );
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
        let editing = Editing {
            key: key.clone(),
            run_id: run_id.to_owned(),
            original_text: text.to_owned(),
            original_attachments: attachments.len(),
            context: others,
            model_selection: run.model_selection.clone().filter(|_| !follows),
            saving: None,
        };
        let draft = Draft {
            text: text.to_owned(),
            attachments,
            contexts: mentions,
            ..Draft::default()
        };
        editor::reset(ctx, editor_id(&key), &draft.text);
        self.drafts.insert(key.clone(), draft);
        self.editing.insert(thread, editing);
        self.menu.reset();
        self.queue_view.show_all = true;
        self.focus_box = true;
    }

    /// Closes the edit; the thread's own draft comes back.
    pub(super) fn cancel_edit(&mut self) {
        let thread = self.thread_key();
        if let Some(editing) = self.editing.remove(&thread) {
            self.drafts.remove(&editing.key);
        }
        self.menu.reset();
        self.focus_box = true;
    }

    pub(super) fn save_edit(
        &mut self,
        ctx: &Context,
        key: &DraftKey,
        then_send: bool,
        backend: Option<&dyn Backend>,
    ) {
        let mailbox = self.mailbox(ctx);
        let thread = self
            .editing
            .iter_mut()
            .find(|(_, editing)| editing.key == *key);
        let (Some((thread, editing)), Some(draft)) = (thread, self.drafts.get_mut(key)) else {
            return;
        };
        if draft.is_blank() || editing.is_saving() {
            return;
        }
        let prompt = js_trim(&draft.text);
        if let Some(notice) = length_notice(prompt) {
            draft.notice = Some(notice);
            return;
        }
        let Some(backend) = backend.filter(|backend| backend.is_connected()) else {
            draft.notice = Some(not_connected());
            return;
        };
        if !draft.preparing.is_empty() {
            draft.held_send = Some(then_send);
            return;
        }
        let is_kept = |record: &&Value| {
            record.get("attachmentId").is_none_or(|id| {
                let stored = draft
                    .attachments
                    .iter()
                    .filter_map(|held| held.stored.as_ref());
                stored
                    .into_iter()
                    .any(|stored| stored.get("id") == Some(id))
            })
        };
        let mut context: Vec<Value> = editing.context.iter().filter(is_kept).cloned().collect();
        for record in draft.used_contexts() {
            let id = record.get("contextId");
            if !context.iter().any(|held| held.get("contextId") == id) {
                context.push(record);
            }
        }
        let submission = EditSubmission {
            key: key.clone(),
            thread_id: thread.1.clone(),
            run_id: editing.run_id.clone(),
            text: restore_attachment_only_bootstrap_prompt(prompt, !draft.attachments.is_empty()),
            attachments: draft.attachments.clone(),
            context,
            model_selection: editing.model_selection.clone(),
        };
        draft.notice = None;
        editing.saving = Some(Saving {
            text: draft.text.clone(),
            attachments: draft.attachments.iter().map(|held| held.id).collect(),
            then_send,
        });
        backend.save_edit(submission, mailbox);
    }

    pub(super) fn take_edited(
        &mut self,
        ctx: &Context,
        key: &DraftKey,
        result: Result<(), CommandError>,
        backend: Option<&dyn Backend>,
    ) {
        let thread = self
            .editing
            .iter_mut()
            .find(|(_, editing)| editing.key == *key);
        let (Some((thread, editing)), Some(draft)) = (thread, self.drafts.get_mut(key)) else {
            return;
        };
        let Some(saving) = editing.saving.take() else {
            return;
        };
        if let Err(error) = result {
            let title = "Could not save the edited queued message.";
            draft.notice = Some(Notice::error(title).then(error.to_string()));
            return;
        }
        let same_files = (draft.attachments.iter().map(|held| held.id)).eq(saving.attachments);
        if draft.text != saving.text || !same_files || !draft.preparing.is_empty() {
            // Written on while it was saved: that part is still only here.
            editing.original_text = saving.text;
            return;
        }
        let (thread, run_id) = (thread.clone(), editing.run_id.clone());
        if self.thread_key() == thread {
            self.cancel_edit();
            if saving.then_send {
                self.send_queued(ctx, &run_id, backend);
            }
        } else {
            self.editing.remove(&thread);
            self.drafts.remove(key);
        }
    }

    /// Ends the edit of a message that started or was removed meanwhile.
    pub(super) fn settle_edit(&mut self, ctx: &Context) {
        let info = self.info();
        let thread = self.thread_key();
        let Some(editing) = self.editing.get(&thread).filter(|_| info.is_loaded()) else {
            return;
        };
        let queued = info
            .queue
            .runs
            .iter()
            .any(|run| run.run_id == editing.run_id);
        if queued || editing.is_saving() {
            return;
        }
        let edited = self.drafts.remove(&editing.key).unwrap_or_default();
        let changed = editing.is_changed(&edited) || !edited.preparing.is_empty();
        self.cancel_edit();
        if !changed {
            return;
        }
        let draft = self.drafts.entry(thread.clone()).or_default();
        let text = without_file_references(&edited.text);
        let attachments: Vec<DraftAttachment> = edited
            .attachments
            .into_iter()
            .filter(|held| held.stored.is_none())
            .collect();
        let has_content = !js_trim(&text).is_empty() || !attachments.is_empty();
        let outcome = if has_content && draft.is_blank() {
            draft.text = text;
            draft.attachments = attachments;
            draft.contexts = edited.contexts;
            editor::reset(ctx, editor_id(&thread), &draft.text);
            "Your unsaved edit was kept in the composer."
        } else {
            "Your unsaved edit was discarded."
        };
        draft.notice = Some(Notice::info("Queued message is no longer queued").then(outcome));
    }

    /// Runs the two shortcuts of the queue, before the box reads the keys.
    pub(super) fn take_queue_shortcuts(
        &mut self,
        ctx: &Context,
        key: &DraftKey,
        backend: Option<&dyn Backend>,
    ) {
        let info = self.info();
        let (Some(first), Some(last)) = (info.queue.runs.first(), info.queue.runs.last()) else {
            return;
        };
        let id = editor_id(key);
        let composer_focus = ctx.memory(|memory| memory.has_focus(id));
        // Another field, such as the palette's, has the keys for itself.
        if ctx.text_edit_focused() && !composer_focus {
            return;
        }
        let context = WhenContext {
            editable_focus: composer_focus,
            composer_focus,
            right_panel_open: false,
        };
        let draft = self.drafts.get(key);
        let caret = draft.map_or(0..0, |draft| editor::selection(ctx, id, &draft.text));
        let can_edit = self.can_edit_queued() && !last.is_from_guest() && caret == (0..0);
        let can_send = info.queue.can_send(first);
        let mut asked = None;
        let shortcuts = &self.shortcuts;
        ctx.input_mut(|input| {
            input.events.retain(|event| {
                let Event::Key {
                    key,
                    physical_key,
                    pressed: true,
                    repeat,
                    modifiers,
                } = *event
                else {
                    return true;
                };
                let edit = match shortcuts.command(key, physical_key, modifiers, &context) {
                    Some(SEND_QUEUED) if can_send => false,
                    Some(EDIT_QUEUED) if can_edit => true,
                    _ => return true,
                };
                if !repeat {
                    asked = Some(edit);
                }
                false
            });
        });
        match asked {
            Some(true) => self.edit_queued(ctx, &last.run_id),
            Some(false) => self.send_queued(ctx, &first.run_id, backend),
            None => {}
        }
    }
}
