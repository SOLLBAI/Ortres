//! The terminals of a thread as tabs, listed by the server.

use std::collections::HashMap;

use gpui_kit::assets::IconName;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_shared::project_scripts::project_script_runtime_env;
use serde_json::{Map, Value, json};

use super::view::{Launch, TerminalCommand, TerminalView};
use super::{screen, strings};
use crate::data::TERMINAL_OPERATE;
use crate::live::commands::{holds, notify_failure, reason};
use crate::live::{self, Live};
use crate::screens::thread::git::place::Place;
use crate::screens::thread::page::{PanelTab, ThreadContext, ThreadEvent};
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant, IconButton, Spinner};

pub struct TerminalTabs {
    context: Entity<ThreadContext>,
    ids: Vec<String>,
    active: usize,
    views: HashMap<String, (Entity<TerminalView>, Subscription)>,
    following: Option<Task<()>>,
    /// The server has listed its terminals.
    listed: bool,
    error: Option<String>,
    /// The first terminal is opened once; after the last is closed, none comes by itself.
    opened_first: bool,
    _subscriptions: [Subscription; 3],
}

/// What a change of the list asks of the tabs.
fn apply(ids: &mut Vec<String>, active: &mut usize, thread_id: &str, event: &Value, listed: bool) {
    let own = |terminal: &Value| {
        let id = terminal["terminalId"].as_str()?;
        (terminal["threadId"] == thread_id).then(|| id.to_owned())
    };
    match event["type"].as_str().unwrap_or_default() {
        "snapshot" => {
            let terminals = event["terminals"].as_array().into_iter().flatten();
            for id in terminals.filter_map(own) {
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
        "upsert" => {
            if let Some(id) = own(&event["terminal"])
                && !ids.contains(&id)
            {
                ids.push(id);
                // One that something else opens, such as a project action, comes to the front.
                if listed {
                    *active = ids.len() - 1;
                }
            }
        }
        "remove" if event["threadId"] == thread_id => {
            let id = event["terminalId"].as_str().unwrap_or_default();
            remove(ids, active, id);
        }
        _ => {}
    }
}

fn remove(ids: &mut Vec<String>, active: &mut usize, id: &str) {
    if let Some(index) = ids.iter().position(|held| held == id) {
        ids.remove(index);
        if *active > index || *active >= ids.len() {
            *active = active.saturating_sub(1);
        }
    }
}

impl TerminalTabs {
    pub fn new(context: Entity<ThreadContext>, cx: &mut Context<Self>) -> Self {
        let changed = cx.observe(&context, |_, _, cx| cx.notify());
        let live = cx.observe_global::<Live>(|this, cx| {
            this.error = None;
            cx.notify();
        });
        let events = cx.subscribe(&context, |this, _, event, cx| {
            if matches!(event, ThreadEvent::OpenPanel(PanelTab::Terminal)) {
                this.focus_active(cx);
            }
        });
        Self {
            context,
            ids: Vec::new(),
            active: 0,
            views: HashMap::new(),
            following: None,
            listed: false,
            error: None,
            opened_first: false,
            _subscriptions: [changed, live, events],
        }
    }

    /// A list and a screen of recorded data, for pictures and tests.
    pub fn show_recorded(&mut self, ids: &[&str], output: &str, cx: &mut Context<Self>) {
        self.ids = ids.iter().map(|id| (*id).to_owned()).collect();
        self.listed = true;
        self.opened_first = true;
        self.following = Some(Task::ready(()));
        if let Some(id) = self.ids.first().cloned() {
            let launch = Launch {
                thread_id: String::new(),
                terminal_id: id.clone(),
                cwd: String::new(),
                worktree_path: None,
                env: Value::Null,
            };
            let view = self.build(launch, cx);
            view.update(cx, |view, cx| view.show_recorded(output, cx));
        }
        cx.notify();
    }

    fn follow(&mut self, cx: &mut Context<Self>) {
        let connected = Live::get(cx).is_some_and(|live| live.data().is_some());
        let thread = self.context.read(cx).thread_id().map(str::to_owned);
        let Some(thread) = thread.filter(|_| connected && self.following.is_none()) else {
            return;
        };
        if self.error.is_some() || !holds(cx, TERMINAL_OPERATE) {
            return;
        }
        self.following = Some(live::follow(
            cx,
            "subscribeTerminalMetadata",
            json!({}),
            move |this: &mut Self, event, cx| {
                apply(
                    &mut this.ids,
                    &mut this.active,
                    &thread,
                    &event,
                    this.listed,
                );
                this.views.retain(|id, _| this.ids.contains(id));
                if event["type"] == "snapshot" {
                    this.listed = true;
                    if this.ids.is_empty() && !this.opened_first {
                        this.open(cx);
                    }
                    this.opened_first = true;
                }
                cx.notify();
            },
            |this, error, cx| {
                this.following = None;
                this.error = Some(error.as_ref().map(reason).unwrap_or_default());
                cx.notify();
            },
        ));
    }

    fn place(&self, cx: &App) -> Option<(String, String, Option<String>, Value)> {
        let context = self.context.read(cx);
        let thread_id = context.thread_id()?.to_owned();
        let place = Place::read(context, cx);
        let (cwd, root) = (place.cwd()?.to_owned(), place.project_root()?.to_owned());
        let worktree = place.worktree_path.clone();
        let env: Map<String, Value> = project_script_runtime_env(&root, worktree.as_deref(), None)
            .into_iter()
            .map(|(name, value)| (name, Value::String(value)))
            .collect();
        Some((thread_id, cwd, worktree, Value::Object(env)))
    }

    fn build(&mut self, launch: Launch, cx: &mut Context<Self>) -> Entity<TerminalView> {
        let id = launch.terminal_id.clone();
        let view = cx.new(|cx| TerminalView::new(launch, cx));
        let commands = cx.subscribe(&view, |this, _, command: &TerminalCommand, cx| {
            this.run(command.0, cx);
        });
        self.views.insert(id, (view.clone(), commands));
        view
    }

    fn active_view(&mut self, cx: &mut Context<Self>) -> Option<Entity<TerminalView>> {
        let id = self.ids.get(self.active)?.clone();
        if let Some((view, _)) = self.views.get(&id) {
            return Some(view.clone());
        }
        let (thread_id, cwd, worktree_path, env) = self.place(cx)?;
        let launch = Launch {
            thread_id,
            terminal_id: id,
            cwd,
            worktree_path,
            env,
        };
        Some(self.build(launch, cx))
    }

    fn focus_active(&mut self, cx: &mut Context<Self>) {
        let view = self
            .ids
            .get(self.active)
            .and_then(|id| self.views.get(id))
            .map(|(view, _)| view.clone());
        if let Some(view) = view {
            view.update(cx, |view, cx| view.take_focus(cx));
        }
    }

    /// A new terminal; the server starts its shell when the view attaches.
    fn open(&mut self, cx: &mut Context<Self>) {
        if !holds(cx, TERMINAL_OPERATE) || self.place(cx).is_none() {
            return;
        }
        let id = screen::next_id(self.ids.iter().map(String::as_str));
        self.ids.push(id);
        self.active = self.ids.len() - 1;
        cx.notify();
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        self.active = index;
        self.focus_active(cx);
        cx.notify();
    }

    fn close(&mut self, id: &str, window: Option<AnyWindowHandle>, cx: &mut Context<Self>) {
        let Some(thread_id) = self.context.read(cx).thread_id() else {
            return;
        };
        let request = json!({
            "threadId": thread_id,
            "terminalId": id,
            "deleteHistory": true,
        });
        live::call(
            cx,
            "terminal.close",
            request,
            move |_: &mut Self, answer, cx| {
                if let (Err(error), Some(window)) = (answer, window) {
                    let title = strings::CLOSE_FAILED.to_owned();
                    notify_failure(window, title, &error, cx);
                }
            },
        );
        remove(&mut self.ids, &mut self.active, id);
        self.views.remove(id);
        self.focus_active(cx);
        cx.notify();
    }

    fn run(&mut self, command: &str, cx: &mut Context<Self>) {
        match command {
            "terminal.new" => self.open(cx),
            "terminal.close" => {
                if let Some(id) = self.ids.get(self.active).cloned() {
                    self.close(&id, None, cx);
                }
            }
            _ => {}
        }
    }

    fn render_tabs(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tabs = self.ids.iter().enumerate().map(|(index, id)| {
            let label = screen::label(id);
            let close = strings::CLOSE_TERMINAL.replace("{terminal}", &label);
            let id = id.clone();
            let shown = index == self.active;
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .pr_1()
                .border_r_1()
                .border_color(theme.colors.border)
                .child(
                    Button::new(format!("terminal-tab-{id}"))
                        .icon(IconName::SquareTerminal)
                        .label(label)
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Xs)
                        .on_click(cx.listener(move |this, _, _, cx| this.select(index, cx))),
                )
                .child(
                    IconButton::new(format!("terminal-close-{id}"), IconName::X)
                        .label(close.clone())
                        .tooltip(close)
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::IconXs)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.close(&id, Some(window.window_handle()), cx);
                        })),
                )
                .when(!shown, |tab| tab.text_color(theme.colors.muted_foreground))
        });
        div()
            .flex()
            .flex_none()
            .items_stretch()
            .h_7()
            .border_b_1()
            .border_color(theme.colors.border)
            .child(
                div()
                    .id("terminal-tabs")
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .overflow_x_scroll()
                    .children(tabs),
            )
            .child(
                div().flex().flex_none().items_center().px_1().child(
                    IconButton::new("terminal-new", IconName::Plus)
                        .label(strings::NEW_TERMINAL)
                        .tooltip(strings::NEW_TERMINAL)
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::IconXs)
                        .on_click(cx.listener(|this, _, _, cx| this.open(cx))),
                ),
            )
    }
}

impl Render for TerminalTabs {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        self.follow(cx);
        let note = |text: String| {
            div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_3()
                .px_4()
                .text_sm()
                .text_color(theme.colors.muted_foreground)
                .child(text)
        };
        if !self.listed && !holds(cx, TERMINAL_OPERATE) {
            return note(strings::NO_PERMISSION.to_owned()).into_any_element();
        }
        if !self.listed {
            if let Some(error) = &self.error {
                return note(error.clone()).into_any_element();
            }
            if Live::get(cx).is_none_or(|live| live.data().is_none()) {
                return note(strings::DISCONNECTED.to_owned()).into_any_element();
            }
            return note(String::new())
                .child(Spinner::new("terminal-loading").label(strings::LOADING))
                .into_any_element();
        }
        if self.ids.is_empty() {
            return note(strings::NO_SESSIONS.to_owned())
                .child(
                    Button::new("terminal-first")
                        .label(strings::NEW_TERMINAL)
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Xs)
                        .on_click(cx.listener(|this, _, _, cx| this.open(cx))),
                )
                .into_any_element();
        }
        let view = self.active_view(cx);
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.colors.terminal_background)
            .child(self.render_tabs(&theme, cx))
            .child(div().flex_1().min_h_0().w_full().children(view))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn follows_the_servers_list_of_this_thread() {
        let terminal = |thread: &str, id: &str| json!({ "threadId": thread, "terminalId": id });
        let (mut ids, mut active) = (Vec::new(), 0);
        let snapshot = json!({
            "type": "snapshot",
            "terminals": [terminal("thread-1", "term-1"), terminal("thread-2", "term-1")],
        });
        apply(&mut ids, &mut active, "thread-1", &snapshot, false);
        assert_eq!(ids, ["term-1"]);
        let upsert = json!({ "type": "upsert", "terminal": terminal("thread-1", "term-2") });
        apply(&mut ids, &mut active, "thread-1", &upsert, true);
        assert_eq!((ids.len(), active), (2, 1));
        let gone = json!({ "type": "remove", "threadId": "thread-1", "terminalId": "term-1" });
        apply(&mut ids, &mut active, "thread-1", &gone, true);
        assert_eq!((ids, active), (vec!["term-2".to_owned()], 0));
    }
}
