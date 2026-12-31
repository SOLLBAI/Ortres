//! `state/threads.ts`: opens a bounded window of one thread, follows its events, and pages older
//! history in on request.

use super::row::number;
use super::subscription::{
    Flow, Input, Phase, Retries, Retry, Subscription, Unreadable, follow, retry_delay,
};
use super::thread_history::HistoryPage;
use super::thread_state::{EventResult, HistoryReach, ThreadState, ThreadStatus};
use crate::connection::{
    AbortOnDrop, ChangeCallback, HttpError, Link, RpcError, Session, lock, now_ms,
};
use crate::issue_list::parse_iso_millis;
use crate::server_clock::ServerClocks;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

const PAGE_TIMEOUT: Duration = Duration::from_secs(6);
const THREAD_SYNC_ERROR: &str = "Could not synchronize the thread.";
const WORK_HISTORY_CHANGED_ERROR: &str = "Work history changed. Retry loading it.";
const NOT_CONNECTED_ERROR: &str = "Environment is not connected.";

struct Core {
    state: Arc<ThreadState>,
    /// The sequence of the last event these rows include.
    sequence: i64,
    /// The [`HistoryHold`]s that are alive, by their number.
    holds: Vec<(u64, HistoryReach)>,
    held_before: u64,
    awaiting_completion: bool,
}

struct ThreadCell {
    thread_id: String,
    core: Mutex<Core>,
    on_change: ChangeCallback,
}

impl ThreadCell {
    fn get(&self) -> Arc<ThreadState> {
        Arc::clone(&lock(&self.core).state)
    }

    /// Edits the state in one step and reports it, unless `edit` returns `None`.
    fn update<T>(&self, edit: impl FnOnce(&mut ThreadState, bool) -> Option<T>) -> Option<T> {
        let result = {
            let mut core = lock(&self.core);
            let mut state = ThreadState::clone(&core.state);
            state.history.held = reaches(&core.holds);
            let result = edit(&mut state, core.awaiting_completion)?;
            core.state = Arc::new(state);
            result
        };
        (self.on_change)();
        Some(result)
    }

    /// Changes who holds what, drops at once the rows that nobody needs any more, and
    /// reports that only when rows went.
    fn change_holds(&self, change: impl FnOnce(&mut Core)) {
        let dropped = {
            let mut core = lock(&self.core);
            change(&mut core);
            let held = reaches(&core.holds);
            if held == core.state.history.held {
                return;
            }
            let sequence = core.sequence;
            let state = Arc::make_mut(&mut core.state);
            state.history.held = held;
            state.trim_history(sequence)
        };
        if dropped {
            (self.on_change)();
        }
    }

    fn hold(self: &Arc<Self>, reach: HistoryReach) -> HistoryHold {
        let mut number = 0;
        self.change_holds(|core| {
            core.held_before += 1;
            number = core.held_before;
            core.holds.push((number, reach));
        });
        HistoryHold {
            cell: Arc::clone(self),
            number,
        }
    }

    fn set_status(&self, status: ThreadStatus, error: Option<&str>) {
        self.update(|state, _| {
            if state.status == status && state.error.as_deref() == error {
                return None;
            }
            state.status = status;
            state.error = error.map(str::to_owned);
            Some(())
        });
    }
}

pub(super) struct OpenThreadTask {
    cell: Arc<ThreadCell>,
    link: Link,
    _task: AbortOnDrop,
}

/// A thread the store keeps current while any clone of this handle lives.
#[derive(Clone)]
pub struct OpenThread(Arc<OpenThreadTask>);

fn reaches(holds: &[(u64, HistoryReach)]) -> Vec<HistoryReach> {
    holds.iter().map(|(_, reach)| reach.clone()).collect()
}

/// Keeps the rows of its reach while it lives ([`OpenThread::hold_history`]). Every view of a
/// thread shares it, so each reader has its own.
pub struct HistoryHold {
    cell: Arc<ThreadCell>,
    number: u64,
}

impl Drop for HistoryHold {
    fn drop(&mut self) {
        let number = self.number;
        self.cell
            .change_holds(|core| core.holds.retain(|(held, _)| *held != number));
    }
}

/// What [`OpenThread::load_earlier`] should fetch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum HistoryRequest {
    /// The page before the oldest loaded row, back to the start of a turn.
    #[default]
    Earlier,
    /// Everything back to this timeline entry, the conversation first.
    Through(String),
    /// The collapsed work of the row with this item id.
    Work(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryResult {
    Loaded,
    /// There is nothing to load, or the timeline changed under the request.
    Nothing,
    /// A page is already loading.
    Busy,
    /// Also in [`HistoryMeta::error`](super::HistoryMeta::error), except for collapsed work.
    Failed(String),
}

impl From<Arc<OpenThreadTask>> for OpenThread {
    fn from(task: Arc<OpenThreadTask>) -> Self {
        Self(task)
    }
}

impl OpenThread {
    pub(super) fn start(
        runtime: &tokio::runtime::Handle,
        link: Link,
        thread_id: &str,
        on_change: ChangeCallback,
    ) -> Self {
        let cell = Arc::new(ThreadCell {
            thread_id: thread_id.to_owned(),
            core: Mutex::new(Core {
                state: Arc::default(),
                sequence: 0,
                holds: Vec::new(),
                held_before: 0,
                awaiting_completion: false,
            }),
            on_change,
        });
        let sync = ThreadSync {
            cell: Arc::clone(&cell),
            clocks: Arc::clone(&link.clocks),
            socket_open_tried: false,
            socket_only: false,
            resuming: false,
            force_snapshot: false,
            http_misses: 0,
            held_items: Vec::new(),
            retries: Retries::default(),
        };
        let task = AbortOnDrop(runtime.spawn(follow(link.clone(), sync)));
        Self(Arc::new(OpenThreadTask {
            cell,
            link,
            _task: task,
        }))
    }

    pub(super) fn downgrade(&self) -> Weak<OpenThreadTask> {
        Arc::downgrade(&self.0)
    }

    pub fn thread_id(&self) -> &str {
        &self.0.cell.thread_id
    }

    /// The thread as of now.
    pub fn state(&self) -> Arc<ThreadState> {
        self.0.cell.get()
    }

    /// Keeps the rows of `reach` until the answer is dropped. Without a hold, a long chat
    /// keeps its latest turns only.
    pub fn hold_history(&self, reach: HistoryReach) -> HistoryHold {
        self.0.cell.hold(reach)
    }

    /// Fetches older rows into the timeline. Dropping the future cancels the load.
    pub async fn load_earlier(&self, request: HistoryRequest) -> HistoryResult {
        let cell = &*self.0.cell;
        let (through, work) = match &request {
            HistoryRequest::Earlier => (None, None),
            HistoryRequest::Through(entry) => (Some(entry.as_str()), None),
            HistoryRequest::Work(anchor) => (Some(anchor.as_str()), Some(anchor.as_str())),
        };
        let state = cell.get();
        let cursor = state.page_cursor(work);
        let (Some(mut cursor), Some(_)) = (cursor, &state.projection) else {
            return HistoryResult::Nothing;
        };
        if work.is_none() {
            if !state.history.has_more {
                return HistoryResult::Nothing;
            }
            let claimed = cell.update(|state, _| {
                if state.history.loading || state.history.cursor.as_ref() != Some(&cursor) {
                    return None;
                }
                state.history.loading = true;
                state.history.error = None;
                Some(())
            });
            if claimed.is_none() {
                return HistoryResult::Busy;
            }
        }
        let mut loading = LoadingGuard {
            cell,
            cursor: work.is_none().then(|| cursor.clone()),
        };
        let views: &[Option<&str>] = match request {
            HistoryRequest::Earlier => &[None],
            HistoryRequest::Through(_) => &[Some("conversation"), None],
            HistoryRequest::Work(_) => &[Some("work")],
        };
        let result = loop {
            match self.load_page(&cursor, views, through, work).await {
                Ok(Some(next)) => {
                    if work.is_none() {
                        loading.cursor = Some(next.clone());
                    }
                    cursor = next;
                }
                Ok(None) => break HistoryResult::Loaded,
                Err(Stop::Nothing) => break HistoryResult::Nothing,
                Err(Stop::Failed(message)) => break self.fail(&cursor, work, message),
            }
        };
        drop(loading);
        result
    }

    /// Loads the pages of one cursor. Returns the next cursor while the load should go on.
    async fn load_page(
        &self,
        cursor: &str,
        views: &[Option<&str>],
        through: Option<&str>,
        work: Option<&str>,
    ) -> Result<Option<String>, Stop> {
        let cell = &*self.0.cell;
        let mut next = None;
        for view in views {
            let session = self.0.link.session.borrow().clone();
            let session = session.ok_or_else(|| Stop::Failed(NOT_CONNECTED_ERROR.to_owned()))?;
            let mut query = vec![("cursor", cursor), ("compactIds", "1")];
            match through {
                None => query.push(("deferWork", "1")),
                Some(entry) => query.push(("throughEntryId", entry)),
            }
            if let Some(view) = view {
                query.push(("view", view));
            }
            let path = [
                "api",
                "orchestration",
                "threads",
                &cell.thread_id,
                "history",
            ];
            let page = session
                .http()
                .get(&path, &query, PAGE_TIMEOUT)
                .await
                .map_err(|error| Stop::Failed(error.to_string()))?;
            let page = HistoryPage::decode(page)
                .ok_or_else(|| Stop::Failed("Could not load earlier activity.".to_owned()))?;
            let complete = *view != Some("conversation");
            let keep_paging = complete
                && match (work, through) {
                    (Some(_), _) => page.next_cursor.is_some(),
                    (None, Some(_)) => false,
                    (None, None) => page.has_more && !page.starts_turn(),
                };
            if keep_paging
                && page
                    .next_cursor
                    .as_deref()
                    .is_none_or(|next| next == cursor)
            {
                return Err(Stop::Failed(
                    if work.is_some() {
                        "Work history did not advance."
                    } else {
                        "History did not advance."
                    }
                    .to_owned(),
                ));
            }
            cell.update(|state, _| {
                if state.page_cursor(work).as_deref() != Some(cursor) {
                    return None;
                }
                state.merge_page(&page, work, complete, keep_paging);
                Some(())
            })
            .ok_or_else(|| self.stale(work))?;
            next = page.next_cursor.filter(|_| keep_paging);
        }
        Ok(next)
    }

    /// The rows changed while a page was on its way, so it no longer fits.
    fn stale(&self, work: Option<&str>) -> Stop {
        if work.is_some() && self.0.cell.get().page_cursor(work).is_some() {
            Stop::Failed(WORK_HISTORY_CHANGED_ERROR.to_owned())
        } else {
            Stop::Nothing
        }
    }

    fn fail(&self, cursor: &str, work: Option<&str>, message: String) -> HistoryResult {
        let failed = self.0.cell.update(|state, _| {
            if work.is_some() || state.history.cursor.as_deref() != Some(cursor) {
                return None;
            }
            state.history.loading = false;
            state.history.error = Some(message.clone());
            Some(())
        });
        if failed.is_some() || work.is_some() {
            HistoryResult::Failed(message)
        } else {
            HistoryResult::Nothing
        }
    }
}

enum Stop {
    Nothing,
    Failed(String),
}

/// `clearActiveHistoryLoading` when a load is cancelled.
struct LoadingGuard<'a> {
    cell: &'a ThreadCell,
    cursor: Option<String>,
}

impl Drop for LoadingGuard<'_> {
    fn drop(&mut self) {
        if let Some(cursor) = self.cursor.take() {
            self.cell.update(|state, _| {
                if !state.history.loading || state.history.cursor.as_ref() != Some(&cursor) {
                    return None;
                }
                state.history.loading = false;
                Some(())
            });
        }
    }
}

struct ThreadSync {
    cell: Arc<ThreadCell>,
    clocks: Arc<Mutex<ServerClocks>>,
    /// A cold open tries the socket once; later ones ask HTTP, which tells a missing thread
    /// apart from a failed load.
    socket_open_tried: bool,
    socket_only: bool,
    resuming: bool,
    /// A replay this client cannot read fails the same way each time, so the next attempts load
    /// a snapshot until one applies.
    force_snapshot: bool,
    http_misses: u32,
    /// Items kept until the completion marker, so catching up shows once.
    held_items: Vec<Value>,
    retries: Retries,
}

impl ThreadSync {
    fn mark_synchronizing(&self) {
        if self.cell.get().status != ThreadStatus::Deleted {
            self.cell.set_status(ThreadStatus::Synchronizing, None);
        }
    }

    fn set_error(&self, message: &str) {
        lock(&self.cell.core).awaiting_completion = false;
        let status = self.cell.get().status_without_live_data();
        self.cell.set_status(status, Some(message));
    }

    fn set_deleted(&self) {
        lock(&self.cell.core).awaiting_completion = false;
        self.cell.update(|state, _| {
            *state = ThreadState::deleted();
            Some(())
        });
    }

    fn install(&self, snapshot: Value) -> bool {
        let sequence = self
            .cell
            .update(|state, waiting| state.install(snapshot, waiting));
        if let Some(sequence) = sequence {
            lock(&self.cell.core).sequence = sequence;
        }
        sequence.is_some()
    }

    fn failed_socket_only_open(&self) -> bool {
        self.socket_only && self.cell.get().projection.is_none()
    }

    async fn load_over_http(&self, session: &Session) -> Result<(), HttpError> {
        let path = [
            "api",
            "orchestration",
            "threads",
            &self.cell.thread_id,
            "bounded",
        ];
        let query = [
            ("compactTurnItems", "1"),
            ("dedupeBodies", "1"),
            ("compactIds", "1"),
            ("deferWork", "1"),
        ];
        let snapshot = session.http().get(&path, &query, PAGE_TIMEOUT).await?;
        // An unreadable snapshot leaves the thread to the socket, as a failed load does.
        self.install(snapshot);
        Ok(())
    }

    /// Applies events as one change. `live` tells news from a replay, whose times may predate a
    /// correction of the server's clock.
    fn apply_events(
        &mut self,
        session: &Session,
        events: Vec<Value>,
        live: bool,
    ) -> Result<Flow, Unreadable> {
        let mut sequence = lock(&self.cell.core).sequence;
        let mut fresh = Vec::new();
        for mut item in events {
            let next = item.get("sequence").map(number).ok_or(Unreadable)?;
            if next <= sequence {
                continue;
            }
            sequence = next;
            let event = item.get_mut("event").map(Value::take).ok_or(Unreadable)?;
            let occurred_at = event.get("occurredAt").and_then(Value::as_str);
            if live && let Some(at) = occurred_at.and_then(parse_iso_millis) {
                lock(&self.clocks).observe(session.environment_id(), at as f64, now_ms() as f64);
            }
            fresh.push((next, event));
        }
        lock(&self.cell.core).sequence = sequence;
        let mut stopped = None;
        self.cell.update(|state, waiting| {
            let mut changed = false;
            for (sequence, mut event) in fresh {
                match state.apply_event(sequence, &mut event, waiting) {
                    EventResult::Applied => changed = true,
                    EventResult::Unchanged => {}
                    result => {
                        stopped = Some(result);
                        break;
                    }
                }
            }
            changed.then_some(())
        });
        match stopped {
            Some(EventResult::NeedsSnapshot) => {
                self.force_snapshot = true;
                return Ok(Flow::Resubscribe);
            }
            Some(_) => self.set_deleted(),
            None => {}
        }
        Ok(Flow::Continue)
    }

    fn finish_catch_up(&self) {
        self.cell.update(|state, _| {
            let settles = state.projection.is_some()
                && state.error.is_none()
                && !matches!(state.status, ThreadStatus::Deleted | ThreadStatus::Live);
            settles.then(|| state.status = ThreadStatus::Live)
        });
    }
}

impl Subscription for ThreadSync {
    const METHOD: &'static str = "orchestration.subscribeThread";

    fn phase(&mut self, phase: Phase) {
        let state = self.cell.get();
        match phase {
            Phase::Ready => self.retries.session_started(),
            Phase::Synchronizing => {}
            Phase::Disconnected => {
                lock(&self.cell.core).awaiting_completion = false;
                let status = state.status_without_live_data();
                self.cell.set_status(status, state.error.as_deref());
                return;
            }
        }
        if state.error.is_none()
            && !matches!(state.status, ThreadStatus::Live | ThreadStatus::Deleted)
        {
            self.cell.set_status(ThreadStatus::Synchronizing, None);
        }
    }

    async fn input(&mut self, session: &Session) -> Input {
        self.held_items.clear();
        let state = self.cell.get();
        // A delete event cleared this thread for good; a 404 may only mean "not created yet".
        if state.status == ThreadStatus::Deleted && self.http_misses == 0 {
            return Input::Park;
        }
        lock(&self.cell.core).awaiting_completion = true;
        self.mark_synchronizing();
        let cold = state.projection.is_none();
        let pages_snapshots = session.server_config().is_some_and(|config| {
            config.get("threadSnapshotPagination") == Some(&Value::Bool(true))
        });
        // A server that pages snapshots sends the same bounded window over the socket.
        self.socket_only =
            cold && pages_snapshots && !std::mem::replace(&mut self.socket_open_tried, true);
        if cold && !self.socket_only {
            match self.load_over_http(session).await {
                Ok(()) => self.http_misses = 0,
                Err(HttpError::NotFound { .. }) => {
                    if self.cell.get().status != ThreadStatus::Deleted {
                        self.set_deleted();
                    }
                    let delay = retry_delay(&mut self.http_misses);
                    tokio::time::sleep(delay).await;
                    return Input::Again;
                }
                Err(_) => {}
            }
        }
        self.resuming = !self.force_snapshot && self.cell.get().projection.is_some();
        let mut input = json!({
            "threadId": self.cell.thread_id,
            "requestCompletionMarker": true,
            "acceptBoundedSnapshot": true,
            "acceptDeferredWork": true,
            "acceptCompactTurnItems": true,
            "acceptCompactIds": true,
            "acceptDedupedBodies": true,
        });
        if self.resuming {
            input["afterSequence"] = lock(&self.cell.core).sequence.into();
        }
        Input::Subscribe(input)
    }

    fn receive(&mut self, session: &Session, items: Vec<Value>) -> Result<Flow, Unreadable> {
        self.held_items.extend(items);
        let mut live = !lock(&self.cell.core).awaiting_completion;
        let is_marker =
            |item: &Value| item.get("kind").and_then(Value::as_str) == Some("synchronized");
        let marker = self.held_items.iter().position(is_marker);
        if !live && marker.is_none() {
            if self.cell.get().status == ThreadStatus::Live {
                self.cell.set_status(ThreadStatus::Synchronizing, None);
            }
            return Ok(Flow::Continue);
        }
        // Cleared first, so the items before the marker already show as live.
        lock(&self.cell.core).awaiting_completion = false;
        let mut events = Vec::new();
        for item in std::mem::take(&mut self.held_items) {
            let kind = item.get("kind").and_then(Value::as_str).ok_or(Unreadable)?;
            if kind == "event" {
                events.push(item);
                continue;
            }
            let ends_catch_up = kind == "synchronized";
            let is_snapshot = kind == "snapshot";
            if let Flow::Resubscribe =
                self.apply_events(session, std::mem::take(&mut events), live)?
            {
                return Ok(Flow::Resubscribe);
            }
            if ends_catch_up {
                live = true;
                self.finish_catch_up();
            } else if is_snapshot {
                if !self.install(item) {
                    return Err(Unreadable);
                }
                self.force_snapshot = false;
            }
        }
        if let Flow::Resubscribe = self.apply_events(session, events, live)? {
            return Ok(Flow::Resubscribe);
        }
        self.retries.received();
        Ok(Flow::Continue)
    }

    fn failed(&mut self, error: &RpcError) -> Retry {
        match error {
            RpcError::Disconnected | RpcError::Overflow | RpcError::Interrupted => {
                self.retries.stream()
            }
            RpcError::Fail(_) => {
                let parks = error.is_authorization_failure();
                if parks || !self.failed_socket_only_open() {
                    self.set_error(error.message().unwrap_or(THREAD_SYNC_ERROR));
                }
                if parks {
                    Retry::Park
                } else {
                    self.retries.expected()
                }
            }
            RpcError::Die(_) => {
                if self.failed_socket_only_open() {
                    self.socket_only = false;
                    return Retry::Now;
                }
                self.force_snapshot = true;
                if std::mem::take(&mut self.resuming) {
                    return Retry::Now;
                }
                self.set_error(THREAD_SYNC_ERROR);
                self.retries.defect()
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn a_hold_reports_a_change_only_when_rows_went() {
        let told = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&told);
        let cell = Arc::new(ThreadCell {
            thread_id: "t".into(),
            core: Mutex::new(Core {
                state: Arc::default(),
                sequence: 0,
                holds: Vec::new(),
                held_before: 0,
                awaiting_completion: false,
            }),
            on_change: Arc::new(move || {
                count.fetch_add(1, Ordering::Relaxed);
            }),
        });
        let turn = |turn: usize| {
            let item = json!({"id": format!("u{turn}"), "threadId": "t", "ordinal": turn,
                "type": "user_message"});
            json!({"visibility": "local", "sourceThreadId": "t", "sourceItemId": item["id"],
                "item": item})
        };
        let mut projection = json!({"thread": {"id": "t"},
            "visibleTurnItems": (0..11).map(turn).collect::<Vec<_>>()});
        for key in [
            "runs",
            "attempts",
            "nodes",
            "subagents",
            "providerSessions",
            "providerThreads",
            "providerTurns",
            "runtimeRequests",
            "messages",
            "plans",
            "turnItems",
            "checkpointScopes",
            "checkpoints",
            "contextHandoffs",
            "contextTransfers",
        ] {
            projection[key] = json!([]);
        }
        let held = |cell: &Arc<ThreadCell>| cell.hold(HistoryReach::All);
        let (one, two) = (held(&cell), held(&cell));
        let snapshot = json!({"snapshotSequence": 1, "hasMoreHistory": false,
            "projection": projection});
        cell.update(|state, waiting| state.install(snapshot, waiting));
        assert_eq!(cell.get().history.held.len(), 2);
        let rows = |cell: &ThreadCell| {
            let state = cell.get();
            state.projection.as_ref().unwrap().visible_turn_items.len()
        };
        let before = told.load(Ordering::Relaxed);
        drop(one);
        assert_eq!((told.load(Ordering::Relaxed), rows(&cell)), (before, 11));
        drop(two);
        assert_eq!(
            (told.load(Ordering::Relaxed), rows(&cell)),
            (before + 1, 10)
        );
        drop(held(&cell));
        assert_eq!(told.load(Ordering::Relaxed), before + 1);
    }
}
