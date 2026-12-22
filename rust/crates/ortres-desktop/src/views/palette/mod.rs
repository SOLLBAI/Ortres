//! The command palette: a centered overlay that searches threads, projects, commands and, on the
//! server, message text.

mod items;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod live_tests;
pub(super) mod rows;
mod search;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;

use std::sync::Arc;
use std::sync::mpsc;
use std::time::{SystemTime, UNIX_EPOCH};

use eframe::egui::{
    self, Align, Align2, Event, Frame, Id, Key, Label, Layout, Margin, Modal, RichText, ScrollArea,
    Sense, TextEdit, Ui, UiBuilder,
};
use ortres_client::store::{Row, ShellSnapshot};
use serde_json::json;

use self::items::{Corpus, Group, Item, Sources};
use self::search::{Flight, METHOD, MessageSearch, parse_matches};
use super::{Action, ViewContext, color};
use crate::server::Server;
use crate::shortcuts::{Shortcuts, WhenContext};

const WIDTH: f32 = 560.0;
const LIST_HEIGHT: f32 = 380.0;

fn input_id() -> Id {
    Id::unique("command-palette-input")
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |now| i64::try_from(now.as_millis()).unwrap_or(i64::MAX))
}

/// What the corpus was built from, so it is rebuilt only when that changes.
struct CorpusKey {
    projects: Option<Arc<Vec<Row>>>,
    threads: Option<Arc<Vec<Row>>>,
}

impl CorpusKey {
    fn matches(&self, shell: Option<&ShellSnapshot>) -> bool {
        let same = |held: &Option<Arc<Vec<Row>>>, now: Option<&Arc<Vec<Row>>>| match (held, now) {
            (Some(held), Some(now)) => Arc::ptr_eq(held, now),
            (held, now) => held.is_none() && now.is_none(),
        };
        same(&self.projects, shell.map(|shell| &shell.projects))
            && same(&self.threads, shell.map(|shell| &shell.threads))
    }
}

enum Press {
    Up,
    Down,
    Run,
    Close,
}

/// The palette while it is open.
#[derive(Default)]
struct Session {
    query: String,
    highlighted: usize,
    /// Set when the keyboard moved the highlight, to bring the row into view.
    reveal: bool,
    pressed: Vec<Press>,
    search: MessageSearch,
    corpus: Corpus,
    key: Option<CorpusKey>,
    now_ms: i64,
    rows: Vec<Group>,
    rows_for: Option<(String, u64)>,
}

#[derive(Default)]
pub struct Palette {
    session: Session,
    /// The widget that had the keyboard before the palette opened.
    previous_focus: Option<Id>,
}

impl Palette {
    /// Starts with an empty query and takes the keyboard.
    pub fn open(&mut self, ctx: &egui::Context) {
        self.session = Session {
            now_ms: now_ms(),
            ..Session::default()
        };
        self.previous_focus = ctx.memory(|memory| memory.focused());
        ctx.memory_mut(|memory| memory.request_focus(input_id()));
    }

    /// Gives the keyboard back and cancels what is still on its way.
    pub fn close(&mut self, ctx: &egui::Context) {
        self.session = Session::default();
        ctx.memory_mut(|memory| {
            memory.surrender_focus(input_id());
            if let Some(previous) = self.previous_focus.take() {
                memory.request_focus(previous);
            }
        });
    }

    /// Takes the keys that drive the list before any widget under the palette sees them.
    pub fn take_keys(&mut self, ctx: &egui::Context) {
        let pressed = &mut self.session.pressed;
        ctx.input_mut(|input| {
            input.events.retain(|event| {
                let Event::Key {
                    key, pressed: true, ..
                } = event
                else {
                    return true;
                };
                let press = match key {
                    Key::ArrowUp => Press::Up,
                    Key::ArrowDown => Press::Down,
                    Key::Enter => Press::Run,
                    Key::Escape => Press::Close,
                    _ => return true,
                };
                pressed.push(press);
                false
            });
        });
    }

    /// Returns what was picked, or [`Action::TogglePalette`] to close.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        cx: &ViewContext<'_>,
        shortcuts: &Shortcuts,
    ) -> Option<Action> {
        let session = cx.server.and_then(|server| server.connection.session());
        let shell = cx.server.map(|server| server.store.shell());
        let snapshot = shell.as_ref().and_then(|shell| shell.snapshot.as_ref());
        let environment_id = session.as_ref().map(|session| session.environment_id());
        let ctx = ui.ctx().clone();
        let send = cx.server.zip(session.as_ref()).map(|(server, session)| {
            let rpc = session.rpc().clone();
            let ctx = ctx.clone();
            move |query: &str| request(server, rpc.clone(), query, ctx.clone())
        });
        self.draw(
            &ctx,
            cx,
            shortcuts,
            environment_id.zip(snapshot),
            send.as_ref().map(|send| send as &dyn Fn(&str) -> Flight),
        )
    }

    fn draw(
        &mut self,
        ctx: &egui::Context,
        cx: &ViewContext<'_>,
        shortcuts: &Shortcuts,
        shell: Option<(&str, &ShellSnapshot)>,
        send: Option<&dyn Fn(&str) -> Flight>,
    ) -> Option<Action> {
        let state = &mut self.session;
        let time = ctx.input(|input| input.time);
        let server_text = if state.query.starts_with('>') {
            ""
        } else {
            state.query.as_str()
        };
        if let Some(wait) = state.search.update(server_text, time, send) {
            ctx.request_repaint_after(wait);
        }
        let snapshot = shell.map(|(_, snapshot)| snapshot);
        if state.key.as_ref().is_none_or(|key| !key.matches(snapshot)) {
            state.corpus = Corpus::build(&Sources {
                i18n: cx.i18n,
                bindings: shortcuts.bindings(),
                context: WhenContext::default(),
                shell,
                screen: cx.screen,
                now_ms: state.now_ms,
            });
            state.key = Some(CorpusKey {
                projects: snapshot.map(|snapshot| Arc::clone(&snapshot.projects)),
                threads: snapshot.map(|snapshot| Arc::clone(&snapshot.threads)),
            });
            state.rows_for = None;
        }
        state.refresh(cx);

        let count: usize = state.rows.iter().map(|group| group.items.len()).sum();
        let mut chosen = None;
        let mut close = false;
        for press in std::mem::take(&mut state.pressed) {
            match press {
                Press::Up if count > 0 => {
                    state.highlighted = (state.highlighted + count - 1) % count;
                    state.reveal = true;
                }
                Press::Down if count > 0 => {
                    state.highlighted = (state.highlighted + 1) % count;
                    state.reveal = true;
                }
                Press::Run => {
                    let mut items = state.rows.iter().flat_map(|group| &group.items);
                    chosen = items.nth(state.highlighted).map(|item| item.action.clone());
                }
                Press::Close => close = true,
                Press::Up | Press::Down => {}
            }
        }

        let id = Id::unique("command-palette");
        let area = Modal::default_area(id).anchor(Align2::CENTER_TOP, [0.0, 80.0]);
        let response = Modal::new(id).area(area).show(ctx, |ui| {
            ui.set_width(WIDTH.min(ui.ctx().content_rect().width() - 48.0));
            // Clicks on a row's text must reach the row.
            ui.style_mut().interaction.selectable_labels = false;
            let hint = cx.i18n.t("Search commands, projects, and threads...");
            let input = ui.add(
                TextEdit::singleline(&mut state.query)
                    .id(input_id())
                    .hint_text(hint)
                    .desired_width(f32::INFINITY)
                    .margin(Margin::symmetric(8, 6)),
            );
            // The keyboard stays in the search box while the palette is open.
            if !input.has_focus() {
                input.request_focus();
            }
            if input.changed() {
                state.highlighted = 0;
                state.reveal = true;
                ui.ctx().request_repaint();
            }
            ui.separator();
            if let Some(action) = state.list(ui, cx) {
                chosen = Some(action);
            }
        });
        if chosen.is_some() {
            chosen
        } else if close || response.backdrop_response.clicked() {
            Some(Action::TogglePalette)
        } else {
            None
        }
    }
}

impl Session {
    fn refresh(&mut self, cx: &ViewContext<'_>) {
        let wanted = (self.query.clone(), self.search.generation);
        if self.rows_for.as_ref() == Some(&wanted) {
            return;
        }
        let visible = self.search.visible(&self.query);
        let hits = visible.map_or(&[][..], |(_, hits)| hits.as_slice());
        self.rows = self.corpus.search(cx.i18n, &self.query, hits);
        self.rows_for = Some(wanted);
        let count: usize = self.rows.iter().map(|group| group.items.len()).sum();
        self.highlighted = self.highlighted.min(count.saturating_sub(1));
    }

    /// The line about the message search, when there is something to say.
    fn search_status(&self, cx: &ViewContext<'_>) -> Option<String> {
        if self.query.starts_with('>') {
            return None;
        }
        if let Some(error) = self.search.failure(&self.query) {
            let message = cx.i18n.t("Couldn't search thread messages.");
            return Some(if error.is_empty() {
                message
            } else {
                format!("{message} {error}")
            });
        }
        self.search
            .is_pending(&self.query)
            .then(|| cx.i18n.t("Searching thread messages…"))
    }

    fn list(&mut self, ui: &mut Ui, cx: &ViewContext<'_>) -> Option<Action> {
        let muted = color(cx.tokens.muted);
        let status = self.search_status(cx);
        if self.rows.is_empty() {
            let empty = status.unwrap_or_else(|| {
                cx.i18n.t(if self.query.starts_with('>') {
                    "No matching actions."
                } else {
                    "No matching commands, projects, or threads."
                })
            });
            ui.vertical_centered(|ui| {
                ui.add_space(32.0);
                ui.label(RichText::new(empty).color(muted));
                ui.add_space(32.0);
            });
            return None;
        }
        let pointer_moved = ui.input(|input| input.pointer.delta() != egui::Vec2::ZERO);
        let mut chosen = None;
        ScrollArea::vertical()
            .max_height(LIST_HEIGHT)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                let mut index = 0;
                for group in &self.rows {
                    ui.label(RichText::new(&group.label).color(muted).small());
                    for item in &group.items {
                        let response = row(ui, cx, item, index == self.highlighted);
                        if response.hovered() && pointer_moved {
                            self.highlighted = index;
                        }
                        if response.clicked() {
                            chosen = Some(item.action.clone());
                        }
                        if self.reveal && index == self.highlighted {
                            response.scroll_to_me(None);
                        }
                        index += 1;
                    }
                }
            });
        self.reveal = false;
        if let Some(status) = status {
            ui.label(RichText::new(status).color(muted).small());
        }
        chosen
    }
}

fn row(ui: &mut Ui, cx: &ViewContext<'_>, item: &Item, highlighted: bool) -> egui::Response {
    let muted = color(cx.tokens.muted);
    let background = ui.painter().add(egui::Shape::Noop);
    let inner = ui.scope_builder(
        UiBuilder::new().id_salt(&item.value).sense(Sense::click()),
        |ui| {
            Frame::new()
                .inner_margin(Margin::symmetric(8, 4))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(RichText::new(&item.trailing).color(muted).small());
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                ui.add(Label::new(&item.title).truncate());
                            });
                        });
                    });
                    if !item.detail.is_empty() {
                        let detail = RichText::new(&item.detail).color(muted).small();
                        ui.add(Label::new(detail).truncate());
                    }
                });
        },
    );
    let response = inner.response;
    if highlighted {
        let fill = color(cx.tokens.border);
        ui.painter().set(
            background,
            egui::Shape::rect_filled(response.rect, 6.0, fill),
        );
    }
    response
}

/// Asks the server for message matches; the answer wakes the window.
fn request(
    server: &Server,
    rpc: ortres_client::connection::RpcClient,
    query: &str,
    ctx: egui::Context,
) -> Flight {
    let (answer, reply) = mpsc::channel();
    let payload = json!({ "query": query });
    let task = server.runtime().spawn(async move {
        let result = match rpc.call(METHOD, payload).await {
            Ok(result) => parse_matches(&result).ok_or_else(String::new),
            Err(error) => Err(error.to_string()),
        };
        // A palette that moved on has dropped the receiver.
        let _ = answer.send(result);
        ctx.request_repaint();
    });
    Flight {
        reply,
        task: Some(task.abort_handle()),
    }
}
