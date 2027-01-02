use std::sync::Mutex;

use serde_json::{Value, json};

use super::fixture::{FakeOrchestrator, World, accepted, over, records};
use crate::orchestrator::prelude::{command_type, text};
use crate::orchestrator::{DispatchDescendant, OrchestratorError};
use crate::thread_management_service::{StopDelegatedTasksInput, ThreadManagementFailure};

const PARENT: &str = "thread:parent";

fn child_task(child: &str, status: &str) -> Value {
    json!({
        "id": format!("task:{child}"),
        "origin": "app_owned",
        "status": status,
        "runId": null,
        "childThreadId": child,
        "result": null,
    })
}

fn thread(id: &str, runs: Value, subagents: Value) -> Value {
    json!({ "thread": { "id": id, "deletedAt": null }, "runs": runs, "subagents": subagents })
}

fn world(threads: impl IntoIterator<Item = Value>, orchestrator: FakeOrchestrator) -> World {
    let with_thread =
        |orchestrator: FakeOrchestrator, thread| orchestrator.with_thread(records(thread));
    over(threads.into_iter().fold(orchestrator, with_thread))
}

fn stop<'d>() -> StopDelegatedTasksInput<'static, 'd> {
    StopDelegatedTasksInput {
        remote_dispatch: None,
        thread_id: PARENT,
        command_id: "command:stop",
        reason: Some("Enough"),
    }
}

fn stopped_threads(world: &World) -> Vec<String> {
    let dispatched = world.threads.services.orchestrator.dispatched.lock();
    let dispatched = dispatched.unwrap();
    let threads = dispatched.iter().map(|command| {
        assert_eq!(command_type(command), "thread.stop");
        text(command, "threadId").unwrap().to_owned()
    });
    threads.collect()
}

#[tokio::test]
async fn stops_each_working_child_once_and_what_it_delegated() {
    let world = world(
        [
            thread(
                PARENT,
                json!([]),
                json!([
                    child_task("active", "running"),
                    child_task("active", "completed"),
                    child_task("idle", "completed"),
                    child_task("woken", "completed"),
                    { "id": "native", "origin": "provider_native", "status": "running" },
                ]),
            ),
            thread(
                "active",
                json!([]),
                json!([child_task("grandchild", "running")]),
            ),
            thread("grandchild", json!([]), json!([])),
            thread(
                "idle",
                json!([{ "id": "run", "ordinal": 1, "status": "completed" }]),
                json!([]),
            ),
            thread(
                "woken",
                json!([{ "id": "run", "ordinal": 1, "status": "running" }]),
                json!([]),
            ),
        ],
        FakeOrchestrator::default(),
    );
    let stopped = world.threads.stop_delegated_tasks(stop()).await;
    stopped.unwrap();
    assert_eq!(stopped_threads(&world), ["active", "grandchild", "woken"]);
    assert_eq!(
        world
            .threads
            .services
            .orchestrator
            .dispatched
            .lock()
            .unwrap()[0],
        json!({
            "type": "thread.stop",
            "commandId": "command:stop:stop:active",
            "threadId": "active",
            "stopDelegatedTasks": false,
            "reason": "Enough",
        })
    );
}

#[tokio::test]
async fn stop_with_hundreds_of_finished_tasks_reads_only_active_children() {
    let mut tasks = vec![child_task("active", "running")];
    let mut threads = vec![thread("active", json!([]), json!([]))];
    for index in 0..200 {
        let child = format!("finished-{index}");
        tasks.push(child_task(&child, "completed"));
        threads.push(thread(
            &child,
            json!([{ "id": format!("run-{index}"), "ordinal": 1, "status": "completed" }]),
            json!([]),
        ));
    }
    threads.push(thread(PARENT, json!([]), json!(tasks)));
    let world = world(threads, FakeOrchestrator::default());
    world.threads.stop_delegated_tasks(stop()).await.unwrap();
    assert_eq!(stopped_threads(&world), ["active"]);
    let read = world
        .threads
        .services
        .orchestrator
        .records_read
        .lock()
        .unwrap();
    assert_eq!(read.as_slice(), [PARENT, "active"]);
}

#[tokio::test]
async fn stop_still_stops_follow_up_work_on_a_finished_tasks_thread() {
    let world = world(
        [
            thread(
                PARENT,
                json!([]),
                json!([child_task("follow-up", "completed")]),
            ),
            thread(
                "follow-up",
                json!([
                    { "id": "run-1", "ordinal": 1, "status": "completed" },
                    { "id": "run-2", "ordinal": 2, "status": "queued" },
                ]),
                json!([]),
            ),
        ],
        FakeOrchestrator::default(),
    );
    world.threads.stop_delegated_tasks(stop()).await.unwrap();
    assert_eq!(stopped_threads(&world), ["follow-up"]);
}

#[tokio::test]
async fn a_task_that_cannot_be_stopped_does_not_keep_the_others_running() {
    let refuse = |command: &Value| OrchestratorError::Dispatch {
        command_id: text(command, "commandId").unwrap().to_owned(),
        command_type: "thread.stop".to_owned(),
        cause: None,
    };
    let world = world(
        [
            thread(
                PARENT,
                json!([]),
                json!([
                    child_task("first", "running"),
                    child_task("unreadable", "completed"),
                    child_task("last", "running"),
                ]),
            ),
            thread("first", json!([]), json!([])),
            thread("last", json!([]), json!([])),
        ],
        FakeOrchestrator {
            dispatch: Box::new(move |_, command| {
                if text(command, "threadId") == Some("first") {
                    return Err(refuse(command));
                }
                Ok(accepted())
            }),
            ..FakeOrchestrator::default()
        },
    );
    let error = world.threads.stop_delegated_tasks(stop()).await;
    let Err(ThreadManagementFailure::Orchestrator(OrchestratorError::Dispatch {
        command_id, ..
    })) = error
    else {
        panic!("{error:?}")
    };
    assert_eq!(command_id, "command:stop:stop:first");
    assert_eq!(stopped_threads(&world), ["last"]);
}

#[tokio::test]
async fn a_task_in_a_linked_environment_ends_here_unless_it_already_has_its_result() {
    let remote_task = |id: &str, result: Value| {
        json!({
            "id": id,
            "origin": "app_owned",
            "status": "running",
            "childThreadId": null,
            "remoteChild": {},
            "result": result,
        })
    };
    let subagents = json!([
        remote_task("task:open", Value::Null),
        remote_task("task:done", json!("Done.")),
    ]);
    let ended = |result: &str| {
        [
            json!({
                "type": "delegated_task.remote.complete",
                "commandId": "command:stop:stop:task:open",
                "parentThreadId": PARENT,
                "taskId": "task:open",
                "status": "interrupted",
                "result": result,
            }),
            json!({
                "type": "delegated_task.remote.stop",
                "commandId": "command:stop:stop:task:done",
                "parentThreadId": PARENT,
                "taskId": "task:done",
            }),
        ]
    };
    let world = world(
        [thread(PARENT, json!([]), subagents)],
        FakeOrchestrator::default(),
    );
    let orchestrator = &world.threads.services.orchestrator;
    let stopped = world.threads.stop_delegated_tasks(stop()).await;
    stopped.unwrap();
    assert_eq!(
        *orchestrator.dispatched.lock().unwrap(),
        ended("Stopped with its parent: Enough")
    );

    // The orchestrator's own stop sends them itself.
    orchestrator.dispatched.lock().unwrap().clear();
    let sent = Mutex::new(Vec::new());
    let remote_dispatch: DispatchDescendant<'_> = Box::new(|command| {
        sent.lock().unwrap().push(command);
        Box::pin(async { Ok(accepted()) })
    });
    let input = StopDelegatedTasksInput {
        remote_dispatch: Some(&remote_dispatch),
        reason: None,
        ..stop()
    };
    let stopped = world.threads.stop_delegated_tasks(input).await;
    stopped.unwrap();
    assert_eq!(*sent.lock().unwrap(), ended("Stopped with its parent."));
    assert!(orchestrator.dispatched_types().is_empty());
}
