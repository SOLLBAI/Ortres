//! When to tell the server that the user has seen a thread. Port of
//! `packages/client-runtime/src/state/threadVisits.ts`, without the wake it takes from callers.

use std::collections::HashMap;

use serde_json::{Value, json};

use crate::issue_list::parse_iso_millis;
use crate::store::Row;

/// A running turn updates its thread several times per second, and each visit is a command and a
/// broadcast to every shell.
pub const VISIT_DISPATCH_THROTTLE_MS: i64 = 10_000;
/// The server merges opens closer together than this.
const THREAD_OPEN_DEDUPE_MS: i64 = 10 * 60 * 1000;

/// When this client last sent an open, by thread.
#[derive(Debug, Default)]
pub struct ThreadOpens(HashMap<String, i64>);

impl ThreadOpens {
    /// `claimThreadOpen`: whether to send the open to the server now.
    pub fn claim(&mut self, thread_id: &str, now: i64) -> bool {
        self.0.retain(|_, sent| now - *sent < THREAD_OPEN_DEDUPE_MS);
        if self.0.contains_key(thread_id) {
            return false;
        }
        self.0.insert(thread_id.to_owned(), now);
        true
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Visit {
    pub visited_at: String,
    /// The user opened the thread, as opposed to new activity on an open one.
    pub opened: bool,
}

impl Visit {
    /// The `thread.visit` command. `None` when the system has no random numbers for its id.
    pub fn command(&self, thread_id: &str) -> Option<Value> {
        let mut command = json!({
            "type": "thread.visit",
            "commandId": uuid_v4()?,
            "threadId": thread_id,
            "visitedAt": self.visited_at,
        });
        if self.opened {
            command["opened"] = Value::Bool(true);
        }
        Some(command)
    }
}

fn uuid_v4() -> Option<String> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).ok()?;
    bytes[6] = bytes[6] & 0x0f | 0x40;
    bytes[8] = bytes[8] & 0x3f | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    let parts = [
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..],
    ];
    Some(parts.join("-"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VisitStep {
    Idle,
    Send(Visit),
    /// Look again after this many milliseconds.
    Wait(i64),
}

/// One thread on screen. Ask [`Self::next`] on every change, and only while the user sees it.
#[derive(Debug)]
pub struct ThreadVisitTracker {
    open_pending: bool,
    /// Dedupes the shell updates before the command's echo lands, and keeps a mark-unread on the
    /// open thread: the rewind leaves `updatedAt` untouched.
    dispatched: Option<i64>,
    accepted: Option<i64>,
    retry_pending: bool,
    dispatched_at: Option<i64>,
    dispatched_on: u64,
}

impl ThreadVisitTracker {
    /// `open` is what [`ThreadOpens::claim`] answered.
    pub fn new(open: bool) -> Self {
        Self {
            open_pending: open,
            dispatched: None,
            accepted: None,
            retry_pending: false,
            dispatched_at: None,
            dispatched_on: 0,
        }
    }

    /// `connection` counts the sessions with the server.
    pub fn next(&mut self, shell: &Row, now: i64, connection: u64) -> VisitStep {
        let Some(updated_at) = shell.str("updatedAt") else {
            return VisitStep::Idle;
        };
        // Servers without visit tracking leave `lastVisitedAt` out.
        let (Some(updated), Some(last_visited)) =
            (parse_iso_millis(updated_at), shell.get("lastVisitedAt"))
        else {
            return VisitStep::Idle;
        };
        let last_visited = last_visited.as_str().and_then(parse_iso_millis);
        self.accepted = self.accepted.max(last_visited);
        if self.retry_pending && self.dispatched.is_some() && self.accepted >= self.dispatched {
            self.retry_pending = false;
            self.open_pending = false;
        }
        // A rejected visit waits for a new session, even if streaming changes the shell.
        if self.retry_pending && connection == self.dispatched_on {
            return VisitStep::Idle;
        }
        let wait = self
            .dispatched_at
            .map(|at| VISIT_DISPATCH_THROTTLE_MS - (now - at))
            .filter(|wait| *wait > 0);
        if let Some(wait) = wait.filter(|_| self.retry_pending) {
            return VisitStep::Wait(wait);
        }
        let visit = |opened| Visit {
            visited_at: updated_at.to_owned(),
            opened,
        };
        if self.open_pending {
            self.open_pending = false;
            self.dispatch(updated, now, connection);
            return VisitStep::Send(visit(true));
        }
        if last_visited >= Some(updated) {
            // Already seen, so a later mark-unread stays even when no open was sent.
            self.dispatched = self.dispatched.max(Some(updated));
            return VisitStep::Idle;
        }
        if !self.retry_pending && self.dispatched >= Some(updated) {
            return VisitStep::Idle;
        }
        let completed = shell.str("latestRunCompletedAt").and_then(parse_iso_millis);
        let unseen_completion = completed.is_some() && completed > last_visited;
        match wait {
            Some(wait) if !unseen_completion => VisitStep::Wait(wait),
            _ => {
                self.dispatch(updated, now, connection);
                VisitStep::Send(visit(false))
            }
        }
    }

    fn dispatch(&mut self, updated: i64, now: i64, connection: u64) {
        self.retry_pending = false;
        self.dispatched = Some(updated);
        self.dispatched_at = Some(now);
        self.dispatched_on = connection;
    }

    /// Takes the server's answer to `visit`.
    pub fn answered(&mut self, visit: &Visit, accepted: bool) {
        let visited = parse_iso_millis(&visit.visited_at);
        if accepted {
            self.accepted = self.accepted.max(visited);
            return;
        }
        // Keep acceptance across a later mark-unread, even if the answer was lost.
        if self.accepted >= visited || self.dispatched != visited {
            return;
        }
        self.open_pending |= visit.opened;
        self.retry_pending = true;
    }
}

#[cfg(test)]
#[allow(clippy::panic)]
mod tests {
    use super::*;

    fn at(second: u32) -> String {
        format!("2026-01-01T00:00:{second:02}.000Z")
    }

    struct Setup {
        tracker: ThreadVisitTracker,
        shell: Value,
        now: i64,
        connection: u64,
        visits: Vec<Visit>,
    }

    fn setup(open: bool, updated: u32, visited: u32) -> Setup {
        let mut setup = Setup {
            tracker: ThreadVisitTracker::new(open),
            shell: json!({"updatedAt": at(updated), "lastVisitedAt": at(visited), "latestRunCompletedAt": null}),
            now: 0,
            connection: 1,
            visits: Vec::new(),
        };
        setup.look();
        setup
    }

    impl Setup {
        fn look(&mut self) -> VisitStep {
            let row = Row::from(self.shell.clone());
            let step = self.tracker.next(&row, self.now, self.connection);
            if let VisitStep::Send(visit) = &step {
                self.visits.push(visit.clone());
            }
            step
        }

        fn update(&mut self, patch: Value) -> VisitStep {
            let Value::Object(patch) = patch else {
                panic!("not an object");
            };
            for (key, value) in patch {
                self.shell[key] = value;
            }
            self.look()
        }

        fn after(&mut self, ms: i64) -> VisitStep {
            self.now += ms;
            self.look()
        }

        fn fail_last(&mut self) {
            if let Some(visit) = self.visits.last().cloned() {
                self.tracker.answered(&visit, false);
            }
        }
    }

    fn visit(second: u32, opened: bool) -> Visit {
        Visit {
            visited_at: at(second),
            opened,
        }
    }

    #[test]
    fn records_the_open_once_then_throttles_streaming_visits() {
        let mut t = setup(true, 10, 0);
        assert_eq!(t.visits, [visit(10, true)]);
        t.now += 1_000;
        t.update(json!({"updatedAt": at(11)}));
        assert_eq!(
            t.update(json!({"updatedAt": at(12)})),
            VisitStep::Wait(9_000)
        );
        t.after(8_999);
        assert_eq!(t.visits.len(), 1);
        t.after(1);
        assert_eq!(t.visits[1..], [visit(12, false)]);
        assert_eq!(t.after(60_000), VisitStep::Idle);
    }

    #[test]
    fn sends_an_unseen_completion_without_waiting_for_the_throttle() {
        let mut t = setup(true, 10, 0);
        t.update(json!({"updatedAt": at(20), "latestRunCompletedAt": at(20)}));
        assert_eq!(t.visits[1..], [visit(20, false)]);
    }

    #[test]
    fn does_not_resend_an_open_already_sent() {
        let mut opens = ThreadOpens::default();
        assert!(opens.claim("a", 0));
        assert!(!opens.claim("a", THREAD_OPEN_DEDUPE_MS - 1));
        assert!(opens.claim("a", THREAD_OPEN_DEDUPE_MS));
        assert_eq!(setup(false, 10, 0).visits, [visit(10, false)]);
    }

    #[test]
    fn keeps_a_mark_unread_on_the_open_thread_until_new_activity_lands() {
        let mut t = setup(true, 10, 0);
        t.update(json!({"lastVisitedAt": at(10)}));
        t.update(json!({"lastVisitedAt": at(5)}));
        t.after(VISIT_DISPATCH_THROTTLE_MS);
        assert_eq!(t.visits.len(), 1);
        t.update(json!({"updatedAt": at(30)}));
        assert_eq!(t.visits[1..], [visit(30, false)]);
    }

    #[test]
    fn keeps_a_mark_unread_on_a_read_thread_reopened_within_the_open_dedupe_window() {
        let mut t = setup(false, 10, 10);
        t.update(json!({"lastVisitedAt": at(8), "latestRunCompletedAt": at(9)}));
        t.after(VISIT_DISPATCH_THROTTLE_MS);
        t.update(json!({"updatedAt": at(5), "lastVisitedAt": at(5)}));
        t.update(json!({"updatedAt": at(10), "lastVisitedAt": at(8)}));
        t.after(VISIT_DISPATCH_THROTTLE_MS);
        assert_eq!(t.visits, []);
    }

    #[test]
    fn sends_nothing_to_servers_without_tracking() {
        let mut tracker = ThreadVisitTracker::new(true);
        let row = Row::from(json!({"updatedAt": at(10)}));
        assert_eq!(tracker.next(&row, 0, 1), VisitStep::Idle);
        let row = Row::from(json!({"updatedAt": at(10), "lastVisitedAt": null}));
        assert_eq!(tracker.next(&row, 0, 1), VisitStep::Send(visit(10, true)));
    }

    #[test]
    fn retries_a_failed_visit_once_per_connection() {
        let mut t = setup(true, 10, 0);
        t.fail_last();
        assert_eq!(t.after(VISIT_DISPATCH_THROTTLE_MS), VisitStep::Idle);
        t.connection += 1;
        t.look();
        assert_eq!(t.visits, [visit(10, true), visit(10, true)]);
        t.fail_last();
        t.connection += 1;
        assert_eq!(t.look(), VisitStep::Wait(VISIT_DISPATCH_THROTTLE_MS));
    }

    #[test]
    fn does_not_retry_a_failed_visit_the_server_already_shows_as_seen() {
        let mut t = setup(true, 10, 0);
        t.update(json!({"lastVisitedAt": at(10)}));
        t.fail_last();
        t.connection += 1;
        t.update(json!({"lastVisitedAt": at(0)}));
        t.after(VISIT_DISPATCH_THROTTLE_MS);
        assert_eq!(t.visits.len(), 1);
    }

    #[test]
    fn writes_the_command_the_web_app_sends() {
        let Some(command) = visit(10, true).command("t") else {
            panic!("no random numbers");
        };
        let id = command["commandId"].as_str().unwrap_or_default();
        assert_eq!((id.len(), &id[14..15]), (36, "4"));
        assert_eq!(command["visitedAt"], at(10));
        assert_eq!(command["opened"], true);
        let later = visit(10, false).command("t").unwrap_or_default();
        assert_eq!(later.get("opened"), None);
    }
}
