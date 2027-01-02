//! `ScheduledTaskService.test.ts`.

use std::sync::atomic::Ordering;

use futures::StreamExt;
use ortres_orchestration::dispatch_mode_limit::{
    DispatchModeLimitValue, ProviderInteractionMode, RuntimeMode,
};
use ortres_orchestration::orchestrator::{
    OrchestratorError, dispatch_mode_limit, with_dispatch_mode_limit,
};
use ortres_orchestration::thread_management_service::ThreadManagementFailure;
use ortres_shared::date_parse::date_parse;

use super::super::inputs::send_failure;
use super::super::run::Trigger;
use super::super::store;
use super::*;

const RESTART_ERROR: &str = "Run was interrupted by a server restart.";
const CEILING: &str = "Example Corp limits threads to Auto-accept edits.";
const HELD: &str = "A previous occurrence is held in the thread queue. Resume or remove it to run this task again.";

/// The turn that a sent message started.
struct Turn {
    /// The run without its `userMessageId`.
    run: Value,
    earlier_runs: Vec<Value>,
    turn_items: Vec<Value>,
    ended: Arc<Semaphore>,
}

/// The fixture's threads with what some cases need on top.
#[derive(Default)]
struct Hooked {
    fake: Arc<FakeThreads>,
    /// While set, every send waits for a permit of it.
    send_gate: Option<Arc<Semaphore>>,
    /// Answers for the next shell reads; then the fixture's.
    shell_queue: Mutex<VecDeque<Value>>,
    turn: Option<Turn>,
    /// Where a launch writes the mode limit it was sent under.
    seen_limit: Option<Arc<Mutex<Option<RuntimeMode>>>>,
}

impl Hooked {
    fn turn_records(&self, turn: &Turn) -> ThreadRecords {
        let sent = self
            .fake
            .sends
            .lock()
            .unwrap()
            .last()
            .map(|send| send.message_id.clone())
            .unwrap_or_default();
        let mut run = turn.run.clone();
        run["userMessageId"] = json!(sent);
        let messages = vec![json!({"id": sent, "runId": run["id"].clone()})];
        let mut runs = turn.earlier_runs.clone();
        runs.push(run);
        ThreadRecords {
            runs,
            messages,
            turn_items: turn.turn_items.clone(),
            ..ThreadRecords::default()
        }
    }
}

impl ScheduledTaskThreads for Hooked {
    fn launch(&self, input: ThreadLaunchInput) -> BoxFuture<'_, Result<String, String>> {
        async move {
            if let Some(seen) = &self.seen_limit {
                *seen.lock().unwrap() = dispatch_mode_limit().map(|limit| limit.runtime_mode);
            }
            self.fake.launch(input).await
        }
        .boxed()
    }

    fn is_non_git_project<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<bool, String>> {
        self.fake.is_non_git_project(project_id)
    }

    fn send_to_thread(
        &self,
        input: ThreadManagementSendInput,
    ) -> BoxFuture<'_, Result<(), SendFailure>> {
        async move {
            let answer = self.fake.send_to_thread(input).await;
            if let Some(gate) = &self.send_gate {
                gate.acquire().await.unwrap().forget();
            }
            answer
        }
        .boxed()
    }

    fn get_thread_shell<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, String>> {
        async move {
            let queued = self.shell_queue.lock().unwrap().pop_front();
            match queued {
                Some(shell) => Ok(Some(shell)),
                None => self.fake.get_thread_shell(thread_id).await,
            }
        }
        .boxed()
    }

    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, String>> {
        self.fake.get_thread_records(thread_id, fields, filter)
    }

    fn get_project_thread_records<'a>(
        &'a self,
        project_id: &'a str,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, String>> {
        match &self.turn {
            Some(turn) => async move { Ok(self.turn_records(turn)) }.boxed(),
            None => self
                .fake
                .get_project_thread_records(project_id, thread_id, fields, filter),
        }
    }

    fn wait_for_thread(
        &self,
        input: ThreadManagementWaitInput,
    ) -> BoxFuture<'_, Result<Option<Value>, String>> {
        match &self.turn {
            Some(turn) => async move {
                turn.ended.acquire().await.unwrap().forget();
                let mut run = turn.run.clone();
                run["id"] = json!(input.run_id);
                run["userMessageId"] = json!("");
                Ok(Some(run))
            }
            .boxed(),
            None => self.fake.wait_for_thread(input),
        }
    }
}

async fn service_with(world: &World, threads: Hooked) -> ScheduledTaskService {
    let now = Arc::clone(&world.now);
    let clock: Clock = Arc::new(move || now.load(Ordering::SeqCst));
    ScheduledTaskService::layer(ScheduledTaskServices {
        sql: world.sql.clone(),
        threads: Arc::new(threads),
        folders: Arc::clone(&world.folders) as Arc<dyn ScheduledTaskFolders>,
        secrets: Arc::clone(&world.secrets) as Arc<dyn ScheduledTaskSecrets>,
        scheduler: None,
        policy: world.managed_policy(),
        webhook_origin: Arc::new(|| async { Some(ORIGIN.to_owned()) }.boxed()),
        clock,
        time_zone: world.time_zone.clone(),
    })
    .await
}

fn hooked(world: &World) -> Hooked {
    Hooked {
        fake: Arc::clone(&world.threads),
        ..Hooked::default()
    }
}

/// The fixture's payload, every minute, with `changes` laid over it.
fn every_minute(id: &str, changes: Value) -> Value {
    let mut all = json!({"id": id, "schedule": {"type": "interval", "everyMs": 60_000}});
    for (key, value) in changes.as_object().unwrap() {
        all[key.as_str()] = value.clone();
    }
    all
}

fn time(iso: &str) -> i64 {
    date_parse(iso).unwrap()
}

#[derive(Clone, Copy)]
struct Seed<'a> {
    id: Option<&'a str>,
    next: Option<&'a str>,
    enabled: i64,
    status: &'a str,
    schedule: &'a str,
}

const EVERY_MINUTE: &str = r#"{"type":"interval","everyMs":60000}"#;
const SEEDED_AT: &str = "2026-09-09T12:00:00.000Z";

fn seed(id: &str) -> Seed<'_> {
    Seed {
        id: Some(id),
        next: Some(SEEDED_AT),
        enabled: 1,
        status: "never",
        schedule: EVERY_MINUTE,
    }
}

async fn insert_row(world: &World, row: Seed<'_>, prompt: &str) {
    world
        .sql
        .run(|connection| {
            connection.execute(
                "INSERT INTO scheduled_tasks (task_id, title, prompt, enabled, schedule_json, \
                 project_id, thread_id, workspace_strategy_json, model_selection_json, \
                 runtime_mode, interaction_mode, created_by, creation_source, created_at, \
                 updated_at, next_run_at, last_run_at, last_run_status, last_run_error, run_count) \
                 VALUES (?1, 'task', ?2, ?3, ?4, 'project:test', NULL, '{\"type\":\"root\"}', \
                 '{\"instanceId\":\"codex\",\"model\":\"gpt-5\"}', 'full-access', 'default', \
                 'user', 'web', ?5, ?5, ?6, NULL, ?7, NULL, 0)",
                params![
                    row.id,
                    prompt,
                    row.enabled,
                    row.schedule,
                    SEEDED_AT,
                    row.next,
                    row.status
                ],
            )
        })
        .await
        .unwrap();
}

struct Stored {
    task_id: Option<String>,
    status: String,
    error: Option<String>,
    next_run_at: Option<String>,
    run_count: i64,
}

async fn stored_rows(world: &World) -> Vec<Stored> {
    world
        .sql
        .read(|connection| {
            connection
                .prepare(
                    "SELECT task_id, last_run_status, last_run_error, next_run_at, run_count \
                     FROM scheduled_tasks ORDER BY task_id",
                )?
                .query_map([], |row| {
                    Ok(Stored {
                        task_id: row.get(0)?,
                        status: row.get(1)?,
                        error: row.get(2)?,
                        next_run_at: row.get(3)?,
                        run_count: row.get(4)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .await
        .unwrap()
}

fn row<'a>(rows: &'a [Stored], id: Option<&str>) -> &'a Stored {
    rows.iter()
        .find(|row| row.task_id.as_deref() == id)
        .unwrap()
}

async fn until_launched(world: &World, count: usize) {
    while world.launches().len() < count {
        tokio::task::yield_now().await;
    }
}

/// The fields of each warning.
#[derive(Clone, Default)]
struct Warnings(Arc<Mutex<Vec<HashMap<&'static str, String>>>>);

#[derive(Default)]
struct Fields(HashMap<&'static str, String>);

impl tracing::field::Visit for Fields {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.0.insert(field.name(), value.to_owned());
    }

    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.insert(field.name(), format!("{value:?}"));
    }
}

impl tracing::Subscriber for Warnings {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        if *event.metadata().level() != tracing::Level::WARN {
            return;
        }
        let mut fields = Fields::default();
        event.record(&mut fields);
        self.0.lock().unwrap().push(fields.0);
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

#[tokio::test]
async fn loads_only_due_tasks_and_skips_corrupt_due_rows_without_decoding_settled_tasks() {
    let world = World::new();
    let secret = "PROMPT-SECRET-DO-NOT-LOG";
    let credential = "CREDENTIAL-SECRET-DO-NOT-LOG";
    let credential_schedule = format!(r#"{{"type":"interval","everyMs":"{credential}"}}"#);
    let broken = |id| Seed {
        schedule: "broken",
        ..seed(id)
    };
    for row in [
        seed("due-now"),
        seed(""),
        seed("   "),
        Seed {
            id: None,
            ..seed("")
        },
        Seed {
            next: Some("2026-09-09T11:00:00.000Z"),
            status: "failed",
            ..seed("due-earlier")
        },
        Seed {
            next: Some(""),
            ..seed("due-bad-date")
        },
        broken("due-corrupt"),
        Seed {
            schedule: &credential_schedule,
            ..seed("due-cred")
        },
        Seed {
            enabled: 0,
            ..broken("disabled")
        },
        Seed {
            next: Some("2026-09-09T12:00:00.001Z"),
            ..broken("future")
        },
        Seed {
            next: None,
            ..broken("unscheduled")
        },
        Seed {
            status: "running",
            ..broken("running")
        },
    ] {
        insert_row(&world, row, secret).await;
    }
    let warnings = Warnings::default();
    let tasks = {
        let _subscriber = tracing::subscriber::set_default(warnings.clone());
        list_due_tasks(&world.sql, time(SEEDED_AT)).await.unwrap()
    };
    let ids: Vec<&str> = tasks.iter().map(|task| task.id.as_str()).collect();
    assert_eq!(ids, ["due-earlier", "due-now"]);

    let warnings = warnings.0.lock().unwrap().clone();
    assert_eq!(warnings.len(), 6);
    let task_ids: Vec<Option<&str>> = warnings
        .iter()
        .map(|warning| warning.get("task_id").map(String::as_str))
        .collect();
    assert_eq!(
        task_ids,
        [
            Some("due-bad-date"),
            None,
            Some(""),
            Some("   "),
            Some("due-corrupt"),
            Some("due-cred"),
        ]
    );
    let has_cause: Vec<bool> = warnings
        .iter()
        .map(|warning| warning.contains_key("cause"))
        .collect();
    assert_eq!(has_cause, [false, true, true, true, true, true]);
    // The task id each decode failure carries.
    let rows = world
        .sql
        .read(|connection| store::due_rows(connection, SEEDED_AT))
        .await
        .unwrap();
    let failed_ids: Vec<Option<String>> = rows
        .iter()
        .filter_map(|row| store::decode_row(row, None).err())
        .map(|error| error.task_id)
        .collect();
    assert_eq!(
        failed_ids,
        [
            None,
            None,
            None,
            Some("due-corrupt".to_owned()),
            Some("due-cred".to_owned())
        ]
    );
    let rendered = format!("{warnings:?}");
    assert!(!rendered.contains(secret));
    assert!(!rendered.contains(credential));
    assert_eq!(
        world
            .value("SELECT last_run_status FROM scheduled_tasks WHERE task_id = 'running'")
            .await,
        json!("running")
    );
}

#[tokio::test]
async fn releases_interrupted_runs_on_startup_and_still_executes_due_tasks_skipping_corrupt_rows() {
    let world = World::new();
    let huge = r#"{"type":"interval","everyMs":9000000000000000}"#;
    let stuck = |id| Seed {
        status: "running",
        ..seed(id)
    };
    for row in [
        stuck("stuck-valid"),
        Seed {
            schedule: "broken",
            ..stuck("stuck-corrupt")
        },
        Seed {
            schedule: huge,
            ..stuck("stuck-huge")
        },
        Seed {
            id: None,
            ..stuck("")
        },
        Seed {
            next: Some(""),
            ..seed("due-bad-date")
        },
        seed("due-healthy"),
        Seed {
            schedule: huge,
            ..seed("due-huge")
        },
        seed("due-second"),
        seed("due-third"),
    ] {
        insert_row(&world, row, "Run task").await;
    }
    world.now.store(time(SEEDED_AT) + 1_000, Ordering::SeqCst);
    // Three launches pass; the fourth waits.
    let gate = Arc::new(Semaphore::new(3));
    *world.threads.launch_gate.lock().unwrap() = Some(Arc::clone(&gate));
    world.threads.launch_results.lock().unwrap().extend(
        std::iter::repeat_n("test launch failure", 4).map(|message| Err(message.to_owned())),
    );
    let service = Arc::new(world.service().await);
    world.adjust(6_000);
    let poll = {
        let service = Arc::clone(&service);
        tokio::spawn(async move { service.run_due_tasks().await })
    };
    until_launched(&world, 4).await;
    assert_eq!(
        world
            .value("SELECT last_run_status FROM scheduled_tasks WHERE task_id = 'due-third'")
            .await,
        json!("running")
    );
    gate.add_permits(1);
    poll.await.unwrap().unwrap();
    service.settle().await;

    let rows = stored_rows(&world).await;
    assert_eq!(rows.len(), 9);
    assert_eq!(row(&rows, Some("stuck-valid")).status, "failed");
    assert!(row(&rows, Some("stuck-valid")).next_run_at.is_some());
    assert_eq!(row(&rows, Some("stuck-corrupt")).status, "failed");
    assert_eq!(row(&rows, None).status, "failed");
    assert_eq!(row(&rows, Some("stuck-huge")).status, "failed");
    assert_eq!(row(&rows, Some("stuck-huge")).next_run_at, None);
    for id in [
        Some("stuck-valid"),
        Some("stuck-corrupt"),
        Some("stuck-huge"),
        None,
    ] {
        assert_eq!(row(&rows, id).error.as_deref(), Some(RESTART_ERROR));
        assert_eq!(row(&rows, id).run_count, 1);
    }
    for id in ["due-healthy", "due-huge", "due-second"] {
        let row = row(&rows, Some(id));
        assert_eq!(row.status, "failed");
        assert!(
            row.error
                .as_deref()
                .is_some_and(|error| error.contains("test launch failure"))
        );
        assert_eq!(row.run_count, 1);
    }
    assert_eq!(row(&rows, Some("due-huge")).next_run_at, None);
    assert_eq!(row(&rows, Some("due-bad-date")).status, "never");
    assert_eq!(row(&rows, Some("due-bad-date")).run_count, 0);
}

#[tokio::test]
async fn treats_a_next_run_at_corrupted_before_the_dispatch_re_read_as_not_due_instead_of_defecting_the_poll()
 {
    let world = World::new();
    for id in ["run-a", "run-b-victim", "run-c", "run-d"] {
        insert_row(&world, seed(id), "Run task").await;
    }
    world.now.store(time(SEEDED_AT) + 1_000, Ordering::SeqCst);
    let gate = Arc::new(Semaphore::new(0));
    *world.threads.launch_gate.lock().unwrap() = Some(Arc::clone(&gate));
    world.threads.launch_results.lock().unwrap().extend(
        std::iter::repeat_n("test launch failure", 3).map(|message| Err(message.to_owned())),
    );
    let service = Arc::new(world.service().await);
    world.adjust(6_000);
    let poll = {
        let service = Arc::clone(&service);
        tokio::spawn(async move { service.run_due_tasks().await })
    };
    // While the first launch is out, the batch still holds the victim's old next run.
    until_launched(&world, 1).await;
    world
        .execute("UPDATE scheduled_tasks SET next_run_at = '' WHERE task_id = 'run-b-victim'")
        .await;
    gate.add_permits(2);
    until_launched(&world, 3).await;

    assert_eq!(world.launches().len(), 3);
    let rows = stored_rows(&world).await;
    let victim = row(&rows, Some("run-b-victim"));
    assert_eq!(victim.status, "never");
    assert_eq!(victim.run_count, 0);
    assert_eq!(victim.next_run_at.as_deref(), Some(""));
    for id in ["run-a", "run-c"] {
        let row = row(&rows, Some(id));
        assert_eq!(row.status, "failed");
        assert_eq!(row.run_count, 1);
    }
    gate.add_permits(1);
    poll.await.unwrap().unwrap();
    service.settle().await;
}

#[tokio::test]
async fn thread_cleanup_notifies_subscribers_and_a_finishing_run_cannot_recreate_the_task() {
    let world = World::new();
    let release = Arc::new(Semaphore::new(0));
    world
        .threads
        .send_results
        .lock()
        .unwrap()
        .push_back(Err(SendFailure::Failed("test dispatch failure".to_owned())));
    let service = Arc::new(
        service_with(
            &world,
            Hooked {
                send_gate: Some(Arc::clone(&release)),
                ..hooked(&world)
            },
        )
        .await,
    );
    let thread_id = "thread:deleted-during-run";
    let task = service
        .upsert(input(every_minute(
            "task:deleted-during-run",
            json!({"threadId": thread_id}),
        )))
        .await
        .unwrap();
    let mut lists = service.subscribe_list();
    let first = lists.next().await.unwrap().unwrap();
    assert!(first.tasks.iter().any(|listed| listed.id == task.id));

    let run = {
        let service = Arc::clone(&service);
        let id = task.id.clone();
        tokio::spawn(async move { service.run_now(&id).await })
    };
    while world.sends().is_empty() {
        tokio::task::yield_now().await;
    }
    loop {
        let list = lists.next().await.unwrap().unwrap();
        if list
            .tasks
            .iter()
            .any(|listed| listed.id == task.id && listed.last_run_status == RunStatus::Running)
        {
            break;
        }
    }
    let refused = service.run_now(&task.id).await.unwrap_err();
    assert_eq!(refused.message, "Schedule task is already running.");
    service.delete_for_thread(thread_id).await.unwrap();
    loop {
        let list = lists.next().await.unwrap().unwrap();
        if list.tasks.iter().all(|listed| listed.id != task.id) {
            break;
        }
    }
    release.add_permits(1);
    run.await.unwrap().unwrap();
    service.settle().await;
    assert!(service.list().await.unwrap().tasks.is_empty());
}

#[tokio::test]
async fn a_run_that_ends_status_after_its_message_was_accepted_records_it() {
    for (status, error, held_warning) in [
        ("failed", "Weekly usage limit reached", false),
        ("failed", "Weekly usage limit reached", true),
        ("interrupted", "The run was stopped.", false),
        ("cancelled", "The run was cancelled.", false),
    ] {
        let world = World::new();
        let ended = Arc::new(Semaphore::new(0));
        let turn = Turn {
            run: json!({"id": "run:2", "status": status, "rootNodeId": "node:root"}),
            earlier_runs: vec![
                json!({"id": "run:1", "status": "completed", "userMessageId": "message:earlier"}),
            ],
            turn_items: vec![json!({
                "id": "turn-item:error",
                "ordinal": 1,
                "updatedAt": "2026-12-28T12:00:00.000Z",
                "type": "error",
                "status": "failed",
                "runId": "run:2",
                "nodeId": "node:root",
                "failure": {"message": "Weekly usage limit reached"},
            })],
            ended: Arc::clone(&ended),
        };
        let service = service_with(
            &world,
            Hooked {
                turn: Some(turn),
                ..hooked(&world)
            },
        )
        .await;
        let task = service
            .upsert(input(every_minute(
                "task:quota",
                json!({"threadId": "thread:quota"}),
            )))
            .await
            .unwrap();
        service.run_now(&task.id).await.unwrap();
        if held_warning {
            world
                .execute(&format!(
                    "UPDATE scheduled_tasks SET last_run_status = 'failed', \
                     last_run_error = '{HELD}' WHERE task_id = 'task:quota'"
                ))
                .await;
        }
        ended.add_permits(1);
        service.settle().await;

        let recorded = service.list().await.unwrap().tasks.remove(0);
        assert_eq!(recorded.last_run_error.as_deref(), Some(error), "{status}");
        assert_eq!(recorded.run_count, 1, "{status}");
    }
}

/// One completed run of whatever message was sent.
fn completed_turn(ended: &Arc<Semaphore>) -> Turn {
    Turn {
        run: json!({"id": "run:1", "status": "completed", "rootNodeId": "node:root"}),
        earlier_runs: Vec::new(),
        turn_items: Vec::new(),
        ended: Arc::clone(ended),
    }
}

#[tokio::test]
async fn a_one_time_task_is_removed_once_its_turn_completes() {
    let world = World::new();
    world
        .now
        .store(time("2026-11-01T07:00:00.000Z"), Ordering::SeqCst);
    let ended = Arc::new(Semaphore::new(0));
    let service = service_with(
        &world,
        Hooked {
            turn: Some(completed_turn(&ended)),
            ..hooked(&world)
        },
    )
    .await;
    service
        .upsert(input(json!({
            "id": "task:once",
            "schedule": {"type": "once", "runAt": "2026-11-01T07:01:00.000Z"},
            "threadId": "thread:once",
        })))
        .await
        .unwrap();
    world.adjust(120_000);
    service.run_due_tasks().await.unwrap();
    // The dispatch alone keeps it: the turn can still fail.
    let recorded = service.list().await.unwrap().tasks.remove(0);
    assert_eq!(recorded.last_run_status, RunStatus::Succeeded);
    assert_eq!(recorded.next_run_at, None);
    ended.add_permits(1);
    service.settle().await;
    assert!(service.list().await.unwrap().tasks.is_empty());
}

#[tokio::test]
async fn a_paused_one_time_task_run_by_hand_before_its_time_is_kept() {
    let world = World::new();
    world
        .now
        .store(time("2026-11-01T07:00:00.000Z"), Ordering::SeqCst);
    let ended = Arc::new(Semaphore::new(0));
    let service = service_with(
        &world,
        Hooked {
            turn: Some(completed_turn(&ended)),
            ..hooked(&world)
        },
    )
    .await;
    let task = service
        .upsert(input(json!({
            "id": "task:paused-once",
            "schedule": {"type": "once", "runAt": "2026-11-01T08:00:00.000Z"},
            "threadId": "thread:once",
        })))
        .await
        .unwrap();
    service.set_enabled(&task.id, false).await.unwrap();
    service.run_now(&task.id).await.unwrap();
    ended.add_permits(1);
    service.settle().await;
    world.adjust(1_000);
    let kept = service.list().await.unwrap().tasks.remove(0);
    assert_eq!(kept.id, task.id);
    assert_eq!(kept.run_count, 1);
    let resumed = service.set_enabled(&task.id, true).await.unwrap();
    assert_eq!(
        resumed.next_run_at.as_deref(),
        Some("2026-11-01T08:00:00.000Z")
    );
}

#[tokio::test]
async fn a_bound_run_follows_its_thread_when_promotion_moves_it_mid_send() {
    let world = World::new();
    let scratch = "project:scratch";
    let promoted = "project-1";
    // Saving reads it first. Then the rebind lands, and the promotion commits between the shell
    // read and the retry.
    let shell_queue = [promoted, scratch, promoted]
        .into_iter()
        .map(|project| json!({"projectId": project, "archivedAt": null, "deletedAt": null}))
        .collect();
    world.threads.send_results.lock().unwrap().extend(
        std::iter::repeat_n("Thread not found.", 2)
            .map(|message| Err(SendFailure::ThreadNotFound(message.to_owned()))),
    );
    let service = service_with(
        &world,
        Hooked {
            shell_queue: Mutex::new(shell_queue),
            ..hooked(&world)
        },
    )
    .await;
    let thread_id = "thread:promoted-during-run";
    let task = service
        .upsert(input(every_minute(
            "task:promoted-during-run",
            json!({"projectId": promoted, "threadId": thread_id}),
        )))
        .await
        .unwrap();

    let result = service.run_now(&task.id).await.unwrap();

    assert_eq!(result.thread_id.as_deref(), Some(thread_id));
    let attempts = world.sends();
    let projects: Vec<&str> = attempts
        .iter()
        .map(|attempt| attempt.project_id.as_str())
        .collect();
    assert_eq!(projects, [promoted, scratch, promoted]);
    assert!(
        attempts
            .iter()
            .all(|attempt| attempt.command_id == attempts[0].command_id)
    );
    service.settle().await;
}

#[tokio::test]
async fn a_fresh_session_task_launches_one_thread_then_starts_each_later_run_fresh_in_it() {
    let world = World::new();
    let launched = "thread:fresh-session-task";
    world
        .threads
        .launch_results
        .lock()
        .unwrap()
        .push_back(Ok(launched.to_owned()));
    let service = world.service().await;
    let id = "task:fresh-session";
    let save = |changes: Value| input(every_minute(id, changes));
    service
        .upsert(save(json!({"threadMode": "fresh_session"})))
        .await
        .unwrap();

    let first = service.run_now(id).await.unwrap();
    assert_eq!(first.thread_id.as_deref(), Some(launched));
    // A form opened before the first run saves no thread; the binding stays.
    let task = service
        .upsert(save(
            json!({"threadId": null, "threadMode": "fresh_session"}),
        ))
        .await
        .unwrap();
    assert_eq!(task.thread_id.as_deref(), Some(launched));
    assert_eq!(task.thread_mode, Some(ThreadMode::FreshSession));
    // A client that predates thread modes sends neither; both stay.
    let legacy = service
        .upsert(save(json!({"threadId": null})))
        .await
        .unwrap();
    assert_eq!(legacy.thread_id.as_deref(), Some(launched));
    assert_eq!(legacy.thread_mode, Some(ThreadMode::FreshSession));
    service.run_now(id).await.unwrap();

    assert_eq!(world.launches().len(), 1);
    let sends: Vec<(String, bool)> = world
        .sends()
        .iter()
        .map(|send| (send.thread_id.clone(), send.fresh_context))
        .collect();
    assert_eq!(sends, [(launched.to_owned(), true)]);
    // Its thread stays in the old project, so moving the task leaves it for a new one.
    let moved = service
        .upsert(save(
            json!({"projectId": "project:moved", "threadId": launched}),
        ))
        .await
        .unwrap();
    assert_eq!(moved.thread_id, None);
    assert_eq!(moved.thread_mode, Some(ThreadMode::FreshSession));
    let unbound = service
        .upsert(save(json!({"threadMode": "new_thread"})))
        .await
        .unwrap();
    assert_eq!(unbound.thread_id, None);
    // Clearing the thread keeps the mode, so the next run starts a thread for later runs.
    service
        .upsert(save(
            json!({"threadId": launched, "threadMode": "continue"}),
        ))
        .await
        .unwrap();
    let cleared = service
        .upsert(save(
            json!({"threadId": null, "unbindThread": true, "threadMode": "continue"}),
        ))
        .await
        .unwrap();
    assert_eq!(cleared.thread_id, None);
    assert_eq!(cleared.thread_mode, Some(ThreadMode::Continue));
    service.settle().await;
}

#[tokio::test]
async fn a_refused_dispatch_records_its_refusal_and_opaque_causes_stay_generic() {
    type Cause = Box<dyn std::error::Error + Send + Sync>;
    let refusal = "Thread thread:refused was stopped.";
    let refused = |cause: Option<Cause>| {
        ThreadManagementFailure::Orchestrator(OrchestratorError::Dispatch {
            command_id: "command:refused".to_owned(),
            command_type: "message.dispatch".to_owned(),
            cause,
        })
    };
    let generic = refused(None).to_string();
    let cases: [(Cause, &str); 3] = [
        (Cause::from(refusal), refusal),
        (Cause::from("   "), &generic),
        (
            Box::new(std::io::Error::other("private-nested-secret")),
            &generic,
        ),
    ];
    let world = World::new();
    let service = world.service().await;
    let task = service
        .upsert(input(every_minute(
            "task:refused",
            json!({"threadId": "thread:refused"}),
        )))
        .await
        .unwrap();
    for (cause, expected) in cases {
        world
            .threads
            .send_results
            .lock()
            .unwrap()
            .push_back(Err(send_failure(refused(Some(cause)))));
        let result = service.run_now(&task.id).await.unwrap();
        assert_eq!(result.task.last_run_status, RunStatus::Failed);
        assert_eq!(result.task.last_run_error.as_deref(), Some(expected));
    }
    service.settle().await;
}

#[tokio::test]
async fn a_first_run_whose_thread_was_deleted_before_it_bound_removes_the_task() {
    let world = World::new();
    world
        .threads
        .launch_results
        .lock()
        .unwrap()
        .push_back(Ok("thread:deleted".to_owned()));
    // Deleted before the binding landed, so its cleanup found no task to remove.
    world.threads.shells.lock().unwrap().insert(
        "thread:deleted".to_owned(),
        json!({"deletedAt": "2026-11-03T00:00:00.000Z"}),
    );
    let service = world.service().await;
    let task = service
        .upsert(input(every_minute(
            "task:thread-deleted-mid-launch",
            json!({"threadMode": "continue"}),
        )))
        .await
        .unwrap();
    service.run_now(&task.id).await.unwrap();
    assert!(service.list().await.unwrap().tasks.is_empty());
    service.settle().await;
}

#[tokio::test]
async fn a_first_run_never_binds_its_thread_to_a_task() {
    for recreated in [true, false] {
        let world = World::new();
        let proceed = Arc::new(Semaphore::new(0));
        *world.threads.launch_gate.lock().unwrap() = Some(Arc::clone(&proceed));
        world
            .threads
            .launch_results
            .lock()
            .unwrap()
            .push_back(Ok("thread:old-generation".to_owned()));
        let service = Arc::new(world.service().await);
        let id = "task:recreated-mid-launch";
        let save = |changes: Value| input(every_minute(id, changes));
        let fresh = json!({"threadMode": "fresh_session"});
        service.upsert(save(fresh.clone())).await.unwrap();
        let run = {
            let service = Arc::clone(&service);
            tokio::spawn(async move { service.run_now(id).await })
        };
        until_launched(&world, 1).await;
        if recreated {
            service.delete(id).await.unwrap();
            world.adjust(1_000);
            service.upsert(save(fresh)).await.unwrap();
        } else {
            service
                .upsert(save(
                    json!({"threadMode": "fresh_session", "projectId": "project:moved"}),
                ))
                .await
                .unwrap();
        }
        proceed.add_permits(1);
        // Only the binding matters here, not how the run ends.
        let _ = run.await.unwrap();
        service.settle().await;

        let replacement = service
            .list()
            .await
            .unwrap()
            .tasks
            .into_iter()
            .find(|task| task.id == id)
            .unwrap();
        assert_eq!(replacement.thread_id, None, "recreated: {recreated}");
    }
}

#[tokio::test]
async fn refuses_saving_an_enabled_task_above_the_policy_ceiling() {
    let mut world = World::new();
    world.policy = Some(json!({
        "schemaVersion": 1,
        "organization": "Example Corp",
        "limits": {"maxRuntimeMode": "auto-accept-edits"},
    }));
    let service = world.service().await;
    let save = |enabled: bool| {
        input(every_minute(
            "task:above-ceiling",
            json!({"enabled": enabled}),
        ))
    };
    let refused = service.upsert(save(true)).await.unwrap_err();
    assert_eq!(refused.message, CEILING);
    assert!(service.list().await.unwrap().tasks.is_empty());
    // A disabled task does not run, so it can still be saved.
    service.upsert(save(false)).await.unwrap();
    assert_eq!(service.list().await.unwrap().tasks.len(), 1);
    // Nor can it be switched back on while its mode is above the ceiling.
    let reenabled = service
        .set_enabled("task:above-ceiling", true)
        .await
        .unwrap_err();
    assert_eq!(reenabled.message, CEILING);
    // A task bound to a thread runs in that thread's mode, so its own is not checked.
    service
        .upsert(input(every_minute(
            "task:bound",
            json!({"threadId": "thread:bound"}),
        )))
        .await
        .unwrap();
    // Nor when an edit omits the thread it stays bound to.
    service
        .upsert(input(every_minute("task:bound", json!({}))))
        .await
        .unwrap();
}

#[tokio::test]
async fn checks_a_tasks_destination_thread_only_when_the_destination_changes() {
    let world = World::new();
    let destination = "thread:destination";
    let archived_at = "2026-11-05T00:00:00.000Z";
    let shell = |project: &str, archived: Option<&str>, deleted: Option<&str>| json!({"projectId": project, "archivedAt": archived, "deletedAt": deleted});
    world.threads.shells.lock().unwrap().extend([
        (destination.to_owned(), shell("project-1", None, None)),
        ("thread:missing".to_owned(), Value::Null),
        (
            "thread:archived".to_owned(),
            shell("project-1", Some(archived_at), None),
        ),
        (
            "thread:deleted".to_owned(),
            shell("project-1", None, Some(archived_at)),
        ),
        (
            "thread:other-project".to_owned(),
            shell("project:other", None, None),
        ),
    ]);
    let secret_key = (
        "secret-ref:00000000000000000000000000000001".to_owned(),
        "project-1".to_owned(),
    );
    world
        .secrets
        .0
        .lock()
        .unwrap()
        .insert(secret_key.clone(), "secret".to_owned());
    let service = world.service().await;
    let save = |thread_id: &str| {
        input(every_minute(
            "task:destination",
            json!({"threadId": thread_id}),
        ))
    };

    for (thread_id, message) in [
        ("thread:missing", "That thread no longer exists."),
        ("thread:deleted", "That thread no longer exists."),
        (
            "thread:archived",
            "That thread is archived. Unarchive it or pick another destination.",
        ),
        (
            "thread:other-project",
            "That thread belongs to a different project.",
        ),
    ] {
        let refused = service.upsert(save(thread_id)).await.unwrap_err();
        assert_eq!(refused.message, message);
    }
    assert!(service.list().await.unwrap().tasks.is_empty());

    // A rejected save must not burn a one-shot secret.
    service
        .upsert(input(json!({
            "id": "task:destination",
            "threadId": "thread:missing",
            "schedule": {
                "type": "webhook",
                "signature": {
                    "header": "x-signature",
                    "encoding": "hex",
                    "prefix": "",
                    "secretRef": secret_key.0,
                },
            },
        })))
        .await
        .unwrap_err();
    assert!(world.secrets.0.lock().unwrap().contains_key(&secret_key));

    service.upsert(save(destination)).await.unwrap();
    // A task whose thread was archived later stays editable.
    world.threads.shells.lock().unwrap().insert(
        destination.to_owned(),
        shell("project-1", Some(archived_at), None),
    );
    let saved = service.upsert(save(destination)).await.unwrap();
    assert_eq!(saved.thread_id.as_deref(), Some(destination));
}

#[tokio::test]
async fn a_restart_between_launch_and_binding_keeps_the_started_thread_for_the_next_run() {
    const STARTED: &str = "2026-12-28T12:00:00.000Z";
    let world = World::new();
    let service = world.service().await;
    let task = service
        .upsert(input(every_minute(
            "task:restart-first",
            json!({"threadMode": "continue"}),
        )))
        .await
        .unwrap();
    let project = task.project_id.clone();
    world
        .execute(&format!(
            "INSERT INTO orchestration_v2_projection_threads
             (thread_id, project_id, title, default_provider, runtime_mode, interaction_mode,
              created_at, updated_at, payload_json)
             VALUES ('thread:first', '{project}', 'Scheduled', 'codex', 'full-access',
                     'default', '{STARTED}', '{STARTED}', '{{}}')"
        ))
        .await;
    world
        .execute(&format!(
            "INSERT INTO orchestration_command_receipts
             (command_id, aggregate_kind, aggregate_id, command_type, accepted_at,
              result_sequence, status)
             VALUES ('scheduled-task:{}:{}:scheduled', 'thread', 'thread:first',
                     'thread.create', '{STARTED}', 1, 'accepted')",
            task.id,
            time(STARTED)
        ))
        .await;
    world
        .execute(&format!(
            "UPDATE scheduled_tasks
             SET last_run_status = 'running', last_run_at = '{STARTED}', updated_at = '{STARTED}'
             WHERE task_id = '{}'",
            task.id
        ))
        .await;
    drop(service);

    let restarted = world.service().await;
    restarted.settle().await;
    let task = restarted
        .list()
        .await
        .unwrap()
        .tasks
        .into_iter()
        .find(|task| task.id == "task:restart-first")
        .unwrap();
    assert_eq!(task.thread_id.as_deref(), Some("thread:first"));
    assert_eq!(
        task.last_run_error.as_deref(),
        Some("Run was interrupted by a server restart.")
    );
}

#[tokio::test]
async fn a_run_interrupted_right_after_it_reserves_the_task_does_not_block_the_next_run() {
    let world = World::new();
    let service = world.service().await;
    let task = service
        .upsert(input(every_minute(
            "task:interrupted-reservation",
            json!({}),
        )))
        .await
        .unwrap();
    let gate = Arc::new(Semaphore::new(0));
    *world.threads.launch_gate.lock().unwrap() = Some(Arc::clone(&gate));

    // Polled until it first waits, then dropped with the task reserved.
    let first = Arc::clone(&service.inner).run_owned(task.clone(), Trigger::Manual, None);
    assert!(first.now_or_never().is_none());

    gate.add_permits(2);
    let second = service.run_now(&task.id).await.unwrap();
    assert!(second.thread_id.is_some());
    service.settle().await;
}

/// Panics at the warning with this message, to put a defect in the middle of an admission.
struct PanicsAtWarning(&'static str);

impl tracing::Subscriber for PanicsAtWarning {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        let mut fields = Fields::default();
        event.record(&mut fields);
        let message = fields.0.get("message");
        assert!(
            message.is_none_or(|message| message != self.0),
            "injected defect"
        );
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

fn hook_request(task: &ScheduledTask, relay: &str) -> WebhookTriggerRequest {
    let path = &task.webhook.as_ref().unwrap().path;
    let token = path.rsplit('/').next().unwrap().to_owned();
    WebhookTriggerRequest {
        request: crate::webhook_template::WebhookRequest {
            method: "POST".to_owned(),
            path: path.clone(),
            query: String::new(),
            headers: Vec::new(),
            body_text: "{}".to_owned(),
        },
        hook_id: task.id.clone(),
        token,
        body: b"{}".to_vec(),
        relay_delivery_id: Some(relay.to_owned()),
        received_at: None,
    }
}

#[tokio::test]
async fn a_defect_during_admission_gives_the_relay_claim_back() {
    let world = World::new();
    let service = world.service().await;
    let task = service
        .upsert(input(json!({"schedule": {"type": "webhook"}})))
        .await
        .unwrap();
    // Trimming this old claim fails, which warns after the new claim is committed.
    world
        .execute(
            "INSERT INTO scheduled_task_webhook_relay_deliveries \
             (relay_delivery_id, task_id, seen_at) VALUES ('old', 'x', '2000-01-01')",
        )
        .await;
    world
        .execute(
            "CREATE TRIGGER keep_old BEFORE DELETE ON scheduled_task_webhook_relay_deliveries \
             WHEN OLD.relay_delivery_id = 'old' BEGIN SELECT RAISE(FAIL, 'kept'); END",
        )
        .await;

    let failed = {
        let _subscriber = tracing::subscriber::set_default(PanicsAtWarning(
            "Could not trim webhook relay claims",
        ));
        service.trigger_webhook(hook_request(&task, "new")).await
    };

    assert_eq!(
        failed.unwrap_err().message,
        "Could not record webhook delivery."
    );
    assert_eq!(
        world
            .value("SELECT COUNT(*) FROM scheduled_task_webhook_relay_deliveries")
            .await,
        json!(1)
    );
}

#[tokio::test]
async fn a_defect_while_preparing_a_window_drops_it_instead_of_blocking_the_task() {
    let world = World::new();
    let defect = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let origin = Arc::clone(&defect);
    let now = Arc::clone(&world.now);
    let service = ScheduledTaskService::layer(ScheduledTaskServices {
        sql: world.sql.clone(),
        threads: Arc::new(hooked(&world)),
        folders: Arc::clone(&world.folders) as Arc<dyn ScheduledTaskFolders>,
        secrets: Arc::clone(&world.secrets) as Arc<dyn ScheduledTaskSecrets>,
        scheduler: None,
        policy: world.managed_policy(),
        webhook_origin: Arc::new(move || {
            assert!(!origin.load(Ordering::SeqCst), "injected defect");
            async { None }.boxed()
        }),
        clock: Arc::new(move || now.load(Ordering::SeqCst)),
        time_zone: world.time_zone.clone(),
    })
    .await;
    let task = service
        .upsert(input(json!({"schedule": {"type": "webhook", "dedupe": {
            "coalesceKey": "{{request}}", "coalesceWindowSeconds": 10}}})))
        .await
        .unwrap();
    service
        .trigger_webhook(hook_request(&task, "window"))
        .await
        .unwrap();
    world.adjust(10_000);
    defect.store(true, Ordering::SeqCst);
    service.dispatch_pending_webhooks().await.unwrap();
    service.settle().await;

    assert_eq!(
        world
            .value("SELECT COUNT(*) FROM scheduled_task_webhook_pending")
            .await,
        json!(0)
    );
    assert_eq!(
        world
            .value("SELECT error FROM scheduled_task_webhook_deliveries")
            .await,
        json!("The pending webhook payload could not be prepared.")
    );
}

#[tokio::test]
async fn a_run_keeps_the_callers_mode_limit() {
    let world = World::new();
    let seen = Arc::new(Mutex::new(None));
    let service = service_with(
        &world,
        Hooked {
            seen_limit: Some(Arc::clone(&seen)),
            ..hooked(&world)
        },
    )
    .await;
    let task = service
        .upsert(input(every_minute("task:limited", json!({}))))
        .await
        .unwrap();
    let limit = DispatchModeLimitValue {
        runtime_mode: RuntimeMode::ApprovalRequired,
        interaction_mode: ProviderInteractionMode::Default,
        refused: None,
    };
    with_dispatch_mode_limit(limit, service.run_now(&task.id))
        .await
        .unwrap();
    service.settle().await;

    assert_eq!(*seen.lock().unwrap(), Some(RuntimeMode::ApprovalRequired));
}

#[tokio::test]
async fn close_waits_for_a_run_but_not_for_its_outcome() {
    let world = World::new();
    let gate = Arc::new(Semaphore::new(0));
    *world.threads.launch_gate.lock().unwrap() = Some(Arc::clone(&gate));
    // A turn that never ends.
    let ended = Arc::new(Semaphore::new(0));
    let service = Arc::new(
        service_with(
            &world,
            Hooked {
                turn: Some(completed_turn(&ended)),
                ..hooked(&world)
            },
        )
        .await,
    );
    let task = service
        .upsert(input(every_minute("task:closing", json!({}))))
        .await
        .unwrap();
    let run = {
        let service = Arc::clone(&service);
        let id = task.id.clone();
        tokio::spawn(async move { service.run_now(&id).await })
    };
    until_launched(&world, 1).await;
    let mut closing = Box::pin(service.close());
    assert!((&mut closing).now_or_never().is_none());

    gate.add_permits(1);
    closing.await;
    run.await.unwrap().unwrap();
}
