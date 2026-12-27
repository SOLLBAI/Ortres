use std::sync::Mutex;

use ortres_store::thread_records::records::ThreadRecords;
use pretty_assertions::assert_eq;

use super::*;

const ROOT: &str = "7d40e54d-5977-4239-940b-246cdd81a12b";
const ROLLED_BACK: &str = "1a7f8b0c-3c55-4c1e-9a43-5d0e2b6f9c11";
const TASK: &str = "35bea692fa95447fbdae6333fec5515f";

type Read = (String, Vec<ProjectionRecordField>, ProjectionRecordFilter);

/// A permission-prompt batch in session ROOT, plus an older batch with no launch text in
/// `older_run`. `root_thread_session` is where the root provider thread points now; a rollback
/// moves it.
fn records(older_run: &str, root_thread_session: &str) -> ThreadRecords {
    ThreadRecords {
        thread: json!({
            "id": "thread-child",
            "creationSource": "provider",
            "lineage": { "parentThreadId": "thread-parent", "relationshipToParent": "subagent" },
            "forkedFrom": { "type": "node", "nodeId": "subagent-new" },
        }),
        subagents: vec![
            json!({
                "id": "subagent-new",
                "childThreadId": "thread-child",
                "driver": "antigravity",
                "origin": "provider_native",
                "providerInstanceId": "antigravity",
                "runId": "run-root",
                "nativeTaskRef": { "nativeId": TASK },
                "title": "Readme Reader",
                "prompt": "Read README.md and report the marker",
            }),
            json!({
                "id": "subagent-old",
                "childThreadId": "thread-old",
                "driver": "antigravity",
                "origin": "provider_native",
                "providerInstanceId": "antigravity",
                "runId": older_run,
                "nativeTaskRef": { "nativeId": "0ld" },
                "title": "Antigravity subagent batch",
                "prompt": "Running",
            }),
        ],
        runs: vec![
            json!({ "id": "run-root", "providerThreadId": "provider-root", "activeAttemptId": "attempt-root" }),
            json!({ "id": "run-root-earlier", "providerThreadId": "provider-root", "activeAttemptId": "attempt-root-earlier" }),
            json!({ "id": "run-other", "providerThreadId": "provider-other", "activeAttemptId": null }),
        ],
        attempts: vec![
            json!({ "id": "attempt-root", "nativeThreadId": ROOT }),
            json!({ "id": "attempt-root-earlier", "nativeThreadId": ROOT }),
        ],
        provider_threads: vec![
            json!({
                "id": "provider-root",
                "providerInstanceId": "antigravity",
                "nativeThreadRef": { "nativeId": root_thread_session },
            }),
            json!({
                "id": "provider-other",
                "providerInstanceId": "antigravity",
                "nativeThreadRef": { "nativeId": "00000000-0000-4000-8000-000000000000" },
            }),
        ],
        ..ThreadRecords::default()
    }
}

struct Threads {
    records: ThreadRecords,
    reads: Mutex<Vec<Read>>,
}

impl ThreadRecordReads for Threads {
    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, OrchestratorError>> {
        let read = (thread_id.to_owned(), fields.to_vec(), filter);
        self.reads.lock().unwrap().push(read);
        Box::pin(async { Ok(self.records.clone()) })
    }
}

#[derive(Default)]
struct Reader {
    inputs: Mutex<Vec<AntigravityChildWorkInput>>,
    fails: bool,
}

impl AntigravityChildWork for Reader {
    fn resolve_antigravity_instance_directories(&self, instance_id: &str) -> String {
        format!("profile-of-{instance_id}")
    }

    fn read_antigravity_child_work(
        &self,
        input: AntigravityChildWorkInput,
    ) -> BoxFuture<'_, Result<Vec<Value>, WriteCause>> {
        self.inputs.lock().unwrap().push(input);
        Box::pin(async {
            if self.fails {
                return Err("unreadable".into());
            }
            Ok(vec![json!({ "conversationId": "child" })])
        })
    }
}

async fn ask(
    records: ThreadRecords,
    reader: &Arc<Reader>,
) -> (
    Result<Value, OrchestrationV2GetNativeChildWorkError>,
    Vec<Read>,
) {
    let threads = Arc::new(Threads {
        records,
        reads: Mutex::default(),
    });
    let query = NativeChildWorkQuery::new(threads.clone(), reader.clone());
    let answer = query.get_native_child_work("thread-child").await;
    let reads = threads.reads.lock().unwrap().clone();
    (answer, reads)
}

async fn input_of(records: ThreadRecords) -> AntigravityChildWorkInput {
    let reader = Arc::new(Reader::default());
    let (answer, _) = ask(records, &reader).await;
    assert_eq!(
        answer.unwrap(),
        json!({ "children": [{ "conversationId": "child" }] })
    );
    reader.inputs.lock().unwrap().remove(0)
}

fn expected_input(root_session_id: &str, siblings: bool) -> AntigravityChildWorkInput {
    AntigravityChildWorkInput {
        profile_directory: "profile-of-antigravity".to_owned(),
        root_session_id: root_session_id.to_owned(),
        native_task_id: TASK.to_owned(),
        launch: AntigravityBatchLaunch {
            title: Some("Readme Reader".to_owned()),
            prompt: "Read README.md and report the marker".to_owned(),
        },
        siblings: siblings
            .then(|| AntigravitySiblingBatch {
                native_task_id: "0ld".to_owned(),
                launch: AntigravityBatchLaunch {
                    title: Some("Antigravity subagent batch".to_owned()),
                    prompt: "Running".to_owned(),
                },
            })
            .into_iter()
            .collect(),
    }
}

#[tokio::test]
async fn weighs_only_batches_from_the_same_agent_session() {
    assert_eq!(
        input_of(records("run-other", ROOT)).await,
        expected_input(ROOT, false)
    );
    // An earlier run in the same session may own the only record.
    assert_eq!(
        input_of(records("run-root-earlier", ROOT)).await,
        expected_input(ROOT, true)
    );
    // After a rollback, kept batches still read the session they ran in.
    assert_eq!(
        input_of(records("run-other", ROLLED_BACK)).await,
        expected_input(ROOT, false)
    );
    assert_eq!(
        input_of(records("run-root-earlier", ROLLED_BACK)).await,
        expected_input(ROOT, true)
    );
}

#[tokio::test]
async fn falls_back_to_the_provider_threads_session() {
    let mut records = records("run-other", ROLLED_BACK);
    records.attempts[0]["nativeThreadId"] = Value::Null;
    assert_eq!(input_of(records).await, expected_input(ROLLED_BACK, false));
}

#[tokio::test]
async fn reads_exactly_what_it_needs() {
    let reader = Arc::new(Reader::default());
    let (_, reads) = ask(records("run-root-earlier", ROOT), &reader).await;
    let ids = |ids: &[&str]| Some(ids.iter().map(|id| (*id).to_owned()).collect());
    let none = ProjectionRecordFilter::default;
    assert_eq!(
        reads,
        [
            ("thread-child".to_owned(), vec![], none()),
            (
                "thread-parent".to_owned(),
                vec![ProjectionRecordField::Subagents],
                none()
            ),
            (
                "thread-parent".to_owned(),
                vec![
                    ProjectionRecordField::Runs,
                    ProjectionRecordField::ProviderThreads
                ],
                ProjectionRecordFilter {
                    run_ids: ids(&["run-root", "run-root-earlier"]),
                    ..none()
                }
            ),
            (
                "thread-parent".to_owned(),
                vec![ProjectionRecordField::Attempts],
                ProjectionRecordFilter {
                    attempt_ids: ids(&["attempt-root", "attempt-root-earlier"]),
                    ..none()
                }
            ),
        ]
    );
}

#[tokio::test]
async fn answers_no_children_without_reading_a_transcript() {
    type Change = fn(&mut ThreadRecords);
    let cases: [(&str, Change); 14] = [
        ("not a subagent", |r| {
            r.thread["lineage"]["relationshipToParent"] = json!("fork");
        }),
        ("made by a user", |r| {
            r.thread["creationSource"] = json!("web")
        }),
        ("no parent", |r| {
            r.thread["lineage"]["parentThreadId"] = Value::Null;
        }),
        ("no fork", |r| r.thread["forkedFrom"] = Value::Null),
        ("not forked from a node", |r| {
            r.thread["forkedFrom"]["type"] = json!("run");
        }),
        ("unknown subagent", |r| {
            r.thread["forkedFrom"]["nodeId"] = json!("gone");
        }),
        ("another child", |r| {
            r.subagents[0]["childThreadId"] = json!("thread-other");
        }),
        ("another driver", |r| {
            r.subagents[0]["driver"] = json!("codex")
        }),
        ("made by the app", |r| {
            r.subagents[0]["origin"] = json!("app_owned");
        }),
        ("no run", |r| r.subagents[0]["runId"] = Value::Null),
        ("no native task", |r| {
            r.subagents[0]["nativeTaskRef"] = Value::Null;
        }),
        ("empty native task", |r| {
            r.subagents[0]["nativeTaskRef"]["nativeId"] = json!("");
        }),
        ("empty session", |r| {
            r.attempts[0]["nativeThreadId"] = json!("")
        }),
        ("another instance", |r| {
            r.provider_threads[0]["providerInstanceId"] = json!("other");
        }),
    ];
    for (name, change) in cases {
        let mut records = records("run-other", ROOT);
        change(&mut records);
        let reader = Arc::new(Reader::default());
        let (answer, _) = ask(records, &reader).await;
        assert_eq!(answer.unwrap(), json!({ "children": [] }), "{name}");
        assert!(reader.inputs.lock().unwrap().is_empty(), "{name}");
    }
}

#[tokio::test]
async fn wraps_a_read_error() {
    let reader = Arc::new(Reader {
        fails: true,
        ..Reader::default()
    });
    let (answer, _) = ask(records("run-other", ROOT), &reader).await;
    let error = answer.unwrap_err();
    assert_eq!(error.to_string(), "Failed to read the subagent's work.");
    assert_eq!(
        error.to_value(),
        json!({
            "_tag": "OrchestrationV2GetNativeChildWorkError",
            "threadId": "thread-child",
            "cause": { "name": "Error", "message": "unreadable" },
        })
    );
}
