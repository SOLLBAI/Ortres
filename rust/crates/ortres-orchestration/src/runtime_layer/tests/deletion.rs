//! What archiving and deleting a thread, and editing a queued message, clean up.

use futures::future::join3;
use ortres_provider::provider_core::server_random_uuid::random_uuid_v4;
use pretty_assertions::assert_eq;

use super::*;
use crate::resource_cleanup_service::DeviceSession;

// apps/server/src/orchestration-v2/runtimeLayer.test.ts:507 and 633
#[tokio::test]
async fn archive_and_delete_release_devices_and_only_delete_removes_schedules() {
    for command_type in ["thread.archive", "thread.delete"] {
        let world = World::new().await;
        let device = |thread_id: &str| {
            let phone = DeviceSession {
                host_id: "local".to_owned(),
                device_id: "phone".to_owned(),
            };
            (thread_id.to_owned(), phone)
        };
        for thread_id in ["a", "b"] {
            world.dispatch(create(thread_id, json!({}))).await;
            world.host.devices.lock().unwrap().push(device(thread_id));
        }
        world.dispatch(on("a", command_type, json!({}))).await;
        world.work().await;
        assert_eq!(*world.host.devices.lock().unwrap(), [device("b")]);
        let unscheduled = world.host.unscheduled.lock().unwrap().clone();
        let expected: &[&str] = match command_type {
            "thread.delete" => &["a"],
            _ => &[],
        };
        assert_eq!(unscheduled, expected, "{command_type}");
    }
}

/// A stored file of `thread_id`: its attachment id and its path.
fn stored_file(
    world: &World,
    thread_id: &str,
    id_suffix: &str,
    extension: &str,
) -> (String, PathBuf) {
    let id = format!("{thread_id}-{}{id_suffix}", random_uuid_v4());
    let path = PathBuf::from(&world.host.attachments_dir).join(format!("{id}.{extension}"));
    std::fs::write(&path, "bytes").unwrap();
    (id, path)
}

struct SeededRun<'a> {
    thread_id: &'a str,
    name: &'a str,
    ordinal: i64,
    status: &'a str,
    attachments: Vec<Value>,
}

/// Stores a run with its message, and what `items` adds. Answers the id of the run.
async fn write_run(world: &World, input: SeededRun<'_>, items: Vec<Value>) -> String {
    let SeededRun {
        thread_id,
        name,
        ordinal,
        status,
        attachments,
    } = input;
    let now = world.iso();
    let run_id = format!("run:{name}");
    let message_id = format!("message:{name}");
    let ended_at = (status == "completed").then_some(&now);
    let selection = json!({"instanceId": "codex", "model": "gpt-5.4"});
    let run = json!({
        "id": run_id,
        "threadId": thread_id,
        "ordinal": ordinal,
        "providerInstanceId": "codex",
        "modelSelection": selection,
        "providerThreadId": null,
        "userMessageId": message_id,
        "rootNodeId": null,
        "activeAttemptId": null,
        "status": status,
        "requestedAt": now,
        "startedAt": ended_at,
        "completedAt": ended_at,
        "checkpointId": null,
        "contextHandoffId": null,
    });
    let message = json!({
        "id": message_id,
        "threadId": thread_id,
        "runId": run_id,
        "nodeId": null,
        "role": "user",
        "text": format!("Send {name} work"),
        "attachments": attachments,
        "streaming": false,
        "createdBy": "user",
        "creationSource": "web",
        "createdAt": now,
        "updatedAt": now,
    });
    let events = [("run.created", run), ("message.updated", message)];
    let items = items.into_iter().map(|item| ("turn-item.updated", item));
    let events = events
        .into_iter()
        .chain(items)
        .map(|(event_type, payload)| {
            json!({
                "type": event_type,
                "threadId": thread_id,
                "runId": run_id,
                "payload": payload,
            })
        });
    world.write(events.collect(), Vec::new()).await;
    run_id
}

fn fork(source: &str, target: &str, source_point: Value) -> Value {
    json!({
        "type": "thread.fork",
        "commandId": format!("fork:{target}"),
        "sourceThreadId": source,
        "targetThreadId": target,
        "sourcePoint": source_point,
        "createdBy": "user",
        "creationSource": "web",
    })
}

fn at_run(run_id: &str) -> Value {
    json!({"type": "run", "runId": run_id})
}

// apps/server/src/orchestration-v2/runtimeLayer.test.ts:686
#[tokio::test]
async fn a_queued_edits_cleanup_keeps_a_file_that_earlier_history_still_shows() {
    for forked in [false, true] {
        let world = World::new().await;
        let (shared_id, shared) = stored_file(&world, "a", "", "png");
        let (dropped_id, dropped) = stored_file(&world, "a", "", "png");
        let image = |id: &str| {
            json!({
                "type": "image",
                "id": id,
                "name": "image.png",
                "mimeType": "image/png",
                "sizeBytes": 5,
            })
        };
        world.dispatch(create("a", json!({}))).await;
        let source = SeededRun {
            thread_id: "a",
            name: "source",
            ordinal: 1,
            status: "completed",
            attachments: vec![image(&shared_id)],
        };
        let source = write_run(&world, source, Vec::new()).await;
        if forked {
            world.dispatch(fork("a", "fork", at_run(&source))).await;
        }
        let queued = SeededRun {
            thread_id: "a",
            name: "queued",
            ordinal: 2,
            status: "queued",
            attachments: vec![image(&shared_id), image(&dropped_id)],
        };
        let queued = write_run(&world, queued, Vec::new()).await;
        let edit = json!({"runId": queued, "text": "Without files", "attachments": []});
        world.dispatch(on("a", "queued-run.edit", edit)).await;
        world.work().await;
        assert!(!dropped.exists());
        assert!(shared.exists());
        if !forked {
            continue;
        }

        let later = SeededRun {
            thread_id: "a",
            name: "later",
            ordinal: 3,
            status: "completed",
            attachments: vec![image(&shared_id)],
        };
        let later = write_run(&world, later, Vec::new()).await;
        world
            .dispatch(fork("a", "later-fork", at_run(&later)))
            .await;
        for thread_id in ["a", "later-fork"] {
            world
                .dispatch(on(thread_id, "thread.delete", json!({})))
                .await;
            world.work().await;
            assert!(shared.exists(), "{thread_id}");
        }
        world.dispatch(on("fork", "thread.delete", json!({}))).await;
        world.work().await;
        assert!(!shared.exists());
    }
}

/// A run of `thread_id` that published a page. Answers the ids of the run and the page's path.
async fn publishes_page(
    world: &World,
    thread_id: &str,
    name: &str,
    ordinal: i64,
) -> (String, PathBuf) {
    let (attachment_id, path) = stored_file(world, thread_id, "-html", "html");
    let now = world.iso();
    let rendered = json!({
        "htmlRender": {"attachmentId": attachment_id, "title": "Page", "height": 300},
    });
    let item = json!({
        "id": format!("item:{name}"),
        "type": "dynamic_tool",
        "threadId": thread_id,
        "runId": format!("run:{name}"),
        "nodeId": null,
        "providerThreadId": null,
        "providerTurnId": null,
        "nativeItemRef": null,
        "parentItemId": null,
        "ordinal": 0,
        "status": "completed",
        "title": null,
        "startedAt": now,
        "completedAt": now,
        "updatedAt": now,
        "toolName": "mcp__t3-code__html_render",
        "input": {},
        "output": [{"type": "text", "text": rendered.to_string()}],
    });
    let run = SeededRun {
        thread_id,
        name,
        ordinal,
        status: "completed",
        attachments: Vec::new(),
    };
    (write_run(world, run, vec![item]).await, path)
}

// apps/server/src/orchestration-v2/runtimeLayer.test.ts:1178, without the deletion of a project
#[tokio::test]
async fn deleted_sources_keep_the_pages_that_a_live_fork_shows() {
    let world = World::new().await;
    world.dispatch(create("source", json!({}))).await;
    let (inherited, inherited_page) = publishes_page(&world, "source", "inherited", 1).await;
    world
        .dispatch(fork("source", "fork", at_run(&inherited)))
        .await;
    let (forked, fork_page) = publishes_page(&world, "fork", "fork", 1).await;
    for target in ["first", "second"] {
        world.dispatch(fork("fork", target, at_run(&forked))).await;
    }
    let (first_run, _) = publishes_page(&world, "first", "first", 1).await;
    let (_, later_page) = publishes_page(&world, "source", "later", 2).await;
    let on_disk = async || {
        world.work().await;
        [&inherited_page, &fork_page, &later_page].map(|page| page.exists())
    };
    let delete = |thread_id: &str| on(thread_id, "thread.delete", json!({}));
    world.dispatch(delete("fork")).await;
    world.dispatch(delete("source")).await;
    assert_eq!(on_disk().await, [true, true, false]);

    // Both forks go at once, and a third is asked of the one that goes first.
    let orchestrator = &world.runtime.orchestrator;
    let (first, second) = (delete("first"), delete("second"));
    let late = fork("first", "late", at_run(&first_run));
    let (first, second, late) = join3(
        orchestrator.dispatch(&first),
        orchestrator.dispatch(&second),
        orchestrator.dispatch(&late),
    )
    .await;
    first.unwrap();
    second.unwrap();
    let refused = late.unwrap_err();
    assert_eq!(
        refused.cause().unwrap().to_string(),
        "Thread first was deleted."
    );
    assert_eq!(on_disk().await, [false; 3]);
}

// apps/server/src/orchestration-v2/runtimeLayer.test.ts:964
#[tokio::test]
async fn deletes_a_side_chat_with_its_parent_only_after_its_command_in_flight() {
    let world = World::new().await;
    world.dispatch(create("a", json!({}))).await;
    let side_chat = fork("a", "side", json!({"type": "latest_stable"}));
    world
        .dispatch(spread(&side_chat, json!({"sideChat": true})))
        .await;

    let orchestrator = &world.runtime.orchestrator;
    let update = on(
        "side",
        "thread.metadata.update",
        json!({"title": "Updated"}),
    );
    let delete = on("a", "thread.delete", json!({}));
    let busy = world
        .runtime
        .stores
        .thread_commands
        .with_lock("side".to_owned(), async {
            turns().await;
            let parent = world.projection("a").await;
            assert_eq!(parent["thread"]["deletedAt"], Value::Null);
        });
    let ((), updated, deleted) = join3(
        busy,
        orchestrator.dispatch(&update),
        orchestrator.dispatch(&delete),
    )
    .await;
    updated.unwrap();
    deleted.unwrap();
    let side_chat = world.projection("side").await;
    assert_eq!(side_chat["thread"]["title"], "Updated");
    assert!(!side_chat["thread"]["deletedAt"].is_null());
}
