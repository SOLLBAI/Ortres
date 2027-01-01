//! `ScheduledTaskService.schedule.test.ts`, with the scheduler's passes run by hand.

use std::sync::atomic::AtomicBool;
use std::time::Duration;

use ortres_shared::date_parse::date_parse;

use super::*;

fn at(text: &str) -> i64 {
    date_parse(text).expect("an instant")
}

/// An interval task of one minute in `project_id`, with `changes` laid over it.
fn minute_task(project_id: &str, changes: Value) -> ScheduledTaskUpsertInput {
    let mut fields = json!({
        "prompt": "Review the open pull requests.",
        "schedule": {"type": "interval", "everyMs": 60_000},
        "projectId": project_id,
    });
    for (key, value) in changes.as_object().unwrap() {
        fields[key.as_str()] = value.clone();
    }
    input(fields)
}

async fn only_task(service: &ScheduledTaskService) -> ScheduledTask {
    service.list().await.unwrap().tasks.remove(0)
}

async fn listed_ids(service: &ScheduledTaskService) -> Vec<String> {
    let tasks = service.list().await.unwrap().tasks;
    tasks.into_iter().map(|task| task.id).collect()
}

#[tokio::test]
async fn rejects_a_stale_form_save_after_deletion_while_preserving_explicit_id_creates() {
    let world = World::new();
    let service = world.service().await;
    let fields = json!({"id": "scheduled-task:edit-after-delete", "title": "Review"});
    let original = minute_task("project-stale-schedule", fields);
    let created = service.upsert(original.clone()).await.unwrap();
    let edit = ScheduledTaskUpsertInput {
        require_existing: true,
        title: "Edited".to_owned(),
        ..original.clone()
    };
    assert_eq!(service.upsert(edit.clone()).await.unwrap().title, "Edited");
    service.delete(&created.id).await.unwrap();

    let failure = service.upsert(edit).await.unwrap_err();
    assert_eq!(failure.message, "Schedule task not found.");
    assert!(service.list().await.unwrap().tasks.is_empty());

    assert_eq!(service.upsert(original).await.unwrap().id, created.id);
}

#[tokio::test]
async fn preserves_a_due_run_when_a_save_only_pads_the_scheduled_hour() {
    let world = World::new();
    let due_at = at("2026-07-01T09:00:00.000Z");
    world.now.store(due_at - 1_000, Ordering::SeqCst);
    let service = world.service().await;
    let original = minute_task(
        "project-schedule-time-format",
        json!({
            "commandId": "schedule-time-format",
            "title": "Morning review",
            "schedule": {"type": "fixed_time", "timeOfDay": "9:00"},
            "creationSource": "mcp",
        }),
    );
    let created = service.upsert(original.clone()).await.unwrap();
    let expected = Some("2026-07-01T09:00:00.000Z");
    assert_eq!(created.next_run_at.as_deref(), expected);

    world.now.store(due_at + 1_000, Ordering::SeqCst);
    let timed = |time_of_day: &str| {
        UpsertSchedule::Timed(
            decode_schedule(&json!({"type": "fixed_time", "timeOfDay": time_of_day}))
                .expect("a schedule"),
        )
    };
    let update = ScheduledTaskUpsertInput {
        id: Some(created.id.clone()),
        schedule: timed("09:00"),
        ..original
    };
    let updated = service.upsert(update.clone()).await.unwrap();
    assert_eq!(updated.next_run_at.as_deref(), expected);
    assert_eq!(only_task(&service).await.next_run_at.as_deref(), expected);

    let rescheduled = service
        .upsert(ScheduledTaskUpsertInput {
            schedule: timed("09:30"),
            ..update
        })
        .await
        .unwrap();
    assert_eq!(
        rescheduled.next_run_at.as_deref(),
        Some("2026-07-01T09:30:00.000Z")
    );
}

#[tokio::test]
async fn keeps_the_task_list_order_when_a_toggle_or_edit_rewrites_updated_at() {
    let world = World::new();
    world
        .now
        .store(at("2026-07-01T09:00:00.000Z"), Ordering::SeqCst);
    let service = world.service().await;
    let fields = |id: &str| json!({"id": id, "title": id});
    let save = |changes: Value| minute_task("project-stable-order", changes);

    let older = service
        .upsert(save(fields("scheduled-task:older")))
        .await
        .unwrap();
    world.adjust(1_000);
    service
        .upsert(save(fields("scheduled-task:newer")))
        .await
        .unwrap();
    let order = ["scheduled-task:newer", "scheduled-task:older"];
    assert_eq!(listed_ids(&service).await, order);

    world.adjust(1_000);
    let toggled = service.set_enabled(&older.id, false).await.unwrap();
    assert!(toggled.updated_at > older.updated_at);
    assert_eq!(listed_ids(&service).await, order);

    world.adjust(1_000);
    let edit = json!({
        "id": older.id,
        "title": "Edited",
        "requireExisting": true,
        "enabled": false,
    });
    service.upsert(save(edit)).await.unwrap();
    assert_eq!(listed_ids(&service).await, order);
}

/// The bound thread's own run never finishes, so every send lands in its queue and stays there.
struct BusyThread {
    inner: Arc<FakeThreads>,
    sql: SqlClient,
    outcome_during_lookup: AtomicBool,
}

impl BusyThread {
    fn set_queued_runs(&self, key: &str, value: Value) {
        let mut records = self.inner.records.lock().unwrap();
        for run in &mut records.runs {
            if run["status"] == "queued" {
                run[key] = value.clone();
            }
        }
    }

    fn queued_occurrences_of(&self, task_id: &str) -> usize {
        let records = self.inner.records.lock().unwrap();
        records
            .runs
            .iter()
            .filter(|run| run["status"] == "queued")
            .filter(|run| {
                records.messages.iter().any(|message| {
                    message["id"] == run["userMessageId"] && message["scheduledTaskId"] == task_id
                })
            })
            .count()
    }
}

impl ScheduledTaskThreads for BusyThread {
    fn launch(&self, input: ThreadLaunchInput) -> BoxFuture<'_, Result<String, String>> {
        self.inner.launch(input)
    }

    fn is_non_git_project<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<bool, String>> {
        self.inner.is_non_git_project(project_id)
    }

    fn send_to_thread(
        &self,
        input: ThreadManagementSendInput,
    ) -> BoxFuture<'_, Result<(), SendFailure>> {
        async move {
            let run_id = format!("run:{}", input.message_id);
            let mut records = self.inner.records.lock().unwrap();
            records.runs.push(json!({
                "id": run_id,
                "status": "queued",
                "userMessageId": input.message_id,
            }));
            records.messages.push(json!({
                "id": input.message_id,
                "threadId": input.thread_id,
                "runId": run_id,
                "role": "user",
                "text": input.text,
                "scheduledTaskId": input.scheduled_task_id,
            }));
            Ok(())
        }
        .boxed()
    }

    fn get_thread_shell<'a>(
        &'a self,
        _thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, String>> {
        async move {
            Ok(Some(json!({
                "projectId": "project-busy-thread",
                "deletedAt": null,
                "archivedAt": null,
            })))
        }
        .boxed()
    }

    fn get_thread_records<'a>(
        &'a self,
        _thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        _filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, String>> {
        async move {
            let messages = fields
                .iter()
                .any(|field| matches!(field, ProjectionRecordField::Messages));
            if messages && self.outcome_during_lookup.swap(false, Ordering::SeqCst) {
                self.sql
                    .run(|connection| {
                        connection.execute(
                            "UPDATE scheduled_tasks SET last_run_status = 'failed',
                             last_run_error = 'Provider failed'
                             WHERE task_id = 'scheduled-task:busy-thread'",
                            [],
                        )
                    })
                    .await
                    .unwrap();
            }
            self.inner.records_for(fields)
        }
        .boxed()
    }

    fn get_project_thread_records<'a>(
        &'a self,
        _project_id: &'a str,
        _thread_id: &'a str,
        _fields: &'a [ProjectionRecordField],
        _filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, String>> {
        async move { Err("getProjectThreadRecords is not faked".to_owned()) }.boxed()
    }

    fn wait_for_thread(
        &self,
        input: ThreadManagementWaitInput,
    ) -> BoxFuture<'_, Result<Option<Value>, String>> {
        self.inner.wait_for_thread(input)
    }
}

async fn poll(service: &ScheduledTaskService) {
    service.run_due_tasks().await.unwrap();
    service.settle().await;
}

async fn task_of(service: &ScheduledTaskService, id: &str) -> ScheduledTask {
    let tasks = service.list().await.unwrap().tasks;
    tasks.into_iter().find(|task| task.id == id).expect("task")
}

#[tokio::test]
async fn keeps_one_queued_occurrence_of_a_recurring_task_while_its_bound_thread_is_busy() {
    let world = World::new();
    world
        .now
        .store(at("2026-07-01T09:00:00.000Z"), Ordering::SeqCst);
    world.threads.records.lock().unwrap().runs.push(json!({
        "id": "run:busy",
        "status": "running",
        "userMessageId": "message:busy",
    }));
    let thread = Arc::new(BusyThread {
        inner: Arc::clone(&world.threads),
        sql: world.sql.clone(),
        outcome_during_lookup: AtomicBool::new(false),
    });
    let now = Arc::clone(&world.now);
    let clock: Clock = Arc::new(move || now.load(Ordering::SeqCst));
    let service = ScheduledTaskService::layer(ScheduledTaskServices {
        sql: world.sql.clone(),
        threads: Arc::clone(&thread) as Arc<dyn ScheduledTaskThreads>,
        folders: Arc::clone(&world.folders) as Arc<dyn ScheduledTaskFolders>,
        secrets: Arc::clone(&world.secrets) as Arc<dyn ScheduledTaskSecrets>,
        scheduler: None,
        policy: world.managed_policy(),
        webhook_origin: Arc::new(|| async { Some(ORIGIN.to_owned()) }.boxed()),
        clock,
        time_zone: world.time_zone.clone(),
    })
    .await;
    let bound = |id: &str, title: &str, changes: Value| {
        let mut fields = json!({
            "id": id,
            "title": title,
            "prompt": title,
            "threadId": "thread:busy",
        });
        for (key, value) in changes.as_object().unwrap() {
            fields[key.as_str()] = value.clone();
        }
        minute_task("project-busy-thread", fields)
    };
    let task = service
        .upsert(bound(
            "scheduled-task:busy-thread",
            "Check progress",
            json!({}),
        ))
        .await
        .unwrap();

    for _ in 0..3 {
        world.adjust(61_000);
        poll(&service).await;
    }

    assert_eq!(thread.queued_occurrences_of(&task.id), 1);
    // Skipped intervals still move the schedule forward.
    let listed = only_task(&service).await;
    assert!(at(listed.next_run_at.as_deref().unwrap()) > at("2026-07-01T09:03:03.000Z"));

    thread.set_queued_runs("queueHeld", json!(true));
    world.adjust(61_000);
    poll(&service).await;
    let blocked = only_task(&service).await;
    assert_eq!(blocked.last_run_status, RunStatus::Failed);
    assert_eq!(
        blocked.last_run_error.as_deref(),
        Some(
            "A previous occurrence is held in the thread queue. Resume or remove it to run this task again."
        )
    );
    assert_eq!(thread.queued_occurrences_of(&task.id), 1);

    // The prior run can finish while the poll is looking up its held occurrence.
    world
        .execute(
            "UPDATE scheduled_tasks SET last_run_status = 'succeeded', last_run_error = NULL \
             WHERE task_id = 'scheduled-task:busy-thread'",
        )
        .await;
    thread.outcome_during_lookup.store(true, Ordering::SeqCst);
    world.adjust(61_000);
    poll(&service).await;
    let raced = only_task(&service).await;
    assert_eq!(raced.last_run_status, RunStatus::Failed);
    assert_eq!(raced.last_run_error.as_deref(), Some("Provider failed"));
    assert!(
        at(raced.next_run_at.as_deref().unwrap()) > at(blocked.next_run_at.as_deref().unwrap())
    );

    // Run now is an explicit request, so it still queues behind the held one.
    service.run_now(&task.id).await.unwrap();
    service.settle().await;
    assert_eq!(thread.queued_occurrences_of(&task.id), 2);

    // Once the queued copies start, the next interval sends again.
    thread.set_queued_runs("status", json!("running"));
    world.adjust(61_000);
    poll(&service).await;
    assert_eq!(thread.queued_occurrences_of(&task.id), 1);
    let resumed = only_task(&service).await;
    assert_eq!(resumed.last_run_status, RunStatus::Succeeded);
    assert_eq!(resumed.last_run_error, None);

    // A one-time task's only scheduled occurrence still sends behind a queued Run now.
    let once = service
        .upsert(bound(
            "scheduled-task:busy-thread-once",
            "Check once",
            json!({"schedule": {"type": "once", "runAt": "2026-07-01T09:07:00.000Z"}}),
        ))
        .await
        .unwrap();
    service.run_now(&once.id).await.unwrap();
    service.settle().await;
    world.adjust(61_000);
    poll(&service).await;
    assert_eq!(thread.queued_occurrences_of(&once.id), 2);
}

#[tokio::test]
async fn idle_polls_still_wake_for_tasks_saved_later_recorded_due_times_and_beside_far_future_tasks()
 {
    let world = World::new();
    world
        .now
        .store(at("2026-07-01T09:00:00.000Z"), Ordering::SeqCst);
    let service = world.service().await;
    // The first poll finds no tasks and remembers that nothing is due.
    world.adjust(6_000);
    poll(&service).await;
    // Its year-10000+ next run sorts first as text; it must not hide the task below.
    service
        .upsert(minute_task(
            "project-idle-poll",
            json!({
                "title": "Far future",
                "schedule": {"type": "interval", "everyMs": 300_000_000_000_000_i64},
            }),
        ))
        .await
        .unwrap();
    let created = service
        .upsert(minute_task(
            "project-idle-poll",
            json!({"title": "Idle poll"}),
        ))
        .await
        .unwrap();
    // This poll records the new task's due time; the later ones must still fire it.
    world.adjust(6_000);
    poll(&service).await;
    world.adjust(60_000);
    poll(&service).await;
    let launches = world.launches();
    assert_eq!(
        launches.first().map(|launch| launch.title.as_str()),
        Some(created.title.as_str())
    );
}

#[tokio::test]
async fn a_fixed_time_slot_missed_while_the_server_was_off_shows_on_the_task() {
    let world = World::new();
    world
        .now
        .store(at("2026-07-01T08:00:00.000Z"), Ordering::SeqCst);
    let service = world.service().await;
    let task = service
        .upsert(minute_task(
            "project-missed-slot",
            json!({
                "title": "Morning bookkeeping",
                "prompt": "Update yesterday's notes.",
                "schedule": {"type": "fixed_time", "timeOfDay": "09:00"},
            }),
        ))
        .await
        .unwrap();
    service.run_now(&task.id).await.unwrap();
    service.settle().await;
    drop(service);

    // The server is off across the 09:00 slot and comes back at 09:30.
    world
        .now
        .store(at("2026-07-01T09:30:00.000Z"), Ordering::SeqCst);
    let service = world.service().await;
    world.adjust(6_000);
    poll(&service).await;
    let listed = only_task(&service).await;

    assert_eq!(listed.id, task.id);
    assert_eq!(world.launches().len(), 1);
    assert_eq!(
        listed.next_run_at.as_deref(),
        Some("2026-07-02T09:00:00.000Z")
    );
    // The skipped slot must not read as the earlier manual run's clean success.
    assert_ne!(
        (listed.last_run_status, listed.last_run_error),
        (RunStatus::Succeeded, None)
    );
}

#[tokio::test]
async fn a_run_made_while_the_scheduler_was_busy_is_not_overwritten_by_its_stale_missed_slot() {
    let world = World::new();
    world
        .now
        .store(at("2026-07-01T06:00:00.000Z"), Ordering::SeqCst);

    // Due at 07:00, 08:00 and 08:30; the server is off until 09:30.
    let service = world.service().await;
    let mut ids = Vec::new();
    for (title, schedule) in [
        ("Slow", json!({"type": "interval", "everyMs": 3_600_000})),
        (
            "Morning",
            json!({"type": "fixed_time", "timeOfDay": "08:00"}),
        ),
        ("Last", json!({"type": "interval", "everyMs": 9_000_000})),
    ] {
        let fields = json!({
            "title": title,
            "prompt": "Update the notes.",
            "schedule": schedule,
        });
        let task = service
            .upsert(minute_task("project-stale-slot", fields))
            .await
            .unwrap();
        ids.push(task.id);
    }
    let morning_id = ids.swap_remove(1);
    drop(service);

    world
        .now
        .store(at("2026-07-01T09:30:00.000Z"), Ordering::SeqCst);
    let service = Arc::new(world.service().await);
    world.adjust(6_000);
    let pass = {
        let service = Arc::clone(&service);
        tokio::spawn(async move { service.run_due_tasks().await })
    };
    let morning = {
        let service = Arc::clone(&service);
        let id = morning_id.clone();
        tokio::spawn(async move { service.run_now(&id).await })
    };
    pass.await.unwrap().unwrap();
    morning.await.unwrap().unwrap();
    service.settle().await;

    let mut titles: Vec<String> = world
        .launches()
        .into_iter()
        .map(|launch| launch.title)
        .collect();
    titles.sort();
    assert_eq!(titles, ["Last", "Morning", "Slow"]);
    let morning = task_of(&service, &morning_id).await;
    assert_eq!(
        (morning.last_run_status, morning.last_run_error),
        (RunStatus::Succeeded, None)
    );
    assert_eq!(
        morning.next_run_at.as_deref(),
        Some("2026-07-02T08:00:00.000Z")
    );
}

#[tokio::test]
async fn a_hung_dispatch_does_not_delay_another_due_task() {
    let world = World::new();
    let service = Arc::new(world.service().await);
    let hung = service
        .upsert(minute_task("project-hung", json!({"title": "Hangs"})))
        .await
        .unwrap();
    let healthy = service
        .upsert(minute_task("project-healthy", json!({"title": "Healthy"})))
        .await
        .unwrap();
    world
        .threads
        .hung_launches
        .lock()
        .unwrap()
        .insert("Hangs".to_owned());
    world.adjust(60_000);
    service.run_due_tasks().await.unwrap();

    loop {
        let task = task_of(&service, &healthy.id).await;
        if task.last_run_status == RunStatus::Succeeded {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(
        world
            .launches()
            .into_iter()
            .filter(|launch| launch.title == "Hangs")
            .count(),
        1
    );
    assert_eq!(
        task_of(&service, &hung.id).await.last_run_status,
        RunStatus::Running
    );
}

#[tokio::test]
async fn records_a_hung_dispatch_as_failed_after_the_limit() {
    let world = World::new();
    let service = Arc::new(world.service().await);
    let hung = service
        .upsert(minute_task("project-hung", json!({"title": "Hangs"})))
        .await
        .unwrap();
    world
        .threads
        .hung_launches
        .lock()
        .unwrap()
        .insert("Hangs".to_owned());
    world.adjust(60_000);
    tokio::time::pause();
    service.run_due_tasks().await.unwrap();
    while world.launches().is_empty() {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        task_of(&service, &hung.id).await.last_run_status,
        RunStatus::Running
    );

    tokio::time::advance(Duration::from_secs(10 * 60)).await;
    loop {
        let task = task_of(&service, &hung.id).await;
        if task.last_run_status != RunStatus::Running {
            assert_eq!(task.last_run_status, RunStatus::Failed);
            assert_eq!(
                task.last_run_error.as_deref(),
                Some("The scheduled run timed out while starting.")
            );
            break;
        }
        tokio::task::yield_now().await;
    }
    service.settle().await;
}
