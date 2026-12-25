//! `apps/server/src/orchestration-v2/CommandOutputHub.test.ts`, then what it leaves out: pacing, the
//! limits and the ways a subscription ends.

use std::sync::atomic::{AtomicUsize, Ordering};

use ortres_client::command_output::{
    self as client, CommandOutputFrameKind, CommandOutputView, apply_command_output_frame,
    empty_command_output,
};
use ortres_store::thread_pull_requests::{ChangeRequestHosts, ChangeRequestLink};
use pretty_assertions::assert_eq;
use rusqlite::Connection;

use super::*;
use crate::event_sink::sql_context::{self, EventSinkOptions};
use crate::event_sink::write_effect::WriteWithEffectsInput;

const NOW: &str = "2026-10-06T14:00:00.000Z";
const THREAD: &str = "thread:command-output";
const ITEM: &str = "turn-item:command";

type Frame = Result<CommandOutputFrame, OrchestrationV2CommandOutputError>;
type Frames = BoxStream<'static, Frame>;

struct NoHosts;

impl ChangeRequestHosts for NoHosts {
    fn parse_change_request_url(&self, _url: &str) -> Option<ChangeRequestLink> {
        None
    }

    fn canonical_repository_key(&self, key: &str) -> String {
        key.to_owned()
    }

    fn has_repository_key(&self, _key: &str) -> bool {
        false
    }
}

/// The schema and rows Node's migrations leave behind.
fn database() -> Connection {
    let schema: Value = serde_json::from_str(include_str!(
        "../../../fixtures/golden/orchestration_writes/schema.json"
    ))
    .unwrap();
    let connection = Connection::open_in_memory().unwrap();
    for statement in schema["statements"].as_array().unwrap() {
        connection
            .execute_batch(statement.as_str().unwrap())
            .unwrap();
    }
    for (table, rows) in schema["rows"].as_object().unwrap() {
        if table.starts_with("orchestration_v2_message_search") {
            continue;
        }
        for cells in rows.as_object().unwrap().values() {
            let cells: Vec<_> = (cells.as_array().unwrap().iter())
                .map(|cell| cell.as_str().unwrap())
                .collect();
            let insert = format!("INSERT INTO \"{table}\" VALUES ({})", cells.join(", "));
            connection.execute_batch(&insert).unwrap();
        }
    }
    connection
}

fn target(item_id: &str) -> CommandOutputTarget {
    CommandOutputTarget {
        thread_id: THREAD.to_owned(),
        item_id: item_id.to_owned(),
    }
}

struct World {
    hub: CommandOutputHub,
    sink: Arc<SqlEventSink>,
    written: AtomicUsize,
}

impl World {
    async fn new() -> Self {
        let projections = SqlClient::new(database());
        let sink = Arc::new(sql_context::layer(
            projections.clone(),
            EventSinkOptions {
                hosts: Arc::new(NoHosts),
                now: Arc::new(|| 1_791_295_200_000),
                batch_provider_commits: true,
                is_viewed: Arc::new(|_| false),
            },
        ));
        let world = Self {
            hub: CommandOutputHub::new(HubDeps::new(Arc::clone(&sink), projections)),
            sink,
            written: AtomicUsize::new(0),
        };
        let thread = json!({
            "createdBy": "user", "creationSource": "web", "id": THREAD,
            "projectId": "project:command-output", "title": "Command output",
            "providerInstanceId": "codex",
            "modelSelection": { "instanceId": "codex", "model": "gpt-5.4" },
            "runtimeMode": "full-access", "interactionMode": "default", "branch": null,
            "worktreePath": null, "branchPullRequest": null, "activeOrderKey": null,
            "activeProviderThreadId": null,
            "lineage": {
                "parentThreadId": null, "relationshipToParent": null, "rootThreadId": THREAD,
            },
            "forkedFrom": null, "createdAt": NOW, "updatedAt": NOW, "archivedAt": null,
            "settledOverride": null, "settledAt": null, "lastVisitedAt": null, "deletedAt": null,
        });
        world.write("thread.created", thread).await;
        world
    }

    async fn write(&self, event_type: &str, payload: Value) {
        let id = self.written.fetch_add(1, Ordering::Relaxed);
        let event = json!({
            "id": format!("event:{id}"), "type": event_type, "threadId": THREAD,
            "occurredAt": NOW, "payload": payload,
        });
        let input = WriteWithEffectsInput {
            events: vec![event],
            ..Default::default()
        };
        self.sink.write(input).await.unwrap();
    }

    /// `writeCommandItem`.
    async fn command(&self, fields: Value) {
        let mut item = json!({
            "id": ITEM, "threadId": THREAD, "runId": null, "nodeId": null,
            "providerThreadId": null, "providerTurnId": null,
            "nativeItemRef": { "driver": "codex", "nativeId": "tool-1", "strength": "strong" },
            "parentItemId": null, "ordinal": 1, "title": null, "startedAt": NOW,
            "completedAt": if fields["status"] == "running" { None } else { Some(NOW) },
            "updatedAt": NOW, "type": "command_execution", "input": "yes | head -n 1000000",
        });
        let item_fields = item.as_object_mut().unwrap();
        item_fields.extend(fields.as_object().unwrap().clone());
        self.write("turn-item.updated", item).await;
    }

    async fn running() -> Self {
        let world = Self::new().await;
        world.command(json!({ "status": "running" })).await;
        world
    }

    fn append(&self, chunk: &str) {
        self.hub.append(&target(ITEM), chunk);
    }

    fn subscribe(&self) -> Frames {
        self.hub.subscribe(target(ITEM))
    }

    fn subscribers(&self) -> usize {
        let state = lock(&self.hub.state);
        state.subscribers.values().map(BTreeMap::len).sum()
    }
}

async fn take(frames: &mut Frames) -> CommandOutputFrame {
    frames
        .next()
        .await
        .expect("the stream ended early")
        .unwrap()
}

/// Lets a second pass, so that the next frame is due.
async fn second() {
    tokio::time::sleep(Duration::from_secs(1)).await;
}

fn append(text: &str) -> CommandOutputFrame {
    CommandOutputFrame::Append {
        text: text.to_owned(),
        truncated: false,
        running: true,
    }
}

fn replace(text: &str, running: bool) -> CommandOutputFrame {
    CommandOutputFrame::replace((text.to_owned(), false), running)
}

/// The text, and whether it lacks a part of the output.
fn parts(frame: &CommandOutputFrame) -> (&str, bool) {
    match frame {
        CommandOutputFrame::Append {
            text, truncated, ..
        }
        | CommandOutputFrame::Replace {
            text, truncated, ..
        } => (text, *truncated),
    }
}

/// What a client shows after a frame.
fn shown(view: &CommandOutputView, frame: &CommandOutputFrame) -> CommandOutputView {
    let (text, truncated) = parts(frame);
    let kind = match frame {
        CommandOutputFrame::Append { .. } => CommandOutputFrameKind::Append,
        CommandOutputFrame::Replace { .. } => CommandOutputFrameKind::Replace,
    };
    let frame = client::CommandOutputFrame {
        kind,
        text: text.to_owned(),
        truncated,
        running: frame.is_running(),
    };
    apply_command_output_frame(view, &frame)
}

#[tokio::test(start_paused = true)]
async fn a_late_subscriber_gets_the_running_tail_then_live_appends_then_the_final_output() {
    let world = World::running().await;
    world.append("\u{1b}[32mbuilding\u{1b}[0m\n10%");
    world.append("\r55%\u{1b}[3");
    let mut frames = world.subscribe();

    let first = take(&mut frames).await;
    assert!(matches!(
        first,
        CommandOutputFrame::Replace { running: true, .. }
    ));
    let view = shown(&empty_command_output(), &first);
    assert_eq!(view.output.text, "\u{1b}[0;32mbuilding\u{1b}[0m\n55%");

    second().await;
    world.append("1m");
    world.append("\r100%\u{1b}[0m\ndone\n");
    let next = take(&mut frames).await;
    assert_eq!(next, append("1m\r100%\u{1b}[0m\ndone\n"));
    let whole = "\u{1b}[32mbuilding\u{1b}[0m\n10%\r55%\u{1b}[31m\r100%\u{1b}[0m\ndone\n";
    let (whole, _) = normalize_terminal_output(whole, TERMINAL_OUTPUT_TAIL_CHARS);
    assert_eq!(shown(&view, &next).output.text, whole);

    second().await;
    let output = "building\n100%\ndone\n";
    world
        .command(json!({ "status": "completed", "exitCode": 0, "output": output }))
        .await;
    assert_eq!(take(&mut frames).await, replace(output, false));
    assert_eq!(frames.next().await, None);
}

#[tokio::test(start_paused = true)]
async fn a_row_that_is_not_a_known_command_fails_instead_of_waiting_forever() {
    let world = World::new().await;
    let error = target(ITEM).error("No such command.", None);
    let mut frames = world.subscribe();
    assert_eq!(frames.next().await, Some(Err(error.clone())));
    assert_eq!(frames.next().await, None);

    world
        .command(json!({ "type": "reasoning", "status": "running", "text": "", "streaming": true }))
        .await;
    assert_eq!(world.subscribe().next().await, Some(Err(error.clone())));
    assert_eq!(world.subscribers(), 0);
    assert_eq!(
        serde_json::to_value(error).unwrap(),
        json!({
            "_tag": "OrchestrationV2CommandOutputError",
            "threadId": THREAD,
            "message": "No such command.",
        })
    );
}

#[tokio::test(start_paused = true)]
async fn a_viewer_whose_command_was_evicted_for_newer_ones_is_resynced_not_appended_to() {
    let world = World::running().await;
    world.append("abc");
    let mut frames = world.subscribe();
    let view = shown(&empty_command_output(), &take(&mut frames).await);
    assert_eq!(view.output.text, "abc");

    for index in 0..MAX_LIVE_COMMANDS {
        let other = target(&format!("turn-item:other-{index}"));
        world.hub.append(&other, "x");
    }
    assert_eq!(lock(&world.hub.state).tails.0.len(), MAX_LIVE_COMMANDS);
    second().await;
    world.append("\rX");
    let next = take(&mut frames).await;
    assert!(matches!(next, CommandOutputFrame::Replace { .. }));
    assert_eq!(shown(&view, &next).output.text, "X");
}

#[tokio::test(start_paused = true)]
async fn a_finished_command_sends_only_its_bounded_final_output() {
    let world = World::new().await;
    let lines: Vec<_> = (0..400_000).map(|index| format!("line {index}")).collect();
    world
        .command(json!({ "status": "failed", "exitCode": 1, "output": lines.join("\n") }))
        .await;
    let mut frames = world.subscribe();
    let last = take(&mut frames).await;
    let (text, truncated) = parts(&last);
    assert!(!last.is_running() && truncated);
    assert!(utf16_len(text) <= TERMINAL_OUTPUT_TAIL_CHARS);
    assert!(text.ends_with("line 399999"));
    assert_eq!(frames.next().await, None);
}

#[tokio::test(start_paused = true)]
async fn a_finished_command_whose_output_is_one_huge_line_still_shows_its_tail() {
    let world = World::new().await;
    let output = format!("{}\n", "x".repeat(TERMINAL_OUTPUT_TAIL_CHARS * 8));
    world
        .command(json!({ "status": "completed", "exitCode": 0, "output": output }))
        .await;
    let last = take(&mut world.subscribe()).await;
    let (text, truncated) = parts(&last);
    assert!(truncated && text.contains("xxxx"));
    assert!(utf16_len(text) <= TERMINAL_OUTPUT_TAIL_CHARS);
}

#[tokio::test(start_paused = true)]
async fn an_early_claude_rows_raw_bash_result_shows_as_its_stdout_and_stderr() {
    let world = World::new().await;
    let raw = r#"{"stdout":"built","stderr":"1 warning","interrupted":false}"#;
    world
        .command(json!({
            "status": "completed", "exitCode": 0, "output": raw,
            "startedAt": "2026-10-03T12:00:00.000Z",
            "nativeItemRef": {
                "driver": "claudeAgent", "nativeId": "tool-1", "strength": "strong",
            },
        }))
        .await;
    let last = take(&mut world.subscribe()).await;
    assert_eq!(last, replace("built\n1 warning", false));
}

#[tokio::test(start_paused = true)]
async fn providers_that_only_report_output_in_item_snapshots_still_stream() {
    let world = World::new().await;
    world
        .command(json!({ "status": "running", "output": "step 1\n" }))
        .await;
    let mut frames = world.subscribe();
    assert_eq!(take(&mut frames).await, replace("step 1\n", true));
    second().await;
    let output = "step 1\nstep 2\n";
    world
        .command(json!({ "status": "running", "output": output }))
        .await;
    assert_eq!(take(&mut frames).await, replace(output, true));
}

#[tokio::test(start_paused = true)]
async fn an_interrupted_command_ends_the_stream_with_the_output_it_printed() {
    let world = World::running().await;
    world.append("waiting for server\n");
    let mut frames = world.subscribe();
    take(&mut frames).await;
    second().await;
    world.hub.finish(&target(ITEM));
    world.command(json!({ "status": "interrupted" })).await;
    let last = take(&mut frames).await;
    assert_eq!(last, replace("waiting for server\n", false));
    assert_eq!(frames.next().await, None);
}

#[tokio::test(start_paused = true)]
async fn a_command_that_prints_after_it_is_opened_streams_before_it_settles() {
    let world = World::running().await;
    let mut frames = world.subscribe();
    assert_eq!(take(&mut frames).await, replace("", true));
    {
        let mut waiting = frames.next();
        assert!(futures::poll!(&mut waiting).is_pending());
        world.append("one\n");
        assert_eq!(waiting.await, Some(Ok(append("one\n"))));
    }
    world.append("two\n");
    assert_eq!(take(&mut frames).await, append("two\n"));
}

#[tokio::test(start_paused = true)]
async fn frames_are_paced_and_carry_everything_printed_between_them() {
    let world = World::running().await;
    world.append("0\n");
    let mut frames = world.subscribe();
    take(&mut frames).await;
    let first = Instant::now();
    world.append("1\n");
    world.append("2\n");
    assert_eq!(take(&mut frames).await, append("1\n2\n"));
    assert_eq!(first.elapsed(), COMMAND_OUTPUT_FRAME_INTERVAL);
    second().await;
    let quiet = Instant::now();
    world.append("3\n");
    assert_eq!(take(&mut frames).await, append("3\n"));
    assert_eq!(quiet.elapsed(), Duration::ZERO);
}

#[tokio::test(start_paused = true)]
async fn a_slow_reader_gets_the_tail_in_place_of_what_it_missed() {
    let world = World::running().await;
    world.append("start\n");
    let mut frames = world.subscribe();
    let mut view = shown(&empty_command_output(), &take(&mut frames).await);
    let mut quick = world.subscribe();
    take(&mut quick).await;

    let mut printed = "start\n".to_owned();
    for index in 0..4_000 {
        let line = format!("line {index}\n");
        printed.push_str(&line);
        world.append(&line);
        let mut state = lock(&world.hub.state);
        for subscriber in state.subscribers.values_mut().flatten() {
            assert!(utf16_len(&subscriber.1.pending_append) <= COMMAND_OUTPUT_MAX_APPEND_CHARS);
        }
    }
    second().await;
    let caught_up = take(&mut frames).await;
    let at = Instant::now();
    assert!(matches!(caught_up, CommandOutputFrame::Replace { .. }));
    view = shown(&view, &caught_up);
    let (whole, _) = normalize_terminal_output(&printed, TERMINAL_OUTPUT_TAIL_CHARS);
    assert_eq!(view.output.text, whole);

    world.append("end\n");
    let next = take(&mut frames).await;
    assert_eq!(at.elapsed(), COMMAND_OUTPUT_REPLACE_INTERVAL);
    assert_eq!(parts(&next).0, "end\n");
    assert!(
        shown(&view, &next)
            .output
            .text
            .ends_with("line 3999\nend\n")
    );
}

#[tokio::test(start_paused = true)]
async fn the_append_limit_counts_utf16_units() {
    let world = World::running().await;
    world.append("a");
    let mut frames = world.subscribe();
    take(&mut frames).await;

    let most = "😀".repeat(COMMAND_OUTPUT_MAX_APPEND_CHARS / 2);
    world.append(&most);
    assert_eq!(parts(&take(&mut frames).await).0, most);
    world.append(&most);
    world.append("b");
    let next = take(&mut frames).await;
    assert!(matches!(next, CommandOutputFrame::Replace { .. }));
}

// Both texts were run through Node's `persistedCommandOutput`.
#[test]
fn the_stored_output_limit_counts_utf16_units() {
    let output = |emoji: usize| format!("first\n{}\u{1b}[2K\rlast", "😀".repeat(emoji));
    assert_eq!(utf16_len(&output(131_064)), MAX_FINAL_SOURCE_CHARS - 1);
    let persisted = |emoji| persisted_command_output(Some(&output(emoji)));
    assert_eq!(persisted(131_064), ("first\nlast".to_owned(), true));
    assert_eq!(persisted(131_065), ("last".to_owned(), true));
    assert_eq!(persisted_command_output(None), (String::new(), false));
}

#[tokio::test(start_paused = true)]
async fn only_the_latest_finished_tails_are_kept() {
    let world = World::running().await;
    world.append("first");
    world.hub.finish(&target(ITEM));
    for index in 0..MAX_FINISHED_COMMANDS {
        let other = target(&format!("turn-item:other-{index}"));
        world.hub.append(&other, "x");
        world.hub.finish(&other);
    }
    {
        let state = lock(&world.hub.state);
        assert_eq!(state.finished.0.len(), MAX_FINISHED_COMMANDS);
        assert!(state.tails.0.is_empty());
    }
    world.command(json!({ "status": "cancelled" })).await;
    assert_eq!(take(&mut world.subscribe()).await, replace("", false));
}

#[tokio::test(start_paused = true)]
async fn a_subscription_is_removed_when_its_reader_leaves() {
    let world = World::running().await;
    let mut frames = world.subscribe();
    let mut other = world.subscribe();
    assert_eq!(world.subscribers(), 0);
    take(&mut frames).await;
    take(&mut other).await;
    assert_eq!(world.subscribers(), 2);
    drop(frames);
    assert_eq!(world.subscribers(), 1);
    drop(other);
    assert!(lock(&world.hub.state).subscribers.is_empty());
}

fn failing_hub(sequence: Result<f64, Value>) -> CommandOutputHub {
    CommandOutputHub::new(HubDeps {
        latest_sequence: Box::new(move |_| futures::future::ready(sequence.clone()).boxed()),
        turn_item_updates: Box::new(|_, _| {
            let lost = async {
                second().await;
                Err(json!({ "message": "gone" }))
            };
            stream::once(lost).boxed()
        }),
        get_turn_item: Box::new(|_| {
            let item = json!({ "id": ITEM, "type": "command_execution", "status": "waiting" });
            futures::future::ready(Ok(Some(item))).boxed()
        }),
    })
}

#[tokio::test(start_paused = true)]
async fn a_lost_event_stream_ends_the_output_with_an_error() {
    let mut frames = failing_hub(Ok(0.0)).subscribe(target(ITEM));
    assert_eq!(take(&mut frames).await, replace("", true));
    let cause = Some(json!({ "message": "gone" }));
    let error = target(ITEM).error("Lost the thread's event stream.", cause);
    assert_eq!(frames.next().await, Some(Err(error)));
    assert_eq!(frames.next().await, None);
}

#[tokio::test(start_paused = true)]
async fn a_failed_read_ends_the_output_with_an_error() {
    let cause = json!({ "message": "locked" });
    let hub = failing_hub(Err(cause.clone()));
    let mut frames = hub.subscribe(target(ITEM));
    let error = target(ITEM).error("Failed to read command output.", Some(cause));
    assert_eq!(frames.next().await, Some(Err(error)));
    assert!(lock(&hub.state).subscribers.is_empty());
}
