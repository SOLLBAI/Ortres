use serde_json::json;

use super::dispatch::insert_receipt;
use super::fixture::{FakeOrchestrator, accepted, over, records};
use crate::orchestrator::OrchestratorV2DispatchResult;

const THREAD: &str = "thread:thread-management:output";

#[tokio::test]
async fn a_retried_submission_answers_for_the_run_it_went_to() {
    let command_id = "command:thread-management:output";
    let orchestrator = FakeOrchestrator {
        dispatch: Box::new(|_, _| {
            Ok(OrchestratorV2DispatchResult {
                stored_events: vec![
                    json!({ "event": { "type": "run.output-submitted", "runId": "run:first" } }),
                ],
                ..accepted()
            })
        }),
        ..FakeOrchestrator::default()
    }
    .with_thread(records(json!({
        "thread": { "id": THREAD, "deletedAt": null },
        "runs": [
            { "id": "run:first", "ordinal": 1, "status": "completed" },
            {
                "id": "run:second",
                "ordinal": 2,
                "status": "running",
                "outputSchema": { "type": "object" },
            },
        ],
    })));
    let world = over(orchestrator);
    insert_receipt(&world, THREAD, command_id, "run.output.submit").await;
    let submitted = world.threads.submit_run_output(THREAD, command_id, "{}");
    assert_eq!(submitted.await.unwrap(), "run:first");
}

#[tokio::test]
async fn a_value_that_does_not_fit_the_schema_is_refused_with_its_problem() {
    let world = over(FakeOrchestrator::default().with_thread(records(json!({
        "thread": { "id": THREAD, "deletedAt": null },
        "runs": [{
            "id": "run:asked",
            "ordinal": 1,
            "status": "running",
            "outputSchema": { "type": "object", "required": ["head"] },
        }],
    }))));
    let submitted = world.threads.submit_run_output(THREAD, "command", "{}");
    assert_eq!(
        submitted.await.unwrap_err().to_string(),
        "The result does not match the schema."
    );
    let orchestrator = &world.threads.services.orchestrator;
    assert!(orchestrator.dispatched_types().is_empty());
}

#[tokio::test]
async fn a_result_owed_from_before_a_fresh_context_is_no_longer_asked_for() {
    let world = over(FakeOrchestrator::default().with_thread(records(json!({
        "thread": { "id": THREAD, "deletedAt": null },
        "runs": [
            {
                "id": "run:owing",
                "ordinal": 1,
                "status": "completed",
                "outputSchema": { "type": "object" },
            },
            { "id": "run:fresh", "ordinal": 2, "status": "running", "freshContext": true },
        ],
    }))));
    let submitted = world.threads.submit_run_output(THREAD, "command", "{}");
    assert_eq!(
        submitted.await.unwrap_err().to_string(),
        "This turn was not asked for a result. Reply in your message instead."
    );
}
