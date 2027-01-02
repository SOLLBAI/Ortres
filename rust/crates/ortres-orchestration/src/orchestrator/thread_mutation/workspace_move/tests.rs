#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};

use crate::orchestrator::world::{World, create, message, on};

fn move_to(project_id: &str, worktree_path: Option<&str>) -> Value {
    on(
        "a",
        "thread.workspace.move",
        json!({
            "projectId": project_id,
            "worktreePath": worktree_path,
            "expectedProjectId": "p",
            "expectedWorktreePath": "/work/p/thread-a",
        }),
    )
}

#[tokio::test]
async fn moves_a_thread_without_a_session() {
    let world = World::new().await;
    world.project("moved").await;
    world
        .dispatch(&create(
            "a",
            json!({
                "branch": "feature/a",
                "worktreePath": "/work/p/thread-a",
            }),
        ))
        .await
        .unwrap();

    let result = world.dispatch(&move_to("moved", None)).await.unwrap();

    let thread = world.thread("a").await;
    assert_eq!(thread["projectId"], "moved");
    assert_eq!(thread["worktreePath"], Value::Null);
    assert_eq!(thread["branch"], Value::Null);
    assert_eq!(thread["branchPullRequest"], Value::Null);
    assert!(
        World::event_types(&result).contains(&"thread.metadata-updated"),
        "{:?}",
        World::event_types(&result)
    );
}

#[tokio::test]
async fn moves_a_thread_with_a_session_and_detaches_the_session() {
    let world = World::new().await;
    world.project("moved").await;
    world
        .dispatch(&create(
            "a",
            json!({
                "branch": "feature/a",
                "worktreePath": "/work/p/thread-a",
            }),
        ))
        .await
        .unwrap();
    world.dispatch(&message("a", "1", json!({}))).await.unwrap();
    let session_id = world.attached("a", 1, json!({})).await;
    world.running("a", 1).await;
    world.ended("a", 1, "completed").await;
    let before = world.projection("a").await;

    let result = world.dispatch(&move_to("moved", None)).await.unwrap();

    let thread = world.thread("a").await;
    assert_eq!(thread["projectId"], "moved");
    assert_eq!(thread["worktreePath"], Value::Null);
    assert_eq!(world.projection("a").await["messages"], before["messages"]);
    let types = World::event_types(&result);
    assert!(types.contains(&"thread.metadata-updated"), "{types:?}");
    assert!(types.contains(&"provider-session.detached"), "{types:?}");
    let effects = serde_json::to_string(&world.effects("thread.workspace.move:a").await).unwrap();
    assert!(effects.contains(&session_id), "{effects}");
}

#[tokio::test]
async fn refuses_a_move_from_a_stale_workspace() {
    let world = World::new().await;
    world.project("moved").await;
    world
        .dispatch(&create(
            "a",
            json!({"branch": "feature/a", "worktreePath": "/work/p/thread-a"}),
        ))
        .await
        .unwrap();

    let command = on(
        "a",
        "thread.workspace.move",
        json!({
            "projectId": "moved",
            "worktreePath": null,
            "expectedProjectId": "p",
            "expectedWorktreePath": "/work/p/other",
        }),
    );
    let refused = world.refused(&command).await;
    assert_eq!(
        refused.cause().map(ToString::to_string),
        Some("The thread's workspace changed. Try again.".to_owned())
    );
    assert_eq!(world.thread("a").await["projectId"], "p");
}
