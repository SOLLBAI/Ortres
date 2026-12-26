#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::*;
use crate::shell_snapshot::{
    get_agent_awareness_snapshot, get_shell_snapshot, read_shell_snapshot,
};
use crate::shell_thread_rows::ShellRowOptions;
use crate::thread_records::test_fixture::{NOW, apply, database, run, thread, with};

struct NoHosts;

impl ChangeRequestHosts for NoHosts {
    fn parse_change_request_url(
        &self,
        _url: &str,
    ) -> Option<crate::thread_pull_requests::ChangeRequestLink> {
        None
    }

    fn canonical_repository_key(&self, key: &str) -> String {
        key.to_owned()
    }

    fn has_repository_key(&self, _key: &str) -> bool {
        false
    }
}

/// `live`, `settled`, `archived` and `gone`, which was deleted.
fn threads() -> Connection {
    let connection = database();
    for (id, patch) in [
        ("live", json!({})),
        ("settled", json!({ "settledOverride": "settled" })),
        ("archived", json!({ "archivedAt": NOW })),
        ("gone", json!({ "deletedAt": NOW })),
    ] {
        apply(&connection, "thread.created", id, with(thread(id), patch));
    }
    connection
}

fn ids(snapshot: &Value) -> Vec<&str> {
    let threads = snapshot["threads"].as_array().unwrap();
    threads
        .iter()
        .map(|thread| thread["id"].as_str().unwrap())
        .collect()
}

fn pull_requests(connection: &Connection, id: Option<&str>, unsettled_only: bool) -> Value {
    get_pull_request_snapshot(connection, id, unsettled_only, &NoHosts).unwrap()
}

#[test]
fn reads_the_live_threads_or_the_one_asked_for() {
    let connection = threads();
    assert_eq!(
        ids(&pull_requests(&connection, None, false)),
        ["live", "settled"]
    );
    assert_eq!(ids(&pull_requests(&connection, None, true)), ["live"]);
    assert_eq!(
        ids(&pull_requests(&connection, Some("archived"), false)),
        ["archived"]
    );
    assert!(ids(&pull_requests(&connection, Some("gone"), false)).is_empty());
    assert_eq!(
        pull_requests(&connection, None, false)["snapshotSequence"],
        0
    );
}

#[test]
fn keeps_only_the_fields_of_a_pull_request_thread() {
    let connection = threads();
    // A field the read does not need cannot fail it.
    connection
        .execute_batch(
            "UPDATE orchestration_v2_projection_threads
               SET payload_json = json_set(payload_json, '$.title', 7) WHERE thread_id = 'live'",
        )
        .unwrap();
    let snapshot = pull_requests(&connection, Some("live"), false);
    assert_eq!(
        snapshot["threads"][0],
        json!({
            "id": "live",
            "projectId": "project",
            "lineage": { "parentThreadId": null, "relationshipToParent": null, "rootThreadId": "live" },
            "createdAt": NOW,
            "updatedAt": NOW,
            "branch": null,
            "worktreePath": null,
            "archivedAt": null,
            "settledOverride": null,
            "settledAt": null,
            "pullRequests": [],
        })
    );
    connection
        .execute_batch(
            "UPDATE orchestration_v2_projection_threads
               SET payload_json = json_remove(payload_json, '$.branch') WHERE thread_id = 'live'",
        )
        .unwrap();
    assert_eq!(
        get_pull_request_snapshot(&connection, Some("live"), false, &NoHosts),
        None
    );
}

#[test]
fn awareness_reads_the_listed_active_threads_as_their_shells_read() {
    let connection = threads();
    let running = run("live", "run:1", 1, "running");
    apply(&connection, "run.created", "live", running);
    let awareness = get_agent_awareness_snapshot(&connection, None).unwrap();
    assert_eq!(ids(&awareness), ["live", "settled"]);
    let shells = get_shell_snapshot(&connection, &ShellRowOptions::default()).unwrap();
    for thread in awareness["threads"].as_array().unwrap() {
        let shell = (shells["threads"].as_array().unwrap().iter())
            .find(|shell| shell["id"] == thread["id"])
            .unwrap();
        for (key, value) in thread.as_object().unwrap() {
            let shown = shell.get(key).cloned().unwrap_or(Value::Null);
            assert_eq!(*value, shown, "{key} of {}", thread["id"]);
        }
    }
    let one = get_agent_awareness_snapshot(&connection, Some("archived")).unwrap();
    assert_eq!(ids(&one), ["archived"]);
}

#[test]
fn a_shell_read_decodes_after_the_rows_are_read() {
    let connection = threads();
    let options = ShellRowOptions::default();
    let read = read_shell_snapshot(&connection, &options).unwrap();
    let before = get_shell_snapshot(&connection, &options);
    connection
        .execute_batch("DELETE FROM orchestration_v2_projection_threads")
        .unwrap();
    assert_eq!(read.decode(), before);
}

#[test]
fn half_an_emoji_does_not_fail_the_read() {
    let connection = threads();
    connection
        .execute_batch(
            r#"UPDATE orchestration_v2_projection_threads
               SET payload_json = replace(payload_json, '"title":"', '"title":"\ud83d')"#,
        )
        .unwrap();
    assert_eq!(
        ids(&pull_requests(&connection, None, false)),
        ["live", "settled"]
    );
}
