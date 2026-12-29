//! Sends decisions and answers, and takes what came of them.

use eframe::egui::Context;
use ortres_client::thread_commands::CommandError;
use ortres_client::thread_requests::PendingApproval;
use ortres_shared::js_text::js_trim;

use super::{OpenQuestion, Redirect};
use crate::views::composer::backend::{
    Backend, DECLINE, DraftKey, Response, ResponseKind, not_connected,
};
use crate::views::composer::draft::Notice;
use crate::views::composer::{Composer, editor, editor_id};

impl Composer {
    pub(super) fn respond_to_question(
        &mut self,
        ctx: &Context,
        open: &OpenQuestion,
        response: Response,
        backend: Option<&dyn Backend>,
    ) {
        let draft = self.drafts.entry(open.key.clone()).or_default();
        let Some(backend) = backend.filter(|backend| backend.is_connected()) else {
            draft.notice = Some(not_connected());
            return;
        };
        draft.notice = None;
        if let Some(asked) = self.open_asked(open) {
            asked.responding = true;
        }
        self.requests.advance_at = None;
        let request_id = open.request().request_id.clone();
        backend.respond(self.thread_key(), request_id, response, self.mailbox(ctx));
    }

    pub(super) fn decide(
        &mut self,
        ctx: &Context,
        thread: DraftKey,
        request_id: &str,
        decision: String,
        backend: Option<&dyn Backend>,
    ) {
        if self.is_deciding(&thread, request_id) {
            return;
        }
        let Some(backend) = backend.filter(|backend| backend.is_connected()) else {
            let key = self.active_key();
            self.drafts.entry(key).or_default().notice = Some(not_connected());
            return;
        };
        let deciding = (thread.clone(), request_id.to_owned());
        self.requests.deciding.insert(deciding);
        let response = Response::Approval {
            decision,
            feedback: None,
        };
        let mailbox = self.mailbox(ctx);
        backend.respond(thread, request_id.to_owned(), response, mailbox);
    }

    pub(in crate::views::composer) fn take_response(
        &mut self,
        ctx: &Context,
        key: &DraftKey,
        request_id: &str,
        kind: ResponseKind,
        result: Result<(), CommandError>,
    ) {
        let title = match kind {
            ResponseKind::Approval => "Failed to submit approval decision.",
            ResponseKind::Answers => "Failed to submit user input.",
            ResponseKind::Dismiss => "Failed to dismiss the question.",
        };
        if kind == ResponseKind::Approval {
            let decided = (key.clone(), request_id.to_owned());
            self.requests.deciding.remove(&decided);
            let is_feedback = self
                .requests
                .redirects
                .get(key)
                .is_some_and(|redirect| redirect.feedback_for.as_deref() == Some(request_id));
            if is_feedback
                && let Some(redirect) = self.requests.redirects.remove(key)
                && let Some(draft) = self.drafts.get_mut(key)
                && result.is_ok()
                && redirect.is_unchanged(draft)
            {
                draft.text.clear();
                draft.contexts.clear();
                draft.notice = None;
                editor::reset(ctx, editor_id(key), "");
            }
        } else if let Some(asked) = self.asked_mut(key, request_id) {
            asked.responding = false;
        }
        // A child's decision reports on its card: the thread has no box on screen.
        if kind == ResponseKind::Approval
            && *key != self.thread_key()
            && let Some(opened) = &mut self.opened
            && opened.key.0 == key.0
            && let Some(child) = opened.children.get_mut(&key.1)
        {
            child.error = result.err().map(|error| {
                let notice = Notice::error(title).then(error.to_string());
                (request_id.to_owned(), notice)
            });
            return;
        }
        if let Err(error) = result {
            self.report(key, Notice::error(title).then(error.to_string()));
        }
    }

    /// Shows a notice on whatever draft of the thread has the box.
    fn report(&mut self, thread: &DraftKey, notice: Notice) {
        let key = if self.thread_key() == *thread {
            self.active_key()
        } else {
            thread.clone()
        };
        self.drafts.entry(key).or_default().notice = Some(notice);
    }

    /// Lets the message in the box answer the approvals on screen. Returns whether it goes out
    /// as a message now.
    pub(in crate::views::composer) fn answer_approvals(
        &mut self,
        ctx: &Context,
        key: &DraftKey,
        alternate: bool,
        backend: &dyn Backend,
    ) -> bool {
        if self.requests.redirected.as_ref() == Some(key) || *key != self.thread_key() {
            return true;
        }
        if self.is_redirecting(key) {
            return false;
        }
        let info = self.info();
        let shown: Vec<PendingApproval> = self.shown_approvals(&info).cloned().collect();
        self.requests.guard.release();
        let is_deciding = shown
            .iter()
            .any(|approval| self.is_deciding(key, &approval.request_id));
        let draft = self.drafts.entry(key.clone()).or_default();
        if is_deciding {
            draft.notice = Some(
                Notice::info("An approval is already being answered, so your message wasn't sent.")
                    .then("Send again when it's ready."),
            );
            return false;
        }
        let feedback_for = shown
            .first()
            .filter(|approval| approval.supports_feedback)
            .map(|approval| approval.request_id.clone());
        let answered: Vec<String> = match &feedback_for {
            Some(request_id) => vec![request_id.clone()],
            // A request the provider can no longer answer has nothing to decline.
            None => shown
                .iter()
                .filter(|approval| approval.live)
                .map(|approval| approval.request_id.clone())
                .collect(),
        };
        if answered.is_empty() {
            return true;
        }
        let is_plain = draft.attachments.is_empty() && draft.used_contexts().is_empty();
        if feedback_for.is_some() && !is_plain {
            draft.notice = Some(Notice::error(
                "Send approval feedback without attachments or added context.",
            ));
            return false;
        }
        draft.notice = None;
        let text = draft.text.clone();
        let redirect = Redirect {
            attachments: draft.attachments.iter().map(|held| held.id).collect(),
            approvals: (info.requests.approvals.iter())
                .map(|approval| approval.request_id.clone())
                .collect(),
            alternate,
            feedback_for: feedback_for.clone(),
            text,
        };
        let mailbox = self.mailbox(ctx);
        let deciding = answered.iter().map(|id| (key.clone(), id.clone()));
        self.requests.deciding.extend(deciding);
        if let Some(request_id) = feedback_for {
            let response = Response::Approval {
                decision: DECLINE.to_owned(),
                feedback: Some(js_trim(&redirect.text).to_owned()),
            };
            backend.respond(key.clone(), request_id, response, mailbox);
        } else {
            backend.decline(key.clone(), answered, mailbox);
        }
        self.requests.redirects.insert(key.clone(), redirect);
        false
    }

    /// Sends the message whose approvals are declined, unless something changed meanwhile.
    pub(in crate::views::composer) fn take_declined(
        &mut self,
        ctx: &Context,
        key: &DraftKey,
        result: Result<(), CommandError>,
        backend: Option<&dyn Backend>,
    ) {
        let Some(redirect) = self.requests.redirects.remove(key) else {
            return;
        };
        self.requests
            .deciding
            .retain(|(thread, id)| thread != key || !redirect.approvals.contains(id));
        if let Err(error) = result {
            let title = "Failed to submit approval decision.";
            self.report(key, Notice::error(title).then(error.to_string()));
            return;
        }
        let is_unchanged = self
            .drafts
            .get(key)
            .is_some_and(|draft| redirect.is_unchanged(draft));
        let info = self.info();
        let approval_arrived = (info.requests.approvals.iter())
            .any(|approval| !redirect.approvals.contains(&approval.request_id));
        let again = "Send again when it's ready.";
        // The approvals of another thread are not known here.
        let refusal = if self.thread_key() != *key {
            Some(Notice::info(again))
        } else if !is_unchanged {
            let changed = "Approval declined. Your message changed, so it wasn't sent.";
            Some(Notice::info(changed).then(again))
        } else if approval_arrived {
            let arrived = "Another approval arrived, so your message wasn't sent.";
            Some(Notice::info(arrived).then(again))
        } else {
            None
        };
        if let Some(refusal) = refusal {
            self.report(key, refusal);
            return;
        }
        self.requests.redirected = Some(key.clone());
        self.submit(ctx, key, redirect.alternate, backend);
        self.requests.redirected = None;
    }
}
