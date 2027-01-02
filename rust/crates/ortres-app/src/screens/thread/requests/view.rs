//! Draws the cards above the box, the approval rows of the timeline and the buttons of a
//! question.

use std::collections::HashSet;

use gpui_kit::assets::IconName;
use gpui_kit::base::text::TextView;
use gpui_kit::component::Icon;
use gpui_kit::component::kbd::Kbd;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_client::thread_requests::{
    ApprovalOption, FULL_ACCESS_OVERRIDE_QUESTION, PendingApproval,
    full_access_override_explanation,
};

use super::respond::Response;
use super::state::{NUMBERED, OpenQuestion};
use super::strings as copy;
use crate::screens::thread::composer::banner::{Banner, Tone};
use crate::screens::thread::composer::control::mark;
use crate::screens::thread::composer::popup::{Choice, Edge, PopupKind, anchored};
use crate::screens::thread::composer::state::Composer;
use crate::screens::thread::timeline::split::with_line_breaks;
use crate::theme::Theme;
use crate::ui::markdown::{MarkdownOptions, markdown_view};
use crate::ui::{ButtonSize, ButtonVariant, IconButton, InlineButton, InlineButtonTone, Tooltip};

/// `max-h-80`
const CARDS_HEIGHT: Pixels = px(320.);
const DETAIL_HEIGHT: Pixels = px(160.);
const QUESTION_HEIGHT: Pixels = px(384.);

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ApprovalsShown {
    /// Requests that wait until the user stops typing.
    pub held: HashSet<String>,
    deciding: HashSet<(String, String)>,
    /// The open list of rare answers and its highlighted row.
    more: Option<(PopupKind, usize)>,
    can_operate: bool,
}

/// `APPROVAL_PRESENTATION`
fn presentation(kind: &str) -> (IconName, &'static str) {
    match kind {
        "command" => (IconName::Terminal, "Command approval"),
        "file-change" => (IconName::SquarePen, "File change approval"),
        "file-read" => (IconName::Eye, "File read approval"),
        "mcp-elicitation" => (IconName::Hammer, "App access approval"),
        _ => (IconName::Wrench, "App permission approval"),
    }
}

fn full_access_question(request_id: &str, reason: &str) -> Stateful<Div> {
    let explanation = full_access_override_explanation(reason);
    div()
        .id(SharedString::from(format!("approval-why-{request_id}")))
        .tooltip(move |window, cx| Tooltip::new(explanation).build(window, cx))
        .child(FULL_ACCESS_OVERRIDE_QUESTION)
}

/// `DEFAULT_APPROVAL_OPTIONS`; a provider's own choices come in its own words.
pub(super) fn options(approval: &PendingApproval) -> Vec<ApprovalOption> {
    if let Some(options) = &approval.options {
        return options.clone();
    }
    [
        ("cancel", "Cancel"),
        ("decline", "Decline"),
        ("acceptForSession", "Always allow this session"),
        ("accept", "Approve"),
    ]
    .map(|(decision, label)| ApprovalOption {
        decision: decision.to_owned(),
        label: label.to_owned(),
        warning: None,
    })
    .into()
}

fn is_primary(option: &ApprovalOption) -> bool {
    matches!(&*option.decision, "decline" | "accept")
}

impl Composer {
    pub fn draw_requests(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::installed(cx);
        let (width, gutter) = (
            theme.sizes.chat_content_max_width,
            theme.sizes.workspace_gutter,
        );
        let mut cards: Vec<AnyElement> = Vec::new();
        let children: Vec<(String, String, PendingApproval, Option<SharedString>)> = self
            .requests
            .children
            .iter()
            .flat_map(|child| {
                child.approvals.iter().map(|approval| {
                    let error = child.error.as_ref();
                    let error = error.filter(|(id, _)| *id == approval.request_id);
                    let error = error.map(|(_, notice)| {
                        notice
                            .detail
                            .clone()
                            .unwrap_or_else(|| notice.title.clone())
                    });
                    (
                        child.id.clone(),
                        child.title.clone(),
                        approval.clone(),
                        error,
                    )
                })
            })
            .collect();
        for (thread_id, from, approval, error) in children {
            cards.push(self.child_approval(&thread_id, &from, &approval, error, cx));
        }
        if cards.is_empty() {
            return Empty.into_any_element();
        }
        // The list of rare answers hangs over the cards, so they scroll only when it is closed.
        let more_is_open = matches!(
            self.popup.as_ref().map(|popup| &popup.kind),
            Some(PopupKind::MoreAnswers(_))
        );
        div()
            .w_full()
            .px(gutter)
            .flex()
            .justify_center()
            .child(
                div()
                    .id("approvals")
                    .w_full()
                    .max_w(width)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .pb_2()
                    .max_h(CARDS_HEIGHT)
                    .when(!more_is_open, |cards| cards.overflow_y_scroll())
                    .children(cards),
            )
            .into_any_element()
    }

    /// What the rows of this thread's approvals draw from, to tell when they changed.
    pub fn approvals_shown(&self, cx: &App) -> ApprovalsShown {
        let approvals = self.info.requests.approvals.iter();
        let shown: HashSet<&str> = self
            .shown_approvals()
            .map(|approval| approval.request_id.as_str())
            .collect();
        let held = approvals
            .map(|approval| approval.request_id.as_str())
            .filter(|id| !shown.contains(id));
        let more = self
            .popup
            .as_ref()
            .filter(|popup| matches!(popup.kind, PopupKind::MoreAnswers(_)));
        ApprovalsShown {
            held: held.map(str::to_owned).collect(),
            deciding: self.requests.deciding.clone(),
            more: more.map(|popup| (popup.kind.clone(), popup.highlighted)),
            can_operate: self.can_operate(cx),
        }
    }

    /// What is asked for, word for word.
    fn approval_detail(&self, approval: &PendingApproval, words: String, cx: &App) -> AnyElement {
        let theme = Theme::installed(cx);
        div()
            .id(SharedString::from(format!(
                "approval-detail-{}",
                approval.request_id
            )))
            .min_w_0()
            .max_h(DETAIL_HEIGHT)
            .overflow_y_scroll()
            .font_family(theme.typography.code_font_family.clone())
            .text_xs()
            .line_height(px(20.))
            .text_color(theme.colors.foreground)
            .child(words)
            .into_any_element()
    }

    /// `TimelinePendingApprovalRow`: a request of this thread, as a line of its work.
    pub fn own_approval(
        &mut self,
        approval: &PendingApproval,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let thread_id = self.thread_id().unwrap_or_default().to_owned();
        let colors = Theme::installed(cx).colors;
        let request_id = &approval.request_id;
        let (icon, title) = presentation(&approval.kind);
        let words = approval.detail.clone().unwrap_or_else(|| title.to_owned());
        let muted = |text: String| div().text_color(colors.muted_foreground).child(text);
        let answers = div().flex().flex_wrap().items_center().gap_x_2().gap_y_1();
        let answers = if approval.live {
            answers
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_color(colors.warning)
                        .child(Icon::new(IconName::Shield).size(px(12.)))
                        .child(copy::WAITING),
                )
                .child(muted("·".to_owned()))
                .children(self.approval_actions(&thread_id, approval, cx))
        } else {
            answers.child(div().text_color(colors.warning).child(copy::GONE))
        };
        let question = approval.full_access_override.as_ref();
        let question = question.map(|reason| {
            full_access_question(request_id, reason)
                .text_color(colors.muted_foreground)
                .hover(|question| question.text_color(colors.foreground))
        });
        div()
            .id(SharedString::from(format!("approval-{request_id}")))
            .role(Role::Group)
            .aria_label(title)
            .flex_none()
            // The frame of a work row (`WorkLogRow`), so that the icons line up.
            .px_0p5()
            .py_0p5()
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap_1p5()
                    .child(
                        div()
                            .flex_none()
                            .w_6()
                            .h(px(20.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(Icon::new(icon).size(px(16.)).text_color(colors.icon_muted)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(self.approval_detail(approval, words, cx)),
                    ),
            )
            .child(
                div()
                    .ml(px(30.))
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .pb_1()
                    .text_xs()
                    .children(approval.app_name.clone().map(muted))
                    .children(approval.reason.clone().map(muted))
                    .child(answers.children(question)),
            )
            .into_any_element()
    }

    /// `ChildApproval`: a request of the thread `thread_id`, which this one started.
    fn child_approval(
        &mut self,
        thread_id: &str,
        from: &str,
        approval: &PendingApproval,
        error: Option<SharedString>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::installed(cx);
        let (colors, sizes) = (theme.colors, theme.sizes);
        let heading = format!("Approval needed from {from}");
        let detail = approval.detail.clone();
        let words = detail.unwrap_or_else(|| approval.kind.clone());
        let muted = |text: String| div().text_color(colors.muted_foreground).child(text);
        let explanation = approval.full_access_override.as_ref();
        let explanation =
            explanation.map(|reason| muted(full_access_override_explanation(reason).to_owned()));
        let gone = (!approval.live).then(|| muted(copy::CHILD_GONE.to_owned()));
        let actions = self.approval_actions(thread_id, approval, cx);
        div()
            .id(SharedString::from(format!(
                "approval-{}",
                approval.request_id
            )))
            .role(Role::Group)
            .aria_label(format!("Approval from {from}"))
            .flex_none()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded(sizes.radius_lg)
            .border_1()
            .border_color(colors.border)
            .bg(colors.background)
            .text_xs()
            .child(div().font_weight(FontWeight::MEDIUM).child(heading))
            .child(self.approval_detail(approval, words, cx))
            .children(approval.app_name.clone().map(muted))
            .children(gone)
            .children(approval.reason.clone().map(muted))
            .children(explanation)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .children(actions),
            )
            .children(error.map(|error| div().text_color(colors.destructive).child(error)))
            .into_any_element()
    }

    fn approval_actions(
        &mut self,
        thread_id: &str,
        approval: &PendingApproval,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let request_id = &approval.request_id;
        let disabled =
            !approval.live || self.is_deciding(thread_id, request_id) || !self.can_operate(cx);
        let options = options(approval);
        let mut buttons = Vec::new();
        for option in options.iter().filter(|option| is_primary(option)) {
            let ids = (thread_id.to_owned(), request_id.clone());
            let decision = option.decision.clone();
            let id = format!("approval-{decision}-{request_id}");
            let button = InlineButton::new(id.clone(), option.label.clone())
                .tone(if option.decision == "accept" {
                    InlineButtonTone::Default
                } else {
                    InlineButtonTone::Muted
                })
                .disabled(disabled)
                .on_click(cx.listener(move |this, _, window, cx| {
                    let (thread_id, request_id) = ids.clone();
                    this.decide(thread_id, request_id, decision.clone(), window, cx);
                }));
            let button = match option.warning.clone().map(SharedString::from) {
                Some(warning) => div()
                    .id(SharedString::from(format!("{id}-tip")))
                    .tooltip(move |window, cx| Tooltip::new(warning.clone()).build(window, cx))
                    .child(button.icon(IconName::TriangleAlert))
                    .into_any_element(),
                None => button.into_any_element(),
            };
            buttons.push(button);
        }
        if options.iter().any(|option| !is_primary(option)) {
            let kind = PopupKind::MoreAnswers(request_id.clone());
            let popup = self.popup_is(&kind).then(|| {
                let rows = options.iter().filter(|option| !is_primary(option));
                let rows = rows.map(|option| {
                    let row = Choice::new(option.label.clone()).disabled(disabled);
                    match &option.warning {
                        Some(warning) => row.warning(warning.clone()),
                        None => row,
                    }
                });
                self.choices("approval-more", rows.collect(), Self::answer_rarely, cx)
            });
            let button = InlineButton::new(format!("approval-more-{request_id}"), copy::MORE)
                .tone(InlineButtonTone::Muted)
                .disabled(disabled)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.toggle_popup(kind.clone(), None, window, cx);
                }));
            buttons.push(anchored(button, Edge::Right, popup).into_any_element());
        }
        buttons
    }

    /// Takes a choice from the list of rare answers.
    fn answer_rarely(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(PopupKind::MoreAnswers(asked)) =
            self.popup.as_ref().map(|popup| popup.kind.clone())
        else {
            return;
        };
        let own = self.info.requests.approvals.iter();
        let own = own.map(|approval| (self.thread_id().unwrap_or_default(), approval));
        let children = self.requests.children.iter().flat_map(|child| {
            let approvals = child.approvals.iter();
            approvals.map(|approval| (child.id.as_str(), approval))
        });
        let found = own
            .chain(children)
            .find(|(_, approval)| approval.request_id == asked)
            .and_then(|(thread_id, approval)| {
                let mut rare = options(approval)
                    .into_iter()
                    .filter(|option| !is_primary(option));
                Some((thread_id.to_owned(), rare.nth(index)?.decision))
            });
        self.close_popup(window, cx);
        if let Some((thread_id, decision)) = found {
            self.decide(thread_id, asked, decision, window, cx);
        }
    }

    /// `ComposerPendingUserInputPanel`: the question that the box answers, on top of it.
    pub fn question(&mut self, open: &OpenQuestion, cx: &mut Context<Self>) -> Banner {
        let theme = Theme::installed(cx);
        let (colors, small) = (theme.colors, theme.typography.text_2xs);
        let request = open.request();
        let asked = open.question();
        let total = request.questions.len();
        let selected = self.selected(open, cx);
        let count = asked.question.options.len().min(NUMBERED);
        let focus = self.requests_focus(cx);
        let toggle = Icon::new(IconName::ChevronDown)
            .size(px(14.))
            .text_color(colors.muted_foreground)
            .when(open.folded, |icon| {
                icon.rotate(radians(std::f32::consts::PI))
            });
        let dismiss = request.dismissible.then(|| {
            IconButton::new("question-dismiss", IconName::X)
                .label(copy::DISMISS_TIP)
                .tooltip(copy::DISMISS_TIP)
                .size(ButtonSize::IconXs)
                .variant(ButtonVariant::Ghost)
                .disabled(open.responding)
                .on_click(cx.listener(|this, _, window, cx| {
                    cx.stop_propagation();
                    if let Some(open) = this.open_question() {
                        this.respond_to_question(&open, Response::Dismiss, window, cx);
                    }
                }))
        });
        let options = (!open.folded).then(|| {
            let rows = (0..asked.question.options.len())
                .map(|index| self.question_option(open, index, selected[index], cx));
            rows.collect::<Vec<_>>()
        });
        let header = div()
            .id("question-fold")
            .role(Role::Button)
            .aria_label(if open.folded {
                copy::UNFOLD
            } else {
                copy::FOLD
            })
            .aria_expanded(!open.folded)
            .tab_index(0)
            .cursor_pointer()
            .min_h(px(24.))
            .px_4()
            .py(px(6.))
            .flex()
            .items_center()
            .gap_1()
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                let Some(open) = this.open_question() else {
                    return;
                };
                if let Some(asked) = this.asked_mut(&open.request().request_id) {
                    asked.folded = (!open.folded).then_some(open.index);
                }
                cx.notify();
            }))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(colors.muted_foreground)
                    .when(open.folded, |header| header.max_w(relative(0.5)))
                    .child(asked.header.clone()),
            )
            .when(open.folded, |line| {
                line.child(div().text_color(colors.muted_foreground).child("·"))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(colors.secondary_label)
                            .child(asked.text.clone()),
                    )
            })
            .child(
                div()
                    .flex_none()
                    .ml_auto()
                    .flex()
                    .items_center()
                    .gap_1()
                    .when(total > 1, |actions| {
                        actions.child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .text_size(small)
                                .text_color(colors.muted_foreground)
                                .child(format!("{}/{total}", open.index + 1)),
                        )
                    })
                    .child(toggle)
                    .children(dismiss),
            );
        let body = options.map(|options| {
            div()
                .id("question-options")
                .max_h(QUESTION_HEIGHT)
                .overflow_y_scroll()
                .pl(px(22.))
                .pr_4()
                .pb_1()
                .child(
                    div()
                        .pt(px(2.))
                        .text_color(colors.foreground.opacity(0.85))
                        .child(self.prose(
                            format!("question-text-{}-{}", request.request_id, open.index),
                            &asked.text,
                        )),
                )
                .child(div().ml(px(-6.)).mt(px(6.)).children(options))
        });
        let panel = div()
            .id("question-panel")
            .role(Role::Group)
            .aria_label(asked.text.clone())
            .track_focus(&focus)
            // The number keys pick an option while no text field has the keyboard.
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                let Some(key) = question_key(event, count) else {
                    return;
                };
                if !this.requests_focus(cx).is_focused(window) {
                    return;
                }
                match key {
                    QuestionKey::Pick(option) => {
                        cx.stop_propagation();
                        this.pick_option(option, window, cx);
                    }
                    QuestionKey::Advance => this.advance_question(window, cx),
                }
            }))
            .child(header)
            .children(body);
        Banner::new("question", Tone::Neutral, panel)
    }

    /// The agent's words as Markdown, with its line breaks kept.
    fn prose(&self, id: String, text: &str) -> TextView {
        let options = MarkdownOptions {
            cwd: self.cwd(),
            thread_id: self.thread_id().map(str::to_owned),
            ..MarkdownOptions::default()
        };
        let source = with_line_breaks(text).unwrap_or_else(|| text.to_owned());
        markdown_view(SharedString::from(id), source, options)
    }

    fn question_option(
        &self,
        open: &OpenQuestion,
        index: usize,
        is_selected: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::installed(cx);
        let (colors, sizes, small) = (theme.colors, theme.sizes, theme.typography.text_2xs);
        let asked = open.question();
        let label = asked.question.options[index].label.clone();
        let detail = asked.details.get(index);
        let description = detail
            .and_then(|detail| detail.description.clone())
            .filter(|description| *description != label);
        let preview = detail.and_then(|detail| detail.preview.clone());
        let is_enabled = open.takes_answers();
        let is_multiple = asked.question.multi_select == Some(true);
        // As high as the label's line, so that both stay on it.
        let slot = || div().flex_none().h(px(20.)).flex().items_center();
        let row = div()
            .id(("question-option", index))
            .role(if is_multiple {
                Role::CheckBox
            } else {
                Role::RadioButton
            })
            .aria_label(label.clone())
            .aria_selected(is_selected)
            .w_full()
            .flex()
            .items_start()
            .gap(px(10.))
            .py(px(6.))
            .pl(px(6.))
            .rounded(sizes.radius_md)
            .text_color(if is_selected {
                colors.foreground
            } else {
                colors.foreground.opacity(0.7)
            })
            .when(!is_enabled, |row| row.opacity(0.5))
            .when(is_enabled, |row| {
                row.tab_index(0)
                    .cursor_pointer()
                    .when(!is_selected, |row| {
                        row.hover(|row| row.bg(colors.muted.opacity(0.3)))
                    })
                    .focus_visible(|row| row.bg(colors.muted.opacity(0.3)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.pick_option(index, window, cx);
                    }))
            })
            .child(slot().child(mark(is_selected, is_multiple, cx)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_sm()
                            .line_height(px(20.))
                            .font_weight(FontWeight::MEDIUM)
                            .child(label),
                    )
                    .children(description.map(|description| {
                        div()
                            .text_size(small)
                            .text_color(colors.secondary_label)
                            .child(description)
                    })),
            )
            .when(index < NUMBERED, |row| {
                let key = Kbd::label((index + 1).to_string());
                row.child(slot().w(px(24.)).justify_center().child(key))
            });
        div()
            .child(row)
            .children(preview.map(|preview| {
                div()
                    .pl_8()
                    .pr_2()
                    .pb(px(6.))
                    .text_xs()
                    .text_color(colors.foreground.opacity(0.7))
                    .child(self.prose(
                        format!(
                            "question-preview-{}-{}-{index}",
                            open.request().request_id,
                            open.index
                        ),
                        &preview,
                    ))
            }))
            .into_any_element()
    }
}

/// What a key-down on the question panel does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum QuestionKey {
    Pick(usize),
    Advance,
}

/// Numbers pick an option and Enter advances. Repeats of a held key do nothing.
pub(super) fn question_key(event: &KeyDownEvent, count: usize) -> Option<QuestionKey> {
    if event.is_held {
        return None;
    }
    let digit = event.keystroke.key.parse::<usize>().ok();
    if !event.keystroke.modifiers.modified()
        && let Some(option) = digit.and_then(|digit| digit.checked_sub(1))
        && option < count
    {
        return Some(QuestionKey::Pick(option));
    }
    (event.keystroke.key == "enter").then_some(QuestionKey::Advance)
}
