//! Deciding and answering what the agent waits for, from `usePendingThreadRequests.ts`. A
//! question takes over the box: its typed answer is a draft of its own, so the thread's stays.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::*;
use ortres_client::pending_user_input::{
    PendingUserInputDraftAnswer, PendingUserInputOption, is_pending_user_input_option_selected,
    toggle_pending_user_input_option_selection,
};
use ortres_client::thread_requests::{
    PendingApproval, PendingUserInput, QuestionProgress, ThreadQuestion, TypingGuard,
    carry_displaced_answer_into_prompt, question_answers, question_progress,
};
use ortres_shared::js_text::js_trim;
use serde_json::Value;

use super::children::Child;
use super::respond::{Redirect, Response};
use super::strings as copy;
use crate::screens::thread::composer::draft::{Notice, used_contexts};
use crate::screens::thread::composer::state::{BoxId, Composer, now_ms};
use crate::screens::thread::composer::thread_info::ThreadInfo;

/// How long a picked option shows before the next question.
const AUTO_ADVANCE: Duration = Duration::from_millis(200);
/// Options with a number key.
pub const NUMBERED: usize = 9;

/// What the user has answered of one request and not sent.
pub struct Asked {
    pub request_id: String,
    answers: Vec<Answer>,
    /// The question on screen.
    pub index: usize,
    /// The question whose card is folded.
    pub folded: Option<usize>,
    pub responding: bool,
}

struct Answer {
    question_id: String,
    picked: Vec<String>,
}

#[derive(Default)]
pub struct Requests {
    pub(super) guard: TypingGuard,
    pub(super) asked: Vec<Asked>,
    /// The approvals a decision is on its way for, as (thread id, request id).
    pub(super) deciding: HashSet<(String, String)>,
    pub(super) redirect: Option<Redirect>,
    /// The message goes out now that its approvals are declined.
    pub(super) redirected: bool,
    pub(super) children: Vec<Child>,
    /// Moves on from the question whose option was picked.
    pub(super) advance: Option<Task<()>>,
    idle: Option<Task<()>>,
    /// The box on screen the last time, and whether it was off.
    boxed: BoxId,
    disabled: bool,
    /// Has the keyboard while the box is off, so that the number keys work.
    focus: Option<FocusHandle>,
}

impl Requests {
    pub fn typed(&mut self, now: i64) {
        self.guard.typed(now);
    }

    pub fn focus(&mut self, focused: bool) {
        self.guard.focus(focused);
    }
}

/// The question that has the box.
pub struct OpenQuestion {
    info: Arc<ThreadInfo>,
    pub index: usize,
    pub id: BoxId,
    pub responding: bool,
    pub folded: bool,
}

impl OpenQuestion {
    pub fn request(&self) -> &PendingUserInput {
        &self.info.requests.user_inputs[0]
    }

    pub fn question(&self) -> &ThreadQuestion {
        &self.request().questions[self.index]
    }

    pub fn takes_text(&self) -> bool {
        self.question().question.allow_custom_answer != Some(false)
    }

    pub fn takes_answers(&self) -> bool {
        self.request().answerable && !self.responding
    }
}

pub(super) fn answer_box(request_id: &str, question_id: &str) -> BoxId {
    BoxId::Answer {
        request_id: request_id.to_owned(),
        question_id: question_id.to_owned(),
    }
}

impl Composer {
    pub fn open_question(&self) -> Option<OpenQuestion> {
        let info = &self.info;
        let request = info.requests.user_inputs.first()?;
        if self.requests.guard.is_held(&request.request_id) {
            return None;
        }
        let asked = self.asked(&request.request_id);
        let index = asked.map_or(0, |asked| asked.index);
        let question = request.questions.get(index)?;
        Some(OpenQuestion {
            id: answer_box(&request.request_id, &question.question.id),
            index,
            responding: asked.is_some_and(|asked| asked.responding),
            folded: asked.is_some_and(|asked| asked.folded == Some(index)),
            info: Arc::clone(info),
        })
    }

    fn asked(&self, request_id: &str) -> Option<&Asked> {
        let mut asked = self.requests.asked.iter();
        asked.find(|asked| asked.request_id == request_id)
    }

    pub(super) fn asked_mut(&mut self, request_id: &str) -> Option<&mut Asked> {
        let mut asked = self.requests.asked.iter_mut();
        asked.find(|asked| asked.request_id == request_id)
    }

    /// The approvals on screen: not those that wait until the user stops typing.
    pub fn shown_approvals(&self) -> impl Iterator<Item = &PendingApproval> {
        let approvals = self.info.requests.approvals.iter();
        approvals.filter(|approval| !self.requests.guard.is_held(&approval.request_id))
    }

    /// Whether a message sent now declines what the turn waits for.
    pub fn redirects_turn(&self) -> bool {
        self.requests.redirected || self.shown_approvals().next().is_some()
    }

    pub fn is_redirecting(&self) -> bool {
        self.requests.redirect.is_some()
    }

    pub fn box_is_disabled(&self) -> bool {
        self.open_question()
            .is_some_and(|open| !open.takes_text() || !open.takes_answers())
    }

    /// What the empty box says while a request waits.
    pub fn request_placeholder(&self) -> Option<&'static str> {
        if let Some(open) = self.open_question() {
            return Some(if !open.takes_text() {
                copy::CHOOSE_ABOVE
            } else if open.question().question.options.is_empty() {
                copy::TYPE_ANSWER
            } else {
                copy::TYPE_OWN_ANSWER
            });
        }
        let approval = self.shown_approvals().next()?;
        Some(if approval.supports_feedback {
            copy::SEND_FEEDBACK
        } else {
            copy::SEND_TO_DECLINE
        })
    }

    fn answer_drafts(
        &self,
        open: &OpenQuestion,
        cx: &App,
    ) -> HashMap<String, PendingUserInputDraftAnswer> {
        let request = open.request();
        let asked = self.asked(&request.request_id);
        let answers = asked.map_or(&[][..], |asked| &asked.answers);
        let drafts = request
            .questions
            .iter()
            .zip(answers)
            .map(|(question, answer)| {
                let id = answer_box(&request.request_id, &answer.question_id);
                let draft = self.drafts.get(&id);
                // An emptied suggestion is an answer, also after its draft is gone.
                let was_suggested = question.question.initial_answer.is_some();
                let text = draft.map(|draft| draft.text(cx).to_string());
                let draft = PendingUserInputDraftAnswer {
                    selected_option_values: Some(answer.picked.clone())
                        .filter(|picked| !picked.is_empty()),
                    custom_answer: text.or_else(|| was_suggested.then(String::new)),
                    attachment_count: draft.map(|draft| draft.attachments.len() as u32),
                    attachments_blocked: draft.map(|draft| !draft.preparing.is_empty()),
                };
                (answer.question_id.clone(), draft)
            });
        drafts.collect()
    }

    pub fn progress(&self, open: &OpenQuestion, cx: &App) -> QuestionProgress {
        let questions = &open.request().questions;
        question_progress(questions, &self.answer_drafts(open, cx), open.index)
    }

    /// Whether each option of the open question is its answer.
    pub(super) fn selected(&self, open: &OpenQuestion, cx: &App) -> Vec<bool> {
        let question = &open.question().question;
        let draft = self.answer_drafts(open, cx).remove(&question.id);
        let is_selected = |option: &PendingUserInputOption| {
            let value = option.value.as_deref().unwrap_or(&option.label);
            is_pending_user_input_option_selected(question, draft.as_ref(), value)
        };
        question.options.iter().map(is_selected).collect()
    }

    /// Follows the requests of the thread after it, the typing or the focus changed.
    pub fn settle_requests(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let info = Arc::clone(&self.info);
        self.guard_typing(&info, window, cx);
        if info.is_loaded() {
            self.close_answered(&info, window, cx);
        }
        self.start_question(&info, window, cx);
        self.move_focus(window, cx);
    }

    fn guard_typing(&mut self, info: &ThreadInfo, window: &mut Window, cx: &mut Context<Self>) {
        let now = now_ms();
        let guard = &mut self.requests.guard;
        if guard.idle_in(now) == Some(0) {
            guard.release();
        }
        let approvals = info.requests.approvals.iter();
        let approvals = approvals.map(|request| &*request.request_id);
        let questions = info.requests.user_inputs.iter();
        let questions = questions.map(|request| &*request.request_id);
        guard.requests(approvals.chain(questions), now);
        self.requests.idle = guard.idle_in(now).map(|wait| {
            let wait = Duration::from_millis(wait.unsigned_abs() + 1);
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(wait).await;
                let _ = this.update_in(cx, |this, window, cx| {
                    this.settle_requests(window, cx);
                    cx.notify();
                });
            })
        });
    }

    /// Moves the keyboard along when the box changes hands or is turned off.
    fn move_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.active_box();
        let disabled = self.box_is_disabled();
        if self.requests.boxed == id && self.requests.disabled == disabled {
            return;
        }
        let card = self.requests_focus(cx);
        let had_focus = card.is_focused(window)
            || self.drafts.get(&self.requests.boxed).is_some_and(|draft| {
                let handle = draft.input.read(cx).focus_handle(cx);
                handle.is_focused(window)
            });
        self.requests.boxed = id.clone();
        self.requests.disabled = disabled;
        let input = self.draft(&id, window, cx).input.clone();
        input.update(cx, |input, cx| {
            input.set_disabled(disabled, cx);
            if had_focus && !disabled {
                input.focus(window, cx);
            }
        });
        if had_focus && disabled {
            card.focus(window, cx);
        }
    }

    pub(super) fn requests_focus(&mut self, cx: &mut Context<Self>) -> FocusHandle {
        let focus = &mut self.requests.focus;
        focus.get_or_insert_with(|| cx.focus_handle()).clone()
    }

    /// Opens the next question, with the answers the agent suggests.
    fn start_question(&mut self, info: &ThreadInfo, window: &mut Window, cx: &mut Context<Self>) {
        let Some(request) = info.requests.user_inputs.first() else {
            return;
        };
        let request_id = &request.request_id;
        if self.requests.guard.is_held(request_id) || self.asked(request_id).is_some() {
            return;
        }
        let mut answers = Vec::with_capacity(request.questions.len());
        for ThreadQuestion { question, .. } in &request.questions {
            if question.allow_custom_answer != Some(false)
                && let Some(suggested) = &question.initial_answer
            {
                let id = answer_box(request_id, &question.id);
                self.draft(&id, window, cx)
                    .set_text(suggested.clone(), window, cx);
            }
            answers.push(Answer {
                question_id: question.id.clone(),
                picked: Vec::new(),
            });
        }
        self.requests.asked.push(Asked {
            request_id: request_id.clone(),
            answers,
            index: 0,
            folded: None,
            responding: false,
        });
        self.menu.close();
    }

    /// Drops the drafts of questions that no longer wait, answered here or elsewhere. What was
    /// typed for one that closed unanswered goes to the thread's own draft.
    fn close_answered(&mut self, info: &ThreadInfo, window: &mut Window, cx: &mut Context<Self>) {
        let waits = |asked: &Asked| {
            let mut requests = info.requests.user_inputs.iter();
            requests.any(|request| request.request_id == asked.request_id)
        };
        if self.requests.asked.iter().all(waits) {
            return;
        }
        let (waiting, closed): (Vec<Asked>, Vec<Asked>) = std::mem::take(&mut self.requests.asked)
            .into_iter()
            .partition(waits);
        self.requests.asked = waiting;
        for asked in closed {
            let unsent = info.requests.unanswered.contains(&asked.request_id);
            for answer in asked.answers {
                let id = answer_box(&asked.request_id, &answer.question_id);
                let Some(typed) = self.drafts.remove(&id).filter(|_| unsent) else {
                    continue;
                };
                self.set_aside(&typed.text(cx), typed.contexts, window, cx);
                let draft = self.draft(&BoxId::Thread, window, cx);
                draft.attachments.extend(typed.attachments);
            }
        }
        self.menu.close();
    }

    /// Puts text the user typed for a question into the thread's draft.
    fn set_aside(
        &mut self,
        text: &str,
        contexts: Vec<Value>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let draft = self.draft(&BoxId::Thread, window, cx);
        let held = draft.text(cx);
        let next = carry_displaced_answer_into_prompt(&held, text);
        if next == *held {
            return;
        }
        for record in used_contexts(&contexts, &next) {
            draft.add_context(record);
        }
        draft.set_text(next, window, cx);
        self.show_chips(&BoxId::Thread, cx);
    }

    /// Text typed over a picked option is the answer instead of it.
    pub fn answer_edited(&mut self, id: &BoxId, cx: &App) {
        let BoxId::Answer {
            request_id,
            question_id,
        } = id
        else {
            return;
        };
        let draft = self.drafts.get(id);
        if draft.is_none_or(|draft| js_trim(&draft.text(cx)).is_empty()) {
            return;
        }
        let answers = self.asked_mut(request_id).map(|asked| &mut asked.answers);
        let mut answers = answers.into_iter().flatten();
        if let Some(answer) = answers.find(|answer| answer.question_id == *question_id)
            && !answer.picked.is_empty()
        {
            answer.picked.clear();
            self.requests.advance = None;
        }
    }

    pub(super) fn pick_option(
        &mut self,
        option: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = self.open_question().filter(OpenQuestion::takes_answers) else {
            return;
        };
        let question = &open.question().question;
        let Some(option) = question.options.get(option) else {
            return;
        };
        let value = option.value.as_deref().unwrap_or(&option.label);
        let picked = self.answer_drafts(&open, cx).remove(&question.id);
        // The option replaces what was typed.
        let draft = self.draft(&open.id, window, cx);
        let text = draft.text(cx);
        let contexts = draft.used_contexts(&text);
        draft.set_text("", window, cx);
        if !js_trim(&text).is_empty() {
            draft.notice = Some(Notice::info(copy::SET_ASIDE).detail(copy::SET_ASIDE_DETAIL));
            self.set_aside(&text, contexts, window, cx);
        }
        let next = toggle_pending_user_input_option_selection(question, picked.as_ref(), value);
        if let Some(answer) = self
            .asked_mut(&open.request().request_id)
            .and_then(|asked| asked.answers.get_mut(open.index))
        {
            answer.picked = next.selected_option_values.unwrap_or_default();
        }
        if question.multi_select != Some(true) {
            let id = open.id.clone();
            self.requests.advance = Some(cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(AUTO_ADVANCE).await;
                let _ = this.update_in(cx, |this, window, cx| {
                    if this.active_box() == id {
                        this.advance_question(window, cx);
                    }
                });
            }));
        }
        cx.notify();
    }

    pub fn previous_question(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = self.open_question() else {
            return;
        };
        self.requests.advance = None;
        if let Some(asked) = self.asked_mut(&open.request().request_id) {
            asked.index = asked.index.saturating_sub(1);
        }
        self.settle_requests(window, cx);
        cx.notify();
    }

    /// Goes to the next question, or sends the answers after the last.
    pub fn advance_question(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = self.open_question().filter(OpenQuestion::takes_answers) else {
            return;
        };
        let progress = self.progress(&open, cx);
        if !progress.can_submit() {
            return;
        }
        let request = open.request();
        cx.notify();
        if !progress.is_last {
            if let Some(asked) = self.asked_mut(&request.request_id) {
                asked.index += 1;
            }
            self.menu.close();
            self.settle_requests(window, cx);
            return;
        }
        let drafts = self.answer_drafts(&open, cx);
        let Some(answers) = question_answers(&request.questions, &drafts) else {
            return;
        };
        let attachments = request.questions.iter().filter_map(|question| {
            let id = &question.question.id;
            let held = self.drafts.get(&answer_box(&request.request_id, id))?;
            let held = &held.attachments;
            (!held.is_empty()).then(|| (id.clone(), held.clone()))
        });
        let response = Response::Answers {
            answers,
            attachments: attachments.collect(),
        };
        self.respond_to_question(&open, response, window, cx);
    }
}
