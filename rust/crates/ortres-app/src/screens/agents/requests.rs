//! The questions and approvals a member's session waits for, answered on the Agents page
//! (`MemberRequests.tsx`).

use std::collections::{HashMap, HashSet};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button as KitButton, ButtonVariants as _};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{Icon, Sizable as _, Size};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_client::pending_user_input::PendingUserInputQuestion;
use ortres_client::thread_commands::RequestResponse;
use ortres_client::thread_requests::{
    PendingApproval, PendingThreadRequests, PendingUserInput, ThreadQuestion,
    pending_thread_requests,
};
use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};

use super::strings::{self as s, with};
use super::workspace::document::{self as document, text};
use super::workspace::{PageEvent, Workspace};
use crate::live;
use crate::screens::thread::page::ThreadContext;
use crate::theme::Theme;
use crate::ui::input::input_state;
use crate::ui::{Button, ButtonSize, ButtonVariant, InputField, InputSize};

const DECISIONS: [(&str, &str, ButtonVariant); 3] = [
    ("decline", s::DENY, ButtonVariant::Outline),
    (
        "acceptForSession",
        s::ALLOW_FOR_SESSION,
        ButtonVariant::Outline,
    ),
    ("accept", s::ALLOW, ButtonVariant::Default),
];

/// What the user chose or typed for one question.
struct Draft {
    picked: Vec<String>,
    input: Entity<InputState>,
    _typed: Subscription,
}

/// A request and one of its questions.
type Key = (String, String);

pub struct MemberRequests {
    workspace: Entity<Workspace>,
    context: Entity<ThreadContext>,
    agent: String,
    waiting: PendingThreadRequests,
    drafts: HashMap<Key, Draft>,
    /// Requests that were answered, until the thread closes them.
    sent: HashSet<String>,
    _context: Subscription,
}

/// `questionAnswer`: typed text wins over picked options.
fn question_answer(
    question: &PendingUserInputQuestion,
    picked: &[String],
    typed: &str,
) -> Option<Value> {
    let typed = js_trim(typed);
    if !typed.is_empty() {
        return Some(json!(typed));
    }
    let first = picked.first()?;
    Some(match question.multi_select {
        Some(true) => json!(picked),
        _ => json!(first),
    })
}

/// The requests that are answered here. Questions answered by the next message end the run, so
/// they reach the chat as its reply.
fn answerable(mut requests: PendingThreadRequests) -> PendingThreadRequests {
    requests
        .user_inputs
        .retain(|request| request.answerable && !request.dismissible);
    requests.approvals.retain(|request| request.live);
    requests.unanswered.clear();
    requests
}

impl MemberRequests {
    pub fn new(
        workspace: Entity<Workspace>,
        context: Entity<ThreadContext>,
        agent: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let follow = cx.observe_in(&context, window, |this, _, window, cx| {
            this.read(window, cx);
        });
        let mut this = Self {
            workspace,
            context,
            agent,
            waiting: PendingThreadRequests::default(),
            drafts: HashMap::new(),
            sent: HashSet::new(),
            _context: follow,
        };
        this.read(window, cx);
        this
    }

    fn read(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = (self.context.read(cx).timeline()).map(|timeline| timeline.state());
        let waiting = state
            .as_ref()
            .and_then(|state| state.projection.as_ref())
            .map(pending_thread_requests)
            .unwrap_or_default();
        self.take(waiting, window, cx);
    }

    fn take(
        &mut self,
        waiting: PendingThreadRequests,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let waiting = answerable(waiting);
        if self.waiting == waiting {
            return;
        }
        let mut drafts = HashMap::new();
        for request in &waiting.user_inputs {
            for question in &request.questions {
                let key = (request.request_id.clone(), question.question.id.clone());
                let draft = match self.drafts.remove(&key) {
                    Some(draft) => draft,
                    None => Self::draft(key.clone(), window, cx),
                };
                drafts.insert(key, draft);
            }
        }
        self.drafts = drafts;
        self.sent.retain(|id| {
            let mut questions = waiting.user_inputs.iter().map(|it| &it.request_id);
            let mut approvals = waiting.approvals.iter().map(|it| &it.request_id);
            questions.any(|held| held == id) || approvals.any(|held| held == id)
        });
        self.waiting = waiting;
        cx.notify();
    }

    fn draft(key: Key, window: &mut Window, cx: &mut Context<Self>) -> Draft {
        let input = input_state(window, cx, s::TYPE_AN_ANSWER);
        let typed = cx.subscribe(&input, move |this, input, event, cx| {
            if matches!(event, InputEvent::Change) {
                let has_words = !input.read(cx).value().is_empty();
                if let Some(draft) = this.drafts.get_mut(&key).filter(|_| has_words) {
                    draft.picked.clear();
                }
                cx.notify();
            }
        });
        Draft {
            picked: Vec::new(),
            input,
            _typed: typed,
        }
    }

    /// Takes an option of a question, or gives it back.
    fn pick(&mut self, key: &Key, value: &str, many: bool, window: &mut Window, cx: &mut App) {
        let Some(draft) = self.drafts.get_mut(key) else {
            return;
        };
        if draft.picked.iter().any(|picked| picked == value) {
            draft.picked.retain(|picked| picked != value);
        } else {
            if !many {
                draft.picked.clear();
            }
            draft.picked.push(value.to_owned());
        }
        draft
            .input
            .update(cx, |input, cx| input.set_value("", window, cx));
    }

    /// What goes out for a request; `None` while a question still needs an answer.
    fn answers(&self, request: &PendingUserInput, cx: &App) -> Option<Map<String, Value>> {
        let mut answers = Map::new();
        for ThreadQuestion { question, .. } in &request.questions {
            let key = (request.request_id.clone(), question.id.clone());
            let answer = self.drafts.get(&key).and_then(|draft| {
                question_answer(question, &draft.picked, &draft.input.read(cx).value())
            });
            match answer {
                Some(answer) => {
                    answers.insert(question.id.clone(), answer);
                }
                None if question.required == Some(false) => {}
                None => return None,
            }
        }
        Some(answers)
    }

    fn respond(
        &mut self,
        request: &str,
        response: RequestResponse,
        failed: &'static str,
        cx: &mut Context<Self>,
    ) {
        let thread = self.context.read(cx).thread_id().map(str::to_owned);
        let Some(thread) = thread.filter(|_| self.sent.insert(request.to_owned())) else {
            return;
        };
        cx.notify();
        let (request, asked) = (request.to_owned(), request.to_owned());
        live::run(
            cx,
            |data| async move {
                let commands = data.thread_commands()?;
                Ok(commands.respond(&thread, &asked, response).await)
            },
            move |this, result, cx| {
                let why = match result {
                    Ok(Ok(_)) => return,
                    Ok(Err(error)) => error.to_string(),
                    Err(error) => error.to_string(),
                };
                this.sent.remove(&request);
                this.workspace.update(cx, |_, cx| {
                    cx.emit(PageEvent::Failed(failed.to_owned(), why));
                });
                cx.notify();
            },
        );
    }

    fn card(&self, icon: IconName, title: String, theme: &Theme) -> Div {
        div()
            .rounded(theme.sizes.radius_xl)
            .border_1()
            .border_color(theme.colors.warning.opacity(0.4))
            .bg(theme.colors.warning.opacity(0.08))
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_size(theme.typography.text_2xs)
                    .font_weight(FontWeight::MEDIUM)
                    .child(
                        Icon::new(icon)
                            .size(px(14.))
                            .flex_none()
                            .text_color(theme.colors.warning),
                    )
                    .child(div().min_w_0().child(title)),
            )
    }

    fn question(
        &self,
        name: &str,
        request: &PendingUserInput,
        theme: &Theme,
        cx: &Context<Self>,
    ) -> Div {
        let id = &request.request_id;
        let questions = request.questions.iter().map(|asked| {
            let question = &asked.question;
            let key = (id.clone(), question.id.clone());
            let draft = self.drafts.get(&key);
            let many = question.multi_select == Some(true);
            let options = question.options.iter().enumerate().map(|(at, option)| {
                let value = option.value.as_ref().unwrap_or(&option.label).clone();
                let selected = draft.is_some_and(|draft| draft.picked.contains(&value));
                let detail = asked.details.get(at);
                let detail = detail.and_then(|detail| detail.description.clone());
                let key = key.clone();
                let name = format!("member-option-{id}-{}-{at}", question.id);
                KitButton::new(ElementId::Name(name.into()))
                    .with_size(Size::XSmall)
                    .map(|this| match selected {
                        true => this.primary(),
                        false => this.secondary().outline(),
                    })
                    .toggled(selected)
                    .label(option.label.clone())
                    .when_some(detail, |this, detail| this.tooltip(detail))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.pick(&key, &value, many, window, cx);
                        cx.notify();
                    }))
            });
            let options = (!question.options.is_empty())
                .then(|| div().flex().flex_wrap().gap_1().children(options));
            let field = draft
                .filter(|_| question.allow_custom_answer != Some(false))
                .map(|draft| {
                    let name_of = format!("member-answer-{id}-{}", question.id);
                    InputField::new(name_of, draft.input.clone())
                        .size(InputSize::Sm)
                        .aria_label(with(s::ANSWER_FOR, "name", name))
                });
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(div().text_xs().child(asked.text.clone()))
                .children(options)
                .children(field)
        });
        let questions: Vec<Div> = questions.collect();
        let answers = self.answers(request, cx);
        let sent = id.clone();
        let send = Button::new(format!("member-send-{id}"))
            .label(s::SEND_ANSWER)
            .size(ButtonSize::Xs)
            .disabled(answers.is_none() || self.sent.contains(id))
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(answers) = answers.clone() {
                    let attachments = Map::new();
                    let response = RequestResponse::Answers {
                        answers,
                        attachments,
                    };
                    this.respond(&sent, response, s::ANSWER_FAILED, cx);
                }
            }));
        self.card(
            IconName::CircleQuestionMark,
            with(s::IS_ASKING, "name", name),
            theme,
        )
        .child(div().flex().flex_col().gap_3().children(questions))
        .child(div().flex().justify_end().child(send))
    }

    fn approval(
        &self,
        name: &str,
        request: &PendingApproval,
        theme: &Theme,
        cx: &Context<Self>,
    ) -> Div {
        let id = &request.request_id;
        let detail = request.detail.clone().map(|detail| {
            div()
                .id(ElementId::Name(format!("member-detail-{id}").into()))
                .max_h(px(128.))
                .overflow_y_scroll()
                .rounded(theme.sizes.radius_md)
                .bg(theme.colors.muted)
                .px_2()
                .py_1()
                .font_family(theme.typography.code_font_family.clone())
                .text_size(theme.typography.text_3xs)
                .child(detail)
        });
        let reason = request.reason.clone().map(|reason| {
            div()
                .text_size(theme.typography.text_3xs)
                .text_color(theme.colors.muted_foreground)
                .child(reason)
        });
        let choices = DECISIONS.map(|(decision, label, variant)| {
            let asked = id.clone();
            Button::new(format!("member-{decision}-{id}"))
                .label(label)
                .variant(variant)
                .size(ButtonSize::Xs)
                .disabled(self.sent.contains(id))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let response = RequestResponse::Approval {
                        decision: decision.to_owned(),
                        feedback: None,
                    };
                    this.respond(&asked, response, s::DECISION_FAILED, cx);
                }))
        });
        self.card(
            IconName::ShieldQuestionMark,
            with(s::NEEDS_APPROVAL, "name", name),
            theme,
        )
        .children(detail)
        .children(reason)
        .child(
            div()
                .flex()
                .flex_wrap()
                .justify_end()
                .gap_1()
                .children(choices),
        )
    }
}

impl Render for MemberRequests {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let workspace = self.workspace.read(cx);
        let nothing = self.waiting.user_inputs.is_empty() && self.waiting.approvals.is_empty();
        let agent = document::agent(workspace.doc(), &self.agent);
        let (false, true, Some(agent)) = (nothing, workspace.can_operate(), agent) else {
            return Empty.into_any_element();
        };
        let theme = Theme::installed(cx).clone();
        let name = text(agent, "name");
        let questions = self.waiting.user_inputs.iter();
        let questions: Vec<Div> = questions
            .map(|request| self.question(name, request, &theme, cx))
            .collect();
        let approvals = self.waiting.approvals.iter();
        let approvals: Vec<Div> = approvals
            .map(|request| self.approval(name, request, &theme, cx))
            .collect();
        let most = (window.viewport_size().height * 0.4).min(px(384.));
        div()
            .id("member-requests")
            .mb_2()
            .max_h(most)
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_2()
            .children(questions)
            .children(approvals)
            .into_any_element()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use core::prelude::v1::test;

    use gpui_kit::test::TestWindowExt as _;

    use super::*;
    use crate::screens::agents::overview::session::thread_context;
    use crate::screens::agents::recorded_workspace;
    use crate::screens::thread::composer::recorded;

    fn open<'a>(
        lists: &Value,
        cx: &'a mut TestAppContext,
    ) -> (Entity<MemberRequests>, &'a mut VisualTestContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
        });
        let workspace = cx.new(|_| recorded_workspace());
        let waiting = pending_thread_requests(&recorded::projection(lists));
        let (view, cx) = cx.add_window_view(|window, cx| {
            let context = thread_context("thread-leo", cx);
            let mut view = MemberRequests::new(workspace, context, "leo".into(), window, cx);
            view.take(waiting, window, cx);
            view
        });
        cx.simulate_resize(size(px(900.), px(1600.)));
        (view, cx)
    }

    fn click(id: &str, cx: &mut VisualTestContext) {
        let id = SharedString::from(id.to_owned());
        cx.update(|window, cx| {
            window.render_frame(cx);
            window.click(ElementId::Name(id), cx);
        });
        cx.run_until_parked();
    }

    #[test]
    fn typed_words_win_over_picked_options() {
        let mut question = PendingUserInputQuestion {
            id: "q".into(),
            options: Vec::new(),
            multi_select: Some(false),
            min_selections: None,
            max_selections: None,
            allow_custom_answer: None,
            initial_answer: None,
            required: None,
        };
        let picked = ["a".to_owned(), "b".to_owned()];
        assert_eq!(question_answer(&question, &[], "  "), None);
        assert_eq!(question_answer(&question, &picked, " "), Some(json!("a")));
        assert_eq!(question_answer(&question, &picked, " c "), Some(json!("c")));
        question.multi_select = Some(true);
        assert_eq!(
            question_answer(&question, &picked, ""),
            Some(json!(["a", "b"]))
        );
    }

    #[test]
    fn only_live_requests_are_answered_here() {
        let mut lists = recorded::question();
        lists["runtimeRequests"][0]["responseCapability"]["type"] = json!("message");
        let held = answerable(pending_thread_requests(&recorded::projection(&lists)));
        assert!(held.user_inputs.is_empty());
        let mut lists = recorded::approval();
        lists["runtimeRequests"][0]["responseCapability"]["type"] = json!("not_resumable");
        let held = answerable(pending_thread_requests(&recorded::projection(&lists)));
        assert!(held.approvals.is_empty());
    }

    #[gpui_kit::test]
    fn a_question_goes_out_once_each_part_has_an_answer(cx: &mut TestAppContext) {
        let (view, cx) = open(&recorded::question(), cx);
        let answers = |view: &MemberRequests, cx: &App| {
            view.answers(&view.waiting.user_inputs[0], cx)
                .map(Value::Object)
        };
        click("member-option-q-one-1", cx);
        click("member-option-q-one-0", cx);
        view.read_with(cx, |view, cx| {
            let key = ("q".to_owned(), "one".to_owned());
            assert_eq!(view.drafts[&key].picked, ["On the server"]);
            assert_eq!(answers(view, cx), None);
        });
        cx.update(|window, cx| {
            let key = ("q".to_owned(), "two".to_owned());
            let input = view.read(cx).drafts[&key].input.clone();
            input.update(cx, |input, cx| input.focus(window, cx));
            window.render_frame(cx);
        });
        cx.simulate_input("Todo");
        cx.run_until_parked();
        view.read_with(cx, |view, cx| {
            assert_eq!(
                answers(view, cx),
                Some(json!({ "one": "On the server", "two": "Todo" }))
            );
        });
    }

    #[gpui_kit::test]
    fn an_approval_that_could_not_be_sent_can_be_given_again(cx: &mut TestAppContext) {
        let (view, cx) = open(&recorded::approval(), cx);
        let failures = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let heard = failures.clone();
        cx.update(|_, cx| {
            let workspace = view.read(cx).workspace.clone();
            cx.subscribe(&workspace, move |_, event: &PageEvent, _| {
                heard.borrow_mut().push(event.clone());
            })
            .detach();
        });
        // There is no server here.
        click("member-accept-a", cx);
        assert!(matches!(
            failures.borrow().as_slice(),
            [PageEvent::Failed(title, _)] if title == s::DECISION_FAILED
        ));
        view.read_with(cx, |view, _| assert!(view.sent.is_empty()));
    }
}
