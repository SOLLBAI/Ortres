use pretty_assertions::assert_eq;

use super::*;
use crate::mcp::orchestrator_mcp_service::tests::{World, scope};

/// Marks every named task, as the mocked service of `core.test.ts` does.
struct Marks;

impl AwaitsBackground for Marks {
    fn await_background_tasks<'a>(
        &'a self,
        input: &'a AwaitBackgroundTasksInput,
    ) -> BoxFuture<'a, Result<AwaitedBackgroundTasks, ThreadManagementBackgroundWaitError>> {
        let matched = input.task_ids.clone();
        async move {
            Ok(AwaitedBackgroundTasks {
                matched,
                unmatched: Vec::new(),
            })
        }
        .boxed()
    }
}

fn wait(value: Value) -> Wait {
    decode(value.as_object().unwrap()).unwrap()
}

#[tokio::test]
async fn t3_background_wait_marks_work_from_a_turn_claude_started_before_t3_started_its_run() {
    let world = World::new().await;
    world.thread("parent", "Parent", "full-access").await;
    let threads = world.service.threads.as_ref();
    let input = wait(json!({ "taskIds": ["checks"] }));
    let marked = mark(threads, &Marks, &scope(Some("parent")), input).await;
    assert_eq!(
        marked.unwrap(),
        json!({ "matched": ["checks"], "unmatched": [] })
    );
}

#[tokio::test]
async fn a_thread_without_a_live_session_is_told_so() {
    let world = World::new().await;
    world.thread("parent", "Parent", "full-access").await;
    let threads = world.service.threads.as_ref();
    let input = wait(json!({ "taskIds": ["checks"] }));
    let refused = mark(threads, threads, &scope(Some("parent")), input).await;
    assert_eq!(
        refused.unwrap_err(),
        OrchestratorMcpFailure {
            code: "orchestration_error",
            message: "This thread has no live provider session.".to_owned(),
        }
    );
}
