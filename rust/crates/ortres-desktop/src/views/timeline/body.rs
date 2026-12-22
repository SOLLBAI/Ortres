//! One thread's timeline, drawn from its state alone.

use std::collections::HashMap;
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
use ortres_client::store::{HistoryMeta, ThreadState, ThreadStatus};

use super::draw::{Painter, WorkLoad, apply_style};
use super::images::Images;
use super::list::{Anchor, Jump, List};
use super::rows::Rows;
use crate::i18n::I18n;
use crate::views::color;
use crate::window_shell::ThemeTokens;

const LEAD_ROW_HEIGHT: f32 = 28.0;

pub type WorkLoads = Arc<Mutex<HashMap<Arc<str>, WorkLoad>>>;

pub fn lock(loads: &WorkLoads) -> MutexGuard<'_, HashMap<Arc<str>, WorkLoad>> {
    loads.lock().unwrap_or_else(PoisonError::into_inner)
}

pub struct Surroundings<'a> {
    pub tokens: &'a ThemeTokens,
    pub i18n: &'a I18n,
    pub images: &'a Images,
    pub markdown: &'a mut CommonMarkCache,
    /// Why the server cannot be reached.
    pub unreachable: Option<&'a str>,
}

/// What the reader asked for in this frame.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Asked {
    pub earlier: bool,
    pub work: Option<Arc<str>>,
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

#[derive(Default)]
pub struct Body {
    pub(super) rows: Rows,
    pub(super) list: List,
    sync: Option<DelayedStatusState<SyncPhase>>,
    work: WorkLoads,
    /// A link this app cannot open, shown until the next click.
    refused_link: Option<String>,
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
    pub fn at(position: Option<Anchor>) -> Self {
        Self {
            list: position.map_or_else(List::default, List::at),
            ..Self::default()
        }
    }

    /// Where the reader is, unless at the end.
    pub fn position(&self) -> Option<Anchor> {
        self.list.anchor().cloned()
    }

    pub fn work_loads(&self) -> WorkLoads {
        Arc::clone(&self.work)
    }

    pub fn show(&mut self, ui: &mut Ui, state: &ThreadState, around: Surroundings<'_>) -> Asked {
        let Surroundings {
            tokens,
            i18n,
            images,
            markdown,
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
        if self.rows.sync(&projection.visible_turn_items, i18n) {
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
            let mut painter = Painter {
                tokens,
                i18n,
                markdown,
                images,
                work: &work,
                asked_work: None,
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
            asked.earlier |= shown.scrolled_up
                && shown.near_start
                && history.has_more
                && !history.loading
                && history.error.is_none();
            self.hold_back_links(ui, links_before);
            if !self.list.follow {
                self.scroll_to_end(ui, area, i18n);
            }
        }
        self.status(ui, state, unreachable, tokens, i18n);
        asked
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
    /// reach the system.
    fn hold_back_links(&mut self, ui: &Ui, from: usize) {
        if ui.input(|input| input.pointer.any_pressed()) {
            self.refused_link = None;
        }
        let refused = &mut self.refused_link;
        ui.output_mut(|output| {
            let mut index = 0;
            output.commands.retain(|command| {
                index += 1;
                match command {
                    OutputCommand::OpenUrl(link) if index > from && !is_web_link(&link.url) => {
                        *refused = Some(link.url.clone());
                        false
                    }
                    _ => true,
                }
            });
        });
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
        let text = if let Some(link) = &self.refused_link {
            let link: String = link.chars().take(120).collect();
            format!("{}: {link}", i18n.t("Unable to open link"))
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
