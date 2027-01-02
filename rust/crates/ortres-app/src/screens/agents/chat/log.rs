//! The messages of the chat.

use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::base::{SelectableText, text::TextView};
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_shared::date_parse::date_parse;
use ortres_shared::file_links::FilePathPosition;
use serde_json::{Value, json};

use super::super::kit::{self, AvatarSize, pressable};
use super::super::strings::with;
use super::super::workspace::document::{self as document, flag, some_text, text};
use super::super::workspace::{Conversation, PageEvent, Workspace, rules, workflow};
use super::mermaid::WorkflowBlock;
use super::words::{self, CARD_LINK, MEMBER_LINK};
use super::{Chat, Line, strings as s};
use crate::live::{self, Live};
use crate::screens::thread::composer::state::preference;
use crate::screens::thread::panel::files::menu::Openers;
use crate::screens::thread::timeline::clock::Clock;
use crate::shell::navigate;
use crate::theme::Theme;
use crate::ui::markdown::links::MarkdownLinkKind;
use crate::ui::markdown::{MarkdownOptions, chat_markdown, markdown_extensions};
use crate::ui::{Button, ButtonSize, ButtonVariant, IconButton, InputField, InputSize};

fn time_of(message: &Value) -> String {
    date_parse(text(message, "at"))
        .map(|ms| Clock::new("").clock_time(ms))
        .unwrap_or_default()
}

/// A line under a message.
fn under(words: impl IntoElement, theme: &Theme) -> Div {
    div()
        .mt(px(2.))
        .text_size(theme.typography.text_4xs)
        .line_height(px(8.))
        .text_color(theme.colors.muted_foreground)
        .child(words)
}

fn copy_message(id: &str, body: &str, group: SharedString) -> Div {
    let body = body.to_owned();
    div()
        .flex_none()
        .opacity(0.)
        .group_hover(group, |style| style.opacity(1.))
        .in_focus(|style| style.opacity(1.))
        .child(
            IconButton::new(format!("team-chat-copy-{id}"), IconName::Copy)
                .label(s::COPY_MESSAGE)
                .tooltip(s::COPY_MESSAGE)
                .variant(ButtonVariant::GhostMuted)
                .size(ButtonSize::IconXs)
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(body.clone()));
                }),
        )
}

impl Chat {
    pub(super) fn draw_log(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let pane = div().relative().flex_1().min_h_0().flex().flex_col();
        let workspace = self.workspace.read(cx);
        if workspace.messages(self.conversation.id()).is_empty() {
            let has_leader = self.leader(workspace.doc()).is_some();
            return pane.items_center().justify_center().text_center().child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .child(
                        Icon::new(IconName::ListChecks)
                            .size_7()
                            .text_color(theme.colors.muted_foreground),
                    )
                    .child(
                        div()
                            .mt_2()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .child(s::NO_MESSAGES),
                    )
                    .child(
                        div()
                            .mt_1()
                            .max_w(px(256.))
                            .text_size(theme.typography.text_3xs)
                            .line_height(relative(1.625))
                            .text_color(theme.colors.muted_foreground)
                            .child(if has_leader {
                                s::ASSIGN_WORK
                            } else {
                                s::ASSIGN_WITH_MENTION
                            }),
                    ),
            );
        }
        let rows = list(
            self.rows.state.clone(),
            cx.processor(|this, index: usize, _, cx| this.row(index, cx)),
        );
        pane.flex_row()
            .child(
                rows.flex_1()
                    .min_w_0()
                    .h_full()
                    .min_h(crate::ui::LEAST_LIST_HEIGHT),
            )
            .children(self.jumps(cx))
    }

    /// Keep the jumps beside the message viewport so they cannot cover a message's actions.
    fn jumps(&self, cx: &Context<Self>) -> Option<Div> {
        let state = &self.rows.state;
        let at_top = state.logical_scroll_top().item_ix == 0
            && state.logical_scroll_top().offset_in_item <= px(0.);
        let below = state.max_offset_for_scrollbar().y + state.scroll_px_offset_for_scrollbar().y;
        let at_bottom = state.is_following_tail() || below <= px(1.);
        if state.max_offset_for_scrollbar().y <= px(0.) {
            return None;
        }
        let up = (!at_top).then(|| {
            IconButton::new("chat-first", IconName::ArrowUp)
                .label(s::TO_FIRST)
                .variant(ButtonVariant::Glass)
                .size(ButtonSize::IconSm)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.rows.state.scroll_to(ListOffset::default());
                    cx.notify();
                }))
        });
        let latest = cx.listener(|this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
            this.rows.state.scroll_to_end();
            this.unseen = 0;
            cx.notify();
        });
        let down = (!at_bottom).then(|| match self.unseen {
            0 => IconButton::new("chat-latest", IconName::ArrowDown)
                .label(s::TO_LATEST)
                .variant(ButtonVariant::Glass)
                .size(ButtonSize::IconSm)
                .on_click(latest)
                .into_any_element(),
            unseen => Button::new("chat-latest")
                .icon(IconName::ArrowDown)
                .label(unseen.to_string())
                .aria_label(if unseen == 1 {
                    s::NEW_MESSAGE.to_owned()
                } else {
                    with(s::NEW_MESSAGES, "count", &unseen.to_string())
                })
                .size(ButtonSize::Sm)
                .on_click(latest)
                .into_any_element(),
        });
        Some(
            div()
                .flex_none()
                .flex()
                .flex_col()
                .items_end()
                .justify_end()
                .pr_4()
                .pb_1()
                .gap(px(6.))
                .children(up)
                .children(down),
        )
    }

    fn row(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::installed(cx).clone();
        let row = div()
            .w_full()
            .px_3()
            .pb_3()
            .when(index == 0, |this| this.pt_3());
        let Some(index) = index.checked_sub(usize::from(self.has_older)) else {
            let load = Button::new("chat-older")
                .label(s::LOAD_EARLIER)
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Xs)
                .on_click(cx.listener(|this, _, _, cx| this.load_older(cx)));
            return row.flex().justify_center().child(load).into_any_element();
        };
        let Some(line) = self.lines.get(index).copied() else {
            return row.into_any_element();
        };
        let workspace = self.workspace.read(cx);
        let messages = workspace.messages(self.conversation.id());
        let Some(message) = messages.get(line.at).copied() else {
            return row.into_any_element();
        };
        let content = if some_text(message, "ruleId").is_some() {
            self.rule(message, &theme, cx)
        } else {
            match text(message, "role") {
                "system" => div()
                    .text_center()
                    .text_size(theme.typography.text_4xs)
                    .text_color(theme.colors.muted_foreground)
                    .child(words::shown_text(text(message, "text")).to_owned())
                    .into_any_element(),
                "user" => self.own(message, &theme, cx),
                _ if text(message, "kind") == "task" => self.assigned(message, &theme, cx),
                _ => {
                    let quoted = line.quotes.and_then(|at| messages.get(at).copied());
                    self.answer(line, message, quoted, &theme, cx)
                }
            }
        };
        row.child(content).into_any_element()
    }

    /// A change of the team's rules that a member announced, with a way back.
    fn rule(&self, message: &Value, theme: &Theme, cx: &Context<Self>) -> AnyElement {
        let workspace = self.workspace.read(cx);
        let id = text(message, "ruleId").to_owned();
        let was = some_text(message, "ruleWas").map(str::to_owned);
        let group = self.group(workspace.doc());
        let now = group
            .and_then(|group| list_rule(group, &id))
            .map(|rule| text(rule, "text"));
        let is_undone = match &was {
            None => now.is_none(),
            Some(was) => now == Some(was),
        };
        let key = |name: &str| SharedString::from(format!("{name}-{}", text(message, "id")));
        let actions = if is_undone {
            Some(
                div()
                    .flex_none()
                    .text_color(theme.colors.muted_foreground)
                    .child(if was.is_none() { s::REMOVED } else { s::UNDONE }),
            )
        } else if workspace.can_edit() {
            let edited = id.clone();
            let edit = now.map(|_| {
                Button::new(key("rule-edit"))
                    .label(s::EDIT)
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Xs)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.emit(PageEvent::EditRule(edited.clone()), cx);
                    }))
            });
            let undo = Button::new(key("rule-undo"))
                .label(s::UNDO)
                .variant(ButtonVariant::Outline)
                .size(ButtonSize::Xs)
                .on_click(cx.listener(move |this, _, _, cx| {
                    let (id, was) = (id.clone(), was.clone());
                    let team = this.conversation.id().to_owned();
                    this.workspace.update(cx, |workspace, cx| {
                        workspace.edit(
                            move |doc| match &was {
                                Some(was) => rules::restore_rule(doc, &team, &id, was),
                                None => rules::remove(doc, &team, "rules", &id),
                            },
                            cx,
                        );
                    });
                }));
            Some(div().flex_none().flex().gap_1().children(edit).child(undo))
        } else {
            None
        };
        let card = div()
            // All of them as wide, however long the rule is.
            .w(relative(0.78))
            .flex()
            .items_center()
            .gap_3()
            .rounded(theme.sizes.radius_xl)
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.card)
            .px_3()
            .py_2()
            .text_xs()
            .child(
                Icon::new(IconName::ListChecks)
                    .size_4()
                    .flex_none()
                    .text_color(theme.colors.muted_foreground),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(words::shown_text(text(message, "text")).to_owned()),
            )
            .children(actions);
        div().flex().justify_center().child(card).into_any_element()
    }

    /// A message of the user.
    fn own(&self, message: &Value, theme: &Theme, cx: &Context<Self>) -> AnyElement {
        let workspace = self.workspace.read(cx);
        let doc = workspace.doc();
        let id = text(message, "id");
        let words = words::shown_text(text(message, "text")).to_owned();
        let hover = SharedString::from(format!("team-chat-hover-{id}"));
        let copy = (!words.trim().is_empty() && matches!(self.conversation, Conversation::Team(_)))
            .then(|| copy_message(id, &words, hover.clone()));
        let on_primary = theme.colors.primary_foreground;
        let content = if text(message, "kind") == "task" {
            pressable(SharedString::from(format!("chat-task-{id}")), theme)
                .flex()
                .items_start()
                .gap_2()
                .on_click(cx.listener(|this, _, _, cx| this.emit(PageEvent::OpenTasks, cx)))
                .child(
                    Icon::new(IconName::ListChecks)
                        .size(px(14.))
                        .mt(px(2.))
                        .flex_none(),
                )
                .child(div().flex_1().min_w_0().child(words))
                .child(
                    Icon::new(IconName::ChevronRight)
                        .size_3()
                        .mt(px(2.))
                        .flex_none()
                        .text_color(on_primary.opacity(0.7)),
                )
                .into_any_element()
        } else {
            let mark = HighlightStyle {
                background_color: Some(on_primary.opacity(0.2)),
                font_weight: Some(FontWeight::SEMIBOLD),
                ..Default::default()
            };
            let marks: Vec<_> = words::split_mentions(&words, &self.members(doc))
                .into_iter()
                .filter(|(_, is_mention)| *is_mention)
                .map(|(range, _)| (range, mark))
                .collect();
            let id = SharedString::from(format!("team-chat-select-{id}"));
            div()
                .id(id.clone())
                .test_support()
                .child(
                    SelectableText::new(id, words)
                        .in_paint_order()
                        .highlights(marks),
                )
                .into_any_element()
        };
        let time = time_of(message);
        let is_waiting = flag(message, "pending");
        let to = some_text(message, "recipientId").and_then(|id| {
            self.members(doc)
                .into_iter()
                .find(|member| text(member, "id") == id)
        });
        let said = match to {
            _ if is_waiting => with(s::WAITING_TO_SEND, "time", &time),
            Some(to) => with(&with(s::SENT_TO, "name", text(to, "name")), "time", &time),
            None => time,
        };
        let take_back = (is_waiting && workspace.can_edit()).then(|| {
            let bright = theme.colors.foreground;
            let taken = id.to_owned();
            pressable(SharedString::from(format!("chat-unsend-{id}")), theme)
                .flex()
                .items_center()
                .gap(px(2.))
                .rounded(theme.sizes.radius_sm)
                .font_weight(FontWeight::MEDIUM)
                .hover(move |style| style.text_color(bright))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let (id, team) = (taken.clone(), this.conversation.id().to_owned());
                    this.workspace
                        .update(cx, |workspace, cx| workspace.unsend(&team, &id, cx));
                }))
                .child(Icon::new(IconName::Undo2).size_3())
                .child(s::UNSEND)
        });
        let radius = theme.sizes.radius_2xl;
        div()
            .flex()
            .justify_end()
            .child(
                div()
                    .group(hover)
                    .max_w(relative(0.78))
                    .flex()
                    .flex_col()
                    .items_end()
                    .child(
                        div()
                            .max_w_full()
                            .rounded(radius)
                            .rounded_br(theme.sizes.radius_sm)
                            .bg(theme.colors.primary)
                            .text_color(on_primary)
                            .px_3()
                            .py_2()
                            .text_xs()
                            .child(content),
                    )
                    .child(
                        under(said, theme)
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .children(copy)
                            .children(take_back),
                    ),
            )
            .into_any_element()
    }

    /// A task that a member handed to another.
    fn assigned(&self, message: &Value, theme: &Theme, cx: &Context<Self>) -> AnyElement {
        let hover = theme.colors.accent.opacity(0.6);
        let id = text(message, "id");
        let card = pressable(SharedString::from(format!("chat-task-{id}")), theme)
            .w_full()
            .flex()
            .items_start()
            .gap_2()
            .rounded(theme.sizes.radius_xl)
            .border_color(theme.colors.border)
            .bg(theme.colors.card)
            .px_3()
            .py_2()
            .hover(move |style| style.bg(hover))
            .on_click(cx.listener(|this, _, _, cx| this.emit(PageEvent::OpenTasks, cx)))
            .child(
                div()
                    .mt(px(2.))
                    .size_7()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(theme.sizes.radius_lg)
                    .bg(theme.colors.primary.opacity(0.1))
                    .text_color(theme.colors.primary)
                    .child(Icon::new(IconName::ListChecks).size_4()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_size(theme.typography.text_4xs)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.colors.muted_foreground)
                            .child(s::TASK_ASSIGNED),
                    )
                    .child(
                        div()
                            .mt(px(2.))
                            .text_xs()
                            .child(words::shown_text(text(message, "text")).to_owned()),
                    ),
            )
            .child(
                Icon::new(IconName::ChevronRight)
                    .size(px(14.))
                    .mt_1()
                    .flex_none()
                    .text_color(theme.colors.muted_foreground),
            );
        div()
            .w_full()
            .max_w(relative(0.85))
            .child(card)
            .into_any_element()
    }

    fn answer(
        &self,
        line: Line,
        message: &Value,
        quoted: Option<&Value>,
        theme: &Theme,
        cx: &Context<Self>,
    ) -> AnyElement {
        let workspace = self.workspace.read(cx);
        let doc = workspace.doc();
        let members = self.members(doc);
        let member = |key: &str| {
            let id = some_text(message, key)?;
            members
                .iter()
                .copied()
                .find(|member| text(member, "id") == id)
        };
        let (sender, recipient) = (member("senderId"), member("recipientId"));
        let name = sender.map_or(s::AGENT, |sender| text(sender, "name"));
        let small = theme.typography.text_3xs;
        let id = text(message, "id");
        let face = kit::avatar(
            name,
            sender.map_or("var(--primary)", |sender| text(sender, "color")),
            sender.and_then(|sender| some_text(sender, "avatar")),
            AvatarSize::Sm,
            false,
            theme,
        );
        let face = match sender {
            Some(sender) => {
                let sender = text(sender, "id").to_owned();
                pressable(SharedString::from(format!("chat-open-{id}")), theme)
                    .flex_none()
                    .rounded_full()
                    .aria_label(with(s::OPEN_MEMBER, "name", name))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.emit(PageEvent::OpenAgent(sender.clone()), cx);
                    }))
                    .child(face)
                    .into_any_element()
            }
            None => face,
        };
        let stored = words::shown_text(text(message, "text"));
        let assignments = words::assignments(message);
        let compact_bubble = assignments.is_empty()
            && matches!(self.conversation, Conversation::Team(_))
            && !stored.trim().contains('\n');
        let cards = self
            .cards
            .iter()
            .map(|(number, (stage, _))| (*number, *stage))
            .collect();
        let words = if assignments.is_empty() {
            words::without_task_blocks(stored)
        } else {
            stored.to_owned()
        };
        let hover = SharedString::from(format!("team-chat-hover-{id}"));
        let copy = (!words.trim().is_empty() && matches!(self.conversation, Conversation::Team(_)))
            .then(|| copy_message(id, &words, hover.clone()));
        let source = words::linked(&words, &members, &cards);
        let has_message = !source.trim().is_empty();
        let assignments = (!assignments.is_empty())
            .then(|| self.assignment_rows(assignments, has_message, theme, cx));
        let follow = self.workspace.downgrade();
        let options = MarkdownOptions {
            cwd: workspace.project().map(|project| project.root.clone()),
            on_link_click: Some(Arc::new(move |link, _, cx| {
                let event = match &link {
                    MarkdownLinkKind::Other(href) if href.starts_with(CARD_LINK) => {
                        PageEvent::OpenTasks
                    }
                    MarkdownLinkKind::Other(href) => match href.strip_prefix(MEMBER_LINK) {
                        Some(id) => PageEvent::OpenAgent(id.to_owned()),
                        None => return,
                    },
                    MarkdownLinkKind::External(href) => {
                        cx.open_url(href);
                        return;
                    }
                    MarkdownLinkKind::Thread(thread) => {
                        open_thread(thread.environment_id.as_deref(), &thread.thread_id, cx);
                        return;
                    }
                    MarkdownLinkKind::Citation(cited) => {
                        open_thread(Some(&cited.environment_id), &cited.thread_id, cx);
                        return;
                    }
                    MarkdownLinkKind::File(file) => {
                        let _ = follow.update(cx, |_, cx| open_file(&file.position, cx));
                        return;
                    }
                };
                let _ = follow.update(cx, |_, cx| cx.emit(event));
            })),
            ..Default::default()
        };
        let quote = quoted.map(|quoted| {
            div()
                .mt_1()
                .line_clamp(2)
                .text_ellipsis()
                .rounded(theme.sizes.radius_lg)
                .border_l_2()
                .border_color(theme.colors.primary.opacity(0.4))
                .bg(theme.colors.background.opacity(0.7))
                .px_2()
                .py_1()
                .text_size(theme.typography.text_4xs)
                .text_color(theme.colors.muted_foreground)
                // One paragraph, as the web's `white-space: normal` draws it.
                .child(
                    words::shown_text(text(quoted, "text"))
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" "),
                )
        });
        let markdown_id = SharedString::from(format!("chat-text-{id}"));
        let extensions = markdown_extensions(options.clone());
        let extensions = match &self.conversation {
            Conversation::Team(_) => extensions.plugin(WorkflowBlock {
                message: markdown_id.clone(),
            }),
            Conversation::Agent(_) => extensions,
        };
        let markdown = chat_markdown(
            TextView::markdown(markdown_id, source).selectable(true),
            extensions,
            options,
        );
        let is_applied = flag(message, "workflowApplied");
        let can_apply = !is_applied
            && workspace.can_edit()
            && matches!(self.conversation, Conversation::Team(_))
            && words::appliable_mermaid(stored).is_some();
        let applied = is_applied.then(|| {
            div()
                .mt_1()
                .flex()
                .items_center()
                .gap_1()
                .text_size(theme.typography.text_4xs)
                .text_color(theme.colors.success_foreground)
                .child(Icon::new(IconName::Check).size_3())
                .child(s::WORKFLOW_APPLIED)
        });
        let apply = can_apply.then(|| {
            let at = line.at;
            div().mt_1().flex().child(
                Button::new(SharedString::from(format!("chat-apply-{id}")))
                    .icon(IconName::Workflow)
                    .label(s::APPLY_WORKFLOW)
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Xs)
                    .on_click(cx.listener(move |this, _, _, cx| this.apply_workflow(at, cx))),
            )
        });
        div()
            .w_full()
            .max_w(relative(0.92))
            .group(hover)
            .flex()
            .items_start()
            .gap_2()
            .child(face)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .when(compact_bubble, |column| column.flex().flex_col())
                    .child(
                        div()
                            .flex()
                            .gap_1()
                            .text_size(small)
                            .line_height(px(14.))
                            .child(
                                div()
                                    .truncate()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(name.to_owned()),
                            )
                            .children(flag(message, "forUser").then(|| {
                                div()
                                    .flex_none()
                                    .text_color(theme.colors.info_foreground)
                                    .child(s::SPEAKS_TO_YOU)
                            }))
                            .children(recipient.map(|to| {
                                div()
                                    .flex_none()
                                    .text_color(theme.colors.info_foreground)
                                    .child(with(s::SPEAKS_TO, "name", text(to, "name")))
                            })),
                    )
                    .children(quote)
                    .child(
                        div()
                            .mt(px(2.))
                            .min_w_0()
                            .when(assignments.is_some(), |bubble| bubble.max_w(px(660.)))
                            .when(compact_bubble, |bubble| {
                                bubble.self_start().max_w_full().flex().flex_col()
                            })
                            .rounded(theme.sizes.radius_2xl)
                            .rounded_tl(theme.sizes.radius_sm)
                            .border_1()
                            .border_color(theme.colors.border)
                            .bg(theme.colors.card)
                            .px_3()
                            .py_2()
                            // The web's chat Markdown has its own size in the small bubble.
                            .text_sm()
                            .line_height(px(22.75))
                            .text_color(theme.colors.foreground.opacity(0.9))
                            .children(has_message.then_some(markdown))
                            .children(assignments),
                    )
                    .children(self.question(message, theme, cx))
                    .child(
                        under(time_of(message), theme)
                            .pl_1()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .children(copy),
                    )
                    .children(applied)
                    .children(apply),
            )
            .into_any_element()
    }

    fn assignment_rows(
        &self,
        assignments: &[Value],
        has_message: bool,
        theme: &Theme,
        cx: &Context<Self>,
    ) -> Div {
        let colors = &theme.colors;
        div()
            .when(has_message, |section| {
                section
                    .mt_2()
                    .border_t_1()
                    .border_color(colors.border)
                    .pt_2()
            })
            .child(
                div()
                    .mb_1()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors.muted_foreground)
                    .child(s::ASSIGNMENTS),
            )
            .children(assignments.iter().map(|assignment| {
                let task_id = text(assignment, "taskId");
                let name = text(assignment, "name");
                let card = assignment["card"].as_u64();
                let board = card.and_then(|number| self.cards.get(&number));
                let title = some_text(assignment, "title")
                    .or_else(|| board.map(|(_, title)| title.as_str()))
                    .filter(|title| !title.trim().is_empty())
                    .unwrap_or(s::NO_ASSIGNMENT_DESCRIPTION);
                let card_link = card.map(|number| {
                    pressable(
                        SharedString::from(format!("team-send-card-{task_id}")),
                        theme,
                    )
                    .aria_label(format!("Open card #{number}"))
                    .text_color(colors.info_foreground)
                    .rounded(theme.sizes.radius_sm)
                    .hover(|style| style.underline())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.emit(PageEvent::OpenTaskCard(number), cx);
                    }))
                    .child(format!("card #{number}"))
                });
                div()
                    .py_1()
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .text_xs()
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(format!("@{name}")),
                            )
                            .children(card_link)
                            .children(board.map(|(stage, _)| {
                                div().text_color(colors.muted_foreground).child(*stage)
                            })),
                    )
                    .child(div().child(title.to_owned()))
            }))
    }

    /// What the manager asks the user, with the answers it suggests; what came of it after that.
    fn question(&self, message: &Value, theme: &Theme, cx: &Context<Self>) -> Option<Div> {
        let ask = message.get("ask").filter(|ask| ask.is_object())?;
        let id = text(message, "id").to_owned();
        let card = div()
            .mt_1()
            .rounded(theme.sizes.radius_xl)
            .border_1()
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .text_xs();
        let asked = div().child(text(ask, "question").to_owned());
        let quiet = theme.colors.muted_foreground;
        if !document::is_asking(message) {
            let result = match some_text(ask, "answer") {
                Some(answer) => with(s::YOU_ANSWERED, "answer", answer),
                None => s::YOU_DISMISSED.to_owned(),
            };
            let result = div().text_color(quiet).child(result);
            let card = card.border_color(theme.colors.border);
            return Some(card.child(asked).child(result));
        }
        let title = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .text_size(theme.typography.text_2xs)
            .font_weight(FontWeight::MEDIUM)
            .child(
                Icon::new(IconName::CircleQuestionMark)
                    .size(px(14.))
                    .flex_none()
                    .text_color(theme.colors.warning),
            )
            .child(s::ASKS_YOU);
        let card = card
            .border_color(theme.colors.warning.opacity(0.4))
            .bg(theme.colors.warning.opacity(0.08))
            .child(title)
            .child(asked);
        let typed = self.answers.get(&id);
        let Some(typed) = typed.filter(|_| self.workspace.read(cx).can_edit()) else {
            return Some(card);
        };
        let options = document::list(ask, "options")
            .iter()
            .filter_map(Value::as_str);
        let options = options.enumerate().map(|(at, option)| {
            let (id, answer) = (id.clone(), option.to_owned());
            Button::new(SharedString::from(format!("chat-option-{id}-{at}")))
                .label(answer.clone())
                .variant(ButtonVariant::Outline)
                .size(ButtonSize::Xs)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.answer_question(&id, Some(&answer), cx);
                }))
        });
        let options = div().flex().flex_wrap().gap_1().children(options);
        let field = InputField::new(format!("chat-answer-{id}"), typed.input.clone())
            .size(InputSize::Sm)
            .aria_label(s::WRITE_AN_ANSWER);
        let is_blank = typed.input.read(cx).value().trim().is_empty();
        let (sent, dismissed) = (id.clone(), id.clone());
        let send = Button::new(SharedString::from(format!("chat-send-answer-{id}")))
            .label(s::ANSWER)
            .size(ButtonSize::Xs)
            .disabled(is_blank)
            .on_click(cx.listener(move |this, _, _, cx| this.send_answer(&sent, cx)));
        let dismiss = Button::new(SharedString::from(format!("chat-dismiss-{id}")))
            .label(s::DISMISS)
            .variant(ButtonVariant::Ghost)
            .size(ButtonSize::Xs)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.answer_question(&dismissed, None, cx);
            }));
        let row = div()
            .flex()
            .items_center()
            .gap_1()
            .child(div().flex_1().min_w_0().child(field))
            .child(send)
            .child(dismiss);
        Some(card.child(options).child(row))
    }

    /// Puts the workflow of an answer on the team.
    fn apply_workflow(&self, at: usize, cx: &mut Context<Self>) {
        let team = self.conversation.id().to_owned();
        self.workspace.update(cx, |workspace, cx| {
            let Some(code) = workspace
                .messages(&team)
                .get(at)
                .and_then(|message| words::appliable_mermaid(text(message, "text")))
            else {
                return;
            };
            let provider = workspace.providers().first().cloned();
            workspace.edit(
                move |doc| workflow::apply_mermaid(doc, &team, &code, provider.as_ref()),
                cx,
            );
        });
    }
}

fn open_thread(environment: Option<&str>, id: &str, cx: &mut App) {
    let open = || Live::get(cx)?.data()?.active_id();
    if let Some(environment) = environment.map(str::to_owned).or_else(open) {
        navigate(format!("/{environment}/{id}"), cx);
    }
}

/// A path as editors take it, such as `/shop/pay.rs:12:4`.
fn editor_target(position: &FilePathPosition) -> String {
    let mut target = position.path.clone();
    if let Some(line) = position.line {
        target.push_str(&format!(":{line}"));
        if let Some(column) = position.column {
            target.push_str(&format!(":{column}"));
        }
    }
    target
}

/// Opens a file with the editor that was used last, on the server's computer.
fn open_file(position: &FilePathPosition, cx: &mut Context<Workspace>) {
    let openers = Openers::read(cx);
    let last = preference(cx, "lastEditor").and_then(Value::as_str);
    let ids = || openers.editors.iter().map(|(id, _)| *id);
    let editor = ids()
        .find(|id| Some(*id) == last)
        .or_else(|| ids().next())
        .or(openers.file_manager.then_some("file-manager"));
    let Some(editor) = editor else {
        let why = String::new();
        return cx.emit(PageEvent::Failed(s::FILE_NOT_OPENED.to_owned(), why));
    };
    let payload = json!({ "cwd": editor_target(position), "editor": editor });
    live::call(cx, "shell.openInEditor", payload, |_, answer, cx| {
        if let Err(error) = answer {
            let title = s::FILE_NOT_OPENED.to_owned();
            cx.emit(PageEvent::Failed(title, error.to_string()));
        }
    });
}

fn list_rule<'a>(group: &'a Value, id: &str) -> Option<&'a Value> {
    document::by_id(document::list(group, "rules"), id)
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn an_editor_opens_a_file_at_its_line() {
        let mut position = FilePathPosition {
            path: "/shop/pay.rs".into(),
            line: Some(12),
            column: Some(4),
            end_line: None,
        };
        assert_eq!(editor_target(&position), "/shop/pay.rs:12:4");
        position.line = None;
        assert_eq!(editor_target(&position), "/shop/pay.rs");
    }
}
