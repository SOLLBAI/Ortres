//! The messages and work of the open thread.
//!
//! Markdown is drawn by `egui_commonmark`, which parses what it draws on every frame and cannot
//! virtualize a list of documents. [`list`] therefore hands it only the rows on screen, and
//! [`markdown`] cuts long messages into several rows. Code is colored by the highlighter built
//! into `egui_extras`; `syntect` would hold its grammars in memory for little more.

mod body;
mod draw;
mod files;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod fold_tests;
mod images;
mod labels;
mod list;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod live_test;
mod live_thought;
mod markdown;
mod pull_request_url;
mod rows;
mod subagents;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(in crate::views) mod tests;
mod tool_activity;
mod tool_detail;
mod tool_draw;
mod tool_groups;
pub(super) mod tool_icon;
mod tool_labels;
mod tool_load;
mod tool_sentences;
mod tool_summary;
mod tool_summary_sentences;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tool_tests;
mod tool_value;
mod turn_changes;
mod visits;

use std::collections::VecDeque;
use std::sync::Arc;

use eframe::egui::Ui;
use egui_commonmark::CommonMarkCache;
use jiff::Timestamp;
use ortres_client::connection::{ConnectionStatus, Session};
use ortres_client::store::{HistoryRequest, HistoryResult, OpenThread, Row};
use ortres_client::thread_visits::ThreadOpens;
use ortres_client::timeline::ToolCallVisibility;
use tokio::task::AbortHandle;

use self::body::{Body, Place, Surroundings};
use self::draw::WorkLoad;
use self::images::{Images, Scope};
use self::visits::Visits;
use super::changes::Selection;
use super::clock::Clock;
use super::settings::TOOL_CALL_VISIBILITY;
use super::{Action, ViewContext};
use crate::server::Server;
use crate::unported::Screen;

/// As many reading positions as the web app remembers.
const REMEMBERED_PLACES: usize = 100;

/// Aborts its request when the thread closes: a running one would keep the thread open.
struct Request(AbortHandle);

impl Drop for Request {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct Shown {
    thread: OpenThread,
    body: Body,
    visits: Visits,
    requests: Vec<Request>,
    /// What the images were last told to load with.
    scope: Option<(Option<Arc<Session>>, Row)>,
    /// The folder the agent works in.
    workspace: Option<String>,
}

#[derive(Default)]
pub struct Timeline {
    shown: Option<Shown>,
    images: Option<Arc<Images>>,
    markdown: CommonMarkCache,
    opens: ThreadOpens,
    /// How the reader left each thread, unless as it opens; newest last.
    places: VecDeque<(String, Place)>,
}

impl Timeline {
    /// Stops following the thread and frees what it held.
    pub fn close(&mut self) {
        let Some(shown) = self.shown.take() else {
            return;
        };
        let id = shown.thread.thread_id();
        self.places.retain(|(held, _)| held != id);
        let place = shown.body.place();
        if place != Place::default() {
            self.places.push_back((id.to_owned(), place));
            if self.places.len() > REMEMBERED_PLACES {
                self.places.pop_front();
            }
        }
        if let Some(images) = &self.images {
            images.clear();
        }
        self.markdown = CommonMarkCache::default();
    }

    /// Also lets go of what belongs to a window that is closing.
    pub fn detach(&mut self) {
        self.close();
        self.images = None;
    }

    fn open(&mut self, ui: &Ui, server: &Server, thread_id: &str) {
        if self
            .shown
            .as_ref()
            .is_some_and(|shown| shown.thread.thread_id() == thread_id)
        {
            return;
        }
        self.close();
        let held = self.places.iter().find(|(held, _)| held == thread_id);
        self.shown = Some(Shown {
            thread: server.store.open_thread(thread_id),
            body: Body::at(held.map(|(_, place)| place.clone()).unwrap_or_default()),
            visits: Visits::new(ui, &mut self.opens, thread_id),
            requests: Vec::new(),
            scope: None,
            workspace: None,
        });
    }

    pub fn show(&mut self, ui: &mut Ui, cx: &ViewContext<'_>) -> Option<Action> {
        let (
            Some(server),
            Screen::Thread {
                environment_id,
                thread_id,
            },
        ) = (cx.server, cx.screen)
        else {
            self.close();
            return None;
        };
        self.open(ui, server, thread_id);
        let images = self.images.get_or_insert_with(|| Images::install(ui.ctx()));
        let shown = self.shown.as_mut()?;
        let state = shown.thread.state();
        shown.visits.update(ui, server, thread_id);
        if let Some(projection) = &state.projection {
            shown.scope_images(images, server, &projection.thread);
        }
        let unreachable = match server.connection.status() {
            ConnectionStatus::Offline { reason, .. }
            | ConnectionStatus::AuthenticationNeeded { reason } => Some(reason),
            _ => None,
        };
        let shell = server.store.shell();
        let asked = shown.body.show(
            ui,
            &state,
            Surroundings {
                tokens: cx.tokens,
                i18n: cx.i18n,
                images,
                markdown: &mut self.markdown,
                visibility: ToolCallVisibility::from_setting(
                    cx.preferences.choice(TOOL_CALL_VISIBILITY),
                ),
                clock: &Clock::new(cx.preferences),
                now_ms: Timestamp::now().as_millisecond(),
                workspace: shown.workspace.as_deref(),
                threads: shell.snapshot.as_ref().map(|snapshot| &snapshot.threads),
                unreachable: unreachable.as_deref(),
            },
        );
        if asked.earlier {
            shown.load(ui, server, HistoryRequest::Earlier, None);
        }
        if let Some(file) = asked.file {
            shown.open_file(ui, server, cx.i18n, file);
        }
        for item in asked.work {
            shown.load(
                ui,
                server,
                HistoryRequest::Work(item.to_string()),
                Some(item),
            );
        }
        for fetch in asked.details {
            shown.load_details(ui, server, cx.i18n, fetch);
        }
        if let Some(run) = asked.changes {
            return Some(Action::ShowChanges(Selection::Turn(run)));
        }
        asked.thread.map(|thread_id| {
            Action::Open(Screen::Thread {
                environment_id: environment_id.clone(),
                thread_id,
            })
        })
    }
}

impl Shown {
    fn scope_images(&mut self, images: &Images, server: &Server, thread: &Row) {
        let session = server.connection.session();
        let same_session = |held: &Option<Arc<Session>>| {
            held.as_ref().map(Arc::as_ptr) == session.as_ref().map(Arc::as_ptr)
        };
        if self
            .scope
            .as_ref()
            .is_some_and(|(held, row)| same_session(held) && row.is(thread))
        {
            return;
        }
        let project_root = || {
            let project = thread.str("projectId")?;
            let shell = server.store.shell();
            let projects = &shell.snapshot.as_ref()?.projects;
            let project = projects.iter().find(|row| row.id() == project)?;
            project.str("workspaceRoot").map(str::to_owned)
        };
        self.workspace = thread
            .str("worktreePath")
            .map(str::to_owned)
            .or_else(project_root);
        images.set_scope(Scope {
            runtime: server.runtime().clone(),
            session: session.clone(),
            thread_id: self.thread.thread_id().to_owned(),
            workspace: self.workspace.clone(),
        });
        self.scope = Some((session, thread.clone()));
    }

    fn load(&mut self, ui: &Ui, server: &Server, request: HistoryRequest, work: Option<Arc<str>>) {
        self.requests.retain(|request| !request.0.is_finished());
        let thread = self.thread.clone();
        let ctx = ui.ctx().clone();
        let loads = self.body.work_loads();
        if let Some(item) = &work {
            body::lock(&loads).insert(Arc::clone(item), WorkLoad::Loading);
        }
        // A failure to load earlier rows shows from the thread's own state.
        let task = server.runtime().spawn(async move {
            let result = thread.load_earlier(request).await;
            if let Some(item) = work {
                let mut loads = body::lock(&loads);
                match result {
                    HistoryResult::Failed(_) => loads.insert(item, WorkLoad::Failed),
                    _ => loads.remove(&item),
                };
            }
            ctx.request_repaint();
        });
        self.requests.push(Request(task.abort_handle()));
    }
}
