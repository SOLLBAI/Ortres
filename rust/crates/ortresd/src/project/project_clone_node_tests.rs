#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Mutex;

use ortres_protocol::Exit;
use pretty_assertions::assert_eq;

use super::test_node::{FakeNode, died, start};
use super::*;

fn refreshes() -> (Refresh, Arc<Mutex<Vec<String>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    let refresh: Refresh = Arc::new(move |cwd| {
        let log = Arc::clone(&log);
        Box::pin(async move { log.lock().unwrap().push(cwd) })
    });
    (refresh, seen)
}

fn hooks(fake: &FakeNode) -> (NodeProjectCloneHooks, Arc<Mutex<Vec<String>>>) {
    let (refresh, seen) = refreshes();
    (
        NodeProjectCloneHooks::new(Arc::clone(&fake.node), refresh),
        seen,
    )
}

fn create_input() -> CreateProjectInput {
    CreateProjectInput {
        project_id: "p1".to_owned(),
        title: "Repo".to_owned(),
        workspace_root: "/work/repo".to_owned(),
        created_at: "2026-01-01T00:00:00.000Z".to_owned(),
    }
}

fn cloned_input() -> OnClonedInput {
    OnClonedInput {
        project_id: "p1".to_owned(),
        workspace_root: "/work/repo".to_owned(),
    }
}

#[tokio::test]
async fn asks_node_to_create_the_project() {
    let fake = start(|_, _| Exit::Success(json!({ "status": "created" })));
    let (hooks, _) = hooks(&fake);
    assert_eq!(hooks.create_project(create_input()).await, Ok(()));
    assert_eq!(
        fake.asked(),
        [(
            CREATE.to_owned(),
            json!({ "projectId": "p1", "title": "Repo", "workspaceRoot": "/work/repo" })
        )]
    );
}

#[tokio::test]
async fn passes_on_the_project_that_owns_the_destination() {
    let fake =
        start(|_, _| Exit::Success(json!({ "status": "conflict", "conflictingProjectId": "p0" })));
    let (hooks, _) = hooks(&fake);
    assert_eq!(
        hooks.create_project(create_input()).await,
        Err(ProjectCloneCreateError::Conflict {
            conflicting_project_id: "p0".to_owned()
        })
    );
}

#[tokio::test]
async fn a_node_that_fails_or_is_gone_creates_no_project() {
    let failed = Err(ProjectCloneCreateError::Other(
        "Failed to create clone project.".to_owned(),
    ));
    let fake = start(|_, _| died());
    let (broken, _) = hooks(&fake);
    assert_eq!(broken.create_project(create_input()).await, failed);

    let (refresh, _) = refreshes();
    let gone = NodeProjectCloneHooks::new(Arc::default(), refresh);
    assert_eq!(gone.create_project(create_input()).await, failed);
}

#[tokio::test]
async fn a_recorded_clone_refreshes_ortresd() {
    let fake = start(|_, _| Exit::Success(json!({})));
    let (hooks, refreshed) = hooks(&fake);
    assert_eq!(hooks.on_cloned(cloned_input()).await, Ok(()));
    assert_eq!(
        fake.asked(),
        [(
            DONE.to_owned(),
            json!({ "projectId": "p1", "workspaceRoot": "/work/repo" })
        )]
    );
    assert_eq!(*refreshed.lock().unwrap(), ["/work/repo"]);
}

#[tokio::test]
async fn a_clone_node_could_not_record_is_an_error() {
    let fake = start(|_, _| died());
    let (hooks, refreshed) = hooks(&fake);
    let error = hooks.on_cloned(cloned_input()).await.expect_err("failed");
    assert!(error.contains("could not be updated"));
    assert_eq!(*refreshed.lock().unwrap(), ["/work/repo"]);
}

#[tokio::test]
async fn a_publish_refreshes_node_then_ortresd() {
    let fake = start(|_, _| Exit::Success(json!({})));
    let (hooks, refreshed) = hooks(&fake);
    hooks.published("/work/repo".to_owned()).await;
    assert_eq!(
        fake.asked(),
        [(PUBLISHED.to_owned(), json!({ "cwd": "/work/repo" }))]
    );
    assert_eq!(*refreshed.lock().unwrap(), ["/work/repo"]);
}
