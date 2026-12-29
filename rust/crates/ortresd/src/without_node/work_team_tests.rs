//! Against what Node answered (rust/fixtures/golden/work_without_node/node.json).

use pretty_assertions::assert_eq;

use super::*;

const NODE: &str = include_str!("../../../../fixtures/golden/work_without_node/node.json");

#[tokio::test]
async fn refuses_the_saves_that_node_refuses() {
    let recorded: Value = serde_json::from_str(NODE).unwrap();
    for case in recorded["refusals"].as_array().unwrap() {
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
            refusal.await.as_deref(),
            case["answer"].as_str(),
            "{}",
            case["name"]
        );
    }
}
