#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! The orchestrator on the real store, event sink and outbox, for tests. Its clock stands still,
//! its ids count, and its providers answer questions but never run.
//!
//! ```ignore
//! let world = World::new().await;
//! world.dispatch(&create("a", json!({}))).await.unwrap();
//! world.dispatch(&message("a", "1", json!({}))).await.unwrap();
//! world.running("a", 1).await;
//! world.ended("a", 1, "completed").await;
//! assert_eq!(world.thread("a").await["settledAt"], Value::Null);
//! ```

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use futures::FutureExt;
use futures::future::{join, join_all};
use ortres_store::control_reads::ControlReadError;
use ortres_store::payload_scalars::format_iso_millis;
use ortres_store::thread_pull_requests::ChangeRequestHosts;
use rusqlite::Connection;
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::OrchestratorV2DispatchResult;
use super::closure::is_unported;
use super::errors::OrchestratorError;
use super::helpers::{list, spread, text};
use super::mode_limit::{modes, with_dispatch_mode_limit};
use super::service::{self, OrchestratorV2};
use super::services::{OrchestratorServices, OutputSchemas};
use crate::context_handoff_service::make_context_handoff_service;
use crate::dispatch_mode_limit::{DispatchModeLimitValue, DispatchModes};
use crate::effect_outbox::{EffectOutboxV2Shape, OrchestrationEffectV2};
use crate::event_sink::sql_context::{self, EventSinkOptions, SqlEventSink};
use crate::event_sink::test_fixture::database;
use crate::event_sink::write_effect::{CommitProjectCommandInput, WriteWithEffectsInput};
use crate::projection_replay;
use crate::provider_session_manager::ProviderSessionClock;
use crate::runtime_policy::{self, ManagedRuntimeCeiling};
use crate::sql_client::SqlClient;
use crate::sql_client::tests::DatabaseFolder;
use crate::thread_command_executor::{self, ThreadCommandExecutor};
use crate::thread_find::{FindIndexRow, ThreadFind};
use ortres_provider::provider_core::server_provider_continuation_requests::{
    self, ProviderContinuationRequest, ProviderContinuationRequests,
};

pub(crate) mod clock;
pub mod commands;
mod provider_events;
mod recorded_service;
mod restart;
pub mod services;
mod tests;

use clock::WorldClock;
#[allow(unused_imports)]
pub use commands::{PROJECT, claude, codex, create, message, on, queue};
use services::{
    WorldAdapters, WorldHosts, WorldIds, WorldOutputSchemas, WorldProjects, WorldRestoreSafety,
    WorldSessions, WorldSettings, WorldTaskFolders, canonicalize_git_cafe_pull_request_url,
};

/// 2026-05-01T00:00:00.000Z.
const START: i64 = 1_777_593_600_000;
/// Turns of the runtime without a reaction before nothing more can start one.
const QUIET_TURNS: usize = 50;
/// Turns of the runtime after which a command waits for something that never comes.
const STUCK_TURNS: usize = 100_000;

pub struct WorldOptions {
    /// `limits.maxRuntimeMode` of the policy of the organization Acme.
    pub max_runtime_mode: Option<&'static str>,
    /// Server settings that differ from the defaults, which these are without.
    pub settings: Value,
    pub output_schemas: Arc<dyn OutputSchemas>,
    /// The hosts whose pull request URLs the store and the orchestrator can parse.
    pub change_request_hosts: Arc<dyn ChangeRequestHosts + Send + Sync>,
    /// Whether [`PROJECT`] exists from the start.
    pub project: bool,
    /// Whether reads have their own connection to a database file, as on a server.
    pub reader: bool,
}

impl Default for WorldOptions {
    fn default() -> Self {
        Self {
            max_runtime_mode: None,
            settings: json!({}),
            output_schemas: Arc::new(WorldOutputSchemas),
            change_request_hosts: Arc::new(WorldHosts),
            project: true,
            reader: false,
        }
    }
}

pub struct World {
    pub orchestrator: Arc<OrchestratorV2>,
    pub sink: Arc<SqlEventSink>,
    /// The locks of the orchestrator. A test that holds one keeps commands of that thread waiting.
    pub thread_dispatch: Arc<ThreadCommandExecutor>,
    pub sessions: Arc<WorldSessions>,
    pub settings: Arc<WorldSettings>,
    pub task_folders: Arc<WorldTaskFolders>,
    pub restore_safety: Arc<WorldRestoreSafety>,
    pub clock: Arc<WorldClock>,
    pub sql: SqlClient,
    continuations: ProviderContinuationRequests,
    seeded: AtomicU64,
    /// After everything that has the database open.
    _folder: Option<DatabaseFolder>,
}

/// The same database in a file, with a connection that writes and one that only reads.
fn with_own_reader(folder: &DatabaseFolder) -> SqlClient {
    let writer = folder.writer();
    database()
        .execute("VACUUM INTO ?1", [writer.path()])
        .unwrap();
    writer.pragma_update(None, "journal_mode", "wal").unwrap();
    writer.pragma_update(None, "synchronous", "off").unwrap();
    SqlClient::new(writer).with_reader(folder.reader())
}

/// The timeline index of a thread that no other thread shows items in.
fn find_index(
    connection: &Connection,
    thread_id: &str,
) -> Result<Vec<FindIndexRow>, ControlReadError> {
    let mut statement = connection
        .prepare(
            "SELECT thread_id, turn_item_id, type, run_id
             FROM orchestration_v2_projection_turn_items
             WHERE thread_id = ? ORDER BY ordinal, turn_item_id",
        )
        .unwrap();
    let rows = statement.query_map([thread_id], |row| {
        Ok(FindIndexRow {
            source_thread_id: row.get(0)?,
            source_item_id: row.get(1)?,
            item_type: row.get(2)?,
            run_id: row.get(3)?,
        })
    });
    Ok(rows.unwrap().collect::<Result<_, _>>().unwrap())
}

impl World {
    pub async fn new() -> Self {
        Self::with(WorldOptions::default()).await
    }

    pub async fn with(options: WorldOptions) -> Self {
        let folder = options.reader.then(DatabaseFolder::new);
        let sql = match &folder {
            None => SqlClient::new(database()),
            Some(folder) => with_own_reader(folder),
        };
        let clock = Arc::new(WorldClock::default());
        clock.set(START);
        let sink_clock = Arc::clone(&clock);
        let sink = Arc::new(sql_context::layer(
            sql.clone(),
            EventSinkOptions {
                hosts: Arc::clone(&options.change_request_hosts),
                now: Arc::new(move || sink_clock.now()),
                batch_provider_commits: true,
                is_viewed: Arc::new(|_| false),
            },
        ));
        let ids = Arc::new(WorldIds::default());
        let managed_policy = options.max_runtime_mode.map(|mode| ManagedRuntimeCeiling {
            organization: "Acme".to_owned(),
            max_runtime_mode: Some(serde_json::from_value(json!(mode)).unwrap()),
        });
        let thread_dispatch = Arc::new(thread_command_executor::layer());
        let sessions = Arc::new(WorldSessions::default());
        let settings = Arc::new(WorldSettings::default());
        *settings.values.lock().unwrap() = options.settings.as_object().unwrap().clone();
        let task_folders = Arc::new(WorldTaskFolders::default());
        let restore_safety = Arc::new(WorldRestoreSafety::default());
        let continuations = server_provider_continuation_requests::layer();
        let orchestrator = service::layer(OrchestratorServices {
            sql: sql.clone(),
            event_sink: Arc::clone(&sink),
            id_allocator: ids.clone(),
            thread_dispatch: Arc::clone(&thread_dispatch),
            provider_adapters: Arc::new(WorldAdapters),
            provider_sessions: sessions.clone(),
            context_handoff_service: make_context_handoff_service::layer(ids),
            runtime_policy: runtime_policy::from_project_store(
                Arc::new(WorldProjects(sql.clone())),
                managed_policy.clone(),
            ),
            server_settings: settings.clone(),
            managed_policy,
            task_folder_store: task_folders.clone(),
            is_managed_worktree_path: Arc::new(|_| Box::pin(async { false })),
            continuation_requests: continuations.clone(),
            output_schemas: options.output_schemas,
            change_request_hosts: options.change_request_hosts,
            canonicalize_git_cafe_pull_request_url: Arc::new(
                canonicalize_git_cafe_pull_request_url,
            ),
            checkpoint_restore_safety: restore_safety.clone(),
            clock: clock.clone(),
            render_attachment_ids: Arc::new(|_, _| Vec::new()),
            thread_find: ThreadFind::new(sql.clone(), Arc::new(find_index)),
            cwd: "/server".to_owned(),
        })
        .await
        .unwrap();
        let world = Self {
            orchestrator: Arc::new(orchestrator),
            sink,
            thread_dispatch,
            sessions,
            settings,
            task_folders,
            restore_safety,
            clock,
            sql,
            continuations,
            seeded: AtomicU64::new(0),
            _folder: folder,
        };
        if options.project {
            world.project(PROJECT).await;
        }
        world
    }

    /// `DateTime.now`.
    pub fn iso(&self) -> String {
        format_iso_millis(self.clock.now())
    }

    /// `Clock.currentTimeMillis`.
    pub fn clock_millis(&self) -> i64 {
        self.clock.now()
    }

    pub fn advance(&self, millis: i64) {
        self.clock.set(self.clock.now() + millis);
    }

    /// The time at which the next [`Self::write`] happens.
    fn next_iso(&self) -> String {
        format_iso_millis(self.clock.now() + 1000)
    }

    /// Lets every reaction to what is stored run. It fails when one cannot end, such as while the
    /// test holds its thread's lock; use [`Self::turns`] then.
    pub async fn settled(&self) {
        let mut quiet = 0;
        for _ in 0..STUCK_TURNS {
            tokio::task::yield_now().await;
            quiet = if self.orchestrator.reactions.running() == 0 {
                quiet + 1
            } else {
                0
            };
            if quiet == QUIET_TURNS {
                return;
            }
        }
        panic!("a reaction of the orchestrator did not end");
    }

    /// Lets every task go on until it waits for a lock or the clock.
    pub async fn turns(&self) {
        for _ in 0..QUIET_TURNS {
            tokio::task::yield_now().await;
        }
    }

    /// Sends a command a second after the last one, and lets the reactions to it run.
    pub async fn dispatch(
        &self,
        command: &Value,
    ) -> Result<OrchestratorV2DispatchResult, OrchestratorError> {
        self.advance(1000);
        let result = self.ends(self.orchestrator.dispatch(command)).await;
        self.settled().await;
        result
    }

    /// [`Self::dispatch`] of a command that must fail.
    pub async fn refused(&self, command: &Value) -> OrchestratorError {
        let error = self.dispatch(command).await.expect_err("the command fails");
        assert!(!is_unported(&error), "not ported: {error:?}");
        error
    }

    /// Dispatches `commands` at once: each reads that it has no receipt before any goes on, and
    /// from there they take turns at the database.
    pub async fn race(
        &self,
        commands: &[Value],
    ) -> Vec<Result<OrchestratorV2DispatchResult, OrchestratorError>> {
        self.advance(1000);
        let held = self.hold_database().await;
        let race = join_all(
            commands
                .iter()
                .map(|command| self.orchestrator.dispatch(command)),
        );
        let release = async {
            self.turns().await;
            drop(held);
        };
        let (results, ()) = self.ends(join(race, release)).await;
        self.settled().await;
        results
    }

    /// Everything that reads or writes the database waits in line until the answer is dropped.
    pub async fn hold_database(&self) -> oneshot::Sender<()> {
        let (release, released) = oneshot::channel::<()>();
        let sql = self.sql.clone();
        tokio::spawn(async move {
            let held = async {
                let _ = released.await;
                Ok::<_, rusqlite::Error>(())
            };
            sql.with_transaction(held).await.unwrap();
        });
        self.turns().await;
        release
    }

    /// `effect`, which must not wait for something that never comes, such as a lock it holds.
    pub async fn ends<T>(&self, effect: impl Future<Output = T>) -> T {
        let stuck = async {
            for _ in 0..STUCK_TURNS {
                tokio::task::yield_now().await;
            }
        };
        tokio::select! {
            biased;
            result = effect => result,
            () = stuck => panic!("it waits for something that never comes"),
        }
    }

    /// [`Self::dispatch`] by a caller that may not go above `limit`, a `{ runtimeMode,
    /// interactionMode }`.
    pub async fn dispatch_limited(
        &self,
        limit: &Value,
        command: &Value,
    ) -> Result<OrchestratorV2DispatchResult, OrchestratorError> {
        with_dispatch_mode_limit(caller_limit(limit), self.dispatch(command)).await
    }

    /// Stores events as the provider side does, a second after the last operation, and lets the
    /// reactions to them run. `id` and `occurredAt` are filled in.
    pub async fn write(&self, events: Vec<Value>) -> Vec<Value> {
        let stored = self.write_unsettled(events).await;
        self.settled().await;
        stored
    }

    /// [`Self::write`] while the test holds a lock that the reactions wait for.
    pub async fn write_unsettled(&self, events: Vec<Value>) -> Vec<Value> {
        self.advance(1000);
        let events = events.into_iter().map(|event| {
            let id = self.seeded.fetch_add(1, Ordering::SeqCst) + 1;
            let seeded = json!({"id": format!("event:seeded:{id}"), "occurredAt": self.iso()});
            spread(&seeded, event)
        });
        let input = WriteWithEffectsInput {
            events: events.collect(),
            ..WriteWithEffectsInput::default()
        };
        self.sink.write_with_effects(input).await.unwrap()
    }

    /// Creates a project at `/work/<id>`.
    pub async fn project(&self, project_id: &str) {
        let now = self.iso();
        let command_id = format!("command:project:{project_id}");
        let event = json!({
            "eventId": format!("event:project:{project_id}"),
            "aggregateKind": "project",
            "aggregateId": project_id,
            "occurredAt": now,
            "commandId": command_id,
            "causationEventId": null,
            "correlationId": null,
            "metadata": {},
            "type": "project.created",
            "payload": {
                "projectId": project_id,
                "title": "Project",
                "workspaceRoot": format!("/work/{project_id}"),
                "defaultModelSelection": null,
                "scripts": [],
                "createdAt": now,
                "updatedAt": now,
            },
        });
        let input = CommitProjectCommandInput {
            command_id,
            project_id: project_id.to_owned(),
            command_type: "project.created".to_owned(),
            accepted_at: now,
            event,
        };
        self.sink.commit_project_command(input).await.unwrap();
    }

    /// Makes the projections again from the event log.
    pub async fn rebuild(&self) {
        assert!(projection_replay::rebuild(&self.sql, &self.sink, &WorldHosts).await);
    }

    /// `getThreadProjection`.
    pub async fn projection(&self, thread_id: &str) -> Value {
        let projection = self.orchestrator.get_thread_projection(thread_id).await;
        projection.unwrap()
    }

    /// `getThreadShell`.
    pub async fn shell(&self, thread_id: &str) -> Option<Value> {
        self.orchestrator.get_thread_shell(thread_id).await.unwrap()
    }

    /// `getThreadEventSequence`.
    #[allow(clippy::cast_possible_truncation)]
    pub async fn sequence(&self, thread_id: &str) -> i64 {
        let sequence = self.orchestrator.get_thread_event_sequence(thread_id).await;
        sequence.unwrap() as i64
    }

    /// The record of a thread, a deleted one included.
    pub async fn thread(&self, thread_id: &str) -> Value {
        self.projection(thread_id).await["thread"].take()
    }

    /// The run with this ordinal.
    pub async fn run(&self, thread_id: &str, ordinal: i64) -> Value {
        let projection = self.projection(thread_id).await;
        let mut runs = list(&projection, "runs").iter();
        let run = runs.find(|run| run["ordinal"] == ordinal);
        run.unwrap_or_else(|| panic!("{thread_id} has no run {ordinal}"))
            .clone()
    }

    /// The outbox effects that a command queued, in the order it queued them.
    pub async fn effects(&self, command_id: &str) -> Vec<OrchestrationEffectV2> {
        let outbox = &self.sink.effect_outbox;
        let effects = outbox.list_by_command_id(command_id.to_owned()).await;
        effects.unwrap()
    }

    /// The types of the events that a command stored.
    pub fn event_types(result: &OrchestratorV2DispatchResult) -> Vec<&str> {
        let events = result.stored_events.iter();
        events
            .map(|stored| text(&stored["event"], "type").unwrap())
            .collect()
    }

    /// Every provider continuation that was requested since the last call.
    pub fn take_continuations(&self) -> Vec<ProviderContinuationRequest> {
        std::iter::from_fn(|| self.continuations.take().now_or_never()).collect()
    }

    /// Runs SQL statements, such as to store a record that no reader of today understands.
    pub async fn sql(&self, statements: &str) {
        let done = self
            .sql
            .run(|connection| connection.execute_batch(statements))
            .await;
        done.unwrap();
    }

    /// The text that a query of one column answers.
    pub async fn rows(&self, query: &str) -> Vec<String> {
        let rows = self.sql.read(|connection| {
            let mut statement = connection.prepare(query)?;
            let rows = statement.query_map([], |row| row.get(0))?;
            rows.collect::<rusqlite::Result<_>>()
        });
        rows.await.unwrap()
    }
}

/// `DispatchModeLimit` for a caller that may not go above a `{ runtimeMode, interactionMode }`.
fn caller_limit(limit: &Value) -> DispatchModeLimitValue {
    let modes = modes(limit);
    DispatchModeLimitValue {
        runtime_mode: modes.runtime_mode(),
        interaction_mode: modes.interaction_mode(),
        refused: None,
    }
}
