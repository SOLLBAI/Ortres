//! Draws the cards above the box and the buttons of a question.

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_client::thread_requests::{
    ApprovalOption, FULL_ACCESS_OVERRIDE_QUESTION, PendingApproval,
    full_access_override_explanation,
};

use super::respond::Response;
use super::state::{NUMBERED, OpenQuestion};
use super::strings as copy;
use crate::screens::thread::composer::popup::{Choice, Edge, PopupKind, anchored};
use crate::screens::thread::composer::state::Composer;
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant, IconButton, Tooltip};

/// `max-h-80`
const CARDS_HEIGHT: Pixels = px(320.);
const DETAIL_HEIGHT: Pixels = px(160.);

/// `APPROVAL_PRESENTATION`
fn title(kind: &str) -> &'static str {
    match kind {
        "command" => "Command approval",
        "file-change" => "File change approval",
        "file-read" => "File read approval",
        "mcp-elicitation" => "App access approval",
        _ => "App permission approval",
    }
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
            cards.push(self.approval(&thread_id, Some(&from), &approval, error, cx));
        }
        let own: Vec<PendingApproval> = self.shown_approvals().cloned().collect();
        if let Some(thread_id) = self.thread_id().map(str::to_owned) {
            for approval in own {
                cards.push(self.approval(&thread_id, None, &approval, None, cx));
            }
        }
        let question = self.open_question().map(|open| self.question(&open, cx));
        if cards.is_empty() && question.is_none() {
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
                    .w_full()
                    .max_w(width)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .pb_2()
                    .when(!cards.is_empty(), |column| {
                        column.child(
                            div()
                                .id("approvals")
                                .flex()
                                .flex_col()
                                .gap_2()
                                .max_h(CARDS_HEIGHT)
                                .when(!more_is_open, |cards| cards.overflow_y_scroll())
                                .children(cards),
                        )
                    })
                    .children(question),
            )
            .into_any_element()
    }

    /// One request of `thread_id`. `from` is the title of the child thread that asks.
    fn approval(
        &mut self,
        thread_id: &str,
        from: Option<&str>,
        approval: &PendingApproval,
        error: Option<SharedString>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::installed(cx);
        let (colors, sizes) = (theme.colors, theme.sizes);
        let (small, mono) = (
            theme.typography.text_2xs,
            theme.typography.code_font_family.clone(),
        );
        let request_id = &approval.request_id;
        let muted = |text: String| {
            div()
                .text_size(small)
                .text_color(colors.secondary_label)
                .child(text)
        };
        let heading = match from {
            Some(from) => format!("Approval needed from {from}"),
            None => title(&approval.kind).to_owned(),
        };
        let detail = approval.detail.clone();
        let detail = detail.or_else(|| from.map(|_| approval.kind.clone()));
        let actions = if approval.live {
            self.approval_actions(thread_id, approval, cx)
        } else {
            muted(
                if from.is_some() {
                    copy::CHILD_GONE
                } else {
                    copy::GONE
                }
                .to_owned(),
            )
            .into_any_element()
        };
        div()
            .id(SharedString::from(format!("approval-{request_id}")))
            .role(Role::Group)
            .aria_label(heading.clone())
            .flex_none()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .bg(colors.card)
            .border_1()
            .border_color(colors.border)
            .rounded(sizes.radius_xl)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .child(
                        Icon::new(IconName::ShieldQuestionMark)
                            .small()
                            .text_color(colors.warning),
                    )
                    .child(div().flex_1().min_w_0().child(heading)),
            )
            .children(detail.map(|detail| {
                div()
                    .id(SharedString::from(format!("approval-detail-{request_id}")))
                    .max_h(DETAIL_HEIGHT)
                    .overflow_y_scroll()
                    .px_2()
                    .py_1()
                    .rounded(sizes.radius_md)
                    .bg(colors.code_background)
                    .text_color(colors.code_foreground)
                    .font_family(mono)
                    .text_size(small)
                    .child(detail)
            }))
            .children(approval.app_name.clone().map(muted))
            .children(approval.reason.clone().map(muted))
            .child(actions)
            .children(approval.full_access_override.as_ref().map(|reason| {
                let explanation = full_access_override_explanation(reason);
                muted(FULL_ACCESS_OVERRIDE_QUESTION.to_owned())
                    .id(SharedString::from(format!("approval-why-{request_id}")))
                    .tooltip(move |window, cx| Tooltip::new(explanation).build(window, cx))
            }))
            .children(error.map(|error| {
                div()
                    .text_size(small)
                    .text_color(colors.destructive)
                    .child(error)
            }))
            .into_any_element()
    }

    fn approval_actions(
        &mut self,
        thread_id: &str,
        approval: &PendingApproval,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let request_id = &approval.request_id;
        let disabled = self.is_deciding(thread_id, request_id) || !self.can_operate(cx);
        let options = options(approval);
        let buttons = options.iter().filter(|option| is_primary(option));
        let buttons = buttons.map(|option| {
            let is_accept = option.decision == "accept";
            let ids = (thread_id.to_owned(), request_id.clone());
            let decision = option.decision.clone();
            let button = Button::new(format!("approval-{decision}-{request_id}"))
                .label(option.label.clone())
                .size(ButtonSize::Sm)
                .variant(if is_accept {
                    ButtonVariant::Default
                } else {
                    ButtonVariant::Outline
                })
                .disabled(disabled)
                .on_click(cx.listener(move |this, _, window, cx| {
                    let (thread_id, request_id) = ids.clone();
                    this.decide(thread_id, request_id, decision.clone(), window, cx);
                }));
            match &option.warning {
                Some(warning) => button.tooltip(warning.clone()),
                None => button,
            }
        });
        let buttons: Vec<Button> = buttons.collect();
        let has_more = options.iter().any(|option| !is_primary(option));
        let kind = PopupKind::MoreAnswers(request_id.clone());
        let more = has_more.then(|| {
            let popup = self.popup_is(&kind).then(|| {
                let rows = options.iter().filter(|option| !is_primary(option));
                let rows = rows.map(|option| {
                    let row = Choice::new(option.label.clone()).disabled(disabled);
                    match &option.warning {
                        Some(warning) => row.description(warning.clone()),
                        None => row,
                    }
                });
                self.choices("approval-more", rows.collect(), Self::answer_rarely, cx)
            });
            let button = Button::new(format!("approval-more-{request_id}"))
                .label(copy::MORE)
                .icon(IconName::ChevronDown)
                .size(ButtonSize::Sm)
                .variant(ButtonVariant::Ghost)
                .tooltip(copy::MORE_OPTIONS)
                .disabled(disabled)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.toggle_popup(kind.clone(), None, window, cx);
                }));
            anchored(button, Edge::Right, popup)
        });
        let theme = Theme::installed(cx);
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w(px(120.))
                    .text_size(theme.typography.text_2xs)
                    .text_color(theme.colors.secondary_label)
                    .child(copy::WAITING),
            )
            .children(more)
            .children(buttons)
            .into_any_element()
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

    fn question(&mut self, open: &OpenQuestion, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::installed(cx);
        let (colors, sizes, small) = (theme.colors, theme.sizes, theme.typography.text_2xs);
        let request = open.request();
        let asked = open.question();
        let total = request.questions.len();
        let selected = self.selected(open, cx);
        let count = asked.question.options.len().min(NUMBERED);
        let focus = self.requests_focus(cx);
        let fold = IconButton::new(
            "question-fold",
            if open.folded {
                IconName::ChevronRight
            } else {
                IconName::ChevronDown
            },
        )
        .size(ButtonSize::IconXs)
        .variant(ButtonVariant::Ghost)
        .label(if open.folded {
            copy::UNFOLD
        } else {
            copy::FOLD
        })
        .on_click(cx.listener(|this, _, _, cx| {
            let Some(open) = this.open_question() else {
                return;
            };
            if let Some(asked) = this.asked_mut(&open.request().request_id) {
                asked.folded = (!open.folded).then_some(open.index);
            }
            cx.notify();
        }));
        let dismiss = request.dismissible.then(|| {
            Button::new("question-dismiss")
                .label(copy::DISMISS)
                .tooltip(copy::DISMISS_TIP)
                .size(ButtonSize::Xs)
                .variant(ButtonVariant::Ghost)
                .disabled(open.responding)
                .on_click(cx.listener(|this, _, window, cx| {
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
        let muted = |text: String| {
            div()
                .text_size(small)
                .text_color(colors.secondary_label)
                .child(text)
        };
        div()
            .id("question")
            .role(Role::Group)
            .aria_label(asked.text.clone())
            .track_focus(&focus)
            // The number keys pick an option while no text field has the keyboard.
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                let digit = event.keystroke.key.parse::<usize>().ok();
                if !event.keystroke.modifiers.modified()
                    && let Some(option) = digit.and_then(|digit| digit.checked_sub(1))
                    && option < count
                    && this.requests_focus(cx).is_focused(window)
                {
                    cx.stop_propagation();
                    this.pick_option(option, window, cx);
                } else if event.keystroke.key == "enter"
                    && this.requests_focus(cx).is_focused(window)
                {
                    this.advance_question(window, cx);
                }
            }))
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .bg(colors.card)
            .border_1()
            .border_color(colors.border)
            .rounded(sizes.radius_xl)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(fold)
                    .child(muted(asked.header.clone()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(small)
                            .when(open.folded, |line| line.child(asked.text.clone())),
                    )
                    .when(total > 1, |line| {
                        line.child(muted(format!("{}/{total}", open.index + 1)))
                    })
                    .children(dismiss),
            )
            .children(options.map(|options| {
                div()
                    .id("question-options")
                    .flex()
                    .flex_col()
                    .gap_1()
                    .max_h(CARDS_HEIGHT)
                    .overflow_y_scroll()
                    .child(
                        div()
                            .flex_none()
                            .px_1()
                            .pb_1()
                            .text_sm()
                            .child(asked.text.clone()),
                    )
                    .children(options)
            }))
            .into_any_element()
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
        div()
            .id(("question-option", index))
            .role(if is_multiple {
                Role::CheckBox
            } else {
                Role::RadioButton
            })
            .aria_label(label.clone())
            .aria_selected(is_selected)
            .flex_none()
            .flex()
            .items_start()
            .gap_2()
            .px_2()
            .py(px(6.))
            .rounded(sizes.radius_md)
            .border_1()
            .border_color(if is_selected {
                colors.ring
            } else {
                colors.transparent
            })
            .when(is_selected, |row| row.bg(colors.accent))
            .when(!is_enabled, |row| row.opacity(0.6))
            .when(is_enabled, |row| {
                row.cursor_pointer()
                    .hover(|row| row.bg(colors.accent))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.pick_option(index, window, cx);
                    }))
            })
            .child(
                div()
                    .flex_none()
                    .w(px(16.))
                    .text_size(small)
                    .line_height(px(20.))
                    .text_color(colors.secondary_label)
                    .when(index < NUMBERED, |mark| mark.child((index + 1).to_string())),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .text_sm()
                    .child(label)
                    .children(description.into_iter().chain(preview).map(|said| {
                        div()
                            .text_size(small)
                            .text_color(colors.secondary_label)
                            .child(said)
                    })),
            )
            .when(is_selected, |row| {
                row.child(Icon::new(IconName::Check).small())
            })
            .into_any_element()
    }
}
