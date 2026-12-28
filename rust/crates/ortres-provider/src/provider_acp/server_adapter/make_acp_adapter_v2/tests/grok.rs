//! Grok's background commands and skills, and the shell commands every ACP agent runs.

use std::collections::HashMap;

use pretty_assertions::assert_eq;

use super::background::{collects, continues};
use super::*;
use crate::provider_core::server_provider_continuation_requests::ProviderContinuationRequest;
use crate::provider_grok::server_adapter::grok_adapter::{
    GROK_PROVIDER, GrokAdapterV2Options, GrokFlavorServices,
};
use crate::provider_grok::server_adapter::make_grok_acp_adapter_flavor::make_grok_acp_adapter_flavor;
use crate::provider_grok::server_xai_acp_extension::{
    make_xai_prompt_completion_runtime, register_xai_background_task_tracking,
};
use crate::provider_grok::settings::GrokSettings;
use crate::server_status::CommandResult;
use crate::xai_tool_calls::normalize_xai_acp_tool_call_state;

const TASK: &str = "call-fb9d0000-0000-0000-0000-000000000026-29";
const DEBOUNCE: Duration = Duration::from_secs(3);

/// The flavor of the Grok driver over the agents of `flavor`. Its `grok inspect` lists `deploy`.
fn grok_over(flavor: &AcpSessionFlavor) -> AcpSessionFlavor {
    let native = Arc::clone(&flavor.make_runtime);
    let options = GrokAdapterV2Options {
        instance_id: "instance".to_owned(),
        settings: GrokSettings::default(),
        environment: HashMap::new(),
        host_platform: "linux".to_owned(),
        self_invocation: SelfInvocation {
            command: "t3".to_owned(),
            entrypoint: None,
        },
        native_logging: None,
        continuation_requests: None,
        test_hooks: None,
        make_runtime: Some(Arc::new(move |input| {
            let native = native(input);
            Box::pin(async move { Ok(make_xai_prompt_completion_runtime(native.await?).await) })
        })),
        assert_complete: None,
    };
    let services = GrokFlavorServices {
        host: Arc::new(TestHost::default()),
        home_directory: "/home/ada".to_owned(),
        spawn_and_collect: Arc::new(|_, _, _, _| {
            let skill = json!({ "name": "deploy", "source": { "path": "/s/deploy/SKILL.md" } });
            let result = CommandResult {
                stdout: json!({ "skills": [skill] }).to_string(),
                stderr: String::new(),
                code: 0,
            };
            Box::pin(std::future::ready(Ok(result)))
        }),
    };
    make_grok_acp_adapter_flavor(&options, services, Arc::new(|_| panic!("launched Grok")))
}

/// A Grok session whose agent answers its first prompt with `script`.
async fn grok(script: impl Fn() -> ScriptedPrompt + Send + Sync + 'static) -> (Harness, Open) {
    let harness = adapter(
        |flavor| *flavor = grok_over(flavor),
        move |native, _| {
            for _ in 0..8 {
                native
                    .calls
                    .queue::<Result<Value, AcpError>>("set_session_model", Ok(json!({})));
            }
            play(native, script());
        },
    )
    .await;
    assert_eq!(harness.adapter.driver(), GROK_PROVIDER);
    let open = harness.open(None).await;
    (harness, open)
}

impl Open {
    /// One of Grok's own notifications.
    async fn notify(&self, method: &str, params: Value) {
        let native = self.agents.native(self.agents.count() - 1);
        let handler = lock(&native.ext_notification_handlers)
            .get(method)
            .cloned()
            .expect("the runtime registers the handler");
        soon(handler(params)).await.unwrap();
    }

    async fn task_completed(&self, task_id: &str, snapshot: Option<Value>) {
        let mut update = json!({ "sessionUpdate": "task_completed", "task_id": task_id });
        if let Some(snapshot) = snapshot {
            update["task_snapshot"] = snapshot;
        }
        let params = json!({ "sessionId": "mock-session-1", "update": update });
        self.notify("x.ai/task_completed", params).await;
    }

    /// Every event of the running turn, and those that follow its end.
    async fn whole_turn(&mut self) -> Vec<Value> {
        self.advance(DEBOUNCE).await;
        let mut events = self.until(|event| event["type"] == "turn.terminal").await;
        events.extend(self.sent_events().await);
        events
    }
}

fn statuses(events: &[Value]) -> Vec<&Value> {
    events
        .iter()
        .filter(|event| event["type"] == "turn.terminal")
        .map(|event| &event["status"])
        .collect()
}

fn rows<'a>(events: &'a [Value], id: &str) -> Vec<&'a Value> {
    events
        .iter()
        .filter(|event| event["type"] == "turn_item.updated")
        .map(|event| &event["turnItem"])
        .filter(|item| item["nativeItemRef"]["nativeId"] == id)
        .collect()
}

/// A shell command the agent moved to the background as `task_id`.
fn background_command(id: &str, task_id: &str, command: &str) -> [Value; 2] {
    [
        in_session(json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": id,
            "title": "run_terminal_command",
            "kind": "execute",
            "status": "in_progress",
            "rawInput": { "command": command },
        })),
        in_session(json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": id,
            "status": "completed",
            "rawOutput": {
                "type": "BackgroundTaskStarted",
                "task_id": task_id,
                "task_type": "bash",
                "status": "running",
                "command": command,
            },
        })),
    ]
}

// 7883
#[tokio::test]
async fn settles_a_background_command_that_completed_before_an_idle_error() {
    const COMMAND: &str = "call-idle-error-background";
    let idle = AcpDeferred::new();
    let gate = idle.clone();
    let (_harness, mut open) = grok(move || ScriptedPrompt {
        updates: background_command(COMMAND, COMMAND, "sleep 1; echo done").to_vec(),
        gate: Some(gate.clone()),
        ..answer(Ok(json!({ "stopReason": "error" })))
    })
    .await;
    open.start(1).await;
    settle().await;
    let snapshot =
        json!({ "task_id": COMMAND, "kind": "bash", "exit_code": 0, "output": "done\n" });
    let update = json!({ "sessionUpdate": "task_completed", "task_snapshot": snapshot });
    open.notify(
        "_x.ai/task_completed",
        json!({ "sessionId": "mock-session-1", "update": update }),
    )
    .await;
    idle.succeed(());
    let events = open.whole_turn().await;
    assert_eq!(statuses(&events), ["failed"]);
    assert_eq!(
        rows(&events, COMMAND).last().unwrap()["status"],
        "completed"
    );
}

// 8006
#[tokio::test]
async fn completes_a_background_command_from_its_poll_when_the_prompt_is_never_answered() {
    let command = "sleep 40; echo done-a";
    let (_harness, mut open) = grok(move || {
        let mut updates = background_command(TASK, TASK, command).to_vec();
        updates.push(in_session(json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "call-background-poll",
            "title": "get_command_or_subagent_output",
            "kind": "other",
            "status": "completed",
            "rawOutput": {
                "type": "TaskOutput",
                "Result": {
                    "task_id": TASK,
                    "command": command,
                    "status": "completed",
                    "exit_code": 0,
                    "output": "done-a",
                },
            },
        })));
        updates.push(message("The background command finished."));
        ScriptedPrompt {
            updates,
            ..hanging()
        }
    })
    .await;
    open.start(1).await;
    settle().await;
    open.notify(
        "_x.ai/session/update",
        json!({
            "sessionId": "mock-session-1",
            "update": {
                "sessionUpdate": "turn_completed",
                "prompt_id": "t3-xai-prompt-1",
                "stop_reason": "end_turn",
            },
        }),
    )
    .await;
    let events = open.whole_turn().await;
    assert_eq!(statuses(&events), ["completed"]);
    assert_eq!(subagent_items(&events).len(), 0);
    let rows_of_command = rows(&events, TASK);
    let shown = rows_of_command.last().unwrap();
    assert_eq!(
        (&shown["type"], &shown["status"]),
        (&json!("command_execution"), &json!("completed"))
    );
    // The poll keeps its own row.
    assert!(!rows(&events, "call-background-poll").is_empty());
}

// 8091. Grok expands only a leading `/name`.
#[tokio::test]
async fn sends_a_leading_picked_skill_as_a_native_command() {
    for (text, sent, native) in [
        ("$deploy ship it", "/deploy ship it", true),
        ("ship $deploy", "ship $deploy", false),
        ("$other ship it", "$other ship it", false),
    ] {
        let (_harness, mut open) = grok(|| answer(ended())).await;
        open.run_text(1, text).await;
        let blocks = open.agents.prompts()[0]["prompt"].clone();
        if native {
            assert_eq!(blocks, json!([{ "type": "text", "text": sent }]));
            continue;
        }
        let texts: Vec<_> = blocks
            .as_array()
            .unwrap()
            .iter()
            .map(|block| block["text"].as_str().unwrap())
            .collect();
        assert!(texts.iter().any(|block| block.contains(sent)), "{text}");
        assert!(
            !texts
                .iter()
                .any(|block| block.trim_start().starts_with('/')),
            "{text}"
        );
    }
}

// 8171
#[tokio::test]
async fn a_kill_completes_its_command_and_keeps_a_known_result() {
    for shape in [
        "output_only",
        "variant_only",
        "killed",
        "already_exited",
        "known_failure",
    ] {
        let (_harness, mut open) = grok(|| ScriptedPrompt {
            updates: background_command("kill-target-command", TASK, "sleep 40").to_vec(),
            ..hanging()
        })
        .await;
        open.start(1).await;
        settle().await;
        let failure = shape == "known_failure";
        if failure {
            let snapshot = json!({
                "task_id": TASK,
                "kind": "bash",
                "exit_code": 7,
                "output": "known failure\n",
            });
            let update = json!({ "sessionUpdate": "task_completed", "task_snapshot": snapshot });
            open.notify(
                "_x.ai/task_completed",
                json!({ "sessionId": "mock-session-1", "update": update }),
            )
            .await;
        }
        let outcome = if failure || shape == "already_exited" {
            "already_exited"
        } else {
            "killed"
        };
        let mut kill = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "kill-command",
            "title": format!("kill {TASK} ({outcome})"),
            "kind": "other",
            "status": "completed",
            "rawInput": { "task_id": TASK },
        });
        if shape != "output_only" {
            kill["rawInput"]["variant"] = json!("KillTask");
        }
        if shape != "variant_only" {
            kill["rawOutput"] = json!({ "type": "KillTask", "outcome": outcome });
        }
        open.emit_update(in_session(kill)).await;
        open.notify(
            "_x.ai/session/prompt_complete",
            json!({
                "sessionId": "mock-session-1",
                "promptId": "t3-xai-prompt-1",
                "stopReason": "end_turn",
                "agentResult": null,
            }),
        )
        .await;
        let events = open.whole_turn().await;
        assert_eq!(statuses(&events), ["completed"], "{shape}");
        assert_eq!(subagent_items(&events).len(), 0, "{shape}");
        let commands = rows(&events, "kill-target-command");
        let command = commands.last().unwrap();
        assert_eq!(command["type"], "command_execution", "{shape}");
        if failure {
            assert_eq!(command["status"], "failed");
            assert_eq!(command["output"], "known failure\n");
        } else {
            assert_eq!(command["status"], "completed", "{shape}");
        }
        assert!(!rows(&events, "kill-command").is_empty(), "{shape}");
    }
}

// 8361
#[tokio::test]
async fn ends_an_empty_successful_foreground_command_when_the_turn_completes() {
    const TOOL: &str = "tool-call-empty-success-1";
    let harness = adapter(
        |flavor| {
            flavor.normalize_tool_call = Some(Arc::new(normalize_xai_acp_tool_call_state));
            flavor.restart_runtime_after_interrupt = true;
            flavor.terminate_runtime_process_group_on_interrupt = true;
        },
        |native, number| {
            if number > 1 {
                return;
            }
            let update = in_session(json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": TOOL,
                "title": "Terminal",
                "kind": "execute",
                "status": "completed",
                "rawInput": { "command": "true" },
                "rawOutput": { "type": "Bash", "exit_code": 0 },
            }));
            play(
                native,
                ScriptedPrompt {
                    updates: vec![update.clone(), update],
                    ..answer(ended())
                },
            );
            play(native, hanging());
        },
    )
    .await;
    let mut open = harness.open(None).await;
    open.start(1).await;
    let events = open.until(|event| event["type"] == "turn.terminal").await;
    let shown = rows(&events, TOOL);
    let states: Vec<_> = shown.iter().map(|item| &item["status"]).collect();
    assert_eq!(states, ["running", "running", "completed"]);
    // The exit code waits until the tool has ended.
    assert!(shown[0]["exitCode"].is_null() && shown[1]["exitCode"].is_null());
    let command = shown[2];
    assert_eq!(command["startedAt"], shown[0]["startedAt"]);
    assert!(!command["completedAt"].is_null());
    assert_eq!(command["input"], "true");
    assert!(command["output"].is_null());
    assert_eq!(command["exitCode"].as_f64(), Some(0.0));

    open.start(2).await;
    settle().await;
    let second = super::background::turn_id(2);
    soon(open.runtime.interrupt_turn(open.interrupt(&second, true)))
        .await
        .unwrap();
    open.start(3).await;
    // The agent of TypeScript's case only resumes; this one loads, so the adapter prefers that.
    let reloads = lock(&open.agents.native(1).sent).clone();
    assert!(reloads.contains(&("load_session", json!("mock-session-1"))));
}

/// The flavor of the TypeScript cases that take only Grok's background rules.
fn background_rules(flavor: &mut AcpSessionFlavor) {
    let grok = grok_over(flavor);
    continues(flavor);
    flavor.defer_finalize_for_background_work = grok.defer_finalize_for_background_work;
    flavor.normalize_tool_call = grok.normalize_tool_call;
    flavor.extract_background_task_id = grok.extract_background_task_id;
    flavor.is_background_command_tool = grok.is_background_command_tool;
    flavor.is_persistent_background_tool = grok.is_persistent_background_tool;
    flavor.register_extensions = Some(Arc::new(|context| {
        Box::pin(async move {
            let apply = context.apply_background_task_mutation;
            register_xai_background_task_tracking(&context.runtime, apply).await;
            Ok(())
        })
    }));
}

struct EarlyCommand {
    open: Open,
    /// The last row of the command `early`.
    row: Value,
    offers: Arc<Mutex<Vec<ProviderContinuationRequest>>>,
}

impl EarlyCommand {
    async fn read(&mut self) -> Vec<Value> {
        let events = self.open.sent_events().await;
        if let Some(row) = rows(&events, "early").last() {
            self.row = (*row).clone();
        }
        events
    }

    async fn shows(&mut self, status: &str, output: &str) {
        self.read().await;
        assert_eq!(
            (&self.row["type"], &self.row["status"]),
            (&json!("command_execution"), &json!(status))
        );
        assert_eq!(self.row["output"].as_str().unwrap_or_default(), output);
    }

    fn offered(&self) -> usize {
        lock(&self.offers).len()
    }

    async fn early(&self, status: &str, output: Option<Value>) {
        let mut update = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "early",
            "status": status,
        });
        if let Some(output) = output {
            update["rawOutput"] = output;
        }
        self.open.emit_update(in_session(update)).await;
    }

    async fn replay_acknowledgement(&self) {
        let started = json!({ "type": "BackgroundTaskStarted", "task_id": "early" });
        self.early("completed", Some(started)).await;
    }
}

// 11741
#[tokio::test]
async fn keeps_an_early_command_result_across_sparse_updates_and_replayed_acknowledgements() {
    for (status, exit_code) in [("completed", 0), ("failed", 1)] {
        let (offers, end) = (Arc::default(), AcpDeferred::new());
        let gate = end.clone();
        let harness = adapter_with(
            background_rules,
            move |native, _| {
                play(
                    native,
                    ScriptedPrompt {
                        gate: Some(gate.clone()),
                        ..answer(ended())
                    },
                );
            },
            |options| options.continuation_requests = Some(collects(&offers)),
        )
        .await;
        let open = harness.open(None).await;
        open.start(1).await;
        settle().await;
        let mut test = EarlyCommand {
            open,
            row: Value::Null,
            offers,
        };
        for id in ["early", "blocker"] {
            test.open
                .emit_update(in_session(json!({
                    "sessionUpdate": "tool_call",
                    "toolCallId": id,
                    "title": format!("Run {id}"),
                    "kind": "execute",
                    "status": "completed",
                    "rawInput": { "command": format!("echo {id}") },
                    "rawOutput": { "type": "BackgroundTaskStarted", "task_id": id },
                })))
                .await;
        }
        // Progress removes the acknowledgement that names the task before its end is reported.
        let progress = json!({ "type": "Text", "text": "Command progress" });
        test.early("in_progress", Some(progress)).await;
        let ended = json!({ "exit_code": exit_code, "output": "EARLY_BG_DONE\n" });
        test.open.task_completed("early", Some(ended)).await;
        // A duplicate without an exit code reads as completed, even after a failure.
        test.open.task_completed("early", None).await;
        assert_eq!(test.offered(), 0);
        test.open.emit_update(message("EARLY_SUCCESS_DONE")).await;
        end.succeed(());
        // The running blocker does not hold the root.
        let events = test.read().await;
        assert_eq!(statuses(&events), ["completed"]);
        test.shows(status, "EARLY_BG_DONE\n").await;
        assert_eq!(test.offered(), 0, "the running blocker defers the wake");

        test.replay_acknowledgement().await;
        test.shows(status, "EARLY_BG_DONE\n").await;
        for sparse in ["completed", "in_progress"] {
            test.early(sparse, None).await;
            test.shows(status, "EARLY_BG_DONE\n").await;
        }
        if status == "completed" {
            for output in ["", "UPDATED_OUTPUT\n"] {
                let snapshot = json!({ "output": output });
                test.open.task_completed("early", Some(snapshot)).await;
                test.replay_acknowledgement().await;
                test.shows(status, output).await;
            }
        }
        let ended = json!({ "exit_code": 0, "output": "BLOCKER_DONE\n" });
        test.open.task_completed("blocker", Some(ended)).await;
        let events = test.read().await;
        let blockers = rows(&events, "blocker");
        let blocker = blockers
            .iter()
            .find(|item| item["status"] == "completed")
            .unwrap();
        assert_eq!(
            (&blocker["runId"], &blocker["output"]),
            (&json!("run"), &json!("BLOCKER_DONE\n"))
        );
        test.open.task_completed("early", None).await;
        test.open.task_completed("blocker", None).await;
        assert_eq!(
            test.offered(),
            0,
            "an end without native wake output must not replace the root answer"
        );
        assert!(test.open.has_background_work().await);

        let thought = json!({
            "sessionUpdate": "agent_thought_chunk",
            "content": { "type": "text", "text": "Preparing the background report" },
        });
        test.open.emit_update(in_session(thought)).await;
        test.open.task_completed("early", None).await;
        assert_eq!(test.offered(), 0, "reasoning alone reports no result");
        test.open.emit_update(message("LATE_NATIVE_ANSWER")).await;
        settle().await;
        assert_eq!(test.offered(), 1);
    }
}

// 12168
#[tokio::test]
async fn completes_a_settled_turn_while_a_background_shell_keeps_running() {
    let harness = adapter(background_rules, |native, _| {
        let mut updates =
            background_command("call-dev-server", "call-dev-server", "vp run dev").to_vec();
        updates.push(message("The dev server is running."));
        play(
            native,
            ScriptedPrompt {
                updates,
                ..answer(ended())
            },
        );
    })
    .await;
    let mut open = harness.open(None).await;
    open.start(1).await;
    let events = open.whole_turn().await;
    assert_eq!(statuses(&events), ["completed"]);
}
