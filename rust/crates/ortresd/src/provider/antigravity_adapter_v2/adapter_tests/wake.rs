//! `AntigravityAdapterV2.test.ts`: work after the prompt ends.

use futures::FutureExt;
use ortres_provider::provider_acp::server_adapter::acp_negotiated_flag::AcpAdapterV2TestHooks;
use ortres_provider::provider_acp::server_adapter::node_status::AcpDeferred;
use ortres_provider::provider_adapter_input::{
    ProviderAdapterV2InterruptInput, ProviderAdapterV2SteerInput,
};
use pretty_assertions::assert_eq;
use tokio::sync::mpsc;

use super::super::*;
use super::harness::*;
use super::mock_agent::{Agent, PromptFn, SESSION_ID, Script, end_turn};

const DEBOUNCE: Duration = Duration::from_secs(3);
const QUIET: Duration = Duration::from_secs(120);

fn seconds(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

fn minutes(minutes: u64) -> Duration {
    Duration::from_secs(minutes * 60)
}

fn usage() -> Value {
    json!({ "sessionUpdate": "usage_update", "used": 9000, "size": 1_048_576 })
}

fn chunk(text: &str) -> Value {
    json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": text } })
}

/// `{ ...call, ...fields }`.
fn with(call: &Value, fields: Value) -> Value {
    let mut update = call.clone();
    for (key, value) in fields.as_object().expect("fields") {
        update[key] = value.clone();
    }
    update
}

fn exited() -> Value {
    json!({
        "status": "completed",
        "rawOutput": { "output": "Command exited with code 0.", "exit_code": 0 },
    })
}

fn status_of_terminal(run: &[Value]) -> &str {
    let terminal = run.last().expect("events");
    assert_eq!(terminal["type"], "turn.terminal");
    terminal["status"].as_str().expect("a status")
}

fn contains(events: &[Value], text: &str) -> bool {
    events.iter().any(|event| event.to_string().contains(text))
}

#[derive(Default)]
struct Running {
    command_input: Value,
    /// The prompt launches one agy 1.5 subagent instead; its records live below this profile.
    detached_child_profile: Option<String>,
    /// agy 1.5.11 answers a steered prompt once the next one arrives, which runs to
    /// `release_steer`: the agent version, and whether the first prompt is held.
    steering: Option<(&'static str, bool)>,
    profile_directory: Option<String>,
    initial_tool_calls: Option<Vec<Value>>,
}

/// `openSessionWithRunningCommand`: a session whose prompt reports one running command and
/// returns `end_turn`. The test sends every later frame.
struct Wake {
    env: Env,
    agent: Agent,
    session: Session,
    command: Value,
    offers: Arc<Mutex<Vec<ProviderContinuationRequest>>>,
    finalizes: mpsc::UnboundedReceiver<Duration>,
    release_steer: AcpDeferred,
    /// The `released` of the first prompt.
    released: Arc<Mutex<Option<AcpDeferred>>>,
}

impl Wake {
    async fn open(running: Running) -> Self {
        let env = Env::new();
        let mut raw_input = json!({ "CommandLine": "node fetch_throughput.mjs" });
        if let Some(extra) = running.command_input.as_object() {
            for (key, value) in extra {
                raw_input[key] = value.clone();
            }
        }
        let command = json!({
            "toolCallId": "call_fetch",
            "kind": "execute",
            "title": "node fetch_throughput.mjs",
            "rawInput": raw_input,
        });
        let release_steer = AcpDeferred::new();
        let steered = AcpDeferred::<()>::new();
        let released: Arc<Mutex<Option<AcpDeferred>>> = Arc::default();
        let prompts = Arc::new(Mutex::new(0_usize));
        let detached = running.detached_child_profile.is_some();
        let holds_first = running.steering.is_some_and(|(_, holds)| holds);
        let initial = running.initial_tool_calls.clone();
        let prompt: PromptFn = Arc::new({
            let command = command.clone();
            let (release_steer, released) = (release_steer.clone(), Arc::clone(&released));
            move |agent: Agent, _, options: AcpPromptOptions| {
                let ordinal = {
                    let mut prompts = lock(&prompts);
                    *prompts += 1;
                    *prompts
                };
                if ordinal == 1 {
                    *lock(&released) = options.released;
                }
                if let Some(dispatched) = options.dispatched {
                    dispatched.succeed(());
                }
                let (command, initial) = (command.clone(), initial.clone());
                let (steered, release_steer) = (steered.clone(), release_steer.clone());
                async move {
                    if ordinal > 1 {
                        steered.succeed(());
                        release_steer.wait().await;
                        return end_turn();
                    }
                    if let Some(calls) = initial {
                        for call in calls {
                            agent.send(call).await;
                        }
                    } else if detached {
                        agent
                            .send(json!({
                                "sessionUpdate": "tool_call",
                                "toolCallId": "call_research",
                                "kind": "other",
                                "title": "Run invoke_subagent",
                                "status": "completed",
                                "rawInput": {
                                    "TypeName": "research", "Role": "Researcher",
                                    "Prompt": "Read it",
                                },
                            }))
                            .await;
                    } else {
                        let started = json!({
                            "sessionUpdate": "tool_call", "status": "in_progress",
                        });
                        agent.send(with(&command, started)).await;
                    }
                    agent
                        .send(chunk("I'll render once the fetch finishes."))
                        .await;
                    agent.send(usage()).await;
                    if holds_first {
                        steered.wait().await;
                    }
                    end_turn()
                }
                .boxed()
            }
        });
        let agent = Agent::new(Script {
            version: running.steering.map(|(version, _)| version),
            prompt: Some(prompt),
            ..Script::default()
        });
        let offers: Arc<Mutex<Vec<ProviderContinuationRequest>>> = Arc::default();
        let mut options = env.options(&agent);
        options.continuation_requests = Some(Arc::new({
            let offers = Arc::clone(&offers);
            move |request| {
                lock(&offers).push(request);
                async {}.boxed()
            }
        }));
        options.profile_directory = running.profile_directory.or(running.detached_child_profile);
        let (scheduled, finalizes) = mpsc::unbounded_channel();
        let continuation_requests = options.continuation_requests.clone();
        let self_invocation = options.self_invocation.clone();
        let adapter = make_acp_adapter_v2(
            AcpSessionOptions {
                instance_id: options.instance_id.clone(),
                flavor: Arc::new(make_antigravity_acp_adapter_flavor(options)),
                self_invocation,
                client_terminals: None,
                native_logging: None,
                continuation_requests,
                test_hooks: Some(AcpAdapterV2TestHooks {
                    on_deferred_finalize_scheduled: Some(Arc::new(move |debounce| {
                        let _ = scheduled.send(debounce);
                        async {}.boxed()
                    })),
                    ..AcpAdapterV2TestHooks::default()
                }),
            },
            env.services(),
        )
        .await;
        let session = Session::open(&adapter, "thread-antigravity-wake", &process_cwd()).await;
        Self {
            env,
            agent,
            session,
            command,
            offers,
            finalizes,
            release_steer,
            released,
        }
    }

    async fn advance(&self, duration: Duration) {
        self.env.advance(duration).await;
    }

    async fn send(&self, update: Value) {
        self.agent.send(update).await;
        settle().await;
    }

    async fn send_command(&self, fields: Value) {
        let update = json!({ "sessionUpdate": "tool_call_update" });
        self.send(with(&with(&self.command, update), fields)).await;
    }

    fn offers(&self) -> usize {
        lock(&self.offers).len()
    }

    /// `offers[0].dispatchIfCurrent(Effect.void)`.
    async fn dispatch_first_offer(&self) {
        let dispatch = lock(&self.offers)[0]
            .dispatch_if_current
            .clone()
            .expect("a dispatchable offer");
        soon(dispatch(Box::pin(async { Ok(Value::Null) }))).await;
    }

    /// `Queue.take`.
    async fn finalize(&mut self) -> Duration {
        soon(self.finalizes.recv()).await.expect("a finalize")
    }

    /// The last of `Queue.takeAll`.
    async fn last_finalize(&mut self) -> Duration {
        settle().await;
        let mut last = None;
        while let Ok(debounce) = self.finalizes.try_recv() {
            last = Some(debounce);
        }
        last.expect("a finalize was scheduled")
    }

    fn permission(&self, request: Value) -> tokio::task::JoinHandle<Result<Value, AcpError>> {
        let agent = self.agent.clone();
        tokio::spawn(async move { agent.request_permission(request).await })
    }

    async fn steer(&self, run: &str, provider_turn_id: &str, text: &str) -> bool {
        let input: ProviderAdapterV2SteerInput = serde_json::from_value(json!({
            "threadId": self.session.thread_id,
            "runId": run,
            "providerThread": self.session.provider_thread,
            "providerTurnId": provider_turn_id,
            "message": {
                "messageId": "message-antigravity-steer",
                "text": text,
                "attachments": [],
                "createdBy": "user",
                "creationSource": "web",
            },
        }))
        .expect("a steer input");
        soon(self.session.runtime.steer_turn(input)).await.is_ok()
    }
}

/// `generated(kind)` of a conversation below the profile.
fn records(profile: &tempfile::TempDir, conversation: &str, kind: &str) -> std::path::PathBuf {
    profile
        .path()
        .join("antigravity-acp")
        .join("brain")
        .join(conversation)
        .join(".system_generated")
        .join(kind)
}

fn write_record(profile: &tempfile::TempDir, kind: &str, name: &str, body: &str) {
    write_in(&records(profile, SESSION_ID, kind), name, body);
}

fn write_in(directory: &Path, name: &str, body: &str) {
    std::fs::create_dir_all(directory).expect("a records folder");
    std::fs::write(directory.join(name), body).expect("a record");
}

fn profile_path(profile: &tempfile::TempDir) -> String {
    profile.path().to_string_lossy().into_owned()
}

fn command_wait() -> Running {
    Running {
        command_input: json!({ "WaitMsBeforeAsync": 10_000 }),
        ..Running::default()
    }
}

fn daemon() -> Running {
    Running {
        command_input: json!({ "IsDaemon": true, "WaitMsBeforeAsync": 500 }),
        ..Running::default()
    }
}

// AntigravityAdapterV2.test.ts:1593
#[tokio::test]
async fn continues_in_one_run_when_a_finished_daemon_wakes_the_agent() {
    let mut wake = Wake::open(daemon()).await;
    wake.session.start(1, false).await;
    let run = wake.session.through_terminal().await;
    assert_eq!(status_of_terminal(&run), "completed");

    wake.send_command(exited()).await;
    assert_eq!(wake.offers(), 1, "the finished daemon must wake the thread");
    // The agent can ask before the app has started the continuation run.
    let permission = wake.permission(json!({
        "sessionId": SESSION_ID,
        "toolCall": {
            "toolCallId": "call_analyze", "kind": "execute",
            "title": "node analyze.mjs", "status": "pending",
        },
        "options": [
            { "optionId": "allow", "name": "Allow", "kind": "allow_once" },
            { "optionId": "deny", "name": "Deny", "kind": "reject_once" },
        ],
    }));
    settle().await;
    wake.dispatch_first_offer().await;
    wake.session.start(2, true).await;
    assert_eq!(
        soon(permission)
            .await
            .expect("the permission task")
            .expect("an answer"),
        json!({ "outcome": { "outcome": "selected", "optionId": "allow" } })
    );

    // The model took 6.7 s to answer the finished command; the run must outlast that silence.
    wake.advance(seconds(10)).await;
    wake.send(chunk("Here is the chart.")).await;
    wake.send(usage()).await;
    wake.advance(DEBOUNCE).await;
    let run = wake.session.through_terminal().await;
    assert_eq!(status_of_terminal(&run), "completed");
    assert!(contains(&run, "Here is the chart."));
    assert_eq!(wake.offers(), 1, "no second run for the same work");
}

// AntigravityAdapterV2.test.ts:1664
#[tokio::test]
async fn keeps_the_run_open_while_a_command_the_agent_waits_for_still_runs() {
    let mut wake = Wake::open(command_wait()).await;
    wake.session.start(1, false).await;
    wake.session.through_prompt_settled().await;
    // Progress keeps a command past the post-settle hold bound, which counts silence only.
    for minute in [10, 20, 30] {
        wake.advance(minutes(10)).await;
        wake.send_command(json!({
            "status": "in_progress",
            "rawOutput": { "output": format!("fetched {minute} pages") },
        }))
        .await;
    }
    wake.advance(minutes(10)).await;
    wake.send_command(exited()).await;
    wake.advance(seconds(10)).await;
    wake.send(chunk("Here is the chart.")).await;
    wake.send(usage()).await;
    wake.advance(DEBOUNCE).await;
    let run = wake.session.through_terminal().await;
    assert_eq!(status_of_terminal(&run), "completed");
    assert!(
        contains(&run, "Here is the chart."),
        "the reply is part of the run"
    );
    assert_eq!(wake.offers(), 0, "the open run needs no continuation");
}

// AntigravityAdapterV2.test.ts:1704
#[tokio::test]
async fn settles_a_silent_background_command_after_the_post_settle_hold_timeout() {
    let mut wake = Wake::open(command_wait()).await;
    wake.session.start(1, false).await;
    let mut events = wake.session.through_prompt_settled().await;
    // A running tool keeps the inactivity watchdog re-armed, so 20 silent minutes do not
    // settle this run on their own.
    wake.advance(minutes(20)).await;
    wake.advance(minutes(11)).await;
    let run = wake.session.through_terminal().await;
    assert_eq!(status_of_terminal(&run), "completed");
    assert_eq!(run.last().expect("events")["failure"], Value::Null);
    assert_eq!(
        wake.offers(),
        0,
        "a silent command produces no wake on its own"
    );
    events.extend(run);
    let command = last_item(&events, "call_fetch").expect("the command item");
    assert_eq!(command["status"], "completed");
}

// AntigravityAdapterV2.test.ts:1736
#[tokio::test]
async fn keeps_a_silent_scheduled_wake_in_its_run_past_the_command_hold_bound() {
    let mut wake = Wake::open(Running {
        initial_tool_calls: Some(vec![json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "call_schedule",
            "kind": "other",
            "title": "Run schedule",
            "status": "in_progress",
            "rawInput": { "DurationSeconds": 3600, "Prompt": "Continue the task" },
        })]),
        ..Running::default()
    })
    .await;
    wake.session.start(1, false).await;
    wake.session.through_prompt_settled().await;
    wake.advance(minutes(61)).await;
    wake.send(json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": "call_schedule",
        "status": "completed",
    }))
    .await;
    wake.send(chunk("Picked the task back up.")).await;
    wake.send(usage()).await;
    wake.advance(DEBOUNCE).await;
    let run = wake.session.through_terminal().await;
    assert!(contains(&run, "Picked the task back up."));
    assert_eq!(wake.offers(), 0);
}

// AntigravityAdapterV2.test.ts:1775
#[tokio::test]
async fn keeps_an_unanswered_question_open_past_the_command_hold_bound() {
    let mut wake = Wake::open(command_wait()).await;
    wake.session.start(1, false).await;
    wake.session.through_prompt_settled().await;
    let question = wake.permission(json!({
        "sessionId": SESSION_ID,
        "toolCall": { "toolCallId": "interaction_1", "kind": "other", "title": "Which port?" },
        "options": [
            { "optionId": "3000", "name": "3000", "kind": "allow_once" },
            { "optionId": "8080", "name": "8080", "kind": "allow_once" },
        ],
    }));
    wake.advance(minutes(31)).await;
    question.abort();
    let _ = question.await;
    settle().await;
    wake.send_command(exited()).await;
    wake.send(chunk("Here is the chart.")).await;
    wake.send(usage()).await;
    wake.advance(DEBOUNCE).await;
    let run = wake.session.through_terminal().await;
    assert!(
        contains(&run, "Here is the chart."),
        "the question kept the run open"
    );
}

// AntigravityAdapterV2.test.ts:1814
async fn two_commands_finishing_500_ms_apart(batched: bool, stalls: bool) {
    let profile = tempfile::tempdir().expect("a profile");
    let call = |id: &str, line: &str| {
        json!({
            "toolCallId": id, "kind": "execute", "title": line,
            "rawInput": { "CommandLine": line, "WaitMsBeforeAsync": 10_000 },
        })
    };
    let first = call("call_gates", "bin/gates back");
    let second = call("call_tests", "bin/session test");
    let running = json!({ "sessionUpdate": "tool_call", "status": "in_progress" });
    let mut wake = Wake::open(Running {
        profile_directory: Some(profile_path(&profile)),
        initial_tool_calls: Some(vec![with(&first, running.clone()), with(&second, running)]),
        ..Running::default()
    })
    .await;
    wake.session.start(1, false).await;
    wake.session.through_prompt_settled().await;
    let message = |id: &str, task: &str| {
        json!({
            "id": id,
            "priority": "MESSAGE_PRIORITY_HIGH",
            "sender": format!("{SESSION_ID}/{task}"),
        })
        .to_string()
    };
    let system = |step: u64, content: &str| {
        json!({
            "step_index": step, "type": "SYSTEM_MESSAGE", "status": "DONE", "content": content,
        })
        .to_string()
    };
    let reply = |step: u64, content: &str| {
        json!({
            "step_index": step, "type": "PLANNER_RESPONSE", "status": "DONE", "content": content,
        })
        .to_string()
    };
    let completed = |output: &str| {
        json!({
            "sessionUpdate": "tool_call_update",
            "status": "completed",
            "rawOutput": { "output": output, "exit_code": 0 },
        })
    };
    let transcript = |lines: &[String]| {
        write_record(
            &profile,
            "logs",
            "transcript.jsonl",
            &format!("{}\n", lines.join("\n")),
        );
    };
    let task_1 = "priority=MESSAGE_PRIORITY_HIGH task-1";
    let task_2 = "priority=MESSAGE_PRIORITY_HIGH task-2";

    // Command 1 finishes and wakes the model.
    write_record(
        &profile,
        "messages",
        "msg-1.json",
        &message("msg-1", "task-1"),
    );
    write_record(&profile, "messages", "read.json", r#"{"msg-1":true}"#);
    transcript(&[system(1, task_1)]);
    wake.send(with(&first, completed("ok larastan"))).await;

    // 500 ms later, command 2 also finishes while reply 1 is still in flight.
    wake.advance(Duration::from_millis(500)).await;
    write_record(
        &profile,
        "messages",
        "msg-2.json",
        &message("msg-2", "task-2"),
    );
    wake.send(with(&second, completed("34 passed"))).await;
    assert_eq!(wake.last_finalize().await, QUIET);

    // Reply 1 streams and ends with usage_update #1.
    wake.advance(seconds(8)).await;
    wake.send(chunk(if batched {
        "gates and tests both passed."
    } else {
        "gates passed; waiting for tests."
    }))
    .await;
    assert_eq!(wake.last_finalize().await, QUIET);
    write_record(
        &profile,
        "messages",
        "read.json",
        r#"{"msg-1":true,"msg-2":true}"#,
    );
    if batched {
        transcript(&[
            system(1, "priority=MESSAGE_PRIORITY_HIGH task-1 + task-2"),
            reply(2, "gates and tests both passed."),
        ]);
    } else {
        transcript(&[
            system(1, task_1),
            reply(2, "gates passed; waiting for tests."),
            system(3, task_2),
        ]);
    }
    wake.send(usage()).await;
    assert_eq!(wake.finalize().await, DEBOUNCE);

    // Advance past the 3-second debounce.
    wake.advance(DEBOUNCE).await;
    if batched {
        let run = wake.session.through_terminal().await;
        assert_eq!(status_of_terminal(&run), "completed");
        assert!(contains(&run, "gates and tests both passed."));
        assert_eq!(wake.offers(), 0);
        return;
    }

    // Pending wake for command 2 must extend into the 2-minute quiet window before finalizing.
    assert_eq!(wake.finalize().await, QUIET);
    if stalls {
        wake.advance(QUIET).await;
        let run = wake.session.through_terminal().await;
        assert_eq!(status_of_terminal(&run), "completed");
        assert_eq!(wake.offers(), 0);
        return;
    }

    // Reply 2 arrives 6 seconds later (9 seconds after usage_update #1).
    wake.advance(seconds(6)).await;
    wake.send(chunk("All 34 tests passed.")).await;
    assert_eq!(wake.last_finalize().await, QUIET);
    transcript(&[
        system(1, task_1),
        reply(2, "gates passed; waiting for tests."),
        system(3, task_2),
        reply(4, "All 34 tests passed."),
    ]);
    wake.send(usage()).await;
    assert_eq!(wake.finalize().await, DEBOUNCE);
    wake.advance(DEBOUNCE).await;
    let run = wake.session.through_terminal().await;
    assert_eq!(status_of_terminal(&run), "completed");
    assert!(
        contains(&run, "All 34 tests passed."),
        "reply 2 must stay in the same run"
    );
    assert_eq!(wake.offers(), 0, "the open run needs no continuation");
}

#[tokio::test]
async fn handles_two_background_commands_with_a_separate_second_wake() {
    two_commands_finishing_500_ms_apart(false, false).await;
}

#[tokio::test]
async fn handles_two_background_commands_batched_into_one_wake_reply() {
    two_commands_finishing_500_ms_apart(true, false).await;
}

#[tokio::test]
async fn handles_a_stalled_second_wake_hitting_the_quiet_limit() {
    two_commands_finishing_500_ms_apart(false, true).await;
}

// AntigravityAdapterV2.test.ts:2039
#[tokio::test]
async fn keeps_the_run_open_when_a_command_finishes_before_end_turn_with_an_unread_wake() {
    let profile = tempfile::tempdir().expect("a profile");
    let command = json!({
        "toolCallId": "call_mix", "kind": "execute", "title": "python3 voice.py mix",
        "rawInput": { "CommandLine": "python3 voice.py mix", "WaitMsBeforeAsync": 10_000 },
    });
    write_record(
        &profile,
        "messages",
        "msg-1.json",
        &json!({
            "id": "msg-1",
            "priority": "MESSAGE_PRIORITY_HIGH",
            "sender": format!("{SESSION_ID}/task-1"),
        })
        .to_string(),
    );
    let mut wake = Wake::open(Running {
        profile_directory: Some(profile_path(&profile)),
        initial_tool_calls: Some(vec![
            with(
                &command,
                json!({ "sessionUpdate": "tool_call", "status": "in_progress" }),
            ),
            with(
                &command,
                json!({
                    "sessionUpdate": "tool_call_update",
                    "status": "completed",
                    "rawOutput": { "output": "mixed.mp4", "exit_code": 0 },
                }),
            ),
        ]),
        ..Running::default()
    })
    .await;
    wake.session.start(1, false).await;
    wake.session.through_prompt_settled().await;
    assert_eq!(wake.finalize().await, QUIET);

    wake.advance(seconds(9)).await;
    wake.send(chunk("Mix finished.")).await;
    assert_eq!(wake.finalize().await, QUIET);
    write_record(&profile, "messages", "read.json", r#"{"msg-1":true}"#);
    let line = json!({
        "step_index": 2, "type": "PLANNER_RESPONSE", "status": "DONE",
        "content": "Mix finished.",
    });
    write_record(&profile, "logs", "transcript.jsonl", &format!("{line}\n"));
    wake.send(usage()).await;
    assert_eq!(wake.finalize().await, DEBOUNCE);
    wake.advance(DEBOUNCE).await;

    let run = wake.session.through_terminal().await;
    assert_eq!(status_of_terminal(&run), "completed");
    assert!(contains(&run, "Mix finished."));
    assert_eq!(wake.offers(), 0);
}

// AntigravityAdapterV2.test.ts:2117
#[tokio::test]
async fn accepts_t3_background_wait_for_a_command_it_already_tracks() {
    let mut wake = Wake::open(command_wait()).await;
    wake.session.start(1, false).await;
    wake.session.through_prompt_settled().await;
    let task_ids = json!([format!("{SESSION_ID}/task-2")]);
    let input = serde_json::from_value(json!({
        "providerThread": wake.session.provider_thread,
        "taskIds": task_ids,
        "awaited": true,
    }))
    .expect("an await input");
    let waiting = wake
        .session
        .runtime
        .await_background_tasks(input)
        .expect("t3_background_wait must not be unsupported");
    let result = soon(waiting).await.expect("the wait is accepted");
    assert_eq!(
        serde_json::to_value(result).expect("a result")["matched"],
        task_ids
    );
}

// AntigravityAdapterV2.test.ts:2136
#[tokio::test]
async fn steers_a_running_prompt_with_the_next_one_and_leaves_its_work_running() {
    let mut wake = Wake::open(Running {
        steering: Some(("1.5.11", true)),
        ..Running::default()
    })
    .await;
    let session = serde_json::to_value(wake.session.runtime.provider_session()).expect("a session");
    assert_eq!(
        session["capabilities"]["turns"]["supportsActiveSteering"],
        true
    );
    wake.session.start(1, false).await;
    let started = wake
        .session
        .until(|event| {
            event["type"] == "turn_item.updated"
                && event["turnItem"]["nativeItemRef"]["nativeId"] == "call_fetch"
        })
        .await;
    let turn = provider_turn_id(&started);
    wake.send(json!({
        "sessionUpdate": "tool_call",
        "toolCallId": "call_artist",
        "kind": "other",
        "title": "Run invoke_subagent",
        "status": "completed",
        "rawInput": { "Role": "Artist", "Prompt": "Paint the scooter" },
    }))
    .await;

    assert!(
        wake.steer("run-1", &turn, "Use opus subagents from now on")
            .await
    );
    settle().await;
    assert_eq!(
        wake.agent.cancels(),
        0,
        "a steer must not cancel the agent's work"
    );
    let prompts = wake.agent.prompts();
    assert_eq!(prompts.len(), 2);
    assert_eq!(
        prompts[1],
        json!([{ "type": "text", "text": "Use opus subagents from now on" }])
    );
    assert!(
        lock(&wake.released)
            .as_ref()
            .is_some_and(AcpDeferred::is_done),
        "the steered prompt frees the runtime for the steer"
    );
    // The steered prompt has answered end_turn; the turn must outlast the finalize debounce.
    wake.advance(seconds(10)).await;

    wake.send_command(exited()).await;
    wake.send(chunk("Switching to opus subagents.")).await;
    wake.send(usage()).await;
    wake.release_steer.succeed(());
    let mut run = started;
    run.extend(wake.session.through_terminal().await);
    assert_eq!(status_of_terminal(&run), "completed");
    assert!(contains(&run, "Switching to opus subagents."));
    let finished = last_item(&run, "call_fetch").expect("the command item");
    assert_eq!(finished["status"], "completed");
    let statuses = subagent_statuses(&run);
    assert!(!statuses.iter().any(|status| status == "interrupted"));
    assert_eq!(statuses.last().map(String::as_str), Some("idle"));
}

// AntigravityAdapterV2.test.ts:2218
#[tokio::test]
async fn steers_a_continuation_run_that_keeps_working_after_its_wake() {
    let mut wake = Wake::open(Running {
        steering: Some(("1.5.11", false)),
        ..daemon()
    })
    .await;
    wake.session.start(1, false).await;
    wake.session.through_terminal().await;
    wake.send_command(exited()).await;
    assert_eq!(wake.offers(), 1, "the finished daemon must wake the thread");
    wake.dispatch_first_offer().await;
    wake.session.start(2, true).await;
    let follow_up =
        json!({ "toolCallId": "call_build", "kind": "execute", "title": "vp run build" });
    wake.send(with(
        &follow_up,
        json!({ "sessionUpdate": "tool_call", "status": "in_progress" }),
    ))
    .await;
    let continued = wake
        .session
        .until(|event| {
            event["type"] == "turn_item.updated"
                && event["turnItem"]["nativeItemRef"]["nativeId"] == "call_build"
        })
        .await;
    let turn = provider_turn_id(&continued);

    assert!(
        wake.steer("run-2", &turn, "Skip the build").await,
        "a working wake run must accept a steer"
    );
    settle().await;
    assert_eq!(
        wake.agent.cancels(),
        0,
        "a steer must not cancel the agent's work"
    );
    let prompts = wake.agent.prompts();
    assert_eq!(prompts.len(), 2);
    assert_eq!(
        prompts[1],
        json!([{ "type": "text", "text": "Skip the build" }])
    );

    wake.send(with(
        &follow_up,
        json!({ "sessionUpdate": "tool_call_update", "status": "completed" }),
    ))
    .await;
    wake.advance(minutes(16)).await;
    let silent = wake.session.through_terminal().await;
    assert_eq!(
        status_of_terminal(&silent),
        "failed",
        "a silent steer prompt must still hit the inactivity timeout"
    );
}

/// One detached research child of the session, as agy 1.5.12 wrote it: the launch sits in the
/// child's inbox.
fn detached_child() -> tempfile::TempDir {
    let profile = tempfile::tempdir().expect("a profile");
    write_record(&profile, "subagents", "child-1.json", "{}");
    write_in(
        &records(&profile, "child-1", "messages"),
        "launch.json",
        &json!({
            "sender": SESSION_ID,
            "sourceMetadata": {
                "tool": { "toolCall": { "id": "call_research", "name": "invoke_subagent" } },
            },
        })
        .to_string(),
    );
    profile
}

fn report(profile: &tempfile::TempDir) {
    write_record(
        profile,
        "messages",
        "report.json",
        r#"{"sender":"child-1"}"#,
    );
}

// AntigravityAdapterV2.test.ts:2284
#[tokio::test]
async fn steers_a_run_held_open_by_a_detached_subagent_without_stopping_it() {
    let profile = detached_child();
    let mut wake = Wake::open(Running {
        detached_child_profile: Some(profile_path(&profile)),
        steering: Some(("1.5.11", false)),
        ..Running::default()
    })
    .await;
    wake.session.start(1, false).await;
    let prompt = wake.session.through_prompt_settled().await;
    let turn = provider_turn_id(&prompt);
    wake.advance(minutes(10)).await;

    assert!(wake.steer("run-1", &turn, "Also check the footnotes").await);
    settle().await;
    assert_eq!(
        wake.agent.cancels(),
        0,
        "a steer must not cancel the agent's subagents"
    );
    assert_eq!(wake.agent.prompts().len(), 2);
    report(&profile);
    wake.send(chunk("I'll have the footnotes checked too."))
        .await;
    wake.send(usage()).await;
    wake.release_steer.succeed(());
    let mut run = prompt;
    run.extend(wake.session.through_terminal().await);
    assert_eq!(status_of_terminal(&run), "completed");
    assert!(contains(&run, "I'll have the footnotes checked too."));
    let statuses = subagent_statuses(&run);
    assert!(!statuses.iter().any(|status| status == "interrupted"));
    assert_eq!(statuses.last().map(String::as_str), Some("idle"));
}

// AntigravityAdapterV2.test.ts:2353
async fn keeps_a_detached_subagent_running_until_it_reports(during_prompt: bool) {
    let profile = detached_child();
    if during_prompt {
        report(&profile);
    }
    let mut wake = Wake::open(Running {
        detached_child_profile: Some(profile_path(&profile)),
        ..Running::default()
    })
    .await;
    wake.session.start(1, false).await;
    let prompt = wake.session.through_prompt_settled().await;
    assert_eq!(
        subagent_statuses(&prompt).last().map(String::as_str),
        Some(if during_prompt { "idle" } else { "running" })
    );
    if !during_prompt {
        wake.advance(minutes(10)).await;
        report(&profile);
        wake.send(chunk("The researcher found it.")).await;
        wake.send(usage()).await;
        wake.advance(DEBOUNCE).await;
    }
    let run = wake.session.through_terminal().await;
    assert_eq!(status_of_terminal(&run), "completed");
    assert_eq!(
        contains(&run, "The researcher found it."),
        !during_prompt,
        "the reply about the report is part of the run"
    );
    let mut all = prompt;
    all.extend(run);
    assert_eq!(
        subagent_statuses(&all).last().map(String::as_str),
        Some("idle")
    );
    assert_eq!(wake.offers(), 0, "the open run needs no continuation");
}

#[tokio::test]
async fn keeps_a_detached_subagent_running_until_it_reports_after_the_prompt_ends() {
    keeps_a_detached_subagent_running_until_it_reports(false).await;
}

#[tokio::test]
async fn keeps_a_detached_subagent_running_until_it_reports_while_the_prompt_runs() {
    keeps_a_detached_subagent_running_until_it_reports(true).await;
}

// AntigravityAdapterV2.test.ts:2413
#[tokio::test]
async fn ends_a_continuation_run_whose_replayed_reply_launched_a_subagent() {
    // No records: nothing proves a child is at work, so none may hold a run open.
    let profile = tempfile::tempdir().expect("a profile");
    let mut wake = Wake::open(Running {
        detached_child_profile: Some(profile_path(&profile)),
        ..Running::default()
    })
    .await;
    wake.session.start(1, false).await;
    wake.session.through_terminal().await;
    wake.send(json!({
        "sessionUpdate": "tool_call",
        "toolCallId": "call_follow_up",
        "kind": "other",
        "title": "Run invoke_subagent",
        "status": "completed",
        "rawInput": { "TypeName": "research", "Role": "Checker", "Prompt": "Check it" },
    }))
    .await;
    wake.send(chunk("Started a checker.")).await;
    wake.send(usage()).await;
    assert_eq!(
        wake.offers(),
        1,
        "the agent's own reply must wake the thread"
    );
    wake.dispatch_first_offer().await;
    wake.session.start(2, true).await;
    wake.advance(DEBOUNCE).await;
    let run = wake.session.through_terminal().await;
    assert_eq!(status_of_terminal(&run), "completed");
}

#[derive(Clone, Copy, PartialEq)]
enum Ending {
    Stop,
    NewMessage,
    AgentExit,
}

// AntigravityAdapterV2.test.ts:2444
async fn ends_a_run_held_open_by_a_running_command(ending: Ending, cancels: usize, status: &str) {
    let mut wake = Wake::open(command_wait()).await;
    wake.session.start(1, false).await;
    let started = wake.session.through_prompt_settled().await;
    let turn = provider_turn_id(&started);
    if ending == Ending::AgentExit {
        // session/cancel ends the agent's commands, so only Stop may send it.
        let terminate = wake
            .agent
            .started(|started| started.on_termination.clone())
            .expect("the adapter must watch its runtime");
        soon(terminate(AcpError::transport(
            "agent exited",
            "exit".to_owned(),
        )))
        .await;
    } else {
        let interrupt = ProviderAdapterV2InterruptInput {
            provider_thread: wake.session.provider_thread.clone(),
            provider_turn_id: turn,
            request_runtime_restart: (ending == Ending::Stop).then_some(true),
        };
        soon(wake.session.runtime.interrupt_turn(interrupt))
            .await
            .expect("the interrupt is accepted");
    }
    let run = wake.session.through_terminal().await;
    assert_eq!(status_of_terminal(&run), status);
    assert_eq!(wake.agent.cancels(), cancels);
}

#[tokio::test]
async fn ends_a_run_held_open_by_a_running_command_on_stop() {
    ends_a_run_held_open_by_a_running_command(Ending::Stop, 1, "interrupted").await;
}

#[tokio::test]
async fn ends_a_run_held_open_by_a_running_command_on_a_new_message() {
    ends_a_run_held_open_by_a_running_command(Ending::NewMessage, 0, "interrupted").await;
}

#[tokio::test]
async fn ends_a_run_held_open_by_a_running_command_on_the_agent_exiting() {
    ends_a_run_held_open_by_a_running_command(Ending::AgentExit, 0, "failed").await;
}
