#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use crate::node_calls::test_link::FakeLink as _;
use futures::StreamExt as _;
use ortres_protocol::message::Exit;
use pretty_assertions::assert_eq;

use super::*;
use crate::project::project_service::test_fixture::{Fixture, git, temp_directory};
use crate::workspace::task_folders::testkit::record_thread;

#[tokio::test]
async fn reads_the_index_of_a_stored_thread_only() {
    let sql = Fixture::new().deps.sql;
    record_thread(&sql, "one", None).await;
    let read = read_timeline_index();
    let index = sql.run(|connection| read(connection, "one")).await;
    assert_eq!(index.unwrap().len(), 0);
    let unknown = sql.run(|connection| read(connection, "none")).await;
    assert!(matches!(unknown, Err(ControlReadError::ThreadNotFound(_))));
}

#[tokio::test]
async fn names_the_branch_behind_a_ref() {
    let (_folder, root) = temp_directory("resolve-branch-");
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["commit", "-q", "--allow-empty", "-m", "initial"]);
    git(
        &root,
        &["remote", "add", "origin", "https://example.test/o"],
    );
    git(&root, &["update-ref", "refs/remotes/origin/topic", "HEAD"]);
    let resolve = resolve_branch_name("git".to_owned());
    let name = async |ref_name: &str| resolve(root.clone(), ref_name.to_owned()).await;
    assert_eq!(name("main").await, Ok(Some("main".to_owned())));
    assert_eq!(name("origin/topic").await, Ok(Some("topic".to_owned())));
    assert_eq!(name("topic").await, Ok(Some("topic".to_owned())));
    assert_eq!(name("absent").await, Ok(None));
    let missing = resolve_branch_name("git-is-not-here".to_owned());
    assert!(missing(root.clone(), "main".to_owned()).await.is_err());
}

#[tokio::test]
async fn asks_node_when_a_usage_limit_ends() {
    let node = Arc::<NodeCalls>::default();
    let ask = usage_limit_reset_at(Arc::clone(&node));
    let input = || ("codex".to_owned(), "https://hub.test".to_owned(), None);
    let (driver, endpoint, model) = input();
    assert_eq!(ask(driver, endpoint, model).await, None);

    let mut requests = node.subscribe();
    let at = "2026-06-21T00:00:00.000Z";
    for (answer, expected) in [
        (Exit::Success(json!(at)), Some(at.to_owned())),
        (Exit::Success(Value::Null), None),
        (Exit::die("unreadable"), None),
    ] {
        let (driver, endpoint, model) = input();
        let (reset_at, ()) = tokio::join!(ask(driver, endpoint, model), async {
            let request = requests.next().await.unwrap().unwrap().remove(0);
            assert_eq!(request["tag"], json!(USAGE_LIMIT_RESET_AT));
            assert_eq!(
                request["payload"],
                json!({ "driver": "codex", "endpoint": "https://hub.test", "model": null })
            );
            node.answer(request["id"].as_u64().unwrap(), answer);
        });
        assert_eq!(reset_at, expected);
    }
}
