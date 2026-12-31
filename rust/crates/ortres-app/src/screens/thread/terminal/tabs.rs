//! The terminals of a thread as tabs, listed by the server.

use std::collections::{HashMap, HashSet};

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_client::connection::ConnectionStatus;
use ortres_shared::project_scripts::project_script_runtime_env;
use serde_json::{Map, Value, json};

use super::groups::{Groups, MAX_PER_GROUP};
use super::view::{Launch, Quoted, TerminalCommand, TerminalView};
use super::{screen, strings};
use crate::data::TERMINAL_OPERATE;
use crate::live::commands::{holds, new_id, notify_failure, reason};
use crate::live::{self, Live};
use crate::screens::thread::git::place::Place;
use crate::screens::thread::page::{Layout, PanelTab, ThreadContext, ThreadEvent};
use crate::screens::thread::panel::details::items::preferences;
use crate::screens::thread::scripts::{self, ScriptsRow};
use crate::shell::shortcuts;
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant, IconButton, Spinner};

pub struct TerminalTabs {
    context: Entity<ThreadContext>,
    /// The thread or draft whose terminals these are.
    of: Option<String>,
    groups: Groups,
    /// Whether the drawer holds the terminals, rather than the panel: never both.
    pub(super) drawer_open: bool,
    pub(super) maximized: bool,
    views: HashMap<String, (Entity<TerminalView>, [Subscription; 2])>,
    /// The terminals in which a program runs.
    busy: HashSet<String>,
    /// Those given to a project action that is still starting.
    claimed: HashSet<String>,
    /// Hears the shortcuts of the project's actions for as long as the page is there.
    _scripts: Entity<ScriptsRow>,
    following: Option<Task<()>>,
    /// The server has listed its terminals.
    listed: bool,
    error: Option<String>,
    connected: bool,
    /// A terminal whose shortcut asked to close it, until there is a window to ask in.
    closing: Option<String>,
    /// Whoever shows the terminals gets one if there is none, once per showing.
    wants_first: bool,
    _subscriptions: [Subscription; 3],
}

fn is_connected(cx: &App) -> bool {
    Live::get(cx).and_then(Live::connection) == Some(ConnectionStatus::Connected)
}

impl TerminalTabs {
    pub fn new(context: Entity<ThreadContext>, cx: &mut Context<Self>) -> Self {
        let changed = cx.observe(&context, |this, _, cx| {
            this.follow_id(cx);
            this.follow(cx);
            cx.notify();
        });
        let of = context.read(cx).work_id().map(str::to_owned);
        // A drawer that was open for the draft stays open for the thread made of it.
        let drawer_open = of
            .as_deref()
            .is_some_and(|thread| Layout::drawer_open(thread, cx));
        let live = cx.observe_global::<Live>(|this, cx| {
            // What the server refused is asked again on a new connection, not on each change.
            let connected = is_connected(cx);
            if connected && !this.connected {
                this.error = None;
            }
            this.connected = connected;
            this.follow(cx);
            cx.notify();
        });
        let events = cx.subscribe(&context, |this, _, event, cx| {
            // A project action and the like show their terminal in the drawer.
            match event {
                ThreadEvent::OpenPanel(PanelTab::Terminal) => this.open_drawer(cx),
                ThreadEvent::Command("terminal.toggle") if this.drawer_open => {
                    this.close_drawer(cx);
                }
                ThreadEvent::Command("terminal.toggle") => this.open_drawer(cx),
                ThreadEvent::Command("terminal.new") => {
                    this.open_drawer(cx);
                    this.open(cx);
                }
                ThreadEvent::Command("terminal.split") => {
                    this.open_drawer(cx);
                    this.split(false, cx);
                }
                ThreadEvent::Command("terminal.splitVertical") => {
                    this.open_drawer(cx);
                    this.split(true, cx);
                }
                _ => {}
            }
        });
        let scripts = scripts::keys(&context, cx);
        let mut this = Self {
            context,
            of,
            groups: Groups::default(),
            drawer_open,
            maximized: false,
            views: HashMap::new(),
            busy: HashSet::new(),
            claimed: HashSet::new(),
            _scripts: scripts,
            following: None,
            listed: false,
            error: None,
            connected: is_connected(cx),
            closing: None,
            wants_first: true,
            _subscriptions: [changed, live, events],
        };
        // Which terminals are idle is known before anything asks for one.
        this.follow(cx);
        this
    }

    /// A draft gets another id once a thread was made of it, or on another machine.
    fn follow_id(&mut self, cx: &mut Context<Self>) {
        let id = self.context.read(cx).work_id().map(str::to_owned);
        if id == self.of {
            return;
        }
        self.of = id;
        self.groups = Groups::default();
        self.views.clear();
        self.busy.clear();
        self.claimed.clear();
        self.following = None;
        self.listed = false;
        self.error = None;
        self.wants_first = true;
        self.drawer_open = self
            .of
            .as_deref()
            .is_some_and(|thread| Layout::drawer_open(thread, cx));
    }

    /// A list and a screen of recorded data, for pictures and tests.
    pub fn show_recorded(&mut self, ids: &[&str], output: &str, cx: &mut Context<Self>) {
        for id in ids {
            self.groups.open((*id).to_owned());
        }
        if let Some(first) = ids.first() {
            self.groups.activate(first);
        }
        self.listed = true;
        self.wants_first = false;
        self.following = Some(Task::ready(()));
        if let Some(id) = self.groups.active.clone() {
            let launch = Launch {
                thread_id: String::new(),
                terminal_id: id,
                cwd: String::new(),
                worktree_path: None,
                env: Value::Null,
            };
            let view = self.build(launch, false, cx);
            view.update(cx, |view, cx| view.show_recorded(output, cx));
        }
        cx.notify();
    }

    pub(super) fn open_drawer(&mut self, cx: &mut Context<Self>) {
        self.drawer_open = true;
        self.wants_first = true;
        self.tell_layout(cx);
        self.focus_active(cx);
        cx.notify();
    }

    pub(super) fn close_drawer(&mut self, cx: &mut Context<Self>) {
        self.drawer_open = false;
        self.tell_layout(cx);
        cx.notify();
    }

    /// The title bar's button shows whether the drawer is open.
    fn tell_layout(&self, cx: &mut Context<Self>) {
        if let Some(thread) = self.context.read(cx).work_id().map(str::to_owned) {
            Layout::set_drawer(&thread, self.drawer_open, cx);
        }
    }

    fn follow(&mut self, cx: &mut Context<Self>) {
        let connected = Live::get(cx).is_some_and(|live| live.data().is_some());
        let thread = self.context.read(cx).work_id().map(str::to_owned);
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
            move |this: &mut Self, event, cx| this.take_listed(&thread, &event, cx),
            |this, error, cx| {
                this.following = None;
                this.error = Some(error.as_ref().map(reason).unwrap_or_default());
                cx.notify();
            },
        ));
    }

    /// Takes in one event of `subscribeTerminalMetadata`.
    fn take_listed(&mut self, thread: &str, event: &Value, cx: &mut Context<Self>) {
        let mut runs = |terminal: &Value| {
            let id = terminal["terminalId"].as_str();
            let Some(id) = id.filter(|_| terminal["threadId"] == thread) else {
                return;
            };
            if terminal["hasRunningSubprocess"] == true {
                self.busy.insert(id.to_owned());
            } else {
                self.busy.remove(id);
            }
        };
        match event["type"].as_str().unwrap_or_default() {
            "snapshot" => {
                let terminals = event["terminals"].as_array().into_iter().flatten();
                terminals.for_each(&mut runs);
            }
            "upsert" => runs(&event["terminal"]),
            _ => {}
        }
        self.groups.apply(thread, event, self.listed);
        self.views.retain(|id, _| self.groups.contains(id));
        self.listed |= event["type"] == "snapshot";
        cx.notify();
    }

    /// The terminal a project action runs in (`findReusableProjectScriptTerminal`): unless
    /// `fresh`, an idle one, the one in front first; else a new one. Whether it was there.
    pub fn claim(&mut self, fresh: bool) -> (String, bool) {
        let idle = |id: &&str| !self.busy.contains(*id) && !self.claimed.contains(*id);
        let front = self.groups.active.as_deref().filter(idle);
        let found = front
            .or_else(|| self.groups.ids().find(idle))
            .filter(|_| self.listed && !fresh)
            .map(str::to_owned);
        let reused = found.is_some();
        let id = found.unwrap_or_else(|| {
            let claimed = self.claimed.iter().map(String::as_str);
            let next = screen::next_id(self.groups.ids().chain(claimed));
            // Before the server's list is here, a bare number could name a shell in use.
            if self.listed {
                next
            } else {
                format!("{next}-{}", new_id())
            }
        });
        self.claimed.insert(id.clone());
        (id, reused)
    }

    /// The action of a claimed terminal runs, or did not start: then it is not shown.
    pub fn settle(&mut self, id: String, started: bool, cx: &mut Context<Self>) {
        self.claimed.remove(&id);
        if started {
            self.groups.open(id);
            cx.notify();
        }
    }

    fn place(&self, cx: &App) -> Option<(String, String, Option<String>, Value)> {
        let context = self.context.read(cx);
        let thread_id = context.work_id()?.to_owned();
        let place = Place::read(context, cx);
        let (cwd, root) = (place.cwd()?.to_owned(), place.project_root()?.to_owned());
        let worktree = place.worktree_path.clone();
        let env: Map<String, Value> = project_script_runtime_env(&root, worktree.as_deref(), None)
            .into_iter()
            .map(|(name, value)| (name, Value::String(value)))
            .collect();
        Some((thread_id, cwd, worktree, Value::Object(env)))
    }

    fn build(
        &mut self,
        launch: Launch,
        takes_focus: bool,
        cx: &mut Context<Self>,
    ) -> Entity<TerminalView> {
        let id = launch.terminal_id.clone();
        let view = cx.new(|cx| TerminalView::new(launch, takes_focus, cx));
        let own = id.clone();
        let commands = cx.subscribe(&view, move |this, _, command: &TerminalCommand, cx| {
            this.run(&own, command.0, cx);
        });
        let quotes = cx.subscribe(&view, |this, _, quoted: &Quoted, cx| {
            let hand = ThreadEvent::Hand {
                prompt: String::new(),
                contexts: vec![quoted.0.clone()],
            };
            this.context.update(cx, |_, cx| cx.emit(hand));
        });
        self.views.insert(id, (view.clone(), [commands, quotes]));
        view
    }

    fn view(&mut self, id: &str, cx: &mut Context<Self>) -> Option<Entity<TerminalView>> {
        if let Some((view, _)) = self.views.get(id) {
            return Some(view.clone());
        }
        let (thread_id, cwd, worktree_path, env) = self.place(cx)?;
        let launch = Launch {
            thread_id,
            terminal_id: id.to_owned(),
            cwd,
            worktree_path,
            env,
        };
        let active = self.groups.active.as_deref() == Some(id);
        Some(self.build(launch, active, cx))
    }

    fn focus_active(&mut self, cx: &mut Context<Self>) {
        let view = self
            .groups
            .active
            .as_ref()
            .and_then(|id| self.views.get(id))
            .map(|(view, _)| view.clone());
        if let Some(view) = view {
            view.update(cx, |view, cx| view.take_focus(cx));
        }
    }

    fn next_id(&self) -> Option<String> {
        Some(screen::next_id(self.groups.ids()))
    }

    /// A new terminal; the server starts its shell when the view attaches.
    pub(super) fn open(&mut self, cx: &mut Context<Self>) {
        if !holds(cx, TERMINAL_OPERATE) || self.place(cx).is_none() {
            return;
        }
        if let Some(id) = self.next_id() {
            self.groups.open(id);
            cx.notify();
        }
    }

    fn split(&mut self, vertical: bool, cx: &mut Context<Self>) {
        if !holds(cx, TERMINAL_OPERATE) || !self.groups.can_split() {
            return;
        }
        if let Some(id) = self.next_id() {
            self.groups.split(id, vertical);
            cx.notify();
        }
    }

    fn select(&mut self, id: &str, cx: &mut Context<Self>) {
        self.groups.activate(id);
        self.focus_active(cx);
        cx.notify();
    }

    fn close(&mut self, id: &str, window: Option<AnyWindowHandle>, cx: &mut Context<Self>) {
        let Some(thread_id) = self.context.read(cx).work_id() else {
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
                    notify_failure(window, strings::CLOSE_FAILED, &error, cx);
                }
            },
        );
        let in_front = self.groups.active.as_deref() == Some(id);
        self.groups.remove(id);
        self.views.remove(id);
        // The drawer goes with its last terminal.
        if self.groups.is_empty() {
            self.drawer_open = false;
            self.tell_layout(cx);
        }
        // One that ends behind the others does not take the keyboard from anywhere.
        if in_front {
            self.focus_active(cx);
        }
        cx.notify();
    }

    /// Closes after asking, unless the settings say not to ask.
    fn ask_close(&mut self, ids: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        if !holds(cx, TERMINAL_OPERATE) || ids.is_empty() {
            return;
        }
        let handle = window.window_handle();
        if preferences(cx)["confirmTerminalClose"] == false {
            for id in ids {
                self.close(&id, Some(handle), cx);
            }
            return;
        }
        let labels: Vec<String> = ids.iter().map(|id| screen::label(id)).collect();
        let (title, description) = strings::confirm(&labels);
        let tabs = cx.entity();
        window.open_dialog(cx, move |dialog, _, cx| {
            let theme = Theme::installed(cx);
            let (tabs, ids) = (tabs.clone(), ids.clone());
            dialog
                .title(title.clone())
                .w(px(440.))
                .child(
                    div()
                        .text_color(theme.colors.muted_foreground)
                        .child(description.clone()),
                )
                .footer(
                    div()
                        .flex()
                        .w_full()
                        .gap_2()
                        .justify_end()
                        .child(
                            Button::new("terminal-keep")
                                .label(strings::CANCEL)
                                .variant(ButtonVariant::Outline)
                                .size(ButtonSize::Sm)
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("terminal-stop")
                                .label(strings::CONFIRM)
                                .variant(ButtonVariant::Destructive)
                                .size(ButtonSize::Sm)
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let handle = window.window_handle();
                                    tabs.update(cx, |tabs, cx| {
                                        for id in &ids {
                                            tabs.close(id, Some(handle), cx);
                                        }
                                    });
                                }),
                        ),
                )
        });
    }

    /// A shortcut pressed in the terminal `id`.
    fn run(&mut self, id: &str, command: &'static str, cx: &mut Context<Self>) {
        if command == "terminal.exited" {
            // Without the scope the close is refused and only the tab would be gone.
            if holds(cx, TERMINAL_OPERATE) {
                self.close(id, cx.active_window(), cx);
            }
            return;
        }
        self.groups.activate(id);
        match command {
            "terminal.new" => self.open(cx),
            "terminal.split" => self.split(false, cx),
            "terminal.splitVertical" => self.split(true, cx),
            // Asking takes a window, which the view's event does not carry.
            "terminal.close" => {
                self.closing = Some(id.to_owned());
                cx.notify();
            }
            _ => {}
        }
    }

    fn action(
        id: &'static str,
        icon: IconName,
        label: impl Into<SharedString>,
        disabled: bool,
    ) -> IconButton {
        let label = label.into();
        IconButton::new(id, icon)
            .label(label.clone())
            .tooltip(label)
            .variant(ButtonVariant::Ghost)
            .size(ButtonSize::IconXs)
            .disabled(disabled)
    }

    fn render_bar(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let active = self.groups.active.clone().unwrap_or_default();
        let tabs = self.groups.groups.iter().map(|group| {
            let shown = group.ids.contains(&active);
            let id = if shown {
                active.clone()
            } else {
                group.ids.first().cloned().unwrap_or_default()
            };
            div()
                .flex()
                .flex_none()
                .items_center()
                .px_1()
                .border_r_1()
                .border_color(theme.colors.border)
                .when(!shown, |tab| tab.text_color(theme.colors.muted_foreground))
                .child(
                    Button::new(format!("terminal-tab-{id}"))
                        .icon(IconName::SquareTerminal)
                        .label(screen::label(&id))
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Xs)
                        .on_click(cx.listener(move |this, _, _, cx| this.select(&id, cx))),
                )
        });
        let tabs: Vec<_> = tabs.collect();
        let operates = holds(cx, TERMINAL_OPERATE);
        let full = !self.groups.can_split();
        let split = |words: &str, full_words: &str, command: &str, cx: &mut App| {
            if full {
                full_words.replace("{max}", &MAX_PER_GROUP.to_string())
            } else {
                shortcuts::hint(words, command, cx)
            }
        };
        let beside = split(strings::SPLIT, strings::SPLIT_FULL, "terminal.split", cx);
        let under = split(
            strings::SPLIT_VERTICAL,
            strings::SPLIT_VERTICAL_FULL,
            "terminal.splitVertical",
            cx,
        );
        let new = shortcuts::hint(strings::NEW_TERMINAL, "terminal.new", cx);
        let actions = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_0p5()
            .px_1()
            .border_l_1()
            .border_color(theme.colors.border)
            .child(
                Self::action(
                    "terminal-split",
                    IconName::SquareSplitHorizontal,
                    beside,
                    !operates || full,
                )
                .on_click(cx.listener(|this, _, _, cx| this.split(false, cx))),
            )
            .child(
                Self::action(
                    "terminal-split-vertical",
                    IconName::SquareSplitVertical,
                    under,
                    !operates || full,
                )
                .on_click(cx.listener(|this, _, _, cx| this.split(true, cx))),
            )
            .child(
                Self::action("terminal-new", IconName::Plus, new, !operates)
                    .on_click(cx.listener(|this, _, _, cx| this.open(cx))),
            )
            .when(self.drawer_open, |actions| {
                let (icon, words) = if self.maximized {
                    (IconName::Minimize2, strings::RESTORE_SIZE)
                } else {
                    (IconName::Maximize2, strings::MAXIMIZE)
                };
                actions.child(
                    Self::action("terminal-maximize", icon, words, false).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.maximized = !this.maximized;
                            cx.notify();
                        },
                    )),
                )
            })
            // The panel's own tab closes it, so only the drawer offers to close them all.
            .when(self.drawer_open, |actions| {
                actions.child(
                    Self::action(
                        "terminal-close-all",
                        IconName::X,
                        strings::CLOSE_ALL,
                        !operates,
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        let ids = this.groups.ids().map(str::to_owned).collect();
                        this.ask_close(ids, window, cx);
                    })),
                )
            });
        div()
            .flex()
            .flex_none()
            .items_stretch()
            .h_7()
            .border_b_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.terminal_frame_background)
            .child(
                div()
                    .id("terminal-tabs")
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .overflow_x_scroll()
                    .children(tabs),
            )
            .child(actions)
    }

    /// The list at the side, there from the second terminal on.
    fn render_list(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let active = self.groups.active.clone().unwrap_or_default();
        let headed = self.groups.groups.len() > 1
            || self.groups.groups.iter().any(|group| group.ids.len() > 1);
        let operates = holds(cx, TERMINAL_OPERATE);
        let mut list = div()
            .id("terminal-list")
            .flex()
            .flex_col()
            .flex_none()
            .w(px(144.))
            .p_1()
            .gap_0p5()
            .overflow_y_scroll()
            .border_l_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.terminal_frame_background);
        for group in &self.groups.groups {
            let here = group.ids.contains(&active);
            if headed {
                let (icon, words) = match (group.ids.len(), group.vertical) {
                    (1, _) => (IconName::Square, strings::SINGLE),
                    (_, true) => (IconName::SquareSplitVertical, strings::STACKED),
                    (_, false) => (IconName::SquareSplitHorizontal, strings::SIDE_BY_SIDE),
                };
                let first = if here {
                    active.clone()
                } else {
                    group.ids.first().cloned().unwrap_or_default()
                };
                list = list.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_color(theme.colors.muted_foreground)
                        .child(
                            Button::new(format!("terminal-group-{first}"))
                                .icon(icon)
                                .label(words)
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Xs)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.select(&first, cx);
                                })),
                        )
                        .child(
                            div()
                                .pr_1()
                                .text_size(theme.typography.text_3xs)
                                .child(group.ids.len().to_string()),
                        ),
                );
            }
            for id in &group.ids {
                let label = screen::label(id);
                let close = strings::CLOSE_TERMINAL.replace("{terminal}", &label);
                let close = if *id == active {
                    shortcuts::hint(&close, "terminal.close", cx)
                } else {
                    close
                };
                let (selected, closed) = (id.clone(), id.clone());
                let row = SharedString::from(format!("terminal-entry-{id}"));
                list = list.child(
                    div()
                        .flex()
                        .items_center()
                        .h_6()
                        .gap_0p5()
                        .pl_1p5()
                        .pr_2()
                        .rounded_md()
                        .group(row.clone())
                        .when(*id == active, |row| row.bg(theme.colors.accent))
                        .when(*id != active, |row| {
                            row.text_color(theme.colors.muted_foreground)
                        })
                        // The terminal's icon gives way to the close button under the pointer.
                        .child(
                            div()
                                .relative()
                                .flex()
                                .flex_none()
                                .items_center()
                                .justify_center()
                                .size_5()
                                .child(
                                    div()
                                        .when(operates, |icon| {
                                            icon.group_hover(row.clone(), |icon| icon.opacity(0.))
                                        })
                                        .child(Icon::new(IconName::SquareTerminal).size(px(12.))),
                                )
                                .when(operates, |slot| {
                                    slot.child(
                                        div()
                                            .absolute()
                                            .inset_0()
                                            .opacity(0.)
                                            .group_hover(row, |close| close.opacity(1.))
                                            .child(
                                                IconButton::new(
                                                    format!("terminal-close-{id}"),
                                                    IconName::X,
                                                )
                                                .label(close.clone())
                                                .tooltip(close)
                                                .variant(ButtonVariant::Ghost)
                                                .size(ButtonSize::IconMicro)
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.ask_close(
                                                            vec![closed.clone()],
                                                            window,
                                                            cx,
                                                        );
                                                    },
                                                )),
                                            ),
                                    )
                                }),
                        )
                        .child(
                            Button::new(format!("terminal-row-{id}"))
                                .label(label)
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Xs)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.select(&selected, cx);
                                })),
                        ),
                );
            }
        }
        list
    }

    /// The terminals of the group in front, side by side or stacked.
    fn render_group(&mut self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let group = self.groups.shown().cloned().unwrap_or_default();
        let active = self.groups.active.clone();
        let mut panes = Vec::new();
        for (index, id) in group.ids.iter().enumerate() {
            let view = self.view(id, cx);
            let clicked = id.clone();
            let pane = div()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .when(index > 0, |pane| {
                    if group.vertical {
                        pane.border_t_1()
                    } else {
                        pane.border_l_1()
                    }
                })
                .border_color(theme.colors.border)
                .when(group.ids.len() > 1 && active.as_ref() == Some(id), |pane| {
                    pane.border_color(theme.colors.ring)
                })
                .capture_any_mouse_down(cx.listener(move |this, _, _, cx| {
                    this.groups.activate(&clicked);
                    cx.notify();
                }))
                .children(view);
            panes.push(pane);
        }
        div()
            .flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .when(group.vertical, |group| group.flex_col())
            .children(panes)
    }
}

impl Render for TerminalTabs {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        self.follow(cx);
        if let Some(id) = self.closing.take() {
            cx.defer_in(window, move |this, window, cx| {
                this.ask_close(vec![id], window, cx);
            });
        }
        let note = |text: &str| {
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
                .child(text.to_owned())
        };
        if !self.listed {
            if !holds(cx, TERMINAL_OPERATE) {
                return note(strings::NO_PERMISSION).into_any_element();
            }
            if let Some(error) = &self.error {
                return note(error).into_any_element();
            }
            if Live::get(cx).is_none_or(|live| live.data().is_none()) {
                return note(strings::DISCONNECTED).into_any_element();
            }
            return note("")
                .child(Spinner::new("terminal-loading").label(strings::LOADING))
                .into_any_element();
        }
        if std::mem::take(&mut self.wants_first) && self.groups.is_empty() {
            self.open(cx);
        }
        if self.groups.is_empty() {
            return note(strings::NO_SESSIONS)
                .child(
                    Button::new("terminal-first")
                        .label(strings::NEW_TERMINAL)
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Xs)
                        .disabled(!holds(cx, TERMINAL_OPERATE))
                        .on_click(cx.listener(|this, _, _, cx| this.open(cx))),
                )
                .into_any_element();
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.colors.terminal_background)
            .child(self.render_bar(&theme, cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(self.render_group(&theme, cx))
                    .when(self.groups.len() > 1, |row| {
                        row.gap_1p5().child(self.render_list(&theme, cx))
                    }),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use gpui_kit::TestAppContext;
    use ortres_client::connection::RpcError;

    use super::*;
    use crate::screens::thread::panel::tests::{Opened, open_panel};

    fn accept(_: &str, _: &Value) -> Result<Value, RpcError> {
        Ok(Value::Null)
    }

    /// Types into the first of two terminals and ends its process; what is left and was asked.
    fn end_the_first(scope: &str, cx: &mut TestAppContext) -> (Vec<String>, Vec<String>) {
        let opened: Opened = open_panel(Some(vec![scope.to_owned()]), accept, cx);
        let context = opened.context.clone();
        let tabs = cx.update(|cx| cx.new(|cx| TerminalTabs::new(context, cx)));
        tabs.update(cx, |tabs, cx| {
            tabs.show_recorded(&["term-1", "term-2"], "ready", cx);
        });
        let view = tabs.read_with(cx, |tabs, _| tabs.views["term-1"].0.clone());
        view.update(cx, |view, cx| {
            view.send("ls".to_owned(), cx);
            view.take_event(json!({ "type": "exited" }), cx);
        });
        cx.run_until_parked();
        let left = tabs.read_with(cx, |tabs, _| tabs.groups.ids().map(str::to_owned).collect());
        let calls = opened.server.calls.lock().unwrap();
        let asked = calls.iter().map(|(method, _)| method.clone());
        let asked = asked.filter(|method| method.starts_with("terminal."));
        (left, asked.collect())
    }

    #[gpui_kit::test]
    fn a_terminal_whose_process_ended_is_closed(cx: &mut TestAppContext) {
        let (left, asked) = end_the_first(TERMINAL_OPERATE, cx);
        assert_eq!(left, ["term-2"]);
        assert_eq!(asked, ["terminal.write", "terminal.close"]);
    }

    #[gpui_kit::test]
    fn without_the_scope_nothing_is_typed_or_closed(cx: &mut TestAppContext) {
        let (left, asked) = end_the_first("filesystem:read", cx);
        assert_eq!(left, ["term-1", "term-2"]);
        assert!(asked.is_empty(), "{asked:?}");
    }

    #[gpui_kit::test]
    fn a_project_action_takes_an_idle_terminal_or_a_new_number(cx: &mut TestAppContext) {
        let opened: Opened = open_panel(None, accept, cx);
        let context = opened.context.clone();
        let tabs = cx.update(|cx| cx.new(|cx| TerminalTabs::new(context, cx)));
        let listed = |id: &str, running: bool| json!({"threadId": "t", "terminalId": id, "hasRunningSubprocess": running});
        tabs.update(cx, |tabs, cx| {
            let (early, _) = tabs.claim(false);
            assert!(early.starts_with("term-1-"), "{early}");
            tabs.settle(early, false, cx);
            let terminals = [listed("term-1", true), listed("term-2", false)];
            let event = json!({"type": "snapshot", "terminals": terminals});
            tabs.take_listed("t", &event, cx);
            assert_eq!(tabs.claim(false), ("term-2".to_owned(), true));
            // The one above is still starting, so nothing is idle.
            assert_eq!(tabs.claim(false), ("term-3".to_owned(), false));
            assert_eq!(tabs.claim(false), ("term-4".to_owned(), false));
            tabs.settle("term-2".to_owned(), true, cx);
            assert_eq!(tabs.claim(true), ("term-5".to_owned(), false));
            assert_eq!(tabs.groups.active.as_deref(), Some("term-2"));
            let event = json!({"type": "upsert", "terminal": listed("term-1", false)});
            tabs.take_listed("t", &event, cx);
            assert_eq!(tabs.claim(false), ("term-2".to_owned(), true));
            assert_eq!(tabs.claim(false), ("term-1".to_owned(), true));
        });
    }
}
