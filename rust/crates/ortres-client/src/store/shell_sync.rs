//! `state/shell.ts`: loads the project and thread lists over HTTP, then follows them on the
//! socket from the loaded cursor.

use super::row::number;
use super::shell_reducer::ShellSnapshot;
use super::subscription::{Flow, Input, Phase, Retries, Retry, Subscription, Unreadable};
use crate::connection::{ChangeCallback, RpcError, Session, lock, now_ms};
use crate::issue_list::parse_iso_millis;
use crate::server_clock::ServerClocks;
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(20);
/// `CACHE_RESUME_MAX_AGE_MILLIS`: replay does not refresh rows the server recomputed, so drift
/// grows with the age of the last snapshot.
const RESUME_MAX_AGE_MS: u64 = 12 * 60 * 60 * 1_000;
const SYNCHRONIZATION_ERROR: &str = "Could not synchronize environment data.";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ShellStatus {
    /// Nothing loaded yet.
    #[default]
    Empty,
    /// The rows are from before the connection was lost.
    Cached,
    Synchronizing,
    Live,
}

#[derive(Clone, Debug, Default)]
pub struct ShellState {
    pub snapshot: Option<ShellSnapshot>,
    pub status: ShellStatus,
    pub error: Option<String>,
}

impl ShellState {
    fn status_without_live_data(&self) -> ShellStatus {
        if self.snapshot.is_some() {
            ShellStatus::Cached
        } else {
            ShellStatus::Empty
        }
    }
}

/// The published state.
pub(super) struct ShellCell {
    state: Mutex<Arc<ShellState>>,
    /// Held from reading the state to setting the next one, so a write cannot undo another.
    writer: Mutex<()>,
    on_change: ChangeCallback,
}

impl ShellCell {
    pub fn new(on_change: ChangeCallback) -> Self {
        Self {
            state: Mutex::default(),
            writer: Mutex::default(),
            on_change,
        }
    }

    pub fn get(&self) -> Arc<ShellState> {
        Arc::clone(&lock(&self.state))
    }

    fn set(&self, state: ShellState) {
        *lock(&self.state) = Arc::new(state);
        (self.on_change)();
    }

    /// Changes the held rows from outside the subscription.
    pub fn edit(&self, edit: impl FnOnce(&mut ShellSnapshot) -> bool) -> bool {
        let _writer = lock(&self.writer);
        let mut next = ShellState::clone(&self.get());
        let changed = next.snapshot.as_mut().is_some_and(edit);
        if changed {
            self.set(next);
        }
        changed
    }

    fn set_status(&self, status: ShellStatus, error: Option<&str>) {
        let _writer = lock(&self.writer);
        let current = self.get();
        if current.status != status || current.error.as_deref() != error {
            self.set(ShellState {
                snapshot: current.snapshot.clone(),
                status,
                error: error.map(str::to_owned),
            });
        }
    }
}

/// `ShellOriginIdentity`: what held rows descend from. A different server build or migration can
/// change rows without events.
#[derive(Clone, PartialEq)]
struct Identity {
    server_version: Option<String>,
    database_migration: Value,
    omit_idle_subagents: bool,
    omit_older_settled: bool,
}

impl Identity {
    fn of(config: &Value) -> Self {
        let environment = config.get("environment");
        let member = |key| environment.and_then(|environment| environment.get(key));
        let flag = |key| config.get(key) == Some(&Value::Bool(true));
        let omit_idle_subagents = flag("shellThreadFamilies");
        Self {
            server_version: member("serverVersion")
                .and_then(Value::as_str)
                .map(str::to_owned),
            database_migration: member("databaseMigration").cloned().unwrap_or_default(),
            omit_idle_subagents,
            omit_older_settled: flag("shellOlderSettled") && omit_idle_subagents,
        }
    }
}

pub(super) struct ShellSync {
    cell: Arc<ShellCell>,
    clocks: Arc<Mutex<ServerClocks>>,
    /// The identity of this subscription.
    identity: Option<Identity>,
    /// The snapshot the held rows descend from and when it was taken; `snapshot-required`
    /// drops it.
    origin: Option<(Identity, u64)>,
    awaiting_completion: bool,
    retries: Retries,
}

impl ShellSync {
    pub fn new(cell: Arc<ShellCell>, clocks: Arc<Mutex<ServerClocks>>) -> Self {
        Self {
            cell,
            clocks,
            identity: None,
            origin: None,
            awaiting_completion: false,
            retries: Retries::default(),
        }
    }

    /// `canResumeFrom` for the rows held now; their cursor when they can.
    fn resume_cursor(&self) -> Option<i64> {
        let (origin, taken_at) = self.origin.as_ref()?;
        let fresh = now_ms()
            .checked_sub(*taken_at)
            .is_some_and(|age| age < RESUME_MAX_AGE_MS);
        if !fresh || self.identity.as_ref() != Some(origin) {
            return None;
        }
        self.cell.get().snapshot.as_ref().map(|held| held.sequence)
    }

    /// Replaces the rows over HTTP. Returns the snapshot's cursor and the name of its repository
    /// identities; `None` leaves the snapshot to the socket.
    async fn load(
        &mut self,
        session: &Session,
        identity: &Identity,
    ) -> Option<(i64, Option<Value>)> {
        let mut query = Vec::new();
        if identity.omit_idle_subagents {
            query.push(("omitIdleSubagents", "1"));
        }
        if identity.omit_older_settled {
            query.push(("omitOlderSettled", "1"));
        }
        let answer = session
            .http()
            .get(&["api", "orchestration", "shell"], &query, SNAPSHOT_TIMEOUT)
            .await;
        let mut answer = answer.ok()?;
        let project_identities = answer
            .get_mut("projectIdentities")
            .map(Value::take)
            .filter(Value::is_string);
        let writer = lock(&self.cell.writer);
        let mut next = ShellState::clone(&self.cell.get());
        let snapshot = ShellSnapshot::replace(next.snapshot.as_ref(), answer)?;
        let sequence = snapshot.sequence;
        next.snapshot = Some(snapshot);
        // No socket has confirmed it yet, so it never makes the shell live.
        next.status = ShellStatus::Synchronizing;
        next.error = None;
        self.origin = Some((identity.clone(), now_ms()));
        self.cell.set(next);
        drop(writer);
        Some((sequence, project_identities))
    }

    fn observe_clock(&self, session: &Session, thread: Option<&Value>) {
        let updated_at = thread
            .and_then(|thread| thread.get("updatedAt"))
            .and_then(Value::as_str)
            .and_then(parse_iso_millis);
        if let Some(updated_at) = updated_at {
            lock(&self.clocks).observe(
                session.environment_id(),
                updated_at as f64,
                now_ms() as f64,
            );
        }
    }

    fn set_error(&mut self) {
        self.awaiting_completion = false;
        let status = self.cell.get().status_without_live_data();
        self.cell.set_status(status, Some(SYNCHRONIZATION_ERROR));
    }
}

impl Subscription for ShellSync {
    const METHOD: &'static str = "orchestration.subscribeShell";

    fn phase(&mut self, phase: Phase) {
        let current = self.cell.get();
        match phase {
            Phase::Ready => {
                self.retries.session_started();
                if current.status != ShellStatus::Live {
                    self.cell.set_status(ShellStatus::Synchronizing, None);
                }
            }
            Phase::Synchronizing => self.cell.set_status(ShellStatus::Synchronizing, None),
            Phase::Disconnected => {
                self.awaiting_completion = false;
                let status = current.status_without_live_data();
                self.cell.set_status(status, current.error.as_deref());
            }
        }
    }

    async fn input(&mut self, session: &Session) -> Input {
        let config = session.server_config().unwrap_or_default();
        let identity = Identity::of(&config);
        self.identity = Some(identity.clone());
        self.awaiting_completion = true;
        self.cell.set_status(ShellStatus::Synchronizing, None);

        let mut input = Map::new();
        if identity.omit_idle_subagents {
            input.insert("omitIdleSubagents".into(), true.into());
        }
        if identity.omit_older_settled {
            input.insert("omitOlderSettled".into(), true.into());
        }
        input.insert("requestCompletionMarker".into(), true.into());
        if let Some(cursor) = self.resume_cursor() {
            input.insert("afterSequence".into(), cursor.into());
            // Only rows held from before may be refused, so a refusal cannot loop.
            input.insert("httpSnapshotFallback".into(), true.into());
        } else if let Some((cursor, project_identities)) = self.load(session, &identity).await {
            input.insert("afterSequence".into(), cursor.into());
            if let Some(identities) = project_identities {
                input.insert("knownProjectIdentities".into(), identities);
            }
        }
        Input::Subscribe(json!(input))
    }

    fn receive(&mut self, session: &Session, items: Vec<Value>) -> Result<Flow, Unreadable> {
        let cell = Arc::clone(&self.cell);
        let _writer = lock(&cell.writer);
        let current = cell.get();
        let mut next = ShellState::clone(&current);
        let mut changed = false;
        let mut snapshot_required = false;
        let mut origin = None;
        for mut item in items {
            match item.get("kind").and_then(Value::as_str).ok_or(Unreadable)? {
                "snapshot-required" => snapshot_required = true,
                "synchronized" => {
                    self.awaiting_completion = false;
                    if next.snapshot.is_some() {
                        next.status = ShellStatus::Live;
                        next.error = None;
                        changed = true;
                    }
                }
                "snapshot" => {
                    let snapshot = item
                        .get_mut("snapshot")
                        .map(Value::take)
                        .ok_or(Unreadable)?;
                    let roots = item
                        .get("resolvedRepositoryIdentityRoots")
                        .and_then(Value::as_array);
                    match (roots, next.snapshot.as_mut()) {
                        (Some(roots), Some(held)) => held.enrich(&snapshot, roots),
                        (roots, _) => {
                            next.snapshot = Some(
                                ShellSnapshot::replace(next.snapshot.as_ref(), snapshot)
                                    .ok_or(Unreadable)?,
                            );
                            if roots.is_none() {
                                origin = self.identity.clone().map(|identity| (identity, now_ms()));
                            }
                        }
                    }
                    next.status = self.status_after_change();
                    next.error = None;
                    changed = true;
                }
                kind => {
                    let live_thread = kind == "thread.updated" && !self.awaiting_completion;
                    let Some(held) = next.snapshot.as_mut() else {
                        continue;
                    };
                    if live_thread && item.get("sequence").map_or(0, number) > held.sequence {
                        self.observe_clock(session, item.get("thread"));
                    }
                    if held.apply(&mut item) {
                        next.status = self.status_after_change();
                        next.error = None;
                        changed = true;
                    }
                }
            }
        }
        if let Some(origin) = origin {
            self.origin = Some(origin);
        }
        if changed {
            self.cell.set(next);
        }
        self.retries.received();
        if snapshot_required {
            // The rows stay on screen while a new snapshot loads.
            self.origin = None;
            return Ok(Flow::Resubscribe);
        }
        Ok(Flow::Continue)
    }

    fn failed(&mut self, error: &RpcError) -> Retry {
        match error {
            RpcError::Disconnected | RpcError::Overflow | RpcError::Interrupted => {
                self.retries.stream()
            }
            RpcError::Fail(_) => {
                self.set_error();
                if error.is_authorization_failure() {
                    Retry::Park
                } else {
                    self.retries.expected()
                }
            }
            RpcError::Die(_) => {
                self.set_error();
                self.retries.defect()
            }
        }
    }
}

impl ShellSync {
    fn status_after_change(&self) -> ShellStatus {
        if self.awaiting_completion {
            ShellStatus::Synchronizing
        } else {
            ShellStatus::Live
        }
    }
}
