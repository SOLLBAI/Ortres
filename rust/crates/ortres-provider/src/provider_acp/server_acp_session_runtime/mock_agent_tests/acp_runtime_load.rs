//! Loading sessions, and sessions that share a process: `AcpJsonRpcConnection.test.ts` and
//! `AcpSessionRuntime.sharedProcess.test.ts`. Line 239 of the latter is in
//! `acp_mcp_call_launcher.rs`.

use pretty_assertions::assert_eq;

use super::*;
use crate::provider_acp::server_adapter::acp_completed_turn_should_terminalize_tool::AcpSharedProcessPoolArgs;
use crate::provider_acp::server_adapter::acp_runtime::{
    AcpSessionActivationOptions, AcpSetConfigOptionOptions, AcpSharedProcessPoolRef,
};
use crate::provider_options::OptionValue;
use crate::server_acp_session_runtime::pool::make_shared_process_pool;

const SESSION: &str = "mock-session-1";

/// Loads the session: replay goes idle after 100 ms, and the agent answers after 500 ms.
fn slow_load(agents: &Agents, env: &[(&str, &str)]) -> AcpSessionRuntimeOptions {
    let mut slow = vec![
        ("T3_ACP_DELAY_LOAD_SESSION_AFTER_REPLAY", "1"),
        ("T3_ACP_LOAD_SESSION_DELAY_MS", "500"),
    ];
    slow.extend(env);
    AcpSessionRuntimeOptions {
        resume_session_id: Some(SESSION.to_owned()),
        session_load_replay_idle_gap: Some(Duration::from_millis(100)),
        session_load_replay_idle_readiness: Some(true),
        ..agents.options(&slow)
    }
}

/// Settles when the late `session/load` answer is logged. The provisional one, which has no config
/// options, settles `provisional` and then waits for `release`.
struct LoadLog {
    provisional: AcpDeferred,
    release: AcpDeferred,
    late: AcpDeferred,
}

impl LoadLog {
    fn of(options: &mut AcpSessionRuntimeOptions) -> Self {
        let log = Self {
            provisional: AcpDeferred::new(),
            release: AcpDeferred::new(),
            late: AcpDeferred::new(),
        };
        let (provisional, release, late) = (
            log.provisional.clone(),
            log.release.clone(),
            log.late.clone(),
        );
        options.request_logger = Some(Arc::new(move |event| {
            if event.method != "session/load" || event.status != AcpSessionRequestStatus::Succeeded
            {
                return ready(()).boxed();
            }
            let has_options = event
                .result
                .is_some_and(|result| result.get("configOptions").is_some());
            if has_options {
                late.succeed(());
                return ready(()).boxed();
            }
            provisional.succeed(());
            let release = release.clone();
            async move { release.wait().await }.boxed()
        }));
        log
    }
}

async fn model(runtime: &AcpSessionRuntime) -> Value {
    let options = within(runtime.get_config_options()).await;
    let model = options.iter().find(|option| option["id"] == "model");
    model.unwrap()["currentValue"].clone()
}

// AcpJsonRpcConnection.test.ts:1234
#[tokio::test]
async fn adopts_config_options_from_a_session_load_response_that_arrives_after_replay_idle() {
    let Some(agents) = Agents::mock().await else {
        return;
    };
    let runtime = agents.make(slow_load(&agents, &[])).await;
    let events = Events::of(&runtime);
    let started = within(runtime.start()).await.unwrap();
    assert_eq!(
        started.session_setup_result["_meta"]["t3SessionLoadReady"],
        "replay_idle"
    );
    events
        .until(|event| event["_tag"] == "ConfigOptionsUpdated")
        .await;
    let options = within(runtime.get_config_options()).await;
    let ids: Vec<_> = options.iter().map(|option| &option["id"]).collect();
    assert_eq!(ids, ["mode", "model"]);
    agents.close(&runtime).await;
}

// AcpJsonRpcConnection.test.ts:1266
#[tokio::test]
async fn drops_a_late_session_load_response_when_a_selection_was_sent_before_it() {
    let Some(agents) = Agents::mock().await else {
        return;
    };
    let hold = [("T3_ACP_HOLD_SET_CONFIG_OPTION_UNTIL_LOAD_REPLY", "1")];
    let mut options = slow_load(&agents, &hold);
    let log = LoadLog::of(&mut options);
    log.release.succeed(());
    let runtime = agents.make(options).await;
    let started = within(runtime.start()).await.unwrap();
    // The agent answers the load before this request, so no config change is visible when the late
    // response arrives.
    within(runtime.set_config_option(
        "model",
        OptionValue::String("gpt-5.4".to_owned()),
        AcpSetConfigOptionOptions::default(),
    ))
    .await
    .unwrap();
    within(log.late.wait()).await;
    let again = within(runtime.start()).await.unwrap();
    assert_eq!(again.session_setup_result, started.session_setup_result);
    assert_eq!(model(&runtime).await, "gpt-5.4");
    agents.close(&runtime).await;
}

// AcpJsonRpcConnection.test.ts:1302
#[tokio::test]
async fn drops_a_late_session_load_response_when_the_agent_changed_mode_before_it() {
    let Some(agents) = Agents::mock().await else {
        return;
    };
    let notify = [("T3_ACP_NOTIFY_MODE_BEFORE_LOAD_REPLY", "code")];
    let mut options = slow_load(&agents, &notify);
    // The mock speaks ACP v2, which has no current_mode_update; decode it as a v1 agent's.
    let changed_mode = AcpDeferred::<()>::new();
    options.transform_session_update = Some({
        let changed_mode = changed_mode.clone();
        Arc::new(move |mut notification| {
            let update = &mut notification["update"];
            if update["sessionUpdate"] == "_t3_unknown"
                && update["originalSessionUpdate"] == "current_mode_update"
            {
                *update = update["raw"].take();
                changed_mode.succeed(());
            }
            notification
        })
    });
    let log = LoadLog::of(&mut options);
    log.release.succeed(());
    let runtime = agents.make(options).await;
    let started = within(runtime.start()).await.unwrap();
    // No mode metadata yet, so the notification leaves the mode state as is.
    assert_eq!(within(runtime.get_mode_state()).await, None);
    within(log.late.wait()).await;
    assert!(changed_mode.is_done());
    let again = within(runtime.start()).await.unwrap();
    assert_eq!(again.session_setup_result, started.session_setup_result);
    assert_eq!(within(runtime.get_mode_state()).await, None);
    agents.close(&runtime).await;
}

// AcpJsonRpcConnection.test.ts:1345
#[tokio::test]
async fn drops_a_late_session_load_response_that_startup_metadata_superseded() {
    let Some(agents) = Agents::mock().await else {
        return;
    };
    let mut options = slow_load(&agents, &[]);
    let log = LoadLog::of(&mut options);
    let runtime = agents.make(options).await;
    let startup = tokio::spawn(runtime.start());
    within(log.provisional.wait()).await;
    within(runtime.request("_test/startup-metadata", json!({})))
        .await
        .unwrap();
    log.release.succeed(());
    within(startup).await.unwrap().unwrap();
    within(log.late.wait()).await;
    let mode = within(runtime.get_mode_state()).await.unwrap();
    assert_eq!(mode.current_mode_id, "code");
    assert_eq!(model(&runtime).await, "gpt-5.4");
    agents.close(&runtime).await;
}

// AcpJsonRpcConnection.test.ts:1388
#[tokio::test]
async fn keeps_active_configuration_after_a_candidate_session_load_fails() {
    let Some(agents) = Agents::mock().await else {
        return;
    };
    let runtime = agents
        .started(&[("T3_ACP_FAIL_LOAD_SESSION_AFTER_CONFIG_REPLAY", "1")])
        .await;
    let before = within(runtime.get_config_options()).await;
    let candidate =
        runtime.load_session("candidate-session", AcpSessionActivationOptions::default());
    let error = within(candidate).await.unwrap_err();
    assert_eq!(error.tag(), "AcpRequestError");
    assert_eq!(within(runtime.get_config_options()).await, before);
    assert!(!before.is_empty());
    assert!(!before.iter().any(|option| option["id"] == "candidate-only"));
    agents.close(&runtime).await;
}

// AcpJsonRpcConnection.test.ts:1419
#[tokio::test]
async fn ignores_session_update_replay_notifications_during_session_load() {
    let Some(agents) = Agents::mock().await else {
        return;
    };
    let mut options = agents.options(&[("T3_ACP_EMIT_LOAD_REPLAY", "1")]);
    options.resume_session_id = Some(SESSION.to_owned());
    let runtime = agents.make(options).await;
    let events = Events::of(&runtime);
    within(runtime.start()).await.unwrap();
    prompt(&runtime, "hi").await.unwrap();
    within(runtime.drain_events()).await;
    assert_eq!(
        tags(&events.all()),
        [
            "PlanUpdated",
            "AssistantItemStarted",
            "ContentDelta",
            "AssistantItemCompleted"
        ]
    );
    agents.close(&runtime).await;
}

fn replayed_load(agents: &Agents, env: &[(&str, &str)]) -> AcpSessionRuntimeOptions {
    let mut replayed = vec![("T3_ACP_EMIT_LOAD_REPLAY", "1")];
    replayed.extend(env);
    AcpSessionRuntimeOptions {
        resume_session_id: Some(SESSION.to_owned()),
        session_load_replay_idle_gap: Some(Duration::from_millis(50)),
        ..agents.options(&replayed)
    }
}

// AcpJsonRpcConnection.test.ts:1457
#[tokio::test]
async fn does_not_prompt_before_session_load_replies_after_replay_goes_idle() {
    let Some(agents) = Agents::mock().await else {
        return;
    };
    let options = replayed_load(
        &agents,
        &[
            ("T3_ACP_LOAD_REPLY_DELAY_MS", "500"),
            ("T3_ACP_REJECT_PROMPT_UNTIL_LOADED", "1"),
        ],
    );
    let runtime = agents.make(options).await;
    within(runtime.start()).await.unwrap();
    let answer = prompt(&runtime, "hi").await.unwrap();
    assert_eq!(answer["stopReason"], "end_turn");
    agents.close(&runtime).await;
}

// AcpJsonRpcConnection.test.ts:1490
#[tokio::test]
async fn treats_replay_idle_as_loaded_when_the_agent_opts_in() {
    let Some(agents) = Agents::mock().await else {
        return;
    };
    let options = AcpSessionRuntimeOptions {
        session_load_replay_idle_readiness: Some(true),
        ..replayed_load(&agents, &[("T3_ACP_LOAD_NEVER_REPLIES", "1")])
    };
    let runtime = agents.make(options).await;
    let started = within(runtime.start()).await.unwrap();
    assert_eq!(
        started.session_setup_result["_meta"]["t3SessionLoadReady"],
        "replay_idle"
    );
    agents.close(&runtime).await;
}

/// A minimal ACP agent: numbered sessions, and a prompt that reports on its own session and on a
/// session nobody opened before it answers. The prompt "ask <session>" asks for permission in that
/// session, and gives the client's reply back as its own answer.
const SHARED_AGENT: &str = r#"
let next = 0;
const asked = new Map();
const send = (message) => process.stdout.write(JSON.stringify({ jsonrpc: "2.0", ...message }) + "\n");
const chunk = (sessionId, text) => send({
  method: "session/update",
  params: { sessionId, update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text } } },
});
let buffer = "";
process.stdin.on("data", (data) => {
  buffer += data;
  let index;
  while ((index = buffer.indexOf("\n")) >= 0) {
    const line = buffer.slice(0, index);
    buffer = buffer.slice(index + 1);
    if (!line.trim()) continue;
    const { id, method, params, result, error } = JSON.parse(line);
    const target = method === "session/prompt" && /^ask (.+)$/.exec(params.prompt[0].text)?.[1];
    if (method === undefined) {
      send({ id: asked.get(id), result: { stopReason: "end_turn", _meta: { reply: result ?? error } } });
    } else if (target) {
      const request = "permission-for-prompt-" + id;
      asked.set(request, id);
      send({ id: request, method: "session/request_permission", params: {
        sessionId: target,
        toolCall: { toolCallId: "tool-of-" + target, title: "Run" },
        options: [{ optionId: "allow", name: "Allow", kind: "allow_once" }],
      } });
    } else if (method === "initialize") {
      send({ id, result: { protocolVersion: 1, agentCapabilities: { loadSession: false }, authMethods: [] } });
    } else if (method === "session/new") {
      send({ id, result: { sessionId: "session-" + ++next } });
    } else if (method === "session/prompt") {
      chunk(params.sessionId, "reply for " + params.sessionId);
      chunk("ghost", "reply for nobody");
      send({ id, result: { stopReason: "end_turn" } });
    } else if (method === "session/close") {
      send({ id, result: {} });
    } else if (id !== undefined) {
      send({ id, error: { code: -32601, message: "Method not found" } });
    }
  }
});
"#;

struct SharedSession {
    runtime: AcpSessionRuntime,
    raw: Arc<Mutex<Vec<Value>>>,
    session_id: String,
}

impl SharedSession {
    /// Opens a session in the subfolder `directory` of the test's own.
    async fn open(
        agents: &Agents,
        pool: Option<&AcpSharedProcessPoolRef>,
        directory: &str,
    ) -> Self {
        let cwd = agents.path(directory);
        std::fs::create_dir_all(&cwd).unwrap();
        let cwd = cwd.to_string_lossy().into_owned();
        let mut options = agents.options(&[]);
        // As the registry resolves it: the spawn carries the session's directory too.
        options.spawn.cwd.clone_from(&cwd);
        options.cwd = cwd;
        options.auth_method_id = None;
        options.shared_processes = pool.cloned();
        let runtime = agents.make(options).await;
        let raw = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&raw);
        runtime
            .handle_session_update(Arc::new(move |notification| {
                locked(&sink).push(notification);
                ready(Ok(())).boxed()
            }))
            .await;
        let session_id = within(runtime.start()).await.unwrap().session_id;
        Self {
            runtime,
            raw,
            session_id,
        }
    }

    fn key(&self) -> Option<String> {
        self.runtime.shared_process_key()
    }

    async fn prompt(&self) {
        prompt(&self.runtime, "hello").await.unwrap();
        within(self.runtime.drain_events()).await;
    }

    fn raw_text(&self) -> Vec<String> {
        locked(&self.raw)
            .iter()
            .filter(|notification| {
                let update = &notification["update"];
                update["sessionUpdate"] == "agent_message_chunk"
                    && update["content"]["type"] == "text"
            })
            .map(|notification| {
                format!(
                    "{}:{}",
                    notification["sessionId"].as_str().unwrap(),
                    notification["update"]["content"]["text"].as_str().unwrap()
                )
            })
            .collect()
    }
}

fn pool(isolate_directories: bool) -> AcpSharedProcessPoolRef {
    make_shared_process_pool(AcpSharedProcessPoolArgs {
        name: "test".to_owned(),
        isolate_directories,
    })
}

fn content(events: &Events) -> Vec<Value> {
    events
        .all()
        .iter()
        .filter(|event| event["_tag"] == "ContentDelta")
        .map(|event| event["text"].clone())
        .collect()
}

// AcpSessionRuntime.sharedProcess.test.ts:140
#[tokio::test]
async fn routes_each_sessions_updates_to_its_own_runtime_on_one_shared_process() {
    let Some(agents) = Agents::scripted(SHARED_AGENT).await else {
        return;
    };
    let pool = pool(true);
    let a = SharedSession::open(&agents, Some(&pool), "one").await;
    let b = SharedSession::open(&agents, Some(&pool), "two").await;

    // Two worktrees, one process, started in neither so it never holds one open.
    let processes = agents.processes();
    assert_eq!(processes.len(), 1);
    let started_in = processes[0].1.canonicalize().unwrap();
    for directory in ["one", "two"] {
        assert_ne!(started_in, agents.path(directory).canonicalize().unwrap());
    }
    assert_ne!(a.session_id, b.session_id);
    assert!(a.key().is_some());
    assert_eq!(a.key(), b.key());

    let (events_a, events_b) = (Events::of(&a.runtime), Events::of(&b.runtime));
    a.prompt().await;
    b.prompt().await;
    for (session, events) in [(&a, &events_a), (&b, &events_b)] {
        let id = &session.session_id;
        assert_eq!(session.raw_text(), [format!("{id}:reply for {id}")]);
        assert_eq!(content(events), [format!("reply for {id}")]);
    }

    // One session closing leaves the process to the other.
    within(a.runtime.dispose()).await;
    b.prompt().await;
    assert_eq!(b.raw_text().len(), 2);
    assert_eq!(agents.processes().len(), 1);
    agents.close(&b.runtime).await;

    // The last session leaving stopped the process; the next session starts a new one.
    let c = SharedSession::open(&agents, Some(&pool), "one").await;
    assert_eq!(agents.processes().len(), 2);
    agents.close(&c.runtime).await;
}

// AcpSessionRuntime.sharedProcess.test.ts:183
#[tokio::test]
async fn never_puts_two_sessions_of_one_directory_on_the_same_process() {
    let Some(agents) = Agents::scripted(SHARED_AGENT).await else {
        return;
    };
    let pool = pool(true);
    let can_join =
        |key: &str, directory: &str| pool.can_join(key, &agents.path(directory).to_string_lossy());
    let first = SharedSession::open(&agents, Some(&pool), "one").await;
    let first_key = first.key().unwrap();
    // Admission can ask the same question the pool answers when it opens a session.
    assert!(!can_join(&first_key, "one"));
    assert!(can_join(&first_key, "two"));
    let same_directory = SharedSession::open(&agents, Some(&pool), "one").await;
    assert_eq!(agents.processes().len(), 2);
    assert_ne!(same_directory.key(), first.key());

    // Another directory joins the first process; a third still joins one of the two.
    let elsewhere = SharedSession::open(&agents, Some(&pool), "two").await;
    assert_eq!(agents.processes().len(), 2);
    assert_eq!(elsewhere.key(), first.key());
    assert!(can_join(&first_key, "two"));
    within(elsewhere.runtime.dispose()).await;
    within(same_directory.runtime.dispose()).await;
    agents.close(&first.runtime).await;
}

// AcpSessionRuntime.sharedProcess.test.ts:207
#[tokio::test]
async fn puts_two_m3_native_sessions_of_one_directory_on_one_process() {
    let Some(agents) = Agents::scripted(SHARED_AGENT).await else {
        return;
    };
    let pool = pool(false);
    let first = SharedSession::open(&agents, Some(&pool), "one").await;
    let first_key = first.key().unwrap();
    // Admission asks the pool the same question; one folder may share for this flavor.
    assert!(pool.can_join(&first_key, &agents.path("one").to_string_lossy()));
    let same_directory = SharedSession::open(&agents, Some(&pool), "one").await;
    assert_eq!(agents.processes().len(), 1);
    assert_eq!(same_directory.key(), Some(first_key));
    within(same_directory.runtime.dispose()).await;
    agents.close(&first.runtime).await;
}

// AcpSessionRuntime.sharedProcess.test.ts:226
#[tokio::test]
async fn starts_one_process_per_session_without_a_pool() {
    let Some(agents) = Agents::scripted(SHARED_AGENT).await else {
        return;
    };
    let a = SharedSession::open(&agents, None, "one").await;
    let b = SharedSession::open(&agents, None, "one").await;
    assert_eq!(agents.processes().len(), 2);
    assert_eq!((a.key(), b.key()), (None, None));
    within(b.runtime.dispose()).await;
    agents.close(&a.runtime).await;
}

/// What a session's permission handler was asked. It answers with its own session's name, once
/// `release` settles.
struct Permissions {
    asked: watch::Receiver<Vec<Value>>,
    release: AcpDeferred,
}

impl Permissions {
    async fn of(session: &SharedSession) -> Self {
        let (sender, asked) = watch::channel(Vec::new());
        let release = AcpDeferred::<()>::new();
        let (released, option) = (release.clone(), format!("from-{}", session.session_id));
        session
            .runtime
            .handle_request_permission(Arc::new(move |request, _| {
                sender.send_modify(|asked| asked.push(request));
                let (released, option) = (released.clone(), option.clone());
                async move {
                    released.wait().await;
                    Ok(json!({ "outcome": { "outcome": "selected", "optionId": option } }))
                }
                .boxed()
            }))
            .await;
        Self { asked, release }
    }

    async fn until_asked(&self) {
        let mut asked = self.asked.clone();
        within(asked.wait_for(|asked| !asked.is_empty()))
            .await
            .unwrap();
    }

    /// The session and the tool of every request.
    fn asked(&self) -> Vec<[String; 2]> {
        let text = |value: &Value| value.as_str().unwrap().to_owned();
        self.asked
            .borrow()
            .iter()
            .map(|request| {
                [
                    text(&request["sessionId"]),
                    text(&request["toolCall"]["toolCallId"]),
                ]
            })
            .collect()
    }
}

/// The reply the agent got to the permission request of this prompt.
async fn permission_reply(prompt: JoinHandle<Result<Value, AcpError>>) -> Value {
    within(prompt).await.unwrap().unwrap()["_meta"]["reply"].take()
}

// Task 28 of #1429: `AcpSessionRuntime.sharedProcess.test.ts` has no permission case.
#[tokio::test]
async fn a_permission_request_reaches_only_the_session_it_names_on_a_shared_process() {
    let Some(agents) = Agents::scripted(SHARED_AGENT).await else {
        return;
    };
    let pool = pool(true);
    let a = SharedSession::open(&agents, Some(&pool), "one").await;
    let b = SharedSession::open(&agents, Some(&pool), "two").await;
    assert_eq!(agents.processes().len(), 1);
    let (asked_a, asked_b) = (Permissions::of(&a).await, Permissions::of(&b).await);
    let ask = |session: &SharedSession, target: &str| {
        start_prompt(&session.runtime, &format!("ask {target}"), None)
    };
    let of = |session: &SharedSession| {
        let id = &session.session_id;
        [id.clone(), format!("tool-of-{id}")]
    };
    let selected = |session: &SharedSession| {
        let option = format!("from-{}", session.session_id);
        json!({ "outcome": { "outcome": "selected", "optionId": option } })
    };

    // Both questions are open at once, and the later one is answered first.
    let prompt_a = ask(&a, &a.session_id);
    asked_a.until_asked().await;
    assert!(asked_b.asked().is_empty());
    let prompt_b = ask(&b, &b.session_id);
    asked_b.until_asked().await;
    asked_b.release.succeed(());
    assert_eq!(permission_reply(prompt_b).await, selected(&b));
    assert!(!prompt_a.is_finished());
    asked_a.release.succeed(());
    assert_eq!(permission_reply(prompt_a).await, selected(&a));
    assert_eq!(asked_a.asked(), [of(&a)]);
    assert_eq!(asked_b.asked(), [of(&b)]);

    // The named session decides, not the one whose prompt is running.
    let crossed = ask(&a, &b.session_id);
    assert_eq!(permission_reply(crossed).await, selected(&b));
    assert_eq!(asked_a.asked(), [of(&a)]);
    assert_eq!(asked_b.asked(), [of(&b), of(&b)]);

    // No session answers for one that nobody opened, nor for one that closed.
    let refused = permission_reply(ask(&a, "ghost")).await;
    assert_eq!(refused["code"], -32602, "{refused}");
    let closed = b.session_id.clone();
    within(b.runtime.dispose()).await;
    let refused = permission_reply(ask(&a, &closed)).await;
    assert_eq!(refused["code"], -32602, "{refused}");
    assert_eq!(asked_a.asked(), [of(&a)]);
    assert_eq!(asked_b.asked().len(), 2);
    agents.close(&a.runtime).await;
}
