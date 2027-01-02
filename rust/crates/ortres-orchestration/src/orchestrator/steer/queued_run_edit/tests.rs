#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use ortres_provider::provider_core::server_id_allocator::derive as ids;

use crate::orchestrator::prelude::*;
use crate::orchestrator::world::{World, claude, codex, create, message, on};

/// Thread `a` with a run that has started.
pub(in crate::orchestrator::steer) async fn busy() -> World {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    world.dispatch(&message("a", "1", json!({}))).await.unwrap();
    world
}

/// [`busy`] with a turn that the provider works on.
pub(in crate::orchestrator::steer) async fn working() -> World {
    let world = busy().await;
    world.attached("a", 1, json!({})).await;
    world.running("a", 1).await;
    world
}

/// Stores what a message `message:<id>` queued in thread `a` leaves behind, with other fields of
/// its run and of the message. Answers the run's id.
pub(in crate::orchestrator::steer) async fn queued(
    world: &World,
    id: &str,
    run: Value,
    message: Value,
) -> String {
    let projection = world.projection("a").await;
    let runs = list(&projection, "runs");
    let active = &runs[0];
    let ordinal = i64::try_from(runs.len()).unwrap() + 1;
    let waiting = runs.iter().filter(|run| run["status"] == "queued").count();
    let run_id = ids::run("a", ordinal);
    let now = world.iso();
    let message_id = format!("message:{id}");
    let of_run = |record: &Value, changes: Value| {
        let replaced = json!({"startedAt": null, "completedAt": null, "providerTurnId": null});
        spread(&spread(record, replaced), changes)
    };
    let first = |records: &str, id: &Value| {
        find(list(&projection, records), id.as_str())
            .unwrap()
            .clone()
    };
    let node_id = format!("node:{run_id}");
    let attempt_id = format!("attempt:{run_id}");
    let queued_run = json!({
        "id": run_id,
        "threadId": "a",
        "ordinal": ordinal,
        "providerInstanceId": active["providerInstanceId"],
        "modelSelection": active["modelSelection"],
        "providerThreadId": active["providerThreadId"],
        "userMessageId": message_id,
        "rootNodeId": node_id,
        "activeAttemptId": attempt_id,
        "status": "queued",
        "queuePosition": waiting + 1,
        "requestedAt": now,
        "startedAt": null,
        "completedAt": null,
        "checkpointId": null,
        "contextHandoffId": null,
    });
    let attempt = of_run(
        &first("attempts", &active["activeAttemptId"]),
        json!({"id": attempt_id, "runId": run_id, "rootNodeId": node_id, "status": "pending"}),
    );
    let node = of_run(
        &first("nodes", &active["rootNodeId"]),
        json!({"id": node_id, "runId": run_id, "rootNodeId": node_id, "status": "pending"}),
    );
    let queued_message = json!({
        "createdBy": "user",
        "creationSource": "web",
        "followsThreadSelection": true,
        "id": message_id,
        "threadId": "a",
        "runId": run_id,
        "nodeId": node_id,
        "role": "user",
        "text": format!("Text of {id}"),
        "attachments": [],
        "streaming": false,
        "createdAt": now,
        "updatedAt": now,
    });
    let events = [
        ("run.created", spread(&queued_run, run)),
        ("run-attempt.created", attempt),
        ("node.updated", node),
        ("message.updated", spread(&queued_message, message)),
    ];
    let events = events.into_iter().map(|(event_type, payload)| {
        json!({
            "type": event_type,
            "threadId": "a",
            "runId": run_id,
            "nodeId": node_id,
            "providerInstanceId": active["providerInstanceId"],
            "payload": payload,
        })
    });
    world.write(events.collect()).await;
    run_id
}

/// The record with this id in `records` of thread `a`.
pub(in crate::orchestrator::steer) async fn stored(
    world: &World,
    records: &str,
    id: &str,
) -> Value {
    let projection = world.projection("a").await;
    find(list(&projection, records), Some(id)).unwrap().clone()
}

/// Stores run `id` of thread `a` with other `fields`.
pub(in crate::orchestrator::steer) async fn change_run(world: &World, id: &str, fields: Value) {
    let run = stored(world, "runs", id).await;
    let event = json!({
        "type": "run.updated",
        "threadId": "a",
        "runId": id,
        "providerInstanceId": run["providerInstanceId"],
        "payload": spread(&run, fields),
    });
    world.write(vec![event]).await;
}

/// Stores thread `a` with other `fields`.
pub(in crate::orchestrator::steer) async fn change_thread(world: &World, fields: Value) {
    let event = json!({
        "type": "thread.metadata-updated",
        "threadId": "a",
        "payload": spread(&world.thread("a").await, fields),
    });
    world.write(vec![event]).await;
}

/// The error that `command` ends with. It must leave thread `a` and the outbox alone.
pub(in crate::orchestrator::steer) async fn refused(
    world: &World,
    command: &Value,
) -> OrchestratorError {
    let before = (world.projection("a").await, world.sequence("a").await);
    let refused = world.refused(command).await;
    let after = (world.projection("a").await, world.sequence("a").await);
    assert_eq!(after, before);
    assert_eq!(world.effects(command_id(command)).await.len(), 0);
    refused
}

pub(in crate::orchestrator::steer) fn cause(error: &OrchestratorError) -> String {
    error.cause().unwrap().to_string()
}

fn edit(name: &str, run_id: &str, fields: Value) -> Value {
    let command = json!({"commandId": format!("edit:{name}"), "runId": run_id});
    on("a", "queued-run.edit", spread(&command, fields))
}

fn image(id: &str) -> Value {
    json!({"type": "image", "id": id, "name": "a.png", "mimeType": "image/png", "sizeBytes": 128})
}

fn attachment_ids_of(message: &Value) -> Vec<&str> {
    super::attachment_ids(list(message, "attachments"))
}

#[tokio::test]
async fn edits_and_removes_queued_runs() {
    let world = busy().await;
    let run_id = queued(&world, "queued", json!({}), json!({})).await;
    let before = world.thread("a").await;
    let selection = json!({
        "instanceId": "codex",
        "model": "gpt-5.5",
        "options": [
            {"id": "reasoningEffort", "value": "medium"},
            {"id": "serviceTier", "value": "priority"},
        ],
    });
    let fields = json!({"text": "Updated queued text.", "modelSelection": selection});
    world
        .dispatch(&edit("model", &run_id, fields))
        .await
        .unwrap();
    let edited = stored(&world, "messages", "message:queued").await;
    assert_eq!(edited["text"], "Updated queued text.");
    assert_eq!(edited.get("followsThreadSelection"), None);
    let run = stored(&world, "runs", &run_id).await;
    assert_eq!(run["modelSelection"], selection);
    assert_eq!(
        world.thread("a").await["modelSelection"],
        before["modelSelection"]
    );
    let projection = world.projection("a").await;
    let mut items = list(&projection, "turnItems").iter();
    assert!(!items.any(|item| item["messageId"] == "message:queued"));

    let text = "Updated queued text with an attachment.";
    let all = json!([image("kept"), image("shared"), image("dropped")]);
    let add = edit("add", &run_id, json!({"text": text, "attachments": all}));
    world.dispatch(&add).await.unwrap();
    assert_eq!(world.effects("edit:add").await.len(), 0);
    let kept = json!({"text": text, "attachments": [image("kept")]});
    world.dispatch(&edit("drop", &run_id, kept)).await.unwrap();
    let edited = stored(&world, "messages", "message:queued").await;
    assert_eq!(attachment_ids_of(&edited), ["kept"]);
    let effects = world.effects("edit:drop").await;
    let requests: Vec<Value> = effects.iter().map(|effect| json!(effect.request)).collect();
    assert_eq!(
        requests,
        [json!({
            "type": "attachment.cleanup",
            "attachmentIds": ["shared", "dropped"],
            "skipReferenced": true,
        })]
    );

    let text_only = json!({"text": "Text-only edit keeps attachments."});
    world
        .dispatch(&edit("text", &run_id, text_only))
        .await
        .unwrap();
    let edited = stored(&world, "messages", "message:queued").await;
    assert_eq!(attachment_ids_of(&edited), ["kept"]);
    assert_eq!(world.effects("edit:text").await.len(), 0);
    let run = stored(&world, "runs", &run_id).await;
    assert_eq!(run["modelSelection"], selection);

    let empty = refused(&world, &edit("empty", &run_id, json!({"text": "   "}))).await;
    assert_eq!(empty.tag(), "OrchestratorCommandRejectedError");

    let cancel = |name: &str| {
        let fields = json!({"commandId": format!("cancel:{name}"), "runId": run_id});
        on("a", "queued-run.cancel", fields)
    };
    world.dispatch(&cancel("first")).await.unwrap();
    let projection = world.projection("a").await;
    for records in ["runs", "attempts", "nodes"] {
        let mut records = list(&projection, records).iter();
        let of_run = |record: &&Value| record["id"] == *run_id || record["runId"] == *run_id;
        assert_eq!(records.find(of_run).unwrap()["status"], "cancelled");
    }
    let mut visible = list(&projection, "visibleTurnItems").iter();
    assert!(!visible.any(|row| row["item"]["runId"] == *run_id));
    let again = refused(&world, &cancel("again")).await;
    assert_eq!(again.tag(), "OrchestratorDispatchError");
    let late = refused(&world, &edit("late", &run_id, json!({"text": "Late"}))).await;
    assert_eq!(cause(&late), format!("Run {run_id} is not queued."));
}

#[tokio::test]
async fn keeps_a_queued_guest_message_unchanged_when_the_owner_tries_to_edit_it() {
    let world = busy().await;
    let guest = json!({"guestMessageId": "guest", "name": "Sam", "text": "Why?"});
    let context = json!({"version": 1, "records": [], "guest": guest});
    let run_id = queued(&world, "queued", json!({}), json!({"context": context})).await;
    let fields = json!({"text": "My own words"});
    let refused = refused(&world, &edit("guest", &run_id, fields)).await;
    assert_eq!(
        cause(&refused),
        "A guest's message cannot be edited. Cancel it instead."
    );
    let message = stored(&world, "messages", "message:queued").await;
    assert_eq!(message["context"]["guest"]["text"], "Why?");
}

#[tokio::test]
async fn an_edit_cannot_make_the_words_a_guests() {
    let world = busy().await;
    let run_id = queued(&world, "queued", json!({}), json!({})).await;
    let guest = json!({"guestMessageId": "guest", "name": "Sam", "text": "Mine"});
    let context = json!({"version": 1, "records": [], "guest": guest});
    let fields = json!({"text": "Mine", "context": context});
    world
        .dispatch(&edit("guest", &run_id, fields))
        .await
        .unwrap();
    let message = stored(&world, "messages", "message:queued").await;
    assert_eq!(message["text"], "Mine");
    assert_eq!(message["context"].get("guest"), None);
}

/// Bound scheduled tasks send without a model of their own, so the thread's counts.
#[tokio::test]
async fn checks_an_edited_scheduled_goal_against_the_threads_current_provider() {
    let world = busy().await;
    let scheduled = json!({"scheduledTaskId": "task:scheduled", "text": "scheduled"});
    let run_id = queued(&world, "queued", json!({}), scheduled).await;
    let selection = json!({"modelSelection": claude(), "providerInstanceId": "claude"});
    change_thread(&world, selection).await;
    let pause = edit("goal", &run_id, json!({"text": "/goal pause"}));
    let refused = refused(&world, &pause).await;
    assert!(cause(&refused).contains("Claude goals cannot be paused or resumed"));
    let message = stored(&world, "messages", "message:queued").await;
    assert_eq!(message["text"], "scheduled");
}

#[tokio::test]
async fn turns_down_a_provider_command_asked_for_a_result() {
    let world = busy().await;
    let schema = json!({"outputSchema": {"type": "object"}});
    let run_id = queued(&world, "queued", schema, json!({})).await;
    let goal = json!({"text": "/goal Review the changes"});
    let refused = refused(&world, &edit("goal", &run_id, goal)).await;
    assert!(cause(&refused).contains("cannot be asked for a result"));
    let prompt = json!({"text": "Return a verdict, briefly."});
    world
        .dispatch(&edit("prompt", &run_id, prompt))
        .await
        .unwrap();
}

/// The edit of a message that another provider sends next; its start is not ported here.
#[tokio::test]
async fn starts_an_edited_queued_run_on_the_provider_and_model_it_was_edited_to() {
    let world = busy().await;
    let run_id = queued(&world, "queued", json!({}), json!({})).await;
    let other_id = queued(&world, "next", json!({}), json!({})).await;
    let selection = spread(
        &claude(),
        json!({"options": [{"id": "fastMode", "value": true}]}),
    );
    let fields = json!({"text": "Edited", "modelSelection": selection});
    world
        .dispatch(&edit("provider", &run_id, fields))
        .await
        .unwrap();
    let run = stored(&world, "runs", &run_id).await;
    assert_eq!(run["modelSelection"], selection);
    assert_eq!(run["providerInstanceId"], "claude");
    assert_eq!(run["queuePosition"], 1);
    let other = stored(&world, "runs", &other_id).await;
    assert_eq!(other["modelSelection"], codex());
}

/// The edited steer of this case, whose delivery is not ported here.
#[tokio::test]
async fn delivers_a_deferred_steer_for_a_run_that_is_preparing() {
    let world = busy().await;
    let target_id = world.run("a", 1).await["id"].clone();
    let parked = json!({"steerWhenReadyRunId": target_id});
    let run_id = queued(&world, "steer", parked, json!({})).await;
    let kept = edit("text", &run_id, json!({"text": "edit this steer"}));
    world.dispatch(&kept).await.unwrap();
    let run = stored(&world, "runs", &run_id).await;
    assert_eq!(run["steerWhenReadyRunId"], target_id);

    let selection = json!({"instanceId": "codex", "model": "gpt-5.5"});
    let fields = json!({"text": "/compact", "modelSelection": selection});
    world
        .dispatch(&edit("compact", &run_id, fields))
        .await
        .unwrap();
    let compact = stored(&world, "runs", &run_id).await;
    assert_eq!(compact.get("steerWhenReadyRunId"), None);
    assert_eq!(compact["modelSelection"], selection);
    assert_eq!(compact["queuePosition"], run["queuePosition"]);
}

/// The edit of the parked steer; `queued_message_promote_to_steer` has the promotion.
#[tokio::test]
async fn queues_a_limited_callers_steer_into_a_turn_that_is_not_running_yet() {
    let world = busy().await;
    let target_id = world.run("a", 1).await["id"].clone();
    let limited =
        |runtime_mode: &str| json!({"runtimeMode": runtime_mode, "interactionMode": "default"});
    let parked = json!({"steerWhenReadyRunId": target_id});
    let run_id = queued(&world, "parked", parked, json!({})).await;
    let full = edit("full", &run_id, json!({"text": "rewritten"}));
    let full_access = limited("full-access");
    world.dispatch_limited(&full_access, &full).await.unwrap();
    let run = stored(&world, "runs", &run_id).await;
    assert_eq!(run["steerWhenReadyRunId"], target_id);

    change_thread(&world, json!({"runtimeMode": "approval-required"})).await;
    let lowered = edit("lowered", &run_id, json!({"text": "rewritten again"}));
    let supervised = limited("approval-required");
    world.dispatch_limited(&supervised, &lowered).await.unwrap();
    let run = stored(&world, "runs", &run_id).await;
    assert_eq!(run.get("steerWhenReadyRunId"), None);
    assert_eq!(run["status"], "queued");
}

/// A requeued message already has its row in the timeline.
#[tokio::test]
async fn an_edit_changes_the_row_of_a_message_that_was_sent_before() {
    let world = busy().await;
    let run_id = queued(&world, "queued", json!({}), json!({})).await;
    let fields = json!({
        "messageId": "message:queued",
        "inputIntent": "turn_start",
        "text": "Before",
        "attachments": [],
        "createdBy": "user",
        "creationSource": "web",
    });
    world.item("a", 1, "user_message", fields).await;
    let fields = json!({"text": "After", "attachments": [image("new")]});
    world.dispatch(&edit("row", &run_id, fields)).await.unwrap();
    let item = stored(&world, "turnItems", "item:a:user_message").await;
    assert_eq!(item["text"], "After");
    assert_eq!(attachment_ids_of(&item), ["new"]);
}

#[tokio::test]
async fn automatic_messages_and_messages_that_are_gone_cannot_be_edited() {
    let world = busy().await;
    let notification = json!({
        "source": {"kind": "background_task"},
        "outcome": "updated",
        "summary": "Background activity updated",
    });
    let run_id = queued(
        &world,
        "wake",
        json!({}),
        json!({"notification": notification}),
    )
    .await;
    let fields = json!({"text": "Mine"});
    let automatic = refused(&world, &edit("wake", &run_id, fields.clone())).await;
    assert_eq!(
        cause(&automatic),
        "Automatic completion deliveries cannot be edited."
    );
    let lost = json!({"userMessageId": "message:gone"});
    let run_id = queued(&world, "lost", lost, json!({})).await;
    let missing = refused(&world, &edit("lost", &run_id, fields)).await;
    assert_eq!(
        cause(&missing),
        format!("Queued run {run_id} has no user message.")
    );
}

#[tokio::test]
async fn queue_commands_read_only_the_queued_runs_messages() {
    use crate::orchestrator::closure::command_read_filters;
    use ortres_store::thread_records::ProjectionRecordField;

    let world = busy().await;
    let active_id = world.run("a", 1).await["id"].as_str().unwrap().to_owned();
    let run_id = queued(&world, "queued", json!({}), json!({})).await;
    let second = queued(&world, "second", json!({}), json!({})).await;

    let check = |command_type: &str, expected_run_ids: &[&str], expected_message_ids: &[&str]| {
        let reads = command_read_filters(command_type);
        assert!(!reads.is_empty(), "{command_type} read nothing");
        for (fields, filter) in reads {
            if fields.contains(&ProjectionRecordField::Messages) {
                let bounded = filter.message_run_ids.is_some() || filter.message_ids.is_some();
                assert!(bounded, "{command_type} read every user message");
                if let Some(runs) = &filter.message_run_ids {
                    for run in runs {
                        assert!(
                            expected_run_ids.contains(&run.as_str()),
                            "{command_type}: {run}"
                        );
                    }
                }
                if let Some(ids) = &filter.message_ids {
                    for id in ids {
                        assert!(
                            expected_message_ids.contains(&id.as_str()),
                            "{command_type}: {id}"
                        );
                    }
                }
            }
        }
    };

    world
        .dispatch(&edit("bounded", &run_id, json!({"text": "Tight."})))
        .await
        .unwrap();
    check("queued-run.edit", &[&run_id], &["message:queued"]);

    world
        .dispatch(&on(
            "a",
            "queued-run.reorder",
            json!({"commandId": "reorder:bounded", "runId": &second, "beforeRunId": &run_id}),
        ))
        .await
        .unwrap();
    check(
        "queued-run.reorder",
        &[],
        &["message:queued", "message:second"],
    );

    world
        .dispatch(&on(
            "a",
            "queued-message.promote-to-steer",
            json!({
                "commandId": "promote:bounded",
                "queuedRunId": &run_id,
                "targetRunId": &active_id,
            }),
        ))
        .await
        .unwrap();
    check(
        "queued-message.promote-to-steer",
        &[&run_id, &active_id],
        &["message:queued", "message:1"],
    );
}
