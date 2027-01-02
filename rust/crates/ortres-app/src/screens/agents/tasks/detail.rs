//! The selected card's full description beside the board.

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::strings as s;
use super::{TeamTasks, draw_person};
use crate::screens::agents::strings::with;
use crate::screens::agents::workspace::{PageEvent, document};
use crate::theme::Theme;
use crate::ui::markdown::{MarkdownOptions, markdown_view};
use crate::ui::{Button, ButtonSize, ButtonVariant, IconButton};

impl TeamTasks {
    pub(super) fn open_detail(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.selected_card = Some(id.to_owned());
        self.detail_scroll.set_offset(point(px(0.), px(0.)));
        self.detail_focus.focus(window, cx);
        cx.notify();
    }

    fn close_detail(&mut self, cx: &mut Context<Self>) {
        self.selected_card = None;
        cx.notify();
    }

    pub(super) fn draw_detail(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let selected = self.selected_card.as_deref()?;
        let card = self
            .board
            .columns
            .iter()
            .flatten()
            .find(|card| card.task_id == selected)?;
        let colors = &theme.colors;
        let close = IconButton::new("task-detail-close", IconName::X)
            .label(s::CLOSE_DETAILS)
            .variant(ButtonVariant::Ghost)
            .size(ButtonSize::IconSm)
            .on_click(cx.listener(|this, _, _, cx| this.close_detail(cx)));
        let issue = card.issue.as_ref().map(|issue| {
            let url = issue.url.clone();
            Button::new("task-detail-issue")
                .icon(IconName::Github)
                .label(with(s::OPEN_ISSUE, "number", &issue.number.to_string()))
                .variant(ButtonVariant::Outline)
                .size(ButtonSize::Xs)
                .on_click(move |_, _, cx| cx.open_url(&url))
        });
        let session = card.owner.as_ref().and_then(|owner| {
            let workspace = self.workspace.read(cx);
            let agent = document::agent(workspace.doc(), &owner.id)?;
            document::some_text(agent, "threadId")?;
            let id = owner.id.clone();
            Some(
                Button::new("task-detail-session")
                    .label(s::OPEN_SESSION)
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Xs)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.workspace.update(cx, |_, cx| {
                            cx.emit(PageEvent::OpenSession(id.clone()));
                        });
                    })),
            )
        });
        let description = if card.description.is_empty() {
            s::NO_DESCRIPTION
        } else {
            &card.description
        };
        let label = card.number.map_or_else(
            || s::TASK_DETAILS.to_owned(),
            |number| with(s::NUMBERED_CARD, "number", &number.to_string()),
        );
        Some(
            div()
                .id("team-task-detail")
                .test_support()
                .track_focus(&self.detail_focus)
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                    if event.keystroke.key == "escape" {
                        cx.stop_propagation();
                        this.close_detail(cx);
                    }
                }))
                .flex_none()
                .w(px(390.))
                .max_w(relative(0.62))
                .min_h_0()
                .flex()
                .flex_col()
                .border_l_1()
                .border_color(colors.border)
                .bg(colors.card)
                .child(
                    div()
                        .px_4()
                        .py_2()
                        .border_b_1()
                        .border_color(colors.border)
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(label)
                        .child(close),
                )
                .child(
                    div()
                        .relative()
                        .min_h_0()
                        .flex_1()
                        .child(
                            div()
                                .id(SharedString::from(format!("task-detail-body-{selected}")))
                                .size_full()
                                .overflow_y_scroll()
                                .track_scroll(&self.detail_scroll)
                                .p_4()
                                .flex()
                                .flex_col()
                                .gap_3()
                                .child(
                                    div()
                                        .flex_none()
                                        .text_base()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(card.title.clone()),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap_2()
                                        .text_xs()
                                        .text_color(colors.muted_foreground)
                                        .child(
                                            div().size_2().rounded_full().bg(card.tone.dot(theme)),
                                        )
                                        .child(card.status_word.unwrap_or(card.status))
                                        .children(card.owner.as_ref().map(|owner| {
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap_1()
                                                .child(draw_person(owner, theme))
                                                .child(owner.name.clone())
                                        })),
                                )
                                .when(issue.is_some() || session.is_some(), |body| {
                                    body.child(
                                        div()
                                            .flex_none()
                                            .flex()
                                            .flex_wrap()
                                            .gap_2()
                                            .children(issue)
                                            .children(session),
                                    )
                                })
                                .child(
                                    div()
                                        .flex_none()
                                        .border_t_1()
                                        .border_color(colors.border)
                                        .pt_3()
                                        .text_xs()
                                        .child(section_label(s::TASK_DESCRIPTION, theme))
                                        .child(markdown_view(
                                            SharedString::from(format!(
                                                "task-description-{selected}"
                                            )),
                                            description.to_owned(),
                                            MarkdownOptions::default(),
                                        )),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .children(card.lines.iter().map(|(line, _)| {
                                            div()
                                                .text_xs()
                                                .text_color(colors.muted_foreground)
                                                .child(line.clone())
                                        }))
                                        .children(self.draw_answers(card, theme, cx)),
                                )
                                .children(card.branch.as_ref().map(|branch| {
                                    div()
                                        .flex_none()
                                        .border_t_1()
                                        .border_color(colors.border)
                                        .pt_3()
                                        .child(section_label(s::BRANCH, theme))
                                        .child(
                                            div()
                                                .flex()
                                                .min_w_0()
                                                .items_center()
                                                .gap_1()
                                                .text_xs()
                                                .font_family(
                                                    theme.typography.code_font_family.clone(),
                                                )
                                                .child(Icon::new(IconName::GitBranch).size_3())
                                                .child(
                                                    div()
                                                        .min_w_0()
                                                        .truncate()
                                                        .child(branch.clone()),
                                                ),
                                        )
                                })),
                        )
                        .child(super::Scrollbar::vertical(&self.detail_scroll)),
                )
                .into_any_element(),
        )
    }
}

fn section_label(label: &'static str, theme: &Theme) -> Div {
    div()
        .mb_1()
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme.colors.muted_foreground)
        .child(label)
}
