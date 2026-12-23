//! What a turn or the whole thread changed, file by file (`DiffPanel.tsx` in the web app). It
//! takes the place of the conversation until the reader closes it.

mod load;
mod patch;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
pub(super) mod turns;
mod viewer;

use std::collections::HashMap;
use std::sync::Arc;

use eframe::egui::{
    Align, Button, ComboBox, Key, Label, Layout, Modifiers, Popup, RichText, Role, Ui, WidgetInfo,
};
use jiff::Timestamp;
use ortres_client::connection::{ConnectionStatus, Session};
use ortres_client::pull_request_diff_fold::DiffFoldGroup;
use ortres_client::store::{OpenThread, Rows, ThreadProjection, ThreadState, ThreadStatus};

use self::load::{Load, Target};
use self::turns::Turn;
pub(super) use self::viewer::ADDED;
use self::viewer::{Viewer, fold_all};
use super::clock::Clock;
use super::settings::{ClientSettings, Flag};
use super::{Action, ViewContext, color};
use crate::i18n::{I18n, msg};
use crate::window_shell::ThemeTokens;

const SMALL_TEXT: f32 = 12.0;

const FILES_COLLAPSED: Flag = Flag {
    key: "diffFilesCollapsed",
    default: true,
};
const IGNORE_WHITESPACE: Flag = Flag {
    key: "diffIgnoreWhitespace",
    default: true,
};

/// Whose changes to show.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum Selection {
    /// Every turn's together.
    #[default]
    Thread,
    /// Those of the turn of this run.
    Turn(String),
}

/// The turns read last and the rows they came from.
#[derive(Default)]
struct Turns {
    source: Option<(Rows, Rows)>,
    list: Vec<Turn>,
}

impl Turns {
    fn follow(&mut self, projection: &ThreadProjection) {
        let (checkpoints, scopes) = (&projection.checkpoints, &projection.checkpoint_scopes);
        let is_same = self.source.as_ref().is_some_and(|(held, held_scopes)| {
            Arc::ptr_eq(held, checkpoints) && Arc::ptr_eq(held_scopes, scopes)
        });
        if !is_same {
            self.list = turns::turns(checkpoints, scopes);
            self.source = Some((Arc::clone(checkpoints), Arc::clone(scopes)));
        }
    }
}

/// Why the diff could not be had, and with which connection that was tried.
struct Failure {
    target: Target,
    session: Arc<Session>,
    error: String,
}

/// The view of one thread, all of it that does not need the server.
#[derive(Default)]
struct Panel {
    selection: Selection,
    turns: Turns,
    /// Set once the reader chose for this view.
    ignore_whitespace: Option<bool>,
    folds: HashMap<Selection, DiffFoldGroup>,
    viewer: Viewer,
    /// What the viewer shows.
    shown: Option<Target>,
    /// A text field had the keyboard in the last frame.
    is_typing: bool,
}

/// What stands between the reader and the diff they asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wait<'a> {
    Loading,
    Failed(&'a str),
    /// The server cannot be asked.
    Offline(&'a str),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Asked {
    close: bool,
    retry: bool,
}

struct Open {
    thread_id: String,
    thread: Option<OpenThread>,
    panel: Panel,
    load: Option<Load>,
    failure: Option<Failure>,
}

#[derive(Default)]
pub struct Changes {
    open: Option<Open>,
}

impl Changes {
    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }

    pub fn open(&mut self, thread_id: &str, selection: Selection) {
        if let Some(open) = &mut self.open
            && open.thread_id == thread_id
        {
            open.panel.selection = selection;
            return;
        }
        self.open = Some(Open {
            thread_id: thread_id.to_owned(),
            thread: None,
            panel: Panel {
                selection,
                ..Panel::default()
            },
            load: None,
            failure: None,
        });
    }

    /// Frees the diff and stops what is still on its way.
    pub fn close(&mut self) {
        self.open = None;
    }

    /// Lets go of what a closed window does not need; the next one loads it again.
    pub fn detach(&mut self) {
        if let Some(open) = &mut self.open {
            open.thread = None;
            open.load = None;
            open.failure = None;
            open.panel.turns = Turns::default();
            open.panel.shown = None;
            open.panel.viewer.clear();
        }
    }

    pub fn show(&mut self, ui: &mut Ui, cx: &ViewContext<'_>) -> Option<Action> {
        let open = self.open.as_mut()?;
        let state = cx.server.map(|server| {
            open.thread
                .get_or_insert_with(|| server.store.open_thread(&open.thread_id))
                .state()
        });
        let state = state.unwrap_or_default();
        let wanted = open.panel.follow(&state, cx.preferences);
        open.fetch(ui, cx, wanted);
        let reason = match cx.server.map(|server| server.connection.status()) {
            None | Some(ConnectionStatus::Disconnected) => Some(msg("Not connected").to_owned()),
            Some(
                ConnectionStatus::Offline { reason, .. }
                | ConnectionStatus::AuthenticationNeeded { reason },
            ) => Some(reason),
            Some(ConnectionStatus::Connected | ConnectionStatus::Connecting { .. }) => None,
        };
        let wait = match (&open.failure, &reason, &state.error) {
            (_, Some(reason), _) => Wait::Offline(reason),
            (Some(failure), None, _) => Wait::Failed(&failure.error),
            (None, None, Some(error)) if state.projection.is_none() => Wait::Offline(error),
            _ => Wait::Loading,
        };
        let asked = open.panel.show(ui, cx, &state, wait);
        if asked.retry {
            open.failure = None;
            ui.ctx().request_repaint();
        }
        asked.close.then_some(Action::ToggleChanges)
    }
}

impl Open {
    /// Takes what has arrived and asks for what is missing.
    fn fetch(&mut self, ui: &Ui, cx: &ViewContext<'_>, wanted: Option<Target>) {
        let Some(wanted) = wanted else {
            self.load = None;
            self.failure = None;
            return;
        };
        if self.load.as_ref().is_some_and(|load| load.target != wanted) {
            self.load = None;
        }
        if let Some(answer) = self.load.as_ref().and_then(Load::take)
            && let Some(load) = self.load.take()
        {
            match answer {
                Ok(document) => self.panel.receive(load.target.clone(), document),
                Err(error) => {
                    self.failure = Some(Failure {
                        target: load.target.clone(),
                        session: Arc::clone(&load.session),
                        error,
                    });
                }
            }
        }
        let session = cx.server.and_then(|server| server.connection.session());
        // Another connection may answer what the last one could not.
        let still_fails = |failure: &Failure| {
            failure.target == wanted
                && session
                    .as_ref()
                    .is_none_or(|session| Arc::ptr_eq(session, &failure.session))
        };
        if !self.failure.as_ref().is_some_and(still_fails) {
            self.failure = None;
        }
        if self.panel.shown.as_ref() == Some(&wanted)
            || self.load.is_some()
            || self.failure.is_some()
        {
            return;
        }
        if let (Some(server), Some(session)) = (cx.server, session) {
            let ctx = ui.ctx();
            self.load = Some(Load::start(server, session, ctx, &self.thread_id, wanted));
        }
    }
}

impl Panel {
    /// Follows the thread and returns the diff the reader wants to see.
    fn follow(&mut self, state: &ThreadState, preferences: &ClientSettings) -> Option<Target> {
        self.turns.follow(state.projection.as_ref()?);
        let ignore_whitespace = self
            .ignore_whitespace
            .unwrap_or_else(|| preferences.flag(IGNORE_WHITESPACE));
        let target = Target::of(&self.selection, &self.turns.list, ignore_whitespace);
        match &target {
            Some(target) => self.selection.clone_from(&target.selection),
            // Every turn was taken back.
            None => self.shown = None,
        }
        // While a newer version of what shows is on its way, the older one stays.
        let is_other = |shown: &Target| shown.selection != self.selection;
        if self.shown.as_ref().is_none_or(is_other) {
            self.shown = None;
            self.viewer.clear();
        }
        let is_collapsed = preferences.flag(FILES_COLLAPSED);
        self.folds.entry(self.selection.clone()).or_insert_with(|| {
            let mut folds = DiffFoldGroup::default();
            fold_all(&mut folds, is_collapsed);
            folds
        });
        target
    }

    fn receive(&mut self, target: Target, document: patch::Document) {
        let folds = self.folds.entry(target.selection.clone()).or_default();
        if self.shown.is_some() {
            self.viewer.replace(document, folds);
        } else {
            self.viewer.open(document);
            self.viewer.place(folds);
        }
        self.shown = Some(target);
    }

    fn show(
        &mut self,
        ui: &mut Ui,
        cx: &ViewContext<'_>,
        state: &ThreadState,
        wait: Wait<'_>,
    ) -> Asked {
        let mut asked = Asked::default();
        // Escape first closes an open list or leaves a field, which egui has done by now.
        let was_typing = std::mem::replace(&mut self.is_typing, ui.ctx().text_edit_focused());
        if !was_typing
            && !Popup::is_any_open(ui.ctx())
            && ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape))
        {
            asked.close = true;
        }
        asked.close |= self.toolbar(ui, cx);
        self.options(ui, cx);
        ui.separator();
        let notice = |ui: &mut Ui, text: &str| {
            ui.centered_and_justified(|ui| {
                ui.label(RichText::new(text).color(color(cx.tokens.muted)));
            });
        };
        if state.status == ThreadStatus::Deleted {
            notice(ui, &cx.i18n.t("This thread is no longer available."));
            return asked;
        }
        if state.projection.is_some() && self.turns.list.is_empty() {
            notice(ui, &cx.i18n.t("No completed turns yet."));
            return asked;
        }
        let Some(document) = self.viewer.document() else {
            match wait {
                Wait::Loading => notice(ui, &cx.i18n.t("Loading checkpoint diff...")),
                Wait::Offline(reason) => notice(ui, &cx.i18n.t(reason)),
                Wait::Failed(error) => asked.retry = failed(ui, cx.i18n, cx.tokens, error),
            }
            return asked;
        };
        if let Wait::Failed(error) = wait {
            asked.retry = failed(ui, cx.i18n, cx.tokens, error);
        }
        let small = |text: &str| {
            let text = RichText::new(cx.i18n.t(text)).size(SMALL_TEXT);
            Label::new(text.color(color(cx.tokens.muted))).wrap()
        };
        if document.truncated {
            ui.add(small(msg(
                "This preview exceeds the size limit. Changes shown are incomplete.",
            )));
        }
        if document.raw {
            ui.add(small(msg("Unsupported diff format. Showing raw patch.")));
        }
        if document.files.is_empty() {
            let text = if self.turn().is_some_and(|turn| turn.missing) {
                msg("Turn diffs are unavailable because this project is not a git repository.")
            } else {
                msg("No net changes in this selection.")
            };
            notice(ui, &cx.i18n.t(text));
            return asked;
        }
        if let Some(folds) = self.folds.get_mut(&self.selection) {
            self.viewer.show(ui, cx.tokens, cx.i18n, folds);
        }
        asked
    }

    /// The selected turn; the latest one for the whole thread.
    fn turn(&self) -> Option<&Turn> {
        match &self.selection {
            Selection::Thread => self.turns.list.first(),
            Selection::Turn(run) => self.turns.list.iter().find(|turn| turn.run == *run),
        }
    }

    fn name(&self, selection: &Selection, i18n: &I18n) -> String {
        let Selection::Turn(run) = selection else {
            return i18n.t("Thread");
        };
        match self.turns.list.iter().position(|turn| turn.run == *run) {
            Some(0) => i18n.t("Latest turn"),
            Some(index) => turn_label(&self.turns.list[index], i18n),
            None => String::new(),
        }
    }

    /// What is shown and how much it changed. Returns whether the reader closed the view.
    fn toolbar(&mut self, ui: &mut Ui, cx: &ViewContext<'_>) -> bool {
        ui.horizontal(|ui| {
            let name = self.name(&self.selection, cx.i18n);
            let mut picked = None;
            let list = ComboBox::from_id_salt("changes-scope")
                .selected_text(&name)
                .show_ui(ui, |ui| {
                    let clock = Clock::new(cx.preferences);
                    let now = Timestamp::now().as_millisecond();
                    let whole = self.selection == Selection::Thread;
                    let label = self.name(&Selection::Thread, cx.i18n);
                    if ui.selectable_label(whole, label).clicked() {
                        picked = Some(Selection::Thread);
                    }
                    for turn in &self.turns.list {
                        let selection = Selection::Turn(turn.run.clone());
                        let mut label = self.name(&selection, cx.i18n);
                        if let Some(at) = turn.finished {
                            label = format!("{label} · {}", clock.day_aware(at, now, cx.i18n));
                        }
                        if ui
                            .selectable_label(self.selection == selection, label)
                            .clicked()
                        {
                            picked = Some(selection);
                        }
                    }
                });
            list.response.widget_info(|| {
                let label = cx
                    .i18n
                    .with("Diff scope: {scope}", &[("scope", name.as_str())]);
                WidgetInfo::labeled(Role::ComboBox, ui.is_enabled(), label)
            });
            if let Some(picked) = picked {
                self.selection = picked;
                ui.ctx().request_repaint();
            }
            if let Some(document) = self.viewer.document() {
                let count = |ui: &mut Ui, sign: &str, count: u64, tint| {
                    if count > 0 {
                        let count = RichText::new(format!("{sign}{count}")).size(SMALL_TEXT);
                        ui.label(count.color(tint));
                    }
                };
                count(ui, "+", document.added, ADDED);
                let removed = ui.visuals().error_fg_color;
                count(ui, "−", document.removed, removed);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.button(cx.i18n.t("Close")).clicked()
            })
            .inner
        })
        .inner
    }

    fn options(&mut self, ui: &mut Ui, cx: &ViewContext<'_>) {
        ui.horizontal_wrapped(|ui| {
            let small = |text: &str| RichText::new(cx.i18n.t(text)).size(SMALL_TEXT);
            let has_files = self
                .viewer
                .document()
                .is_some_and(|document| !document.raw && !document.files.is_empty());
            let folds = self.folds.get_mut(&self.selection);
            if let Some(folds) = folds.filter(|_| has_files) {
                let fold = !self.viewer.all_folded();
                let label = if fold {
                    small(msg("Collapse all files"))
                } else {
                    small(msg("Expand all files"))
                };
                if ui.add(Button::new(label)).clicked() {
                    fold_all(folds, fold);
                    self.viewer.refold(folds);
                }
            }
            let hidden = self
                .ignore_whitespace
                .unwrap_or_else(|| cx.preferences.flag(IGNORE_WHITESPACE));
            if ui
                .selectable_label(hidden, small(msg("Hide whitespace changes")))
                .clicked()
            {
                self.ignore_whitespace = Some(!hidden);
                ui.ctx().request_repaint();
            }
        });
    }
}

fn turn_label(turn: &Turn, i18n: &I18n) -> String {
    i18n.with("Turn {count}", &[("count", &turn.count.to_string())])
}

/// Says what went wrong. Returns whether the reader wants to try again.
fn failed(ui: &mut Ui, i18n: &I18n, tokens: &ThemeTokens, error: &str) -> bool {
    ui.horizontal_wrapped(|ui| {
        let title = RichText::new(i18n.t("Couldn't load this diff.")).size(SMALL_TEXT);
        ui.label(title.color(ui.visuals().error_fg_color));
        let error = RichText::new(i18n.t(error)).size(SMALL_TEXT);
        ui.label(error.color(color(tokens.muted)));
        ui.button(i18n.t("Retry")).clicked()
    })
    .inner
}
