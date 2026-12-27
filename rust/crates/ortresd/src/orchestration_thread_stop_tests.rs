#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Mutex;

use ortres_orchestration::thread_management_service::{ForceStopOutcome, StopWorkflowReason};
use pretty_assertions::assert_eq;
use serde_json::json;

use super::*;

#[derive(Default)]
struct Threads(Mutex<Vec<String>>);

impl ThreadStops for Threads {
    fn stop_workflow<'a>(
        &'a self,
        input: &'a StopWorkflowInput,
    ) -> BoxFuture<'a, Result<(), StopWorkflowError>> {
        self.0.lock().unwrap().push(input.subagent_id.clone());
        let result = match input.subagent_id.as_str() {
            "running" => Ok(()),
            _ => Err(StopWorkflowError {
                thread_id: input.thread_id.clone(),
                subagent_id: input.subagent_id.clone(),
                reason: StopWorkflowReason::NotRunning,
                cause: None,
            }),
        };
        std::future::ready(result).boxed()
    }

    fn force_stop_thread<'a>(
        &'a self,
        thread_id: &'a str,
        run_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<ForceStopThreadResult, ForceStopThreadError>> {
        self.0
            .lock()
            .unwrap()
            .push(format!("{thread_id} {run_id:?}"));
        let result = match run_id {
            None => Ok(ForceStopThreadResult {
                outcome: ForceStopOutcome::Shared,
                shared_with_thread_ids: vec!["other".to_owned()],
            }),
            Some(_) => Err(ForceStopThreadError {
                thread_id: thread_id.to_owned(),
                superseded: true,
                cause: None,
            }),
        };
        std::future::ready(result).boxed()
    }
}

fn error(result: Result<Value, Failure>) -> String {
    match result {
        Err(Failure::Fail(error)) => error.to_string(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn reads_the_ids_trimmed_and_refuses_a_null_run() {
    assert_eq!(
        read_force_stop(&json!({ "threadId": " t ", "runId": " r " })),
        Some(ForceStopInput {
            thread_id: "t".to_owned(),
            run_id: Some("r".to_owned()),
        })
    );
    assert!(read_force_stop(&json!({ "threadId": "t", "runId": null })).is_none());
    assert!(read_force_stop(&json!({ "threadId": "  " })).is_none());
    assert!(read_stop_workflow(&json!({ "threadId": "t" })).is_none());
}

#[tokio::test]
async fn answers_nothing_for_a_stopped_workflow_and_the_reason_for_one_that_is_not_running() {
    let threads = Threads::default();
    let input = |subagent: &str| {
        read_stop_workflow(&json!({ "threadId": "t", "subagentId": subagent })).expect("input")
    };
    let stopped = stop_workflow(&threads, input("running")).await;
    assert_eq!(stopped.expect("stopped"), Value::Null);
    assert_eq!(
        error(stop_workflow(&threads, input("done")).await),
        r#"{"_tag":"OrchestrationV2StopWorkflowError","threadId":"t","subagentId":"done","reason":"not-running"}"#
    );
}

#[tokio::test]
async fn answers_the_outcome_of_a_force_stop_and_why_a_newer_run_refused_it() {
    let threads = Threads::default();
    let input = |run: Option<&str>| ForceStopInput {
        thread_id: "t".to_owned(),
        run_id: run.map(str::to_owned),
    };
    let stopped = force_stop_thread(&threads, input(None))
        .await
        .expect("stopped");
    assert_eq!(
        stopped.to_string(),
        r#"{"outcome":"shared","sharedWithThreadIds":["other"]}"#
    );
    assert_eq!(
        error(force_stop_thread(&threads, input(Some("r"))).await),
        r#"{"_tag":"OrchestrationV2ForceStopThreadError","threadId":"t","reason":"superseded"}"#
    );
    assert_eq!(*threads.0.lock().unwrap(), ["t None", "t Some(\"r\")"]);
}
