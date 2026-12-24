//! `AntigravityAdapterV2.test.ts`: compaction and goals, session open, the runtime mode ceiling,
//! the session system prompt and the `update_steps` checklist.

use std::sync::atomic::{AtomicBool, Ordering};

use futures::FutureExt;
use ortres_provider::provider_acp::server_adapter::node_status::AcpDeferred;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2;
use pretty_assertions::assert_eq;

use super::super::*;
use super::harness::*;
use super::mock_agent::{Agent, PromptFn, Script, end_turn};
use crate::antigravity_auth_support::ANTIGRAVITY_SIGN_IN_REQUIRED_MESSAGE;

// AntigravityAdapterV2.test.ts:178
async fn negotiates(native_goals: bool, compact: bool) {
    let env = Env::new();
    let agent = Agent::new(Script {
        commands: if compact { vec!["compact"] } else { vec![] },
        ..Script::default()
    });
    let goal_support = Arc::new(AtomicBool::new(false));
    let startup = AcpDeferred::<()>::new();
    let consume = AcpDeferred::<()>::new();
    let commands: Arc<Mutex<Option<(Vec<String>, String)>>> = Arc::default();
    let mut options = env.options(&agent);
    options.supports_native_goals = Some(Arc::new({
        let (goal_support, startup) = (Arc::clone(&goal_support), startup.clone());
        move || {
            startup.succeed(());
            let supported = goal_support.load(Ordering::SeqCst);
            async move { supported }.boxed()
        }
    }));
    options.on_session_event = Some(Arc::new({
        let (goal_support, consume) = (Arc::clone(&goal_support), consume.clone());
        let commands = Arc::clone(&commands);
        move |event: Value, cwd: String| {
            let (goal_support, consume) = (Arc::clone(&goal_support), consume.clone());
            let commands = Arc::clone(&commands);
            async move {
                if event["_tag"] != "AvailableCommandsUpdated" {
                    return;
                }
                consume.wait().await;
                goal_support.store(native_goals, Ordering::SeqCst);
                let names = event["availableCommands"]
                    .as_array()
                    .expect("commands")
                    .iter()
                    .filter_map(|command| command["name"].as_str().map(str::to_owned))
                    .collect();
                *lock(&commands) = Some((names, cwd));
            }
            .boxed()
        }
    }));
    let adapter = Arc::new(make_antigravity_adapter_v2(options, env.services()).await);
    let cwd = process_cwd();
    let opening = tokio::spawn({
        let (adapter, cwd) = (Arc::clone(&adapter), cwd.clone());
        async move {
            adapter
                .open_session(open_input(
                    "thread-compaction",
                    selection(&[]),
                    policy(&cwd),
                ))
                .await
        }
    });
    let drained = agent.drained();
    soon(async {
        tokio::select! {
            () = startup.wait() => {}
            () = drained.wait() => {}
        }
    })
    .await;
    consume.succeed(());
    let runtime = soon(opening)
        .await
        .expect("the open task")
        .expect("the session opens");
    let session = Session::of(runtime, "thread-compaction", &cwd, policy(&cwd)).await;
    settle().await;
    let expected: Vec<String> = if compact {
        vec!["compact".to_owned()]
    } else {
        vec!["plan".to_owned(), "logout".to_owned()]
    };
    assert_eq!(*lock(&commands), Some((expected, cwd.clone())));
    let session_capabilities =
        serde_json::to_value(session.runtime.provider_session()).expect("a session");
    assert_eq!(
        session_capabilities["capabilities"]["turns"]["supportsNativeGoals"],
        native_goals
    );
    let capabilities =
        serde_json::to_value(adapter.get_capabilities().await.expect("capabilities"))
            .expect("capabilities");
    assert_eq!(capabilities["turns"]["supportsNativeGoals"], native_goals);
    let turn = Session::input(session.turn(1, "Compact the conversation.", false));
    let compacting = session
        .runtime
        .compact_thread(turn)
        .expect("compaction is a session method");
    let mut session = session;
    if compact {
        soon(compacting).await.expect("the compaction starts");
        let events = session.through_terminal().await;
        assert!(events.iter().any(|event| {
            event["type"] == "turn_item.updated"
                && event["turnItem"]["type"] == "compaction"
                && event["turnItem"]["status"] == "completed"
        }));
        assert_eq!(
            agent.prompts(),
            vec![json!([{ "type": "text", "text": "/compact" }])]
        );
    } else {
        let error = soon(compacting)
            .await
            .expect_err("compaction is unsupported");
        assert_eq!(error.tag(), "ProviderAdapterTurnStartError");
        let error = serde_json::to_value(&error).expect("an error");
        assert_eq!(error["cause"]["_tag"], "ProviderCompactionUnsupportedError");
        assert_eq!(agent.prompts(), Vec::<Value>::new());
    }
}

#[tokio::test]
async fn negotiates_neither_native_goals_nor_compaction() {
    negotiates(false, false).await;
}

#[tokio::test]
async fn negotiates_native_goals() {
    negotiates(true, false).await;
}

#[tokio::test]
async fn negotiates_advertised_compaction() {
    negotiates(false, true).await;
}

// AntigravityAdapterV2.test.ts:318
async fn classifies(cause: AcpError, requires_sign_in: Option<bool>) {
    let env = Env::new();
    let mut options = env.options(&Agent::new(Script::default()));
    options.make_runtime = Arc::new(move |_| {
        let cause = cause.clone();
        async move { Err(AntigravityRuntimeError::Acp(cause)) }.boxed()
    });
    let adapter = make_antigravity_adapter_v2(options, env.services()).await;
    let input = open_input("thread-sign-in", selection(&[]), policy(&process_cwd()));
    let error = soon(adapter.open_session(input))
        .await
        .err()
        .expect("the session does not open");
    assert_eq!(error.tag(), "ProviderAdapterOpenSessionError");
    let ProviderAdapterV2Error::OpenSession {
        requires_sign_in: actual,
        ..
    } = error
    else {
        panic!("an open error");
    };
    assert_eq!(actual, requires_sign_in);
}

#[tokio::test]
async fn classifies_browser_sign_in_during_session_open() {
    let detail = ANTIGRAVITY_SIGN_IN_REQUIRED_MESSAGE;
    classifies(AcpError::transport(detail, detail.to_owned()), Some(true)).await;
}

#[tokio::test]
async fn classifies_acp_authentication_required_during_session_open() {
    let cause = request_error(-32000, "Authentication required".to_owned(), None);
    classifies(cause, Some(true)).await;
}

#[tokio::test]
async fn classifies_a_transport_failure_during_session_open() {
    let detail = "Connection closed";
    classifies(AcpError::transport(detail, detail.to_owned()), None).await;
}

// AntigravityAdapterV2.test.ts:2741
async fn modes_set_for(picked: &str, modes: Value) -> Vec<String> {
    let env = Env::new();
    let agent = Agent::new(Script::default());
    let adapter = env.adapter(&agent).await;
    let mut runtime_policy = json!({ "interactionMode": "default", "cwd": process_cwd() });
    for (key, value) in modes.as_object().expect("modes") {
        runtime_policy[key] = value.clone();
    }
    let input = open_input(
        "thread-ceiling",
        selection(&[("_t3/session-mode", picked)]),
        runtime_policy,
    );
    soon(adapter.open_session(input))
        .await
        .expect("the session opens");
    agent.modes_set()
}

#[tokio::test]
async fn does_not_apply_a_picked_session_mode_above_the_runtime_mode() {
    assert_eq!(
        modes_set_for("yolo", json!({ "runtimeMode": "approval-required" })).await,
        ["default"]
    );
    assert_eq!(
        modes_set_for(
            "auto_edit",
            json!({
                "runtimeMode": "approval-required",
                "maxRuntimeMode": "auto-accept-edits",
            }),
        )
        .await,
        ["default"]
    );
    // A narrower mode is still the user's to pick.
    assert_eq!(
        modes_set_for("default", json!({ "runtimeMode": "auto-accept-edits" })).await,
        ["auto_edit", "default"]
    );
}

// AntigravityAdapterV2.test.ts:2761
#[tokio::test]
async fn leaving_plan_keeps_the_permission_mode_the_thread_has_now() {
    let env = Env::new();
    let agent = Agent::new(Script::default());
    let adapter = env.adapter(&agent).await;
    let cwd = process_cwd();
    let plan = json!({ "runtimeMode": "full-access", "interactionMode": "plan", "cwd": cwd });
    let runtime =
        soon(adapter.open_session(open_input("thread-plan-exit", selection(&[]), plan.clone())))
            .await
            .expect("the session opens");
    let mut session = Session::of(runtime, "thread-plan-exit", &cwd, plan).await;
    let mut turn = session.turn(1, "go", false);
    turn["runtimePolicy"] =
        json!({ "runtimeMode": "approval-required", "interactionMode": "default", "cwd": cwd });
    session.start_input(turn).await;
    session.through_terminal().await;
    assert_eq!(agent.current_mode(), "default");
}

// AntigravityAdapterV2.test.ts:2843, agent 1.5.0
#[tokio::test]
async fn carries_pr_linking_once_per_turn_without_a_system_prompt_append() {
    let env = Env::new();
    let received = AcpDeferred::<Value>::new();
    let prompt: PromptFn = Arc::new({
        let received = received.clone();
        move |_, payload, _| {
            received.succeed(payload);
            std::future::pending().boxed()
        }
    });
    let agent = Agent::new(Script {
        version: Some("1.5.0"),
        prompt: Some(prompt),
        ..Script::default()
    });
    let adapter = env.adapter(&agent).await;
    let workspace = tempfile::tempdir().expect("a workspace");
    let cwd = workspace.path().to_string_lossy().into_owned();
    let session = Session::open(&adapter, "thread-system-prompt", &cwd).await;
    let turn = Session::input(session.turn(1, "open a PR", false));
    let started = session.runtime.start_turn(turn);
    tokio::spawn(started);
    let sent = soon(received.wait()).await["prompt"].to_string();
    let append = agent
        .started(|started| serde_json::to_string(&started.session_meta).expect("session metadata"));
    assert!(sent.contains("through the Antigravity harness, as gemini-test-low"));
    assert!(!append.contains("systemPrompt"));
    assert!(sent.contains("<pull_request_linking>"));
}

// AntigravityAdapterV2.test.ts:2969
#[tokio::test]
async fn shows_update_steps_calls_as_the_task_list_not_tool_rows() {
    let env = Env::new();
    let agent = Agent::with_prompt(Arc::new(|agent: Agent, _, _| {
        async move {
            let calls = [
                json!([
                    { "title": "Create a.txt", "status": "in_progress" },
                    { "title": "Create b.txt", "status": "pending" },
                ]),
                json!([
                    { "title": "Create a.txt", "status": "done" },
                    { "title": "Create b.txt", "status": "in_progress" },
                ]),
            ];
            for (index, steps) in calls.into_iter().enumerate() {
                let id = format!("update-steps-{}", index + 1);
                agent
                    .send(json!({
                        "sessionUpdate": "tool_call",
                        "toolCallId": id,
                        "title": "Run update_steps",
                        "kind": "other",
                        "status": "in_progress",
                        "rawInput": { "steps": steps },
                    }))
                    .await;
                agent
                    .send(json!({
                        "sessionUpdate": "tool_call_update",
                        "toolCallId": id,
                        "status": "completed",
                    }))
                    .await;
            }
            end_turn()
        }
        .boxed()
    }));
    let adapter = env.adapter(&agent).await;
    let mut session = Session::open(&adapter, "thread-update-steps", &process_cwd()).await;
    session.start(1, false).await;
    let events = session.through_terminal().await;
    let tool_rows: Vec<&Value> = events
        .iter()
        .filter(|event| {
            event["type"] == "turn_item.updated" && event["turnItem"]["type"] == "dynamic_tool"
        })
        .collect();
    assert_eq!(tool_rows, Vec::<&Value>::new());
    let plans: Vec<Vec<(String, String)>> = events
        .iter()
        .filter(|event| event["type"] == "plan.updated" && event["plan"]["kind"] == "todo_list")
        .map(|event| {
            event["plan"]["steps"]
                .as_array()
                .expect("steps")
                .iter()
                .map(|step| {
                    let text = |key: &str| step[key].as_str().unwrap_or_default().to_owned();
                    (text("text"), text("status"))
                })
                .collect()
        })
        .collect();
    let expected = [("Create a.txt", "completed"), ("Create b.txt", "running")]
        .map(|(text, status)| (text.to_owned(), status.to_owned()));
    assert_eq!(plans.last().map(Vec::as_slice), Some(&expected[..]));
}
