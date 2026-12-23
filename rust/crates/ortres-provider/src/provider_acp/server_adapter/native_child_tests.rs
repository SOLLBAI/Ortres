use pretty_assertions::assert_eq;

use super::*;
use crate::provider_acp::server_adapter::acp_session::{AcpSessionFlavor, AcpTurnRoute};
use crate::provider_acp::server_adapter::acp_session_test_support::{TestSession, subagent, turn};
use crate::provider_acp::server_adapter::emit_parts_test_support::EmitHarness;

fn tool(id: &str, status: AcpToolCallStatus) -> AcpToolCallState {
    AcpToolCallState {
        status: Some(status),
        ..tool_call(json!({ "toolCallId": id, "title": id, "kind": "execute" }))
    }
}

fn tool_call(mut update: Value) -> AcpToolCallState {
    update["sessionUpdate"] = json!("tool_call");
    let events =
        parse_session_update_event(&json!({ "sessionId": "root", "update": update })).events;
    let Some(AcpParsedSessionEvent::ToolCallUpdated { tool_call, .. }) = events.into_iter().next()
    else {
        panic!("not a tool call");
    };
    tool_call
}

/// `{ state: … }` and `{ delegation: … }` updates stand for the flavor's session events.
fn follow(flavor: &mut AcpSessionFlavor) {
    flavor.extract_subagent_session_event = Some(Arc::new(|notification: &Value| {
        let text = |value: &Value| value.as_str().map(str::to_owned);
        let update = &notification["update"];
        if let Some(event) = update.get("state").filter(|state| state.is_object()) {
            return Some(AcpSubagentSessionEvent::State {
                child_session_id: text(&event["child"])?,
                parent_session_id: text(&event["parent"])?,
                status: match event["status"].as_str()? {
                    "running" => AcpChildSessionStatus::Running,
                    "failed" => AcpChildSessionStatus::Failed,
                    _ => AcpChildSessionStatus::Completed,
                },
                result: text(&event["result"]),
            });
        }
        let event = update.get("delegation")?;
        Some(AcpSubagentSessionEvent::Delegation {
            child_session_id: text(&event["child"])?,
            parent_session_id: text(&event["parent"]),
            delegation_id: text(&event["id"])?,
            prompt: "Look again".to_owned(),
        })
    }));
}

async fn harness() -> EmitHarness {
    let harness = EmitHarness::open(follow).await;
    harness
        .test
        .session
        .with_state(|state| state.follows_agent_work_state = true);
    harness
}

/// The harness with subagent `task` of the running turn linked to the session `child`.
async fn linked() -> (EmitHarness, AcpSubagentRef) {
    let mut harness = harness().await;
    let subagent = subagent();
    lock(&harness.context)
        .subagents
        .insert("task".to_owned(), Arc::clone(&subagent));
    for update in [
        json!({ "delegation": { "child": "child", "parent": "root", "id": "task" } }),
        state("child", "root", "running", Value::Null),
    ] {
        send(&harness, "root", update).await;
    }
    harness.test.drain();
    (harness, subagent)
}

fn state(child: &str, parent: &str, status: &str, result: Value) -> Value {
    json!({ "state": { "child": child, "parent": parent, "status": status, "result": result } })
}

async fn send(harness: &EmitHarness, session_id: &str, update: Value) -> bool {
    send_in(harness, session_id, update, Some(&harness.context)).await
}

async fn send_in(
    harness: &EmitHarness,
    session_id: &str,
    update: Value,
    context: Option<&AcpTurnRef>,
) -> bool {
    harness
        .test
        .session
        .follow_native_child(
            &json!({ "sessionId": session_id, "update": update }),
            context,
        )
        .await
}

fn child_tool(id: &str, status: &str) -> Value {
    json!({
        "sessionUpdate": "tool_call",
        "toolCallId": id,
        "title": "Run",
        "kind": "execute",
        "status": status,
        "rawInput": { "command": "ls" },
    })
}

fn task_field(subagent: &AcpSubagentRef, key: &str) -> Value {
    lock(subagent).task[key].clone()
}

#[test]
fn reads_and_replaces_a_tools_output_text() {
    let mut call = tool("a", AcpToolCallStatus::InProgress);
    assert_eq!(tool_output_text(&call), "");
    call.data.insert("rawOutput".to_owned(), json!("plain"));
    assert_eq!(tool_output_text(&call), "plain");
    let call = append_tool_output_text(&call, " more");
    assert_eq!(
        call.data["rawOutput"],
        json!({ "type": "Text", "text": "plain more" })
    );
    assert_eq!(append_tool_output_text(&call, ""), call);
}

#[test]
fn recognizes_the_end_notice_of_a_monitor() {
    for text in [
        "Monitor 0123abcd-ef ended",
        "monitor \"0123ABCD\" has ENDED",
        "The ended Monitor '--------",
    ] {
        assert!(is_monitor_end_notice_text(text), "{text}");
    }
    for text in [
        "Monitor 0123abc ended",
        "Monitor0123abcd ended",
        "Monitor 0123abcd runs",
        "Monitor \"'0123abcd ended",
    ] {
        assert!(!is_monitor_end_notice_text(text), "{text}");
    }
}

#[tokio::test]
async fn follows_only_child_sessions_of_an_agent_that_reports_them() {
    let plain = EmitHarness::open(|_| {}).await;
    assert!(!send(&plain, "child", child_tool("a", "pending")).await);

    let harness = harness().await;
    assert!(!send(&harness, "root", child_tool("a", "pending")).await);
    harness
        .test
        .session
        .with_state(|state| state.loading_session_id = Some("loading".to_owned()));
    assert!(!send(&harness, "loading", child_tool("a", "pending")).await);

    harness
        .test
        .session
        .with_state(|state| state.stopped_run_quarantine = true);
    assert!(send(&harness, "child", child_tool("a", "pending")).await);
    assert!(
        send(
            &harness,
            "root",
            state("child", "root", "running", Value::Null)
        )
        .await
    );
    let children = harness
        .test
        .session
        .with_state(|state| state.native_children.len());
    assert_eq!(children, 0);
}

#[tokio::test]
async fn projects_what_a_child_did_before_its_delegation_was_known() {
    let mut harness = harness().await;
    let subagent = subagent();
    send(&harness, "child", child_tool("early", "in_progress")).await;
    assert_eq!(harness.test.drain(), Vec::<Value>::new());
    let child = harness.test.session.native_child("child");
    assert_eq!(lock(&child).pending.len(), 1);

    lock(&harness.context)
        .subagents
        .insert("task".to_owned(), Arc::clone(&subagent));
    let delegation = json!({ "delegation": { "child": "child", "parent": "root", "id": "task" } });
    assert!(send(&harness, "root", delegation).await);
    assert!(lock(&child).pending.is_empty());
    assert!(
        lock(&subagent)
            .tool_state
            .tools
            .contains_key("task:tool:early")
    );
    assert_eq!(
        lock(&subagent)
            .tool_session_ids
            .get("task:tool:early")
            .cloned(),
        Some("child".to_owned())
    );
}

#[tokio::test]
async fn keeps_at_most_256_frames_of_an_unlinked_child() {
    let harness = harness().await;
    for index in 0..300 {
        send(&harness, "child", child_tool(&index.to_string(), "pending")).await;
    }
    let child = harness.test.session.native_child("child");
    assert_eq!(lock(&child).pending.len(), 256);
}

#[tokio::test]
async fn a_child_completes_only_after_its_descendants() {
    let (harness, subagent) = linked().await;
    send(
        &harness,
        "root",
        state("grandchild", "child", "running", Value::Null),
    )
    .await;
    assert!(harness.test.session.has_working_descendant("child"));
    send(
        &harness,
        "root",
        state("child", "root", "completed", json!("Done")),
    )
    .await;
    assert_eq!(task_field(&subagent, "status"), "running");

    send(
        &harness,
        "root",
        state("grandchild", "child", "completed", Value::Null),
    )
    .await;
    assert!(!harness.test.session.has_working_descendant("child"));
    assert_eq!(task_field(&subagent, "status"), "completed");
    assert_eq!(task_field(&subagent, "result"), "Done");
}

#[tokio::test]
async fn a_cycle_of_parents_ends() {
    let harness = harness().await;
    for (id, parent) in [("a", "b"), ("b", "a")] {
        lock(&harness.test.session.native_child(id)).parent_session_id = Some(parent.to_owned());
    }
    assert!(!harness.test.session.has_working_descendant("c"));
    assert!(harness.test.session.has_working_descendant("a"));
    assert!(harness.test.session.native_child_owner("a").is_none());
}

#[tokio::test]
async fn reads_a_childs_end_from_its_idle_state() {
    for (update, status, result) in [
        (
            json!({ "stopReason": "end_turn" }),
            "completed",
            Value::Null,
        ),
        (
            json!({ "stopReason": "cancelled" }),
            "cancelled",
            Value::Null,
        ),
        (
            json!({ "stopReason": "error", "error": { "message": "No quota" } }),
            "failed",
            json!("No quota"),
        ),
    ] {
        let (harness, subagent) = linked().await;
        let mut idle = json!({ "sessionUpdate": "state_update", "state": "idle" });
        idle.as_object_mut()
            .unwrap()
            .extend(update.as_object().unwrap().clone());
        assert!(send(&harness, "child", idle).await);
        assert_eq!(task_field(&subagent, "status"), status);
        assert_eq!(task_field(&subagent, "result"), result);
    }
}

#[tokio::test]
async fn a_new_turn_takes_over_a_child_that_outlived_a_stopped_one() {
    let (mut harness, subagent) = linked().await;
    send(&harness, "child", child_tool("open", "in_progress")).await;
    {
        let mut old = lock(&harness.context);
        old.finalized = true;
        old.finalized_status = Some(AcpTurnEndStatus::Interrupted);
    }
    let next = turn();
    {
        let mut next = lock(&next);
        next.input.run_id = "run-2".to_owned();
        next.provider_turn_id = "provider-turn-2".to_owned();
    }
    harness.test.drain();
    harness.test.session.sync_native_children(&next).await;

    assert_eq!(task_field(&subagent, "runId"), "run-2");
    assert_eq!(lock(&subagent).provider_turn_id, "provider-turn-2");
    assert!(lock(&next).subagents.contains_key("task"));
    assert!(lock(&next).subagents_by_session_id.contains_key("child"));
    let events = harness.test.drain();
    let updated = events
        .iter()
        .position(|event| event["type"] == "subagent.updated")
        .unwrap();
    let command = events
        .iter()
        .position(|event| event["turnItem"]["nativeItemRef"]["nativeId"] == "task:tool:open")
        .unwrap();
    assert!(
        updated < command,
        "the ownership event precedes child tools"
    );
}

#[tokio::test]
async fn a_completed_turn_keeps_its_working_child() {
    let (harness, subagent) = linked().await;
    lock(&harness.context).finalized_status = Some(AcpTurnEndStatus::Completed);
    let next = turn();
    lock(&next).input.run_id = "run-2".to_owned();
    harness.test.session.sync_native_children(&next).await;
    assert_eq!(task_field(&subagent, "runId"), "run");
}

#[tokio::test]
async fn a_second_delegation_restarts_the_child_with_its_prompt() {
    let (mut harness, subagent) = linked().await;
    send(
        &harness,
        "root",
        state("child", "root", "completed", json!("First")),
    )
    .await;
    assert_eq!(task_field(&subagent, "status"), "completed");
    harness.test.drain();

    let again = json!({ "delegation": { "child": "child", "parent": "root", "id": "task-2" } });
    send(&harness, "root", again.clone()).await;
    assert_eq!(task_field(&subagent, "status"), "running");
    assert_eq!(task_field(&subagent, "result"), Value::Null);
    let prompts = |events: Vec<Value>| {
        events
            .into_iter()
            .filter(|event| event["turnItem"]["type"] == "user_message")
            .map(|event| {
                let item = &event["turnItem"];
                (item["id"].clone(), item["text"].clone())
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        prompts(harness.test.drain()),
        [(json!("item:child:prompt:task-2"), json!("Look again"))]
    );
    send(&harness, "root", again).await;
    assert_eq!(prompts(harness.test.drain()), []);
}

#[tokio::test]
async fn asks_for_a_run_when_a_finished_child_works_again_without_a_turn() {
    let (harness, _subagent) = linked().await;
    send(
        &harness,
        "root",
        state("child", "root", "completed", Value::Null),
    )
    .await;
    harness.test.session.with_state(|state| {
        state.last_turn_route = Some(AcpTurnRoute {
            thread_id: "thread".to_owned(),
            provider_thread_id: "provider-thread".to_owned(),
        });
    });
    send_in(
        &harness,
        "root",
        state("child", "root", "running", Value::Null),
        None,
    )
    .await;
    assert_eq!(lock(&harness.offers).len(), 1);
    send_in(&harness, "child", child_tool("late", "pending"), None).await;
    let child = harness.test.session.native_child("child");
    assert_eq!(lock(&child).pending.len(), 1);
}

#[tokio::test]
async fn waits_for_each_kind_of_background_work() {
    let test = TestSession::open(|flavor| {
        flavor.tool_outlives_prompt = Some(Arc::new(|tool: &AcpToolCallState| {
            tool.tool_call_id == "outlives"
        }));
    })
    .await;
    let has_work = |context: &AcpTurnRef| test.session.has_deferred_background_work(context, None);
    let insert = |context: &AcpTurnRef, id: &str, status| {
        lock(context).tool_state.tools.insert(
            id.to_owned(),
            super::super::node_status::AcpTurnTool {
                call: tool(id, status),
                background_command_task_id: None,
            },
        );
    };

    let context = turn();
    assert!(!has_work(&context));
    insert(&context, "outlives", AcpToolCallStatus::Pending);
    assert!(!has_work(&context), "a tool that never started");
    insert(&context, "outlives", AcpToolCallStatus::InProgress);
    assert!(has_work(&context));
    let ignore = |tool: &AcpToolCallState| tool.tool_call_id == "outlives";
    assert!(
        !test
            .session
            .has_deferred_background_work(&context, Some(&ignore))
    );

    let context = turn();
    lock(&context)
        .awaiting_background_hydration
        .insert("task".to_owned());
    assert!(has_work(&context));

    let context = turn();
    lock(&context)
        .pending_injected_report
        .insert("task".to_owned());
    assert!(has_work(&context));

    let context = turn();
    insert(&context, "tool", AcpToolCallStatus::InProgress);
    assert!(!has_work(&context));
    assert!(!test.session.has_surviving_background_work(&context));
    lock(&context)
        .tool_call_ids_by_background_task_id
        .insert("task".to_owned(), "tool".to_owned());
    assert!(has_work(&context));
    lock(&context)
        .background_commands
        .insert("task".to_owned(), None);
    assert!(!has_work(&context), "a command only wakes the agent");
    assert!(test.session.has_surviving_background_work(&context));

    let context = turn();
    lock(&context)
        .subagents
        .insert("task".to_owned(), subagent());
    assert!(has_work(&context));
    assert!(test.session.has_surviving_background_work(&context));
}

#[tokio::test]
async fn does_not_wait_for_subagents_that_idle_with_the_turn() {
    let test = TestSession::open(|flavor| flavor.subagents_idle_on_turn_completion = true).await;
    let context = turn();
    lock(&context)
        .subagents
        .insert("task".to_owned(), subagent());
    assert!(!test.session.has_deferred_background_work(&context, None));
}

#[tokio::test]
async fn idles_the_subagents_the_agent_no_longer_runs() {
    let test = TestSession::open(|flavor| {
        flavor.subagents_outliving_prompt = Some(Arc::new(|session_id, task_ids| {
            assert_eq!(session_id, "root");
            assert_eq!(task_ids, ["task", "other"]);
            Box::pin(async { vec!["other".to_owned()] })
        }));
    })
    .await;
    let context = turn();
    let (idle, working) = (subagent(), subagent());
    lock(&working).task["nativeTaskRef"]["nativeId"] = json!("other");
    {
        let mut turn = lock(&context);
        turn.subagents.insert("task".to_owned(), Arc::clone(&idle));
        turn.subagents
            .insert("other".to_owned(), Arc::clone(&working));
    }
    test.session.idle_reported_subagents(&context).await;
    assert_eq!(task_field(&idle, "status"), "idle");
    assert_eq!(task_field(&working, "status"), "running");
}

#[tokio::test]
async fn schedules_the_finalize_once_nothing_is_left_to_wait_for() {
    let test = TestSession::open(|_| {}).await;
    let context = turn();
    lock(&context).prompt_settled = true;
    test.session.rearm_deferred_finalize(&context).await;
    assert!(test.parts.calls().is_empty(), "the agent never defers");

    test.session
        .with_state(|state| state.defers_finalize_for_background_work = true);
    lock(&context)
        .pending_injected_report
        .insert("task".to_owned());
    test.session.rearm_deferred_finalize(&context).await;
    assert!(test.parts.calls().is_empty());

    lock(&context).pending_injected_report.clear();
    test.session.rearm_deferred_finalize(&context).await;
    assert_eq!(test.parts.take_calls(), ["schedule_deferred_finalize"]);

    lock(&context).finalized = true;
    test.session.rearm_deferred_finalize(&context).await;
    assert!(test.parts.calls().is_empty());
}

#[tokio::test]
async fn completes_a_task_whose_output_never_arrives() {
    let test = TestSession::open(|_| {}).await;
    let context = turn();
    {
        let mut turn = lock(&context);
        turn.tool_call_ids_by_background_task_id
            .insert("task".to_owned(), "tool".to_owned());
        turn.tool_state.tools.insert(
            "tool".to_owned(),
            super::super::node_status::AcpTurnTool {
                call: tool("tool", AcpToolCallStatus::InProgress),
                background_command_task_id: None,
            },
        );
    }
    for _ in 0..2 {
        test.session
            .mark_awaiting_background_hydration(&context, "task");
    }
    test.settle().await;
    assert_eq!(*lock(&test.host.sleeps), [Duration::from_secs(60)]);
    test.host.advance(Duration::from_secs(59));
    test.settle().await;
    assert!(test.parts.calls().is_empty());
    test.host.advance(Duration::from_secs(1));
    test.settle().await;
    let emitted = test.parts.arguments("emit_tool");
    assert_eq!(emitted.len(), 1);
    assert_eq!(emitted[0]["tool"]["status"], "completed");
    assert!(lock(&context).awaiting_background_hydration.is_empty());

    test.session
        .mark_awaiting_background_hydration(&context, "task");
    test.settle().await;
    lock(&context).awaiting_background_hydration.clear();
    test.host.advance(Duration::from_secs(60));
    test.settle().await;
    assert_eq!(test.parts.arguments("emit_tool").len(), 1);
}
