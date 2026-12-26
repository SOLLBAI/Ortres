//! What a release does with the background work of its process.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use ortres_provider::provider_core::server_id_allocator::{allocate, derive};
use serde_json::{Value, json};

use super::super::test_fixture::*;
use super::*;
use crate::event_sink::sql_context::SqlEventSink;
use crate::event_sink::write_effect::WriteWithEffectsInput;

/// Stores one event of a thread at a fixed time, from a hook or a case.
#[derive(Clone)]
struct Writer {
    sink: Arc<SqlEventSink>,
    thread_id: String,
    now: String,
}

impl Writer {
    async fn write(&self, event_type: &str, payload: Value) {
        let input = WriteWithEffectsInput {
            events: vec![json!({
                "id": allocate::event(allocate::EventInput {
                    thread_id: Some(&self.thread_id),
                    ..allocate::EventInput::default()
                }),
                "type": event_type,
                "threadId": self.thread_id,
                "driver": DRIVER,
                "occurredAt": self.now,
                "payload": payload,
            })],
            ..WriteWithEffectsInput::default()
        };
        SqlEventSink::write(&self.sink, input).await.unwrap();
    }

    async fn tool_call(&self, item: &Value) {
        self.write("turn-item.updated", item.clone()).await;
    }
}

struct SeededToolCalls {
    cut_off: Value,
    finished: Value,
    other_session: Value,
    /// Started by a replacement session after the release.
    replacement: Value,
}

/// What `openSessionWithBackgroundCommand` answers.
struct BackgroundCommand {
    writer: Writer,
    thread_id: String,
    provider_session_id: String,
    provider_threads: [Value; 2],
    seeded_tool_calls: SeededToolCalls,
    cut_off_node_id: String,
    native_subagent_id: String,
}

fn statuses(records: &Value) -> impl Fn(&str) -> Value + '_ {
    |id| {
        let records = records.as_array().unwrap();
        let found = records.iter().find(|record| record["id"] == id);
        found.map_or(Value::Null, |record| record["status"].clone())
    }
}

impl BackgroundCommand {
    async fn open(world: &World, fixture_name: &str) -> Self {
        let project_id = allocate::project(fixture_name);
        let thread_id = allocate::thread(Some(fixture_name), Some(&project_id));
        let provider_session_id = allocate::provider_session(INSTANCE, &thread_id);
        let other_provider_session_id = allocate::provider_session(INSTANCE, &thread_id);
        let now = world.now();
        let pending_background_tasks = json!([
            { "taskId": "dev-server", "kind": "command", "description": "python3 -m http.server" },
        ]);
        let provider_threads = [
            (&provider_session_id, "native-thread"),
            (&other_provider_session_id, "native-thread-other-session"),
        ]
        .map(|(session, native_thread_id)| {
            let mut thread = world.provider_thread(&thread_id, session, native_thread_id);
            thread["pendingBackgroundTasks"] = pending_background_tasks.clone();
            thread
        });
        let writer = Writer {
            sink: Arc::clone(&world.sink),
            thread_id: thread_id.clone(),
            now: now.clone(),
        };
        world.create_thread(&thread_id).await;
        for provider_thread in &provider_threads {
            writer
                .write("provider-thread.updated", provider_thread.clone())
                .await;
        }
        let tool_call =
            |native_item_id: &str, provider_thread: &Value, status: &str, started_at: &str| {
                json!({
                    "id": derive::turn_item_from_provider_item(DRIVER, native_item_id),
                    "threadId": thread_id,
                    "runId": null,
                    "nodeId": null,
                    "providerThreadId": provider_thread["id"],
                    "providerTurnId": null,
                    "nativeItemRef": null,
                    "parentItemId": null,
                    "ordinal": 1,
                    "status": status,
                    "title": null,
                    "startedAt": started_at,
                    "completedAt": if status == "completed" { Some(started_at) } else { None },
                    "updatedAt": started_at,
                    "type": "dynamic_tool",
                    "toolName": "mcp__t3-code__t3_worktree_handoff",
                    "input": {},
                })
            };
        let cut_off_node_id = derive::node_from_provider_item(DRIVER, "cut-off");
        let mut cut_off = tool_call("cut-off", &provider_threads[0], "running", &now);
        cut_off["nodeId"] = json!(cut_off_node_id);
        let in_an_hour = ortres_store::payload_scalars::format_iso_millis(3_600_000);
        let seeded_tool_calls = SeededToolCalls {
            cut_off,
            finished: tool_call("finished", &provider_threads[0], "completed", &now),
            other_session: tool_call("other-session", &provider_threads[1], "running", &now),
            replacement: tool_call("replacement", &provider_threads[0], "running", &in_an_hour),
        };
        writer
            .write(
                "node.updated",
                json!({
                    "id": cut_off_node_id,
                    "threadId": thread_id,
                    "runId": null,
                    "parentNodeId": null,
                    "rootNodeId": cut_off_node_id,
                    "kind": "tool_call",
                    "status": "running",
                    "countsForRun": true,
                    "providerThreadId": provider_threads[0]["id"],
                    "providerTurnId": null,
                    "nativeItemRef": null,
                    "runtimeRequestId": null,
                    "checkpointScopeId": null,
                    "startedAt": now,
                    "completedAt": null,
                }),
            )
            .await;
        for item in [
            &seeded_tool_calls.cut_off,
            &seeded_tool_calls.finished,
            &seeded_tool_calls.other_session,
            &seeded_tool_calls.replacement,
        ] {
            writer.tool_call(item).await;
        }
        // A background native subagent that outlived its completed run; Claude records no
        // provider thread on it.
        let run_id = derive::run(&thread_id, 1);
        let native_subagent_id = derive::node_from_provider_item(DRIVER, "background-agent");
        writer
            .write(
                "subagent.updated",
                json!({
                    "id": native_subagent_id,
                    "threadId": thread_id,
                    "runId": run_id,
                    "parentNodeId": derive::root_node(&run_id),
                    "origin": "provider_native",
                    "createdBy": "agent",
                    "driver": DRIVER,
                    "providerInstanceId": INSTANCE,
                    "providerThreadId": null,
                    "childThreadId": null,
                    "nativeTaskRef": {
                        "driver": DRIVER,
                        "nativeId": "background-agent",
                        "strength": "strong",
                    },
                    "prompt": "sleep 150; echo done",
                    "title": "Background agent",
                    "model": null,
                    "status": "running",
                    "result": null,
                    "startedAt": now,
                    "completedAt": null,
                    "updatedAt": now,
                }),
            )
            .await;
        world.open(&thread_id, &provider_session_id).await;
        Self {
            writer,
            thread_id,
            provider_session_id,
            provider_threads,
            seeded_tool_calls,
            cut_off_node_id,
            native_subagent_id,
        }
    }

    async fn tool_call_status(&self, world: &World, item: &Value) -> Value {
        let projection = world.projection(&self.thread_id).await;
        statuses(&projection["turnItems"])(item["id"].as_str().unwrap())
    }

    /// `[cutOff, finished, otherSession, replacement]`
    async fn tool_calls(&self, world: &World) -> [Value; 4] {
        let projection = world.projection(&self.thread_id).await;
        let status = statuses(&projection["turnItems"]);
        let seeded = &self.seeded_tool_calls;
        [
            &seeded.cut_off,
            &seeded.finished,
            &seeded.other_session,
            &seeded.replacement,
        ]
        .map(|item| status(item["id"].as_str().unwrap()))
    }

    async fn cut_off_node_status(&self, world: &World) -> Value {
        let projection = world.projection(&self.thread_id).await;
        statuses(&projection["nodes"])(&self.cut_off_node_id)
    }

    async fn native_subagent_status(&self, world: &World) -> Value {
        let projection = world.projection(&self.thread_id).await;
        statuses(&projection["subagents"])(&self.native_subagent_id)
    }

    /// The task ids of the two seeded provider threads.
    async fn rosters(&self, world: &World) -> Vec<Vec<String>> {
        let projection = world.projection(&self.thread_id).await;
        let threads = projection["providerThreads"].as_array().unwrap();
        (self.provider_threads.iter())
            .map(|seeded| {
                let stored = threads.iter().find(|thread| thread["id"] == seeded["id"]);
                let tasks = stored.and_then(|thread| thread["pendingBackgroundTasks"].as_array());
                (tasks.into_iter().flatten())
                    .map(|task| task["taskId"].as_str().unwrap().to_owned())
                    .collect()
            })
            .collect()
    }
}

async fn keeps_the_background_work_after_the_release_of(server_shutdown: bool) {
    let world = LayerTest {
        idle_timeout_ms: Some(60_000),
        background_tasks_outlive_process: !server_shutdown,
        ..LayerTest::default()
    }
    .build();
    let command =
        BackgroundCommand::open(&world, "provider-session-manager-outliving-roster").await;

    if server_shutdown {
        let release = ReleaseProviderSessionInput {
            provider_session_id: command.provider_session_id.clone(),
            reason: ProviderSessionReleaseReason::ServerShutdown,
            detail: None,
        };
        world.manager.release(release).await.unwrap();
    } else {
        world.close(&command.provider_session_id).await.unwrap();
    }

    assert_eq!(
        command.rosters(&world).await,
        [["dev-server"], ["dev-server"]]
    );
    assert_eq!(command.tool_calls(&world).await[0], "running");
}

#[tokio::test]
async fn keeps_the_background_work_after_the_release_of_a_runtime_whose_tasks_can_outlive_it() {
    keeps_the_background_work_after_the_release_of(false).await;
}

#[tokio::test]
async fn keeps_the_background_work_after_the_release_of_server_shutdown() {
    keeps_the_background_work_after_the_release_of(true).await;
}

#[tokio::test]
async fn keeps_provider_updates_that_land_while_release_clears() {
    let before_unchanged_write = Arc::new(Mutex::new(None::<Hook<()>>));
    let before_turn_items_write = Arc::new(Mutex::new(VecDeque::<Hook<()>>::new()));
    let world = LayerTest {
        idle_timeout_ms: Some(60_000),
        sink: Some(SinkHook::BeforeUnchanged {
            before: Arc::clone(&before_unchanged_write),
            before_turn_items: Arc::clone(&before_turn_items_write),
        }),
        ..LayerTest::default()
    }
    .build();
    let command = BackgroundCommand::open(&world, "provider-session-manager-raced-roster").await;
    let cut_off = &command.seeded_tool_calls.cut_off;
    let copy = |name: &str| {
        let mut item = cut_off.clone();
        item["id"] = json!(format!("turn-item:{name}"));
        item
    };
    // Before each of the first four cleanup writes, one of these calls completes late. The
    // completion must win, and the conflicts must not stop the open calls from being interrupted.
    let late_completed = ["late-1", "late-2", "late-3", "late-4"].map(copy);
    // Read after the late calls, so one write for all items would run out of tries first.
    let last_open = copy("last-open");
    for item in late_completed.iter().chain([&last_open]) {
        command.writer.tool_call(item).await;
    }
    let stored_late = copy("stored-late");
    let stored_in_clean_pass = copy("stored-in-clean-pass");
    let writes = |items: Vec<Value>| {
        let writer = command.writer.clone();
        hook(move || {
            let (writer, items) = (writer.clone(), items.clone());
            async move {
                for item in &items {
                    writer.tool_call(item).await;
                }
            }
        })
    };
    let completed = |item: &Value| {
        let mut item = item.clone();
        item["status"] = json!("completed");
        item
    };
    let mut late_output = cut_off.clone();
    late_output["title"] = json!("late output");
    // One hook runs before each cleanup write. The first pass writes the cut-off call, the four
    // late calls and the last open call; the second pass writes the cut-off call again and the
    // call stored late; the third pass writes the call stored in the clean pass.
    before_turn_items_write.lock().unwrap().extend([
        // The cut-off call gets an update that keeps it open, so it needs a second pass, and the
        // dead session stores one more call.
        writes(vec![
            completed(&late_completed[0]),
            late_output,
            stored_late.clone(),
        ]),
        writes(vec![completed(&late_completed[1])]),
        writes(vec![completed(&late_completed[2])]),
        writes(vec![completed(&late_completed[3])]),
        writes(Vec::new()),
        writes(Vec::new()),
        // The second pass has no conflict, but one more call lands during it.
        writes(vec![stored_in_clean_pass.clone()]),
    ]);
    let mut replaced_roster = command.provider_threads[0].clone();
    (replaced_roster["pendingBackgroundTasks"]
        .as_array_mut()
        .unwrap())
    .push(json!({ "taskId": "replacement-task", "kind": "command" }));
    let writer = command.writer.clone();
    *before_unchanged_write.lock().unwrap() = Some(hook(move || {
        let (writer, roster) = (writer.clone(), replaced_roster.clone());
        async move { writer.write("provider-thread.updated", roster).await }
    }));

    world.close(&command.provider_session_id).await.unwrap();

    assert_eq!(
        command.rosters(&world).await,
        [["replacement-task"], ["dev-server"]]
    );
    assert_eq!(
        command.tool_call_status(&world, cut_off).await,
        "interrupted"
    );
    for item in &late_completed {
        assert_eq!(command.tool_call_status(&world, item).await, "completed");
    }
    for item in [&last_open, &stored_late, &stored_in_clean_pass] {
        assert_eq!(command.tool_call_status(&world, item).await, "interrupted");
    }
}

/// The rest checks what the TypeScript suite asserts only after a consumer ran.
#[tokio::test]
async fn a_close_ends_the_work_of_its_process() {
    let world = LayerTest {
        idle_timeout_ms: Some(60_000),
        ..LayerTest::default()
    }
    .build();
    let command = BackgroundCommand::open(&world, "provider-session-manager-close-roster").await;

    world.close(&command.provider_session_id).await.unwrap();

    assert_eq!(
        command.rosters(&world).await,
        [vec![], vec!["dev-server".to_owned()]]
    );
    assert_eq!(
        command.tool_calls(&world).await,
        ["interrupted", "completed", "running", "running"]
    );
    assert_eq!(command.cut_off_node_status(&world).await, "interrupted");
    assert_eq!(command.native_subagent_status(&world).await, "interrupted");
}
