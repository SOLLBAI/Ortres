//! Node's door to the projects, beside the one of `projects.mutate`.

use std::sync::Arc;

use pretty_assertions::assert_eq;

use super::*;
use crate::project::project_clone_host::tests::Fixture as Clones;
use crate::project::project_service::ProjectEventSink;
use crate::project::project_service::test_fixture::{Fixture, GatedSink};

const ROOT: &str = "/work/shared";

fn create(project_id: &str) -> Value {
    json!({
        "type": "project.create", "commandId": format!("create:{project_id}"),
        "projectId": project_id, "title": "Shared", "workspaceRoot": ROOT,
    })
}

/// The first create waits at its commit, so that the second comes while it is not yet stored.
async fn both_doors(node_first: bool) {
    let (fixture, clones) = (Fixture::new(), Clones::here().await);
    let gate = Arc::new(GatedSink::new(&fixture, |input| {
        input.command_id == "create:first"
    }));
    let service = fixture.service_over(Arc::clone(&gate) as Arc<dyn ProjectEventSink>);
    let through = async |node: bool, project_id: &str| -> Result<(), Value> {
        let input = create(project_id);
        if node {
            let answer = call(&service, &fixture.sink.events, MUTATE, input).await;
            match answer {
                Ok(answer) => {
                    assert_eq!(answer["project"]["id"], project_id);
                    assert!(answer["publishThrough"].as_f64().unwrap() > 0.0);
                    Ok(())
                }
                Err(Failure::Fail(error)) => {
                    assert_eq!(error["projectId"], project_id);
                    Err(error["conflictingProjectId"].clone())
                }
                Err(other) => panic!("{other:?}"),
            }
        } else {
            let mutation = read(&input).unwrap();
            let answer = super::super::project_methods::mutate(&service, clones.clones, mutation);
            match answer.await {
                Ok(_) => Ok(()),
                Err(Failure::Fail(error)) => {
                    assert_eq!(error["cause"]["name"], "ProjectConflictError");
                    Err(json!("first"))
                }
                Err(other) => panic!("{other:?}"),
            }
        }
    };
    let second = async {
        gate.reached.notified().await;
        let second = through(!node_first, "second");
        tokio::pin!(second);
        // It gets as far as it can before the first is stored.
        for _ in 0..1000 {
            assert!(futures::poll!(&mut second).is_pending());
            tokio::task::yield_now().await;
        }
        gate.release.notify_one();
        second.await
    };
    let (first, second) = tokio::join!(through(node_first, "first"), second);
    assert_eq!(first, Ok(()));
    assert_eq!(second, Err(json!("first")));
    let stored = fixture
        .rows("SELECT project_id FROM projection_projects WHERE deleted_at IS NULL")
        .await;
    assert_eq!(stored, vec![vec![json!("first")]]);
}

#[tokio::test]
async fn one_of_two_creates_of_a_folder_succeeds_whichever_door_is_first() {
    both_doors(true).await;
    both_doors(false).await;
}

#[tokio::test]
async fn updates_and_deletes_for_node_and_refuses_in_nodes_words() {
    let fixture = Fixture::new();
    let service = fixture.service();
    let ask =
        |method: &'static str, input: Value| call(&service, &fixture.sink.events, method, input);
    ask(MUTATE, create("p")).await.unwrap();
    let update = json!({
        "type": "project.update", "commandId": "update", "projectId": "p", "title": "Renamed",
    });
    let updated = ask(MUTATE, update).await.unwrap();
    assert_eq!(updated["project"]["title"], "Renamed");
    assert_eq!(ask(SYNC_FOLDERS, json!("p")).await.unwrap(), Value::Null);
    let delete =
        |command: &str| json!({ "type": "project.delete", "commandId": command, "projectId": "p" });
    let deleted = ask(MUTATE, delete("delete")).await.unwrap();
    assert!(deleted["project"]["deletedAt"].is_string());
    assert_eq!(ask(SYNC_FOLDERS, json!("p")).await.unwrap(), Value::Null);
    let Err(Failure::Fail(refused)) = ask(MUTATE, delete("again")).await else {
        panic!("a deleted project is not deleted again");
    };
    assert_eq!(
        refused,
        json!({ "_tag": "ProjectNotFoundError", "projectId": "p" })
    );
    assert!(matches!(
        ask(MUTATE, json!({ "type": "project.rename" })).await,
        Err(Failure::Die(_))
    ));
}
