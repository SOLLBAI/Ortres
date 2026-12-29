//! Replays rust/fixtures/golden/agentSessions.import, recorded from Node with one session of the
//! project on its disk, through the handler and the importer. Only the scanner is faked.

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::super::inputs::AgentSessionRecentThread;
use super::fakes::FakeScanner;
use super::fixture::*;
use crate::project::agent_session_import_rpc::{import_agent_sessions, read_input};
use crate::project::project_service::test_fixture::Fixture;

const CASES: &str =
    include_str!("../../../../../../fixtures/golden/agentSessions.import/cases.json");
const RECORDED: &str =
    include_str!("../../../../../../fixtures/golden/agentSessions.import/node.ndjson");

#[tokio::test]
async fn imports_and_answers_as_node_was_recorded_to() {
    let fixture = Fixture::new();
    fixture
        .settings
        .update(json!({ "enableAgentHistoryImport": true }));
    let session = candidate(CODEX, "golden", "codex");
    let cases: Vec<Value> = serde_json::from_str(CASES).unwrap();
    let recorded: Vec<Value> = (RECORDED.lines())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!((cases.len(), recorded.len()), (5, 5));
    for (case, node) in cases.iter().zip(recorded) {
        let name = case["name"].as_str().unwrap();
        assert_eq!(case["payload"], node["payload"], "{name}");
        let root = match case["payload"]["projectId"].as_str().unwrap().trim() {
            "gone" => None,
            "p-none" => Some("<root>/repos/empty".to_owned()),
            _ => Some("<root>/repos/import".to_owned()),
        };
        let found = session.clone();
        let has_session = root.as_deref() == Some("<root>/repos/import");
        let scanner = FakeScanner::new(move |completed| {
            if !has_session {
                Vec::new()
            } else if completed.contains(&found.source) {
                vec![AgentSessionRecentThread::AlreadyImported {
                    source: found.source.clone(),
                }]
            } else {
                vec![found.importable()]
            }
        });
        let import = Import::new(
            &fixture,
            Parts {
                scanner,
                project_root: root,
                ..Parts::new(Vec::new())
            },
        );
        let input = read_input(&case["payload"]).unwrap();
        let answer = match import_agent_sessions(&import.importer, &input).await {
            Ok(answer) => json!({ "ok": answer }),
            Err(ortres_protocol::Failure::Fail(error)) => json!({
                "err": { "_id": "Cause", "reasons": [{ "_tag": "Fail", "error": error }] },
            }),
            Err(failure) => panic!("{name}: {failure:?}"),
        };
        assert_eq!(answer, node["exit"], "{name}");
    }
}
