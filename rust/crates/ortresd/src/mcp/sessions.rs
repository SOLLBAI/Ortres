//! The sessions of `/mcp` that were opened here. A session belongs to the process that opened it:
//! Node knows nothing of one of these, and those of Node are not listed here.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::body::Bytes;
use tokio::sync::{OnceCell, oneshot};

/// Node forgets no session. A client may leave one behind without a word, so the one unused for the
/// longest goes; its client is told so and opens another.
const MAX_SESSIONS: usize = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stopped {
    /// By `notifications/cancelled`.
    Cancelled,
    /// With its session.
    Ended,
}

pub struct Session {
    pub id: String,
    /// The request that opened it.
    pub initialize: Bytes,
    /// The session in Node that takes what this one hands over, once there was something. The
    /// client never learns of it, and it ends with this one.
    pub in_node: OnceCell<String>,
}

struct Running {
    ticket: u64,
    request: String,
    stop: oneshot::Sender<Stopped>,
}

struct Open {
    session: Arc<Session>,
    used: u64,
    running: Vec<Running>,
}

#[derive(Default)]
struct Table {
    open: HashMap<String, Open>,
    /// Counts what happens, so it also orders it.
    ticket: u64,
}

impl Table {
    fn ticket(&mut self) -> u64 {
        self.ticket += 1;
        self.ticket
    }
}

#[derive(Default)]
pub struct Sessions(Mutex<Table>);

/// A request in a session, until it is dropped.
pub struct RunningRequest<'a> {
    sessions: &'a Sessions,
    session: &'a str,
    ticket: u64,
    stop: oneshot::Receiver<Stopped>,
}

impl RunningRequest<'_> {
    /// Until the client cancels the request or ends its session.
    pub async fn stopped(&mut self) -> Stopped {
        match (&mut self.stop).await {
            Ok(stopped) => stopped,
            Err(_) => std::future::pending().await,
        }
    }
}

impl Drop for RunningRequest<'_> {
    fn drop(&mut self) {
        if let Some(open) = self.sessions.table().open.get_mut(self.session) {
            open.running.retain(|request| request.ticket != self.ticket);
        }
    }
}

impl Sessions {
    fn table(&self) -> MutexGuard<'_, Table> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn open(&self, initialize: Bytes) -> Arc<Session> {
        let session = Arc::new(Session {
            id: uuid::Uuid::new_v4().to_string(),
            initialize,
            in_node: OnceCell::new(),
        });
        let mut table = self.table();
        if table.open.len() >= MAX_SESSIONS {
            let idle = table.open.values().filter(|open| open.running.is_empty());
            let oldest = idle.min_by_key(|open| open.used);
            if let Some(oldest) = oldest.map(|open| open.session.id.clone()) {
                table.open.remove(&oldest);
            }
        }
        let open = Open {
            session: Arc::clone(&session),
            used: table.ticket(),
            running: Vec::new(),
        };
        table.open.insert(session.id.clone(), open);
        session
    }

    pub fn find(&self, session: &str) -> Option<Arc<Session>> {
        let mut table = self.table();
        let used = table.ticket();
        let open = table.open.get_mut(session)?;
        open.used = used;
        Some(Arc::clone(&open.session))
    }

    /// `None` once the session ended.
    pub fn start<'a>(&'a self, session: &'a str, request: &str) -> Option<RunningRequest<'a>> {
        let mut table = self.table();
        let ticket = table.ticket();
        let (stop, stopped) = oneshot::channel();
        table.open.get_mut(session)?.running.push(Running {
            ticket,
            request: request.to_owned(),
            stop,
        });
        Some(RunningRequest {
            sessions: self,
            session,
            ticket,
            stop: stopped,
        })
    }

    /// Whether the request was running.
    pub fn cancel(&self, session: &str, request: &str) -> bool {
        let mut table = self.table();
        let Some(open) = table.open.get_mut(session) else {
            return false;
        };
        let mut found = false;
        for cancelled in open
            .running
            .extract_if(.., |running| running.request == request)
        {
            found = true;
            let _ = cancelled.stop.send(Stopped::Cancelled);
        }
        found
    }

    /// Whether the session was open.
    pub fn end(&self, session: &str) -> bool {
        let Some(ended) = self.table().open.remove(session) else {
            return false;
        };
        for request in ended.running {
            let _ = request.stop.send(Stopped::Ended);
        }
        true
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn forgets_the_session_unused_for_the_longest() {
        let sessions = Sessions::default();
        let opened: Vec<_> = (0..MAX_SESSIONS)
            .map(|_| sessions.open(Bytes::new()).id.clone())
            .collect();
        let running = sessions.start(&opened[0], "1").unwrap();
        assert!(sessions.find(&opened[1]).is_some());

        let newest = sessions.open(Bytes::new());
        assert!(sessions.find(&opened[2]).is_none());
        for kept in [&opened[0], &opened[1], &opened[3], &newest.id] {
            assert!(sessions.find(kept).is_some());
        }
        drop(running);
        assert!(sessions.table().open[&opened[0]].running.is_empty());
    }
}
