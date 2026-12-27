use serde_json::json;

use super::*;

const HOUR: i64 = 3_600_000;

#[tokio::test]
async fn runs_a_due_task_once_and_records_it() {
    let world = World::new();
    let service = world.service().await;
    let task = service.upsert(input(json!({}))).await.unwrap();
    service.run_due_tasks().await.unwrap();
    assert!(world.launches().is_empty());

    world.adjust(HOUR);
    service.run_due_tasks().await.unwrap();
    service.run_due_tasks().await.unwrap();
    service.settle().await;

    assert_eq!(world.launches().len(), 1);
    let listed = service.list().await.unwrap().tasks.remove(0);
    assert_eq!(listed.id, task.id);
    assert_eq!(listed.last_run_status, RunStatus::Succeeded);
    assert_eq!(listed.run_count, 1);
}

#[tokio::test]
async fn resets_a_run_that_a_restart_cut() {
    let world = World::new();
    let service = world.service().await;
    service.upsert(input(json!({}))).await.unwrap();
    world
        .execute(
            "UPDATE scheduled_tasks SET last_run_status = 'running', \
             last_run_at = '2026-12-28T12:00:00.000Z'",
        )
        .await;
    drop(service);

    world.adjust(HOUR);
    let service = world.service().await;

    let task = service.list().await.unwrap().tasks.remove(0);
    assert_eq!(task.last_run_status, RunStatus::Failed);
    assert_eq!(
        task.last_run_error.as_deref(),
        Some("Run was interrupted by a server restart.")
    );
    assert_eq!(task.run_count, 1);
    assert_eq!(
        task.next_run_at.as_deref(),
        Some("2026-12-28T14:00:00.000Z")
    );
}

/// Holds the launch so that a second caller arrives while the task runs.
#[tokio::test]
async fn refuses_a_second_run_of_a_task_that_is_running() {
    let world = World::new();
    let service = Arc::new(world.service().await);
    let task = service.upsert(input(json!({}))).await.unwrap();
    let gate = Arc::new(Semaphore::new(0));
    *world.threads.launch_gate.lock().unwrap() = Some(Arc::clone(&gate));

    let first = {
        let service = Arc::clone(&service);
        let id = task.id.clone();
        tokio::spawn(async move { service.run_now(&id).await })
    };
    while world.launches().is_empty() {
        tokio::task::yield_now().await;
    }
    // A second run that is wrongly let through must fail the test, not wait at the gate.
    *world.threads.launch_gate.lock().unwrap() = None;
    let second = service.run_now(&task.id).await.unwrap_err();
    gate.add_permits(1);
    first.await.unwrap().unwrap();
    service.settle().await;

    assert_eq!(second.message, "Schedule task is already running.");
    assert_eq!(world.launches().len(), 1);
}

#[tokio::test]
async fn does_not_stamp_a_task_deleted_while_it_ran() {
    let world = World::new();
    let service = Arc::new(world.service().await);
    let task = service.upsert(input(json!({}))).await.unwrap();
    let gate = Arc::new(Semaphore::new(0));
    *world.threads.launch_gate.lock().unwrap() = Some(Arc::clone(&gate));

    let run = {
        let service = Arc::clone(&service);
        let id = task.id.clone();
        tokio::spawn(async move { service.run_now(&id).await })
    };
    while world.launches().is_empty() {
        tokio::task::yield_now().await;
    }
    service.delete(&task.id).await.unwrap();
    gate.add_permits(1);
    let result = run.await.unwrap().unwrap();
    service.settle().await;

    assert_eq!(result.task.run_count, 1);
    assert!(service.list().await.unwrap().tasks.is_empty());
}
