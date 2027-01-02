//! Draws the timeline and its messages. The rows of work are in `tools/draw.rs`.

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::base::ElementExt as _;
use gpui_kit::base::text::TextView;
use gpui_kit::component::Icon;
use gpui_kit::component::scroll::Scrollbar;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_client::store::Row;
use ortres_client::timeline::{Fold, FoldLabel};
use ortres_shared::prompt_links::prompt_link;
use serde_json::Value;

use super::clock::working_for;
use super::images::Picture;
use super::rows::{Author, RowKey, RowKind, TimelineRow};
use super::status::Instead;
use super::strings;
use super::view::{LEAD, QuoteTarget, TimelineView, WorkLoad};
use super::words::I18n;
use crate::screens::thread::mcp_view::{cards, sign_in};
use crate::theme::Theme;
use crate::ui::markdown::chat_markdown;
use crate::ui::{
    Alert, Button, ButtonSize, ButtonVariant, IconButton, InlineButton, InlineButtonTone, Tooltip,
};

/// How much of a long message of the user shows at first, 11 rem.
const COLLAPSED_LINES: usize = 8;
/// The most lines that an opened message of another agent takes before it scrolls, 24 rem.
const OPENED_HEIGHT: f32 = 24.0;
/// `leading-relaxed`
pub(super) const RELAXED: f32 = 1.625;
/// The width from which the actions of a message fit beside it, 37 rem.
const FLOATING_ACTIONS: Pixels = px(592.);
const SYNC_LINE_HEIGHT: Pixels = px(24.);
/// The rows of a picture grid, 12 rem for two and 6 for more.
const PICTURE_HEIGHT: Pixels = px(192.);
const PICTURES_WIDTH: Pixels = px(320.);

/// What stands next to a row.
#[derive(Clone, Copy, Default)]
struct Around {
    own_before: bool,
    own_after: bool,
    work_after: bool,
}

/// A name for an element of a row, unique in the timeline.
pub(super) fn id(key: &RowKey, name: &str) -> SharedString {
    format!("{name}-{}-{}", key.part, key.item).into()
}

/// Text that a click or a key press acts on, for what the web app draws with a bare `button`.
pub(super) fn pressable(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    theme: &Theme,
) -> Stateful<Div> {
    let ring = BoxShadow {
        color: theme.colors.ring.opacity(0.7),
        offset: point(px(0.), px(0.)),
        blur_radius: px(0.),
        spread_radius: px(2.),
        inset: true,
    };
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .tab_index(0)
        .cursor_pointer()
        .rounded(theme.sizes.radius_md)
        .focus_visible(move |style| style.shadow(vec![ring.clone()]))
}

fn chevron(is_open: bool, theme: &Theme) -> Icon {
    let name = if is_open {
        IconName::ChevronDown
    } else {
        IconName::ChevronRight
    };
    Icon::new(name)
        .size_3p5()
        .flex_shrink_0()
        .text_color(theme.colors.muted_foreground)
}

fn centered(text: impl Into<SharedString>, color: Hsla) -> Div {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .px_6()
        .text_sm()
        .text_color(color)
        .child(crate::ui::centered_words(text))
}

impl Render for TimelineView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if *self.theme != *Theme::installed(cx) {
            self.theme = Rc::new(Theme::installed(cx).clone());
        }
        self.texts.next_frame();
        // After this draw, when the list knows whether it still follows the end.
        cx.defer_in(window, |this, window, cx| {
            this.follow_hold(cx);
            this.keep_focus(window, cx);
            this.show_opened(cx);
            this.follow_width(cx);
            this.follow_light(cx);
        });
        self.moves = self.now.is_none() && !cx.reduce_motion();
        let viewport = window.viewport_size();
        self.is_narrow = viewport.width < px(640.);
        let width = self.list.viewport_bounds().size.width;
        self.width = match cx.try_global::<LastWidth>() {
            _ if width > px(0.) => width,
            Some(last) => last.0,
            None => viewport.width,
        };
        let theme = Rc::clone(&self.theme);
        let body = match self.instead() {
            Some(Instead::Loading) => {
                centered(strings::LOADING, theme.colors.muted_foreground).into_any_element()
            }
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
            .capture_any_mouse_down(cx.listener(|this, _, _, _| this.pressed = None))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event: &MouseUpEvent, _, cx| this.release(event.position, cx)),
            )
            .text_size(rems(1.))
            .text_color(theme.colors.foreground)
            .child(body)
            .children(self.notices(cx))
            .children(self.quote_action(viewport, cx))
    }
}

/// The width of the timeline that was drawn last. A new one most often takes its place, and has
/// no width of its own before its first draw.
struct LastWidth(Pixels);

impl Global for LastWidth {}

impl TimelineView {
    /// Draws again at once when the rows were drawn for another width than the list got.
    fn follow_width(&mut self, cx: &mut Context<Self>) {
        let width = self.list.viewport_bounds().size.width;
        if width <= px(0.) {
            return;
        }
        if cx
            .try_global::<LastWidth>()
            .is_none_or(|last| last.0 != width)
        {
            cx.set_global(LastWidth(width));
        }
        if width != self.width {
            cx.notify();
        }
    }

    fn messages(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let list = list(
            self.list.clone(),
            cx.processor(|this, ix: usize, window, cx| this.list_item(ix, window, cx)),
        )
        .size_full()
        .min_h(crate::ui::LEAST_LIST_HEIGHT);
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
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
                    // Over the messages, so that they keep their place when it comes and goes.
                    .children(
                        self.sync_line()
                            .map(|line| line.absolute().bottom_0().left_0().right_0()),
                    ),
            )
            .into_any_element()
    }

    fn lane(&self, content: impl IntoElement) -> Div {
        let gutter = if self.is_narrow {
            self.theme.sizes.workspace_gutter
        } else {
            self.theme.sizes.workspace_gutter_sm
        };
        div().w_full().flex().justify_center().px(gutter).child(
            div()
                .w_full()
                .min_w_0()
                .max_w(self.theme.sizes.chat_content_max_width)
                .child(content),
        )
    }

    /// `ThreadSyncLine`: the messages are from before.
    fn sync_line(&self) -> Option<Div> {
        let text = self.syncing()?;
        let has_failed = self.shown.error.is_some();
        let muted = self.theme.colors.muted_foreground;
        let icon = if has_failed {
            IconName::CircleAlert
        } else {
            IconName::RefreshCw
        };
        let line = div()
            .flex()
            .items_center()
            .gap_1p5()
            .h(SYNC_LINE_HEIGHT)
            .px_1()
            .bg(self.theme.colors.background)
            .text_xs()
            .text_color(muted)
            .child(Icon::new(icon).size_3p5().flex_shrink_0().text_color(muted))
            .child(div().min_w_0().truncate().child(text.clone()));
        Some(self.lane(line))
    }

    fn scroll_to_end_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let below = if self.syncing().is_some() {
            SYNC_LINE_HEIGHT
        } else {
            px(0.)
        };
        div()
            .absolute()
            .bottom(below)
            .left_0()
            .right_0()
            .py_1p5()
            .flex()
            .justify_center()
            .child(
                Button::new("scroll-to-end")
                    .icon(IconName::ChevronDown)
                    .label(strings::SCROLL_TO_END)
                    .variant(ButtonVariant::Glass)
                    .size(ButtonSize::Xs)
                    .on_click(cx.listener(|this, _, _, cx| this.scroll_to_end(cx))),
            )
            .into_any_element()
    }

    /// What went wrong with something the reader did.
    fn notices(&self, cx: &mut Context<Self>) -> Option<Div> {
        let problem = self.problem.as_ref()?;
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
        let notice = self.lane(alert);
        Some(notice.absolute().top_2().left_0().right_0())
    }

    fn list_item(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let content = match ix.checked_sub(LEAD) {
            None => self.lead(cx),
            Some(at) => {
                let Some(row) = self.rows.items.get(at).cloned() else {
                    return div().into_any_element();
                };
                let before = at.checked_sub(1).and_then(|at| self.rows.items.get(at));
                let after = self.rows.items.get(at + 1);
                let around = Around {
                    own_before: before.is_some_and(TimelineRow::is_own),
                    own_after: after.is_some_and(TimelineRow::is_own),
                    work_after: after.is_some_and(TimelineRow::is_work),
                };
                self.mark_row(at, &row, window, cx);
                self.row(&row, around, cx)
            }
        };
        self.lane(content).into_any_element()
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
                .w_full()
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
                .text_xs()
                .text_color(colors.muted_foreground)
                .child(crate::ui::centered_words(error.clone()))
        });
        div()
            .pt(px(if button.is_some() || error.is_some() {
                24.
            } else {
                16.
            }))
            .when(button.is_some() || error.is_some(), |this| this.pb_2())
            .flex()
            .flex_col()
            .gap_1p5()
            .children(button)
            .children(error)
            .into_any_element()
    }

    fn row(&mut self, row: &TimelineRow, around: Around, cx: &mut Context<Self>) -> AnyElement {
        let content = match &row.kind {
            RowKind::User { author, .. } => return self.user(row, author, around, cx),
            RowKind::Assistant { text } => return self.assistant(row, text.is_some(), cx),
            RowKind::Fold { fold, label } if fold.label == FoldLabel::Superseded => {
                self.attempt(row, fold, label, cx)
            }
            RowKind::Fold { fold, label } => self.fold(row, fold, label, cx),
            RowKind::MoreWork { count } => self.more_work(row, *count, cx),
            RowKind::Working(since) => self.working(*since),
            RowKind::Plan => self.plan_card(row, cx),
            RowKind::Line(line) => {
                let item = &row.item;
                if item.str("type") == Some("error") && item.str("status") == Some("failed") {
                    self.failure(row, cx)
                } else if item.str("type") == Some("system_notice") {
                    self.notice(&row.key, line, item.str("level") == Some("info"))
                } else {
                    let notice = self.line(&row.key, line);
                    let request = sign_in::Request::of(item);
                    let action = request
                        .and_then(|request| sign_in::action(id(&row.key, "sign-in"), request, cx));
                    let Some(action) = action else {
                        return notice;
                    };
                    return div()
                        .child(notice)
                        .child(div().pb_2().flex().justify_center().child(action))
                        .into_any_element();
                }
            }
            RowKind::Group(group) => self.group(row, group, cx),
            RowKind::Step(step) => self.step(row, step, cx),
            RowKind::Agents(agents) => self.agents(row, agents, cx),
            RowKind::Agent(agent) => self.agent(row, agent, cx),
            RowKind::Page(page) => {
                let opened = page.clone();
                let open = cx.listener(move |this, _, _, cx| this.open_page(&opened, cx));
                cards::page_card(id(&row.key, "page"), page, &self.theme, open).into_any_element()
            }
            RowKind::McpApp(server) => cards::app_card(server, &self.theme).into_any_element(),
            RowKind::Live(label) => self.live(&row.key, label),
            RowKind::Approval(approval) => match &self.composer {
                Some(composer) => {
                    composer.update(cx, |composer, cx| composer.own_approval(approval, cx))
                }
                None => return Empty.into_any_element(),
            },
        };
        // The space that `WorkLogBlock` leaves below a part of the log.
        let is_nested = matches!(&row.kind, RowKind::Step(step) if step.nested);
        let is_open_group = matches!(&row.kind, RowKind::Group(group) if group.expanded);
        let space = div();
        let space = match () {
            () if !row.is_work() => space,
            () if around.work_after || is_open_group => space,
            () if is_nested => space.pb_1(),
            () => space.pb_2(),
        };
        space.child(content).into_any_element()
    }

    /// The buttons that open a fold load the work that the server left out of it, too.
    fn open_fold(&mut self, fold: &Fold, cx: &mut Context<Self>) {
        self.toggle(&fold.key, cx);
        for item in fold.deferred.iter().filter(|_| !fold.expanded) {
            self.load_work(item, cx);
        }
    }

    /// `TurnFoldTimelineRow`
    fn fold(
        &self,
        row: &TimelineRow,
        fold: &Fold,
        label: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = &self.theme;
        let foreground = theme.colors.foreground;
        let group = id(&row.key, "row");
        let opened = fold.clone();
        let button = pressable(id(&row.key, "fold"), label.to_owned(), theme)
            .aria_expanded(fold.expanded)
            .flex()
            .items_center()
            .gap_1()
            .px_1()
            .text_sm()
            .line_height(relative(RELAXED))
            .text_color(theme.colors.muted_foreground)
            .hover(move |style| style.text_color(foreground))
            .child(label.to_owned())
            .child(chevron(fold.expanded, theme))
            .on_click(cx.listener(move |this, _, _, cx| this.open_fold(&opened, cx)));
        div()
            .pb_1p5()
            .child(
                div()
                    .group(group.clone())
                    .flex()
                    .items_center()
                    .gap_1()
                    .pt_1()
                    .pb_2()
                    .pr_0p5()
                    .border_b_1()
                    .border_color(theme.colors.border.opacity(0.6))
                    .child(button)
                    .child(div().flex_1())
                    .children(self.row_time(row, group)),
            )
            .into_any_element()
    }

    /// `AttemptFoldTimelineRow`
    fn attempt(
        &self,
        row: &TimelineRow,
        fold: &Fold,
        label: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = &self.theme;
        let colors = theme.colors;
        let opened = fold.clone();
        div()
            .pb_2()
            .child(
                pressable(id(&row.key, "fold"), label.to_owned(), theme)
                    .aria_expanded(fold.expanded)
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2p5()
                    .py_2()
                    .border_1()
                    .border_color(colors.border.opacity(0.6))
                    .bg(colors.muted.opacity(0.2))
                    .hover(move |style| style.bg(colors.muted.opacity(0.35)))
                    .child(chevron(fold.expanded, theme))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(colors.foreground.opacity(0.8))
                            .child(label.to_owned()),
                    )
                    .child(
                        div()
                            .text_size(theme.typography.text_2xs)
                            .text_color(colors.muted_foreground)
                            .child(strings::CUT_OFF),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.open_fold(&opened, cx))),
            )
            .into_any_element()
    }

    /// `WorkingTimelineRow`
    fn working(&self, since: Option<i64>) -> AnyElement {
        let colors = &self.theme.colors;
        let label = match since {
            Some(since) => strings::working_for(&working_for(self.now() - since, &I18n)),
            None => strings::WORKING.to_owned(),
        };
        div()
            .pb_1p5()
            .child(
                div()
                    .pt_1()
                    .pb_2()
                    .border_b_1()
                    .border_color(colors.border.opacity(0.6))
                    .child(
                        div()
                            .h_6()
                            .px_1()
                            .text_sm()
                            .line_height(relative(RELAXED))
                            .text_color(colors.muted_foreground)
                            .child(label),
                    ),
            )
            .into_any_element()
    }

    /// `TimelineRowTimestamp`: when the row began, over its end while the pointer is on it.
    pub(super) fn row_time(&self, row: &TimelineRow, group: SharedString) -> Option<Stateful<Div>> {
        let time = self.time(row, row.began()?, "began");
        Some(
            time.flex_shrink_0()
                .mr_1()
                .px_1()
                .bg(self.theme.colors.background)
                .opacity(0.)
                .group_hover(group, |style| style.opacity(1.)),
        )
    }

    pub(super) fn time(&self, row: &TimelineRow, time: i64, name: &str) -> Stateful<Div> {
        let full: SharedString = self.clock.full(time).into();
        div()
            .id(id(&row.key, name))
            .text_xs()
            .text_color(self.theme.colors.muted_foreground)
            .child(self.clock.day_aware(time, self.now()))
            .tooltip(move |window, cx| Tooltip::new(full.clone()).build(window, cx))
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

    pub(super) fn quotable_markdown(
        &mut self,
        key: &RowKey,
        text: &str,
        most_lines: Option<usize>,
        target: QuoteTarget,
        cx: &mut Context<Self>,
    ) -> TextView {
        let state = self.texts.state(key, text, cx);
        let (extensions, options) = self.markdown.clone();
        let view = TextView::new(&state).selectable(true);
        let view = match most_lines {
            Some(lines) => view.max_lines(lines),
            None => view,
        };
        let view = chat_markdown(view, extensions, options);
        let view_entity = cx.weak_entity();
        let key = key.clone();
        let selection_state = state.clone();
        view.on_selection_change(move |selection, _, cx| {
            let _ = view_entity.update(cx, |this, cx| {
                this.selection_changed(&key, &target, &selection_state, selection, cx);
            });
        })
    }

    fn quote_action(
        &self,
        viewport: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let quote = self.quote.as_ref()?;
        let x = (quote.position.x + px(8.))
            .max(px(8.))
            .min((viewport.width - px(96.)).max(px(8.)));
        let y = (quote.position.y + px(18.))
            .max(px(8.))
            .min((viewport.height - px(32.)).max(px(8.)));
        let action = div()
            .keep_text_selection("quote-selection-keep")
            .child(
                Button::new("quote-selection")
                    .icon(IconName::Reply)
                    .label(strings::QUOTE)
                    .tooltip(strings::QUOTE)
                    .variant(ButtonVariant::Glass)
                    .size(ButtonSize::Xs)
                    .on_click(
                        cx.listener(|this, _, window, cx| this.quote_selection(window, cx)),
                    ),
            );
        Some(
            deferred(anchored().position(point(x, y)).child(action))
                .with_priority(20)
                .into_any_element(),
        )
    }

    fn copy_button(&self, row: &TimelineRow) -> IconButton {
        let text = row.whole_text().to_owned();
        IconButton::new(id(&row.key, "copy"), IconName::Copy)
            .label(strings::COPY_MESSAGE)
            .tooltip(strings::COPY_MESSAGE)
            .variant(ButtonVariant::GhostMuted)
            .size(ButtonSize::IconXs)
            .on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            })
    }

    fn timestamp(&self, row: &TimelineRow) -> Option<Stateful<Div>> {
        Some(self.time(row, row.time?, "time"))
    }

    /// The actions of a message, which show under the pointer and with the keyboard.
    fn actions(group: SharedString) -> Div {
        div()
            .flex()
            .items_center()
            .gap_2()
            .h_6()
            .text_xs()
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
            let can_quote = !self.is_watched && !is_streaming && self.composer.is_some();
            let quote = can_quote
                .then(|| QuoteTarget::of(row, Arc::from(row.whole_text()), row.range.start))
                .flatten();
            match quote {
                Some(target) => self
                    .quotable_markdown(&row.key, text, None, target, cx)
                    .into_any_element(),
                None => self.markdown(&row.key, text, None, cx).into_any_element(),
            }
        };
        let group = id(&row.key, "message");
        let has_meta = row.last && row.time.is_some();
        let badge = (row.last && !sent && !is_streaming && !matches!(status, "" | "completed"))
            .then(|| self.status_mark(status));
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
        let can_reply =
            has_meta && !self.is_watched && !is_streaming && !is_blank && self.composer.is_some();
        let reply = can_reply.then(|| {
            let answered = row.clone();
            IconButton::new(id(&row.key, "reply"), IconName::Reply)
                .label(strings::REPLY)
                .tooltip(strings::REPLY)
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::IconXs)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.reply(&answered, window, cx);
                }))
        });
        div()
            .id(group.clone())
            .group(group.clone())
            .px_1()
            .when(row.first, |this| this.pt_0p5())
            .when(row.last && has_meta, |this| this.pb(px(18.)))
            .when(row.last && !has_meta, |this| this.pb(px(10.)))
            .when(!row.last, |this| this.pb_2())
            .text_sm()
            .line_height(relative(RELAXED))
            .child(body)
            .map(|this| {
                if has_meta {
                    this.child(
                        Self::actions(group)
                            .mt_1p5()
                            .children(badge)
                            .child(self.copy_button(row))
                            .children(fork)
                            .children(reply)
                            .children(self.timestamp(row)),
                    )
                } else {
                    this.children(badge.map(|badge| div().mt_1p5().flex().child(badge)))
                }
            })
            .into_any_element()
    }

    /// `AssistantStatusBadge`
    fn status_mark(&self, status: &str) -> Div {
        let theme = &self.theme;
        div()
            .rounded_full()
            .border_1()
            .border_color(theme.colors.border.opacity(0.7))
            .px_1p5()
            .py_0p5()
            .text_size(theme.typography.text_3xs)
            .text_color(theme.colors.muted_foreground)
            .child(status.to_owned())
    }

    /// `UserMessageProjectedStatus`
    fn failed_mark(&self, status: &str) -> Div {
        let theme = &self.theme;
        let color = theme.colors.destructive;
        div()
            .mr_1()
            .rounded_full()
            .border_1()
            .border_color(color.opacity(0.25))
            .bg(color.opacity(0.08))
            .px_1p5()
            .py_0p5()
            .text_size(theme.typography.text_3xs)
            .font_weight(FontWeight::MEDIUM)
            .text_color(color)
            .child(status.to_owned())
    }

    fn user(
        &mut self,
        row: &TimelineRow,
        author: &Author,
        around: Around,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Rc::clone(&self.theme);
        let colors = theme.colors;
        let group = id(&row.key, "message");
        let is_open = self.open_messages.contains(&row.key.item);
        let is_folded = matches!(author, Author::Agent(_) | Author::Automation);
        let around = Around {
            own_before: around.own_before && row.is_own(),
            own_after: around.own_after && row.is_own(),
            ..around
        };
        let above = match author {
            Author::Ortres => Some(strings::SENT_BY_ORTRES.to_owned()),
            Author::Guest(name) => Some(strings::guest(name)),
            _ => None,
        };
        let above = above.map(|text| {
            div()
                .mr_1()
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
            _ => self.own_bubble(row, around, cx),
        };
        let status = row.item.str("status").unwrap_or("completed");
        let badge = (!matches!(status, "completed" | "pending" | "waiting"))
            .then(|| self.failed_mark(status));
        let sender = match author {
            Author::Agent(Some(thread)) => Some(thread.clone()),
            _ => None,
        };
        let open = sender.map(|thread| {
            InlineButton::new(id(&row.key, "sender-thread"), strings::OPEN_THREAD)
                .tone(InlineButtonTone::Muted)
                .on_click(cx.listener(move |this, _, _, cx| this.open_thread(None, &thread, cx)))
        });
        let task = matches!(author, Author::Automation)
            .then(|| row.item.str("scheduledTaskId"))
            .flatten()
            .filter(|_| is_open)
            .map(str::to_owned);
        let automation = task.map(|task| {
            InlineButton::new(id(&row.key, "automation"), strings::OPEN_AUTOMATION)
                .tone(InlineButtonTone::Muted)
                .on_click(cx.listener(move |this, _, _, cx| this.open_automation(&task, cx)))
        });
        let link = prompt_link(row.whole_text()).map(|link| {
            IconButton::new(id(&row.key, "prompt-link"), IconName::Link)
                .label(strings::COPY_PROMPT_LINK)
                .tooltip(strings::COPY_PROMPT_LINK)
                .variant(ButtonVariant::GhostMuted)
                .size(ButtonSize::IconXs)
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(link.clone()));
                })
        });
        let target = (!self.is_watched && matches!(author, Author::You))
            .then(|| self.rewind_target(&row.item, cx))
            .flatten();
        let edit = target.map(|(turns, is_ready)| {
            let message = row.item.clone();
            IconButton::new(id(&row.key, "edit"), IconName::Pencil)
                .label(strings::EDIT_FROM_HERE)
                .tooltip(strings::EDIT_FROM_HERE)
                .variant(ButtonVariant::GhostMuted)
                .size(ButtonSize::IconXs)
                .disabled(!is_ready)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.ask_rewind(message.clone(), turns, window, cx);
                }))
        });
        let actions = Self::actions(group.clone())
            .children(open)
            .children(automation)
            .children(self.timestamp(row))
            .child(self.copy_button(row))
            .children(edit)
            .children(link);
        // Between messages of one person the actions stand beside the message, where they fit.
        let is_floating = around.own_after && self.width >= FLOATING_ACTIONS;
        let (beside, below) = if is_floating {
            (Some(actions), None)
        } else {
            (None, (!is_folded || is_open).then_some(actions))
        };
        let beside = beside.map(|actions| {
            div()
                .absolute()
                .right(relative(1.))
                .top_0()
                .bottom_0()
                .mr_2()
                .flex()
                .items_center()
                .child(actions)
        });
        div()
            .id(group.clone())
            .group(group)
            .map(|this| {
                if around.own_after {
                    this.pb_1()
                } else {
                    this.pb_4()
                }
            })
            .flex()
            .flex_col()
            .items_end()
            .gap_1()
            .children(above)
            .children(self.steer(row))
            .child(bubble.children(beside))
            .children(badge)
            .children(below.map(|below| below.pr_1()))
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
                .mr_1()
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
            .relative()
            .max_w(relative(0.8))
            .min_w_0()
            .rounded(self.theme.sizes.radius_2xl)
            .bg(self.theme.colors.message_surface)
            .text_color(self.theme.colors.message_foreground)
            .text_sm()
            .line_height(relative(RELAXED))
    }

    /// The message in its bubble, below its pictures. Files alone show as cards.
    fn own_bubble(&mut self, row: &TimelineRow, around: Around, cx: &mut Context<Self>) -> Div {
        let theme = Rc::clone(&self.theme);
        let is_open = self.open_messages.contains(&row.key.item);
        let pictures = self.pictures(&row.item, cx);
        let has_text = !row.text().is_empty();
        let files = self.files(&row.item, !has_text && pictures.is_none(), cx);
        if !has_text && (pictures.is_some() || files.is_some()) {
            let shown = div().relative().max_w(relative(0.8)).min_w_0();
            return shown
                .flex()
                .flex_col()
                .items_end()
                .gap_1()
                .children(pictures)
                .children(files);
        }
        let source = has_text.then(|| super::texts::user_message_markdown(row.text()));
        let text = source.as_ref().map(|source| {
            let lines = (!is_open).then_some(COLLAPSED_LINES);
            self.markdown(&row.key, source, lines, cx)
        });
        let is_long = is_open
            || (source.as_ref().is_some_and(|source| {
                let state = self.texts.state(&row.key, source, cx);
                state.read(cx).is_clamped()
            }));
        let more = is_long.then(|| {
            let label = if is_open {
                strings::SHOW_LESS
            } else {
                strings::SHOW_MORE
            };
            let item = Arc::clone(&row.key.item);
            let button = Button::new(id(&row.key, "more"))
                .label(label)
                .variant(ButtonVariant::GhostMuted)
                .size(ButtonSize::Xs)
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_message(&item, cx)));
            div().mt_1p5().flex().justify_end().child(button)
        });
        let tight = theme.sizes.radius_md;
        let bubble = self
            .bubble()
            .p_3()
            .when(pictures.is_some() || around.own_before, |this| {
                this.rounded_tr(tight)
            })
            .when(around.own_after, |this| this.rounded_br(tight))
            .children(files.map(|files| div().mb_2().child(files)))
            .children(text)
            .children(more);
        let Some(pictures) = pictures else {
            return bubble;
        };
        div()
            .relative()
            .w_full()
            .flex()
            .flex_col()
            .items_end()
            .gap_1()
            .child(div().max_w(relative(0.8)).child(pictures))
            .child(bubble)
    }

    /// Opens or closes a long message of a person, or one that another agent sent.
    pub(super) fn toggle_message(&mut self, item: &Arc<str>, cx: &mut Context<Self>) {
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
    ) -> Div {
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
                    .flex_shrink_0()
                    .text_color(theme.colors.muted_foreground),
            )
            .child(
                div()
                    .flex_none()
                    .max_w(relative(0.5))
                    .truncate()
                    .text_color(theme.colors.muted_foreground)
                    .child(sender),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(summary.chars().take(300).collect::<String>()),
            )
            .child(
                Icon::new(if is_open {
                    IconName::ChevronUp
                } else {
                    IconName::ChevronDown
                })
                .size_3p5()
                .flex_shrink_0()
                .text_color(theme.colors.muted_foreground),
            )
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_message(&item, cx)));
        let body = is_open.then(|| {
            div()
                .id(id(&row.key, "body"))
                .px_3()
                .pb_3()
                .max_h(rems(OPENED_HEIGHT))
                .overflow_y_scroll()
                .children(self.pictures(&row.item, cx))
                .children(self.files(&row.item, false, cx))
                .child(self.markdown(&row.key, row.text(), None, cx))
        });
        self.bubble()
            .when(is_open, |this| this.w_full())
            .child(head)
            .children(body)
    }

    /// The pictures of a message in one shape, a single one in its own.
    fn pictures(&mut self, item: &Row, cx: &mut Context<Self>) -> Option<Div> {
        let files = attached(item).filter(|file| is_picture(file));
        let names = files.map(|file| (text(file, "id"), text(file, "name")));
        let pictures: Vec<(&str, &str)> = names.collect();
        let colors = self.theme.colors;
        let (count, radius) = (pictures.len(), self.theme.sizes.radius_2xl);
        let frame = div().rounded(radius).overflow_hidden();
        if let [(file, name)] = pictures[..] {
            return Some(match self.picture(file, cx) {
                Picture::Ready(image) => {
                    let picture = img(image)
                        .h(PICTURE_HEIGHT)
                        .min_w(px(96.))
                        .max_w_full()
                        .object_fit(ObjectFit::Contain);
                    frame.child(enlarging(file, name, &files_of(&pictures), picture, cx))
                }
                other => frame.child(self.no_picture(&other, name).h(PICTURE_HEIGHT).w(px(256.))),
            });
        }
        if count == 0 {
            return None;
        }
        let height = if count == 2 {
            PICTURE_HEIGHT
        } else {
            PICTURE_HEIGHT / 2.
        };
        let half = (PICTURES_WIDTH - px(1.)) / 2.;
        let mut cells = Vec::new();
        let files = files_of(&pictures);
        for (at, (file, name)) in pictures.into_iter().enumerate() {
            let is_wide = count % 2 == 1 && at + 1 == count;
            let cell = div()
                .w(if is_wide { PICTURES_WIDTH } else { half })
                .h(height)
                .overflow_hidden()
                .bg(colors.background);
            cells.push(match self.picture(file, cx) {
                Picture::Ready(image) => {
                    let picture = img(image).size_full().object_fit(ObjectFit::Cover);
                    cell.child(enlarging(file, name, &files, picture, cx).size_full())
                }
                other => cell.child(self.no_picture(&other, name).size_full()),
            });
        }
        let grid = frame.w(PICTURES_WIDTH).max_w_full().flex().flex_wrap();
        Some(
            grid.gap(px(1.))
                .bg(colors.foreground.opacity(0.1))
                .children(cells),
        )
    }

    fn no_picture(&self, picture: &Picture, name: &str) -> Div {
        let text = match picture {
            Picture::Failed => strings::IMAGE_UNAVAILABLE.to_owned(),
            _ => name.to_owned(),
        };
        div()
            .flex()
            .items_center()
            .justify_center()
            .px_2()
            .bg(self.theme.colors.background.opacity(0.7))
            .text_size(self.theme.typography.text_2xs)
            .text_color(self.theme.colors.muted_foreground.opacity(0.7))
            .child(text)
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
}

pub(super) fn attached(item: &Row) -> impl Iterator<Item = &Value> {
    let files = item.get("attachments").and_then(Value::as_array);
    files.into_iter().flatten()
}

pub(super) fn text<'a>(file: &'a Value, key: &str) -> &'a str {
    file.get(key).and_then(Value::as_str).unwrap_or_default()
}

pub(super) fn is_picture(file: &Value) -> bool {
    text(file, "type") == "image" || text(file, "mimeType").starts_with("image/")
}

fn files_of(pictures: &[(&str, &str)]) -> Vec<(String, String)> {
    let owned = pictures
        .iter()
        .map(|(file, name)| ((*file).to_owned(), (*name).to_owned()));
    owned.collect()
}

/// `picture`, which a click shows large.
fn enlarging(
    file: &str,
    name: &str,
    files: &[(String, String)],
    picture: Img,
    cx: &mut Context<TimelineView>,
) -> Stateful<Div> {
    let (id, files) = (file.to_owned(), files.to_vec());
    div()
        .id(SharedString::from(format!("picture-{file}")))
        .cursor_pointer()
        .role(Role::Button)
        .aria_label(format!("Preview {name}"))
        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
            this.view_picture(&files, &id, window, cx);
        }))
        .child(picture)
}
