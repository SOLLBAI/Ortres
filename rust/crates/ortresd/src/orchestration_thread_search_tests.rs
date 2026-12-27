#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use ortres_orchestration::sql_client::SqlClient;
use ortres_orchestration::thread_find::ThreadFind;
use pretty_assertions::assert_eq;
use rusqlite::Connection;

use super::*;

struct Fake {
    frames: Mutex<Vec<SearchFrame>>,
    /// Left open after the frames, as a scan still counting.
    open: bool,
    dropped: Arc<AtomicBool>,
}

struct Dropped(Arc<AtomicBool>);

impl Drop for Dropped {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

impl Fake {
    fn new(frames: Vec<SearchFrame>, open: bool) -> Self {
        Self {
            frames: Mutex::new(frames),
            open,
            dropped: Arc::default(),
        }
    }
}

impl ThreadSearches for Fake {
    fn search_thread(&self, _: OrchestrationV2SearchThreadInput) -> BoxFuture<'_, SearchFrame> {
        let frame = self.frames.lock().unwrap().remove(0);
        future::ready(frame).boxed()
    }

    fn search_thread_stream(
        &self,
        _: OrchestrationV2SearchThreadInput,
    ) -> BoxStream<'_, SearchFrame> {
        let frames: Vec<SearchFrame> = self.frames.lock().unwrap().drain(..).collect();
        let dropped = Dropped(Arc::clone(&self.dropped));
        let rest = if self.open {
            stream::pending().boxed()
        } else {
            stream::empty().boxed()
        };
        stream::iter(frames)
            .chain(rest)
            .map(move |frame| {
                let _held = &dropped;
                frame
            })
            .boxed()
    }
}

fn found(complete: Option<bool>, total: usize) -> SearchFrame {
    Ok(OrchestrationV2SearchThreadResult {
        complete,
        snapshot_sequence: 7,
        total_matches: total,
        active_index: 0,
        matched: None,
        navigation: None,
    })
}

fn input() -> OrchestrationV2SearchThreadInput {
    read_search_thread(&json!({ "threadId": "thread-1", "query": "needle" })).unwrap()
}

#[test]
fn reads_and_trims_every_field() {
    let payload = json!({
        "threadId": " thread-1 ",
        "query": "\u{feff}needle ",
        "theme": "dark",
        "skills": [{ "name": " kept ", "displayName": "Shown" }, { "name": "" }],
        "index": 2.0,
        "offset": -1,
        "start": { "entryId": " entry ", "occurrence": 0 },
        "extra": true,
    });
    assert_eq!(
        read_search_thread(&payload).unwrap(),
        OrchestrationV2SearchThreadInput {
            thread_id: "thread-1".to_owned(),
            query: "needle".to_owned(),
            theme: Some(SearchTheme::Dark),
            skills: Some(vec![
                SearchSkill {
                    name: " kept ".to_owned(),
                    display_name: Some("Shown".to_owned()),
                },
                SearchSkill {
                    name: String::new(),
                    display_name: None,
                },
            ]),
            index: Some(2),
            offset: Some(-1),
            start: Some(SearchStart {
                entry_id: "entry".to_owned(),
                occurrence: 0,
            }),
        }
    );
}

#[test]
fn refuses_what_the_contract_refuses() {
    let base = json!({ "threadId": "thread-1", "query": "needle" });
    let with = |key: &str, value: Value| {
        let mut payload = base.clone();
        payload[key] = value;
        payload
    };
    let long = "a".repeat(201);
    // 101 characters, 202 UTF-16 units.
    let emoji = "\u{1f600}".repeat(101);
    for payload in [
        with("threadId", json!(" ")),
        with("query", json!(" ")),
        with("query", json!(long)),
        with("query", json!(emoji)),
        with("theme", json!("sepia")),
        with("theme", Value::Null),
        with("skills", json!([{ "name": long }])),
        with("skills", json!([{ "name": "a", "displayName": null }])),
        with("skills", Value::Array(vec![json!({ "name": "a" }); 1_001])),
        with("index", json!(-1)),
        with("index", json!(0.5)),
        with("offset", json!(9_007_199_254_740_992_u64)),
        with("start", json!({ "entryId": "entry" })),
        with("start", json!({ "entryId": "", "occurrence": 0 })),
    ] {
        assert_eq!(read_search_thread(&payload), None, "{payload}");
    }
    assert!(read_search_thread(&with("query", json!("a".repeat(200)))).is_some());
}

#[tokio::test]
async fn answers_a_result_in_the_contract_order() {
    let threads = Fake::new(vec![found(None, 0)], false);
    let answer = search_thread(&threads, input()).await.unwrap();
    assert_eq!(
        answer.to_string(),
        r#"{"snapshotSequence":7,"totalMatches":0,"activeIndex":0,"match":null}"#
    );
}

#[tokio::test]
async fn a_missing_thread_names_the_read_behind_it() {
    let missing = ControlReadError::thread_not_found("thread-1");
    let threads = Fake::new(
        vec![Err(OrchestratorError::Projection {
            thread_id: "thread-1".to_owned(),
            cause: Some(Box::new(missing)),
        })],
        false,
    );
    let Err(Failure::Fail(error)) = search_thread(&threads, input()).await else {
        panic!("answered");
    };
    assert_eq!(
        error.to_string(),
        r#"{"_tag":"OrchestrationV2SearchThreadError","cause":{"name":"OrchestratorProjectionError","message":"Failed to load orchestration projection for thread thread-1.","cause":{"name":"ProjectionStoreThreadNotFoundError","message":"No orchestration projection exists for thread thread-1."}}}"#
    );
}

#[tokio::test]
async fn streams_each_frame_and_ends() {
    let threads = Arc::new(Fake::new(
        vec![found(Some(false), 1), found(None, 3)],
        false,
    ));
    let chunks: Vec<_> = search_thread_stream(Arc::clone(&threads), input())
        .collect()
        .await;
    let totals: Vec<Value> = chunks
        .into_iter()
        .map(|chunk| chunk.ok().expect("a frame")[0]["totalMatches"].clone())
        .collect();
    assert_eq!(totals, [json!(1), json!(3)]);
    assert!(threads.dropped.load(Ordering::SeqCst));
}

#[tokio::test]
async fn a_client_that_leaves_ends_the_search() {
    let threads = Arc::new(Fake::new(vec![found(Some(false), 1)], true));
    let mut frames = search_thread_stream(Arc::clone(&threads), input());
    assert!(frames.next().await.is_some());
    assert!(!threads.dropped.load(Ordering::SeqCst));
    drop(frames);
    assert!(threads.dropped.load(Ordering::SeqCst));
}

#[test]
fn the_index_lists_the_stored_timeline() {
    let connection = Connection::open_in_memory().unwrap();
    connection
        .execute_batch(include_str!(
            "../../../fixtures/golden/thread_projection/schema.sql"
        ))
        .unwrap();
    connection
        .execute_batch(include_str!(
            "../../../fixtures/golden/thread_projection/timeline.sql"
        ))
        .unwrap();
    let read = read_index();
    let rows = read(&connection, "tf2").unwrap();
    assert!(rows.iter().any(|row| row.source_thread_id != "tf2"));
    assert!(matches!(
        read(&connection, "nosuch-thread"),
        Err(ControlReadError::ThreadNotFound(_))
    ));
}

/// The real search over a recorded world, without the service that hydrates transcripts.
struct Stored(ThreadFind);

impl ThreadSearches for Stored {
    fn search_thread(&self, input: OrchestrationV2SearchThreadInput) -> BoxFuture<'_, SearchFrame> {
        let thread_id = input.thread_id.clone();
        let found = self.0.search_thread(input);
        found
            .map(move |frame| frame.map_err(|cause| projection(&thread_id, cause)))
            .boxed()
    }

    fn search_thread_stream(
        &self,
        input: OrchestrationV2SearchThreadInput,
    ) -> BoxStream<'_, SearchFrame> {
        let thread_id = input.thread_id.clone();
        let frames = self.0.search_thread_stream(input);
        frames
            .map(move |frame| frame.map_err(|cause| projection(&thread_id, cause)))
            .boxed()
    }
}

fn projection(thread_id: &str, cause: ControlReadError) -> OrchestratorError {
    OrchestratorError::Projection {
        thread_id: thread_id.to_owned(),
        cause: Some(Box::new(cause)),
    }
}

fn golden(path: &str) -> String {
    let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/golden");
    std::fs::read_to_string(folder.join(path)).expect(path)
}

fn recorded_world(method: &str) -> Stored {
    let connection = Connection::open_in_memory().unwrap();
    for file in [
        "shell_snapshot/schema.sql".to_owned(),
        "thread_projection/timeline.sql".to_owned(),
        format!("{method}/seed.sql"),
    ] {
        connection.execute_batch(&golden(&file)).unwrap();
    }
    Stored(ThreadFind::new(SqlClient::new(connection), read_index()))
}

/// What Node answered each case (`apps/server/scripts/rust-rpc-golden.ts`).
fn recorded_cases(method: &str) -> Vec<(Value, Value)> {
    let listed: Vec<Value> =
        serde_json::from_str(&golden(&format!("{method}/cases.json"))).unwrap();
    let cases: Vec<(Value, Value)> = golden(&format!("{method}/node.ndjson"))
        .lines()
        .map(|line| {
            let line: Value = serde_json::from_str(line).unwrap();
            (line["payload"].clone(), line["exit"]["ok"].clone())
        })
        .collect();
    assert_eq!(listed.len(), cases.len());
    cases
}

/// `snapshotSequence` counts the events of the recording server, which settled the old threads
/// as it started.
fn without_sequence(mut frame: Value) -> String {
    assert!(frame["snapshotSequence"].is_u64(), "{frame}");
    frame["snapshotSequence"] = json!(0);
    frame.to_string()
}

#[tokio::test]
async fn searches_a_thread_like_node() {
    let method = "orchestration.searchThread";
    let world = recorded_world(method);
    for (payload, node) in recorded_cases(method) {
        let input = read_search_thread(&payload).unwrap();
        let answer = search_thread(&world, input).await.unwrap();
        assert_eq!(
            without_sequence(answer),
            without_sequence(node),
            "{payload}"
        );
    }
}

#[tokio::test]
async fn streams_a_search_like_node() {
    let method = "orchestration.searchThreadStream";
    let world = Arc::new(recorded_world(method));
    for (payload, node) in recorded_cases(method) {
        let input = read_search_thread(&payload).unwrap();
        let chunks: Vec<_> = search_thread_stream(Arc::clone(&world), input)
            .collect()
            .await;
        let answered: Vec<String> = chunks
            .into_iter()
            .map(|chunk| without_sequence(chunk.ok().expect("a frame").remove(0)))
            .collect();
        let expected: Vec<String> = node["chunks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|frame| without_sequence(frame.clone()))
            .collect();
        assert_eq!(answered, expected, "{payload}");
    }
}
