use std::time::Duration;

use pretty_assertions::assert_eq;

use super::*;
use crate::provider_acp::server_adapter::acp_model_selection_error::AcpBackgroundToolMutation;
use crate::provider_acp::server_adapter::acp_session::{AcpSessionFlavor, AcpTurnRoute};
use crate::provider_acp::server_adapter::acp_session_test_support::{TestSession, turn};
use crate::provider_acp::server_adapter::emit_parts_test_support::EmitHarness;
use crate::provider_core::server_provider_continuation_requests::DispatchExit;
use crate::server_notification::NotificationOutcome;
use crate::xai_tool_calls::{normalize_xai_acp_tool_call_state, xai_background_shell_task_id};

fn message_chunk(text: &str) -> Value {
    json!({ "sessionId": "root", "update": {
        "sessionUpdate": "agent_message_chunk",
        "content": { "type": "text", "text": text },
    } })
}

/// A harness that has finished a turn and may ask for another one.
async fn settled(configure: impl FnOnce(&mut AcpSessionFlavor)) -> EmitHarness {
    let harness = EmitHarness::open(configure).await;
    {
        let mut turn = lock(&harness.context);
        turn.prompt_settled = true;
        turn.finalized = true;
    }
    harness.test.session.with_state(|state| {
        state.post_settle_continuation_enabled = true;
        state.last_turn_route = Some(AcpTurnRoute {
            thread_id: "thread".to_owned(),
            provider_thread_id: "provider-thread".to_owned(),
        });
    });
    harness
}

fn command_report(label: &str) -> BackgroundWorkReport {
    BackgroundWorkReport {
        kind: "command".to_owned(),
        label: Some(label.to_owned()),
        child_thread_id: None,
        exit_code: None,
        outcome: NotificationOutcome::Completed,
    }
}

/// TS: "advertises ACP session notices and shows them as system notices", its notice items.
#[tokio::test]
async fn shows_acp_session_notices_as_system_notices() {
    let mut harness = EmitHarness::open(|_| {}).await;
    let title = "skill discovery warning: candidate was skipped because its metadata is invalid";
    for description in [None, Some("Fix it.".to_owned())] {
        harness.test.session.emit_notice(
            &harness.context,
            &AcpNotice {
                title: title.to_owned(),
                description,
            },
        );
    }
    let items = harness.items();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["type"], "system_notice");
    assert_eq!(items[0]["id"], "item:native-turn:notice:0");
    assert_eq!(items[0]["message"], title);
    assert_eq!(items[1]["id"], "item:native-turn:notice:1");
    assert_eq!(items[1]["message"], format!("{title}\n\nFix it."));
    assert_eq!(items[1]["title"], title);
}

fn plan(id: &str, text: &str) -> Value {
    json!({ "sessionUpdate": "plan_update", "plan": {
        "type": "items",
        "planId": id,
        "entries": [{ "content": text, "priority": "medium", "status": "pending" }],
    } })
}

/// TS: "replaces and removes identified ACP plans across turns". The test's plan ids name only
/// their run, so node ids tell the plans of one run apart.
// AcpAdapterV2.test.ts:3694
#[tokio::test]
async fn replaces_and_removes_identified_acp_plans_across_turns() {
    let mut harness = EmitHarness::open(|_| {}).await;
    let removed = |id: &str| json!({ "sessionUpdate": "plan_removed", "planId": id });
    let anonymous = json!({ "sessionUpdate": "plan", "entries": [
        { "content": "Anonymous plan", "priority": "medium", "status": "pending" },
    ] });
    for update in [
        plan("control", "First"),
        plan("control", "Replacement"),
        removed("control"),
        plan("later-remove", "Remove on next turn"),
        plan("later-replace", "Old contents"),
    ] {
        harness.update(update).await;
    }
    let first = harness.payloads("plan.updated", "plan");
    assert_eq!(first.len(), 5);
    assert_eq!(first[0]["nodeId"], first[1]["nodeId"]);
    assert_eq!(first[1]["nodeId"], first[2]["nodeId"]);
    assert_eq!(first[1]["kind"], "todo_list");
    assert_eq!(first[1]["steps"][0]["text"], "Replacement");
    assert_eq!(first[2]["status"], "superseded");
    assert_ne!(first[3]["nodeId"], first[4]["nodeId"]);

    let next = turn();
    {
        let mut next = lock(&next);
        next.input.run_id = "run-2".to_owned();
        next.native_turn_id = "native-turn-2".to_owned();
    }
    harness.update_on(&next, removed("later-remove")).await;
    harness
        .update_on(&next, plan("later-replace", "New contents"))
        .await;
    let second = harness.payloads("plan.updated", "plan");
    assert_eq!(second.len(), 2);
    assert_eq!(second[0]["status"], "superseded");
    assert_eq!(second[1]["steps"][0]["text"], "New contents");
    for (later, earlier) in [(&second[0], &first[3]), (&second[1], &first[4])] {
        for key in ["id", "runId", "nodeId"] {
            assert_eq!(later[key], earlier[key]);
        }
    }

    // An anonymous plan belongs to its turn; `handleSessionUpdate` passes that scope.
    let mut anonymous_plans = Vec::new();
    for context in [Arc::clone(&harness.context), next] {
        let notification = json!({ "sessionId": "root", "update": anonymous });
        for event in parse_session_update_event(&notification).events {
            if let AcpParsedSessionEvent::PlanUpdated { payload, .. } = event {
                harness
                    .test
                    .session
                    .emit_plan(&context, &payload, false)
                    .await;
            }
        }
        anonymous_plans.extend(harness.payloads("plan.updated", "plan"));
    }
    assert_eq!(anonymous_plans.len(), 2);
    assert_ne!(anonymous_plans[0]["id"], anonymous_plans[1]["id"]);
}

/// TS: "projects ACP v2 fidelity updates into first-class orchestration items", its plans.
#[tokio::test]
async fn projects_acp_v2_plans() {
    let mut harness = EmitHarness::open(|_| {}).await;
    for update in [
        json!({ "sessionUpdate": "plan_update", "plan": { "type": "markdown", "planId": "plan-a", "content": "# Plan A" } }),
        json!({ "sessionUpdate": "plan_update", "plan": { "type": "items", "planId": "plan-b", "entries": [
            { "content": "Ship B", "priority": "high", "status": "in_progress" },
        ] } }),
        json!({ "sessionUpdate": "plan_update", "plan": { "type": "items", "planId": "plan-c", "entries": [
            { "content": "Write the fix", "priority": "high", "status": "completed" },
            { "content": "Try another approach", "priority": "low", "status": "cancelled" },
            { "content": "Add a test", "priority": "medium", "status": "completed" },
        ] } }),
        json!({ "sessionUpdate": "plan_removed", "planId": "plan-a" }),
        json!({ "sessionUpdate": "plan_removed", "planId": "never-seen" }),
    ] {
        harness.update(update).await;
    }
    let events = harness.test.drain();
    let plans: Vec<&Value> = events
        .iter()
        .filter(|event| event["type"] == "plan.updated")
        .map(|event| &event["plan"])
        .collect();
    assert_eq!(plans.len(), 4);
    assert_eq!(plans[0]["kind"], "proposed_plan");
    assert_eq!(plans[0]["markdown"], "# Plan A");
    assert_eq!(plans[1]["steps"][0]["status"], "running");
    assert_eq!(plans[1]["status"], "active");
    assert_eq!(
        plans[2]["steps"],
        json!([
            { "id": "acp-step-1", "text": "Write the fix", "status": "completed" },
            { "id": "acp-step-3", "text": "Add a test", "status": "completed" },
        ])
    );
    assert_eq!(plans[2]["status"], "completed");
    assert_eq!(plans[3]["nodeId"], plans[0]["nodeId"]);
    assert_eq!(plans[3]["status"], "superseded");
    assert_eq!(plans[3]["markdown"], "# Plan A");

    let items: Vec<&Value> = events
        .iter()
        .filter(|event| event["type"] == "turn_item.updated")
        .map(|event| &event["turnItem"])
        .collect();
    assert_eq!(items[0]["streaming"], true);
    assert_eq!(items[3]["streaming"], false);
    assert_eq!(items[3]["status"], "completed");
    assert_eq!(items[1]["type"], "todo_list");
    assert_eq!(items[1]["completedAt"], Value::Null);
    let nodes: Vec<&Value> = events
        .iter()
        .filter(|event| event["type"] == "node.updated")
        .map(|event| &event["node"]["kind"])
        .collect();
    assert_eq!(nodes, ["plan", "todo_list", "todo_list", "plan"]);
}

#[test]
fn describes_plans_it_cannot_show() {
    let id = || "plan".to_owned();
    let file = AcpPlanUpdate::File {
        native_plan_id: id(),
        uri: "file:///plan.md".to_owned(),
    };
    assert_eq!(
        plan_contents(&file).unwrap()["markdown"],
        "Plan file: file:///plan.md"
    );
    let unknown = AcpPlanUpdate::Unknown {
        native_plan_id: id(),
        content_type: "graph".to_owned(),
    };
    assert_eq!(
        plan_contents(&unknown).unwrap()["markdown"],
        "[Unsupported ACP plan content: graph]"
    );
    let empty = AcpPlanUpdate::Items {
        native_plan_id: id(),
        plan: Vec::new(),
    };
    assert_eq!(plan_contents(&empty).unwrap()["status"], "active");
}

#[tokio::test]
async fn joins_the_chunks_of_loaded_messages() {
    let test = TestSession::open(|_| {}).await;
    let chunk = |kind: &str, id: Option<&str>| json!({ "sessionId": "root", "update": { "sessionUpdate": kind, "messageId": id } });
    let add = |kind: &str, id: Option<&str>, role, text: &str, replace| {
        test.session
            .append_loaded_history(&chunk(kind, id), role, text, replace);
    };
    add("user_message_chunk", None, AcpLoadingRole::User, "", false);
    add(
        "user_message_chunk",
        None,
        AcpLoadingRole::User,
        "He",
        false,
    );
    add(
        "user_message_chunk",
        None,
        AcpLoadingRole::User,
        "llo",
        false,
    );
    add(
        "agent_thought_chunk",
        None,
        AcpLoadingRole::Thought,
        "Hm",
        false,
    );
    add(
        "agent_message_chunk",
        Some("a"),
        AcpLoadingRole::Assistant,
        "stale",
        false,
    );
    add(
        "agent_message",
        Some("a"),
        AcpLoadingRole::Assistant,
        "One",
        true,
    );
    add(
        "agent_message_chunk",
        Some("b"),
        AcpLoadingRole::Assistant,
        "Two",
        false,
    );
    add(
        "agent_message_chunk",
        Some("a"),
        AcpLoadingRole::Assistant,
        "!",
        false,
    );
    test.session.with_state(|state| {
        let snapshot = &state.snapshot;
        let messages: Vec<(&str, &str, &str)> = snapshot
            .order
            .iter()
            .map(|id| {
                let message = snapshot.messages.get(id).unwrap();
                (
                    id.as_str(),
                    message["role"].as_str().unwrap(),
                    message["text"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            messages,
            [
                ("message:root:history:user:1", "user", "Hello"),
                ("message:root:history:thought:2", "assistant", "Hm"),
                (
                    "message:root:history:assistant:message:a",
                    "assistant",
                    "One!"
                ),
                (
                    "message:root:history:assistant:message:b",
                    "assistant",
                    "Two"
                ),
            ]
        );
        assert!(
            snapshot
                .reasoning_ids
                .contains("message:root:history:thought:2")
        );
        assert_eq!(snapshot.reasoning_ids.len(), 1);
        let user = snapshot
            .messages
            .get("message:root:history:user:1")
            .unwrap();
        assert_eq!(user["createdBy"], "user");
        assert_eq!(user["creationSource"], "provider");
    });
}

/// TS: "a wake names work that ended while the previous wake was queued", its two requests; the
/// run between them (`startTurn`) is played by hand.
// AcpAdapterV2.test.ts:11597
#[tokio::test]
async fn a_wake_names_work_that_ended_while_the_previous_wake_was_queued() {
    let harness = settled(|_| {}).await;
    let session = &harness.test.session;
    let report = |id: &str, label: &str| {
        session.with_state(|state| {
            state
                .wake_reports
                .reports
                .insert(id.to_owned(), command_report(label));
        });
    };
    report("task-a", "sleep a");
    assert!(session.offer_continuation_run().await);
    report("task-b", "sleep b");
    assert!(!session.offer_continuation_run().await);
    {
        let offers = lock(&harness.offers);
        assert_eq!(offers.len(), 1);
        assert_eq!(offers[0].thread_id, "thread");
        assert_eq!(offers[0].provider_thread_id, "provider-thread");
        assert_eq!(offers[0].driver, "test");
        assert_eq!(
            offers[0].notification.as_ref().unwrap()["summary"],
            "Command \"sleep a\" finished"
        );
    }
    session.with_state(|state| {
        assert!(state.wake_reports.offered.contains("task-a"));
        assert!(!state.wake_reports.offered.contains("task-b"));
        state.wake_reports.reports.remove("task-a");
        state.continuation_requested = false;
    });
    assert!(session.offer_continuation_run().await);
    assert_eq!(
        lock(&harness.offers)[1].notification,
        Some(json!({
            "source": { "kind": "command" },
            "outcome": "completed",
            "summary": "Command \"sleep b\" finished",
        }))
    );
}

#[tokio::test]
async fn asks_for_no_run_it_cannot_route() {
    let harness = settled(|_| {}).await;
    let session = &harness.test.session;
    session.with_state(|state| state.stopped_run_quarantine = true);
    assert!(!session.offer_continuation_run().await);
    session.with_state(|state| {
        state.stopped_run_quarantine = false;
        state.continuation_closed = true;
    });
    assert!(!session.offer_continuation_run().await);
    session.with_state(|state| {
        state.continuation_closed = false;
        state.last_turn_route = None;
    });
    assert!(!session.offer_continuation_run().await);
    assert!(lock(&harness.offers).is_empty());
    let unasked = TestSession::open(|_| {}).await;
    assert!(!unasked.session.offer_continuation_run().await);
}

#[tokio::test]
async fn dispatches_only_the_current_request() {
    let harness = settled(|_| {}).await;
    let session = &harness.test.session;
    let requested = || session.with_state(|state| state.continuation_requested);
    let ok = || -> BoxFuture<'static, DispatchExit> { Box::pin(async { Ok(json!("run")) }) };

    session.offer_continuation_run().await;
    let first = lock(&harness.offers)[0].clone();
    let exit = first.dispatch_if_current.as_ref().unwrap()(ok()).await;
    assert_eq!(exit.unwrap().unwrap(), "run");
    assert!(requested(), "late frames must not enqueue another request");
    first.clear_if_current.as_ref().unwrap()().await;
    assert!(!requested());
    assert!(
        first.dispatch_if_current.as_ref().unwrap()(ok())
            .await
            .is_none()
    );

    session.offer_continuation_run().await;
    first.clear_if_current.as_ref().unwrap()().await;
    assert!(requested(), "an old request must not clear a newer one");
    let second = lock(&harness.offers)[1].clone();
    let failed: BoxFuture<'static, DispatchExit> = Box::pin(async {
        Err(Arc::from(Box::<dyn std::error::Error + Send + Sync>::from(
            "no",
        )))
    });
    let exit = second.dispatch_if_current.as_ref().unwrap()(failed).await;
    assert!(exit.unwrap().is_err());
    assert!(!requested());

    session.offer_continuation_run().await;
    session.with_state(|state| state.stopped_run_quarantine = true);
    let third = lock(&harness.offers)[2].clone();
    assert!(
        third.dispatch_if_current.as_ref().unwrap()(ok())
            .await
            .is_none()
    );
    assert!(!requested());
}

fn late(status: AcpBackgroundTaskStatus) -> AcpLateBackgroundMutation {
    AcpLateBackgroundMutation {
        task_id: "task".to_owned(),
        status,
    }
}

#[tokio::test]
async fn the_last_task_to_end_asks_for_the_run_that_reads_the_wake() {
    let harness = settled(|_| {}).await;
    let session = &harness.test.session;
    session.with_state(|state| state.wake_buffer.push(message_chunk("Done")));
    session.set_background_task_running("task", true);
    session.set_background_task_running("other", true);
    let end = late(AcpBackgroundTaskStatus::Completed);
    session.apply_late_background_mutation("root", &end).await;
    assert!(lock(&harness.offers).is_empty(), "other still runs");
    session.set_background_task_running("other", false);
    session.apply_late_background_mutation("child", &end).await;
    assert!(lock(&harness.offers).is_empty(), "not the root session");
    session.apply_late_background_mutation("root", &end).await;
    assert_eq!(lock(&harness.offers).len(), 1);
}

#[tokio::test]
async fn remembers_a_task_that_ended_before_the_prompt_did() {
    let harness = EmitHarness::open(|_| {}).await;
    let session = &harness.test.session;
    lock(&harness.context)
        .tool_call_ids_by_background_task_id
        .insert("task".to_owned(), "tool".to_owned());
    let end = late(AcpBackgroundTaskStatus::Failed);
    session.apply_late_background_mutation("root", &end).await;
    let unreported = || {
        session.with_state(|state| {
            state
                .mid_turn_unreported_completed_task_ids
                .contains("task")
        })
    };
    assert!(unreported());
    session.with_state(|state| {
        state.mid_turn_unreported_completed_task_ids.clear();
        state
            .handled_background_task_ids_in_active_turn
            .insert("task".to_owned());
    });
    session.apply_late_background_mutation("root", &end).await;
    assert!(!unreported());
}

#[tokio::test]
async fn output_after_a_tasks_end_silences_the_monitor_prompt() {
    let harness = settled(|_| {}).await;
    let session = &harness.test.session;
    let suppressed = || session.with_state(|state| state.suppress_post_settle_monitor_prompt);
    let running = late(AcpBackgroundTaskStatus::Running);
    let end = late(AcpBackgroundTaskStatus::Completed);
    session
        .apply_late_background_mutation("root", &running)
        .await;
    assert!(!suppressed());
    session.apply_late_background_mutation("root", &end).await;
    session
        .apply_late_background_mutation("root", &running)
        .await;
    assert!(suppressed());
    session.apply_late_background_mutation("root", &end).await;
    assert!(suppressed(), "a repeated end must not revive the prompt");
}

/// A Grok turn whose dev server moved to the background, with its prompt settled.
async fn grok_dev_server() -> EmitHarness {
    let mut harness = EmitHarness::open(|flavor| {
        flavor.normalize_tool_call = Some(Arc::new(normalize_xai_acp_tool_call_state));
        flavor.extract_background_task_id = Some(Arc::new(xai_background_shell_task_id));
        flavor.is_background_command_tool = Some(Arc::new(|tool: &_| {
            xai_background_shell_task_id(tool).is_some()
        }));
    })
    .await;
    for update in [
        json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "call-dev-server",
            "title": "run_terminal_command",
            "kind": "execute",
            "status": "in_progress",
            "rawInput": { "command": "vp run dev" },
        }),
        json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "call-dev-server",
            "status": "completed",
            "rawOutput": {
                "type": "BackgroundTaskStarted",
                "task_id": "call-dev-server",
                "task_type": "bash",
                "status": "running",
                "command": "vp run dev",
            },
        }),
    ] {
        harness.update(update).await;
    }
    lock(&harness.context).prompt_settled = true;
    let rows = harness.items();
    assert_eq!(rows.last().unwrap()["status"], "running");
    harness
}

async fn finish(
    harness: &mut EmitHarness,
    status: AcpBackgroundCommandStatus,
    output: Option<&str>,
) -> Value {
    harness
        .test
        .session
        .finish_registered_background_tool(&AcpFinishedBackgroundTool {
            task_id: "call-dev-server".to_owned(),
            status,
            output: output.map(str::to_owned),
        })
        .await;
    harness.items().pop().unwrap_or_default()
}

/// TS: "keeps a streaming Grok background shell running on its run after settling", without the
/// settlement and the `x.ai/task_completed` wiring.
// AcpAdapterV2.test.ts:12180
#[tokio::test]
async fn keeps_a_streaming_grok_background_shell_running_on_its_run() {
    let mut harness = grok_dev_server().await;
    for text in ["VITE ready\n", "VITE ready\nhmr update\n"] {
        harness
            .update(json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "call-dev-server",
                "status": "in_progress",
                "rawOutput": { "type": "Text", "text": text },
            }))
            .await;
    }
    assert!(harness.items().iter().all(|row| row["status"] == "running"));
    let row = finish(
        &mut harness,
        AcpBackgroundCommandStatus::Completed,
        Some("DEV_SERVER_DONE\n"),
    )
    .await;
    assert_eq!(row["status"], "completed");
    assert_eq!(row["runId"], "run");
    assert_eq!(row["output"], "DEV_SERVER_DONE\n");
}

/// TS: "applies a richer Grok background shell failure after a sparse completion", without the
/// settlement and the `x.ai/task_completed` wiring.
// AcpAdapterV2.test.ts:12213
#[tokio::test]
async fn applies_a_richer_grok_background_shell_failure_after_a_sparse_completion() {
    let mut harness = grok_dev_server().await;
    let row = finish(&mut harness, AcpBackgroundCommandStatus::Completed, None).await;
    assert_eq!(row["status"], "completed");
    let row = finish(
        &mut harness,
        AcpBackgroundCommandStatus::Failed,
        Some("EADDRINUSE\n"),
    )
    .await;
    assert_eq!(row["status"], "failed");
    assert_eq!(row["runId"], "run");
    assert_eq!(row["output"], "EADDRINUSE\n");
}

#[tokio::test]
async fn a_task_end_before_the_prompt_settled_waits() {
    let mut harness = grok_dev_server().await;
    lock(&harness.context).prompt_settled = false;
    let row = finish(&mut harness, AcpBackgroundCommandStatus::Completed, None).await;
    assert_eq!(row, Value::Null);
}

#[tokio::test]
async fn detached_output_lands_on_its_own_row() {
    let mut harness = grok_dev_server().await;
    let session = Arc::clone(&harness.test.session);
    session.with_state(|state| {
        state
            .detached_background_commands
            .insert("call-dev-server".to_owned(), Arc::clone(&harness.context));
    });
    let progress = |session_id: &str, id: &str| {
        json!({ "sessionId": session_id, "update": {
            "sessionUpdate": "tool_call_update",
            "toolCallId": id,
            "status": "in_progress",
            "rawOutput": { "type": "Text", "text": "hmr update\n" },
        } })
    };
    let next = turn();
    lock(&next).input.run_id = "run-2".to_owned();
    for (notification, active) in [
        (message_chunk("Hi"), Some(&next)),
        (progress("child", "call-dev-server"), Some(&next)),
        (progress("root", "another"), Some(&next)),
        (progress("root", "call-dev-server"), Some(&harness.context)),
    ] {
        assert!(
            !session
                .project_detached_background_command(&notification, active)
                .await
        );
    }
    harness.test.host.advance(Duration::from_secs(5));
    assert!(
        session
            .project_detached_background_command(&progress("root", "call-dev-server"), Some(&next))
            .await
    );
    let row = harness.items().pop().unwrap();
    assert_eq!(row["runId"], "run");
    assert_eq!(row["output"], "hmr update\n");
}

fn wake(buffered: bool, offer_continuation: bool) -> AcpPostSettleWake {
    AcpPostSettleWake {
        buffered,
        offer_continuation,
        stop_processing: true,
    }
}

#[tokio::test]
async fn buffers_what_the_agent_says_after_a_turn() {
    let harness = settled(|_| {}).await;
    let session = &harness.test.session;
    let ignored = AcpPostSettleWake::default();
    let buffer = |notification: &Value| session.buffer_post_settle_wake(notification);
    let buffered = || session.with_state(|state| state.wake_buffer.len());

    let mut child = message_chunk("Hi");
    child["sessionId"] = json!("child");
    assert_eq!(buffer(&child), ignored);
    assert_eq!(buffer(&message_chunk("Hi")), wake(true, true));
    assert_eq!(buffered(), 1);

    session.with_state(|state| {
        state
            .handled_background_task_ids_in_active_turn
            .insert("task".to_owned());
    });
    assert_eq!(buffer(&message_chunk("Handled")), wake(false, false));
    session.with_state(|state| {
        state
            .mid_turn_unreported_completed_task_ids
            .insert("other".to_owned());
    });
    assert_eq!(buffer(&message_chunk("Unreported")), wake(true, true));
    assert_eq!(buffered(), 2);

    session.with_state(|state| state.stopped_run_quarantine = true);
    assert_eq!(buffer(&message_chunk("Stopped")), wake(false, false));
    session.with_state(|state| state.post_settle_continuation_enabled = false);
    assert_eq!(buffer(&message_chunk("Off")), ignored);
}

#[tokio::test]
async fn a_poll_of_a_handled_task_drops_the_wake() {
    let harness = settled(|flavor| {
        flavor.extract_background_task_completion = Some(Arc::new(|_: &_| {
            vec![AcpBackgroundToolMutation {
                task_id: "task".to_owned(),
                status: AcpBackgroundTaskStatus::Completed,
                append_output: String::new(),
            }]
        }));
    })
    .await;
    let session = &harness.test.session;
    let poll = json!({ "sessionId": "root", "update": {
        "sessionUpdate": "tool_call",
        "toolCallId": "poll",
        "title": "Poll",
        "status": "completed",
        "rawOutput": "done",
    } });
    session.set_background_task_running("task", true);
    let first = session.buffer_post_settle_wake(&poll);
    assert!(first.buffered && first.stop_processing);
    let running = session.with_state(|state| state.running_background_task_ids.contains("task"));
    assert!(!running, "the poll reported the task's end");

    session.with_state(|state| {
        state
            .handled_background_task_ids_in_active_turn
            .insert("task".to_owned());
    });
    assert_eq!(session.buffer_post_settle_wake(&poll), wake(false, false));
    let left = session.with_state(|state| state.wake_buffer.len());
    assert_eq!(left, usize::from(!first.offer_continuation));
}
