#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use crate::orchestrator::message::DispatchMode;
use crate::orchestrator::message::queue_message::tests::{
    agent, ask_to_stop, busy, change_turn, records, run_of, set_goal, working,
};
use crate::orchestrator::prelude::*;
use crate::orchestrator::world::{World, codex, queue};

/// Whether the notice joins run 1. Otherwise it stays queued.
async fn joins(world: &World, command: &Value, delegated_completion: Option<&Value>) -> bool {
    let mut records = records(world).await;
    for (id, wake) in [("eager", "always"), ("patient", "settled_only")] {
        records
            .subagents
            .push(json!({"id": id, "completionWake": wake}));
    }
    let mode = world.orchestrator.orchestrator.steer_notice(
        command,
        &records,
        delegated_completion,
        DispatchMode::QueueAfterActive,
    );
    match mode.await.unwrap() {
        DispatchMode::QueueAfterActive => false,
        DispatchMode::SteerActive { target_run_id } => {
            assert_eq!(target_run_id, "run:thread:a:ordinal:1");
            true
        }
        mode => panic!("a notice never becomes {mode:?}"),
    }
}

fn notice(source: Value, summary: &str) -> Value {
    let fields = json!({
        "text": format!("{summary}\nexit 0: built 12 files"),
        "notification": {"source": source, "outcome": "updated", "summary": summary},
    });
    queue("a", "notice", agent("server", fields))
}

fn question(summary: &str) -> Value {
    let source = json!({
        "kind": "delegated_task",
        "taskIds": ["task:question"],
        "childThreadId": "child",
    });
    notice(source, summary)
}

fn command_finished() -> Value {
    notice(json!({"kind": "command"}), "Background command finished")
}

/// `{notice, goal, steers}` of the TypeScript case. The steer itself waits for its port.
#[tokio::test]
async fn a_notice_steers_into_the_running_turn() {
    let world = working(codex()).await;
    assert!(joins(&world, &question("Delegated task has a question"), None).await);
    let reads_like_a_command = question("/review is ready");
    assert!(!joins(&world, &reads_like_a_command, None).await);
    assert!(!joins(&world, &command_finished(), None).await);
    set_goal(&world, "active").await;
    assert!(joins(&world, &command_finished(), None).await);
    set_goal(&world, "paused").await;
    assert!(!joins(&world, &command_finished(), None).await);

    world.dispatch(&reads_like_a_command).await.unwrap();
    let queued = run_of(&world, "notice").await;
    assert_eq!(queued["status"], "queued");
    let projection = world.projection("a").await;
    let message = find(list(&projection, "messages"), Some("message:notice")).unwrap();
    assert_eq!(
        message["notification"],
        reads_like_a_command["notification"]
    );
}

/// The TypeScript rows `after delivery` and `settled only`. The world has no provider that steers
/// by interrupting its tools, or not at all.
#[tokio::test]
async fn delivers_mailbox_notification_when_completion_wins() {
    let world = working(codex()).await;
    let wake = queue("a", "wake", agent("server", json!({})));
    let tasks = |ids: &[&str]| json!({"taskIds": ids});
    assert!(joins(&world, &wake, Some(&tasks(&["eager"]))).await);
    assert!(!joins(&world, &wake, Some(&tasks(&["patient"]))).await);
    assert!(!joins(&world, &wake, Some(&tasks(&["eager", "patient"]))).await);
    assert!(!joins(&world, &wake, Some(&tasks(&["gone"]))).await);
}

#[tokio::test]
async fn a_notice_waits_when_no_turn_can_take_it() {
    let question = question("Delegated task has a question");
    let with = |fields: Value| spread(&question, fields);
    let world = working(codex()).await;
    assert!(!joins(&world, &with(json!({"freshContext": true})), None).await);
    let declined = with(json!({"steerFollowUpOfRunId": "run:thread:a:ordinal:1"}));
    assert!(!joins(&world, &declined, None).await);
    change_turn(&world, json!({"status": "pending"})).await;
    assert!(!joins(&world, &question, None).await);
    change_turn(&world, json!({"status": "running"})).await;
    ask_to_stop(&world, 1).await;
    assert!(!joins(&world, &question, None).await);

    // The run has started, but no session is alive.
    let world = busy(codex()).await;
    world.running("a", 1).await;
    assert!(!joins(&world, &question, None).await);
}
