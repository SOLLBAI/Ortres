//! Draws the timeline and its messages. The rows of work are in `tools/draw.rs`.

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::base::text::TextView;
use gpui_kit::component::Icon;
use gpui_kit::component::scroll::Scrollbar;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_client::store::Row;
use serde_json::Value;

use super::images::Picture;
use super::rows::{Author, RowKey, RowKind, TimelineRow};
use super::status::Instead;
use super::view::{LEAD, TimelineView, WorkLoad};
use super::{strings, turn_changes::TurnChanges};
use crate::screens::thread::page::PanelTab;
use crate::theme::Theme;
use crate::ui::markdown::chat_markdown;
use crate::ui::{
    Alert, Badge, BadgeSize, BadgeVariant, ButtonSize, ButtonVariant, IconButton, Spinner,
    SpinnerSize, Tooltip,
};

/// How much of a long message of the user shows at first, 11 rem.
const COLLAPSED_LINES: usize = 8;
/// The most lines that an opened message of another agent takes before it scrolls, 24 rem.
const OPENED_HEIGHT: f32 = 24.0;

/// A name for an element of a row, unique in the timeline.
pub(super) fn id(key: &RowKey, name: &str) -> SharedString {
    format!("{name}-{}-{}", key.part, key.item).into()
}

/// Text that a click or a key press acts on.
pub(super) fn pressable(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    theme: &Theme,
) -> Stateful<Div> {
    let ring = theme.colors.ring;
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .tab_index(0)
        .cursor_pointer()
        .rounded(theme.sizes.radius_sm)
        .focus_visible(move |style| style.bg(ring.opacity(0.2)))
}

pub(super) fn chevron(is_open: bool, theme: &Theme) -> Icon {
    let name = if is_open {
        IconName::ChevronDown
    } else {
        IconName::ChevronRight
    };
    Icon::new(name)
        .size_3p5()
        .text_color(theme.colors.icon_muted)
}

fn centered(text: impl Into<SharedString>, color: Hsla) -> Div {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .gap_2()
        .px_6()
        .text_sm()
        .text_color(color)
        .child(text.into())
}

impl Render for TimelineView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if *self.theme != *Theme::installed(cx) {
            self.theme = Rc::new(Theme::installed(cx).clone());
        }
        self.texts.next_frame();
        let theme = Rc::clone(&self.theme);
        let body = match self.instead() {
            Some(Instead::Loading) => centered(strings::LOADING, theme.colors.muted_foreground)
                .child(Spinner::new("timeline-loading").size(SpinnerSize::Sm))
                .into_any_element(),
            Some(Instead::Empty) => {
                centered(strings::EMPTY, theme.colors.muted_foreground).into_any_element()
            }
            Some(Instead::Failed(problem)) => {
                centered(problem, theme.colors.error).into_any_element()
            }
            None => self.messages(cx),
        };
        div()
            .id("timeline")
            .role(Role::Log)
            .aria_label(strings::TIMELINE)
            .relative()
            .size_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .text_size(theme.typography.interface_size)
            .text_color(theme.colors.foreground)
            .child(body)
            .children(self.notices(cx))
    }
}

impl TimelineView {
    fn messages(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let list = list(
            self.list.clone(),
            cx.processor(|this, ix: usize, window, cx| this.list_item(ix, window, cx)),
        )
        .size_full()
        .pb_6();
        div()
            .relative()
            .size_full()
            .child(list)
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .child(Scrollbar::vertical(&self.list).id("timeline-scrollbar")),
            )
            .children(self.draw_minimap(cx))
            .when(self.is_away_from_end(), |this| {
                this.child(self.scroll_to_end_button(cx))
            })
            .into_any_element()
    }

    fn scroll_to_end_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = &self.theme.colors;
        div()
            .absolute()
            .bottom_0()
            .left_0()
            .right_0()
            .py_1p5()
            .flex()
            .justify_center()
            .child(
                pressable("scroll-to-end", strings::SCROLL_TO_END, &self.theme)
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .px_3()
                    .py_1()
                    .rounded_full()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.popover)
                    .text_color(colors.popover_foreground)
                    .text_xs()
                    .child(Icon::new(IconName::ChevronDown).size_3p5())
                    .child(strings::SCROLL_TO_END)
                    .on_click(cx.listener(|this, _, _, cx| this.scroll_to_end(cx))),
            )
            .into_any_element()
    }

    /// What went wrong, and that the messages are from before.
    fn notices(&self, cx: &mut Context<Self>) -> Option<Div> {
        let colors = &self.theme.colors;
        let syncing = self.syncing().map(|text| {
            div()
                .px_3()
                .py_1()
                .rounded_full()
                .border_1()
                .border_color(colors.border)
                .bg(colors.popover)
                .text_xs()
                .text_color(colors.muted_foreground)
                .child(text.clone())
        });
        let problem = self.problem.as_ref().map(|problem| {
            let dismiss = IconButton::new("timeline-dismiss", IconName::X)
                .label(strings::DISMISS)
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::IconXs)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.problem = None;
                    cx.notify();
                }));
            let alert = Alert::error("timeline-problem")
                .description(problem.clone())
                .action(dismiss);
            div()
                .w_full()
                .max_w(self.theme.sizes.chat_content_max_width)
                .child(alert)
        });
        if syncing.is_none() && problem.is_none() {
            return None;
        }
        let notices = div()
            .absolute()
            .top_2()
            .left_0()
            .right_0()
            .px_6()
            .flex()
            .flex_col()
            .items_center()
            .gap_2();
        Some(notices.children(syncing).children(problem))
    }

    fn list_item(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let gutter = if window.viewport_size().width < px(640.) {
            self.theme.sizes.workspace_gutter
        } else {
            self.theme.sizes.workspace_gutter_sm
        };
        let content = match ix.checked_sub(LEAD) {
            None => self.lead(cx),
            Some(at) => {
                let Some(row) = self.rows.items.get(at).cloned() else {
                    return div().into_any_element();
                };
                self.mark_row(at, &row, window, cx);
                self.row(&row, cx)
            }
        };
        div()
            .w_full()
            .flex()
            .justify_center()
            .px(gutter)
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .max_w(self.theme.sizes.chat_content_max_width)
                    .child(content),
            )
            .into_any_element()
    }

    /// The way to the turns before the first one shown.
    fn lead(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = self.theme.colors;
        let history = &self.shown.history;
        let line = || div().h_px().flex_1().bg(colors.border.opacity(0.7));
        let is_loading = history.loading;
        let label = if is_loading {
            strings::LOADING_EARLIER
        } else {
            strings::LOAD_EARLIER
        };
        let button = history.has_more.then(|| {
            pressable("load-earlier", strings::LOAD_EARLIER, &self.theme)
                .flex()
                .items_center()
                .gap_3()
                .py_1p5()
                .text_xs()
                .text_color(colors.muted_foreground)
                .hover(move |style| style.text_color(colors.foreground))
                .child(line())
                .child(label)
                .child(line())
                .when(!is_loading, |this| {
                    this.on_click(cx.listener(|this, _, _, cx| this.load_earlier(cx)))
                })
        });
        let error = history.error.as_ref().map(|error| {
            div()
                .flex()
                .justify_center()
                .text_xs()
                .text_color(colors.muted_foreground)
                .child(error.clone())
        });
        div()
            .pt_4()
            .pb_2()
            .flex()
            .flex_col()
            .gap_1p5()
            .children(button)
            .children(error)
            .into_any_element()
    }

    fn row(&mut self, row: &TimelineRow, cx: &mut Context<Self>) -> AnyElement {
        match &row.kind {
            RowKind::User { author, .. } => self.user(row, author, cx),
            RowKind::Assistant { text } => self.assistant(row, text.is_some(), cx),
            RowKind::Fold { fold, label } => {
                let theme = Rc::clone(&self.theme);
                let key = fold.key.to_string();
                let (is_open, deferred) = (fold.expanded, fold.deferred.clone());
                pressable(id(&row.key, "fold"), label.clone(), &theme)
                    .aria_expanded(is_open)
                    .mb_3()
                    .py_1()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .border_b_1()
                    .border_color(theme.colors.border)
                    .text_sm()
                    .text_color(theme.colors.muted_foreground)
                    .child(label.clone())
                    .child(chevron(is_open, &theme))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle(&key, cx);
                        for item in deferred.iter().filter(|_| !is_open) {
                            this.load_work(item, cx);
                        }
                    }))
                    .into_any_element()
            }
            RowKind::MoreWork { count } => self.more_work(row, *count, cx),
            RowKind::Changes(changes) => self.changes(row, changes, cx),
            RowKind::Line(line) => self.line(line),
            RowKind::Group(group) => self.group(row, group, cx),
            RowKind::Step(step) => self.step(row, step, cx),
            RowKind::Agents(agents) => self.agents(row, agents, cx),
            RowKind::Agent(agent) => self.agent(row, agent, cx),
            RowKind::Live(label) => self.live(label),
        }
    }

    pub(super) fn markdown(
        &mut self,
        key: &RowKey,
        text: &str,
        most_lines: Option<usize>,
        cx: &mut Context<Self>,
    ) -> TextView {
        let state = self.texts.state(key, text, cx);
        let (extensions, options) = self.markdown.clone();
        let view = TextView::new(&state).selectable(true);
        let view = match most_lines {
            Some(lines) => view.max_lines(lines),
            None => view,
        };
        chat_markdown(view, extensions, options)
    }

    fn copy_button(&self, row: &TimelineRow) -> IconButton {
        let text = row.whole_text().to_owned();
        IconButton::new(id(&row.key, "copy"), IconName::Copy)
            .label(strings::COPY_MESSAGE)
            .tooltip(strings::COPY_MESSAGE)
            .variant(ButtonVariant::Ghost)
            .size(ButtonSize::IconXs)
            .on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            })
    }

    fn timestamp(&self, row: &TimelineRow) -> Option<Stateful<Div>> {
        let time = row.time?;
        let full: SharedString = self.clock.full(time).into();
        Some(
            div()
                .id(id(&row.key, "time"))
                .text_xs()
                .text_color(self.theme.colors.muted_foreground)
                .child(self.clock.day_aware(time, self.now()))
                .tooltip(move |window, cx| Tooltip::new(full.clone()).build(window, cx)),
        )
    }

    /// The actions of a message, which show under the pointer and with the keyboard.
    fn actions(group: SharedString) -> Div {
        div()
            .flex()
            .items_center()
            .gap_1()
            .h_6()
            .opacity(0.)
            .group_hover(group, |style| style.opacity(1.))
            .in_focus(|style| style.opacity(1.))
    }

    fn assistant(&mut self, row: &TimelineRow, sent: bool, cx: &mut Context<Self>) -> AnyElement {
        let status = row.item.str("status").unwrap_or_default();
        let is_streaming = row.item.get("streaming") == Some(&Value::Bool(true))
            || matches!(status, "pending" | "running" | "waiting");
        let is_blank = row.whole_text().is_empty() && !is_streaming;
        let body = if is_blank {
            div()
                .text_color(self.theme.colors.muted_foreground)
                .child(strings::EMPTY_RESPONSE)
                .into_any_element()
        } else {
            let text = row.text();
            self.markdown(&row.key, text, None, cx).into_any_element()
        };
        let group = id(&row.key, "message");
        let has_meta = row.last && row.time.is_some();
        let badge = (row.last && !sent && !is_streaming && status != "completed")
            .then(|| self.status_badge(row, status))
            .flatten();
        let run = row.item.str("runId");
        let can_fork = has_meta && !sent && self.can_fork(row, cx);
        let fork = can_fork.then(|| {
            let forked = row.clone();
            IconButton::new(id(&row.key, "fork"), IconName::GitFork)
                .label(strings::FORK)
                .tooltip(strings::FORK)
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::IconXs)
                .loading(self.forking.is_some() && self.forking.as_deref() == run)
                .disabled(self.forking.is_some())
                .on_click(cx.listener(move |this, _, _, cx| this.fork(&forked, cx)))
        });
        div()
            .id(group.clone())
            .group(group.clone())
            .px_1()
            .when(row.first, |this| this.pt_0p5())
            .when(row.last, |this| this.pb_4())
            .when(!row.last, |this| this.pb_2())
            .text_sm()
            .line_height(relative(1.625))
            .child(body)
            .children(badge.map(|badge| div().mt_1p5().flex().child(badge)))
            .when(has_meta, |this| {
                this.child(
                    Self::actions(group)
                        .mt_1p5()
                        .child(self.copy_button(row))
                        .children(fork)
                        .children(self.timestamp(row)),
                )
            })
            .into_any_element()
    }

    fn status_badge(&self, row: &TimelineRow, status: &str) -> Option<Badge> {
        (!status.is_empty()).then(|| {
            Badge::new(id(&row.key, "status"), status.to_owned())
                .variant(BadgeVariant::Error)
                .size(BadgeSize::Sm)
        })
    }

    fn user(&mut self, row: &TimelineRow, author: &Author, cx: &mut Context<Self>) -> AnyElement {
        let theme = Rc::clone(&self.theme);
        let colors = theme.colors;
        let group = id(&row.key, "message");
        let above = match author {
            Author::Ortres => Some(strings::SENT_BY_ORTRES.to_owned()),
            Author::Guest(name) => Some(strings::guest(name)),
            _ => None,
        };
        let above = above.map(|text| {
            div()
                .text_size(theme.typography.text_2xs)
                .text_color(colors.muted_foreground.opacity(0.7))
                .child(text)
        });
        let bubble = match author {
            Author::Agent(thread) => {
                let sender = thread.as_deref().and_then(|id| self.thread_title(id));
                let sender = sender.unwrap_or(strings::AGENT).to_owned();
                self.sent_bubble(row, sender, IconName::MessagesSquare, cx)
            }
            Author::Automation => {
                let sender = strings::AUTOMATION.to_owned();
                self.sent_bubble(row, sender, IconName::CalendarClock, cx)
            }
            _ => self.own_bubble(row, cx),
        };
        let status = row.item.str("status").unwrap_or("completed");
        let badge = (!matches!(status, "completed" | "pending" | "waiting"))
            .then(|| self.status_badge(row, status))
            .flatten();
        div()
            .id(group.clone())
            .group(group.clone())
            .pb_3()
            .flex()
            .flex_col()
            .items_end()
            .gap_1()
            .children(above)
            .children(self.steer(row))
            .child(bubble)
            .children(badge)
            .child(
                Self::actions(group)
                    .pr_1()
                    .children(self.timestamp(row))
                    .child(self.copy_button(row)),
            )
            .into_any_element()
    }

    fn steer(&self, row: &TimelineRow) -> Option<Stateful<Div>> {
        let is_unread = row.item.str("status") == Some("pending");
        let tooltip = match row.item.str("inputIntent")? {
            "steer" | "promoted_queued_to_steer" if is_unread => strings::UNREAD_HINT,
            "steer" => strings::STEERED,
            "promoted_queued_to_steer" => strings::PROMOTED,
            _ => return None,
        };
        let muted = self.theme.colors.muted_foreground;
        Some(
            div()
                .id(id(&row.key, "steer"))
                .flex()
                .items_center()
                .gap_1()
                .text_xs()
                .text_color(muted)
                .child(Icon::new(IconName::Redo2).size_3().text_color(muted))
                .child(if is_unread {
                    strings::UNREAD
                } else {
                    strings::STEER
                })
                .tooltip(move |window, cx| Tooltip::new(tooltip).build(window, cx)),
        )
    }

    fn bubble(&self) -> Div {
        div()
            .max_w(relative(0.8))
            .min_w_0()
            .rounded(self.theme.sizes.radius_2xl)
            .bg(self.theme.colors.message_surface)
            .text_color(self.theme.colors.message_foreground)
            .text_sm()
            .line_height(relative(1.625))
    }

    fn own_bubble(&mut self, row: &TimelineRow, cx: &mut Context<Self>) -> AnyElement {
        let theme = Rc::clone(&self.theme);
        let is_open = self.open_messages.contains(&row.key.item);
        let files = self.attachments(&row.item, cx);
        let text = (!row.text().is_empty()).then(|| {
            let lines = (!is_open).then_some(COLLAPSED_LINES);
            self.markdown(&row.key, row.text(), lines, cx)
        });
        let is_long = is_open
            || (text.is_some() && {
                let state = self.texts.state(&row.key, row.text(), cx);
                state.read(cx).is_clamped()
            });
        let more = is_long.then(|| {
            let label = if is_open {
                strings::SHOW_LESS
            } else {
                strings::SHOW_MORE
            };
            let item = Arc::clone(&row.key.item);
            pressable(id(&row.key, "more"), label, &theme)
                .mt_1()
                .text_xs()
                .text_color(theme.colors.muted_foreground)
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_message(&item, cx)))
        });
        self.bubble()
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .children(files)
            .children(text)
            .children(more)
            .into_any_element()
    }

    /// Opens or closes a long message of a person, or one that another agent sent.
    fn toggle_message(&mut self, item: &Arc<str>, cx: &mut Context<Self>) {
        self.list.pause_following_tail();
        if !self.open_messages.remove(item) {
            self.open_messages.insert(Arc::clone(item));
        }
        cx.notify();
    }

    /// A message that no person wrote: one line until it is opened.
    fn sent_bubble(
        &mut self,
        row: &TimelineRow,
        sender: String,
        icon: IconName,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Rc::clone(&self.theme);
        let is_open = self.open_messages.contains(&row.key.item);
        let mut lines = row.text().lines().map(str::trim);
        let summary = lines.find(|line| !line.is_empty()).unwrap_or_default();
        let item = Arc::clone(&row.key.item);
        let head = pressable(id(&row.key, "sender"), sender.clone(), &theme)
            .aria_expanded(is_open)
            .w_full()
            .flex()
            .items_center()
            .gap_1p5()
            .px_3()
            .py_2()
            .rounded(theme.sizes.radius_2xl)
            .child(
                Icon::new(icon)
                    .size_4()
                    .text_color(theme.colors.muted_foreground),
            )
            .child(
                div()
                    .flex_none()
                    .max_w(relative(0.4))
                    .truncate()
                    .child(sender),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(theme.colors.muted_foreground)
                    .child(summary.chars().take(300).collect::<String>()),
            )
            .child(chevron(is_open, &theme))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_message(&item, cx)));
        let body = is_open.then(|| {
            div()
                .id(id(&row.key, "body"))
                .px_3()
                .pb_3()
                .max_h(rems(OPENED_HEIGHT))
                .overflow_y_scroll()
                .children(self.attachments(&row.item, cx))
                .child(self.markdown(&row.key, row.text(), None, cx))
        });
        self.bubble()
            .w(relative(0.8))
            .child(head)
            .children(body)
            .into_any_element()
    }

    fn attachments(&mut self, item: &Row, cx: &mut Context<Self>) -> Option<Div> {
        let files = item.get("attachments").and_then(Value::as_array)?;
        if files.is_empty() {
            return None;
        }
        let shown: Vec<AnyElement> = files.iter().map(|file| self.attachment(file, cx)).collect();
        Some(div().flex().flex_wrap().gap_2().children(shown))
    }

    fn attachment(&mut self, file: &Value, cx: &mut Context<Self>) -> AnyElement {
        let text = |key: &str| file.get(key).and_then(Value::as_str).unwrap_or_default();
        let (file_id, name) = (text("id"), text("name").to_owned());
        let colors = self.theme.colors;
        let radius = self.theme.sizes.radius_xl;
        if text("type") == "image" || text("mimeType").starts_with("image/") {
            let frame = div()
                .w(px(220.))
                .h(px(165.))
                .max_w_full()
                .flex()
                .items_center()
                .justify_center()
                .rounded(radius)
                .overflow_hidden()
                .bg(colors.muted)
                .text_xs()
                .text_color(colors.muted_foreground);
            return match self.picture(file_id, cx) {
                Picture::Ready(image) => frame
                    .child(img(image).size_full().object_fit(ObjectFit::Cover))
                    .into_any_element(),
                Picture::Loading => frame.child(name).into_any_element(),
                Picture::Failed => frame.child(strings::IMAGE_UNAVAILABLE).into_any_element(),
            };
        }
        let size = file.get("sizeBytes").and_then(Value::as_u64);
        div()
            .w(px(256.))
            .max_w_full()
            .flex()
            .items_center()
            .gap_3()
            .p_2()
            .rounded(radius)
            .bg(colors.background.opacity(0.6))
            .child(Icon::new(IconName::FileText).size_5())
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .child(div().truncate().font_weight(FontWeight::MEDIUM).child(name))
                    .children(size.map(|size| {
                        div()
                            .text_xs()
                            .text_color(colors.muted_foreground)
                            .child(file_size(size))
                    })),
            )
            .into_any_element()
    }

    fn more_work(&self, row: &TimelineRow, count: u64, cx: &mut Context<Self>) -> AnyElement {
        let item = Arc::clone(&row.key.item);
        let load = self.work.get(&*item);
        let label = match load {
            Some(WorkLoad::Loading) => strings::LOADING_WORK.to_owned(),
            Some(WorkLoad::Failed) => strings::WORK_FAILED.to_owned(),
            None => strings::more_work(count),
        };
        let color = if load == Some(&WorkLoad::Failed) {
            self.theme.colors.error
        } else {
            self.theme.colors.muted_foreground
        };
        div()
            .flex()
            .pb_2()
            .child(
                pressable(id(&row.key, "work"), label.clone(), &self.theme)
                    .px_1()
                    .text_sm()
                    .text_color(color)
                    .child(label)
                    .on_click(cx.listener(move |this, _, _, cx| this.load_work(&item, cx))),
            )
            .into_any_element()
    }

    fn changes(
        &self,
        row: &TimelineRow,
        changes: &TurnChanges,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = &self.theme;
        div()
            .flex()
            .pb_4()
            .child(
                pressable(id(&row.key, "changes"), strings::OPEN_DIFF, theme)
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .border_1()
                    .border_color(theme.colors.border)
                    .rounded(theme.sizes.radius_lg)
                    .text_sm()
                    .hover({
                        let accent = theme.colors.accent;
                        move |style| style.bg(accent)
                    })
                    .child(
                        Icon::new(IconName::FileDiff)
                            .size_4()
                            .text_color(theme.colors.muted_foreground),
                    )
                    .child(changes.label.clone())
                    .child(
                        div()
                            .text_color(theme.diff.addition)
                            .child(format!("+{}", changes.added)),
                    )
                    .child(
                        div()
                            .text_color(theme.diff.deletion)
                            .child(format!("-{}", changes.removed)),
                    )
                    .tooltip(|window, cx| Tooltip::new(strings::OPEN_DIFF).build(window, cx))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.open_panel(PanelTab::Changes, cx);
                    })),
            )
            .into_any_element()
    }
}

fn file_size(bytes: u64) -> String {
    let bytes = bytes as f64;
    if bytes < 1024. {
        format!("{bytes} B")
    } else if bytes < 1024. * 1024. {
        format!("{:.1} KB", bytes / 1024.)
    } else {
        format!("{:.1} MB", bytes / 1024. / 1024.)
    }
}
