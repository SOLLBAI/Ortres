//! `ScheduledTaskService.interval.test.ts`, without a scheduler.

use ortres_shared::date_parse::date_parse;

use super::*;

/// A next run that only the simulated concurrent write produces.
const MOVED: &str = "2030-01-01T00:00:00.000Z";
const PASSED: &str = "The run time has passed. Pick a time in the future.";

fn review(changes: Value) -> ScheduledTaskUpsertInput {
    let mut fields = json!({
        "commandId": "interval-duration",
        "title": "Interval review",
        "prompt": "Review the open pull requests.",
        "projectId": "project-interval-duration",
    });
    for (key, value) in changes.as_object().unwrap() {
        fields[key.as_str()] = value.clone();
    }
    input(fields)
}

fn once_input(changes: Value) -> ScheduledTaskUpsertInput {
    let mut fields = json!({
        "commandId": "once-race",
        "schedule": {"type": "once", "runAt": "2026-11-01T08:00:00Z"},
    });
    for (key, value) in changes.as_object().unwrap() {
        fields[key.as_str()] = value.clone();
    }
    review(fields)
}

fn world_at(instant: &str, zone: &str) -> World {
    let mut world = World::new();
    world.time_zone = TimeZone::get(zone).expect("zone");
    world
        .now
        .store(date_parse(instant).expect("an instant"), Ordering::SeqCst);
    world
}

fn fail_next_launch(world: &World) {
    world
        .threads
        .launch_results
        .lock()
        .unwrap()
        .push_back(Err("synthetic dispatch failure".to_owned()));
}

async fn listed_next_run(service: &ScheduledTaskService) -> Option<String> {
    service.list().await.unwrap().tasks.remove(0).next_run_at
}

/// Runs the task by hand, calling `during` while its launch is out; the launch then fails.
async fn run_with<F: std::future::Future<Output = ()>>(
    world: &World,
    service: &Arc<ScheduledTaskService>,
    id: &str,
    during: F,
) -> RunNowResult {
    let gate = Arc::new(Semaphore::new(0));
    *world.threads.launch_gate.lock().unwrap() = Some(Arc::clone(&gate));
    fail_next_launch(world);
    let launched = world.launches().len();
    let run = {
        let service = Arc::clone(service);
        let id = id.to_owned();
        tokio::spawn(async move { service.run_now(&id).await })
    };
    while world.launches().len() == launched {
        tokio::task::yield_now().await;
    }
    during.await;
    gate.add_permits(1);
    let result = run.await.unwrap().unwrap();
    service.settle().await;
    result
}

#[tokio::test]
async fn persists_elapsed_interval_zone_from_from() {
    for (zone, from, every_ms, expected) in [
        (
            "America/New_York",
            "2026-03-08T06:30:00.000Z",
            7_200_000,
            "2026-03-08T08:30:00.000Z",
        ),
        (
            "America/New_York",
            "2026-11-01T05:30:00.000Z",
            7_200_000,
            "2026-11-01T07:30:00.000Z",
        ),
        (
            "America/New_York",
            "2026-11-01T06:30:00.000Z",
            60_000,
            "2026-11-01T06:31:00.000Z",
        ),
        (
            "UTC",
            "2026-11-01T06:30:00.000Z",
            60_000,
            "2026-11-01T06:31:00.000Z",
        ),
        (
            "Asia/Tokyo",
            "2026-03-08T06:30:00.000Z",
            7_200_000,
            "2026-03-08T08:30:00.000Z",
        ),
    ] {
        let world = world_at(from, zone);
        let service = world.service().await;
        let schedule = json!({"type": "interval", "everyMs": every_ms});
        let created = service
            .upsert(review(json!({"schedule": schedule})))
            .await
            .unwrap();
        let expected = Some(expected);
        assert_eq!(created.next_run_at.as_deref(), expected, "{zone} {from}");
        assert_eq!(listed_next_run(&service).await.as_deref(), expected);

        let paused = service.set_enabled(&created.id, false).await.unwrap();
        assert_eq!(paused.next_run_at, None);
        let resumed = service.set_enabled(&created.id, true).await.unwrap();
        assert_eq!(resumed.next_run_at.as_deref(), expected);

        // Exercise completion rescheduling without starting any provider process.
        fail_next_launch(&world);
        let completed = service.run_now(&created.id).await.unwrap();
        service.settle().await;
        assert_eq!(completed.task.last_run_status, RunStatus::Failed);
        assert_eq!(completed.thread_id, None);
        assert_eq!(completed.task.run_count, 1);
        assert_eq!(completed.task.next_run_at.as_deref(), expected);
        assert_eq!(listed_next_run(&service).await.as_deref(), expected);
    }
}

#[tokio::test]
async fn keeps_fixed_time_schedules_on_the_local_calendar_from_from() {
    for (from, expected) in [
        ("2026-03-07T23:30:00.000Z", "2026-03-08T13:00:00.000Z"),
        ("2026-10-31T23:30:00.000Z", "2026-11-01T14:00:00.000Z"),
    ] {
        let world = world_at(from, "America/New_York");
        let service = world.service().await;
        let schedule = json!({"type": "fixed_time", "timeOfDay": "09:00"});
        let created = service
            .upsert(review(json!({"schedule": schedule})))
            .await
            .unwrap();
        assert_eq!(created.next_run_at.as_deref(), Some(expected), "{from}");
        assert_eq!(listed_next_run(&service).await.as_deref(), Some(expected));
    }
}

#[tokio::test]
async fn runs_a_one_time_schedule_once_and_rejects_past_times() {
    let world = world_at("2026-11-01T07:59:00.000Z", "UTC");
    let service = Arc::new(world.service().await);
    let schedule = json!({"type": "once", "runAt": "2026-11-01T03:00:00-05:00"});
    let decoded = review(json!({"schedule": schedule}));
    let created = service.upsert(decoded.clone()).await.unwrap();
    assert_eq!(
        created.schedule,
        ScheduledTaskSchedule::Once {
            run_at: "2026-11-01T08:00:00.000Z".to_owned(),
        }
    );
    let run_at = Some("2026-11-01T08:00:00.000Z");
    assert_eq!(created.next_run_at.as_deref(), run_at);

    // Each launch takes two minutes, so this run starts before the run time and ends after it.
    // A manual run that starts before the time keeps the scheduled run, even if it ends after.
    let early = run_with(&world, &service, &created.id, async {
        world.adjust(120_000)
    })
    .await;
    assert_eq!(early.task.next_run_at.as_deref(), run_at);

    let due = run_with(&world, &service, &created.id, async {
        world.adjust(120_000)
    })
    .await;
    assert_eq!(due.task.next_run_at, None);
    assert_eq!(listed_next_run(&service).await, None);

    service.set_enabled(&created.id, false).await.unwrap();
    let resumed = service.set_enabled(&created.id, true).await.unwrap_err();
    assert_eq!(resumed.message, PASSED);

    let past = service
        .upsert(ScheduledTaskUpsertInput {
            command_id: None,
            title: "Late".to_owned(),
            ..decoded
        })
        .await
        .unwrap_err();
    assert_eq!(past.message, PASSED);
}

/// The project check runs between the save's read and write, so it stands in for a concurrent
/// write in that gap.
struct WriteMidSave {
    sql: SqlClient,
    pause: bool,
}

impl ScheduledTaskFolders for WriteMidSave {
    fn is_scratch_project<'a>(
        &'a self,
        _project_id: &'a str,
    ) -> BoxFuture<'a, Result<bool, String>> {
        async move {
            let enabled = i64::from(!self.pause);
            self.sql
                .run(|connection| {
                    connection.execute(
                        "UPDATE scheduled_tasks SET next_run_at = ?1, enabled = ?2",
                        rusqlite::params![MOVED, enabled],
                    )
                })
                .await
                .unwrap();
            Ok(false)
        }
        .boxed()
    }
}

#[tokio::test]
async fn a_title_save_keeps_the_stored_next_run_only_while_nothing_else_changed_change() {
    let once = json!({"type": "once", "runAt": "2026-11-01T08:00:00Z"});
    for (change, saved, edited, pause, expected) in [
        ("a run completes", once.clone(), once.clone(), false, MOVED),
        (
            "a run completes during a padded-time edit",
            json!({"type": "fixed_time", "timeOfDay": "9:00"}),
            json!({"type": "fixed_time", "timeOfDay": "09:00"}),
            false,
            MOVED,
        ),
        (
            "another client pauses the task",
            once.clone(),
            once.clone(),
            true,
            "2026-11-01T08:00:00.000Z",
        ),
    ] {
        let world = world_at("2026-11-01T07:00:00.000Z", "UTC");
        let now = Arc::clone(&world.now);
        let clock: Clock = Arc::new(move || now.load(Ordering::SeqCst));
        let service = ScheduledTaskService::layer(ScheduledTaskServices {
            sql: world.sql.clone(),
            threads: Arc::clone(&world.threads) as Arc<dyn ScheduledTaskThreads>,
            folders: Arc::new(WriteMidSave {
                sql: world.sql.clone(),
                pause,
            }),
            secrets: Arc::clone(&world.secrets) as Arc<dyn ScheduledTaskSecrets>,
            scheduler: None,
            policy: world.managed_policy(),
            webhook_origin: Arc::new(|| async { Some(ORIGIN.to_owned()) }.boxed()),
            clock,
            time_zone: world.time_zone.clone(),
        })
        .await;
        service
            .upsert(once_input(json!({
                "schedule": saved,
                "workspaceStrategy": {"type": "root"},
            })))
            .await
            .unwrap();
        let renamed = service
            .upsert(once_input(json!({
                "schedule": edited,
                "workspaceStrategy": {"type": "worktree", "baseRef": "main"},
                "title": "Renamed",
            })))
            .await
            .unwrap();
        assert!(renamed.enabled, "{change}");
        assert_eq!(renamed.next_run_at.as_deref(), Some(expected), "{change}");
    }
}

#[tokio::test]
async fn keeps_a_one_time_run_after_a_restart_interrupts_an_earlier_manual_run() {
    let world = world_at("2026-11-01T07:59:00.000Z", "UTC");
    let service = world.service().await;
    let created = service.upsert(once_input(json!({}))).await.unwrap();
    drop(service);
    world
        .execute(
            "UPDATE scheduled_tasks SET last_run_status = 'running', \
             last_run_at = '2026-11-01T07:59:00.000Z'",
        )
        .await;

    world.now.store(
        date_parse("2026-11-01T08:05:00.000Z").expect("an instant"),
        Ordering::SeqCst,
    );
    let service = world.service().await;
    let task = service.list().await.unwrap().tasks.remove(0);
    assert_eq!(task.id, created.id);
    assert_eq!(task.last_run_status, RunStatus::Failed);
    assert_eq!(
        task.next_run_at.as_deref(),
        Some("2026-11-01T08:00:00.000Z")
    );
}

#[tokio::test]
async fn reports_the_stored_task_when_the_row_was_replaced_during_the_run() {
    let world = world_at("2026-11-01T07:00:00.000Z", "UTC");
    let service = Arc::new(world.service().await);
    let created = service.upsert(once_input(json!({}))).await.unwrap();
    // A delete and same-id recreate while the run is out.
    let replace_row = async {
        world
            .execute(
                "UPDATE scheduled_tasks SET last_run_status = 'never', last_run_at = NULL, \
                 run_count = 0",
            )
            .await;
    };
    let ran = run_with(&world, &service, &created.id, replace_row).await;
    assert_eq!(ran.task.run_count, 0);
    assert_eq!(ran.task.last_run_status, RunStatus::Never);
}
