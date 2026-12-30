//! Against what Node answered (rust/fixtures/golden/work_without_node/node.json).

use pretty_assertions::assert_eq;
use serde_json::json;

use super::*;

const NODE: &str = include_str!("../../../../fixtures/golden/work_without_node/node.json");
/// Node saves it, and with it loses the workflow of a team at work.
const REFUSED_HERE: &str = "unreadable.next";

async fn refusal(stored: &str, next: &str) -> Result<Option<String>, &'static str> {
    workflow_write_refusal(stored, next, |_| std::future::ready(None)).await
}

#[tokio::test]
async fn refuses_the_saves_that_node_refuses() {
    let recorded: Value = serde_json::from_str(NODE).unwrap();
    for case in recorded["refusals"].as_array().unwrap() {
        if case["name"] == REFUSED_HERE {
            continue;
        }
        let shell_of = |thread_id: String| {
            let shell = case["shells"].get(&thread_id).cloned();
            std::future::ready(shell)
        };
        let payload = &case["payload"];
        let refusal = workflow_write_refusal(
            payload["stored"].as_str().unwrap(),
            payload["next"].as_str().unwrap(),
            shell_of,
        );
        assert_eq!(
            refusal.await.unwrap().as_deref(),
            case["answer"].as_str(),
            "{}",
            case["name"]
        );
    }
}

#[tokio::test]
async fn no_unreadable_document_replaces_a_team_at_work() {
    let team = |status: &str| {
        let member = json!({ "id": "w", "name": "Hand", "groupId": "g", "status": status });
        json!({ "agents": [member], "edges": [], "groups": [{ "id": "g" }], "tasks": [] })
            .to_string()
    };
    let deep = format!("{}{}", "[".repeat(200), "]".repeat(200));
    let lists = team("idle").replace("\"tasks\":[]", "\"tasks\":[1e400]");
    for next in ["{", "{}", r#"{"agents":[]}"#, &deep, &lists] {
        let refused = refusal(&team("running"), next).await.unwrap().unwrap();
        assert!(refused.contains("Hand is working"), "{next}: {refused}");
        assert_eq!(refusal(&team("idle"), next).await, Ok(None), "{next}");
    }
    // Who works is not known, so the save fails.
    for stored in [lists.clone(), team("idle").replace("[]", "[null]")] {
        assert_eq!(refusal(&stored, &team("idle")).await, Err(UNCHECKED));
    }
    // Nothing that Node could read either: it can be repaired.
    assert_eq!(refusal("{", &team("idle")).await, Ok(None));
}

#[tokio::test]
async fn a_member_without_a_name_keeps_the_lock() {
    let team = |x: i64| {
        let member = json!({ "id": "w", "groupId": "g", "status": "running", "x": x });
        json!({ "agents": [member], "edges": [], "groups": [{ "id": "g" }], "tasks": [] })
            .to_string()
    };
    let refused = refusal(&team(0), &team(1)).await.unwrap().unwrap();
    assert!(refused.starts_with("The team is running."), "{refused}");
}
