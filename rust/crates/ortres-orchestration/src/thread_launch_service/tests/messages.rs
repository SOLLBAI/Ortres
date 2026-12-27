//! The first message of a launch, and the messages sent to its thread afterwards.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ortres_provider::provider_core::server_id_allocator::derive;
use serde_json::{Value, json};
use tokio::sync::{Notify, Semaphore};

use super::fixture::{Harness, Options, PROJECT, hangs, input, send_input, worktree};
use crate::orchestrator::OutputSchemas;
use crate::orchestrator::prelude::{list, text};
use crate::orchestrator::world::{claude, codex, create};
use crate::run_output::OutputRejection;
use crate::thread_launch_service::*;
use crate::thread_management_service::{
    SendDelivery, ThreadManagementFailure, ThreadManagementSendMode as Mode,
};

/// The outbox effects of a command, as they are stored.
async fn requests(harness: &Harness, command_id: &str) -> Vec<Value> {
    let effects = harness.world.effects(command_id).await;
    effects
        .iter()
        .map(|effect| serde_json::to_value(&effect.request).unwrap())
        .collect()
}

async fn title_requests(harness: &Harness, command_id: &str) -> Vec<Value> {
    let mut requests = requests(harness, command_id).await;
    requests.retain(|request| request["type"] == "thread-title.generate");
    requests
}

fn row<'a>(projection: &'a Value, field: &str, id: &Value) -> Option<&'a Value> {
    list(projection, field).iter().find(|row| row["id"] == *id)
}

/// A launch whose first message waits for its worktree, which `run_setup` holds for ever.
async fn launched_and_held(command: &str, thread: &str, message: &str) -> (Harness, String) {
    let harness = Harness::with(Options {
        run_setup: Box::new(|_| hangs()),
        ..Options::default()
    })
    .await;
    let launch = ThreadLaunchInput {
        workspace_strategy: worktree("main", None),
        ..input(command, thread, Some(message))
    };
    let launched = harness.launch(launch).await.unwrap();
    let thread_id = launched.thread_id;
    (harness, thread_id)
}

#[tokio::test]
async fn leaves_delegated_tasks_and_workflow_agent_steps_out_of_the_top_level_list() {
    let harness = Harness::new().await;
    let top = input("command:top-level", "thread:top-level", None);
    harness.launch(top).await.unwrap();
    let delegated = ThreadLaunchInput {
        created_by: "agent".to_owned(),
        creation_source: "mcp".to_owned(),
        link_origin: Some(json!({"sessionId": "mcp-session:linked", "label": "Linked laptop"})),
        delegated_from: Some(json!({
            "environmentId": "environment:linked",
            "threadId": "thread:remote-parent",
            "title": "Remote parent",
        })),
        ..input("command:delegated", "thread:delegated", None)
    };
    let delegated = harness.launch(delegated).await.unwrap();
    let workflow_step = ThreadLaunchInput {
        created_by: "system".to_owned(),
        creation_source: "server".to_owned(),
        workflow_run: Some(json!({
            "environmentId": "environment:local",
            "runId": "run:1",
            "workflow": "review",
            "step": "agent",
        })),
        ..input("command:workflow-step", "thread:workflow-step", None)
    };
    let workflow_step = harness.launch(workflow_step).await.unwrap();
    let listed = harness.threads.list_project_threads(Some(PROJECT), false);
    let listed = listed.await.unwrap();
    let listed: Vec<&str> = listed.iter().map(|thread| thread.id.as_str()).collect();
    assert_eq!(listed, ["thread:top-level"]);
    let all = harness.threads.list_project_threads(Some(PROJECT), true);
    let all = all.await.unwrap();
    for id in [&delegated.thread_id, &workflow_step.thread_id] {
        assert!(all.iter().any(|thread| thread.id == *id), "{id}");
    }
}

#[tokio::test]
async fn retains_automation_and_sender_attribution_while_a_message_waits_in_the_queue() {
    let (harness, thread_id) = launched_and_held(
        "command:automation:queue",
        "thread:automation:queue",
        "First message",
    )
    .await;
    let (task, sender) = ("scheduled-task:queued", "thread:agent-sender");
    let mut send = send_input(
        "command:automation:queued",
        &thread_id,
        "message:automation:queued",
        "Run the audit",
        Mode::Queue,
    );
    send.scheduled_task_id = Some(task.to_owned());
    send.sender_thread_id = Some(sender.to_owned());
    send.created_by = "agent".to_owned();
    send.creation_source = "mcp".to_owned();
    let queued = harness.world.ends(harness.threads.send_to_thread(&send));
    let queued = queued.await.unwrap();
    assert_eq!(queued.delivery, SendDelivery::Queued);
    let projection = harness.world.projection(&thread_id).await;
    let message = row(&projection, "messages", &queued.message["id"]).unwrap();
    assert_eq!(message["scheduledTaskId"], json!(task));
    assert_eq!(message["senderThreadId"], json!(sender));
    assert_eq!(message["text"], json!("Run the audit"));
    // A fresh send queues instead of steering, so it needs no steerable run.
    let mut fresh = send_input(
        "command:automation:queued-fresh",
        &thread_id,
        "message:automation:queued-fresh",
        "Start over",
        Mode::Steer,
    );
    fresh.fresh_context = true;
    fresh.created_by = "agent".to_owned();
    fresh.creation_source = "mcp".to_owned();
    let fresh = harness.world.ends(harness.threads.send_to_thread(&fresh));
    let fresh = fresh.await.unwrap();
    assert_eq!(fresh.delivery, SendDelivery::Queued);
    assert_eq!(fresh.run["freshContext"], json!(true));
}

/// The checker of the schema of these tests, which the world's own does not know `enum` of.
struct VerdictSchemas;

impl OutputSchemas for VerdictSchemas {
    fn compile(&self, schema: &Value) -> bool {
        schema.get("$ref").is_none()
    }

    fn check_output(&self, _schema: &Value, json: &str) -> Result<Value, OutputRejection> {
        let rejected = |problem: &str, cause: Option<&str>| OutputRejection {
            problem: problem.to_owned(),
            cause: cause.map(Into::into),
        };
        let value: Value = serde_json::from_str(json)
            .map_err(|_| rejected("`json` is not valid JSON text.", None))?;
        match value["verdict"].as_str() {
            Some("merge" | "fix-first") => Ok(value),
            _ => Err(rejected(
                "The result does not match the schema.",
                Some("/verdict must be equal to one of the allowed values"),
            )),
        }
    }
}

#[tokio::test]
async fn a_run_asked_for_a_result_stores_what_its_agent_submits_once_it_fits_the_schema() {
    let output_schema = json!({
        "type": "object",
        "properties": {"verdict": {"enum": ["merge", "fix-first"]}},
        "required": ["verdict"],
    });
    let harness = Harness::with(Options {
        run_setup: Box::new(|_| hangs()),
        output_schemas: Arc::new(VerdictSchemas),
        ..Options::default()
    })
    .await;
    let mut launch = ThreadLaunchInput {
        workspace_strategy: worktree("main", None),
        ..input("command:output:launch", "thread:output", Some("Review it"))
    };
    let message = launch.initial_message.as_mut().unwrap();
    message.output_schema = Some(output_schema.clone());
    let thread_id = harness.launch(launch).await.unwrap().thread_id;
    let submit = |command: &'static str, json: &'static str| {
        let submitted = harness.threads.submit_run_output(&thread_id, command, json);
        harness.world.ends(submitted)
    };

    let rejected = submit("command:output:bad", r#"{"verdict":"maybe"}"#).await;
    let ThreadManagementFailure::Management(rejected) = rejected.unwrap_err() else {
        panic!("expected ThreadManagementRunOutputRejectedError");
    };
    assert_eq!(rejected.tag(), "ThreadManagementRunOutputRejectedError");
    // What did not fit is kept as the cause, for the agent that wrote it and nobody's logs.
    assert_eq!(
        rejected.to_string(),
        "The result does not match the schema."
    );
    let cause = rejected.cause().unwrap().to_string();
    assert!(cause.contains("verdict"), "{cause}");
    let unparsed = submit("command:output:text", "merge").await.unwrap_err();
    let unparsed = unparsed.to_string();
    assert!(unparsed.contains("not valid JSON"), "{unparsed}");

    let accepted = submit(
        "command:output:good",
        r#"{"verdict":"merge","note":"kept"}"#,
    )
    .await;
    let accepted = accepted.unwrap();
    let projection = harness.world.projection(&thread_id).await;
    let stored = row(&projection, "runs", &json!(accepted)).unwrap();
    assert_eq!(stored["outputSchema"], output_schema);
    // Kept as submitted, including what the schema does not name.
    assert_eq!(
        stored["output"]["value"],
        json!({"verdict": "merge", "note": "kept"})
    );

    // Asking for a result never joins the running turn, and a plain turn has nothing to submit to.
    let mut next = send_input(
        "command:output:next",
        &thread_id,
        "message:output:next",
        "Review it again",
        Mode::Steer,
    );
    next.output_schema = Some(output_schema.clone());
    next.created_by = "agent".to_owned();
    next.creation_source = "mcp".to_owned();
    let next = harness.world.ends(harness.threads.send_to_thread(&next));
    let next = next.await.unwrap();
    assert_eq!(next.delivery, SendDelivery::Queued);
    assert_eq!(next.run["outputSchema"], output_schema);
    assert_eq!(next.run.get("output"), None);
    let mut unusable = send_input(
        "command:output:unusable",
        &thread_id,
        "message:output:unusable",
        "Review it again",
        Mode::Queue,
    );
    unusable.output_schema = Some(json!({"$ref": "#/$defs/Missing"}));
    unusable.created_by = "agent".to_owned();
    unusable.creation_source = "mcp".to_owned();
    let unusable = harness
        .world
        .ends(harness.threads.send_to_thread(&unusable));
    assert!(unusable.await.is_err());
}

#[tokio::test]
async fn a_run_that_was_not_asked_for_a_result_rejects_a_submission() {
    let (harness, thread_id) =
        launched_and_held("command:no-output:launch", "thread:no-output", "Just talk").await;
    let submitted = harness
        .threads
        .submit_run_output(&thread_id, "command:no-output:submit", "{}");
    let rejected = harness.world.ends(submitted).await.unwrap_err().to_string();
    assert!(rejected.contains("not asked for a result"), "{rejected}");
}

#[tokio::test]
async fn provisions_independent_launches_concurrently_instead_of_behind_a_global_semaphore() {
    let setup_count = Arc::new(AtomicUsize::new(0));
    let both_entered = Arc::new(Notify::new());
    let allow_setup = Arc::new(Semaphore::new(0));
    let harness = Harness::with(Options {
        run_setup: Box::new({
            let setup_count = Arc::clone(&setup_count);
            let both_entered = Arc::clone(&both_entered);
            let allow_setup = Arc::clone(&allow_setup);
            move |_| {
                if setup_count.fetch_add(1, Ordering::SeqCst) == 1 {
                    both_entered.notify_one();
                }
                let allow_setup = Arc::clone(&allow_setup);
                Box::pin(async move {
                    allow_setup.acquire().await.unwrap().forget();
                    Ok(None)
                })
            }
        }),
        ..Options::default()
    })
    .await;
    let launch = |command: &str, message: &str| {
        let thread = command.replace("command:", "thread:");
        harness.launch(ThreadLaunchInput {
            workspace_strategy: worktree("main", None),
            ..input(command, &thread, Some(message))
        })
    };
    let (first, second) = futures::future::join(
        launch("command:launch:concurrent-a", "First"),
        launch("command:launch:concurrent-b", "Second"),
    )
    .await;
    for result in [first, second] {
        let projection = result.unwrap().projection;
        assert_eq!(projection["runs"][0]["status"], json!("preparing"));
    }
    harness.world.ends(both_entered.notified()).await;
    assert_eq!(setup_count.load(Ordering::SeqCst), 2);
    allow_setup.add_permits(2);
}

#[tokio::test]
async fn uses_the_first_conversation_message_for_a_title_after_compact() {
    let native_command = " /COMPACT ";
    let harness = Harness::new().await;
    let launch = ThreadLaunchInput {
        generate_title: true,
        ..input(
            "compact-title",
            "compact-title-thread",
            Some(native_command),
        )
    };
    let launched = harness.launch(launch).await.unwrap();
    let thread = harness.thread(&launched.thread_id).await;
    assert_eq!(thread.get("titleRegeneration"), None);
    assert_eq!(thread.get("lastVisitedAt"), Some(&Value::Null));
    assert!(title_requests(&harness, "compact-title").await.is_empty());
    let command_id = "compact-title-conversation";
    let message_id = "compact-title-conversation-message";
    harness
        .dispatch(&json!({
            "type": "message.dispatch",
            "commandId": command_id,
            "threadId": launched.thread_id,
            "messageId": message_id,
            "createdBy": "user",
            "creationSource": "web",
            "text": "Fix the failing parser",
            "attachments": [],
            "dispatchMode": {"type": "defer_start"},
        }))
        .await;
    let thread = harness.thread(&launched.thread_id).await;
    assert_eq!(thread["titleRegeneration"]["requestId"], json!(command_id));
    assert_eq!(
        title_requests(&harness, command_id).await,
        [json!({
            "type": "thread-title.generate",
            "kind": {"type": "initial", "messageId": message_id},
        })]
    );
}

#[tokio::test]
async fn keeps_native_maintenance_commands_out_of_steering_and_restart_messages() {
    let harness = Harness::new().await;
    for (name, first, next, mode) in [
        (
            "compact-steer",
            "Fix the parser",
            " /COMPACT ",
            "steer_active",
        ),
        (
            "compact-restart",
            "Fix the parser",
            "/compact",
            "restart_active",
        ),
        ("logout-steer", "Fix the parser", "/logout", "steer_active"),
        (
            "logout-restart",
            "Fix the parser",
            "/logout",
            "restart_active",
        ),
        (
            "steer-logout",
            "/logout",
            "Continue with the parser",
            "steer_active",
        ),
        (
            "steer-compaction",
            "/compact",
            "Continue with the parser",
            "steer_active",
        ),
    ] {
        let launch = input(&format!("{name}:launch"), name, Some(first));
        let launched = harness.launch(launch).await.unwrap();
        let before = harness.world.projection(&launched.thread_id).await;
        let target_run = list(&before, "runs")
            .first()
            .expect("Launch must create a run");
        let command_id = format!("{name}:message");
        let command = json!({
            "type": "message.dispatch",
            "commandId": command_id,
            "threadId": launched.thread_id,
            "messageId": format!("{name}:message"),
            "createdBy": "user",
            "creationSource": "web",
            "text": next,
            "attachments": [],
            "dispatchMode": {"type": mode, "targetRunId": target_run["id"]},
        });
        let dispatched = harness.world.ends(harness.threads.dispatch(&command)).await;
        if mode == "steer_active" {
            dispatched.unwrap();
            let projection = harness.world.projection(&launched.thread_id).await;
            let queued = &projection["runs"][1];
            assert_eq!(queued["status"], json!("queued"), "{name}");
            assert_eq!(queued["userMessageId"], json!(command_id), "{name}");
            continue;
        }
        let Err(ThreadManagementFailure::Orchestrator(failure)) = dispatched else {
            panic!("{name}: {dispatched:?}");
        };
        let cause = failure.cause().unwrap().to_string().to_lowercase();
        let expected = if name.contains("logout") {
            "sign"
        } else {
            "context compaction"
        };
        assert!(cause.contains(expected), "{name}: {cause}");
        let after = harness.world.projection(&launched.thread_id).await;
        assert_eq!(after["messages"], before["messages"], "{name}");
        assert_eq!(
            after["thread"].get("titleRegeneration"),
            before["thread"].get("titleRegeneration"),
            "{name}"
        );
        assert!(requests(&harness, &command_id).await.is_empty(), "{name}");
    }
}

/// Without the two runs of `ThreadTitleRegeneration.execute`.
#[tokio::test]
async fn arms_durable_title_generation_after_accepting_the_first_message() {
    let harness = Harness::new().await;
    let generation_command_id = "command:launch:title-generation";
    let launch = ThreadLaunchInput {
        title: "Generate my title".to_owned(),
        generate_title: true,
        ..input(
            generation_command_id,
            "thread:launch:title-generation",
            Some("Generate my title"),
        )
    };
    let thread_id = harness.launch(launch).await.unwrap().thread_id;

    let thread = harness.thread(&thread_id).await;
    assert_eq!(thread["title"], json!("Generate my title"));
    assert_eq!(
        thread["titleRegeneration"]["requestId"],
        json!(generation_command_id)
    );
    assert_eq!(
        requests(&harness, generation_command_id).await,
        [json!({
            "type": "thread-title.generate",
            "kind": {"type": "initial", "messageId": "Generate my title:id"},
        })]
    );

    let manual_request_id = "command:title-generation:manual";
    harness
        .dispatch(&json!({
            "type": "thread.metadata.update",
            "commandId": manual_request_id,
            "threadId": thread_id,
            "regenerateTitle": true,
        }))
        .await;
    assert_eq!(
        requests(&harness, manual_request_id).await,
        [json!({"type": "thread-title.generate", "kind": {"type": "regenerate"}})]
    );

    harness
        .dispatch(&json!({
            "type": "thread.metadata.update",
            "commandId": "command:title-generation:user-rename",
            "threadId": thread_id,
            "title": "Keep my title",
        }))
        .await;
    let renamed = harness.thread(&thread_id).await;
    harness.advance(1000).await;
    harness
        .dispatch(&json!({
            "type": "thread.title.regeneration.complete",
            "commandId": "command:title-generation:stale-completion",
            "threadId": thread_id,
            "requestId": generation_command_id,
            "title": "Stale generated title",
        }))
        .await;
    let after_stale_completion = harness.thread(&thread_id).await;
    assert_eq!(after_stale_completion["title"], json!("Keep my title"));
    assert_eq!(after_stale_completion["updatedAt"], renamed["updatedAt"]);
}

#[tokio::test]
async fn a_rejected_initial_message_leaves_no_title_change_and_no_new_thread() {
    let harness = Harness::with(Options {
        settings: json!({
            "providerInstances": {
                "codex": {"driver": "codex", "enabled": true},
                "claude": {"driver": "claudeAgent", "enabled": true},
            },
        }),
        ..Options::default()
    })
    .await;
    let thread_id = "thread:launch:reused-title-failure";
    let original = json!({
        "commandId": "command:launch:reused-title-failure:create",
        "title": "Original title",
        "modelSelection": codex(),
    });
    harness.dispatch(&create(thread_id, original)).await;

    let command_id = "command:launch:reused-title-failure";
    let failed = harness.launch(ThreadLaunchInput {
        reuse_existing_thread: true,
        title: "Generate a provisional title".to_owned(),
        generate_title: true,
        model_selection: json!({"instanceId": "missing-provider", "model": "missing-model"}),
        ..input(command_id, thread_id, Some("Generate a provisional title"))
    });
    assert!(failed.await.is_err());
    let projection = harness.world.projection(thread_id).await;
    assert_eq!(projection["thread"]["title"], json!("Original title"));
    assert_eq!(projection["thread"].get("titleRegeneration"), None);
    assert!(list(&projection, "messages").is_empty());
    let initial = format!("{command_id}:initial-message");
    assert!(requests(&harness, &initial).await.is_empty());

    // The orchestrator refuses this goal command, after the launch's own checks pass.
    let new_thread_id = "thread:launch:rejected-new-thread";
    let rejected = harness.launch(ThreadLaunchInput {
        model_selection: claude(),
        ..input(
            "command:launch:rejected-new-thread",
            new_thread_id,
            Some("/goal pause"),
        )
    });
    let rejected = rejected.await.unwrap_err();
    let ThreadLaunchFailure::Launch(rejected) = rejected else {
        panic!("expected ThreadLaunchError, got {rejected:?}");
    };
    assert_eq!(rejected.operation, ThreadLaunchOperation::CreateThread);
    assert_eq!(harness.world.shell(new_thread_id).await, None);
}

#[tokio::test]
async fn creates_a_strong_provider_thread_mapping_for_an_imported_native_session() {
    let harness = Harness::new().await;
    let native_ref =
        json!({"driver": "codex", "nativeId": "native-session-42", "strength": "strong"});
    let metadata = json!({"title": "Native session", "updatedAt": "2026-08-23T00:00:00Z"});
    let thread_id = "thread:launch:imported-native-session";
    let launch = ThreadLaunchInput {
        imported_native_thread: Some(json!({"ref": native_ref, "metadata": metadata})),
        ..input("command:launch:imported-native-session", thread_id, None)
    };

    let launched = harness.launch(launch).await.unwrap();

    let provider_thread = &launched.projection["providerThreads"][0];
    let id = derive::provider_thread("codex", Some("codex"), "native-session-42");
    for (key, expected) in [
        ("id", json!(id)),
        ("driver", json!("codex")),
        ("providerInstanceId", json!("codex")),
        ("appThreadId", json!(thread_id)),
        ("nativeThreadRef", native_ref),
        ("status", json!("not_loaded")),
        ("nativeMetadata", metadata),
    ] {
        assert_eq!(provider_thread.get(key), Some(&expected), "{key}");
    }
    assert_eq!(
        text(&launched.projection["thread"], "activeProviderThreadId"),
        text(provider_thread, "id")
    );
}

/// The send goes straight to `send_to_thread`: these messages have nothing for the intake to do.
#[tokio::test]
async fn replays_an_accepted_send_after_the_project_disables_the_instance() {
    let harness = Harness::new().await;
    let launch = input(
        "command:send:retry-setup",
        "thread:send:retry-after-disable",
        None,
    );
    let thread_id = harness.launch(launch).await.unwrap().thread_id;

    let mut send = send_input(
        "command:send:retry-after-disable",
        &thread_id,
        "message:send:retry-after-disable",
        "Hello again",
        Mode::Auto,
    );
    let first = harness.world.ends(harness.threads.send_to_thread(&send));
    let first = first.await.unwrap();

    harness.disable_codex();

    let retry = harness.world.ends(harness.threads.send_to_thread(&send));
    assert_eq!(retry.await.unwrap().message["id"], first.message["id"]);

    send.command_id = "command:send:fresh-after-disable".to_owned();
    send.message_id = "message:send:fresh-after-disable".to_owned();
    let fresh = harness.world.ends(harness.threads.send_to_thread(&send));
    let ThreadManagementFailure::Management(fresh) = fresh.await.unwrap_err() else {
        panic!("expected ThreadManagementProviderInstanceDisabledError");
    };
    assert_eq!(fresh.tag(), "ThreadManagementProviderInstanceDisabledError");
}
