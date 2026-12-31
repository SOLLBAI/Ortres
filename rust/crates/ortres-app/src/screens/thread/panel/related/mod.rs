//! The threads a thread came from or started, its side chats, and the automations that send to
//! it (`ThreadRelationshipsControl.tsx`, `ThreadAutomationsPanel.tsx`).

mod automations;
pub mod child_work;
mod rules;
mod strings;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::button::{Button as KitButton, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Disableable as _, Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_client::store::Row;
use serde_json::{Value, json};

use self::automations::{Automations, LIST_HEIGHT};
use self::rules::Related;
use super::details::items::{self, Item};
use super::details::row;
use crate::live::commands::{detach_sessions, dispatch, notify_failure, now_ms};
use crate::live::{self, Live};
use crate::screens::thread::page::{PanelTab, ThreadContext, ThreadEvent};
use crate::theme::Theme;
use crate::ui::{ButtonSize, ButtonVariant, IconButton};

pub const SCREEN_ID: &str = "U11";
pub const IMPLEMENTED: bool = true;

/// `THREAD_LINEAGE_INITIAL_COUNT`
const FIRST: usize = 6;
/// `THREAD_LINEAGE_PAGE_COUNT`
const PAGE: usize = 12;

/// The related threads are a part of the thread page, so their address shows that page.
pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    crate::screens::thread::page::render(shell, window, cx)
}

/// This part of the thread page (`thread/page.rs`), as a tab of its own.
pub fn part(context: &Entity<ThreadContext>, window: &mut Window, cx: &mut App) -> Option<AnyView> {
    Some(section(context, window, cx))
}

/// The same lists as sections of the thread details.
pub fn section(context: &Entity<ThreadContext>, _: &mut Window, cx: &mut App) -> AnyView {
    let context = context.clone();
    cx.new(|cx| RelatedView::new(context, cx)).into()
}

/// The sections with recorded threads, for pictures.
pub fn recorded(_: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|cx| {
        let route = crate::shell::route::Route::parse("/new");
        let context = cx.new(|cx| ThreadContext::new(&route, cx));
        let mut view = RelatedView::new(context, cx);
        let recorded = fixture();
        let projection = recorded_projection(&recorded);
        view.threads = recorded_threads(&recorded);
        view.rows = rules::related(&view.threads, Some(&projection), "thread-1");
        view.merge_target = rules::merge_target(&projection.thread).map(str::to_owned);
        view.merge_run = rules::merge_run(&projection).map(|run| run.id().to_owned());
        view.can_detach = true;
        view.is_recorded = true;
        let tasks = recorded["tasks"].as_array().cloned().unwrap_or_default();
        view.automations.update(cx, |it, _| it.record(tasks));
        view
    })
    .into()
}

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixture.json")).unwrap_or_default()
}

fn recorded_rows(list: &Value) -> Vec<Row> {
    let rows = list.as_array().into_iter().flatten();
    rows.cloned().map(Row::from).collect()
}

fn recorded_threads(recorded: &Value) -> Vec<Row> {
    recorded_rows(&recorded["threads"])
}

fn recorded_projection(recorded: &Value) -> ortres_client::store::ThreadProjection {
    let own = &recorded["projection"];
    let rows = |name: &str| std::sync::Arc::new(recorded_rows(&own[name]));
    ortres_client::store::ThreadProjection {
        thread: Row::from(own["thread"].clone()),
        runs: rows("runs"),
        attempts: rows("attempts"),
        nodes: rows("nodes"),
        subagents: rows("subagents"),
        provider_sessions: rows("providerSessions"),
        provider_threads: rows("providerThreads"),
        provider_turns: rows("providerTurns"),
        runtime_requests: rows("runtimeRequests"),
        messages: rows("messages"),
        plans: rows("plans"),
        turn_items: rows("turnItems"),
        checkpoint_scopes: rows("checkpointScopes"),
        checkpoints: rows("checkpoints"),
        context_handoffs: rows("contextHandoffs"),
        context_transfers: rows("contextTransfers"),
        visible_turn_items: std::sync::Arc::default(),
        updated_at: "".into(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Group {
    Related,
    Active,
    Previous,
    SideChats,
}

fn group_of(row: &Related) -> Group {
    if row.side_chat {
        Group::SideChats
    } else if row.kind != rules::Kind::Subagent || row.is_parent {
        Group::Related
    } else if rules::is_finished(row.status.as_deref()) {
        Group::Previous
    } else {
        Group::Active
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Busy {
    Merge,
    Detach,
}

struct RelatedView {
    context: Entity<ThreadContext>,
    automations: Entity<Automations>,
    /// The listed threads that [`Self::rows`] name.
    threads: Vec<Row>,
    rows: Vec<Related>,
    /// Tasks given to a linked environment, which have no thread here.
    remote: Vec<Row>,
    delegated_from: Option<Value>,
    delegated_label: Option<String>,
    /// Tasks that run inside the agent, without a thread.
    running_inside: usize,
    merge_target: Option<String>,
    merge_run: Option<String>,
    can_detach: bool,
    /// Titles of threads that the list leaves out; `None` for one that is gone.
    titles: HashMap<String, Option<String>>,
    asked: HashSet<String>,
    shown: HashMap<Group, usize>,
    previous_open: bool,
    busy: Option<Busy>,
    stopping: Option<String>,
    is_recorded: bool,
    clock: Option<Task<()>>,
    _context: Subscription,
}

impl RelatedView {
    fn new(context: Entity<ThreadContext>, cx: &mut Context<Self>) -> Self {
        let changed = cx.observe(&context, |this, _, cx| this.follow(cx));
        let mut this = Self {
            automations: cx.new(|cx| Automations::new(context.clone(), cx)),
            context,
            threads: Vec::new(),
            rows: Vec::new(),
            remote: Vec::new(),
            delegated_from: None,
            delegated_label: None,
            running_inside: 0,
            merge_target: None,
            merge_run: None,
            can_detach: false,
            titles: HashMap::new(),
            asked: HashSet::new(),
            shown: HashMap::new(),
            previous_open: false,
            busy: None,
            stopping: None,
            is_recorded: false,
            clock: None,
            _context: changed,
        };
        this.follow(cx);
        this
    }

    fn follow(&mut self, cx: &mut Context<Self>) {
        let context = self.context.read(cx);
        let Some(thread_id) = context.thread_id().map(str::to_owned) else {
            return;
        };
        let state = context.timeline().map(|open| open.state());
        let own = state.as_ref().and_then(|state| state.projection.as_ref());
        let shell = Live::get(cx).and_then(Live::shell);
        let snapshot = shell.as_ref().and_then(|shell| shell.snapshot.as_ref());
        let threads = snapshot.map_or(&[][..], |snapshot| snapshot.threads.as_slice());
        let rows = rules::related(threads, own, &thread_id);
        let listed = |id: &str| rows.iter().any(|row| row.thread_id == id);
        self.threads = threads
            .iter()
            .filter(|thread| listed(thread.id()))
            .cloned()
            .collect();
        self.rows = rows;
        if let Some(own) = own {
            let agents = own.subagents.iter();
            let remote = |agent: &&Row| agent.get("remoteChild").is_some_and(Value::is_object);
            self.remote = agents.clone().filter(remote).cloned().collect();
            self.running_inside = agents
                .filter(|it| {
                    it.str("childThreadId").is_none() && it.str("status") == Some("running")
                })
                .count();
            self.merge_target = rules::merge_target(&own.thread).map(str::to_owned);
            self.merge_run = rules::merge_run(own).map(|run| run.id().to_owned());
            self.can_detach = rules::can_detach(own);
            let delegated = own.thread.get("delegatedFrom").filter(|it| it.is_object());
            self.delegated_from = delegated.cloned();
            let origin = own.thread.get("linkOrigin");
            let label = origin.and_then(|origin| origin["label"].as_str());
            self.delegated_label = label.map(str::to_owned);
        }
        self.find_titles(cx);
        self.keep_time(cx);
        cx.notify();
    }

    /// Asks for the names of threads that the list leaves out, such as archived ones.
    fn find_titles(&mut self, cx: &mut Context<Self>) {
        let unknown = |row: &&Related| row.title.is_none() && !self.asked.contains(&row.thread_id);
        let ids: Vec<String> = self
            .rows
            .iter()
            .filter(unknown)
            .map(|row| row.thread_id.clone())
            .collect();
        if ids.is_empty() {
            return;
        }
        self.asked.extend(ids.iter().cloned());
        let request = json!({ "threadIds": ids });
        live::call(
            cx,
            "orchestration.getThreadTitles",
            request,
            move |this: &mut Self, answer, cx| {
                let Ok(titles) = answer else {
                    return;
                };
                for id in ids {
                    let title = titles[&id].as_str().map(str::to_owned);
                    this.titles.insert(id, title);
                }
                cx.notify();
            },
        );
    }

    /// Counts the seconds of running agents, only while there are any.
    fn keep_time(&mut self, cx: &mut Context<Self>) {
        let runs = |row: &Related| row.agent.is_some() && rules::is_active(row.status.as_deref());
        if !self.rows.iter().any(runs) {
            self.clock = None;
        } else if self.clock.is_none() {
            self.clock = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        return;
                    }
                }
            }));
        }
    }

    fn open(&self, thread_id: &str, cx: &mut Context<Self>) {
        if let Some(environment) = self.context.read(cx).environment_id() {
            crate::shell::navigate(format!("/{environment}/{thread_id}"), cx);
        }
    }

    /// A side chat opens beside the thread unless the user wants side threads in the main view.
    fn pick(&self, thread_id: &str, side_chat: bool, cx: &mut Context<Self>) {
        let in_main = Live::get(cx).is_some_and(|live| {
            let target = live.preferences().values().get("sideThreadOpenTarget");
            target.and_then(Value::as_str) == Some("main")
        });
        if !side_chat || in_main {
            self.open(thread_id, cx);
            return;
        }
        let tab = PanelTab::SideChat {
            thread: thread_id.to_owned(),
        };
        self.context
            .update(cx, |_, cx| cx.emit(ThreadEvent::OpenPanel(tab)));
    }

    fn merge(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let source = self.context.read(cx).thread_id().map(str::to_owned);
        let (Some(source), Some(target), Some(run), None) = (
            source,
            self.merge_target.clone(),
            self.merge_run.clone(),
            self.busy,
        ) else {
            return;
        };
        self.busy = Some(Busy::Merge);
        cx.notify();
        let command = json!({
            "type": "thread.merge_back",
            "createdBy": "user",
            "creationSource": "web",
            "sourceThreadId": source,
            "targetThreadId": target,
            "sourcePoint": { "type": "run", "runId": run },
        });
        let handle = window.window_handle();
        dispatch(cx, command, move |this: &mut Self, answer, cx| {
            this.busy = None;
            match answer {
                Ok(_) => this.open(&target, cx),
                Err(error) => notify_failure(handle, strings::MERGE_FAILED, &error, cx),
            }
            cx.notify();
        });
    }

    fn detach(&mut self, cx: &mut Context<Self>) {
        let thread_id = self.context.read(cx).thread_id().map(str::to_owned);
        let Some(thread_id) = thread_id.filter(|_| self.busy.is_none()) else {
            return;
        };
        self.busy = Some(Busy::Detach);
        cx.notify();
        detach_sessions(cx, thread_id, |this, cx| {
            this.busy = None;
            cx.notify();
        });
    }

    /// `interruptThreadTurn` for one task: the parent ends it, and its own thread stops too.
    fn stop(&mut self, agent: &Row, window: &mut Window, cx: &mut Context<Self>) {
        if self.stopping.is_some() {
            return;
        }
        self.stopping = Some(agent.id().to_owned());
        cx.notify();
        let handle = window.window_handle();
        let stop_task = json!({
            "type": "subagent.stop",
            "threadId": agent.str("threadId"),
            "runId": agent.str("runId"),
            "subagentId": agent.id(),
        });
        let child = agent.str("childThreadId").map(str::to_owned);
        let child = child.filter(|_| agent.str("origin") == Some("app_owned"));
        let finish = move |this: &mut Self, answer: Result<_, _>, cx: &mut Context<Self>| {
            this.stopping = None;
            if let Err(error) = answer {
                notify_failure(handle, strings::STOP_FAILED, &error, cx);
            }
            cx.notify();
        };
        let Some(child) = child else {
            dispatch(cx, stop_task, finish);
            return;
        };
        if agent.str("runId").is_some() {
            dispatch(cx, stop_task, |_, _, _| {});
        }
        let stop_child = json!({ "type": "thread.stop", "threadId": child });
        dispatch(cx, stop_child, finish);
    }

    fn title_of(&self, row: &Related) -> String {
        let known = self.titles.get(&row.thread_id).cloned().flatten();
        let title = row.title.clone().or(known);
        let title = title.unwrap_or_else(|| row.thread_id.clone());
        if row.kind == rules::Kind::Subagent {
            rules::agent_title(&title)
        } else {
            title
        }
    }

    fn icon(&self, name: IconName, status: Option<&str>, theme: &Theme) -> Div {
        let colors = &theme.colors;
        let dot = match status {
            Some("running" | "in_progress" | "pending" | "waiting") => colors.info,
            Some("failed" | "error") => colors.destructive,
            Some("completed") => colors.success,
            _ => colors.muted_foreground.opacity(0.45),
        };
        div()
            .relative()
            .flex_shrink_0()
            .child(row::icon(name, theme))
            .child(
                div()
                    .absolute()
                    .right(px(-4.))
                    .bottom(px(-4.))
                    .size_2()
                    .rounded_full()
                    .border_2()
                    .border_color(colors.card)
                    .bg(dot),
            )
    }

    fn line(
        &self,
        icon: impl IntoElement,
        title: String,
        end: Option<AnyElement>,
        theme: &Theme,
    ) -> Div {
        h_flex()
            .w_full()
            .min_w_0()
            .gap_2p5()
            .child(icon)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.colors.foreground.opacity(0.85))
                    .child(title),
            )
            .children(end)
    }

    fn render_row(
        &self,
        related: &Related,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = related.thread_id.clone();
        let title = self.title_of(related);
        let child = self.threads.iter().find(|thread| thread.id() == id);
        let agent = related.agent.as_ref();
        let time = agent.map(|agent| rules::timing(agent, child));
        let status = time
            .as_ref()
            .and_then(|(status, _, _)| status.clone())
            .or_else(|| related.status.clone());
        let status = status.as_deref();
        let failed = rules::is_failed(status);
        let elapsed = time
            .filter(|_| !failed)
            .and_then(|(status, started, completed)| {
                rules::elapsed(status.as_deref(), started, completed, now_ms())
            });
        let label = rules::status_label(status);
        let glyph = if related.is_parent {
            IconName::CornerLeftUp
        } else if related.kind == rules::Kind::Subagent {
            IconName::Bot
        } else if related.side_chat {
            IconName::MessagesSquare
        } else {
            IconName::GitFork
        };
        let is_target = self.merge_target.as_ref() == Some(&id);
        let stops = agent.filter(|agent| rules::can_stop(agent)).cloned();
        let group = SharedString::from(format!("related-{id}"));
        let end = div()
            .flex_shrink_0()
            .text_size(theme.typography.text_2xs)
            .font_weight(FontWeight::NORMAL)
            .text_color(if failed {
                theme.colors.destructive
            } else {
                theme.colors.muted_foreground
            })
            .when(stops.is_some(), |end| {
                end.group_hover(group.clone(), |end| end.opacity(0.))
            })
            .child(elapsed.unwrap_or_else(|| label.to_owned()));
        let end = (!is_target).then(|| end.into_any_element());
        let content = self.line(self.icon(glyph, status, theme), title.clone(), end, theme);
        let target = id.clone();
        let side = related.side_chat;
        let link = row::button(group.clone(), format!("{title} {label}"), content)
            .tooltip(format!("{title}\n{}", rules::hint(related)))
            .on_click(cx.listener(move |this, _, _, cx| this.pick(&target, side, cx)));
        let row = h_flex().relative().w_full().group(group.clone());
        if is_target {
            return row
                .child(div().flex_1().min_w_0().child(link))
                .child(self.render_merge(&title, cx))
                .child(
                    div()
                        .flex_shrink_0()
                        .pl_1()
                        .pr_2p5()
                        .text_size(theme.typography.text_2xs)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.colors.muted_foreground)
                        .child(label),
                )
                .into_any_element();
        }
        row.child(link)
            .children(stops.map(|agent| {
                let button = IconButton::new(format!("stop-{id}"), IconName::Square)
                    .label(strings::STOP_NAMED.replace("{title}", &title))
                    .tooltip(strings::STOP_SUBAGENT)
                    .variant(ButtonVariant::GhostDestructive)
                    .size(ButtonSize::IconXs)
                    .disabled(self.stopping.is_some())
                    .loading(self.stopping.as_deref() == Some(agent.id()))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.stop(&agent, window, cx);
                    }));
                row::actions(group, false, button, window, cx).into_any_element()
            }))
            .into_any_element()
    }

    fn render_merge(&self, title: &str, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let known = self
            .rows
            .iter()
            .any(|row| Some(&row.thread_id) == self.merge_target.as_ref() && row.title.is_some());
        let (label, hint) = if known {
            (
                strings::MERGE_BACK.replace("{title}", title),
                strings::MERGE_INTO.replace("{title}", title),
            )
        } else {
            (
                strings::MERGE_BACK_SOURCE.to_owned(),
                strings::MERGE_INTO_SOURCE.to_owned(),
            )
        };
        let hint = if self.merge_run.is_some() {
            hint
        } else {
            strings::MERGE_NEEDS_RUN.to_owned()
        };
        IconButton::new("merge-back", IconName::GitMerge)
            .label(label)
            .tooltip(hint)
            .variant(ButtonVariant::GhostMuted)
            .size(ButtonSize::IconSm)
            .disabled(self.merge_run.is_none() || self.busy.is_some())
            .loading(self.busy == Some(Busy::Merge))
            .on_click(cx.listener(|this, _, window, cx| this.merge(window, cx)))
    }

    /// `RemoteSubagentRow`; this app shows one environment at a time, so it does not open.
    fn render_remote(&self, agent: &Row, theme: &Theme) -> AnyElement {
        let status = agent.str("status");
        let failed = rules::is_failed(status);
        let (_, started, completed) = rules::timing(agent, None);
        let elapsed = rules::elapsed(status, started, completed, now_ms());
        let elapsed = elapsed.filter(|_| !failed);
        let place = agent.get("remoteChild").and_then(|it| it["label"].as_str());
        let end = format!(
            "{} · {}",
            strings::ON_ENVIRONMENT.replace("{label}", place.unwrap_or_default()),
            elapsed.unwrap_or_else(|| rules::status_label(status).to_owned())
        );
        let end = div()
            .max_w(relative(0.5))
            .truncate()
            .text_size(theme.typography.text_2xs)
            .text_color(if failed {
                theme.colors.destructive
            } else {
                theme.colors.muted_foreground
            })
            .child(end);
        let title = rules::agent_title(agent.str("title").unwrap_or(strings::SUBAGENT));
        let icon = self.icon(IconName::Bot, status, theme);
        let content = self.line(icon, title, Some(end.into_any_element()), theme);
        row::plain(SharedString::from(agent.id().to_owned()), content).into_any_element()
    }

    fn render_delegated(&self, from: &Value, theme: &Theme) -> impl IntoElement + use<> {
        let title = from["title"].as_str().unwrap_or_default().to_owned();
        let label = self.delegated_label.as_ref();
        let hint = label.map_or(strings::DELEGATED.to_owned(), |label| {
            strings::DELEGATED_FROM.replace("{label}", label)
        });
        let end = label.map(|label| {
            div()
                .max_w(relative(0.5))
                .truncate()
                .text_size(theme.typography.text_2xs)
                .text_color(theme.colors.muted_foreground)
                .child(strings::ON_ENVIRONMENT.replace("{label}", label))
                .into_any_element()
        });
        let icon = self.icon(IconName::CornerLeftUp, None, theme);
        let content = self.line(icon, title, end, theme);
        row::plain("delegated-from", content)
            .tooltip(move |window, cx| crate::ui::Tooltip::new(hint.clone()).build(window, cx))
    }

    fn render_group(
        &self,
        group: Group,
        rows: &[Related],
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let rows: Vec<&Related> = rows.iter().filter(|row| group_of(row) == group).collect();
        let is_remote = |agent: &&Row| match group {
            Group::Active => !rules::is_finished(agent.str("status")),
            Group::Previous => rules::is_finished(agent.str("status")),
            _ => false,
        };
        let remote: Vec<&Row> = self.remote.iter().filter(is_remote).collect();
        let total = rows.len() + remote.len();
        if total == 0 {
            return None;
        }
        let is_open = group != Group::Previous || self.previous_open;
        let failed = rows
            .iter()
            .map(|row| row.status.as_deref())
            .chain(remote.iter().map(|agent| agent.str("status")))
            .filter(|status| rules::is_failed(*status))
            .count();
        let heading =
            (group == Group::Previous).then(|| {
                let icon = row::icon(IconName::Bot, theme);
                let content =
                    row::content(icon, strings::PREVIOUS, theme)
                        .when(failed > 0, |line| {
                            line.child(div().text_xs().text_color(theme.colors.destructive).child(
                                strings::FAILED_COUNT.replace("{count}", &failed.to_string()),
                            ))
                        })
                        .when(!is_open, |line| {
                            line.child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::NORMAL)
                                    .text_color(theme.colors.muted_foreground)
                                    .child(total.to_string()),
                            )
                        })
                        .child(
                            Icon::new(if is_open {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .size(px(14.))
                            .text_color(theme.colors.muted_foreground),
                        );
                row::button("previous-agents", strings::PREVIOUS, content).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.previous_open = !this.previous_open;
                        cx.notify();
                    },
                ))
            });
        let shown = self.shown.get(&group).copied().unwrap_or(FIRST);
        let mut lines = Vec::new();
        if is_open {
            for related in rows.iter().take(shown) {
                lines.push(self.render_row(related, theme, window, cx));
            }
            let left = shown.saturating_sub(rows.len());
            lines.extend(
                remote
                    .iter()
                    .take(left)
                    .map(|it| self.render_remote(it, theme)),
            );
        }
        let hidden = if is_open {
            total.saturating_sub(shown)
        } else {
            0
        };
        Some(
            v_flex()
                .w_full()
                .children(heading)
                .child(
                    v_flex()
                        .id(SharedString::from(format!("related-{group:?}")))
                        .role(Role::List)
                        .aria_label(strings::RELATED_THREADS)
                        .w_full()
                        .max_h(px(LIST_HEIGHT))
                        .overflow_y_scroll()
                        .children(lines),
                )
                .when(hidden > 0, |list| {
                    let more = hidden.min(PAGE).to_string();
                    let label = strings::SHOW_MORE.replace("{count}", &more);
                    let icon = row::icon(IconName::Plus, theme);
                    let content = row::content(icon, label.clone(), theme)
                        .text_color(theme.colors.muted_foreground.opacity(0.7));
                    let id = SharedString::from(format!("related-more-{group:?}"));
                    list.child(row::button(id, label, content).on_click(cx.listener(
                        move |this, _, _, cx| {
                            *this.shown.entry(group).or_insert(FIRST) += PAGE;
                            cx.notify();
                        },
                    )))
                })
                .into_any_element(),
        )
    }
}

impl Render for RelatedView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let preferences = items::preferences(cx);
        let shows = |item| self.is_recorded || items::is_shown(item, &preferences);
        // A lookup that found no title proves that the thread is gone.
        let rows: Vec<Related> = self
            .rows
            .iter()
            .filter(|row| {
                row.kind == rules::Kind::Subagent
                    || row.title.is_some()
                    || !matches!(self.titles.get(&row.thread_id), Some(None))
            })
            .cloned()
            .collect();
        let running = |group: Group| {
            let is_running =
                |row: &&Related| group_of(row) == group && row.status.as_deref() == Some("running");
            rows.iter().filter(is_running).count()
        };
        let counted = |count: usize, running: &str, plain: &str| {
            if count > 0 {
                running.replace("{count}", &count.to_string())
            } else {
                plain.to_owned()
            }
        };
        let lineage_running = running(Group::Active) + self.running_inside;
        let chats_running = running(Group::SideChats);
        let has = |group| rows.iter().any(|row| group_of(row) == group);
        let has_chats = has(Group::SideChats);
        let shows_lineage = shows(Item::Lineage)
            && (rows.iter().any(|row| !row.side_chat)
                || lineage_running > 0
                || !self.remote.is_empty()
                || self.delegated_from.is_some()
                || (self.can_detach && has_chats));
        // "Previous agents" alone names itself.
        let has_heading = lineage_running > 0
            || self.can_detach
            || has(Group::Related)
            || has(Group::Active)
            || self
                .remote
                .iter()
                .any(|it| !rules::is_finished(it.str("status")))
            || self.delegated_from.is_some();
        let lineage = shows_lineage.then(|| {
            let title = counted(lineage_running, strings::LINEAGE_RUNNING, strings::LINEAGE);
            let view = cx.weak_entity();
            let more = self.can_detach.then(|| {
                KitButton::new("lineage-more")
                    .icon(IconName::Ellipsis)
                    .ghost()
                    .xsmall()
                    .accessibility_label(strings::MORE_ACTIONS)
                    .disabled(self.busy.is_some())
                    .dropdown_menu(move |menu, _, _| {
                        let view = view.clone();
                        menu.item(
                            PopupMenuItem::new(strings::DISCONNECT)
                                .icon(Icon::new(IconName::Unplug))
                                .on_click(move |_, _, cx| {
                                    let _ = view.update(cx, |this, cx| this.detach(cx));
                                }),
                        )
                    })
                    .into_any_element()
            });
            let delegated = self.delegated_from.clone();
            let groups = [Group::Related, Group::Active, Group::Previous];
            let groups: Vec<_> = groups
                .into_iter()
                .filter_map(|group| self.render_group(group, &rows, &theme, window, cx))
                .collect();
            row::section(
                "details-lineage",
                strings::LINEAGE,
                has_heading.then(|| (title.into(), more)),
                true,
                &theme,
            )
            .children(delegated.map(|from| self.render_delegated(&from, &theme)))
            .children(groups)
        });
        let chats = (has_chats && shows(Item::SideChats)).then(|| {
            let title = counted(
                chats_running,
                strings::SIDE_CHATS_RUNNING,
                strings::SIDE_CHATS,
            );
            row::section(
                "details-side-chats",
                strings::SIDE_CHATS,
                Some((title.into(), None)),
                true,
                &theme,
            )
            .children(self.render_group(Group::SideChats, &rows, &theme, window, cx))
        });
        v_flex()
            .w_full()
            .child(self.automations.clone())
            .children(lineage)
            .children(chats)
    }
}
