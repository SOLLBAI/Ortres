//! Under the messages: who asks and who works, the box, and the settings of the chat
//! (`WorkingMembersBar.tsx`, `StopAllButton.tsx`, `ReplyDelayControls.tsx`).

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::super::confirm::{Answer, Confirm};
use super::super::kit::{self, AvatarSize, pressable};
use super::super::menus::{self, Entry, Pick, Place};
use super::super::strings::with;
use super::super::team_settings::panel::{REPLY_DELAYS, delay_label};
use super::super::workspace::document::{self as document, flag, number, some_text, text};
use super::super::workspace::form::{fit_effort, provider_switch};
use super::super::workspace::messages::deadline;
use super::super::workspace::providers::{Provider, model_label};
use super::super::workspace::{Conversation, PageEvent, cards, runs};
use super::words::{self, Step};
use super::{Chat, Typed, strings as s};
use crate::screens::thread::timeline::clock::now_ms;
use crate::theme::Theme;
use crate::ui::{
    Button, ButtonSize, ButtonVariant, IconButton, Spinner, SpinnerSize, SpinnerTone, stop_icon,
};

/// The entry of the project menu that is no project.
const ADD_PROJECT: &str = "add-project";
/// Faces on the folded line; the rest are a number.
const SUMMARY_FACES: usize = 5;

/// A member that works. Messages sent meanwhile wait behind its run, so Stop ends all of them.
struct Working<'a> {
    agent: &'a Value,
    thread: &'a str,
    is_manager: bool,
    stopping: bool,
}

fn working(runs: Vec<runs::Run<'_>>) -> Vec<Working<'_>> {
    let mut rows: Vec<Working<'_>> = Vec::new();
    for run in runs {
        let held = rows
            .iter_mut()
            .find(|row| text(row.agent, "id") == text(run.agent, "id"));
        match held {
            Some(row) => row.stopping &= run.stopping,
            None => rows.push(Working {
                agent: run.agent,
                thread: run.thread,
                is_manager: run.is_manager,
                stopping: run.stopping,
            }),
        }
    }
    rows
}

/// What a pick of a model changes. Another provider brings its own names along.
fn model_patch(
    agent: &Value,
    provider: &str,
    model: &str,
    providers: &[Provider],
) -> Option<Value> {
    let mut patch = if provider == text(agent, "providerInstanceId") {
        json!({})
    } else {
        provider_switch(agent, provider, providers)?
    };
    patch["model"] = json!(model);
    fit_effort(agent, &mut patch, providers);
    Some(patch)
}

/// `m:ss` until a time.
fn left_until(at: i64, now: i64) -> String {
    let seconds = ((at - now).max(0) + 999) / 1000;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

impl Chat {
    pub(super) fn draw_foot(
        &self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let workspace = self.workspace.read(cx);
        let can_edit = workspace.can_edit();
        let held = workspace.held_doc();
        let doc = &*held;
        let group = self.group(doc);
        let runs = group
            .filter(|_| can_edit)
            .map(|group| runs::working(doc, group))
            .unwrap_or_default();
        let stoppable: Vec<&str> = runs
            .iter()
            .filter(|run| !run.stopping)
            .map(|run| text(run.agent, "id"))
            .collect();
        let rows = working(runs);
        let requests = self
            .sessions
            .values()
            .map(|session| session.requests.clone());
        let team = group.map(|group| text(group, "id"));
        let queued = team.map_or(0, |team| {
            cards::team_tasks(doc, team)
                .into_iter()
                .filter(|task| cards::is_waiting_in_queue(task))
                .count()
        });
        let cut_off = team
            .map(|team| runs::interrupted(doc, team))
            .unwrap_or_default();
        let ends_at = group.and_then(|group| deadline(doc, group));
        let foot = div()
            .relative()
            .flex_none()
            .border_t_1()
            .border_color(theme.colors.border)
            .p(px(10.))
            .children(requests)
            .when(queued > 0, |this| this.child(self.queue(queued, theme, cx)))
            .when(!cut_off.is_empty(), |this| {
                this.child(self.cut_off(&cut_off, can_edit, theme, cx))
            })
            .when(!rows.is_empty(), |this| {
                this.child(self.working_bar(&rows, &stoppable, theme, cx))
            })
            .children(ends_at.map(|at| {
                div()
                    .mb_1()
                    .flex()
                    .items_center()
                    .gap_2()
                    .rounded(theme.sizes.radius_lg)
                    .border_1()
                    .border_dashed()
                    .border_color(theme.colors.border)
                    .bg(theme.colors.muted.opacity(0.4))
                    .px(px(10.))
                    .py(px(6.))
                    .text_size(theme.typography.text_3xs)
                    .text_color(theme.colors.muted_foreground)
                    .child(Icon::new(IconName::Clock).size(px(14.)).flex_none())
                    .child(div().flex_1().min_w_0().truncate().child(with(
                        s::GATHERING,
                        "left",
                        &left_until(at, now_ms()),
                    )))
                    .when(can_edit, |this| {
                        this.child(
                            Button::new("chat-send-now")
                                .icon(IconName::Send)
                                .label(s::SEND_NOW)
                                .variant(ButtonVariant::Outline)
                                .size(ButtonSize::Xs)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let team = this.conversation.id().to_owned();
                                    this.workspace
                                        .update(cx, |workspace, cx| workspace.send_now(&team, cx));
                                })),
                        )
                    })
            }));
        foot.children(self.conflict.clone().map(|conflict| {
            div()
                .mb_1()
                .text_size(theme.typography.text_3xs)
                .text_color(theme.colors.destructive)
                .child(conflict)
        }))
        .child(self.message_box(&stoppable, theme, window, cx))
        .child(self.settings_row(theme, cx))
        .children(self.offers(theme, cx))
    }

    /// Members whose runs were cut off, as when the app closed. Nothing goes on by itself
    /// (`InterruptedMembersBar.tsx`).
    fn cut_off(
        &self,
        members: &[(&Value, Vec<String>)],
        can_edit: bool,
        theme: &Theme,
        cx: &Context<Self>,
    ) -> Div {
        let colors = &theme.colors;
        let go_on = |requests: Vec<String>| {
            cx.listener(move |this: &mut Self, _: &ClickEvent, _, cx| {
                this.workspace
                    .update(cx, |workspace, cx| workspace.go_on(&requests, cx));
            })
        };
        let many = members.len() > 1;
        let words = if many {
            with(s::INTERRUPTED_MANY, "count", &members.len().to_string())
        } else {
            s::INTERRUPTED_ONE.to_owned()
        };
        let all = can_edit.then(|| {
            let requests = members.iter().flat_map(|(_, requests)| requests.clone());
            Button::new("chat-continue")
                .icon(IconName::Play)
                .label(if many { s::CONTINUE_ALL } else { s::CONTINUE })
                .size(ButtonSize::Xs)
                .on_click(go_on(requests.collect()))
        });
        let rows = members.iter().map(|(agent, requests)| {
            let (id, name) = (text(agent, "id"), text(agent, "name"));
            let one = (can_edit && many).then(|| {
                IconButton::new(
                    SharedString::from(format!("chat-continue-{id}")),
                    IconName::Play,
                )
                .label(with(s::CONTINUE_MEMBER, "name", name))
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::IconMicro)
                .on_click(go_on(requests.clone()))
            });
            let dismissed = requests.clone();
            let dismiss = can_edit.then(|| {
                IconButton::new(
                    SharedString::from(format!("chat-dismiss-{id}")),
                    IconName::X,
                )
                .label(with(s::DISMISS_MEMBER, "name", name))
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::IconMicro)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.workspace
                        .update(cx, |workspace, cx| workspace.dismiss(&dismissed, cx));
                }))
            });
            div()
                .flex()
                .items_center()
                .gap_1()
                .rounded(theme.sizes.radius_md)
                .border_1()
                .border_color(colors.border)
                .bg(colors.background)
                .py(px(2.))
                .pl_1()
                .pr(px(2.))
                .child(kit::avatar(
                    name,
                    text(agent, "color"),
                    some_text(agent, "avatar"),
                    AvatarSize::Xs,
                    false,
                    theme,
                ))
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .child(format!("@{name}")),
                )
                .children(one)
                .children(dismiss)
        });
        div()
            .mb_2()
            .rounded(theme.sizes.radius_lg)
            .border_1()
            .border_color(colors.border)
            .bg(colors.muted.opacity(0.4))
            .p(px(6.))
            .text_size(theme.typography.text_3xs)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .pl(px(2.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(colors.muted_foreground)
                            .child(words),
                    )
                    .children(all),
            )
            .child(
                div()
                    .id("chat-interrupted")
                    .role(Role::List)
                    .aria_label(s::INTERRUPTED)
                    .mt_1()
                    .flex()
                    .flex_wrap()
                    .gap_1()
                    .children(rows),
            )
    }

    fn queue(&self, count: usize, theme: &Theme, cx: &Context<Self>) -> impl IntoElement + use<> {
        let (hover, bright) = (theme.colors.accent.opacity(0.6), theme.colors.foreground);
        pressable("chat-queue", theme)
            .mb_2()
            .w_full()
            .flex()
            .items_center()
            .gap_2()
            .rounded(theme.sizes.radius_lg)
            .border_color(theme.colors.border)
            .bg(theme.colors.muted.opacity(0.4))
            .px(px(10.))
            .py_1()
            .text_size(theme.typography.text_3xs)
            .text_color(theme.colors.muted_foreground)
            .hover(move |style| style.bg(hover).text_color(bright))
            .on_click(cx.listener(|this, _, _, cx| this.emit(PageEvent::OpenTasks, cx)))
            .child(Icon::new(IconName::ListChecks).size_3())
            .child(with(s::IN_QUEUE, "count", &count.to_string()))
            .child(div().flex_1())
            .child(div().font_weight(FontWeight::MEDIUM).child(s::OPEN))
    }

    /// The newest step of a session, as far as this app has loaded it.
    fn step(&self, thread: &str, cx: &App) -> Option<Step> {
        let session = self.sessions.get(thread)?;
        let state = session.context.read(cx).timeline()?.state();
        let projection = state.projection.as_ref()?;
        words::latest_step(
            projection
                .visible_turn_items
                .iter()
                .map(|row| row.item.value()),
        )
    }

    fn working_bar(
        &self,
        rows: &[Working<'_>],
        stoppable: &[&str],
        theme: &Theme,
        cx: &Context<Self>,
    ) -> Div {
        let bar = div().mb_2();
        let list = |rows: Vec<AnyElement>| {
            div()
                .id("chat-working")
                .role(Role::List)
                .aria_label(s::WORKING_NOW)
                .max_h(px(224.))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap_1()
                .children(rows)
        };
        let muted = theme.colors.muted_foreground;
        let fold = |id: &'static str| {
            pressable(id, theme)
                .rounded(theme.sizes.radius_md)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.expanded = !this.expanded;
                    cx.notify();
                }))
        };
        if rows.len() == 1 || self.expanded {
            let hover = (theme.colors.muted.opacity(0.5), theme.colors.foreground);
            let less = (rows.len() > 1).then(|| {
                fold("chat-working-less")
                    .mt_1()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap_1()
                    .py(px(2.))
                    .text_size(theme.typography.text_4xs)
                    .text_color(muted)
                    .hover(move |style| style.bg(hover.0).text_color(hover.1))
                    .child(Icon::new(IconName::ChevronUp).size_3())
                    .child(s::SHOW_LESS)
            });
            let rows = rows
                .iter()
                .map(|row| self.working_row(row, theme, cx).into_any_element());
            return bar.child(list(rows.collect())).children(less);
        }
        let faces = rows
            .iter()
            .take(SUMMARY_FACES)
            .enumerate()
            .map(|(index, row)| {
                let name = text(row.agent, "name");
                let step = self.step(row.thread, cx);
                let (said, shown) = match &step {
                    None => (with(s::MEMBER_WORKING, "name", name), format!("@{name}")),
                    Some(step) => (
                        with(
                            &with(s::MEMBER_WORKING_ON, "name", name),
                            "step",
                            &step.label,
                        ),
                        format!("@{name} · {}", step.label),
                    ),
                };
                let ring = theme.colors.ring;
                div()
                    .id(ElementId::Name(
                        format!("chat-face-{}", text(row.agent, "id")).into(),
                    ))
                    .tab_index(0)
                    .role(Role::Image)
                    .aria_label(said)
                    .rounded_full()
                    .border_1()
                    .border_color(theme.colors.transparent)
                    .focus_visible(move |style| style.border_color(ring))
                    .tooltip(kit::hint(shown))
                    .when(index > 0, |this| this.ml(px(-6.)))
                    .child(kit::avatar(
                        text(row.agent, "name"),
                        text(row.agent, "color"),
                        some_text(row.agent, "avatar"),
                        AvatarSize::Xs,
                        false,
                        theme,
                    ))
            });
        let more = rows.len().saturating_sub(SUMMARY_FACES);
        let more = (more > 0).then(|| {
            div()
                .ml(px(-6.))
                .size_4()
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(theme.colors.muted)
                .border_1()
                .border_color(theme.colors.border)
                .text_size(theme.typography.text_4xs)
                .font_weight(FontWeight::MEDIUM)
                .text_color(muted)
                .child(format!("+{more}"))
        });
        let latest = rows.last().and_then(|row| {
            let step = self.step(row.thread, cx)?;
            let words = with(s::LATEST, "name", text(row.agent, "name"));
            Some(with(&words, "step", &step.label))
        });
        bar.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .rounded(theme.sizes.radius_lg)
                .border_1()
                .border_color(theme.colors.border)
                .bg(theme.colors.muted.opacity(0.4))
                .py_1()
                .pl(px(6.))
                .pr_1()
                .text_size(theme.typography.text_3xs)
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .children(faces)
                        .children(more),
                )
                .child(
                    fold("chat-working-more")
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .flex_none()
                                .font_weight(FontWeight::MEDIUM)
                                .child(with(s::MEMBERS_WORKING, "count", &rows.len().to_string())),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(muted)
                                .children(latest),
                        )
                        .child(
                            Icon::new(IconName::ChevronDown)
                                .size_3()
                                .flex_none()
                                .text_color(muted),
                        ),
                )
                .child(self.turning("chat-working-turns"))
                .child(self.stop_all("chat-stop-working", rows.len(), stoppable, false, cx)),
        )
    }

    fn turning(&self, id: impl Into<SharedString>) -> Spinner {
        Spinner::new(id)
            .size(SpinnerSize::Xs)
            .tone(SpinnerTone::Muted)
            .label(s::WORKING_NOW)
    }

    fn working_row(&self, row: &Working<'_>, theme: &Theme, cx: &Context<Self>) -> Div {
        let (agent, muted) = (row.agent, theme.colors.muted_foreground);
        let (id, name) = (text(agent, "id").to_owned(), text(agent, "name"));
        let is_paused = flag(agent, "pausedByUser");
        let key = |what: &str| SharedString::from(format!("chat-{what}-{id}"));
        let doing = if is_paused {
            s::IS_PAUSED
        } else if row.stopping {
            s::IS_STOPPING
        } else if row.is_manager {
            s::MANAGER_WORKS
        } else {
            s::IS_WORKING
        };
        let step = self.step(row.thread, cx).map(|step| {
            div()
                .truncate()
                .text_size(theme.typography.text_4xs)
                .text_color(muted)
                .child(with(
                    &with(s::STEP, "count", &step.count.to_string()),
                    "step",
                    &step.label,
                ))
        });
        let watched = id.clone();
        let paused = id.clone();
        let stopped = id.clone();
        let pause = (!row.is_manager).then(|| {
            let (icon, label, full) = if is_paused {
                (IconName::Play, s::RESUME, s::RESUME_MEMBER)
            } else {
                (IconName::Pause, s::PAUSE, s::PAUSE_MEMBER)
            };
            Button::new(key("pause"))
                .icon(icon)
                .label(label)
                .aria_label(with(full, "name", name))
                .variant(ButtonVariant::Outline)
                .size(ButtonSize::Xs)
                .on_click(cx.listener(move |this, _, _, cx| {
                    let patch = json!({ "pausedByUser": !is_paused });
                    this.workspace.update(cx, |workspace, cx| {
                        workspace.update_agent(&paused, patch, cx)
                    });
                }))
        });
        div()
            .flex()
            .items_center()
            .gap_2()
            .rounded(theme.sizes.radius_lg)
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.muted.opacity(0.4))
            .py_1()
            .pl(px(6.))
            .pr_1()
            .text_size(theme.typography.text_3xs)
            .child(
                pressable(key("watch"), theme)
                    .aria_label(with(s::WATCH_SESSION, "name", name))
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_2()
                    .rounded(theme.sizes.radius_md)
                    .hover(|style| style.underline())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.emit(PageEvent::OpenSession(watched.clone()), cx);
                    }))
                    .child(kit::avatar(
                        name,
                        text(agent, "color"),
                        some_text(agent, "avatar"),
                        AvatarSize::Xs,
                        false,
                        theme,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        div()
                                            .truncate()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(format!("@{name}")),
                                    )
                                    .child(div().flex_none().text_color(muted).child(doing)),
                            )
                            .children(step),
                    )
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(2.))
                            .text_size(theme.typography.text_4xs)
                            .text_color(muted)
                            .child(Icon::new(IconName::Eye).size_3())
                            .child(s::WATCH),
                    ),
            )
            .child(self.turning(key("turns")))
            .children(pause)
            .child(
                Button::new(key("stop"))
                    .icon(stop_icon())
                    .label(if row.stopping { s::FORCE_STOP } else { s::STOP })
                    .aria_label(with(s::STOP_MEMBER, "name", name))
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Xs)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.workspace
                            .update(cx, |workspace, cx| workspace.stop_member(&stopped, cx));
                    })),
            )
    }

    /// The member that Stop can end alone: who gets plain messages, or the manager.
    fn stop_only(&self, stoppable: &[&str], cx: &App) -> Option<(String, String)> {
        if stoppable.len() < 2 {
            return None;
        }
        let doc = self.workspace.read(cx).doc();
        let leader = self.leader(doc).map(|leader| text(leader, "id"));
        let manager = self
            .group(doc)
            .and_then(|group| some_text(group, "deputyId"));
        let id = [leader, manager]
            .into_iter()
            .flatten()
            .find(|id| stoppable.contains(id))?;
        let name = text(document::agent(doc, id)?, "name");
        Some((id.to_owned(), name.to_owned()))
    }

    fn stop_all(
        &self,
        id: &'static str,
        count: usize,
        stoppable: &[&str],
        offers_one: bool,
        cx: &Context<Self>,
    ) -> IconButton {
        let words = if count == 1 {
            s::STOP_ONE.to_owned()
        } else {
            with(s::STOP_MANY, "count", &count.to_string())
        };
        let only = offers_one.then(|| self.stop_only(stoppable, cx)).flatten();
        let title = format!("{words}?");
        IconButton::new(id, stop_icon())
            .label(words)
            .tooltip(s::STOP_ALL)
            .variant(ButtonVariant::Destructive)
            .size(ButtonSize::IconSm)
            .disabled(stoppable.is_empty())
            .on_click(cx.listener(move |this, _, window, cx| {
                this.ask_stop(title.clone(), only.clone(), window, cx);
            }))
    }

    fn ask_stop(
        &mut self,
        title: String,
        only: Option<(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut detail = s::STOP_DETAIL.to_owned();
        if let Some((_, name)) = &only {
            detail.push_str(&with(s::STOP_ONLY_DETAIL, "name", name));
        }
        let confirm = cx.new(|cx| {
            let confirm =
                Confirm::new(title, detail, s::STOP_ALL, window, cx).stay(s::KEEP_WORKING);
            match &only {
                Some((_, name)) => confirm.other(with(s::STOP_ONLY, "name", name)),
                None => confirm,
            }
        });
        self.ask(confirm, cx, move |this, answer, cx| {
            let team = this.conversation.id().to_owned();
            this.workspace
                .update(cx, |workspace, cx| match (answer, &only) {
                    (Answer::Confirmed(_), _) => workspace.stop_team(&team, cx),
                    (Answer::Other, Some((id, _))) => workspace.stop_member(id, cx),
                    _ => {}
                });
        });
    }

    fn message_box(
        &self,
        stoppable: &[&str],
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let workspace = self.workspace.read(cx);
        let can_edit = workspace.can_edit();
        let doc = workspace.doc();
        let label = if self.leader(doc).is_none() {
            s::MESSAGE_OR_MENTION
        } else {
            s::MESSAGE_TEAM
        };
        let is_empty = self.draft(cx).trim().is_empty();
        let controls = match &self.conversation {
            Conversation::Agent(id) => document::agent(doc, id).map(|agent| {
                div()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(menus::bounded(self.any_model(agent, cx)))
                    .child(menus::effort(&self.workspace, agent, cx))
                    .children(self.model_note(agent, cx).map(|note| {
                        div()
                            .min_w_0()
                            .max_w(px(192.))
                            .truncate()
                            .pl_1()
                            .text_size(theme.typography.text_4xs)
                            .text_color(theme.colors.muted_foreground)
                            .child(note)
                    }))
            }),
            Conversation::Team(_) => None,
        };
        let end = if is_empty && !stoppable.is_empty() {
            self.stop_all("chat-stop-all", stoppable.len(), stoppable, true, cx)
        } else {
            IconButton::new("chat-send", IconName::Send)
                .label(s::SEND)
                .variant(ButtonVariant::Default)
                .size(ButtonSize::IconSm)
                .disabled(!can_edit || is_empty || self.busy)
                .loading(self.busy)
                .on_click(cx.listener(|this, _, window, cx| this.send(window, cx)))
        };
        let placeholder = SharedString::from(if can_edit { label } else { s::READ_ONLY });
        if self.input.read(cx).presentation().placeholder() != &placeholder {
            self.input.update(cx, |input, cx| {
                input.set_placeholder(placeholder, window, cx);
            });
        }
        let has_focus = self.input.focus_handle(cx).is_focused(window);
        div()
            .flex()
            .items_end()
            .gap_1()
            .rounded(theme.sizes.radius_xl)
            .border_1()
            .border_color(if has_focus {
                theme.colors.ring
            } else {
                theme.colors.border
            })
            .bg(theme.colors.background)
            .p(px(6.))
            .child(self.field(label, cx))
            .child(
                IconButton::new("chat-emoji", IconName::FaceSlightlySmiling)
                    .label(s::EMOJI)
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::IconSm)
                    .disabled(!can_edit)
                    .on_click(cx.listener(|this, _, window, cx| {
                        let draft = format!("{}🙂", this.draft(cx));
                        let end = draft.len();
                        this.input.update(cx, |input, cx| {
                            input.set_value(draft, window, cx);
                            input.set_selected_range(end..end, cx);
                        });
                        cx.notify();
                    })),
            )
            .children(controls)
            .child(end)
    }

    /// The models of every provider, for an agent that has no session yet.
    fn any_model(&self, agent: &Value, cx: &Context<Self>) -> AnyElement {
        let workspace = self.workspace.read(cx);
        let providers = workspace.providers();
        let (provider, slug) = (text(agent, "providerInstanceId"), text(agent, "model"));
        let is_current = |id: &str, model: &str| id == provider && model == slug;
        let models: Vec<(String, String)> = providers
            .iter()
            .flat_map(|it| {
                it.models
                    .iter()
                    .map(move |model| (it.id.clone(), model.slug.clone()))
            })
            .collect();
        let value = models.iter().position(|(id, model)| is_current(id, model));
        let options = providers
            .iter()
            .flat_map(|it| {
                it.models
                    .iter()
                    .map(move |model| (model.name.clone(), it.label.clone()))
            })
            .enumerate()
            .map(|(at, (name, label))| Entry::new(at.to_string(), name).detail(label))
            .collect();
        let shown = model_label(providers, provider, slug);
        let (held, id) = (self.workspace.clone(), text(agent, "id").to_owned());
        Pick {
            id: "chat-model".into(),
            label: shown.into(),
            name: super::super::fields::strings::MODEL.into(),
            icon: None,
            heading: None,
            note: None,
            options,
            value: value.map(|at| at.to_string()).unwrap_or_default().into(),
            place: Place::Bar,
            disabled: !workspace.can_edit() || !document::can_change_model(workspace.doc(), agent),
        }
        .show(move |picked, _, cx| {
            let picked = picked.parse().ok().and_then(|at: usize| models.get(at));
            let Some((provider, model)) = picked else {
                return;
            };
            held.update(cx, |workspace, cx| {
                let doc = workspace.doc();
                let agent = document::agent(doc, &id)
                    .filter(|agent| document::can_change_model(doc, agent));
                let patch = agent
                    .and_then(|agent| model_patch(agent, provider, model, workspace.providers()));
                if let Some(patch) = patch {
                    workspace.update_agent(&id, patch.clone(), cx);
                    workspace.sync_profile(&id, &patch, cx);
                }
            });
        })
    }

    /// Why the model cannot change, or when a change counts.
    pub(super) fn model_note(&self, agent: &Value, cx: &App) -> Option<&'static str> {
        if !document::can_change_model(self.workspace.read(cx).doc(), agent) {
            return Some(s::MODEL_LOCKED);
        }
        let (model, _) = self.before.as_ref()?;
        (*model != super::runs_with(agent).0).then_some(s::APPLIES_NEXT)
    }

    /// The names or commands that fit what is typed, over the box.
    fn offers(&self, theme: &Theme, cx: &Context<Self>) -> Option<AnyElement> {
        let typed = self.typed.as_ref()?;
        let is_mention = matches!(typed, Typed::Mention(_));
        let place = || {
            div()
                .absolute()
                .bottom(relative(1.))
                .left(px(10.))
                .mb_1()
                .border_1()
                .border_color(theme.colors.border)
                .bg(theme.colors.popover)
                .text_color(theme.colors.popover_foreground)
                .text_xs()
                .shadow_md()
                .occlude()
        };
        let muted = theme.colors.muted_foreground;
        if self.suggestions.is_empty() {
            let workspace = self.workspace.read(cx);
            let words = match self.target(cx) {
                _ if is_mention => return None,
                None => s::PICK_FOR_COMMANDS,
                Some(agent) => match super::commands::of(workspace, agent, "", true) {
                    None => s::NO_COMMANDS,
                    Some(_) => s::NO_MATCHING_COMMAND,
                },
            };
            return Some(
                place()
                    .right(px(10.))
                    .rounded(theme.sizes.radius_xl)
                    .px_3()
                    .py(px(10.))
                    .text_color(muted)
                    .child(words)
                    .into_any_element(),
            );
        }
        let workspace = self.workspace.read(cx);
        let rows = self.suggestions.iter().enumerate().map(|(index, offer)| {
            let accent = theme.colors.accent;
            let member = offer
                .member
                .as_deref()
                .and_then(|id| document::agent(workspace.doc(), id));
            let detail = member.map_or_else(
                || offer.detail.clone(),
                |member| kit::provider_model(workspace.providers(), member),
            );
            let face = member.map(|member| {
                kit::avatar(
                    text(member, "name"),
                    text(member, "color"),
                    some_text(member, "avatar"),
                    AvatarSize::Sm,
                    false,
                    theme,
                )
            });
            let is_command = member.is_none();
            div()
                .id(("chat-offer", index))
                .role(Role::ListBoxOption)
                .aria_label(offer.label.clone())
                .aria_selected(index == self.highlight)
                .flex_none()
                .w_full()
                .flex()
                .items_center()
                .gap_2()
                .rounded(theme.sizes.radius_md)
                .px_2()
                .py(px(6.))
                .cursor_pointer()
                .when(index == self.highlight, |this| this.bg(accent))
                .hover(move |style| style.bg(accent))
                // The box keeps the keyboard, so typing goes on after a pick.
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(cx.listener(move |this, _, window, cx| this.accept(index, window, cx)))
                .test_support()
                .children(face)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .when(is_command, |this| this.flex().items_center().gap_2())
                        .child(div().truncate().child(offer.label.clone()))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(theme.typography.text_4xs)
                                .text_color(muted)
                                .child(detail),
                        ),
                )
        });
        let list = place()
            .id("chat-offers")
            .role(Role::ListBox)
            .map(|this| match is_mention {
                true => this.w(px(288.)),
                false => this.right(px(10.)),
            })
            .max_h(px(256.))
            .overflow_y_scroll()
            .rounded(theme.sizes.radius_lg)
            .p_1()
            .when(is_mention, |this| {
                this.child(
                    div()
                        .px_2()
                        .py_1()
                        .text_size(theme.typography.text_4xs)
                        .text_color(muted)
                        .child(s::MENTION_AN_AGENT),
                )
            })
            .children(rows);
        Some(list.into_any_element())
    }

    /// When messages go out, who decides, where the team works and what it may do.
    fn settings_row(&self, theme: &Theme, cx: &Context<Self>) -> Div {
        let workspace = self.workspace.read(cx);
        let doc = workspace.doc();
        let can_edit = workspace.can_edit();
        let group = self.group(doc);
        let delay = group.filter(|_| can_edit).map(|group| {
            let seconds = number(group, "replyDelaySeconds").max(0.) as u64;
            let (held, team) = (self.workspace.clone(), text(group, "id").to_owned());
            Pick {
                id: "chat-reply-delay".into(),
                label: format!("{} {}", s::SEND_IS, delay_label(seconds)).into(),
                name: with(s::REPLY_AFTER_IS, "delay", &delay_label(seconds)).into(),
                icon: Some(IconName::Clock),
                heading: Some(s::REPLY_AFTER),
                note: Some(s::REPLY_AFTER_NOTE),
                options: REPLY_DELAYS
                    .iter()
                    .map(|seconds| Entry::new(seconds.to_string(), delay_label(*seconds)))
                    .collect(),
                value: seconds.to_string().into(),
                place: Place::Bar,
                disabled: false,
            }
            .show(move |picked, _, cx| {
                if let Ok(seconds) = picked.parse::<u64>() {
                    held.update(cx, |workspace, cx| {
                        workspace.update_group(&team, json!({ "replyDelaySeconds": seconds }), cx);
                    });
                }
            })
        });
        let mode = group
            .filter(|group| can_edit && flag(group, "ownerIsUser"))
            .and_then(|group| {
                menus::manager_mode(&self.workspace, text(group, "id"), Place::Bar, cx)
            });
        let agent = match &self.conversation {
            Conversation::Agent(id) => document::agent(doc, id),
            Conversation::Team(_) => None,
        };
        // A team can go to a folder that is not a project yet.
        let can_add = can_edit && group.is_some();
        let project = workspace
            .project()
            .filter(|_| can_add || workspace.projects().len() > 1)
            .map(|project| {
                let view = cx.weak_entity();
                let open = project.id.clone();
                Pick {
                    id: "chat-project".into(),
                    label: project.title.clone().into(),
                    name: s::CHANGE_PROJECT.into(),
                    icon: Some(IconName::Folder),
                    heading: None,
                    note: None,
                    options: workspace
                        .projects()
                        .iter()
                        .map(|project| {
                            Entry::new(project.id.clone(), project.title.clone())
                                .detail(project.root.clone())
                        })
                        .chain(can_add.then(|| Entry::new(ADD_PROJECT, s::ADD_PROJECT).apart()))
                        .collect(),
                    value: project.id.clone().into(),
                    place: Place::Bar,
                    // Only a team moves between projects.
                    disabled: !can_edit || agent.is_some(),
                }
                .show(move |picked, window, cx| {
                    if picked == ADD_PROJECT {
                        let _ = view.update(cx, |this, cx| this.add_project(window, cx));
                    } else if picked != open {
                        let _ = view.update(cx, |this, cx| this.ask_move(picked, window, cx));
                    }
                })
            });
        let leader = self.leader(doc);
        let goes = match leader {
            Some(leader) => Some(with(s::PLAIN_MESSAGES, "name", text(leader, "name"))),
            None => self
                .target(cx)
                .map(|member| with(s::ROUTING_TO, "name", text(member, "name"))),
        };
        div()
            .mt(px(2.))
            .flex()
            // A narrow page takes a second row instead of cutting the pickers off.
            .flex_wrap()
            .items_center()
            .gap_2()
            .min_w_0()
            .children(delay)
            .children(mode)
            .children(project)
            .children(self.access.clone().filter(|_| can_edit))
            .children(agent.map(|agent| menus::member_access(&self.workspace, agent, None, cx)))
            .children(agent.zip(self.before.as_ref()).and_then(|(agent, before)| {
                (before.1 != super::runs_with(agent).1).then(|| {
                    div()
                        .flex_none()
                        .text_size(theme.typography.text_4xs)
                        .text_color(theme.colors.muted_foreground)
                        .child(s::APPLIES_NEXT)
                })
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .px_1()
                    .text_size(theme.typography.text_4xs)
                    .text_color(theme.colors.muted_foreground)
                    .children(goes),
            )
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn the_countdown_rounds_up_and_ends_at_zero() {
        assert_eq!(left_until(61_001, 0), "1:02");
        assert_eq!(left_until(5, 10), "0:00");
    }

    #[test]
    fn a_model_of_another_provider_brings_its_provider_along() {
        let provider = |id: &str, label: &str| Provider {
            id: id.into(),
            label: label.into(),
            driver: id.into(),
            models: Vec::new(),
            skills: Vec::new(),
        };
        let providers = [provider("codex", "Codex"), provider("claude", "Claude")];
        let agent = json!({ "providerInstanceId": "codex", "model": "gpt" });
        assert_eq!(
            model_patch(&agent, "codex", "gpt-mini", &providers),
            Some(json!({ "model": "gpt-mini" }))
        );
        assert_eq!(
            model_patch(&agent, "claude", "opus", &providers),
            Some(json!({
                "providerInstanceId": "claude", "providerLabel": "Claude",
                "model": "opus", "harness": "Claude",
            }))
        );
    }
}
