#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use crate::node_calls::test_link::FakeLink as _;
use std::path::Path;

use futures::StreamExt;
use ortres_protocol::Exit;
use pretty_assertions::assert_eq;

use super::*;
use crate::owned_tables::testing::{TestTables, tables};
use crate::project::project_service::test_fixture::temp_directory;

#[derive(Clone, Copy)]
enum Create {
    Made,
    Refused,
    NodeLeaves,
    /// Applied, and the answer is lost on the way back.
    AnswerLost,
}

/// Asks for a named project while a stand-in for Node dispatches. Answers with what the client
/// got, the folders left below `projects`, and what must live as long as they are looked at.
async fn create(
    outcome: Create,
) -> (
    Result<Value, Failure>,
    Vec<String>,
    (TestTables, tempfile::TempDir),
) {
    let (directory, base_dir) = temp_directory("t3-node-projects-");
    let tables = tables().with_projects(&[]);
    let node = Arc::new(NodeCalls::default());
    let mut requests = node.subscribe();
    let sources = Sources {
        node: Arc::clone(&node),
        db: tables.store(),
        vcs: Arc::new(crate::vcs_driver_registry::layer()),
        git: Arc::new(Some("git".to_owned())),
        state_dir: Path::new(&base_dir)
            .join("userdata")
            .to_string_lossy()
            .into_owned(),
    };
    let host = NodeProjectFolders::default();
    let dispatcher = async {
        while let Some(request) = requests.next().await {
            let request = request.expect("request").remove(0);
            let id = request["id"].as_u64().expect("id");
            let input = &request["payload"]["input"];
            if request["payload"]["op"] == "ready" {
                node.answer(id, Exit::Success(json!({ "ok": null })));
                continue;
            }
            assert_eq!(request["payload"]["op"], "projectCreate");
            let answer = match outcome {
                Create::Made => {
                    let project = input["projectId"].as_str().expect("project");
                    tables.add_project(project, input["workspaceRoot"].as_str().expect("root"));
                    json!({ "ok": { "projectId": project } })
                }
                Create::Refused => json!({ "error": {
                    "message": "Refused.",
                    "defect": { "name": "ProjectOperationError", "message": "Refused." },
                } }),
                Create::NodeLeaves => break,
                Create::AnswerLost => {
                    let project = input["projectId"].as_str().expect("project");
                    tables.add_project(project, input["workspaceRoot"].as_str().expect("root"));
                    break;
                }
            };
            node.answer(id, Exit::Success(answer));
        }
        drop(requests);
        std::future::pending::<()>().await;
    };
    let answer = tokio::select! {
        answer = create_new(&host, sources, "My App".to_owned()) => answer,
        () = dispatcher => unreachable!("the dispatcher does not end"),
    };
    let folders = std::fs::read_dir(Path::new(&base_dir).join("projects"))
        .expect("projects")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    (answer, folders, (tables, directory))
}

#[tokio::test]
async fn a_named_project_is_scaffolded_here_and_created_by_node() {
    let (answer, folders, _kept) = create(Create::Made).await;
    let answer = answer.expect("created");
    assert_eq!(folders, ["my-app"]);
    let root = answer["workspaceRoot"].as_str().expect("root");
    assert!(Path::new(root).join("README.md").exists());
    assert!(answer["projectId"].is_string());
}

#[tokio::test]
async fn a_refused_create_removes_the_folder_and_carries_nodes_error() {
    let (answer, folders, _kept) = create(Create::Refused).await;
    let Err(Failure::Fail(error)) = answer else {
        panic!("{answer:?}");
    };
    assert_eq!(error["message"], "Failed to create the project.");
    assert_eq!(error["cause"]["cause"]["message"], "Refused.");
    assert!(folders.is_empty(), "{folders:?}");
}

#[tokio::test]
async fn a_create_node_never_confirmed_keeps_its_folder() {
    let (answer, folders, _kept) = create(Create::NodeLeaves).await;
    let Err(Failure::Fail(error)) = answer else {
        panic!("{answer:?}");
    };
    let message = error["message"].as_str().expect("message");
    assert!(message.contains("Check before trying again."), "{message}");
    assert!(message.ends_with("my-app"), "{message}");
    assert_eq!(folders, ["my-app"]);
}

#[tokio::test]
async fn a_create_that_happened_is_answered_though_its_answer_was_lost() {
    let (answer, folders, _kept) = create(Create::AnswerLost).await;
    assert!(answer.expect("created")["projectId"].is_string());
    assert_eq!(folders, ["my-app"]);
}
