//! Marks the thread on screen as read.

use std::sync::{Arc, Weak};

use eframe::egui::Ui;
use ortres_client::connection::Session;
use ortres_client::store::Row;
use ortres_client::thread_visits::{ThreadOpens, ThreadVisitTracker, Visit, VisitStep};
use serde_json::Value;
use tokio::sync::oneshot;

use crate::server::Server;

const DISPATCH_COMMAND: &str = "orchestration.dispatchCommand";

pub struct Visits {
    tracker: ThreadVisitTracker,
    threads: Option<Arc<Vec<Row>>>,
    shell: Option<Row>,
    /// The last session, and how many there have been.
    session: Weak<Session>,
    connection: u64,
    answer: Option<(Visit, oneshot::Receiver<bool>)>,
}

/// `isDocumentViewed`: the window has the focus and can be seen.
fn is_viewed(ui: &Ui) -> bool {
    ui.input(|input| input.focused && input.viewport().visible() != Some(false))
}

fn now(ui: &Ui) -> i64 {
    ui.input(|input| (input.time * 1_000.0) as i64)
}

impl Visits {
    pub fn new(ui: &Ui, opens: &mut ThreadOpens, thread_id: &str) -> Self {
        Self {
            tracker: ThreadVisitTracker::new(opens.claim(thread_id, now(ui))),
            threads: None,
            shell: None,
            session: Weak::new(),
            connection: 0,
            answer: None,
        }
    }

    /// Call on every frame that shows the thread.
    pub fn update(&mut self, ui: &Ui, server: &Server, thread_id: &str) {
        if let Some((visit, answer)) = &mut self.answer {
            match answer.try_recv() {
                Err(oneshot::error::TryRecvError::Empty) => {}
                accepted => {
                    self.tracker.answered(visit, accepted == Ok(true));
                    self.answer = None;
                }
            }
        }
        let Some(session) = server.connection.session() else {
            return;
        };
        if !std::ptr::eq(self.session.as_ptr(), Arc::as_ptr(&session)) {
            self.session = Arc::downgrade(&session);
            self.connection += 1;
        }
        self.find_shell(server, thread_id);
        let Some(shell) = self.shell.as_ref().filter(|_| is_viewed(ui)) else {
            return;
        };
        match self.tracker.next(shell, now(ui), self.connection) {
            VisitStep::Idle => {}
            VisitStep::Wait(ms) => {
                let wait = std::time::Duration::from_millis(ms.unsigned_abs() + 1);
                ui.ctx().request_repaint_after(wait);
            }
            VisitStep::Send(visit) => self.send(ui, server, session, thread_id, visit),
        }
    }

    fn find_shell(&mut self, server: &Server, thread_id: &str) {
        let state = server.store.shell();
        let threads = state.snapshot.as_ref().map(|snapshot| &snapshot.threads);
        let same = match (&self.threads, threads) {
            (Some(held), Some(threads)) => Arc::ptr_eq(held, threads),
            (None, None) => true,
            _ => false,
        };
        if !same {
            self.shell = threads
                .and_then(|threads| threads.iter().find(|row| row.id() == thread_id))
                .cloned();
            self.threads = threads.cloned();
        }
    }

    /// The web app reports no failure either: the thread stays unread, and the next session or
    /// activity tries again.
    fn send(
        &mut self,
        ui: &Ui,
        server: &Server,
        session: Arc<Session>,
        thread_id: &str,
        visit: Visit,
    ) {
        let (answered, answer) = oneshot::channel();
        let command: Option<Value> = visit.command(thread_id);
        self.answer = Some((visit, answer));
        let ctx = ui.ctx().clone();
        server.runtime().spawn(async move {
            let accepted = match command {
                Some(command) => session.rpc().call(DISPATCH_COMMAND, command).await.is_ok(),
                None => false,
            };
            // The thread may be closed by now.
            let _ = answered.send(accepted);
            ctx.request_repaint();
        });
    }
}
