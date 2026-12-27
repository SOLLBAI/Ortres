//! Node's answers over the RPC socket (`apps/server/scripts/rust-rpc-golden.ts` against a
//! throwaway server), one folder per method in `rust/fixtures/golden`. Each server started from
//! an empty database that the rows below were then written into, with automatic settling off
//! (`sidebarAutoSettleAfterDays: null`) and no project bootstrapped from the working folder, so
//! that the server wrote no event of its own.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::path::PathBuf;

use pretty_assertions::assert_eq;
use rusqlite::Connection;
use serde_json::{Value, json};

fn read(path: &str) -> String {
    let golden = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/golden");
    std::fs::read_to_string(golden.join(path)).expect(path)
}

/// The shell snapshot world, with the rows a method's folder adds in `seed.sql`.
fn database(seed: Option<&str>) -> Connection {
    let connection = Connection::open_in_memory().unwrap();
    for file in ["shell_snapshot/schema.sql", "shell_snapshot/world3.sql"] {
        connection.execute_batch(&read(file)).unwrap();
    }
    if let Some(folder) = seed {
        connection
            .execute_batch(&read(&format!("{folder}/seed.sql")))
            .unwrap();
    }
    connection
}

/// Every recorded case as `(name, payload, what Node answered)`.
fn cases(method: &str) -> Vec<(String, Value, Value)> {
    let listed: Vec<Value> = serde_json::from_str(&read(&format!("{method}/cases.json"))).unwrap();
    let recorded: Vec<Value> = read(&format!("{method}/node.ndjson"))
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(listed.len(), recorded.len(), "{method}");
    recorded
        .into_iter()
        .map(|line| {
            let name = line["name"].as_str().unwrap().to_owned();
            (name, line["payload"].clone(), line["exit"].clone())
        })
        .collect()
}

fn assert_answered(name: &str, answer: &Value, node: &Value) {
    assert_eq!(answer.to_string(), node["ok"].to_string(), "{name}");
}

#[test]
fn older_settled_threads_answer_like_node() {
    let connection = database(None);
    for (name, payload, node) in cases("orchestration.getOlderSettledThreads") {
        let query = crate::older_settled::parse_input(&payload).expect(&name);
        let answer = crate::shell_snapshot_rpcs::older_settled_page(&connection, &query);
        assert_answered(&name, &answer.expect(&name), &node);
    }
    // One thread more than a page may hold goes to Node.
    let too_many = json!({ "before": { "settledAt": "2026-01-02T00:00:00.000Z" }, "limit": 51 });
    assert!(crate::older_settled::parse_input(&too_many).is_none());
}

#[test]
fn thread_searches_answer_like_node() {
    let connection = database(Some("orchestration.searchThreads"));
    let now = crate::thread_search_rpcs::now_ms();
    for (name, payload, node) in cases("orchestration.searchThreads") {
        let request = crate::thread_search_rpcs::parse_search_threads(&payload).expect(&name);
        let answer =
            crate::thread_search_rpcs::search_threads_rpc_answer(&connection, &request, now)
                .and_then(Result::ok);
        assert_answered(&name, &answer.expect(&name), &node);
    }
    // A query Node would refuse goes to Node, which says so.
    assert!(crate::thread_search_rpcs::parse_search_threads(&json!({ "query": " " })).is_none());
}

#[test]
fn native_child_work_answers_like_node_or_goes_to_node() {
    let connection = database(Some("orchestration.getNativeChildWork"));
    let mut forwarded = Vec::new();
    for (name, payload, node) in cases("orchestration.getNativeChildWork") {
        let thread_id = payload["threadId"].as_str().unwrap();
        match crate::orchestration_get_native_child_work::answer(&connection, thread_id) {
            Some(answer) => assert_answered(&name, &answer, &node),
            None => forwarded.push(name),
        }
    }
    // Node reads a provider-native subagent's transcript and words the missing thread's error.
    assert_eq!(forwarded, ["provider native subagent", "missing thread"]);
}
