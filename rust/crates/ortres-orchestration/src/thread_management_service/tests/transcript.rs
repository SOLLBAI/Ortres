use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::sync::mpsc::unbounded_channel;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use ortres_store::active_threads::{ActiveThread, Lineage};

use super::fixture::{FakeOrchestrator, over, turns};
use crate::orchestrator::OrchestratorError;
use crate::thread_management_service::ThreadTranscriptError;

type Exported = Result<Value, ThreadTranscriptError>;

#[tokio::test]
async fn admits_two_transcript_exports_at_a_time_and_frees_a_slot_on_failure_or_interruption() {
    let (starts, mut started) = unbounded_channel();
    let mut open = HashMap::new();
    let mut gates = HashMap::new();
    for id in ["a", "b", "c", "d", "e", "f"] {
        let (gate, opened) = oneshot::channel::<Result<(), OrchestratorError>>();
        gates.insert(id, gate);
        open.insert(id.to_owned(), opened);
    }
    let open = Mutex::new(open);
    let threads = over(FakeOrchestrator {
        snapshot: Box::new(move |thread_id| {
            let opened = open.lock().unwrap().remove(thread_id).unwrap();
            starts.send(thread_id.to_owned()).unwrap();
            let projection = json!({
                "thread": { "id": thread_id, "title": thread_id },
                "updatedAt": "1970-01-01T00:00:00.000Z",
                "visibleTurnItems": [{ "id": "item" }],
            });
            Box::pin(async move {
                opened.await.unwrap()?;
                Ok(json!({ "schemaVersion": 1, "snapshotSequence": 1, "projection": projection }))
            })
        }),
        ..FakeOrchestrator::default()
    })
    .threads;
    let export = |id: &'static str| -> JoinHandle<Exported> {
        let threads = Arc::clone(&threads);
        tokio::spawn(async move {
            threads
                .get_thread_transcript(id, "environment:export")
                .await
        })
    };
    let (a, b, c) = (export("a"), export("b"), export("c"));
    let (d, e, f) = (export("d"), export("e"), export("f"));
    turns().await;
    assert_eq!(started.try_recv().unwrap(), "a");
    assert_eq!(started.try_recv().unwrap(), "b");
    assert!(started.is_empty());
    let mut open_gate = |id: &str, answer| gates.remove(id).unwrap().send(answer).unwrap();

    c.abort();
    open_gate(
        "a",
        Err(OrchestratorError::Projection {
            thread_id: "a".to_owned(),
            cause: None,
        }),
    );
    assert_eq!(started.recv().await.unwrap(), "d");
    b.abort();
    assert_eq!(started.recv().await.unwrap(), "e");
    open_gate("d", Ok(()));
    assert_eq!(started.recv().await.unwrap(), "f");
    open_gate("e", Ok(()));
    open_gate("f", Ok(()));

    assert!(a.await.unwrap().is_err());
    for (id, exported) in [("d", d), ("e", e), ("f", f)] {
        assert_eq!(
            exported.await.unwrap().unwrap(),
            json!({
                "threadId": id,
                "title": id,
                "updatedAt": "1970-01-01T00:00:00.000Z",
                "items": [{ "id": "item" }],
            })
        );
    }
    assert!(started.is_empty());
}

#[tokio::test]
async fn lists_threads_newest_first_and_never_a_side_chat() {
    let thread =
        |id: &str, updated_at: &str, relationship: Option<&str>, side_chat: bool| ActiveThread {
            id: id.to_owned(),
            project_id: "project".to_owned(),
            title: id.to_owned(),
            lineage: Lineage {
                parent_thread_id: None,
                relationship_to_parent: relationship.map(str::to_owned),
                root_thread_id: id.to_owned(),
                side_chat: side_chat.then_some(true),
                workflow_step: false,
            },
            delegated_from: None,
            settled_override: None,
            settled_at: None,
            snoozed_until: None,
            updated_at: updated_at.to_owned(),
        };
    let threads = over(FakeOrchestrator {
        active_threads: vec![
            thread("old", "2026-01-01T00:00:00.000Z", None, false),
            thread("same-a", "2026-01-02T00:00:00.000Z", None, false),
            thread("same-b", "2026-01-02T00:00:00.000Z", Some("fork"), false),
            thread("task", "2026-01-03T00:00:00.000Z", Some("subagent"), false),
            thread("side", "2026-01-04T00:00:00.000Z", Some("fork"), true),
        ],
        ..FakeOrchestrator::default()
    })
    .threads;
    let listed = async |include_subagents| -> Vec<String> {
        let listed = threads.list_project_threads(None, include_subagents).await;
        let ids = listed.unwrap().into_iter().map(|thread| thread.id);
        ids.collect()
    };
    assert_eq!(listed(false).await, ["same-b", "same-a", "old"]);
    assert_eq!(listed(true).await, ["task", "same-b", "same-a", "old"]);
}
