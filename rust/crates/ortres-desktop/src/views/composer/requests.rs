//! Deciding and answering what the agent waits for, from `usePendingThreadRequests.ts` and
//! `questionAttachments.ts` in the web app. A question takes over the box: its typed answer is a
//! draft of its own, so the thread's stays.

mod draw;
mod respond;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use eframe::egui::{Context, Event, Key};
use ortres_client::pending_user_input::{
    PendingUserInputDraftAnswer, toggle_pending_user_input_option_selection,
};
use ortres_client::thread_requests::{
    PendingApproval, PendingUserInput, QuestionProgress, ThreadQuestion, TypingGuard,
    carry_displaced_answer_into_prompt, question_answers, question_progress,
};
use ortres_shared::js_text::js_trim;

use super::backend::{Backend, DraftKey, Response};
use super::draft::{Draft, Notice};
use super::thread_info::ThreadInfo;
use super::{Composer, editor, editor_id};
use crate::views::requests::questions::NUMBERED;

/// How long a picked option shows before the next question.
const AUTO_ADVANCE_SECONDS: f64 = 0.2;
const DIGITS: [Key; NUMBERED] = [
    Key::Num1,
    Key::Num2,
    Key::Num3,
    Key::Num4,
    Key::Num5,
    Key::Num6,
    Key::Num7,
    Key::Num8,
    Key::Num9,
];

/// What the user has answered of one request and not sent.
struct Asked {
    thread: DraftKey,
    request_id: String,
    answers: Vec<Answer>,
    /// The question on screen.
    index: usize,
    /// The question whose card is folded.
    folded: Option<usize>,
    responding: bool,
}

struct Answer {
    question_id: String,
    /// The draft of the typed answer.
    key: DraftKey,
    picked: Vec<String>,
}

/// A message that answers approvals instead of the user, as it was when it was sent.
struct Redirect {
    text: String,
    attachments: Vec<u64>,
    /// Every approval that waited then.
    approvals: Vec<String>,
    alternate: bool,
    /// The approval that takes the message as feedback; otherwise the message goes out itself.
    feedback_for: Option<String>,
}

impl Redirect {
    fn is_unchanged(&self, draft: &Draft) -> bool {
        draft.text == self.text
            && draft.preparing.is_empty()
            && (draft.attachments.iter().map(|held| held.id)).eq(self.attachments.iter().copied())
    }
}

#[derive(Default)]
pub struct Requests {
    guard: TypingGuard,
    /// The thread `guard` watches.
    guarded: DraftKey,
    asked: Vec<Asked>,
    /// The approvals a decision is on its way for.
    deciding: HashSet<(DraftKey, String)>,
    redirects: HashMap<DraftKey, Redirect>,
    /// The thread whose message goes out now that its approvals are declined.
    redirected: Option<DraftKey>,
    /// When the picked option moves on from this question.
    advance_at: Option<(DraftKey, f64)>,
    /// The draft the box held in the last frame, and whether the box was off.
    boxed: DraftKey,
    disabled: bool,
    focused: bool,
    /// The box had the keyboard when it was turned off.
    keeps_focus: bool,
}

/// The question that has the box.
pub struct OpenQuestion {
    info: Arc<ThreadInfo>,
    index: usize,
    pub key: DraftKey,
    responding: bool,
}

impl OpenQuestion {
    fn request(&self) -> &PendingUserInput {
        &self.info.requests.user_inputs[0]
    }

    fn question(&self) -> &ThreadQuestion {
        &self.request().questions[self.index]
    }

    fn takes_text(&self) -> bool {
        self.question().question.allow_custom_answer != Some(false)
    }

    fn takes_answers(&self) -> bool {
        self.request().answerable && !self.responding
    }
}

fn question_key(thread: &DraftKey, request_id: &str, question_id: &str) -> DraftKey {
    let name = format!("{}\0question:{request_id}\0{question_id}", thread.1);
    (thread.0.clone(), name)
}

fn is_typing(event: &Event) -> bool {
    match event {
        Event::Text(_) | Event::Paste(_) | Event::PasteImage(_) | Event::Ime(_) | Event::Cut => {
            true
        }
        Event::Key { key, pressed, .. } => *pressed && matches!(key, Key::Backspace | Key::Delete),
        _ => false,
    }
}

impl Composer {
    pub(super) fn open_question(&self) -> Option<OpenQuestion> {
        let info = self.info();
        let request = info.requests.user_inputs.first()?;
        if self.requests.guard.is_held(&request.request_id) {
            return None;
        }
        let thread = self.thread_key();
        let asked = self.asked(&thread, &request.request_id);
        let index = asked.map_or(0, |asked| asked.index);
        let question = request.questions.get(index)?;
        Some(OpenQuestion {
            key: question_key(&thread, &request.request_id, &question.question.id),
            index,
            responding: asked.is_some_and(|asked| asked.responding),
            info,
        })
    }

    fn asked(&self, thread: &DraftKey, request_id: &str) -> Option<&Asked> {
        let mut asked = self.requests.asked.iter();
        asked.find(|asked| asked.thread == *thread && asked.request_id == request_id)
    }

    fn asked_mut(&mut self, thread: &DraftKey, request_id: &str) -> Option<&mut Asked> {
        let mut asked = self.requests.asked.iter_mut();
        asked.find(|asked| asked.thread == *thread && asked.request_id == request_id)
    }

    fn open_asked(&mut self, open: &OpenQuestion) -> Option<&mut Asked> {
        let thread = self.thread_key();
        self.asked_mut(&thread, &open.request().request_id)
    }

    pub(super) fn is_question(&self, key: &DraftKey) -> bool {
        self.open_question().is_some_and(|open| open.key == *key)
    }

    /// The approvals on screen: not those that wait until the user stops typing.
    fn shown_approvals<'a>(
        &'a self,
        info: &'a ThreadInfo,
    ) -> impl Iterator<Item = &'a PendingApproval> {
        let approvals = info.requests.approvals.iter();
        approvals.filter(|approval| !self.requests.guard.is_held(&approval.request_id))
    }

    fn is_deciding(&self, thread: &DraftKey, request_id: &str) -> bool {
        let mut deciding = self.requests.deciding.iter();
        deciding.any(|(held, request)| held == thread && request == request_id)
    }

    /// Whether a message sent now declines what the turn waits for.
    pub(super) fn redirects_turn(&self) -> bool {
        self.requests.redirected.is_some() || self.shown_approvals(&self.info()).next().is_some()
    }

    pub(super) fn is_redirecting(&self, key: &DraftKey) -> bool {
        self.requests.redirects.contains_key(key)
    }

    pub(super) fn box_is_disabled(&self) -> bool {
        self.open_question()
            .is_some_and(|open| !open.takes_text() || !open.takes_answers())
    }

    /// What the empty box says while a request waits.
    pub(super) fn request_placeholder(&self) -> Option<&'static str> {
        use crate::i18n::msg;
        let info = self.info();
        if let Some(open) = self.open_question() {
            return Some(if !open.takes_text() {
                msg("Choose an option above")
            } else if open.question().question.options.is_empty() {
                msg("Type your answer")
            } else {
                msg("Type your own answer, or leave this blank to use the selected option")
            });
        }
        let approval = self.shown_approvals(&info).next()?;
        Some(if approval.supports_feedback {
            msg("Send feedback to decline this request")
        } else {
            msg("Send a message to decline and redirect the agent")
        })
    }

    fn answer_drafts(&self, open: &OpenQuestion) -> HashMap<String, PendingUserInputDraftAnswer> {
        let asked = self.asked(&self.thread_key(), &open.request().request_id);
        let answers = asked.map_or(&[][..], |asked| &asked.answers);
        let questions = open.request().questions.iter();
        let drafts = questions.zip(answers).map(|(question, answer)| {
            let draft = self.drafts.get(&answer.key);
            // An emptied suggestion is an answer, also after its draft is gone.
            let was_suggested = question.question.initial_answer.is_some();
            let text = draft.map(|draft| draft.text.clone());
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

    fn progress(&self, open: &OpenQuestion) -> QuestionProgress {
        let questions = &open.request().questions;
        question_progress(questions, &self.answer_drafts(open), open.index)
    }

    /// Follows the requests of the open thread, before the box reads the keys.
    pub(super) fn settle_requests(&mut self, ctx: &Context, backend: Option<&dyn Backend>) {
        let info = self.info();
        let thread = self.thread_key();
        let now = ctx.input(|input| input.time);
        let boxed = editor_id(&self.requests.boxed);
        let had_focus = ctx.memory(|memory| memory.has_focus(boxed));
        self.guard_typing(ctx, &info, &thread, had_focus, (now * 1_000.0) as i64);
        if info.is_loaded() {
            self.close_answered(ctx, &info, &thread);
        }
        self.start_question(&info, &thread);
        if let Some(open) = self.open_question() {
            self.take_digit(ctx, &open);
            let typed = self.drafts.get(&open.key);
            let typed = typed.is_some_and(|draft| !js_trim(&draft.text).is_empty());
            let index = open.index;
            if typed
                && let Some(answer) = self
                    .open_asked(&open)
                    .and_then(|asked| asked.answers.get_mut(index))
                && !answer.picked.is_empty()
            {
                answer.picked.clear();
                self.requests.advance_at = None;
            }
        }
        if let Some((key, at)) = self.requests.advance_at.clone() {
            if !self.is_question(&key) {
                self.requests.advance_at = None;
            } else if now >= at {
                self.requests.advance_at = None;
                self.advance_question(ctx, backend);
            } else {
                ctx.request_repaint_after(Duration::from_secs_f64(at - now));
            }
        }
        self.move_focus(ctx, had_focus);
    }

    fn guard_typing(
        &mut self,
        ctx: &Context,
        info: &ThreadInfo,
        thread: &DraftKey,
        has_focus: bool,
        now: i64,
    ) {
        let guard = &mut self.requests.guard;
        if self.requests.guarded != *thread {
            *guard = TypingGuard::default();
            self.requests.guarded = thread.clone();
        }
        guard.focus(has_focus);
        if has_focus && ctx.input(|input| input.events.iter().any(is_typing)) {
            guard.typed(now);
        }
        if guard.idle_in(now) == Some(0) {
            guard.release();
        }
        let approvals = info.requests.approvals.iter();
        let approvals = approvals.map(|request| &*request.request_id);
        let questions = info.requests.user_inputs.iter();
        let questions = questions.map(|request| &*request.request_id);
        guard.requests(approvals.chain(questions), now);
        if let Some(wait) = guard.idle_in(now) {
            ctx.request_repaint_after(Duration::from_millis(wait.unsigned_abs() + 1));
        }
    }

    /// Moves the keyboard along when the box changes hands.
    fn move_focus(&mut self, ctx: &Context, had_focus: bool) {
        let key = self.active_key();
        let disabled = self.box_is_disabled();
        let id = editor_id(&key);
        let is_focused = ctx.memory(|memory| memory.has_focus(id));
        let requests = &mut self.requests;
        if disabled {
            // egui already took the keyboard from the box in the frame that turned it off.
            let had_it = !requests.disabled && requests.focused;
            requests.keeps_focus |= had_focus || is_focused || had_it;
            ctx.memory_mut(|memory| memory.surrender_focus(id));
        } else {
            let returns = requests.disabled && requests.keeps_focus;
            let is_free = ctx.memory(|memory| memory.focused().is_none());
            let moves = had_focus && requests.boxed != key;
            if moves || (returns && is_free) {
                ctx.memory_mut(|memory| memory.request_focus(id));
            }
            requests.keeps_focus = false;
        }
        requests.focused = !disabled && ctx.memory(|memory| memory.has_focus(id));
        requests.boxed = key;
        requests.disabled = disabled;
    }

    /// Opens the drafts of the next question, with the answers the agent suggests.
    fn start_question(&mut self, info: &ThreadInfo, thread: &DraftKey) {
        let Some(request) = info.requests.user_inputs.first() else {
            return;
        };
        let request_id = &request.request_id;
        if self.requests.guard.is_held(request_id) || self.asked(thread, request_id).is_some() {
            return;
        }
        let mut answers = Vec::with_capacity(request.questions.len());
        for ThreadQuestion { question, .. } in &request.questions {
            let key = question_key(thread, request_id, &question.id);
            if question.allow_custom_answer != Some(false)
                && let Some(suggested) = &question.initial_answer
            {
                let draft = Draft {
                    text: suggested.clone(),
                    ..Draft::default()
                };
                self.drafts.insert(key.clone(), draft);
            }
            answers.push(Answer {
                question_id: question.id.clone(),
                key,
                picked: Vec::new(),
            });
        }
        self.requests.asked.push(Asked {
            thread: thread.clone(),
            request_id: request_id.clone(),
            answers,
            index: 0,
            folded: None,
            responding: false,
        });
        self.menu.reset();
    }

    /// Drops the drafts of questions that no longer wait, answered here or elsewhere. What was
    /// typed for one that closed unanswered goes to the thread's own draft.
    fn close_answered(&mut self, ctx: &Context, info: &ThreadInfo, thread: &DraftKey) {
        let waits = |asked: &Asked| {
            let mut requests = info.requests.user_inputs.iter();
            asked.thread != *thread
                || requests.any(|request| request.request_id == asked.request_id)
        };
        if self.requests.asked.iter().all(waits) {
            return;
        }
        let (waiting, closed) = std::mem::take(&mut self.requests.asked)
            .into_iter()
            .partition(waits);
        self.requests.asked = waiting;
        let closed: Vec<Asked> = closed;
        for asked in closed {
            let unsent = info.requests.unanswered.contains(&asked.request_id);
            for answer in asked.answers {
                let Some(typed) = self.drafts.remove(&answer.key).filter(|_| unsent) else {
                    continue;
                };
                self.set_aside(ctx, thread, &typed.text, typed.contexts);
                let draft = self.drafts.entry(thread.clone()).or_default();
                draft.attachments.extend(typed.attachments);
            }
        }
        self.menu.reset();
    }

    /// Puts text the user typed for a question into the thread's draft.
    fn set_aside(
        &mut self,
        ctx: &Context,
        thread: &DraftKey,
        text: &str,
        contexts: Vec<serde_json::Value>,
    ) {
        let draft = self.drafts.entry(thread.clone()).or_default();
        let next = carry_displaced_answer_into_prompt(&draft.text, text);
        if next == draft.text {
            return;
        }
        draft.text = next;
        for record in contexts {
            if draft.refers_to(&record) {
                draft.add_context(record);
            }
        }
        editor::reset(ctx, editor_id(thread), &draft.text);
    }

    /// The number keys pick options while no field has the keyboard.
    fn take_digit(&mut self, ctx: &Context, open: &OpenQuestion) {
        let asked = self.asked(&self.thread_key(), &open.request().request_id);
        let folded = asked.is_some_and(|asked| asked.folded == Some(open.index));
        if folded || !open.takes_answers() || ctx.text_edit_focused() {
            return;
        }
        let options = open.question().question.options.len().min(NUMBERED);
        let picked = ctx.input_mut(|input| {
            if !input.modifiers.is_none() {
                return None;
            }
            let mut digits = DIGITS.into_iter().take(options);
            digits.position(|key| input.consume_key(eframe::egui::Modifiers::NONE, key))
        });
        if let Some(picked) = picked {
            self.pick_option(ctx, open, picked);
        }
    }

    fn pick_option(&mut self, ctx: &Context, open: &OpenQuestion, option: usize) {
        let question = &open.question().question;
        let Some(option) = question
            .options
            .get(option)
            .filter(|_| open.takes_answers())
        else {
            return;
        };
        let value = option.value.as_deref().unwrap_or(&option.label);
        let picked = self.answer_drafts(open).remove(&question.id);
        // The option replaces what was typed.
        let displaced = self.drafts.get_mut(&open.key).map(|draft| {
            let contexts = draft.used_contexts();
            (std::mem::take(&mut draft.text), contexts)
        });
        if let Some((text, contexts)) = displaced.filter(|(text, _)| !js_trim(text).is_empty()) {
            self.set_aside(ctx, &self.thread_key(), &text, contexts);
            let notice = Notice::info("Your typed text was set aside")
                .then("It will be back in the composer once the question is answered.");
            self.drafts.entry(open.key.clone()).or_default().notice = Some(notice);
        }
        editor::reset(ctx, editor_id(&open.key), "");
        let next = toggle_pending_user_input_option_selection(question, picked.as_ref(), value);
        let index = open.index;
        if let Some(answer) = self
            .open_asked(open)
            .and_then(|asked| asked.answers.get_mut(index))
        {
            answer.picked = next.selected_option_values.unwrap_or_default();
        }
        if question.multi_select != Some(true) {
            let at = ctx.input(|input| input.time) + AUTO_ADVANCE_SECONDS;
            self.requests.advance_at = Some((open.key.clone(), at));
        }
        ctx.request_repaint();
    }

    /// Goes to the next question, or sends the answers after the last.
    pub(super) fn advance_question(&mut self, ctx: &Context, backend: Option<&dyn Backend>) {
        let Some(open) = self.open_question().filter(OpenQuestion::takes_answers) else {
            return;
        };
        let progress = self.progress(&open);
        if !progress.can_submit() {
            return;
        }
        self.requests.advance_at = None;
        ctx.request_repaint();
        if !progress.is_last {
            if let Some(asked) = self.open_asked(&open) {
                asked.index += 1;
            }
            self.menu.reset();
            return;
        }
        let questions = &open.request().questions;
        let Some(answers) = question_answers(questions, &self.answer_drafts(&open)) else {
            return;
        };
        let attachments = questions.iter().filter_map(|question| {
            let id = &question.question.id;
            let key = question_key(&self.thread_key(), &open.request().request_id, id);
            let held = &self.drafts.get(&key)?.attachments;
            (!held.is_empty()).then(|| (id.clone(), held.clone()))
        });
        let response = Response::Answers {
            answers,
            attachments: attachments.collect(),
        };
        self.respond_to_question(ctx, &open, response, backend);
    }
}
