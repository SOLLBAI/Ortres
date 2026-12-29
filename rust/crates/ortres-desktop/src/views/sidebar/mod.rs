//! The left sidebar: search, pinned threads, projects with their threads and the snoozed shelf,
//! as the web app lays them out. The list is rebuilt only when what it shows can have changed,
//! and only the rows on screen are drawn.

mod commands;
mod groups;
mod list;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod live_test;
mod menu;
mod model;
mod older;
mod rows;
mod snooze;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;

pub(in crate::views) use self::model::children_asking_approval;
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use eframe::egui::{
    Align, Button, Frame, Id, Key, Layout, Modifiers, Panel, RichText, ScrollArea, TextEdit, Ui,
    Vec2,
};
use ortres_client::store::ShellState;
use serde_json::Value;

use super::{Action, ViewContext, color};
use crate::i18n::I18n;
use crate::server::Server;
use crate::unported::{Screen, SettingsSection};
use crate::views::settings::COLLAPSED_PROJECTS;
use commands::{DISPATCH_METHOD, Op, top_of_pinned_order_key};
use list::{Entry, List, Settings, ThreadRow, View, build};
use rows::{ROW_HEIGHT, Tone, muted_text, status_color};

const MINUTE_MS: i64 = 60_000;

/// What one frame draws from.
struct Source {
    shell: Arc<ShellState>,
    config: Option<Arc<Value>>,
    environment_id: String,
    now_ms: i64,
}

/// What the list was built from.
struct Built {
    shell: Arc<ShellState>,
    config: Option<Arc<Value>>,
    minute: i64,
    revision: u64,
    open_thread: Option<String>,
    list: List,
}

/// A thread command the user asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Command {
    op: Op,
    thread_id: String,
}

struct Outcome {
    command: Command,
    error: Option<String>,
}

#[derive(Default)]
struct Asked {
    action: Option<Action>,
    command: Option<Command>,
    /// A folder's scope and projects whose next older page was asked for.
    older: Option<(String, Vec<String>)>,
}

struct Rename {
    thread_id: String,
    original: String,
    text: String,
    focus: bool,
}

pub struct Sidebar {
    query: String,
    highlighted: usize,
    snoozed_expanded: bool,
    /// Bumped by every change above that the list depends on.
    revision: u64,
    built: Option<Built>,
    rename: Option<Rename>,
    confirm: Option<menu::Confirm>,
    older: older::Reads,
    /// Shown above the footer until dismissed or the next command.
    error: Option<String>,
    /// Kept so the list stays the same while the connection is away.
    config: Option<Arc<Value>>,
    environment_id: String,
    outcomes: (Sender<Outcome>, Receiver<Outcome>),
}

impl Default for Sidebar {
    fn default() -> Self {
        Self {
            query: String::new(),
            highlighted: 0,
            snoozed_expanded: false,
            revision: 0,
            built: None,
            rename: None,
            confirm: None,
            older: older::Reads::default(),
            error: None,
            config: None,
            environment_id: String::new(),
            outcomes: channel(),
        }
    }
}

impl Sidebar {
    /// Thread ids in the order the list shows them, as of the last frame.
    pub fn thread_ids(&self) -> impl Iterator<Item = &str> {
        let entries = self.built.iter().flat_map(|built| &built.list.entries);
        entries.filter_map(|entry| match entry {
            Entry::Thread { row, .. } => Some(row.id.as_str()),
            _ => None,
        })
    }

    pub fn show(&mut self, ui: &mut Ui, cx: &ViewContext<'_>) -> Option<Action> {
        let finished = self.finish(cx);
        let footer = Panel::bottom("sidebar-footer")
            .frame(Frame::NONE)
            .show(ui, |ui| self.footer(ui, cx))
            .inner;
        let Some(server) = cx.server else {
            ui.label(muted_text(cx, "Projects"));
            return footer.or(finished);
        };
        if let Some(session) = server.connection.session() {
            if session.environment_id() != self.environment_id {
                session
                    .environment_id()
                    .clone_into(&mut self.environment_id);
                self.built = None;
            }
            if let Some(config) = session.server_config() {
                self.config = Some(config);
            }
        }
        let source = Source {
            shell: server.store.shell(),
            config: self.config.clone(),
            environment_id: self.environment_id.clone(),
            now_ms: server.connection.server_now_ms() as i64,
        };
        // Before the list, so the click that opens a confirmation cannot also dismiss it.
        let confirmed = self.confirm_dialog(ui, cx);
        let mut asked = self.body(ui, cx, &source);
        asked.command = asked.command.or(confirmed);
        if let Some(command) = asked.command {
            self.send(server, ui, cx.i18n, command);
        }
        if let Some((scope, project_ids)) = asked.older {
            self.older.load_page(server, ui.ctx(), &scope, &project_ids);
        }
        if let Some(built) = &self.built {
            self.older.count(server, ui.ctx(), built.list.older_key);
        }
        // Relative times and snooze wakes change without any news from the server.
        let next_minute = MINUTE_MS - source.now_ms.rem_euclid(MINUTE_MS);
        let next_wake = self
            .built
            .as_ref()
            .and_then(|built| built.list.next_wake_ms)
            .map_or(next_minute, |wake| {
                (wake - source.now_ms).clamp(1, next_minute)
            });
        ui.ctx()
            .request_repaint_after(Duration::from_millis(next_wake.unsigned_abs()));
        asked.action.or(footer).or(finished)
    }

    fn footer(&mut self, ui: &mut Ui, cx: &ViewContext<'_>) -> Option<Action> {
        if let Some(error) = &self.error {
            let red = status_color(ui, Tone::Error);
            let mut dismissed = false;
            ui.horizontal_top(|ui| {
                dismissed = ui.small_button("×").clicked();
                ui.add(eframe::egui::Label::new(RichText::new(error).color(red).small()).wrap());
            });
            if dismissed {
                self.error = None;
            }
        }
        let settings = Button::new(cx.i18n.t("Settings"))
            .frame(false)
            .min_size(Vec2::new(ui.available_width(), 24.0));
        ui.with_layout(Layout::top_down_justified(Align::Min), |ui| {
            ui.add(settings)
                .clicked()
                .then_some(Action::Open(Screen::Settings(SettingsSection::Root)))
        })
        .inner
    }

    /// Reads finished commands. Failures stay on screen; an archived open thread closes.
    fn finish(&mut self, cx: &ViewContext<'_>) -> Option<Action> {
        let mut action = None;
        if let Some(server) = cx.server {
            self.older.finish(server);
        }
        while let Ok(Outcome { command, error }) = self.outcomes.1.try_recv() {
            match error {
                Some(error) => self.fail(cx.i18n, command, &error),
                None => {
                    if matches!(command.op, Op::Archive | Op::Delete)
                        && open_thread(cx) == Some(&command.thread_id)
                    {
                        action = Some(Action::Open(Screen::Home));
                    }
                }
            }
        }
        action
    }

    fn fail(&mut self, i18n: &I18n, command: Command, error: &str) {
        self.error = Some(format!("{}: {error}", i18n.t(command.op.failure())));
        // The typed title comes back, so it can be sent again.
        if let Op::Rename { title } = command.op
            && self.rename.is_none()
        {
            self.rename = Some(Rename {
                thread_id: command.thread_id,
                original: String::new(),
                text: title,
                focus: true,
            });
        }
    }

    fn send(&mut self, server: &Server, ui: &Ui, i18n: &I18n, command: Command) {
        self.error = None;
        let Some(session) = server.connection.session() else {
            let reason = ortres_client::connection::RpcError::Disconnected.to_string();
            self.fail(i18n, command, &reason);
            return;
        };
        let payload = command
            .op
            .payload(&uuid::Uuid::new_v4().to_string(), &command.thread_id);
        let outcomes = self.outcomes.0.clone();
        let ctx = ui.ctx().clone();
        server.runtime().spawn(async move {
            let error = session
                .rpc()
                .call(DISPATCH_METHOD, payload)
                .await
                .err()
                .map(|error| error.to_string());
            // The window may be gone by now, and with it anyone to tell.
            let _ = outcomes.send(Outcome { command, error });
            ctx.request_repaint();
        });
    }

    fn refresh(&mut self, cx: &ViewContext<'_>, source: &Source) {
        let minute = source.now_ms.div_euclid(MINUTE_MS);
        let open = open_thread(cx);
        let current = self.built.as_ref().is_some_and(|built| {
            Arc::ptr_eq(&built.shell, &source.shell)
                && built.config.as_ref().map(Arc::as_ptr) == source.config.as_ref().map(Arc::as_ptr)
                && built.minute == minute
                && built.revision == self.revision
                && built.open_thread.as_deref() == open
                && built
                    .list
                    .next_wake_ms
                    .is_none_or(|wake| wake > source.now_ms)
        });
        if current {
            return;
        }
        let collapsed: HashSet<String> = cx
            .preferences
            .strings(COLLAPSED_PROJECTS)
            .map(str::to_owned)
            .collect();
        let view = View {
            collapsed: Some(&collapsed),
            snoozed_expanded: self.snoozed_expanded,
            query: &self.query,
            open_thread: open,
        };
        let list = source
            .shell
            .snapshot
            .as_ref()
            .map(|snapshot| {
                build(
                    snapshot,
                    &source.environment_id,
                    &Settings::read(source.config.as_deref()),
                    &view,
                    source.now_ms,
                    &cx.i18n.t("No project"),
                )
            })
            .unwrap_or_default();
        self.built = Some(Built {
            shell: Arc::clone(&source.shell),
            config: source.config.clone(),
            minute,
            revision: self.revision,
            open_thread: open.map(str::to_owned),
            list,
        });
    }

    /// The search box and the list.
    fn body(&mut self, ui: &mut Ui, cx: &ViewContext<'_>, source: &Source) -> Asked {
        let mut asked = Asked::default();
        let open_highlighted = self.search_box(ui, cx);
        self.refresh(cx, source);
        // Taken so rows can change the sidebar while the list is read.
        let Some(built) = self.built.take() else {
            return asked;
        };
        let entries = &built.list.entries;
        if open_highlighted && let Some(Entry::Thread { row, .. }) = entries.get(self.highlighted) {
            asked.action = Some(open(source, &row.id));
        }
        if let Some(error) = &source.shell.error {
            ui.label(muted_text(cx, &cx.i18n.t(error)));
        }
        if entries.is_empty() {
            if let Some(snapshot) = &source.shell.snapshot {
                let message = if !self.query.trim().is_empty() {
                    Some("No threads found")
                } else {
                    snapshot.projects.is_empty().then_some("No projects yet")
                };
                if let Some(message) = message {
                    ui.vertical_centered(|ui| {
                        ui.label(muted_text(cx, &cx.i18n.t(message)));
                        let no_project = self.query.trim().is_empty();
                        if no_project && ui.button(cx.i18n.t("Add project")).clicked() {
                            // The web app's start page offers it.
                            asked.action = Some(Action::Open(Screen::NewThread));
                        }
                    });
                }
            }
        } else {
            ui.spacing_mut().item_spacing.y = 0.0;
            ScrollArea::vertical().auto_shrink(false).show_rows(
                ui,
                ROW_HEIGHT,
                entries.len(),
                |ui, range| {
                    for index in range {
                        let Some(entry) = entries.get(index) else {
                            continue;
                        };
                        let highlighted =
                            !self.query.trim().is_empty() && index == self.highlighted;
                        self.entry(ui, cx, source, entry, highlighted, &mut asked);
                    }
                },
            );
        }
        self.built = Some(built);
        asked
    }

    /// True when the highlighted result should open.
    fn search_box(&mut self, ui: &mut Ui, cx: &ViewContext<'_>) -> bool {
        let id = Id::unique("sidebar-search");
        let mut open_highlighted = false;
        if ui.memory(|memory| memory.has_focus(id)) {
            let results = self
                .built
                .as_ref()
                .map_or(0, |built| built.list.entries.len());
            ui.input_mut(|input| {
                if input.consume_key(Modifiers::NONE, Key::ArrowDown) {
                    self.highlighted = (self.highlighted + 1).min(results.saturating_sub(1));
                }
                if input.consume_key(Modifiers::NONE, Key::ArrowUp) {
                    self.highlighted = self.highlighted.saturating_sub(1);
                }
                open_highlighted =
                    !self.query.trim().is_empty() && input.consume_key(Modifiers::NONE, Key::Enter);
            });
        }
        let mut changed = false;
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if !self.query.is_empty()
                    && ui
                        .small_button("×")
                        .on_hover_text(cx.i18n.t("Clear thread search"))
                        .clicked()
                {
                    self.query.clear();
                    changed = true;
                }
                let response = ui.add(
                    TextEdit::singleline(&mut self.query)
                        .id(id)
                        .hint_text(cx.i18n.in_context("search field placeholder", "Search"))
                        .desired_width(f32::INFINITY),
                );
                changed |= response.changed();
                if response.lost_focus() && ui.input(|input| input.key_pressed(Key::Escape)) {
                    self.query.clear();
                    changed = true;
                }
            });
        });
        ui.add_space(4.0);
        if changed {
            self.highlighted = 0;
            self.revision += 1;
        }
        open_highlighted
    }

    fn start_rename(&mut self, row: &ThreadRow) {
        self.rename = Some(Rename {
            thread_id: row.id.clone(),
            original: row.title.clone(),
            text: row.title.clone(),
            focus: true,
        });
    }

    fn finish_rename(&mut self, cx: &ViewContext<'_>, commit: bool, asked: &mut Asked) {
        let Some(rename) = self.rename.take().filter(|_| commit) else {
            return;
        };
        let title = ortres_client::search_ranking::js_trim(&rename.text);
        if title.is_empty() {
            self.error = Some(cx.i18n.t("Thread title cannot be empty"));
        } else if title != rename.original {
            asked.command = Some(Command {
                op: Op::Rename {
                    title: title.to_owned(),
                },
                thread_id: rename.thread_id,
            });
        }
    }
}

fn open_thread<'a>(cx: &ViewContext<'a>) -> Option<&'a str> {
    match cx.screen {
        Screen::Thread { thread_id, .. } => Some(thread_id),
        _ => None,
    }
}

fn open(source: &Source, thread_id: &str) -> Action {
    Action::Open(Screen::Thread {
        environment_id: source.environment_id.clone(),
        thread_id: thread_id.to_owned(),
    })
}

fn pin_command(source: &Source, row: &ThreadRow) -> Command {
    let op = if row.pinned {
        Op::Unpin
    } else {
        Op::Pin {
            order_key: source
                .shell
                .snapshot
                .as_ref()
                .and_then(|snapshot| top_of_pinned_order_key(&snapshot.threads)),
        }
    };
    Command {
        op,
        thread_id: row.id.clone(),
    }
}
