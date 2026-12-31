//! Sends decisions and answers, and takes what came of them.

use gpui_kit::*;
use ortres_client::thread_commands::RequestResponse;
use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value};

use super::state::OpenQuestion;
use super::strings as copy;
use crate::data::Data;
use crate::screens::thread::composer::draft::{Draft, DraftAttachment, Notice};
use crate::screens::thread::composer::send::{SendError, not_connected, upload_all};
use crate::screens::thread::composer::state::{BoxId, Composer};

const DECLINE: &str = "decline";

pub enum Response {
    Answers {
        answers: Map<String, Value>,
        /// By question id.
        attachments: Vec<(String, Vec<DraftAttachment>)>,
    },
    Dismiss,
}

/// A message that answers approvals instead of the user, as it was when it was sent.
pub struct Redirect {
    text: SharedString,
    attachments: Vec<u64>,
    /// Every approval that waited then.
    approvals: Vec<String>,
    alternate: bool,
}

impl Redirect {
    fn is_unchanged(&self, draft: &Draft, cx: &App) -> bool {
        draft.text(cx) == self.text
            && draft.preparing.is_empty()
            && (draft.attachments.iter().map(|held| held.id)).eq(self.attachments.iter().copied())
    }
}

async fn respond(
    data: &Data,
    thread_id: &str,
    request_id: &str,
    response: Response,
) -> Result<(), SendError> {
    let commands = data.thread_commands()?;
    let response = match response {
        Response::Answers {
            answers,
            attachments,
        } => {
            let mut uploaded = Map::new();
            for (question_id, held) in attachments {
                let held = upload_all(&commands, held).await?;
                uploaded.insert(question_id, Value::Array(held));
            }
            RequestResponse::Answers {
                answers,
                attachments: uploaded,
            }
        }
        Response::Dismiss => RequestResponse::Dismiss,
    };
    Ok(commands.respond(thread_id, request_id, response).await?)
}

async fn decide(
    data: &Data,
    thread_id: &str,
    request_id: &str,
    decision: String,
    feedback: Option<String>,
) -> Result<(), SendError> {
    let response = RequestResponse::Approval { decision, feedback };
    let commands = data.thread_commands()?;
    Ok(commands.respond(thread_id, request_id, response).await?)
}

impl Composer {
    pub fn respond_to_question(
        &mut self,
        open: &OpenQuestion,
        response: Response,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let refusal = self.refusal(cx);
        let refused = refusal.is_some();
        self.draft(&open.id, window, cx).notice = refusal;
        let Some(thread_id) = self.thread_id().map(str::to_owned).filter(|_| !refused) else {
            cx.notify();
            return;
        };
        let request_id = open.request().request_id.clone();
        if let Some(asked) = self.asked_mut(&request_id) {
            asked.responding = true;
        }
        self.requests.advance = None;
        self.settle_requests(window, cx);
        cx.notify();
        let title = match response {
            Response::Answers { .. } => copy::ANSWER_FAILED,
            Response::Dismiss => copy::DISMISS_FAILED,
        };
        let asked = request_id.clone();
        self.ask(
            cx,
            |data| async move { respond(&data, &thread_id, &asked, response).await },
            move |this, result, window, cx| {
                // After an answer the request closes by itself, when the thread says so.
                if let Err(error) = result {
                    if let Some(asked) = this.asked_mut(&request_id) {
                        asked.responding = false;
                    }
                    let notice = Notice::error(title).detail(error.to_string());
                    this.report(notice, window, cx);
                    this.settle_requests(window, cx);
                }
            },
        );
    }

    /// Why nothing can be sent to the thread now.
    pub fn refusal(&self, cx: &App) -> Option<Notice> {
        if !self.is_connected(cx) {
            Some(not_connected())
        } else if !self.can_operate(cx) {
            let words = crate::screens::thread::composer::strings::CANNOT_CHANGE_THREADS;
            Some(Notice::error(words))
        } else {
            None
        }
    }

    pub fn is_deciding(&self, thread_id: &str, request_id: &str) -> bool {
        let mut deciding = self.requests.deciding.iter();
        deciding.any(|(thread, request)| thread == thread_id && request == request_id)
    }

    /// Answers an approval of this thread or of a child of it.
    pub fn decide(
        &mut self,
        thread_id: String,
        request_id: String,
        decision: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_deciding(&thread_id, &request_id) {
            return;
        }
        if let Some(refusal) = self.refusal(cx) {
            self.report(refusal, window, cx);
            return;
        }
        let deciding = (thread_id.clone(), request_id.clone());
        self.requests.deciding.insert(deciding.clone());
        cx.notify();
        self.ask(
            cx,
            |data| async move { decide(&data, &thread_id, &request_id, decision, None).await },
            move |this, result, window, cx| {
                this.requests.deciding.remove(&deciding);
                let (thread_id, request_id) = deciding;
                let notice = result
                    .err()
                    .map(|error| Notice::error(copy::DECISION_FAILED).detail(error.to_string()));
                // A child's decision reports on its card.
                let mut children = this.requests.children.iter_mut();
                if let Some(child) = children.find(|child| child.id == thread_id) {
                    child.error = notice.map(|notice| (request_id, notice));
                } else if let Some(notice) = notice {
                    this.report(notice, window, cx);
                }
                cx.notify();
            },
        );
    }

    /// Lets the message in the box answer the approvals on screen. Returns whether it goes out
    /// as a message now.
    pub fn answer_approvals(
        &mut self,
        alternate: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.requests.redirected {
            return true;
        }
        if self.is_redirecting() {
            return false;
        }
        let Some(thread_id) = self.thread_id().map(str::to_owned) else {
            return true;
        };
        let info = self.info.clone();
        let feedback_for = self
            .shown_approvals()
            .next()
            .filter(|approval| approval.supports_feedback)
            .map(|approval| approval.request_id.clone());
        let is_deciding = self
            .shown_approvals()
            .any(|approval| self.is_deciding(&thread_id, &approval.request_id));
        let answered: Vec<String> = match &feedback_for {
            Some(request_id) => vec![request_id.clone()],
            // A request the provider can no longer answer has nothing to decline.
            None => self
                .shown_approvals()
                .filter(|approval| approval.live)
                .map(|approval| approval.request_id.clone())
                .collect(),
        };
        self.requests.guard.release();
        let draft = self.draft(&BoxId::Thread, window, cx);
        if is_deciding {
            draft.notice = Some(Notice::info(copy::ALREADY_ANSWERING).detail(copy::SEND_AGAIN));
            return false;
        }
        if answered.is_empty() {
            return true;
        }
        let text = draft.text(cx);
        let is_plain = draft.has_no_files() && draft.used_contexts(&text).is_empty();
        if feedback_for.is_some() && !is_plain {
            draft.notice = Some(Notice::error(copy::PLAIN_FEEDBACK));
            return false;
        }
        draft.notice = None;
        let redirect = Redirect {
            attachments: draft.attachments.iter().map(|held| held.id).collect(),
            approvals: (info.requests.approvals.iter())
                .map(|approval| approval.request_id.clone())
                .collect(),
            alternate,
            text: text.clone(),
        };
        let deciding = answered.iter().map(|id| (thread_id.clone(), id.clone()));
        self.requests.deciding.extend(deciding);
        self.requests.redirect = Some(redirect);
        let is_feedback = feedback_for.is_some();
        let feedback = is_feedback.then(|| js_trim(&text).to_owned());
        self.ask(
            cx,
            |data| async move {
                for request_id in answered {
                    let decline = DECLINE.to_owned();
                    decide(&data, &thread_id, &request_id, decline, feedback.clone()).await?;
                }
                Ok(())
            },
            move |this, result, window, cx| this.declined(is_feedback, result, window, cx),
        );
        false
    }

    /// Sends the message whose approvals are declined, unless something changed meanwhile.
    fn declined(
        &mut self,
        is_feedback: bool,
        result: Result<(), SendError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(redirect) = self.requests.redirect.take() else {
            return;
        };
        cx.notify();
        let deciding = &mut self.requests.deciding;
        deciding.retain(|(_, id)| !redirect.approvals.contains(id));
        if let Err(error) = result {
            let notice = Notice::error(copy::DECISION_FAILED).detail(error.to_string());
            self.report(notice, window, cx);
            return;
        }
        let draft = self.draft(&BoxId::Thread, window, cx);
        let is_unchanged = redirect.is_unchanged(draft, cx);
        if is_feedback {
            if is_unchanged {
                draft.set_text("", window, cx);
                draft.contexts.clear();
                draft.notice = None;
            }
            return;
        }
        let approvals = &self.info.requests.approvals;
        let approval_arrived = approvals
            .iter()
            .any(|approval| !redirect.approvals.contains(&approval.request_id));
        let refusal = if !is_unchanged {
            copy::MESSAGE_CHANGED
        } else if approval_arrived {
            copy::ANOTHER_APPROVAL
        } else {
            self.requests.redirected = true;
            self.submit(redirect.alternate, window, cx);
            self.requests.redirected = false;
            return;
        };
        self.report(Notice::info(refusal).detail(copy::SEND_AGAIN), window, cx);
    }
}
