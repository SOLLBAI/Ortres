//! The service on a migrated database, with the other services faked and the ticks run by hand.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use futures::FutureExt;
use futures::future::BoxFuture;
use jiff::tz::TimeZone;
use ortres_orchestration::sql_client::{Clock, SqlClient};
use ortres_orchestration::thread_launch_service::ThreadLaunchInput;
use ortres_orchestration::thread_management_service::{
    ThreadManagementSendInput, ThreadManagementWaitInput,
};
use ortres_store::migrations::{MIGRATION_ENTRIES, run_migration_module};
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use rusqlite::Connection;
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use super::*;
use crate::policy::managed_policy::{ManagedPolicy, from_document};

/// 2026-12-28T12:00:00.000Z, a Monday.
pub(super) const START: i64 = 1_798_459_200_000;
pub(super) const ORIGIN: &str = "https://hooks.example";

/// The launches and sends a test sees, and what they answer.
#[derive(Default)]
pub(super) struct FakeThreads {
    pub launches: Mutex<Vec<ThreadLaunchInput>>,
    /// Answers for the next launches; then `thread-<commandId>`.
    pub launch_results: Mutex<VecDeque<Result<String, String>>>,
    /// While set, every launch waits for a permit of it.
    pub launch_gate: Mutex<Option<Arc<Semaphore>>>,
    /// Launch titles that never answer.
    pub hung_launches: Mutex<HashSet<String>>,
    pub sends: Mutex<Vec<ThreadManagementSendInput>>,
    pub send_results: Mutex<VecDeque<Result<(), SendFailure>>>,
    /// Threads with a shell of their own; `null` is a missing thread. Others are live threads of
    /// `project-1`.
    pub shells: Mutex<HashMap<String, Value>>,
    pub records: Mutex<ThreadRecords>,
    /// The run `waitForThread` answers.
    pub waited_run: Mutex<Option<Value>>,
    pub non_git: Mutex<bool>,
    /// As before the threads run.
    pub are_missing: AtomicBool,
}

impl FakeThreads {
    fn records_for(&self, fields: &[ProjectionRecordField]) -> Result<ThreadRecords, String> {
        let all = self.records.lock().unwrap().clone();
        let mut answer = ThreadRecords::default();
        for field in fields {
            match field {
                ProjectionRecordField::Runs => answer.runs.clone_from(&all.runs),
                ProjectionRecordField::Messages => answer.messages.clone_from(&all.messages),
                ProjectionRecordField::TurnItems => answer.turn_items.clone_from(&all.turn_items),
                _ => {}
            }
        }
        Ok(answer)
    }
}

impl ScheduledTaskThreads for FakeThreads {
    fn are_ready(&self) -> bool {
        !self.are_missing.load(Ordering::SeqCst)
    }

    fn launch(&self, input: ThreadLaunchInput) -> BoxFuture<'_, Result<String, String>> {
        async move {
            let thread_id = format!("thread-{}", input.command_id);
            let title = input.title.clone();
            self.launches.lock().unwrap().push(input);
            let gate = self.launch_gate.lock().unwrap().clone();
            if let Some(gate) = gate {
                gate.acquire().await.unwrap().forget();
            }
            if self.hung_launches.lock().unwrap().contains(&title) {
                futures::future::pending::<()>().await;
            }
            self.launch_results
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(Ok(thread_id))
        }
        .boxed()
    }

    fn is_non_git_project<'a>(
        &'a self,
        _project_id: &'a str,
    ) -> BoxFuture<'a, Result<bool, String>> {
        async move { Ok(*self.non_git.lock().unwrap()) }.boxed()
    }

    fn send_to_thread(
        &self,
        input: ThreadManagementSendInput,
    ) -> BoxFuture<'_, Result<(), SendFailure>> {
        async move {
            self.sends.lock().unwrap().push(input);
            self.send_results
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(Ok(()))
        }
        .boxed()
    }

    fn get_thread_shell<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, String>> {
        async move {
            Ok(match self.shells.lock().unwrap().get(thread_id) {
                Some(Value::Null) => None,
                Some(shell) => Some(shell.clone()),
                None => Some(json!({"id": thread_id, "projectId": "project-1", "deletedAt": null})),
            })
        }
        .boxed()
    }

    fn get_thread_records<'a>(
        &'a self,
        _thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        _filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, String>> {
        async move { self.records_for(fields) }.boxed()
    }

    fn get_project_thread_records<'a>(
        &'a self,
        _project_id: &'a str,
        _thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        _filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, String>> {
        async move { self.records_for(fields) }.boxed()
    }

    fn wait_for_thread(
        &self,
        _input: ThreadManagementWaitInput,
    ) -> BoxFuture<'_, Result<Option<Value>, String>> {
        async move { Ok(self.waited_run.lock().unwrap().clone()) }.boxed()
    }
}

/// No project is Scratch unless named here.
#[derive(Default)]
pub(super) struct FakeFolders(pub Mutex<Vec<String>>);

impl ScheduledTaskFolders for FakeFolders {
    fn is_scratch_project<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<bool, String>> {
        async move { Ok(self.0.lock().unwrap().iter().any(|id| id == project_id)) }.boxed()
    }
}

/// Secret references by `(reference, projectId)`; each is consumed once.
#[derive(Default)]
pub(super) struct FakeSecrets(pub Mutex<HashMap<(String, String), String>>);

impl ScheduledTaskSecrets for FakeSecrets {
    fn consume<'a>(
        &'a self,
        reference: &'a str,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<String, String>> {
        let consumed = self
            .0
            .lock()
            .unwrap()
            .remove(&(reference.to_owned(), project_id.to_owned()))
            .ok_or_else(|| "Secret reference not found.".to_owned());
        futures::future::ready(consumed).boxed()
    }
}

/// What outlives a service, so that a test can restart one on the same database.
#[derive(Clone)]
pub(super) struct World {
    pub sql: SqlClient,
    pub threads: Arc<FakeThreads>,
    pub folders: Arc<FakeFolders>,
    pub secrets: Arc<FakeSecrets>,
    pub now: Arc<AtomicI64>,
    pub time_zone: TimeZone,
    /// The managed policy document, if the organization has one.
    pub policy: Option<Value>,
}

impl World {
    pub(super) fn new() -> Self {
        let connection = Connection::open_in_memory().unwrap();
        for (id, _) in MIGRATION_ENTRIES {
            run_migration_module(*id, &connection).unwrap();
        }
        Self {
            sql: SqlClient::new(connection),
            threads: Arc::default(),
            folders: Arc::default(),
            secrets: Arc::default(),
            now: Arc::new(AtomicI64::new(START)),
            time_zone: TimeZone::UTC,
            policy: None,
        }
    }

    pub(super) fn managed_policy(&self) -> Arc<ManagedPolicy> {
        Arc::new(from_document("/test/policy.json", self.policy.clone(), "linux").unwrap())
    }

    /// A service without a scheduler: a test calls `run_due_tasks` and
    /// `dispatch_pending_webhooks` itself.
    pub(super) async fn service(&self) -> ScheduledTaskService {
        let now = Arc::clone(&self.now);
        let clock: Clock = Arc::new(move || now.load(Ordering::SeqCst));
        ScheduledTaskService::layer(ScheduledTaskServices {
            sql: self.sql.clone(),
            threads: Arc::clone(&self.threads) as Arc<dyn ScheduledTaskThreads>,
            folders: Arc::clone(&self.folders) as Arc<dyn ScheduledTaskFolders>,
            secrets: Arc::clone(&self.secrets) as Arc<dyn ScheduledTaskSecrets>,
            scheduler: None,
            policy: self.managed_policy(),
            webhook_origin: Arc::new(|| async { Some(ORIGIN.to_owned()) }.boxed()),
            clock,
            time_zone: self.time_zone.clone(),
        })
        .await
    }

    pub(super) fn now(&self) -> i64 {
        self.now.load(Ordering::SeqCst)
    }

    pub(super) fn adjust(&self, millis: i64) {
        self.now.fetch_add(millis, Ordering::SeqCst);
    }

    pub(super) fn launches(&self) -> Vec<ThreadLaunchInput> {
        self.threads.launches.lock().unwrap().clone()
    }

    pub(super) fn sends(&self) -> Vec<ThreadManagementSendInput> {
        self.threads.sends.lock().unwrap().clone()
    }

    /// Runs one statement on the service's database.
    pub(super) async fn execute(&self, statement: &str) -> usize {
        self.sql
            .run(|connection| connection.execute(statement, []))
            .await
            .unwrap()
    }

    /// The first column of the first row, as JSON.
    pub(super) async fn value(&self, query: &str) -> Value {
        self.sql
            .read(|connection| {
                connection.query_row(query, [], |row| {
                    Ok(match row.get::<_, rusqlite::types::Value>(0)? {
                        rusqlite::types::Value::Null => Value::Null,
                        rusqlite::types::Value::Integer(number) => json!(number),
                        rusqlite::types::Value::Real(number) => json!(number),
                        rusqlite::types::Value::Text(text) => json!(text),
                        rusqlite::types::Value::Blob(bytes) => json!(bytes),
                    })
                })
            })
            .await
            .unwrap()
    }
}

/// An upsert payload of an enabled hourly task, with `changes` laid over it.
pub(super) fn payload(changes: Value) -> Value {
    let mut payload = json!({
        "title": "Nightly check",
        "prompt": "Run the check.",
        "enabled": true,
        "schedule": {"type": "interval", "everyMs": 3_600_000},
        "projectId": "project-1",
        "workspaceStrategy": {"type": "root"},
        "modelSelection": {"instanceId": "codex", "model": "gpt-5.4"},
        "runtimeMode": "full-access",
        "interactionMode": "default",
    });
    let fields = payload.as_object_mut().unwrap();
    for (key, value) in changes.as_object().unwrap() {
        fields.insert(key.clone(), value.clone());
    }
    payload
}

pub(super) fn input(changes: Value) -> ScheduledTaskUpsertInput {
    ScheduledTaskUpsertInput::from_value(&payload(changes)).expect("a valid upsert payload")
}

mod basics;
mod contracts;
mod interval;
mod rpc;
mod schedule;
mod service;
mod two_processes;
mod webhook;
mod webhook_queue;
mod webhook_route;
mod without_node;
