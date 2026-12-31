//! The Diagnostics page, built from the shared settings controls.

use std::collections::HashSet;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::component::IconName;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::super::connected::{Notice, ServerState, holds_scope, ready_config, update_settings};
use super::{
    AccessState, DiagnosticsAction, DiagnosticsModel, HistoryBucket, OnAction,
    RESOURCE_HISTORY_WINDOWS, category_label, copy, format_bytes, format_cpu_time,
    format_diagnostics_duration, format_duration_micros, format_process_name, format_process_type,
    format_rate, io_semantics_label, monitor_process_name, process_identity_key, server,
    visible_monitor_processes, visible_server_processes,
};
use crate::data::{ENVIRONMENT_MAINTAIN, SETTINGS_WRITE};
use crate::live::{self, Live};
use crate::theme::Theme;
use crate::ui::{
    AlertDialog, Badge, BadgeVariant, Button, ButtonSize, ButtonVariant, Choice, Dialog,
    IconButton, SettingResetButton, SettingsPageContainer, SettingsRow, SettingsSection, Switch,
    Tooltip,
};

/// How often the web app reads the processes again while the page is open.
const REFRESH: Duration = Duration::from_secs(5);

/// The server's side of the page: the monitor's stream and the repeated reads, dropped with it.
struct Following {
    running: Option<(Task<()>, Task<()>)>,
    _changes: Subscription,
}

/// A table column: its heading and width in rems.
type Column = (&'static str, f32);

pub struct DiagnosticsScreen {
    theme: Theme,
    model: DiagnosticsModel,
    on_action: OnAction,
    collapsed_processes: HashSet<u64>,
    collapsed_tree: HashSet<String>,
    background_dialog_open: bool,
    live: Option<Following>,
    confirm_kill: Option<(u64, u64)>,
    signaling: bool,
    alert: Option<Notice>,
}

impl DiagnosticsScreen {
    pub fn new(theme: Theme, model: DiagnosticsModel, on_action: OnAction) -> Self {
        Self {
            theme,
            model,
            on_action,
            collapsed_processes: HashSet::new(),
            collapsed_tree: HashSet::new(),
            background_dialog_open: false,
            live: None,
            confirm_kill: None,
            signaling: false,
            alert: None,
        }
    }

    /// The screen on the active server.
    pub fn live(theme: Theme, cx: &mut Context<Self>) -> Self {
        let mut screen = Self::new(theme, DiagnosticsModel::loading(), Arc::new(|_| {}));
        screen.live = Some(Following {
            running: None,
            _changes: cx.observe_global::<Live>(Self::follow),
        });
        screen.follow(cx);
        screen
    }

    /// Starts reading once the server answers, and stops when it no longer does.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let ready = ServerState::read(cx) == ServerState::Ready;
        let Some(config) = ready_config(cx).filter(|_| ready) else {
            if let Some(following) = &mut self.live
                && following.running.take().is_some()
            {
                self.model = DiagnosticsModel::loading();
            }
            cx.notify();
            return;
        };
        self.model.can_maintain = holds_scope(ENVIRONMENT_MAINTAIN, cx);
        self.model.background = server::background(&config["settings"]);
        self.model.can_write_settings = holds_scope(SETTINGS_WRITE, cx);
        if self
            .live
            .as_ref()
            .is_some_and(|following| following.running.is_none())
        {
            let monitor = self.follow_monitor(cx);
            let ticker = cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(REFRESH).await;
                    let read = this.update(cx, |this, cx| {
                        this.load_processes(cx);
                        this.load_history(cx);
                    });
                    if read.is_err() {
                        break;
                    }
                }
            });
            if let Some(following) = &mut self.live {
                following.running = Some((monitor, ticker));
            }
            self.load_processes(cx);
            self.load_history(cx);
        }
        cx.notify();
    }

    fn follow_monitor(&mut self, cx: &mut Context<Self>) -> Task<()> {
        live::follow(
            cx,
            "subscribeResourceMonitor",
            json!({}),
            |this: &mut Self, value, cx| {
                this.model.monitor_processes = server::monitor_processes(&value);
                this.model.monitor = Some(server::monitor_snapshot(&value));
                this.model.monitor_error = None;
                this.model.monitor_loading = false;
                cx.notify();
            },
            |this, error, cx| {
                this.model.monitor_error = error.map(|error| error.to_string());
                this.model.monitor_loading = false;
                cx.notify();
            },
        )
    }

    fn load_processes(&mut self, cx: &mut Context<Self>) {
        live::call(
            cx,
            "server.getProcessDiagnostics",
            json!({}),
            |this: &mut Self, result, cx| {
                this.model.processes_loading = false;
                match result {
                    Ok(value) => {
                        this.model.processes = Some(server::process_snapshot(&value));
                        this.model.processes_error = None;
                    }
                    Err(error) => this.model.processes_error = Some(error.to_string()),
                }
                cx.notify();
            },
        );
    }

    fn load_history(&mut self, cx: &mut Context<Self>) {
        let window_ms = self.model.history_window_ms;
        let Some((_, bucket_ms)) = RESOURCE_HISTORY_WINDOWS
            .into_iter()
            .find(|(window, _)| *window == window_ms)
        else {
            return;
        };
        live::call(
            cx,
            "server.getProcessResourceHistory",
            json!({ "windowMs": window_ms, "bucketMs": bucket_ms }),
            move |this: &mut Self, result, cx| {
                // Another window was picked while this one was read.
                if this.model.history_window_ms != window_ms {
                    return;
                }
                this.model.history_loading = false;
                match result {
                    Ok(value) => {
                        this.model.history = Some(server::history_snapshot(&value));
                        this.model.history_error = None;
                    }
                    Err(error) => this.model.history_error = Some(error.to_string()),
                }
                cx.notify();
            },
        );
    }

    fn retry_monitor(&mut self, cx: &mut Context<Self>) {
        live::call(
            cx,
            "server.retryResourceMonitor",
            json!({}),
            |this: &mut Self, result, cx| {
                this.model.monitor_retrying = false;
                match result {
                    Ok(value) => {
                        this.model.monitor_processes =
                            server::monitor_processes(&value["snapshot"]);
                        this.model.monitor = Some(server::monitor_snapshot(&value["snapshot"]));
                        this.model.monitor_error = None;
                        let monitor = this.follow_monitor(cx);
                        if let Some(following) = &mut this.live
                            && let Some(running) = &mut following.running
                        {
                            running.0 = monitor;
                        }
                    }
                    Err(error) => this.model.monitor_error = Some(error.to_string()),
                }
                cx.notify();
            },
        );
    }

    fn signal(
        &mut self,
        pid: u64,
        start_time_ms: u64,
        signal: &'static str,
        cx: &mut Context<Self>,
    ) {
        (self.on_action)(DiagnosticsAction::Signal {
            pid,
            start_time_ms,
            signal,
        });
        if self.live.is_none() || self.signaling {
            return;
        }
        self.signaling = true;
        self.alert = None;
        live::call(
            cx,
            "server.signalProcess",
            json!({ "pid": pid, "startTimeMs": start_time_ms, "signal": signal }),
            move |this: &mut Self, result, cx| {
                this.signaling = false;
                let title = copy::COULD_NOT_SEND.replace("{signal}", signal);
                let failed = copy::FAILED_TO_SEND.replace("{signal}", signal);
                match result {
                    Err(error) => this.alert = Some(Notice::error(title, error)),
                    Ok(value) if value["signaled"] != true => {
                        let message = server::some(&value["message"]);
                        let message = message.as_str();
                        this.alert = Some(
                            if message.is_some_and(|text| text.contains("not a live descendant")) {
                                Notice::error(copy::ALREADY_EXITED, copy::NOT_A_CHILD)
                            } else {
                                Notice::error(title, message.map_or(failed, str::to_owned))
                            },
                        );
                        this.load_processes(cx);
                    }
                    Ok(_) => this.load_processes(cx),
                }
                cx.notify();
            },
        );
    }

    /// What an action asks of the server.
    fn send(&mut self, action: DiagnosticsAction, cx: &mut Context<Self>) {
        (self.on_action)(action.clone());
        if self.live.is_none() {
            return;
        }
        match action {
            DiagnosticsAction::RefreshProcesses => self.load_processes(cx),
            DiagnosticsAction::RefreshResources => self.load_history(cx),
            DiagnosticsAction::SetHistoryWindow(_) => {
                self.model.history = None;
                self.model.history_loading = true;
                self.load_history(cx);
            }
            DiagnosticsAction::RefreshMonitor => {
                let monitor = self.follow_monitor(cx);
                if let Some(following) = &mut self.live
                    && let Some(running) = &mut following.running
                {
                    running.0 = monitor;
                }
            }
            DiagnosticsAction::RetryMonitor | DiagnosticsAction::RetryCollector => {
                self.retry_monitor(cx);
            }
            DiagnosticsAction::UpdateBackground(changes) => {
                let patch = ready_config(cx)
                    .and_then(|config| server::background_patch(&config["settings"], &changes));
                if let Some(patch) = patch {
                    self.save(patch, cx);
                }
            }
            DiagnosticsAction::ResetBackground => {
                self.save(server::profile_patch("balanced"), cx);
            }
            _ => {}
        }
    }

    fn save(&mut self, patch: Value, cx: &mut Context<Self>) {
        self.alert = None;
        update_settings(cx, patch, |this: &mut Self, result, cx| {
            if let Err(error) = result {
                this.alert = Some(Notice::error(copy::NOT_SAVED, error));
                this.follow(cx);
            }
            cx.notify();
        });
    }

    /// Runs a change of the model and sends what it asked for.
    fn change(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut DiagnosticsModel, &OnAction),
    ) {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&asked);
        let collect: OnAction = Arc::new(move |action| {
            if let Ok(mut held) = sink.lock() {
                held.push(action);
            }
        });
        change(&mut self.model, &collect);
        let actions = asked
            .lock()
            .map(|mut held| std::mem::take(&mut *held))
            .unwrap_or_default();
        for action in actions {
            self.send(action, cx);
        }
        cx.notify();
    }

    pub fn model(&self) -> &DiagnosticsModel {
        &self.model
    }

    /// Refreshes show their section as loading until the data layer answers.
    fn act(&mut self, action: DiagnosticsAction, cx: &mut Context<Self>) {
        match action {
            DiagnosticsAction::RefreshProcesses
            | DiagnosticsAction::RefreshResources
            | DiagnosticsAction::RefreshMonitor
            | DiagnosticsAction::RetryMonitor
            | DiagnosticsAction::RetryCollector => {
                let asked = action.clone();
                self.change(cx, |model, on_action| model.refresh(asked, on_action));
                match action {
                    DiagnosticsAction::RefreshProcesses => self.model.processes_loading = true,
                    DiagnosticsAction::RefreshResources => self.model.history_loading = true,
                    DiagnosticsAction::RefreshMonitor => self.model.monitor_loading = true,
                    _ => self.model.monitor_retrying = true,
                }
            }
            DiagnosticsAction::Signal {
                pid,
                start_time_ms,
                signal: "SIGKILL",
            } => self.confirm_kill = Some((pid, start_time_ms)),
            DiagnosticsAction::Signal {
                pid,
                start_time_ms,
                signal,
            } => self.signal(pid, start_time_ms, signal, cx),
            other => self.send(other, cx),
        }
        cx.notify();
    }

    fn set_background(&mut self, changes: &[(&str, Value)], cx: &mut Context<Self>) {
        self.change(cx, |model, on_action| {
            model.set_background(changes, on_action);
        });
    }

    fn button(
        &self,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        variant: ButtonVariant,
        on_click: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Button {
        Button::new(id)
            .label(label)
            .variant(variant)
            .size(ButtonSize::Xs)
            .on_click(
                cx.listener(move |this, _: &ClickEvent, _: &mut Window, cx| {
                    on_click(this, cx);
                    cx.notify();
                }),
            )
    }

    fn refresh_button(
        &self,
        id: &'static str,
        label: &'static str,
        action: DiagnosticsAction,
        cx: &mut Context<Self>,
    ) -> IconButton {
        IconButton::new(id, IconName::RefreshCw)
            .label(label)
            .tooltip(label)
            .variant(ButtonVariant::GhostMuted)
            .size(ButtonSize::Xs)
            .on_click(
                cx.listener(move |this, _: &ClickEvent, _: &mut Window, cx| {
                    this.act(action.clone(), cx);
                }),
            )
    }

    fn muted(&self, text: impl Into<SharedString>) -> Div {
        div()
            .px_4()
            .py_3()
            .text_xs()
            .text_color(self.theme.colors.muted_foreground)
            .child(text.into())
    }

    fn error(&self, message: &str) -> Div {
        div()
            .px_4()
            .py_2()
            .text_xs()
            .text_color(self.theme.colors.destructive)
            .child(message.to_owned())
    }

    /// The grid of figures at the top of a section; "..." stands for a figure not yet read.
    fn stats(&self, stats: Vec<(&'static str, Option<String>)>) -> Div {
        div()
            .flex()
            .flex_wrap()
            .children(stats.into_iter().map(|(label, value)| {
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .px_4()
                    .py_3()
                    .min_w(rems(9.0))
                    .flex_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(self.theme.colors.muted_foreground)
                            .child(label),
                    )
                    .child(
                        div()
                            .text_sm()
                            .child(value.unwrap_or_else(|| "...".to_owned())),
                    )
            }))
    }

    fn pairs(&self, pairs: Vec<(&'static str, String)>) -> Div {
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .children(pairs.into_iter().map(|(label, value)| {
                div()
                    .flex()
                    .justify_between()
                    .gap_3()
                    .px_4()
                    .py_1p5()
                    .text_xs()
                    .child(
                        div()
                            .text_color(self.theme.colors.muted_foreground)
                            .child(label),
                    )
                    .child(div().child(value))
            }))
    }

    /// A table that scrolls sideways when the page is narrower than its columns.
    fn table(
        &self,
        id: &'static str,
        columns: &[Column],
        rows: Vec<Vec<AnyElement>>,
    ) -> Stateful<Div> {
        let width: f32 = columns.iter().map(|(_, width)| width + 0.5).sum();
        let line = |cells: Vec<AnyElement>| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_4()
                .py_1p5()
                .border_t_1()
                .border_color(self.theme.colors.border)
                .children(cells.into_iter().zip(columns).map(|(cell, (_, width))| {
                    div()
                        .w(rems(*width))
                        .flex_shrink_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(cell)
                }))
        };
        let headings = columns
            .iter()
            .map(|(title, _)| title.into_any_element())
            .collect();
        div().id(id).overflow_x_scroll().text_xs().child(
            div()
                .w_full()
                .min_w(rems(width + 2.0))
                .child(line(headings).text_color(self.theme.colors.muted_foreground))
                .children(rows.into_iter().map(line)),
        )
    }

    fn resource_monitor(&self, cx: &mut Context<Self>) -> SettingsSection {
        let snapshot = self.model.monitor.as_ref();
        let mut header = div().flex().items_center().gap_1();
        if let Some(snapshot) = snapshot {
            header = header.child(
                Badge::new(
                    "diagnostics-native-status",
                    format!("{}: {}", copy::NATIVE, snapshot.health.native.status),
                )
                .variant(BadgeVariant::Outline),
            );
        }
        if self.model.should_show_retry() {
            header = header.child(self.button(
                "diagnostics-retry-monitor",
                copy::RETRY_MONITOR,
                ButtonVariant::Outline,
                |this, cx| this.act(DiagnosticsAction::RetryMonitor, cx),
                cx,
            ));
        }
        header = header.child(self.refresh_button(
            "diagnostics-refresh-monitor",
            copy::REFRESH_RESOURCE_MONITORING,
            DiagnosticsAction::RefreshMonitor,
            cx,
        ));
        let all = snapshot.map(|snapshot| &snapshot.all_t3);
        let mut section = SettingsSection::new("diagnostics-monitor", copy::RESOURCE_MONITOR)
            .header_action(header)
            .child(
                SettingsRow::new("diagnostics-footprint", copy::T3_FOOTPRINT)
                    .description(copy::T3_FOOTPRINT_DESCRIPTION),
            )
            .child(self.stats(vec![
                (
                    copy::CURRENT_CPU,
                    all.map(|all| format!("{:.1}%", all.current_cpu_percent)),
                ),
                (
                    copy::RESIDENT_MEMORY,
                    all.map(|all| format_bytes(all.current_rss_bytes)),
                ),
                (
                    copy::PROCESS_COUNT,
                    all.map(|all| all.process_count.to_string()),
                ),
                (
                    copy::READ_THROUGHPUT,
                    all.map(|all| format_rate(all.io_read_bytes_per_second)),
                ),
                (
                    copy::WRITE_THROUGHPUT,
                    all.map(|all| format_rate(all.io_write_bytes_per_second)),
                ),
                (
                    copy::CPU_SPEED_LIMIT,
                    snapshot.map(|snapshot| {
                        snapshot.power.speed_limit_percent.map_or_else(
                            || copy::UNKNOWN.to_owned(),
                            |limit| format!("{limit:.0}%"),
                        )
                    }),
                ),
            ]));
        if let Some(error) = &self.model.monitor_error {
            section = section.child(self.error(error));
        }
        if let Some(snapshot) = snapshot {
            let groups = [
                (copy::BACKEND_AGENTS, &snapshot.backend),
                (copy::DESKTOP, &snapshot.electron),
                (copy::MONITOR_OVERHEAD, &snapshot.monitor),
            ];
            section = section.child(div().flex().flex_wrap().py_2().children(groups.map(
                |(title, aggregate)| {
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w(rems(13.0))
                        .child(div().px_4().py_1().text_sm().child(title))
                        .child(self.pairs(vec![
                            (copy::CPU, format!("{:.1}%", aggregate.current_cpu_percent)),
                            (copy::MEMORY, format_bytes(aggregate.current_rss_bytes)),
                            (copy::READ, format_rate(aggregate.io_read_bytes_per_second)),
                            (
                                copy::WRITE,
                                format_rate(aggregate.io_write_bytes_per_second),
                            ),
                        ]))
                },
            )));
        }
        section
    }

    fn host_collection(&self) -> SettingsSection {
        let section = SettingsSection::new("diagnostics-host", copy::HOST_COLLECTION);
        let Some(snapshot) = &self.model.monitor else {
            return section.child(
                SettingsRow::new("diagnostics-host-missing", copy::HOST_SIGNALS_MISSING)
                    .description(copy::HOST_SIGNALS_DESCRIPTION),
            );
        };
        let power = &snapshot.power;
        let health = &snapshot.health;
        let mut idle = boolean_state_label(&power.idle, copy::IDLE, copy::ACTIVE);
        if let Some(seconds) = power.idle_seconds {
            idle = format!("{idle} · {}s", seconds.round() as i64);
        }
        let host = self.pairs(vec![
            (
                copy::POWER_SOURCE,
                boolean_state_label(&power.on_battery, copy::BATTERY, copy::EXTERNAL_POWER),
            ),
            (
                copy::LOW_POWER_MODE,
                boolean_state_label(&power.low_power_mode, copy::ENABLED, copy::DISABLED),
            ),
            (copy::IDLE, idle),
            (
                copy::SESSION,
                if power.suspended {
                    copy::SUSPENDED.to_owned()
                } else {
                    boolean_state_label(&power.locked, copy::LOCKED, copy::UNLOCKED)
                },
            ),
            (copy::THERMAL, state_words(&power.thermal_state)),
            (copy::MEMORY_PRESSURE, state_words(&power.memory_pressure)),
            (
                copy::FREE_MEMORY,
                format!(
                    "{} of {}",
                    format_bytes(power.free_memory_bytes),
                    format_bytes(power.total_memory_bytes)
                ),
            ),
            (
                copy::DESKTOP_APP_MEMORY,
                format_bytes(power.desktop_app_memory_bytes),
            ),
        ]);
        let sidecar = match (&health.sidecar_version, health.sidecar_pid) {
            (Some(version), Some(pid)) => format!("{version} · PID {pid}"),
            (Some(version), None) => version.clone(),
            (None, _) => copy::UNAVAILABLE.to_owned(),
        };
        let collection = self.pairs(vec![
            (copy::NATIVE_MONITOR, state_words(&health.native.status)),
            (copy::ELECTRON_MAIN, state_words(&health.desktop.status)),
            (
                copy::COLLECTION_TIME,
                format_duration_micros(health.collection_duration_micros),
            ),
            (
                copy::PROCESS_SCAN,
                format!(
                    "{}/{} retained",
                    health.retained_process_count, health.scanned_process_count
                ),
            ),
            (
                copy::INACCESSIBLE,
                health.inaccessible_process_count.to_string(),
            ),
            (copy::SIDECAR, sidecar),
            (copy::RESTARTS, health.restart_count.to_string()),
        ]);
        section.child(
            div()
                .flex()
                .flex_wrap()
                .py_2()
                .child(host.min_w(rems(16.0)))
                .child(collection.min_w(rems(16.0))),
        )
    }

    /// The monitor's own processes, as a tree with their I/O.
    fn process_tree(&self, cx: &mut Context<Self>) -> SettingsSection {
        let section = SettingsSection::new("diagnostics-tree", copy::LIVE_PROCESS_TREE);
        let visible =
            visible_monitor_processes(&self.model.monitor_processes, &self.collapsed_tree);
        if visible.is_empty() {
            return section.child(self.muted(copy::WAITING_NATIVE_MONITOR));
        }
        let mut rows = Vec::new();
        for process in visible {
            let key = process_identity_key(&process);
            let (pid, start) = (process.pid, process.start_time_ms);
            let name = monitor_process_name(&process);
            let collapsed = self.collapsed_tree.contains(&key);
            let mut name_cell = div()
                .flex()
                .items_center()
                .gap_1()
                .pl(rems(process.depth.min(7) as f32 * 0.625));
            if !process.child_pids.is_empty() {
                let words = if collapsed {
                    copy::EXPAND
                } else {
                    copy::COLLAPSE
                };
                let toggled = key.clone();
                name_cell = name_cell.child(
                    IconButton::new(
                        SharedString::from(format!("toggle-tree-{key}")),
                        if collapsed {
                            IconName::ChevronRight
                        } else {
                            IconName::ChevronDown
                        },
                    )
                    .label(words.replace("{name}", &name))
                    .variant(ButtonVariant::GhostMuted)
                    .size(ButtonSize::Xs)
                    .on_click(cx.listener(
                        move |this, _: &ClickEvent, _: &mut Window, cx| {
                            if !this.collapsed_tree.remove(&toggled) {
                                this.collapsed_tree.insert(toggled.clone());
                            }
                            cx.notify();
                        },
                    )),
                );
            }
            let signaled = matches!(
                process.category.as_str(),
                "server-child" | "provider-root" | "terminal-root"
            );
            let mut signals = div().flex().gap_1();
            if signaled {
                for (signal, label) in [("SIGINT", "INT"), ("SIGKILL", "KILL")] {
                    signals = signals.child(
                        self.button(
                            SharedString::from(format!("tree-{signal}-{key}")),
                            label,
                            ButtonVariant::GhostMuted,
                            move |this, cx| {
                                this.act(
                                    DiagnosticsAction::Signal {
                                        pid,
                                        start_time_ms: start,
                                        signal,
                                    },
                                    cx,
                                )
                            },
                            cx,
                        )
                        .disabled(!self.model.can_maintain)
                        .aria_label(copy::SEND_SIGNAL.replace("{signal}", signal)),
                    );
                }
            } else {
                signals = signals.child("-");
            }
            rows.push(vec![
                name_cell.child(name).into_any_element(),
                category_label(&process.category).into_any_element(),
                format!("{:.1}%", process.cpu_percent).into_any_element(),
                format_cpu_time(process.cpu_time_ms / 1_000.0).into_any_element(),
                format_bytes(process.rss_bytes).into_any_element(),
                format_rate(process.io_read_bytes_per_second).into_any_element(),
                format_rate(process.io_write_bytes_per_second).into_any_element(),
                format_bytes(process.io_read_bytes).into_any_element(),
                format!(
                    "{} · {}",
                    format_bytes(process.io_write_bytes),
                    io_semantics_label(&process.io_semantics)
                )
                .into_any_element(),
                pid.to_string().into_any_element(),
                signals.into_any_element(),
            ]);
        }
        section.child(self.table(
            "diagnostics-tree-table",
            &[
                (copy::COLUMN_PROCESS, 12.0),
                (copy::CATEGORY, 6.0),
                (copy::CPU, 3.5),
                (copy::CPU_TIME, 4.5),
                (copy::MEMORY, 5.0),
                (copy::READ_PER_SECOND, 5.0),
                (copy::WRITE_PER_SECOND, 5.0),
                (copy::READ_TOTAL, 5.0),
                (copy::WRITE_TOTAL, 9.0),
                (copy::PID, 4.0),
                (copy::KILL, 6.0),
            ],
            rows,
        ))
    }

    fn history_chart(&self, buckets: &[HistoryBucket]) -> Div {
        let colors = &self.theme.colors;
        let (cpu, reads, writes) = (colors.foreground, colors.info, colors.warning);
        let legend = [
            (copy::CPU_AVERAGE, cpu),
            (copy::IO_READS, reads),
            (copy::IO_WRITES, writes),
        ];
        let max_cpu = buckets
            .iter()
            .map(|bucket| bucket.avg_cpu_percent)
            .fold(1.0_f64, f64::max);
        let max_io = buckets
            .iter()
            .map(|bucket| bucket.io_read_bytes + bucket.io_write_bytes)
            .max()
            .unwrap_or(0)
            .max(1) as f64;
        // `resourceHistoryBarHeight`: nothing for nothing, else at least a sliver.
        let bar = |value: f64, max: f64, least: f64, color: Hsla| {
            let share = if value <= 0.0 {
                0.0
            } else {
                (value / max).max(least)
            };
            div().flex_1().h(relative(share as f32)).bg(color)
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .px_4()
            .py_2()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_4()
                    .text_xs()
                    .text_color(colors.muted_foreground)
                    .children(legend.map(|(words, color)| {
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(div().w(px(12.)).h(px(6.)).bg(color))
                            .child(words)
                    })),
            )
            .child(div().flex().items_end().gap_1().h(rems(8.0)).children(
                buckets.iter().enumerate().map(|(index, bucket)| {
                    let said = format!(
                        "CPU avg {:.1}%\nCPU peak {:.1}%\nRead {}\nWrite {}",
                        bucket.avg_cpu_percent,
                        bucket.max_cpu_percent,
                        format_bytes(bucket.io_read_bytes),
                        format_bytes(bucket.io_write_bytes)
                    );
                    div()
                        .id(("diagnostics-bucket", index))
                        .flex()
                        .flex_1()
                        .items_end()
                        .gap_px()
                        .h_full()
                        .tooltip(move |window, cx| Tooltip::new(said.clone()).build(window, cx))
                        .child(bar(bucket.avg_cpu_percent, max_cpu, 0.02, cpu))
                        .child(bar(bucket.io_read_bytes as f64, max_io, 0.01, reads))
                        .child(bar(bucket.io_write_bytes as f64, max_io, 0.01, writes))
                }),
            ))
    }

    fn live_processes(&self, cx: &mut Context<Self>) -> SettingsSection {
        let data = self.model.processes.as_ref();
        let mut section = SettingsSection::new("diagnostics-processes", copy::LIVE_PROCESSES)
            .header_action(self.refresh_button(
                "diagnostics-refresh-processes",
                copy::REFRESH_PROCESS_DIAGNOSTICS,
                DiagnosticsAction::RefreshProcesses,
                cx,
            ))
            .child(self.stats(vec![
                (
                    copy::CHILD_PROCESSES,
                    data.map(|data| data.process_count.to_string()),
                ),
                (
                    copy::CPU,
                    data.map(|data| format!("{:.1}%", data.total_cpu_percent)),
                ),
                (
                    copy::MEMORY,
                    data.map(|data| format_bytes(data.total_rss_bytes)),
                ),
                (
                    copy::SERVER_PID,
                    data.map(|data| data.server_pid.to_string()),
                ),
            ]));
        if let Some(error) = self
            .model
            .processes_error
            .as_ref()
            .or_else(|| data.and_then(|data| data.error.as_ref()))
        {
            section = section.child(self.error(error));
        }
        let processes = data.map(|data| data.processes.as_slice()).unwrap_or(&[]);
        let visible = visible_server_processes(processes, &self.collapsed_processes);
        if visible.is_empty() {
            return section.child(self.muted(if self.model.processes_loading {
                copy::LOADING_LIVE_PROCESSES
            } else {
                copy::NO_LIVE_PROCESSES
            }));
        }
        let mut rows = Vec::new();
        for process in visible {
            let pid = process.pid;
            let start = process.start_time_ms;
            let name = format_process_name(&process.command);
            let collapsed = self.collapsed_processes.contains(&pid);
            let mut name_cell = div()
                .flex()
                .items_center()
                .gap_1()
                .pl(rems(process.depth as f32 * 0.75));
            if !process.child_pids.is_empty() {
                name_cell = name_cell.child(
                    IconButton::new(
                        SharedString::from(format!("toggle-process-{pid}")),
                        if collapsed {
                            IconName::ChevronRight
                        } else {
                            IconName::ChevronDown
                        },
                    )
                    .label(
                        if collapsed {
                            copy::EXPAND
                        } else {
                            copy::COLLAPSE
                        }
                        .replace("{name}", &name),
                    )
                    .variant(ButtonVariant::GhostMuted)
                    .size(ButtonSize::Xs)
                    .on_click(cx.listener(
                        move |this, _: &ClickEvent, _: &mut Window, cx| {
                            if !this.collapsed_processes.remove(&pid) {
                                this.collapsed_processes.insert(pid);
                            }
                            cx.notify();
                        },
                    )),
                );
            }
            let mut signals = div().flex().gap_1();
            if self.model.can_maintain {
                for (signal, label) in [("SIGINT", "INT"), ("SIGKILL", "KILL")] {
                    signals = signals.child(
                        self.button(
                            SharedString::from(format!("{signal}-{pid}")),
                            label,
                            ButtonVariant::GhostMuted,
                            move |this, cx| {
                                this.act(
                                    DiagnosticsAction::Signal {
                                        pid,
                                        start_time_ms: start,
                                        signal,
                                    },
                                    cx,
                                )
                            },
                            cx,
                        )
                        .aria_label(copy::SEND_SIGNAL.replace("{signal}", signal)),
                    );
                }
            }
            rows.push(vec![
                name_cell.child(name).into_any_element(),
                format!("{:.1}%", process.cpu_percent).into_any_element(),
                format_bytes(process.rss_bytes).into_any_element(),
                process.command.clone().into_any_element(),
                pid.to_string().into_any_element(),
                format_process_type(&process).into_any_element(),
                signals.into_any_element(),
            ]);
        }
        section.child(self.table(
            "diagnostics-process-table",
            &[
                (copy::NAME, 11.0),
                (copy::CPU, 3.5),
                (copy::MEMORY, 5.0),
                (copy::COMMAND, 12.0),
                (copy::PID, 4.0),
                (copy::TYPE, 6.0),
                (copy::KILL, 6.0),
            ],
            rows,
        ))
    }

    fn resource_history(&self, cx: &mut Context<Self>) -> SettingsSection {
        let history = self.model.history.as_ref();
        let mut header = div().flex().items_center().gap_1();
        for (window_ms, _) in RESOURCE_HISTORY_WINDOWS {
            header = header.child(self.button(
                SharedString::from(format!("diagnostics-history-{window_ms}")),
                window_label(window_ms),
                if self.model.history_window_ms == window_ms {
                    ButtonVariant::Secondary
                } else {
                    ButtonVariant::GhostMuted
                },
                move |this, cx| {
                    this.model.history_window_ms = window_ms;
                    this.act(DiagnosticsAction::SetHistoryWindow(window_ms), cx);
                },
                cx,
            ));
        }
        header = header.child(self.refresh_button(
            "diagnostics-refresh-history",
            copy::REFRESH_RESOURCE_HISTORY,
            DiagnosticsAction::RefreshResources,
            cx,
        ));
        let mut section = SettingsSection::new("diagnostics-history", copy::RESOURCE_HISTORY)
            .header_action(header)
            .child(self.stats(vec![
                (
                    copy::CPU_TIME,
                    history.map(|history| format_cpu_time(history.total_cpu_seconds_approx)),
                ),
                (
                    copy::SAMPLES,
                    history.map(|history| history.retained_sample_count.to_string()),
                ),
                (
                    copy::INTERVAL,
                    history.map(|history| {
                        if history.sample_interval_ms == 0.0 {
                            copy::ON_DEMAND.to_owned()
                        } else {
                            format_diagnostics_duration(history.sample_interval_ms)
                        }
                    }),
                ),
                (
                    copy::PROCESSES,
                    history.map(|history| history.top_processes.len().to_string()),
                ),
            ]));
        if let Some(error) = self
            .model
            .history_error
            .as_ref()
            .or_else(|| history.and_then(|history| history.error.as_ref()))
        {
            section = section.child(self.error(error));
        }
        let processes = history
            .map(|history| history.top_processes.as_slice())
            .unwrap_or(&[]);
        if processes.is_empty() {
            return section.child(self.muted(if self.model.history_loading {
                copy::COLLECTING_SAMPLES
            } else {
                copy::NO_RESOURCE_SAMPLES
            }));
        }
        let buckets = history
            .map(|history| history.buckets.as_slice())
            .unwrap_or(&[]);
        section = section.child(self.history_chart(buckets));
        let rows = processes
            .iter()
            .map(|process| {
                let name = format_process_name(&process.command);
                let template = if process.is_server_root {
                    copy::ROOT_PROCESS
                } else {
                    copy::CHILD_PROCESS
                };
                vec![
                    div()
                        .when(!process.is_server_root, |cell| cell.pl_3())
                        .child(template.replace("{name}", &name))
                        .into_any_element(),
                    format_cpu_time(process.cpu_seconds_approx).into_any_element(),
                    format!("{:.1}%", process.current_cpu_percent).into_any_element(),
                    format!("{:.1}%", process.avg_cpu_percent).into_any_element(),
                    format!("{:.1}%", process.max_cpu_percent).into_any_element(),
                    format_bytes(process.max_rss_bytes).into_any_element(),
                    process.command.clone().into_any_element(),
                    process.pid.to_string().into_any_element(),
                ]
            })
            .collect();
        section.child(self.table(
            "diagnostics-history-table",
            &[
                (copy::COLUMN_PROCESS, 12.0),
                (copy::CPU_TIME, 4.5),
                (copy::CURRENT, 3.5),
                (copy::AVERAGE, 3.5),
                (copy::PEAK, 3.5),
                (copy::MAX_MEM, 4.5),
                (copy::COMMAND, 10.0),
                (copy::PID, 3.5),
            ],
            rows,
        ))
    }

    fn warm_data(&self, cx: &mut Context<Self>) -> SettingsSection {
        let header = div()
            .flex()
            .items_center()
            .gap_1()
            .child(self.button(
                "diagnostics-drop-warm",
                copy::DROP_WARM_DATA,
                ButtonVariant::Outline,
                |this, cx| this.act(DiagnosticsAction::DropWarmData, cx),
                cx,
            ))
            .child(self.refresh_button(
                "diagnostics-refresh-warm",
                copy::REFRESH_WARM_DATA,
                DiagnosticsAction::RefreshWarmData,
                cx,
            ));
        let counts = copy::WARM_COUNTS
            .replace("{warm}", &self.model.warm.warm_count.to_string())
            .replace("{total}", &self.model.warm.atom_count.to_string());
        let section = SettingsSection::new("diagnostics-warm", copy::WARM_DATA)
            .header_action(header)
            .child(
                SettingsRow::new("diagnostics-warm-counts", counts)
                    .description(copy::WARM_DATA_DESCRIPTION),
            );
        if self.model.warm.groups.is_empty() {
            return section.child(self.muted(copy::NO_WARM_DATA));
        }
        let rows = self
            .model
            .warm
            .groups
            .iter()
            .map(|group| {
                vec![
                    group.kind.clone().into_any_element(),
                    group.count.to_string().into_any_element(),
                    format_diagnostics_duration(group.oldest_idle_ms).into_any_element(),
                    format_diagnostics_duration(group.next_expiry_ms).into_any_element(),
                ]
            })
            .collect();
        section.child(self.table(
            "diagnostics-warm-table",
            &[
                (copy::KIND, 14.0),
                (copy::COUNT, 4.0),
                (copy::IDLE_COLUMN, 5.0),
                (copy::EXPIRES_IN, 6.0),
            ],
            rows,
        ))
    }

    fn background_activity(&self, cx: &mut Context<Self>) -> SettingsSection {
        let background = &self.model.background;
        let maintain = self.model.can_write_settings;
        let value = if background.mixed {
            String::new()
        } else if background.advanced {
            "advanced".to_owned()
        } else if background.profile.is_empty() {
            "balanced".to_owned()
        } else {
            background.profile.clone()
        };
        let changed = background.mixed || value != "balanced";
        let mut options = vec![
            ("balanced", copy::BALANCED),
            ("performance", copy::PERFORMANCE),
            ("battery-saver", copy::BATTERY_SAVER),
            ("advanced", copy::ADVANCED),
        ];
        if background.mixed {
            options.insert(0, ("", copy::MIXED));
        }
        let profile = Choice::new("diagnostics-background-profile", value.clone())
            .options(options)
            .disabled(!maintain)
            .aria_label(copy::BACKGROUND_PROFILE)
            .on_pick(
                cx.listener(|this, value: &SharedString, _: &mut Window, cx| {
                    if value.as_ref() == "advanced" {
                        this.background_dialog_open = true;
                        cx.notify();
                    } else if !value.is_empty() {
                        this.set_background(
                            &[("backgroundActivityProfile", json!(value.as_ref()))],
                            cx,
                        );
                    }
                }),
            );
        let description = match value.as_str() {
            "performance" => copy::PERFORMANCE_DESCRIPTION.to_owned(),
            "battery-saver" => copy::BATTERY_SAVER_DESCRIPTION.to_owned(),
            "balanced" => copy::BALANCED_DESCRIPTION.to_owned(),
            "advanced" => {
                let policy = match background.profile.as_str() {
                    "performance" => copy::PERFORMANCE,
                    "battery-saver" => copy::BATTERY_SAVER,
                    _ => copy::BALANCED,
                };
                format!("Uses custom intervals. Shared policy: {policy}.")
            }
            _ => copy::BACKGROUND_ACTIVITY_DESCRIPTION.to_owned(),
        };
        let mut control = div().flex().items_center().gap_2().child(profile);
        if maintain && value == "advanced" {
            control = control.child(
                IconButton::new("diagnostics-background-advanced", IconName::Settings)
                    .label(copy::CONFIGURE_ADVANCED)
                    .tooltip(copy::CONFIGURE_ADVANCED)
                    .variant(ButtonVariant::GhostMuted)
                    .size(ButtonSize::Xs)
                    .on_click(cx.listener(|this, _: &ClickEvent, _: &mut Window, cx| {
                        this.background_dialog_open = true;
                        cx.notify();
                    })),
            );
        }
        let mut row = SettingsRow::new(
            "diagnostics-background-row",
            copy::BACKGROUND_ACTIVITY_SETTING,
        )
        .description(description)
        .control(control);
        if changed && maintain {
            let reset = cx.listener(|this, _: &ClickEvent, _: &mut Window, cx| {
                this.change(cx, DiagnosticsModel::reset_background);
            });
            row = row.reset_action(
                SettingResetButton::new("diagnostics-background-reset", copy::RESET_BACKGROUND)
                    .on_click(reset),
            );
        }
        SettingsSection::new("diagnostics-background", copy::BACKGROUND_ACTIVITY).child(row)
    }

    fn background_dialog(&self, cx: &mut Context<Self>) -> Dialog {
        let background = &self.model.background;
        let intervals = [
            (
                "git-fetch",
                copy::GIT_FETCH_INTERVAL,
                copy::GIT_FETCH_DESCRIPTION,
                background.git_fetch_seconds,
                "gitFetchIntervalSeconds",
            ),
            (
                "provider-health",
                copy::PROVIDER_HEALTH_INTERVAL,
                copy::PROVIDER_HEALTH_DESCRIPTION,
                background.provider_health_seconds,
                "providerHealthIntervalSeconds",
            ),
            (
                "active-host",
                copy::HOST_POWER_MONITOR,
                copy::HOST_POWER_DESCRIPTION,
                background.active_host_power_seconds,
                "activeHostPowerIntervalSeconds",
            ),
            (
                "idle-host",
                copy::IDLE_HOST_MONITOR,
                copy::IDLE_HOST_DESCRIPTION,
                background.idle_host_power_seconds,
                "idleHostPowerIntervalSeconds",
            ),
        ];
        let policy = Choice::new("diagnostics-shared-policy", background.profile.clone())
            .options([
                ("balanced", copy::BALANCED),
                ("performance", copy::PERFORMANCE),
                ("battery-saver", copy::BATTERY_SAVER),
            ])
            .aria_label(copy::SHARED_BACKGROUND_POLICY)
            .on_pick(
                cx.listener(|this, value: &SharedString, _: &mut Window, cx| {
                    this.set_background(&[("sharedPolicy", json!(value.as_ref()))], cx);
                }),
            );
        let words = |label: &'static str, description: &'static str| {
            div().flex_1().child(div().text_sm().child(label)).child(
                div()
                    .text_xs()
                    .text_color(self.theme.colors.muted_foreground)
                    .child(description),
            )
        };
        let mut body = div()
            .id("diagnostics-background-body")
            .max_h(px(440.))
            .overflow_y_scroll()
            .px_6()
            .pb_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(words(copy::SHARED_POLICY, copy::SHARED_POLICY_DESCRIPTION))
                    .child(policy),
            );
        for (id, label, description, value, key) in intervals {
            let step = |suffix: &str, sign: &'static str, next: u32, cx: &mut Context<Self>| {
                self.button(
                    SharedString::from(format!("{id}-{suffix}")),
                    sign,
                    ButtonVariant::Outline,
                    move |this, cx| this.set_background(&[(key, json!(next))], cx),
                    cx,
                )
            };
            body = body.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div().flex_1().child(div().text_sm().child(label)).child(
                            div()
                                .text_xs()
                                .text_color(self.theme.colors.muted_foreground)
                                .child(description),
                        ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_xs()
                            .child(step("less", "−", value.saturating_sub(5).max(1), cx))
                            .child(format!("{value} {}", copy::SECONDS))
                            .child(step("more", "+", value.saturating_add(5), cx)),
                    ),
            );
        }
        let pauses = [
            (
                "pauseWhenHostLocked",
                copy::PAUSE_HOST_LOCKED,
                background.pause_when_host_locked,
            ),
            (
                "pauseWhenHostLowPower",
                copy::PAUSE_HOST_LOW_POWER,
                background.pause_when_host_low_power,
            ),
            (
                "pauseWhenClientLowPower",
                copy::PAUSE_CLIENT_LOW_POWER,
                background.pause_when_client_low_power,
            ),
            (
                "pauseWhenOnBattery",
                copy::PAUSE_ON_BATTERY,
                background.pause_when_on_battery,
            ),
        ];
        for (key, label, on) in pauses {
            let toggle = Switch::new(key)
                .checked(on)
                .aria_label(label)
                .on_change(cx.listener(move |this, on: &bool, _: &mut Window, cx| {
                    this.set_background(&[(key, json!(*on))], cx);
                }));
            body = body.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(div().text_sm().child(label))
                    .child(toggle),
            );
        }
        let reset = self.button(
            "diagnostics-background-reset-all",
            copy::RESET_ALL,
            ButtonVariant::Outline,
            |this, cx| this.change(cx, DiagnosticsModel::reset_background),
            cx,
        );
        let done = self.button(
            "diagnostics-background-done",
            copy::DONE,
            ButtonVariant::Default,
            |this, _| this.background_dialog_open = false,
            cx,
        );
        let close = cx.listener(|this, open: &bool, _: &mut Window, cx| {
            if !*open {
                this.background_dialog_open = false;
                cx.notify();
            }
        });
        Dialog::new("diagnostics-background-dialog")
            .open(true)
            .title(copy::CONFIGURE_BACKGROUND)
            .description(copy::BACKGROUND_DIALOG_DESCRIPTION)
            .on_open_change(move |open, window, cx| close(&open, window, cx))
            .child(body)
            .footer(div().flex().justify_end().gap_2().child(reset).child(done))
    }
}

impl DiagnosticsScreen {
    fn kill_dialog(&self, pid: u64, start_time_ms: u64, cx: &mut Context<Self>) -> AlertDialog {
        let close = cx.listener(|this, open: &bool, _: &mut Window, cx| {
            if !*open {
                this.confirm_kill = None;
                cx.notify();
            }
        });
        let confirm = cx.listener(move |this, _: &ClickEvent, _: &mut Window, cx| {
            this.confirm_kill = None;
            this.signal(pid, start_time_ms, "SIGKILL", cx);
            cx.notify();
        });
        AlertDialog::new("diagnostics-kill-dialog")
            .open(true)
            .title(copy::CONFIRM_KILL.replace("{pid}", &pid.to_string()))
            .cancel_label(copy::CANCEL)
            .confirm_label(copy::CONFIRM)
            .destructive(true)
            .on_open_change(move |open, window, cx| close(&open, window, cx))
            .on_confirm(confirm)
    }
}

/// A state the server sends as a word, such as `nominal`, for people.
pub(super) fn state_words(state: &str) -> String {
    let mut characters = state.chars();
    characters
        .next()
        .map(|first| {
            first.to_uppercase().collect::<String>() + &characters.as_str().replace('-', " ")
        })
        .unwrap_or_else(|| copy::UNKNOWN.to_owned())
}

fn boolean_state_label(value: &str, yes: &'static str, no: &'static str) -> String {
    match value {
        "true" => yes.to_owned(),
        "false" => no.to_owned(),
        _ => copy::UNKNOWN.to_owned(),
    }
}

fn window_label(window_ms: i64) -> &'static str {
    match window_ms {
        300_000 => "5m",
        900_000 => "15m",
        1_800_000 => "30m",
        _ => "1h",
    }
}

impl Render for DiagnosticsScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut page = SettingsPageContainer::new("settings-diagnostics-page");
        if let Some(alert) = &self.alert {
            page = page.child(alert.alert(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.alert = None;
                cx.notify();
            })));
        }
        let waiting = self
            .live
            .as_ref()
            .and_then(|_| ServerState::read(cx).notice());
        if let Some(notice) = waiting {
            page = page.child(notice);
        } else if self.model.can_read_diagnostics() {
            page = page
                .child(self.resource_monitor(cx))
                .child(self.host_collection())
                .child(self.process_tree(cx))
                .child(self.live_processes(cx))
                .child(self.resource_history(cx));
            // Warm data is the web client's own cache; this app has none to drop.
            if self.live.is_none() {
                page = page.child(self.warm_data(cx));
            }
            page = page.child(self.background_activity(cx));
        } else {
            let message = match &self.model.access {
                AccessState::Disconnected => copy::CONNECT_ENVIRONMENT.to_owned(),
                AccessState::Checking => copy::CHECKING_ACCESS.to_owned(),
                AccessState::Denied(error) => error.clone(),
                AccessState::Ready => String::new(),
            };
            page = page.child(self.muted(message));
        }
        let mut root = div().relative().size_full().child(
            div()
                .id("settings-diagnostics")
                .size_full()
                .overflow_y_scroll()
                .bg(self.theme.colors.background)
                .text_color(self.theme.colors.foreground)
                .child(page),
        );
        if self.background_dialog_open {
            root = root.child(self.background_dialog(cx));
        }
        if let Some((pid, start_time_ms)) = self.confirm_kill {
            root = root.child(self.kill_dialog(pid, start_time_ms, cx));
        }
        root
    }
}
