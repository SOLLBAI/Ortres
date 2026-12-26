#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};

use crate::orchestrator::world::{World, create, message, on};

fn adopt(thread: &str, id: &str, project: &str) -> Value {
    let fields = json!({"commandId": id, "projectId": project});
    on(thread, "thread.project.adopt-folder", fields)
}

/// "moves a thread into a project rooted at its own folder".
#[tokio::test]
async fn moves_a_thread_into_the_project_of_its_folder() {
    let world = World::new().await;
    for project in ["scratch", "folder", "other"] {
        world.project(project).await;
    }
    for thread in ["idle", "busy"] {
        let fields = json!({"projectId": "scratch", "worktreePath": "/work/folder"});
        world.dispatch(&create(thread, fields)).await.unwrap();
    }
    world
        .dispatch(&message("busy", "1", json!({})))
        .await
        .unwrap();

    for (thread, id, project, cause) in [
        (
            "idle",
            "other",
            "other",
            "Thread idle does not work in /work/other.",
        ),
        (
            "idle",
            "missing",
            "missing",
            "Thread idle cannot move to missing project missing.",
        ),
        (
            "busy",
            "busy",
            "folder",
            "Thread busy still has work in progress. Finish or stop it first.",
        ),
    ] {
        let refused = world.refused(&adopt(thread, id, project)).await;
        assert_eq!(
            refused.cause().map(ToString::to_string),
            Some(cause.to_owned())
        );
    }

    world
        .dispatch(&adopt("idle", "folder", "folder"))
        .await
        .unwrap();
    let moved = world.shell("idle").await.unwrap();
    assert_eq!(moved["projectId"], "folder");
    assert_eq!(moved["worktreePath"], Value::Null);
    assert_eq!(world.shell("busy").await.unwrap()["projectId"], "scratch");
}
