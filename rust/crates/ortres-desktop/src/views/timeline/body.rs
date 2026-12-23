//! One thread's timeline, drawn from its state alone.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use eframe::egui::{
    Align, Align2, Button, Frame, Key, Label, Layout, Margin, Modifiers, OutputCommand, Rect,
    RichText, Stroke, Ui, UiBuilder, vec2,
};
use egui_commonmark::CommonMarkCache;
use ortres_client::delayed_status::{
    DelayedStatusInput, DelayedStatusState, delayed_status_deadline, shown_delayed_status,
    step_delayed_status,
};
use ortres_client::store::{HistoryMeta, Row, ThreadState, ThreadStatus};
use ortres_client::timeline::ToolCallVisibility;
use ortres_shared::markdown_file_links::{FilePosition, resolve_markdown_file_link};

use super::draw::{Painter, WorkLoad, apply_style};
use super::images::Images;
use super::list::{Anchor, Jump, List};
use super::rows::{RowKey, Rows};
use super::tool_detail::{Fetch, Fetched};
use super::tool_groups::entry_key;
use crate::i18n::I18n;
use crate::views::clock::Clock;
use crate::views::color;
use crate::window_shell::ThemeTokens;

const LEAD_ROW_HEIGHT: f32 = 28.0;

/// What went wrong with the link the reader clicked last.
pub type Problem = Arc<Mutex<Option<String>>>;

pub type WorkLoads = Arc<Mutex<HashMap<Arc<str>, WorkLoad>>>;

/// What the server sent of the steps the reader opened.
pub type Details = Arc<Mutex<HashMap<Fetch, Fetched>>>;

pub fn lock<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

pub struct Surroundings<'a> {
    pub tokens: &'a ThemeTokens,
    pub i18n: &'a I18n,
    pub images: &'a Images,
    pub markdown: &'a mut CommonMarkCache,
    pub visibility: ToolCallVisibility,
    pub clock: &'a Clock,
    pub now_ms: i64,
    /// The folder links in messages start from.
    pub workspace: Option<&'a str>,
    /// The threads the server has.
    pub threads: Option<&'a Arc<Vec<Row>>>,
    /// Why the server cannot be reached.
    pub unreachable: Option<&'a str>,
}

/// What the reader asked for in this frame.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Asked {
    pub earlier: bool,
    pub work: Vec<Arc<str>>,
    pub file: Option<FilePosition>,
    pub details: Vec<Fetch>,
    /// The thread to go to.
    pub thread: Option<String>,
    /// The run whose changes to show.
    pub changes: Option<String>,
}

/// `ThreadSyncPhase`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SyncPhase {
    Loading,
    Syncing,
    Failed,
}

impl SyncPhase {
    /// `resolveThreadSyncPhase`
    fn of(state: &ThreadState) -> Option<Self> {
        match state.status {
            ThreadStatus::Deleted | ThreadStatus::Live => None,
            _ if state.projection.is_none() => Some(Self::Loading),
            _ if state.error.is_some() => Some(Self::Failed),
            _ => Some(Self::Syncing),
        }
    }

    /// `threadSyncLabel`
    fn label(self) -> &'static str {
        match self {
            Self::Loading => "Loading messages...",
            Self::Syncing => "Syncing messages...",
            Self::Failed => "Could not sync messages",
        }
    }
}

/// Where the reader left a thread.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Place {
    /// `None` at the end.
    pub anchor: Option<Anchor>,
    /// The folds they opened.
    pub expanded: HashSet<String>,
}

#[derive(Default)]
pub struct Body {
    pub(super) rows: Rows,
    pub(super) list: List,
    sync: Option<DelayedStatusState<SyncPhase>>,
    work: WorkLoads,
    details: Details,
    /// Why a link did not open, shown until the next click.
    problem: Problem,
}

fn is_web_link(url: &str) -> bool {
    ["https://", "http://", "mailto:"].iter().any(|scheme| {
        url.get(..scheme.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(scheme))
    })
}

fn notice(ui: &mut Ui, tokens: &ThemeTokens, text: &str) {
    ui.centered_and_justified(|ui| {
        ui.label(RichText::new(text).color(color(tokens.muted)));
    });
}

impl Body {
    /// Opens as the reader left it.
    pub fn at(place: Place) -> Self {
        Self {
            list: place.anchor.map_or_else(List::default, List::at),
            rows: Rows::with_expanded(place.expanded),
            ..Self::default()
        }
    }

    pub fn place(&self) -> Place {
        Place {
            anchor: self.list.anchor().cloned(),
            expanded: self.rows.expanded().clone(),
        }
    }

    pub fn problem(&self) -> Problem {
        Arc::clone(&self.problem)
    }

    pub fn work_loads(&self) -> WorkLoads {
        Arc::clone(&self.work)
    }

    pub fn details(&self) -> Details {
        Arc::clone(&self.details)
    }

    pub fn show(&mut self, ui: &mut Ui, state: &ThreadState, around: Surroundings<'_>) -> Asked {
        let Surroundings {
            tokens,
            i18n,
            images,
            markdown,
            visibility,
            clock,
            now_ms,
            workspace,
            threads,
            unreachable,
        } = around;
        if state.status == ThreadStatus::Deleted {
            notice(ui, tokens, &i18n.t("This thread is no longer available."));
            return Asked::default();
        }
        let Some(projection) = &state.projection else {
            let failure = state.error.as_deref().or(unreachable);
            notice(
                ui,
                tokens,
                &i18n.t(failure.unwrap_or(SyncPhase::Loading.label())),
            );
            return Asked::default();
        };
        self.rows.follow_threads(threads);
        if self.rows.sync(projection, visibility, workspace, i18n) {
            self.list.rows_changed();
        }
        let history = &state.history;
        let mut asked = Asked::default();
        if self.rows.items.is_empty() && !history.has_more {
            notice(
                ui,
                tokens,
                &i18n.t("Send a message to start the conversation."),
            );
        } else {
            let area = ui.available_rect_before_wrap();
            let links_before = ui.output(|output| output.commands.len());
            let work = lock(&self.work).clone();
            let fetched = lock(&self.details).clone();
            let mut painter = Painter {
                tokens,
                i18n,
                markdown,
                images,
                work: &work,
                clock,
                now_ms,
                asked_work: Vec::new(),
                toggled: None,
                fetched: &fetched,
                asked_details: Vec::new(),
                toggled_step: None,
                opened_thread: None,
                opened_changes: None,
            };
            self.read_keys(ui);
            let list = &mut self.list;
            let rows = &mut self.rows;
            let shown = ui
                .scope(|ui| {
                    apply_style(ui, tokens);
                    list.show(
                        ui,
                        rows,
                        lead_height(history),
                        |ui| asked.earlier = lead(ui, history, tokens, i18n),
                        &mut |ui, row| painter.row(ui, row),
                    )
                })
                .inner;
            asked.work = painter.asked_work;
            asked.details = painter.asked_details;
            asked.thread = painter.opened_thread;
            asked.changes = painter.opened_changes;
            if let Some((key, name)) = painter.toggled_step {
                // What a closed step loaded is let go of, and one that failed can be tried again.
                lock(&self.details).retain(|fetch, _| entry_key(&fetch.item) != name);
                self.rows.toggle(&name);
                self.keep_in_place(key);
                ui.ctx().request_repaint();
            }
            if let Some((key, fold)) = painter.toggled {
                if !fold.expanded {
                    let loads = lock(&self.work);
                    let unasked = |item: &&Arc<str>| !loads.contains_key(&**item);
                    asked
                        .work
                        .extend(fold.deferred.iter().filter(unasked).cloned());
                }
                self.rows.toggle(&fold.key);
                self.keep_in_place(key);
                ui.ctx().request_repaint();
            }
            asked.earlier |= shown.scrolled_up
                && shown.near_start
                && history.has_more
                && !history.loading
                && history.error.is_none();
            asked.file = self.hold_back_links(ui, links_before, workspace, i18n);
            if !self.list.follow {
                self.scroll_to_end(ui, area, i18n);
            }
        }
        self.status(ui, state, unreachable, tokens, i18n);
        asked
    }

    /// Holds the row the reader clicked, unless it is at the end of a turn that still works.
    fn keep_in_place(&mut self, key: RowKey) {
        let index = self.rows.position(&key, 0);
        if let Some(index) = index.filter(|_| !(self.list.follow && self.rows.is_working())) {
            self.list.hold(key, index);
        }
    }

    /// Scrolls with the keyboard while no field has it.
    fn read_keys(&mut self, ui: &Ui) {
        if ui.memory(|memory| memory.focused().is_some()) {
            return;
        }
        for (key, jump) in [
            (Key::PageUp, Jump::PageUp),
            (Key::PageDown, Jump::PageDown),
            (Key::Home, Jump::Start),
            (Key::End, Jump::End),
        ] {
            if ui.input_mut(|input| input.consume_key(Modifiers::NONE, key)) {
                self.list.jump(jump);
            }
        }
    }

    /// A message can link anything, such as a program on this computer; only web and mail links
    /// reach the system. Returns the file another link names.
    fn hold_back_links(
        &mut self,
        ui: &Ui,
        from: usize,
        workspace: Option<&str>,
        i18n: &I18n,
    ) -> Option<FilePosition> {
        let mut problem = lock(&self.problem);
        if ui.input(|input| input.pointer.any_pressed()) {
            *problem = None;
        }
        let mut file = None;
        ui.output_mut(|output| {
            let mut index = 0;
            output.commands.retain(|command| {
                index += 1;
                match command {
                    OutputCommand::OpenUrl(link) if index > from && !is_web_link(&link.url) => {
                        file = resolve_markdown_file_link(&link.url, workspace);
                        if file.is_none() {
                            let url: String = link.url.chars().take(120).collect();
                            *problem = Some(format!("{}: {url}", i18n.t("Unable to open link")));
                        }
                        false
                    }
                    _ => true,
                }
            });
        });
        file
    }

    fn scroll_to_end(&mut self, ui: &mut Ui, area: Rect, i18n: &I18n) {
        let size = vec2(110.0, 26.0);
        let at = Align2::CENTER_BOTTOM.align_size_within_rect(size, area.shrink(10.0));
        let button = Button::new(i18n.t("Scroll to end")).corner_radius(13);
        if ui
            .new_child(UiBuilder::new().id_salt("end").max_rect(at))
            .add_sized(size, button)
            .clicked()
        {
            self.list.jump(Jump::End);
            ui.ctx().request_repaint();
        }
    }

    /// Says why the rows may be out of date, once that lasts long enough to matter.
    fn status(
        &mut self,
        ui: &mut Ui,
        state: &ThreadState,
        unreachable: Option<&str>,
        tokens: &ThemeTokens,
        i18n: &I18n,
    ) {
        let now = ui.input(|input| (input.time * 1_000.0) as i64);
        let deadline = |state: &DelayedStatusState<SyncPhase>| delayed_status_deadline(state);
        let next = step_delayed_status(
            self.sync.as_ref(),
            DelayedStatusInput {
                key: String::new(),
                value: SyncPhase::of(state).filter(|_| unreachable.is_none()),
                deadline_passed: self
                    .sync
                    .as_ref()
                    .and_then(deadline)
                    .is_some_and(|deadline| deadline <= now),
                show_delay_ms: None,
            },
            || now,
        );
        if let Some(wait) = deadline(&next)
            .map(|deadline| deadline - now)
            .filter(|wait| *wait > 0)
        {
            let wait = Duration::from_millis(wait.unsigned_abs() + 1);
            ui.ctx().request_repaint_after(wait);
        }
        let phase = shown_delayed_status(&next, "").copied();
        self.sync = Some(next);
        let problem = lock(&self.problem).clone();
        let text = if let Some(problem) = problem {
            problem
        } else if let Some(reason) = unreachable {
            i18n.t(reason)
        } else if let Some(phase) = phase {
            let label = i18n.t(phase.label());
            match state
                .error
                .as_deref()
                .filter(|_| phase == SyncPhase::Failed)
            {
                Some(error) => format!("{label}: {}", i18n.t(error)),
                None => label,
            }
        } else {
            return;
        };
        let area = ui.min_rect().intersect(ui.clip_rect());
        let at = Rect::from_min_size(area.min, vec2(area.width(), 28.0));
        let mut strip = ui.new_child(
            UiBuilder::new()
                .id_salt("status")
                .max_rect(at)
                .layout(Layout::top_down(Align::Center)),
        );
        Frame::new()
            .fill(color(tokens.card))
            .stroke(Stroke::new(1.0, color(tokens.border)))
            .corner_radius(8)
            .inner_margin(Margin::symmetric(10, 4))
            .show(&mut strip, |ui| {
                let text = RichText::new(text).size(12.0).color(color(tokens.muted));
                ui.add(Label::new(text).truncate());
            });
    }
}

fn lead_height(history: &HistoryMeta) -> f32 {
    let rows = u8::from(history.has_more) + u8::from(history.error.is_some());
    f32::from(rows) * LEAD_ROW_HEIGHT
}

/// `TimelineHistoryControl`. Returns whether the reader asked for earlier turns.
fn lead(ui: &mut Ui, history: &HistoryMeta, tokens: &ThemeTokens, i18n: &I18n) -> bool {
    let small = |text: String| RichText::new(text).size(12.0).color(color(tokens.muted));
    let size = vec2(ui.available_width(), LEAD_ROW_HEIGHT);
    ui.spacing_mut().item_spacing.y = 0.0;
    let mut asked = false;
    if history.has_more {
        let label = if history.loading {
            "Loading earlier turns…"
        } else {
            "Load earlier turns"
        };
        let button = Button::new(small(i18n.t(label)))
            .frame(false)
            .min_size(size);
        asked = ui.add_enabled(!history.loading, button).clicked();
    }
    if let Some(error) = &history.error {
        ui.add_sized(size, Label::new(small(i18n.t(error))).truncate());
    }
    asked
}
