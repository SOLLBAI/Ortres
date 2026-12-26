use std::sync::atomic::{AtomicBool, Ordering};

use pretty_assertions::assert_eq;
use tokio::sync::mpsc;

use super::*;
use crate::provider_commit_batch::{self, CommitBatchError};
use crate::sql_client::SqlClient;

const HELD_CHILD_TEXT: &str = "partial response";
/// Past the second after which held text is delivered.
const IDLE: Duration = Duration::from_millis(1500);

/// A provider whose events arrive as the test sends them.
fn feed() -> (mpsc::UnboundedSender<Value>, ProviderAdapterV2EventStream) {
    let (events, received) = mpsc::unbounded_channel();
    let received = stream::unfold(received, async |mut received| {
        let event = received.recv().await?;
        Some((Ok(provider_event(event)), received))
    });
    (events, received.boxed())
}

fn message(id: &str, thread_id: &str, run_id: Option<&str>, text: &str, streaming: bool) -> Value {
    json!({
        "type": "message.updated",
        "driver": DRIVER,
        "message": {
            "createdBy": "agent",
            "creationSource": "provider",
            "id": id,
            "threadId": thread_id,
            "runId": run_id,
            "nodeId": null,
            "role": "assistant",
            "text": text,
            "attachments": [],
            "streaming": streaming,
            "createdAt": AT,
            "updatedAt": AT,
        },
    })
}

impl Ids {
    fn root_message(&self, id: &str, text: &str, streaming: bool) -> Value {
        message(id, &self.thread, Some(&self.run), text, streaming)
    }

    /// `childAssistantSnapshot`.
    fn child_snapshot(&self) -> Value {
        turn_item_updated(&self.linked_child_item("assistant_message"))
    }

    /// `linkedSubagentEvent`.
    fn linked_subagent(&self, status: &str) -> Value {
        subagent_updated(&with(
            self.run_owned_subagent(),
            [("status", json!(status))],
        ))
    }
}

/// The message or turn item that streams text.
fn streamed(event: &Value) -> Option<&Value> {
    [&event["message"], &event["turnItem"]]
        .into_iter()
        .find(|entity| entity["text"].is_string())
}

#[tokio::test(start_paused = true)]
async fn delivers_held_text_while_an_open_prompt_provider_idles() {
    // Timers run on the monotonic clock, so one can fire while the wall clock still reads a
    // millisecond before its deadline.
    let on_time: fn(i64) -> i64 = |elapsed| elapsed;
    let early: fn(i64) -> i64 = |elapsed| elapsed - elapsed / 1000;
    for (name, wall_clock) in [("on time", on_time), ("early", early)] {
        let ids = scenario_ids("idle-paragraph");
        let in_commit = Arc::new(AtomicBool::new(false));
        let committing = Arc::clone(&in_commit);
        let coordinator = provider_commit_batch::make(
            Arc::new(move |work| {
                let committing = Arc::clone(&committing);
                Box::pin(async move {
                    committing.store(true, Ordering::SeqCst);
                    let committed = work().await;
                    committing.store(false, Ordering::SeqCst);
                    committed
                })
            }),
            true,
            None,
            None,
        );
        let delivered = Arc::new(Mutex::new(Vec::new()));
        let (paragraph, next_paragraph) = (Latch::new(), Latch::new());
        let (blocked, release) = (Latch::new(), Latch::new());
        let ingest = {
            let delivered = Arc::clone(&delivered);
            let (paragraph, next_paragraph) = (paragraph.clone(), next_paragraph.clone());
            let (blocked, release) = (blocked.clone(), release.clone());
            hook(move |input: ProviderEventIngestInput| {
                let released = release.wait_forever();
                let mut waits = false;
                if let Some(entity) = streamed(&input.event) {
                    let text = field(entity, "text");
                    waits = text == "Other";
                    if waits {
                        blocked.open();
                    } else {
                        let event_type = field(&input.event, "type");
                        let kind = if entity["streaming"] == json!(true) {
                            "streaming"
                        } else {
                            "final"
                        };
                        let commit = if in_commit.load(Ordering::SeqCst) {
                            " in commit"
                        } else {
                            ""
                        };
                        let entry = format!("{event_type}:{kind}:{text}{commit}");
                        delivered.lock().unwrap().push(entry);
                        if event_type == "turn_item.updated" {
                            paragraph.open();
                            if text == "First.\n\nWaiting on the build.\n\n" {
                                next_paragraph.open();
                            }
                        }
                    }
                }
                async move {
                    if waits {
                        released.await;
                    }
                    Ok(0)
                }
            })
        };
        let mocks = Mocks {
            ingest,
            coordinator: Some(coordinator),
            wall_clock,
            ..Mocks::default()
        };
        let assistant_text = |text: &str, streaming: bool| {
            let item = with(
                ids.linked_child_item("assistant_message"),
                [
                    ("id", json!(ids.item)),
                    ("threadId", json!(ids.thread)),
                    ("runId", json!(ids.run)),
                    ("nodeId", json!(ids.root_node)),
                    ("providerTurnId", json!(ids.root_turn)),
                    ("text", json!(text)),
                    ("streaming", json!(streaming)),
                ],
            );
            [
                ids.root_message("message:idle-paragraph", text, streaming),
                turn_item_updated(&item),
            ]
        };
        let (provider, received) = feed();
        let send = |events: &[Value]| {
            for event in events {
                provider.send(event.clone()).unwrap();
            }
        };
        let last_shown = || delivered.lock().unwrap().last().cloned().unwrap();
        let world = World::new("idle-paragraph", mocks, received);
        let service = world.service();
        service.start_root_run(world.input()).await.unwrap();

        send(&assistant_text("First.\n\nWaiting on the build", true));
        paragraph.wait().await;
        // The provider keeps its prompt open while a backgrounded command runs.
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(
            last_shown(),
            "turn_item.updated:streaming:First.\n\nWaiting on the build",
            "{name}"
        );
        // The next paragraph's tail still flushes on a later pause.
        send(&assistant_text(
            "First.\n\nWaiting on the build.\n\nRunning",
            true,
        ));
        next_paragraph.wait().await;
        tokio::time::sleep(IDLE).await;
        assert_eq!(
            last_shown(),
            "turn_item.updated:streaming:First.\n\nWaiting on the build.\n\nRunning",
            "{name}"
        );
        send(&assistant_text(
            "First.\n\nWaiting on the build.\n\nRunning tests",
            true,
        ));
        send(&[ids.root_message("message:idle-paragraph:blocker", "Other", false)]);
        send(&assistant_text(
            "First.\n\nWaiting on the build.\n\nRunning tests passed.",
            false,
        ));
        blocked.wait().await;
        // The appended text comes due while its final snapshots wait behind the blocked write.
        tokio::time::sleep(IDLE).await;
        release.open();
        send(&[ids.terminal("completed")]);
        world.closed.wait().await;

        // Snapshots share the batch commit; the idle write commits alone, before it counts as
        // shown. The final snapshots win over the stale append that came due behind them.
        let both = |entry: &str| {
            [
                format!("message.updated:{entry}"),
                format!("turn_item.updated:{entry}"),
            ]
        };
        let expected = [
            both("streaming:First.\n\n in commit"),
            both("streaming:First.\n\nWaiting on the build"),
            both("streaming:First.\n\nWaiting on the build.\n\n in commit"),
            both("streaming:First.\n\nWaiting on the build.\n\nRunning"),
            both("final:First.\n\nWaiting on the build.\n\nRunning tests passed. in commit"),
        ]
        .concat();
        assert_eq!(*delivered.lock().unwrap(), expected, "{name}");
    }
}

/// A latch that opens once an event the check accepts is ingested.
type Watch = (Latch, fn(&Value) -> bool);

fn watching<const N: usize>(checks: [Watch; N]) -> Mocks {
    Mocks {
        ingest: hook(move |input: ProviderEventIngestInput| {
            for (latch, accepts) in &checks {
                if accepts(&input.event) {
                    latch.open();
                }
            }
            async { Ok(0) }
        }),
        ..Mocks::default()
    }
}

fn is_subagent(event: &Value) -> bool {
    event["type"] == "subagent.updated"
}

fn is_held_child_snapshot(event: &Value) -> bool {
    event["turnItem"]["text"] == HELD_CHILD_TEXT
}

/// Feeds a held child snapshot, then waits until ingestion has read past it.
async fn hold_child_snapshot(
    ids: &Ids,
    provider: &mpsc::UnboundedSender<Value>,
    subagent_ingested: &Latch,
) {
    provider.send(ids.child_thread_created()).unwrap();
    provider.send(ids.child_snapshot()).unwrap();
    provider.send(ids.linked_subagent("running")).unwrap();
    subagent_ingested.wait().await;
}

#[tokio::test(start_paused = true)]
async fn settles_a_child_message_only_an_idle_flush_wrote_when_the_root_is_interrupted() {
    let ids = scenario_ids("idle-child-interrupt");
    let (subagent, flushed) = (Latch::new(), Latch::new());
    let mocks = watching([
        (subagent.clone(), is_subagent),
        (flushed.clone(), is_held_child_snapshot),
    ]);
    let (provider, received) = feed();
    let world = World::new("idle-child-interrupt", mocks, received);
    let service = world.service();
    service.start_root_run(world.input()).await.unwrap();

    hold_child_snapshot(&ids, &provider, &subagent).await;
    assert!(!flushed.is_open());
    // Its position is taken while its text is still held.
    assert_eq!(world.recorded().allocated, [ids.child_item.as_str()]);
    flushed.wait().await;
    provider.send(ids.terminal("interrupted")).unwrap();
    world.closed.wait().await;

    let items = world.payloads("turn-item.updated");
    let settled: Vec<_> = (items.iter())
        .filter(|item| item["id"] == ids.child_item)
        .collect();
    assert_eq!(settled.len(), 1);
    assert_eq!(settled[0]["status"], "interrupted");
    assert_eq!(settled[0]["text"], HELD_CHILD_TEXT);
    assert_eq!(settled[0]["streaming"], json!(false));
}

/// A database with the tables an item's position is read from and written to.
fn positions_database() -> SqlClient {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    let tables = "CREATE TABLE orchestration_v2_turn_item_positions (
          thread_id TEXT NOT NULL,
          turn_item_id TEXT NOT NULL,
          ordinal INTEGER NOT NULL,
          PRIMARY KEY (thread_id, turn_item_id)
        );
        CREATE TABLE orchestration_v2_projection_runs (thread_id TEXT, run_id TEXT, ordinal INTEGER);";
    connection.execute_batch(tables).unwrap();
    SqlClient::new(connection)
}

/// Commits each batch in a transaction of `client`, as the event sink does.
fn committing_with(client: SqlClient) -> ProviderCommitBatch {
    type Cause = Box<dyn std::error::Error + Send + Sync>;
    provider_commit_batch::make(
        Arc::new(move |work| {
            let client = client.clone();
            Box::pin(async move {
                let work = async { work().await.map_err(Cause::from) };
                let committed = client.with_transaction(work).await;
                committed.map_err(|error| CommitBatchError {
                    cause: error.to_string(),
                })
            })
        }),
        true,
        None,
        None,
    )
}

#[tokio::test(start_paused = true)]
async fn keeps_the_position_of_held_text_when_another_transaction_rolls_back() {
    for batched in [false, true] {
        let key = format!("held-position-batched-{batched}");
        let ids = scenario_ids(&key);
        let client = positions_database();
        let mocks = Mocks {
            coordinator: batched.then(|| committing_with(client.clone())),
            ..Mocks::default()
        };
        let (provider, received) = feed();
        let world = World::new(&key, mocks, received);
        let service = layer(RunExecutionServices {
            turn_item_positions: Arc::new(client.clone()),
            ..world.services()
        });
        service.start_root_run(world.input()).await.unwrap();

        let open = std::future::pending::<rusqlite::Result<()>>();
        let mut other = Box::pin(client.with_transaction(open));
        assert!(futures::poll!(other.as_mut()).is_pending());
        let of_run = [("threadId", json!(ids.thread)), ("runId", json!(ids.run))];
        let held = with(ids.linked_child_item("assistant_message"), of_run);
        provider.send(turn_item_updated(&held)).unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        drop(other);

        tokio::time::sleep(Duration::from_millis(100)).await;
        let stored = client.run(|connection| {
            connection
                .prepare("SELECT turn_item_id FROM orchestration_v2_turn_item_positions")?
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()
        });
        let stored = tokio::time::timeout(Duration::from_secs(60), stored).await;
        let stored = stored.expect("a free connection").unwrap();
        assert_eq!(stored, [ids.child_item.as_str()], "batched: {batched}");
    }
}

#[tokio::test(start_paused = true)]
async fn idle_flushes_a_continuing_childs_text_after_the_root_ended() {
    for terminal_status in ["completed", "failed"] {
        let key = format!("idle-child-after-{terminal_status}");
        let ids = scenario_ids(&key);
        let (subagent, flushed) = (Latch::new(), Latch::new());
        let finalized = Latch::new();
        let finalizes = finalized.clone();
        let mocks = Mocks {
            on_unguarded_write: hook(move |_| {
                finalizes.open();
                async {}
            }),
            ..watching([
                (subagent.clone(), is_subagent),
                (flushed.clone(), is_held_child_snapshot),
            ])
        };
        let (provider, received) = feed();
        let world = World::new(&key, mocks, received);
        let service = world.service();
        service.start_root_run(world.input()).await.unwrap();

        hold_child_snapshot(&ids, &provider, &subagent).await;
        // The root ends mid-paragraph: its tail is held, and the run settles without it.
        let partial = ids.root_message("message:root", "Root.\n\nhalf", true);
        provider.send(partial).unwrap();
        let terminal = if terminal_status == "failed" {
            ids.failed_with_live_children()
        } else {
            ids.terminal(terminal_status)
        };
        provider.send(terminal).unwrap();
        finalized.wait().await;
        flushed.wait().await;
        provider.send(ids.linked_subagent("completed")).unwrap();
        world.closed.wait().await;

        let timeline = world.timeline();
        let last = ["root-finalized", "turn_item:running", "subagent:completed"];
        assert_eq!(timeline[timeline.len() - 3..], last, "{terminal_status}");
        // A streaming write after the run settled would reopen the root's message.
        let root_writes: Vec<_> = (world.recorded().ingested.iter())
            .filter(|input| input.event["message"]["threadId"] == ids.thread)
            .map(|input| input.event["message"]["text"].clone())
            .collect();
        assert_eq!(root_writes, ["Root.\n\n"], "{terminal_status}");
    }
}

#[tokio::test(start_paused = true)]
async fn holds_a_childs_text_for_good_once_the_root_failed_without_it() {
    let ids = scenario_ids("idle-after-failure");
    let subagent = Latch::new();
    // Background work keeps the events consumed after the run settled.
    let mocks = Mocks {
        pending_background_work: Some(hook(|_| async { true })),
        ..watching([(subagent.clone(), is_subagent)])
    };
    let (provider, received) = feed();
    let world = World::new("idle-after-failure", mocks, received);
    let service = world.service();
    service.start_root_run(world.input()).await.unwrap();

    hold_child_snapshot(&ids, &provider, &subagent).await;
    provider.send(ids.terminal("failed")).unwrap();
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert!(!world.closed.is_open());
    drop(provider);
    world.closed.wait().await;
    let recorded = world.recorded();
    let mut ingested = recorded.ingested.iter().map(|input| &input.event);
    assert!(!ingested.any(is_held_child_snapshot));
}

#[tokio::test(start_paused = true)]
async fn drops_a_childs_held_text_once_the_child_is_handed_to_another_run() {
    let ids = scenario_ids("idle-child-handoff");
    let (subagent, root_flushed) = (Latch::new(), Latch::new());
    let mocks = watching([
        (subagent.clone(), is_subagent),
        (root_flushed.clone(), |event| {
            event["message"]["text"] == "Root partial"
        }),
    ]);
    let (provider, received) = feed();
    let world = World::new("idle-child-handoff", mocks, received);
    let service = world.service();
    service.start_root_run(world.input()).await.unwrap();

    hold_child_snapshot(&ids, &provider, &subagent).await;
    let handoff = changed(
        &ids.linked_subagent("running"),
        "subagent",
        [("runId", json!("run:idle-child-handoff:next"))],
    );
    for event in [
        message(
            "message:child",
            &ids.child_thread,
            None,
            HELD_CHILD_TEXT,
            true,
        ),
        handoff,
        // Due in the same flush as the child's text, after it.
        ids.root_message("message:root", "Root partial", true),
    ] {
        provider.send(event).unwrap();
    }
    root_flushed.wait().await;
    drop(provider);
    world.closed.wait().await;

    let recorded = world.recorded();
    let stale = (recorded.ingested.iter())
        .filter_map(|input| streamed(&input.event))
        .filter(|entity| entity["threadId"] == ids.child_thread);
    assert_eq!(stale.count(), 0);
}

#[tokio::test(start_paused = true)]
async fn flushes_held_messages_in_the_order_they_began() {
    let ids = scenario_ids("idle-order");
    let (provider, received) = feed();
    let world = World::new("idle-order", Mocks::default(), received);
    let service = world.service();
    service.start_root_run(world.input()).await.unwrap();
    let message_ids: Vec<_> = (0..12)
        .rev()
        .map(|index| format!("message:{index}"))
        .collect();
    for id in &message_ids {
        let event = ids.root_message(id, &format!("held {id}"), true);
        provider.send(event).unwrap();
    }
    tokio::time::sleep(IDLE).await;
    let ingested = world.recorded().ingested.clone();
    let flushed: Vec<_> = (ingested.iter())
        .map(|input| field(&input.event["message"], "id"))
        .collect();
    assert_eq!(flushed, message_ids);
    provider.send(ids.terminal("completed")).unwrap();
    world.closed.wait().await;
}

#[tokio::test(start_paused = true)]
async fn holds_text_for_the_whole_turn_when_the_project_streams_by_turn() {
    let ids = scenario_ids("stream-turn");
    let mocks = Mocks {
        get_settings: hook(|()| async {
            let mode = ("responseStreamingMode".to_owned(), json!("turn"));
            Ok(ServerSettings::from_iter([mode]))
        }),
        ..Mocks::default()
    };
    let (provider, received) = feed();
    let world = World::new("stream-turn", mocks, received);
    let service = world.service();
    service.start_root_run(world.input()).await.unwrap();
    let partial = ids.root_message("message:root", "First.\n\nSecond.\n\n", true);
    provider.send(partial).unwrap();
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert_eq!(world.recorded().ingested.len(), 0);
    let whole = ids.root_message("message:root", "First.\n\nSecond.", false);
    provider.send(whole).unwrap();
    provider.send(ids.terminal("completed")).unwrap();
    world.closed.wait().await;
    let ingested = world.recorded().ingested.clone();
    assert_eq!(ingested[0].event["message"]["text"], "First.\n\nSecond.");
}

#[tokio::test(start_paused = true)]
async fn flushes_nothing_once_the_events_are_no_longer_consumed() {
    let ids = scenario_ids("idle-ended");
    let (provider, received) = feed();
    let world = World::new("idle-ended", Mocks::default(), received);
    let service = world.service();
    service.start_root_run(world.input()).await.unwrap();
    let held = ids.root_message("message:root", "held", true);
    provider.send(held).unwrap();
    provider.send(ids.terminal("interrupted")).unwrap();
    world.closed.wait().await;
    tokio::time::sleep(Duration::from_secs(60)).await;
    let ingested = world.recorded().ingested.clone();
    let types: Vec<_> = (ingested.iter())
        .map(|input| field(&input.event, "type"))
        .collect();
    assert_eq!(types, ["turn.terminal"]);
}
