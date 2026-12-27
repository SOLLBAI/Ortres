use std::sync::Arc;

use serde_json::{Value, json};
use tokio::task::JoinHandle;

use super::fixture::{FakeEvents, FakeOrchestrator, Threads, over, records, rows, turns};
use crate::thread_management_service::{
    ThreadManagementError, ThreadManagementWaitInput, ThreadManagementWaitResult,
};

const PROJECT: &str = "project:thread-management:wait";
const THREAD: &str = "thread:thread-management:wait";
const RUN: &str = "run:thread-management:wait";
const HOUR_MS: u64 = 60 * 60 * 1_000;

type Waited = Result<ThreadManagementWaitResult, ThreadManagementError>;

fn wait(run_id: &str) -> ThreadManagementWaitInput {
    ThreadManagementWaitInput {
        project_id: PROJECT.to_owned(),
        thread_id: THREAD.to_owned(),
        run_id: Some(run_id.to_owned()),
        timeout_ms: HOUR_MS,
        ..ThreadManagementWaitInput::default()
    }
}

/// The thread with these runs, streaming one type of event from the test's queue.
fn thread(event_type: &'static str, runs: Value) -> FakeOrchestrator {
    let orchestrator = FakeOrchestrator {
        events: FakeEvents::of(Some(event_type)),
        ..FakeOrchestrator::default()
    };
    orchestrator.with_thread(records(json!({
        "thread": { "id": THREAD, "projectId": PROJECT, "deletedAt": null },
        "runs": runs,
    })))
}

fn fork(threads: &Threads, input: ThreadManagementWaitInput) -> JoinHandle<Waited> {
    let threads = Arc::clone(threads);
    tokio::spawn(async move { threads.wait_for_thread(&input).await })
}

/// Until the wait listens. One that returned early fails here instead of hanging.
async fn subscribed(threads: &Threads, waiting: &mut JoinHandle<Waited>) {
    tokio::select! {
        () = threads.services.orchestrator.events.subscribed.notified() => {}
        early = waiting => panic!("the wait returned early: {early:?}"),
    }
}

#[tokio::test]
async fn wait_for_thread_follows_a_restart_continuation_instead_of_the_cut_run() {
    let orchestrator = thread("run.updated", json!([{ "id": RUN, "status": "cancelled" }]));
    *orchestrator.pending_continuation.lock().unwrap() = Some(RUN.to_owned());
    let threads = over(orchestrator).threads;
    let orchestrator = &threads.services.orchestrator;
    let mut waiting = fork(&threads, wait(RUN));
    subscribed(&threads, &mut waiting).await;

    let continuation = |status: &str| {
        json!({
            "id": "run:thread-management:wait:2",
            "restartContinuationOfRunId": RUN,
            "status": status,
        })
    };
    orchestrator.change(|records| records.runs.push(continuation("running")));
    *orchestrator.pending_continuation.lock().unwrap() = None;
    orchestrator
        .events
        .offer("run.updated", continuation("running"));
    turns().await;
    assert!(!waiting.is_finished());
    orchestrator.change(|records| records.runs[1] = continuation("completed"));
    orchestrator
        .events
        .offer("run.updated", continuation("completed"));

    let result = waiting.await.unwrap().unwrap();
    assert!(!result.timed_out);
    assert_eq!(result.run, Some(continuation("completed")));
}

#[tokio::test]
async fn wait_for_thread_wakes_on_a_question_the_thread_asks_while_it_waits() {
    let threads = over(thread(
        "runtime-request.updated",
        json!([{ "id": RUN, "ordinal": 1, "status": "running" }]),
    ))
    .threads;
    let input = ThreadManagementWaitInput {
        until_input: true,
        ..wait(RUN)
    };
    let mut waiting = fork(&threads, input);
    subscribed(&threads, &mut waiting).await;
    let request = |id: &str, kind: &str, status: &str, capability: &str| {
        json!({
            "id": id,
            "kind": kind,
            "status": status,
            "responseCapability": { "type": capability },
        })
    };
    let orchestrator = &threads.services.orchestrator;
    orchestrator.change(|records| {
        records.runtime_requests = vec![
            request("request:approval", "approval", "pending", "live"),
            request("request:answered", "user_input", "resolved", "live"),
            request("request:gone", "user_input", "pending", "none"),
            request("request:asked", "user_input", "pending", "live"),
        ];
    });
    orchestrator
        .events
        .offer("runtime-request.updated", json!({}));

    let result = waiting.await.unwrap().unwrap();
    assert!(result.timed_out);
    assert_eq!(
        result.pending_request_ids,
        Some(vec!["request:asked".to_owned()])
    );
    assert_eq!(result.run.unwrap()["id"], RUN);
}

#[tokio::test]
async fn wait_for_thread_can_wait_past_an_ended_run_for_the_threads_delegated_work() {
    let run = |id: &str, ordinal: i64, started_at: &str, completed_at: &str| {
        json!({
            "id": id,
            "ordinal": ordinal,
            "status": "completed",
            "startedAt": started_at,
            "completedAt": completed_at,
        })
    };
    let ended = run(
        RUN,
        1,
        "1970-01-01T00:00:00.000Z",
        "1970-01-01T00:00:01.000Z",
    );
    // The run ended, but a task it delegated still runs and will wake the thread.
    let orchestrator = thread("subagent.updated", json!([ended]));
    orchestrator.change(|records| records.subagents = vec![json!({ "status": "running" })]);
    let threads = over(orchestrator).threads;
    // Without the option, the ended run is the answer, as before.
    let plain = threads.wait_for_thread(&wait(RUN)).await.unwrap();
    assert!(!plain.timed_out);
    assert_eq!(plain.run.unwrap()["id"], RUN);
    assert_eq!(plain.result_run, None);

    let input = ThreadManagementWaitInput {
        until_delegated_work_settled: true,
        ..wait(RUN)
    };
    let mut waiting = fork(&threads, input);
    subscribed(&threads, &mut waiting).await;
    // The task finishes; its delivery wakes the thread, whose next run answers.
    let wake = run(
        "run:thread-management:wait:wake",
        2,
        "1970-01-01T00:00:02.000Z",
        "1970-01-01T00:00:03.000Z",
    );
    let orchestrator = &threads.services.orchestrator;
    orchestrator.change(|records| {
        records.subagents = vec![json!({ "status": "completed" })];
        records.runs.push(wake.clone());
    });
    orchestrator.events.offer("subagent.updated", json!({}));

    let result = waiting.await.unwrap().unwrap();
    assert!(!result.timed_out);
    assert_eq!(result.run, Some(ended));
    assert_eq!(result.result_run, Some(wake));
}

#[tokio::test]
async fn a_turn_that_ended_without_its_result_is_waited_past_and_a_later_turn_answers_for_it() {
    let schema = json!({ "type": "object", "required": ["head"] });
    // The agent ended its turn to wait for something, without the result it was asked for.
    let owing = json!({ "id": RUN, "ordinal": 1, "status": "completed", "outputSchema": schema });
    let threads = over(thread("run.output-submitted", json!([owing]))).threads;
    let orchestrator = &threads.services.orchestrator;
    let until_output = |run_id: &str| ThreadManagementWaitInput {
        until_output: true,
        ..wait(run_id)
    };
    // Without the option the ended turn is the answer, as before.
    assert!(!threads.wait_for_thread(&wait(RUN)).await.unwrap().timed_out);
    // A turn asked for nothing owes nothing, so the option does not hold it.
    let plain = json!({ "id": "run:plain", "ordinal": 0, "status": "completed" });
    orchestrator.change(|records| records.runs.insert(0, plain.clone()));
    let input = until_output("run:plain");
    let result = tokio::select! {
        result = threads.wait_for_thread(&input) => result.unwrap(),
        () = orchestrator.events.subscribed.notified() => panic!("waited for a result"),
    };
    assert!(!result.timed_out);
    assert_eq!(result.run, Some(plain));
    orchestrator.change(|records| drop(records.runs.remove(0)));

    let mut waiting = fork(&threads, until_output(RUN));
    subscribed(&threads, &mut waiting).await;
    // Something wakes the thread. The turn it starts was asked for nothing, and submits anyway. A
    // request queued behind it asks for a result of its own, and is not the one owed.
    orchestrator.change(|records| {
        records.runs.extend([
            json!({ "id": "run:wake", "ordinal": 2, "status": "running" }),
            json!({ "id": "run:queued", "ordinal": 3, "status": "queued", "outputSchema": schema }),
        ]);
    });
    let command_id = "command:thread-management:owed";
    let accepted = threads
        .submit_run_output(THREAD, command_id, "{\"head\":\"abc\"}")
        .await;
    assert_eq!(accepted.unwrap(), RUN);
    assert_eq!(
        *orchestrator.dispatched.lock().unwrap(),
        [json!({
            "type": "run.output.submit",
            "commandId": command_id,
            "threadId": THREAD,
            "runId": RUN,
            "value": { "head": "abc" },
        })]
    );
    let output = json!({ "value": { "head": "abc" }, "submittedAt": "2026-01-01T00:00:00.000Z" });
    orchestrator.change(|records| records.runs[0]["output"] = output.clone());
    orchestrator.events.offer("run.output-submitted", json!({}));
    let result = waiting.await.unwrap().unwrap();
    assert!(!result.timed_out);
    let run = result.run.unwrap();
    assert_eq!((&run["id"], &run["output"]), (&json!(RUN), &output));

    // The result is given once: a later plain turn has nothing to submit to.
    let again = threads
        .submit_run_output(
            THREAD,
            "command:thread-management:owed:again",
            "{\"head\":\"def\"}",
        )
        .await
        .unwrap_err();
    assert!(again.to_string().contains("not asked for a result"));
}

#[tokio::test]
async fn wait_for_thread_settles_delegated_work_on_a_thread_rolled_back_past_its_only_run() {
    let rolled_back = json!({
        "id": RUN,
        "ordinal": 1,
        "status": "rolled_back",
        "startedAt": "1970-01-01T00:00:00.000Z",
        "completedAt": "1970-01-01T00:00:01.000Z",
    });
    let world = over(thread("no event", json!([rolled_back])));
    let input = ThreadManagementWaitInput {
        timeout_ms: 60_000,
        until_delegated_work_settled: true,
        ..wait(RUN)
    };
    let waiting = fork(&world.threads, input);
    // Nothing will ever run there again, so a wait still open runs out here.
    turns().await;
    world.clock.set(60_000);
    let result = waiting.await.unwrap().unwrap();
    assert!(!result.timed_out);
    assert_eq!(result.run, Some(rolled_back.clone()));
    assert_eq!(result.result_run, Some(rolled_back));
}

#[tokio::test]
async fn wait_for_thread_waits_for_output_only_from_a_run_that_was_asked_for_one() {
    let runs = rows(json!([
        { "id": "run:asked", "status": "completed", "outputSchema": { "type": "object" } },
        { "id": "run:plain", "status": "completed" },
    ]));
    let world = over(thread("no event", json!(runs)));
    let wait = |run_id: &str| {
        let input = ThreadManagementWaitInput {
            timeout_ms: 60_000,
            until_output: true,
            ..wait(run_id)
        };
        fork(&world.threads, input)
    };
    let (asked, plain) = (wait("run:asked"), wait("run:plain"));
    turns().await;
    world.clock.set(60_000);

    // A later turn may still submit the result the first run owes.
    let asked = asked.await.unwrap().unwrap();
    assert!(asked.timed_out);
    assert_eq!(asked.run.as_ref(), runs.first());
    // Nothing can submit one for a run that never asked, so its end is the answer.
    let plain = plain.await.unwrap().unwrap();
    assert!(!plain.timed_out);
    assert_eq!(plain.run.as_ref(), runs.last());
}

#[tokio::test]
async fn wait_for_thread_returns_the_cut_run_once_its_continuation_is_declined() {
    let cut = json!({ "id": RUN, "status": "cancelled" });
    let orchestrator = thread("run.updated", json!([cut]));
    *orchestrator.pending_continuation.lock().unwrap() = Some(RUN.to_owned());
    let threads = over(orchestrator).threads;
    let mut waiting = fork(&threads, wait(RUN));
    subscribed(&threads, &mut waiting).await;
    let orchestrator = &threads.services.orchestrator;
    *orchestrator.pending_continuation.lock().unwrap() = None;
    orchestrator.declined.notify_one();

    let result = waiting.await.unwrap().unwrap();
    assert!(!result.timed_out);
    assert_eq!(result.run, Some(cut));
}

#[tokio::test]
async fn a_wait_that_runs_out_answers_what_the_thread_became_meanwhile() {
    let world = over(thread(
        "no event",
        json!([{ "id": RUN, "ordinal": 1, "status": "running" }]),
    ));
    let orchestrator = &world.threads.services.orchestrator;
    for (status, timed_out) in [("running", true), ("completed", false)] {
        orchestrator.change(|records| records.runs[0]["status"] = json!("running"));
        let start = i64::from(!timed_out) * 3_600_000;
        let waiting = fork(&world.threads, wait(RUN));
        turns().await;
        // No event tells of this: only the last read sees it.
        orchestrator.change(|records| records.runs[0]["status"] = json!(status));
        world.clock.set(start + 3_600_000);
        let result = waiting.await.unwrap().unwrap();
        assert_eq!(result.timed_out, timed_out);
        assert_eq!(result.run.unwrap()["status"], status);
    }
}

#[tokio::test]
async fn a_wait_names_the_thread_or_the_run_that_it_did_not_find() {
    let threads = over(thread("no event", json!([]))).threads;
    let unknown_run = threads.wait_for_thread(&wait(RUN)).await.unwrap_err();
    assert_eq!(unknown_run.tag(), "ThreadManagementRunNotFoundError");
    let input = ThreadManagementWaitInput {
        run_id: None,
        ..wait(RUN)
    };
    let idle = threads.wait_for_thread(&input).await.unwrap();
    assert_eq!((idle.run, idle.timed_out), (None, false));
    let input = ThreadManagementWaitInput {
        project_id: "project:other".to_owned(),
        ..wait(RUN)
    };
    let other_project = threads.wait_for_thread(&input).await.unwrap_err();
    assert_eq!(
        other_project.to_string(),
        format!("Thread {THREAD} was not found in project project:other.")
    );
}
