#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};

use crate::orchestrator::helpers::spread;
use crate::orchestrator::world::{World, create, message, on};

fn update(command_id: &str, fields: Value) -> Value {
    let command = on("a", "thread.metadata.update", fields);
    spread(&command, json!({"commandId": command_id}))
}

/// "keeps a thread's agent profile until metadata clears it".
#[tokio::test]
async fn keeps_the_agent_profile_until_it_is_cleared() {
    let world = World::new().await;
    let profiled = json!({"agentProfileId": "reviewer"});
    world.dispatch(&create("a", profiled)).await.unwrap();

    let rename = update("rename", json!({"title": "Renamed"}));
    world.dispatch(&rename).await.unwrap();
    assert_eq!(world.thread("a").await["agentProfileId"], "reviewer");

    let clear = update("clear", json!({"agentProfileId": null}));
    world.dispatch(&clear).await.unwrap();
    assert!(world.thread("a").await.get("agentProfileId").is_none());
}

/// "arms and clears the regeneration marker through metadata commands".
#[tokio::test]
async fn arms_and_clears_the_title_regeneration_marker() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    let arm = |id: &str| update(id, json!({"regenerateTitle": true}));

    world.dispatch(&arm("first")).await.unwrap();
    let armed = world.thread("a").await;
    assert_eq!(armed["titleRegeneration"]["requestId"], "first");
    let effects: Vec<Value> = world
        .effects("first")
        .await
        .iter()
        .map(|effect| serde_json::to_value(&effect.request).unwrap())
        .collect();
    let generate = json!({"type": "thread-title.generate", "kind": {"type": "regenerate"}});
    assert_eq!(effects, [generate]);

    let abandon = update("abandon", json!({"regenerateTitle": false}));
    world.dispatch(&abandon).await.unwrap();
    assert!(world.thread("a").await["titleRegeneration"].is_null());

    world.dispatch(&arm("second")).await.unwrap();
    let rename = update("rename", json!({"title": "Manual title"}));
    world.dispatch(&rename).await.unwrap();
    let renamed = world.thread("a").await;
    assert_eq!(renamed["title"], "Manual title");
    assert!(renamed["titleRegeneration"].is_null());
}

/// "dispatches metadata, queue resume and request controls without hydrating unrelated history",
/// without the answer to and dismissal of a question, which are not ported yet.
#[tokio::test]
async fn controls_a_thread_whose_history_cannot_be_read() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    for enabled in [false, true] {
        let fields = json!({"commandId": format!("auto-settle-{enabled}"), "enabled": enabled});
        let set = on("a", "thread.auto-settle.set", fields);
        world.dispatch(&set).await.unwrap();
        assert_eq!(
            world.thread("a").await["autoSettleDisabledAt"].is_null(),
            enabled
        );
        let shell = world.shell("a").await.unwrap();
        assert_eq!(shell["autoSettleDisabledAt"].is_null(), enabled);
    }
    let now = world.iso();
    let broken = r#"'{"obsolete":true}'"#;
    world
        .sql(&format!(
            "INSERT INTO orchestration_v2_projection_messages
             (message_id, thread_id, run_id, node_id, role, streaming, created_at, updated_at,
              payload_json)
             VALUES ('obsolete', 'a', NULL, NULL, 'assistant', 0, '{now}', '{now}', {broken})"
        ))
        .await;
    for (command_type, fields) in [
        ("queue.resume", json!({})),
        ("thread.metadata.update", json!({"title": "After"})),
        (
            "thread.runtime-mode.set",
            json!({"runtimeMode": "approval-required"}),
        ),
        (
            "thread.model-selection.set",
            json!({"modelSelection": {"instanceId": "codex", "model": "gpt-6"}}),
        ),
    ] {
        world
            .dispatch(&on("a", command_type, fields))
            .await
            .unwrap();
    }
    let workspace = update("workspace", json!({"worktreePath": "/new-repo"}));
    world.dispatch(&workspace).await.unwrap();
    // The whole projection cannot be read, so the thread row is read alone.
    let row = async || {
        let rows = world
            .rows("SELECT payload_json FROM orchestration_v2_projection_threads WHERE thread_id = 'a'")
            .await;
        serde_json::from_str::<serde_json::Value>(&rows[0]).unwrap()
    };
    let thread = row().await;
    assert_eq!(thread["title"], "After");
    assert_eq!(thread["modelSelection"]["model"], "gpt-6");
    assert_eq!(thread["runtimeMode"], "approval-required");

    for statements in [
        format!(
            "INSERT INTO orchestration_v2_projection_turn_items
             (turn_item_id, thread_id, run_id, node_id, provider_thread_id, provider_turn_id,
              type, status, ordinal, updated_at, payload_json)
             VALUES ('obsolete-output', 'a', NULL, NULL, NULL, NULL,
              'command_execution', 'completed', 900, '{now}', {broken})"
        ),
        format!(
            "INSERT INTO orchestration_v2_projection_plans
             (plan_id, thread_id, run_id, node_id, kind, status, payload_json)
             VALUES ('obsolete-plan', 'a', NULL, 'old-node', 'proposed', 'completed', {broken})"
        ),
        format!(
            "INSERT INTO orchestration_v2_projection_context_handoffs
             (context_handoff_id, thread_id, target_run_id, to_provider_thread_id, strategy,
              status, updated_at, payload_json)
             VALUES ('obsolete-handoff', 'a', 'old-run', 'old-provider-thread',
              'full_thread_summary', 'ready', '{now}', {broken})"
        ),
    ] {
        world.sql(&statements).await;
    }
    for status in [
        "resolved_native",
        "resolved_portable",
        "failed",
        "consumed",
        "superseded",
    ] {
        world
            .sql(&format!(
                "INSERT INTO orchestration_v2_projection_context_transfers
                 (context_transfer_id, source_thread_id, target_thread_id, target_run_id,
                  type, status, updated_at, payload_json)
                 VALUES ('obsolete-transfer:{status}', 'old-source', 'a', NULL,
                  'merge_back', '{status}', '{now}', {broken})"
            ))
            .await;
    }
    // A delegated task that ended and handed its result over.
    for statements in [
        format!(
            "INSERT INTO orchestration_v2_projection_subagents
             (subagent_id, thread_id, run_id, parent_node_id, provider, provider_thread_id,
              child_thread_id, origin, status, updated_at, payload_json,
              completion_delivery_state)
             VALUES ('obsolete-task', 'a', 'old-run', 'old-node', 'codex', 'obsolete-task-thread',
              'old-child', 'app_owned', 'completed', '{now}', {broken}, 'delivered')"
        ),
        format!(
            "INSERT INTO orchestration_v2_projection_nodes
             (node_id, thread_id, run_id, root_node_id, kind, status, payload_json)
             VALUES ('obsolete-task', 'a', 'old-run', 'old-node', 'subagent', 'completed',
              {broken})"
        ),
        format!(
            "INSERT INTO orchestration_v2_projection_provider_threads
             (provider_thread_id, thread_id, provider, status, updated_at, payload_json)
             VALUES ('obsolete-task-thread', 'old-child', 'codex', 'idle', '{now}', {broken})"
        ),
    ] {
        world.sql(&statements).await;
    }
    let fields = json!({
        "type": "message.dispatch",
        "commandId": "with-old-history",
        "threadId": "a",
        "messageId": "fresh-input",
        "text": "Continue",
        "attachments": [],
        "dispatchMode": {"type": "defer_start"},
        "createdBy": "user",
        "creationSource": "web",
    });
    world.dispatch(&fields).await.unwrap();
    let ordinals = world
        .rows(
            "SELECT CAST(ordinal AS TEXT) FROM orchestration_v2_projection_turn_items
             WHERE thread_id = 'a' AND type = 'user_message' ORDER BY ordinal DESC LIMIT 1",
        )
        .await;
    assert!(ordinals[0].parse::<i64>().unwrap() > 900);
    // Deletion reads transfer history separately to find side chats, and archiving reads every
    // task of the thread to stop the ones still running.
    for statement in [
        "DELETE FROM orchestration_v2_projection_context_transfers WHERE target_thread_id = 'a'",
        "DELETE FROM orchestration_v2_projection_subagents WHERE subagent_id = 'obsolete-task'",
        "DELETE FROM orchestration_v2_projection_nodes WHERE node_id = 'obsolete-task'",
        "DELETE FROM orchestration_v2_projection_provider_threads
         WHERE provider_thread_id = 'obsolete-task-thread'",
    ] {
        world.sql(statement).await;
    }
    world
        .dispatch(&on("a", "thread.archive", json!({})))
        .await
        .unwrap();
    world
        .dispatch(&on("a", "thread.delete", json!({})))
        .await
        .unwrap();
    assert!(row().await["deletedAt"].is_string());
}

#[tokio::test]
async fn detaches_a_session_that_cannot_change_the_runtime_mode() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    world.dispatch(&message("a", "1", json!({}))).await.unwrap();
    let session_id = world.attached("a", 1, json!({})).await;
    let mut session = world.projection("a").await["providerSessions"][0].clone();
    session["capabilities"]["sessions"]["supportsRuntimeModeSwitchInSession"] = json!(false);
    let event = json!({
        "type": "provider-session.updated",
        "threadId": "a",
        "driver": session["driver"],
        "providerInstanceId": session["providerInstanceId"],
        "payload": session,
    });
    world.write(vec![event]).await;

    let fields = json!({"runtimeMode": "approval-required"});
    let change = on("a", "thread.runtime-mode.set", fields);
    world.dispatch(&change).await.unwrap();

    let effects = world.effects("thread.runtime-mode.set:a").await;
    let effects = serde_json::to_string(&effects).unwrap();
    assert!(effects.contains("Runtime mode changed."), "{effects}");
    assert!(effects.contains(&session_id), "{effects}");
}
