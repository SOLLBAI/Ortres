//! Cases of `OpenCode2AdapterV2.test.ts` on requests, reconnects, goals, attachments, T3's MCP
//! server and snapshots, played through an open session.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::replay_support::*;
use crate::provider_core::server_inference_gateway::{
    CredentialLease, InferenceGatewayAccess, ThreadOf,
};
use crate::provider_core::server_provider_adapter::ProviderAdapterV2SessionRuntime as _;
use crate::provider_core::server_runtime_instructions::build_runtime_instructions;
use crate::provider_opencode::server_mcp_server_name::t3_mcp_server_name;
use crate::server_mcp_session::McpProviderSessionConfig;

const PERMISSION: &str = "per_0eb7c4d7e001Pyt8o50Vi4KrOO";
const FORM: &str = "frm_0eb79ab35001fkvFECSh3wYNVD";
const GAP_TEXT: &str = "Sent while the stream was down.";
const MCP_SERVER: &str = "t3-code-c26f2f1fb6fbbcc2";

fn all(parts: impl IntoIterator<Item = Vec<Entry>>) -> Vec<Entry> {
    parts.into_iter().flatten().collect()
}

fn succeeded() -> Vec<Entry> {
    vec![execution(SESSION, "succeeded")]
}

pub(super) fn shell_ask(session_id: &str) -> Value {
    json!({
        "id": PERMISSION,
        "sessionID": session_id,
        "action": "shell",
        "resources": ["echo FIRST"],
        "save": ["echo *"],
        "source": {
            "type": "tool",
            "messageID": "msg_0eb7c4330001dYFQKuTpfD780v",
            "id": "call_1",
        },
    })
}

fn color_form(session_id: &str) -> Value {
    json!({
        "id": FORM,
        "sessionID": session_id,
        "title": "Questions",
        "metadata": { "kind": "question" },
        "fields": [{
            "key": "q0",
            "title": "Color preference",
            "description": "Which color do you prefer?",
            "type": "string",
            "options": [{ "value": "Red", "label": "Red" }],
            "custom": true,
        }],
    })
}

fn permission_reply(session_id: &str, decision: &str) -> Entry {
    let input = json!({
        "sessionID": session_id,
        "requestID": PERMISSION,
        "decision": decision,
    });
    out("permission.reply", input)
}

fn permission_answered(session_id: &str) -> Vec<Entry> {
    vec![
        permission_reply(session_id, "once"),
        reply("permission.reply", Value::Null),
    ]
}

fn form_answered(session_id: &str) -> Vec<Entry> {
    let input = json!({ "sessionID": session_id, "formID": FORM, "answer": { "q0": "Red" } });
    vec![
        out("session.form.reply", input),
        reply("session.form.reply", Value::Null),
    ]
}

fn supervised_turn(thread: &Value) -> Value {
    let mut turn = turn_input(thread);
    turn["runtimePolicy"] = policy(true);
    turn
}

fn asks_shell() -> Vec<Entry> {
    let mut entries = prompted();
    entries.push(event("permission.asked", shell_ask(SESSION)));
    entries
}

fn failure_message(events: &[Value]) -> String {
    let message = &events.last().unwrap()["failure"]["message"];
    message.as_str().unwrap().to_owned()
}

// TS: "stops the requests a session still waits on when a restarted T3 loads it"
#[tokio::test]
async fn stops_the_requests_a_loaded_session_still_waits_on() {
    let mut session = loaded(SESSION);
    session.truncate(2);
    let entries = all([
        opening(),
        session,
        requests_of(
            SESSION,
            json!([shell_ask(SESSION)]),
            json!([color_form(SESSION)]),
        ),
        vec![
            permission_reply(SESSION, "reject"),
            reply("permission.reply", Value::Null),
            out(
                "session.form.cancel",
                json!({ "sessionID": SESSION, "formID": FORM }),
            ),
            reply("session.form.cancel", Value::Null),
        ],
        instructions(SESSION),
        active(&[]),
        vec![event(
            "session.execution.interrupted",
            json!({ "sessionID": SESSION, "reason": "user" }),
        )],
        prompted(),
        vec![execution(SESSION, "started")],
        succeeded(),
    ]);
    // The check of the unsettled session comes before the turn writes its instructions.
    let entries = reorder_instructions(entries);
    let run = Run::open(entries, Options::external()).await;
    let thread = run.resume(provider_thread(), policy(false)).await;
    run.start(turn_input(&thread)).await.unwrap();
    assert_eq!(run.statuses(1).await, ["completed"]);
    run.finish().await;
}

/// Moves the instructions behind the event that follows `session.active`.
fn reorder_instructions(mut entries: Vec<Entry>) -> Vec<Entry> {
    let is_put = |entry: &Entry| {
        matches!(entry, Entry::Out { operation, .. }
            if operation == "session.instructions.entry.put")
    };
    let at = entries.iter().position(is_put).unwrap();
    let put: Vec<Entry> = entries.drain(at..at + 2).collect();
    entries.splice(at + 3..at + 3, put);
    entries
}

// TS: "ends the turn when an answer to its request cannot be delivered"
#[tokio::test]
async fn ends_the_turn_when_an_answer_cannot_be_delivered() {
    let refused = || {
        let body = json!({ "_tag": "UnknownError", "message": "reply failed" });
        vec![
            permission_reply(SESSION, "once"),
            failure("permission.reply", 500, body),
        ]
    };
    let entries = all([asks_shell(), refused(), refused(), interrupted(SESSION)]);
    let (run, thread) = Run::resumed(entries, Options::supervised()).await;
    run.start(supervised_turn(&thread)).await.unwrap();
    let request = run.requests(1).await.remove(0);
    let accept = json!({ "decision": "accept" });
    run.respond(&request["id"], accept).await.unwrap();
    assert_eq!(run.statuses(1).await, ["failed"]);
    assert_eq!(
        failure_message(&run.ended(1).await),
        "OpenCode is waiting on a request Ortres couldn't answer."
    );
    run.finish().await;
}

// TS: "counts an answer to a request OpenCode already dropped as delivered"
#[tokio::test]
async fn counts_an_answer_to_a_dropped_request_as_delivered() {
    let body = json!({
        "_tag": "PermissionNotFoundError",
        "requestID": PERMISSION,
        "message": "Permission request not found",
    });
    let entries = all([
        asks_shell(),
        vec![
            permission_reply(SESSION, "once"),
            failure("permission.reply", 404, body),
        ],
        succeeded(),
    ]);
    let (run, thread) = Run::resumed(entries, Options::supervised()).await;
    run.start(supervised_turn(&thread)).await.unwrap();
    let request = run.requests(1).await.remove(0);
    let accept = json!({ "decision": "accept" });
    run.respond(&request["id"], accept).await.unwrap();
    assert_eq!(run.statuses(1).await, ["completed"]);
    run.finish().await;
}

// TS: "declines a form T3 cannot show with the reason, instead of leaving it open"
#[tokio::test]
async fn declines_a_form_it_cannot_show_with_the_reason() {
    let form = json!({
        "id": FORM,
        "sessionID": SESSION,
        "title": "MCP authorization",
        "metadata": { "kind": "mcp" },
        "fields": [{
            "key": "authorization",
            "type": "external",
            "url": "https://example.com/authorize",
            "title": "Authorize",
        }],
    });
    let entries = all([
        prompted(),
        vec![
            event("form.created", json!({ "form": form })),
            out(
                "session.form.cancel",
                json!({ "sessionID": SESSION, "formID": FORM }),
            ),
            reply("session.form.cancel", Value::Null),
        ],
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(turn_input(&thread)).await.unwrap();
    assert_eq!(run.statuses(1).await, ["failed"]);
    let message = failure_message(&run.ended(1).await);
    assert!(message.contains("asked for a link to open"), "{message}");
    run.finish().await;
}

// TS: "answers an optional multiselect with none and keeps a minimum choice required"
#[tokio::test]
async fn answers_an_optional_multiselect_with_none() {
    let form = json!({
        "id": FORM,
        "sessionID": SESSION,
        "title": "Setup",
        "fields": [
            {
                "key": "extras",
                "type": "multiselect",
                "title": "Extras",
                "options": [
                    { "value": "lint", "label": "Lint" },
                    { "value": "tests", "label": "Tests" },
                ],
            },
            {
                "key": "targets",
                "type": "multiselect",
                "title": "Targets",
                "minItems": 1,
                "options": [{ "value": "web", "label": "Web" }],
            },
        ],
    });
    let answers = json!({ "extras": [], "targets": ["web"] });
    let answered = json!({ "sessionID": SESSION, "formID": FORM, "answer": answers });
    let entries = all([
        prompted(),
        vec![
            execution(SESSION, "started"),
            event("form.created", json!({ "form": form })),
            out("session.form.reply", answered),
            reply("session.form.reply", Value::Null),
        ],
        succeeded(),
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(turn_input(&thread)).await.unwrap();
    let request = run.requests(1).await.remove(0);
    let events = run.until(|_| true).await;
    let asked = rows(&events, "turn_item.updated")
        .into_iter()
        .find(|event| event["turnItem"]["type"] == "user_input_request")
        .unwrap();
    let questions = &asked["turnItem"]["questions"];
    assert_eq!(questions[0]["id"], "extras");
    assert_eq!(questions[0]["required"], Value::Null);
    assert_eq!(questions[1]["id"], "targets");
    assert_eq!(questions[1]["required"], true);
    let response = json!({ "answers": answers });
    run.respond(&request["id"], response).await.unwrap();
    assert_eq!(run.statuses(1).await, ["completed"]);
    run.finish().await;
}

// TS: "asks a subagent's permission request on the parent thread's turn"
#[tokio::test]
async fn asks_a_subagents_permission_on_the_parents_turn() {
    let mut child = child_created(CHILD);
    child["permissions"] = json!(supervised_rules());
    let replied = json!({ "sessionID": CHILD, "requestID": PERMISSION, "reply": "once" });
    let entries = all([
        prompted(),
        vec![
            event("session.created", child),
            event("permission.asked", shell_ask(CHILD)),
        ],
        permission_answered(CHILD),
        vec![event("permission.replied", replied)],
        succeeded(),
    ]);
    let (run, thread) = Run::resumed(entries, Options::supervised()).await;
    run.start(supervised_turn(&thread)).await.unwrap();
    let request = run.requests(1).await.remove(0);
    assert_eq!(request["nativeRequestRef"]["nativeId"], PERMISSION);
    let accept = json!({ "decision": "accept" });
    run.respond(&request["id"], accept).await.unwrap();
    assert_eq!(run.statuses(1).await, ["completed"]);
    run.finish().await;
}

// TS: "keeps 'allow this session' in the session's rules, not OpenCode's saved grants"
#[tokio::test]
async fn keeps_allow_this_session_in_the_sessions_rules() {
    grants("acceptForSession").await;
}

// Own test: OpenCode's own lasting grants would apply to the whole project, so "always" is kept in
// the session's rules too.
#[tokio::test]
async fn keeps_always_allow_in_the_sessions_rules() {
    grants("acceptAlways").await;
}

async fn grants(decision: &str) {
    let mut rules = supervised_rules();
    let grant = json!({ "action": "shell", "resource": "echo *", "effect": "allow" });
    rules.insert(3, grant);
    let entries = all([
        asks_shell(),
        updated(SESSION, json!(rules)),
        permission_answered(SESSION),
        succeeded(),
    ]);
    let (run, thread) = Run::resumed(entries, Options::supervised()).await;
    run.start(supervised_turn(&thread)).await.unwrap();
    let request = run.requests(1).await.remove(0);
    let accept = json!({ "decision": decision });
    run.respond(&request["id"], accept).await.unwrap();
    assert_eq!(run.statuses(1).await, ["completed"]);
    run.finish().await;
}

// Own test: a permission needs a decision, and an answered request is gone.
#[tokio::test]
async fn refuses_answers_without_a_decision_or_to_unknown_requests() {
    let entries = all([asks_shell(), permission_answered(SESSION), succeeded()]);
    let (run, thread) = Run::resumed(entries, Options::supervised()).await;
    run.start(supervised_turn(&thread)).await.unwrap();
    let request = run.requests(1).await.remove(0);
    let undecided = run.respond(&request["id"], json!({})).await.unwrap_err();
    assert!(undecided.to_string().contains("requires a decision"));
    let accept = json!({ "decision": "accept" });
    run.respond(&request["id"], accept.clone()).await.unwrap();
    let again = run.respond(&request["id"], accept).await.unwrap_err();
    assert!(again.to_string().contains("No pending OpenCode request"));
    run.statuses(1).await;
    run.finish().await;
}

fn page(session_id: &str) -> Value {
    json!({ "sessionID": session_id, "order": "desc", "limit": "50" })
}

fn assistant(id: &str, created: u64, content: Value) -> Value {
    json!({
        "id": id,
        "time": { "created": created },
        "type": "assistant",
        "agent": "build",
        "model": { "id": "big-pickle", "providerID": "opencode", "variant": "default" },
        "content": content,
        "finish": "stop",
    })
}

fn said(id: &str, created: u64, text: &str) -> Value {
    json!({ "id": id, "time": { "created": created }, "text": text, "type": "user" })
}

fn idle(id: &str, created: u64) -> Value {
    json!({ "id": id, "time": { "created": created }, "type": "idle", "outcome": "succeeded" })
}

/// The new stream and what `between` reads before the running sessions are asked for.
fn recovered(between: Vec<Entry>, running: &[&str], history: Value) -> Vec<Entry> {
    all([
        vec![Entry::Exit, asked("event.subscribe")],
        between,
        active(running),
        messages(page(SESSION), history),
    ])
}

fn gap_answer() -> Value {
    let tool = json!({
        "type": "tool",
        "id": "call_gap",
        "name": "shell",
        "executed": true,
        "state": {
            "status": "completed",
            "input": { "command": "echo GAP" },
            "content": [{ "type": "text", "text": "GAP" }],
            "metadata": {},
        },
        "time": { "created": 2, "ran": 2, "completed": 2 },
    });
    let text = json!({ "type": "text", "text": GAP_TEXT });
    assistant("msg_assistant_gap", 2, json!([text, tool]))
}

/// `reconnected`.
fn reconnected(running: &[&str], ended: bool) -> Vec<Entry> {
    recovered(Vec::new(), running, gap_history(ended, &[]))
}

fn gap_history(ended: bool, extra: &[Value]) -> Value {
    let mut history = Vec::new();
    if ended {
        history.push(idle("msg_idle_gap", 3));
    }
    history.push(gap_answer());
    history.extend(extra.iter().cloned());
    history.push(said(PROMPT_ID, 1, "hi"));
    json!(history)
}

fn prompt_recorded() -> Vec<Entry> {
    prompted_as(SESSION, PROMPT_ID)
}

fn goal(status: &str) -> Value {
    json!({
        "id": "goal-1",
        "objective": "Write proof.txt",
        "status": status,
        "rounds": 2,
        "maxRounds": 100,
        "boot": "boot-1",
        "updatedAt": 1,
        "reason": "Checked proof.txt",
    })
}

fn goal_changed(goal: Value) -> Entry {
    event(
        "rpc.opencode.goal.changed",
        json!({ "sessionID": SESSION, "goal": goal }),
    )
}

fn goal_read(answer: Value) -> Vec<Entry> {
    vec![asked("rpc.call"), reply("rpc.call", answer)]
}

fn last_goal(events: &[Value]) -> Value {
    let threads = rows(events, "provider_thread.updated");
    threads.last().unwrap()["providerThread"]["goal"].clone()
}

// TS: "reconciles a %s steer after reconnect without losing its execution"
#[tokio::test]
async fn reconciles_a_delivered_steer_after_reconnect() {
    let steer_id = steer_id();
    let history = gap_history(true, &[said(&steer_id, 2, "steered")]);
    let entries = all([
        prompt_recorded(),
        steered_as(SESSION, &steer_id),
        recovered(Vec::new(), &[], history),
        vec![execution(SESSION, "interrupted")],
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(turn_input(&thread)).await.unwrap();
    run.steer(&thread, &turn_id(), "steered").await.unwrap();
    assert_eq!(run.statuses(1).await, ["completed"]);
    run.finish().await;
}

// TS: "reconciles a %s steer after reconnect without losing its execution"
#[tokio::test]
async fn reconciles_a_pending_steer_after_reconnect() {
    let steer_id = steer_id();
    let mut between = goal_read(json!({ "output": { "unreadable": true } }));
    between.extend(empty_shells());
    let entries = all([
        prompt_recorded(),
        vec![goal_changed(goal("active"))],
        steered_as(SESSION, &steer_id),
        recovered(between, &[], gap_history(true, &[])),
        vec![
            execution(SESSION, "started"),
            delivered(SESSION, &steer_id),
            text_ended(SESSION, "msg_delayed_steer", "Steer processed"),
        ],
        succeeded(),
    ]);
    let (run, thread) = Run::resumed(entries, Options::version("2.2.5")).await;
    run.start(turn_input(&thread)).await.unwrap();
    run.steer(&thread, &turn_id(), "steered").await.unwrap();
    let events = run.ended(1).await;
    assert_eq!(run.statuses(1).await, ["completed"]);
    assert!(answers(&events).contains(&json!("Steer processed")));
    run.finish().await;
}

// TS: "does not end a turn from an earlier turn's history when its prompt is not there"
#[tokio::test]
async fn does_not_end_a_turn_from_an_earlier_turns_history() {
    let earlier = "An earlier turn's answer.";
    let content = json!([{ "type": "text", "text": earlier }]);
    let history = json!([
        idle("msg_idle_earlier", 3),
        assistant("msg_assistant_earlier", 2, content),
        said("msg_user_earlier", 1, "earlier"),
    ]);
    let entries = all([prompted(), recovered(Vec::new(), &[], history)]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(turn_input(&thread)).await.unwrap();
    let events = run.ended(1).await;
    assert_eq!(run.statuses(1).await, ["interrupted"]);
    assert!(!answers(&events).contains(&json!(earlier)));
    run.finish().await;
}

// TS: "ends a turn that finished while the stream was down with the server's outcome"
#[tokio::test]
async fn ends_a_turn_that_finished_while_the_stream_was_down() {
    let step = |kind: &str, extra: Value| {
        let mut data = json!({ "sessionID": SESSION, "assistantMessageID": "msg_before_gap" });
        let extra = extra.as_object().unwrap().clone();
        data.as_object_mut().unwrap().extend(extra);
        event(kind, data)
    };
    let started = json!({
        "agent": "build",
        "model": { "id": "big-pickle", "providerID": "opencode", "variant": "default" },
        "started": 1,
    });
    let ended = json!({
        "finish": "tool-calls",
        "cost": 0,
        "tokens": {
            "input": 100,
            "output": 10,
            "reasoning": 0,
            "cache": { "read": 0, "write": 0 },
        },
    });
    let entries = all([
        prompt_recorded(),
        vec![
            step("session.step.started", started),
            step("session.step.ended", ended),
        ],
        reconnected(&[], true),
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(turn_input(&thread)).await.unwrap();
    let events = run.ended(1).await;
    assert_eq!(run.statuses(1).await, ["completed"]);
    let items = rows(&events, "turn_item.updated");
    for kind in ["assistant_message", "command_execution"] {
        assert!(items.iter().any(|event| {
            event["turnItem"]["type"] == kind && event["turnItem"]["status"] == "completed"
        }));
    }
    // Steps that ended during the gap sent no tokens or models, so both stay incomplete.
    let usage = &settled_turns(&events)[0]["turnTokenUsage"];
    assert_eq!(usage["usageStatus"], "partial");
    assert_eq!(usage["inputTokens"], 100);
    assert_eq!(usage["outputTokens"], 10);
    assert_eq!(usage.get("models"), None);
    run.finish().await;
}

// TS: "keeps the usage limit and its reset time when the turn failed while disconnected"
#[tokio::test]
async fn keeps_the_usage_limit_and_reset_time_when_the_turn_failed_while_disconnected() {
    let error = json!({
        "type": "provider.quota",
        "message": "The usage limit has been reached",
        "status": 429,
        "response": {
            "body": "{\"error\":{\"type\":\"usage_limit_reached\",\"resets_at\":1793114741}}",
        },
    });
    let mut in_gap = assistant("msg_assistant_gap", 2, json!([]));
    in_gap["finish"] = json!("error");
    in_gap["error"] = error.clone();
    let mut idle_message = idle("msg_idle_gap", 3);
    idle_message["outcome"] = json!("failed");
    idle_message["error"] = error;
    let history = json!([idle_message, in_gap, said(PROMPT_ID, 1, "hi")]);
    let entries = all([prompt_recorded(), recovered(Vec::new(), &[], history)]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(turn_input(&thread)).await.unwrap();
    let events = run.ended(1).await;
    assert_eq!(run.statuses(1).await, ["failed"]);
    let terminal = events.last().unwrap();
    assert_eq!(terminal["failure"]["class"], "usage_limit");
    assert_eq!(
        terminal["failure"]["message"],
        "The usage limit has been reached"
    );
    assert_eq!(terminal["failure"]["code"], "provider.quota");
    assert_eq!(terminal["failure"]["resetAt"], "2026-10-27T15:25:41.000Z");
    run.finish().await;
}

fn command(name: &str, text: &str, before: Value, answer: Entry) -> Vec<Entry> {
    let newest = json!({ "sessionID": SESSION, "order": "desc", "limit": "1" });
    let sent = json!({ "sessionID": SESSION, "name": name, "text": text });
    all([
        vec![
            asked("command.list"),
            reply("command.list", located(json!([{ "name": name }]))),
        ],
        messages(newest, before),
        vec![out("session.command", sent), answer],
    ])
}

fn command_ran() -> Entry {
    reply("session.command", Value::Null)
}

// TS: "finishes a workspace command whose stream dropped before its inbox event"
#[tokio::test]
async fn finishes_a_command_whose_stream_dropped() {
    let before = idle("msg_idle_before", 1);
    let content = json!([{ "type": "text", "text": "HELLO WORLD" }]);
    let history = json!([
        idle("msg_idle_cmd", 4),
        assistant("msg_assistant_cmd", 3, content),
        said("msg_user_cmd", 2, "Reply with exactly: HELLO WORLD"),
        before,
    ]);
    let entries = all([
        command("git/hello", "WORLD", json!([before]), command_ran()),
        active(&[SESSION]),
        recovered(Vec::new(), &[], history),
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(saying(&thread, "/git/hello WORLD"))
        .await
        .unwrap();
    let events = run.ended(1).await;
    assert_eq!(run.statuses(1).await, ["completed"]);
    assert!(answers(&events).contains(&json!("HELLO WORLD")));
    run.finish().await;
}

fn holding(suffix: &'static str, options: Options) -> (Arc<Holding>, Options) {
    let (holding, hold) = Holding::new(suffix);
    (holding, Options { hold, ..options })
}

// TS: "keeps owned work through a stalled reconciliation without releasing its server"
#[tokio::test]
async fn keeps_owned_work_through_a_stalled_reconciliation() {
    let entries = all([
        prompt_recorded(),
        reconnected(&[SESSION], false),
        no_requests(SESSION),
        succeeded(),
    ]);
    let (held, options) = holding("/message", Options::default());
    let (run, thread) = Run::resumed(entries, options).await;
    run.start(turn_input(&thread)).await.unwrap();
    held.reading().await;
    let events = run.until(|_| true).await;
    assert_eq!(rows(&events, "turn.terminal"), [] as [Value; 0]);
    held.open();
    assert_eq!(run.statuses(1).await, ["completed"]);
    run.finish().await;
}

// TS: "keeps owned work through more than five stalled event subscriptions"
#[tokio::test]
async fn keeps_owned_work_through_stalled_event_subscriptions() {
    let mut restored = reconnected(&[], true);
    restored.splice(1..1, (0..5).map(|_| asked("event.subscribe")));
    let subscriptions = Arc::new(AtomicU32::new(0));
    let counted = Arc::clone(&subscriptions);
    let mut options = Options {
        hold: Arc::new(move |path| {
            if path != "/api/event" {
                return None;
            }
            let count = counted.fetch_add(1, Ordering::SeqCst) + 1;
            (2..=6)
                .contains(&count)
                .then(|| Box::pin(std::future::pending()) as _)
        }),
        ..Options::default()
    };
    options.timeouts.subscription = Duration::from_millis(200);
    let (run, thread) = Run::resumed(all([prompt_recorded(), restored]), options).await;
    run.start(turn_input(&thread)).await.unwrap();
    assert_eq!(run.statuses(1).await, ["completed"]);
    assert_eq!(subscriptions.load(Ordering::SeqCst), 7);
    run.finish().await;
}

// TS: "names each thread's MCP server within OpenCode's limits, one name per thread"
#[test]
fn names_each_threads_mcp_server_within_opencodes_limits() {
    let project = "thread:project:ce04e4e2-6c29-4ff0-a1d7-b089dd63e258";
    let task = "thread:delegated-task:command%3Amcp%3A48bef2bf-6d0e-4f7a-9c3b-2e5d8a1f7c40\
                %3Adelegate-task%3Around";
    let ids = [
        format!("{project}:d3b2d715-c4a1-4b63-bb65-1634c3a3a8c4"),
        format!("{project}:d3b2d715-c4a1-4b63-bb65-1634c3a3a8c5"),
        format!("{task}1"),
        format!("{task}2"),
    ];
    let names = ids.each_ref().map(|id| t3_mcp_server_name(id));
    for name in &names {
        let rest = name.strip_prefix("t3-code-").unwrap();
        assert!((1..=22).contains(&rest.len()));
        let mut characters = rest.chars();
        assert!(characters.all(|it| it.is_ascii_alphanumeric() || "_-".contains(it)));
    }
    assert_eq!(names.iter().collect::<HashSet<_>>().len(), ids.len());
    assert_eq!(ids.each_ref().map(|id| t3_mcp_server_name(id)), names);
    assert_eq!(names[0], "t3-code-63abb5df2b188bdd");
    assert_eq!(t3_mcp_server_name(THREAD), MCP_SERVER);
}

// TS: "reconciles a session deleted after the active snapshot"
#[tokio::test]
async fn reconciles_a_session_deleted_after_the_active_snapshot() {
    let (other_id, other_prompt) = ("ses_other_stalled_session", "msg_other_stalled_prompt");
    let gone = json!({
        "_tag": "SessionNotFoundError",
        "sessionID": SESSION,
        "message": "Deleted during recovery",
    });
    let entries = all([
        loaded(other_id),
        prompt_recorded(),
        instructions(other_id),
        prompted_as(other_id, other_prompt),
        vec![Entry::Exit, asked("event.subscribe")],
        active(&[SESSION, other_id]),
        vec![
            out("message.list", page(SESSION)),
            failure("message.list", 404, gone),
        ],
        messages(page(other_id), json!([said(other_prompt, 1, "hi")])),
        no_requests(other_id),
        vec![execution(other_id, "succeeded")],
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    let other = run.resume(other_thread(other_id), policy(false)).await;
    run.start(turn_input(&thread)).await.unwrap();
    run.start(later_turn(&other, 2)).await.unwrap();
    let events = run.ended(2).await;
    let ended = rows(&events, "turn.terminal");
    assert_eq!(run.statuses(2).await, ["interrupted", "completed"]);
    assert_eq!(ended[0]["threadDisposition"], "broken");
    assert_eq!(ended[0]["providerThreadId"], thread["id"]);
    assert_eq!(ended[1]["providerThreadId"], other["id"]);
    run.finish().await;
}

fn unavailable(status: u16) -> Vec<Entry> {
    let body = json!({ "message": "Unavailable" });
    vec![
        asked("session.active"),
        failure("session.active", status, body),
    ]
}

// TS: "recovers an owned server after more than five HTTP %s reconciliation replies"
#[tokio::test]
async fn recovers_an_owned_server_after_many_refused_replies() {
    for status in [503, 429] {
        let mut recovery = reconnected(&[SESSION], false);
        recovery.splice(2..2, (0..6).flat_map(|_| unavailable(status)));
        let entries = all([
            prompt_recorded(),
            recovery,
            no_requests(SESSION),
            succeeded(),
        ]);
        let (run, thread) = Run::resumed(entries, Options::default()).await;
        run.start(turn_input(&thread)).await.unwrap();
        assert_eq!(run.statuses(1).await, ["completed"]);
        run.finish().await;
    }
}

// TS: "bounds recovery when $server"
#[tokio::test]
async fn bounds_recovery() {
    for (external, status, tries) in [(true, 503, 5), (false, 401, 1)] {
        let mut entries = prompted();
        entries.push(Entry::Exit);
        for _ in 0..tries {
            entries.push(asked("event.subscribe"));
            entries.extend(unavailable(status));
        }
        let options = Options {
            external,
            ..Options::default()
        };
        let (run, thread) = Run::resumed(entries, options).await;
        run.start(turn_input(&thread)).await.unwrap();
        assert_eq!(run.statuses(1).await, ["failed"]);
        run.finish().await;
    }
}

// Own test: TypeScript names no case for a turn sent after the stream was lost for good.
#[tokio::test]
async fn refuses_a_turn_once_the_stream_is_lost_for_good() {
    let mut entries = prompted();
    entries.extend([Entry::Exit, asked("event.subscribe")]);
    entries.extend(unavailable(401));
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(turn_input(&thread)).await.unwrap();
    assert_eq!(run.statuses(1).await, ["failed"]);
    let refused = run.start(later_turn(&thread, 2)).await.unwrap_err();
    assert_eq!(refused.tag(), "ProviderAdapterEventStreamError");
    assert_eq!(run.runtime.provider_session()["status"], "error");
    run.finish().await;
}

/// `source` "lists" finds both requests in the lists; "stream" gets them as events.
async fn restores_requests(from_stream: bool) {
    let (permissions, forms) = if from_stream {
        (json!([]), json!([]))
    } else {
        (json!([shell_ask(SESSION)]), json!([color_form(SESSION)]))
    };
    let mut entries = all([
        prompt_recorded(),
        reconnected(&[SESSION], false),
        requests_of(SESSION, permissions, forms),
    ]);
    if from_stream {
        let form = json!({ "form": color_form(SESSION) });
        let asked = event("permission.asked", shell_ask(SESSION));
        entries.extend([gated(asked, "late-permission"), event("form.created", form)]);
    }
    entries.extend(all([
        permission_answered(SESSION),
        form_answered(SESSION),
        succeeded(),
    ]));
    // Resuming reads the forms too, so only the later read is held.
    let (held, hold) = Holding::new(if from_stream { "/form" } else { "/message" });
    let recovering = Arc::new(AtomicU32::new(0));
    let started = Arc::clone(&recovering);
    let hold: Hold = Arc::new(move |path| {
        if started.load(Ordering::SeqCst) == 0 {
            return None;
        }
        hold(path)
    });
    let options = Options {
        hold,
        ..Options::supervised()
    };
    let (run, thread) = Run::resumed(entries, options).await;
    recovering.store(1, Ordering::SeqCst);
    run.start(supervised_turn(&thread)).await.unwrap();
    held.reading().await;
    if from_stream {
        run.reached("late-permission").await;
        run.release("late-permission");
    }
    let events = run.until(|_| true).await;
    assert_eq!(rows(&events, "runtime_request.updated"), [] as [Value; 0]);
    held.open();
    let requests = run.requests(2).await;
    let accept = json!({ "decision": "accept" });
    run.respond(&requests[0]["id"], accept).await.unwrap();
    let red = json!({ "answers": { "q0": "Red" } });
    run.respond(&requests[1]["id"], red).await.unwrap();
    assert_eq!(run.statuses(1).await, ["completed"]);
    run.finish().await;
}

// TS: "restores approvals and questions from %s after slow recovery"
#[tokio::test]
async fn restores_requests_from_the_lists() {
    restores_requests(false).await;
}

// TS: "restores approvals and questions from %s after slow recovery"
#[tokio::test]
async fn restores_requests_from_the_stream() {
    restores_requests(true).await;
}

// TS: "recovers through a restarted server when the process exits during a history read"
#[tokio::test]
async fn recovers_through_a_restarted_server() {
    let mut again = reconnected(&[], false);
    again.remove(0);
    let entries = all([prompt_recorded(), reconnected(&[SESSION], false), again]);
    let (held, options) = holding("/message", Options::default());
    let (run, thread) = Run::resumed(entries, options).await;
    run.start(turn_input(&thread)).await.unwrap();
    held.reading().await;
    run.exit_server();
    run.dropped("/message").await;
    held.open();
    assert_eq!(run.statuses(1).await, ["interrupted"]);
    run.finish().await;
}

// TS: "releases a recovering session on shutdown without waiting for its HTTP read"
#[tokio::test]
async fn releases_a_recovering_session_on_shutdown() {
    let entries = all([prompt_recorded(), reconnected(&[SESSION], false)]);
    let (held, options) = holding("/message", Options::default());
    let (run, thread) = Run::resumed(entries, options).await;
    run.start(turn_input(&thread)).await.unwrap();
    held.reading().await;
    run.answer(run.runtime.close()).await;
    run.dropped("/message").await;
    run.finish().await;
}

// TS: "honors a confirmed Stop during recovery and ignores its late backfill"
#[tokio::test]
async fn honors_a_confirmed_stop_during_recovery() {
    let entries = all([
        prompt_recorded(),
        reconnected(&[SESSION], false),
        interrupted(SESSION),
        no_requests(SESSION),
        vec![
            execution(SESSION, "interrupted"),
            model_selected(SESSION, "recovered"),
        ],
    ]);
    let (held, options) = holding("/message", Options::default());
    let (run, thread) = Run::resumed(entries, options).await;
    run.start(turn_input(&thread)).await.unwrap();
    held.reading().await;
    run.stop(&thread, &turn_id(), false).await.unwrap();
    run.ended(1).await;
    held.open();
    run.selected("recovered").await;
    let events = run.until(|_| true).await;
    let ended = rows(&events, "turn.terminal");
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0]["status"], "interrupted");
    assert_eq!(answers(&events), [] as [Value; 0]);
    run.finish().await;
}

/// A background child that asks a question, and its parent's turn, which ends.
fn child_asks() -> Vec<Entry> {
    let form = json!({ "form": color_form(CHILD) });
    all([
        background_launch(CHILD),
        vec![execution(CHILD, "started"), event("form.created", form)],
        succeeded(),
    ])
}

// TS: "keeps a background child's question open past its parent's turn end"
#[tokio::test]
async fn keeps_a_background_childs_question_open() {
    let (run, thread) = Run::resumed(child_asks(), Options::default()).await;
    run.start(turn_input(&thread)).await.unwrap();
    let request = run.requests(1).await.remove(0);
    assert_eq!(request["nativeRequestRef"]["nativeId"], FORM);
    let events = run.ended(1).await;
    let retained = json!([request["id"]]);
    assert_eq!(
        events.last().unwrap()["retainedRuntimeRequestIds"],
        retained
    );
    let settled = rows(&events, "provider_turn.updated")
        .into_iter()
        .find(|event| event["providerTurn"]["status"] == "completed")
        .unwrap();
    assert_eq!(settled["retainedRuntimeRequestIds"], retained);
    run.finish().await;
}

// TS: "lets a background child carry on when its question is dismissed with %s"
#[tokio::test]
async fn lets_a_background_child_carry_on_after_a_dismissal() {
    for decision in ["cancel", "decline"] {
        let mut entries = child_asks();
        let dismissed = json!({ "sessionID": CHILD, "formID": FORM, "message": "<string>" });
        entries.extend([
            out("session.form.cancel", dismissed),
            reply("session.form.cancel", Value::Null),
        ]);
        let (run, thread) = Run::resumed(entries, Options::default()).await;
        run.start(turn_input(&thread)).await.unwrap();
        let request = run.requests(1).await.remove(0);
        let answer = json!({ "decision": decision });
        run.respond(&request["id"], answer).await.unwrap();
        run.finish().await;
    }
}

// TS: "keeps a background child's requests when its parent stops during reconciliation"
#[tokio::test]
async fn keeps_a_childs_requests_when_its_parent_stops_during_recovery() {
    let (permission, form) = (shell_ask(CHILD), color_form(CHILD));
    let entries = all([
        background_launch(CHILD),
        vec![
            event("permission.asked", permission.clone()),
            event("form.created", json!({ "form": form })),
        ],
        reconnected(&[SESSION, CHILD], false),
        no_requests(SESSION),
        requests_of(CHILD, json!([permission]), json!([form])),
        interrupted(SESSION),
        vec![model_selected(SESSION, "recovered")],
        permission_answered(CHILD),
        form_answered(CHILD),
    ]);
    let forms: &'static str = Box::leak(format!("/{CHILD}/form").into_boxed_str());
    let (held, options) = holding(forms, Options::default());
    let (run, thread) = Run::resumed(entries, options).await;
    run.start(turn_input(&thread)).await.unwrap();
    held.reading().await;
    run.stop(&thread, &turn_id(), false).await.unwrap();
    held.open();
    run.selected("recovered").await;
    assert!(run.has_background(&thread).await);
    let events = run.until(|_| true).await;
    let latest = |native_id: &str| {
        rows(&events, "runtime_request.updated")
            .into_iter()
            .map(|event| event["runtimeRequest"].clone())
            .rfind(|request| request["nativeRequestRef"]["nativeId"] == native_id)
            .unwrap()
    };
    for (native_id, answer) in [
        (PERMISSION, json!({ "decision": "accept" })),
        (FORM, json!({ "answers": { "q0": "Red" } })),
    ] {
        let request = latest(native_id);
        assert_eq!(request["status"], "pending");
        run.respond(&request["id"], answer).await.unwrap();
    }
    run.finish().await;
}

// TS: "keeps a turn still running after a reconnect open for its next events"
#[tokio::test]
async fn keeps_a_turn_open_after_a_reconnect() {
    let after = "Arrived on the new stream.";
    let entries = all([
        prompt_recorded(),
        reconnected(&[SESSION], false),
        no_requests(SESSION),
        vec![text_ended(SESSION, "msg_assistant_after", after)],
        succeeded(),
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(turn_input(&thread)).await.unwrap();
    let texts = answers(&run.ended(1).await);
    assert!(texts.contains(&json!(GAP_TEXT)));
    assert!(texts.contains(&json!(after)));
    assert_eq!(run.statuses(1).await, ["completed"]);
    run.finish().await;
}

// TS: "replayed tools follow the live rules"
#[tokio::test]
async fn replayed_tools_follow_the_live_rules() {
    let question = json!({
        "type": "tool",
        "id": "call_question",
        "name": "question",
        "executed": true,
        "time": { "created": 2, "ran": 2, "completed": 2 },
        "state": {
            "status": "completed",
            "input": { "questions": [{ "question": "Pick one" }] },
            "content": [{ "type": "text", "text": "Picked" }],
            "metadata": {},
        },
    });
    let shell = json!({
        "type": "tool",
        "id": "call_shell",
        "name": "shell",
        "executed": true,
        "time": { "created": 2, "ran": 2, "completed": 2 },
        "state": {
            "status": "completed",
            "input": { "command": "sleep 600" },
            "content": [{ "type": "text", "text": "Launched" }],
            "metadata": { "shellID": "sh_replayed" },
        },
    });
    let aborted = json!({
        "type": "tool",
        "id": "call_aborted",
        "name": "edit",
        "executed": true,
        "time": { "created": 2, "ran": 2, "completed": 2 },
        "state": {
            "status": "error",
            "input": { "path": "notes.txt" },
            "content": [],
            "metadata": {},
            "error": { "type": "aborted", "message": "The tool was cancelled." },
        },
    });
    let answer = assistant(
        "msg_assistant_replayed",
        2,
        json!([
            { "type": "text", "text": "Working" },
            question,
            shell,
            aborted,
        ]),
    );
    let history = json!([
        idle("msg_idle_replayed", 3),
        answer,
        said(PROMPT_ID, 1, "hi"),
    ]);
    let entries = all([
        prompt_recorded(),
        recovered(Vec::new(), &[], history),
        vec![
            out("shell.output", json!({ "id": "sh_replayed" })),
            reply(
                "shell.output",
                located(json!({ "output": "", "cursor": 0, "size": 0, "truncated": false })),
            ),
        ],
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(turn_input(&thread)).await.unwrap();
    let events = run.ended(1).await;
    let item_of = |native_id: &str| {
        rows(&events, "turn_item.updated")
            .into_iter()
            .filter_map(|mut event| {
                let item = event["turnItem"].take();
                item["nativeItemRef"]["nativeId"]
                    .as_str()
                    .is_some_and(|id| id.ends_with(native_id))
                    .then_some(item)
            })
            .next_back()
    };
    assert!(item_of("call_question").is_none());
    assert_eq!(item_of("sh_replayed").unwrap()["status"], json!("running"));
    assert_eq!(
        item_of("call_aborted").unwrap()["status"],
        json!("interrupted")
    );
    run.finish().await;
}

// TS: "continues a reply still streaming at reconnect from the text already shown"
#[tokio::test]
async fn continues_a_reply_still_streaming_at_reconnect() {
    let delta = |text: &str| {
        let data = json!({
            "sessionID": SESSION,
            "assistantMessageID": "msg_assistant_gap",
            "ordinal": 0,
            "delta": text,
        });
        event("session.text.delta", data)
    };
    // OpenCode saves a block's text only when the block ends.
    let mut streaming = assistant(
        "msg_assistant_gap",
        2,
        json!([{ "type": "text", "text": "" }]),
    );
    streaming.as_object_mut().unwrap().remove("finish");
    let history = json!([streaming, said(PROMPT_ID, 1, "hi")]);
    let entries = all([
        prompt_recorded(),
        vec![delta("Sent before the stream dropped")],
        recovered(Vec::new(), &[SESSION], history),
        no_requests(SESSION),
        vec![delta(" and after it came back.")],
        succeeded(),
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(turn_input(&thread)).await.unwrap();
    let before = "Sent before the stream dropped";
    let after = "Sent before the stream dropped and after it came back.";
    assert_eq!(answers(&run.ended(1).await), [before, before, after, after]);
    run.finish().await;
}

// TS: "shows a permission asked while the stream was down, and answers it"
#[tokio::test]
async fn shows_a_permission_asked_while_the_stream_was_down() {
    let entries = all([
        prompt_recorded(),
        reconnected(&[SESSION], false),
        requests_of(SESSION, json!([shell_ask(SESSION)]), json!([])),
        permission_answered(SESSION),
        succeeded(),
    ]);
    let (run, thread) = Run::resumed(entries, Options::supervised()).await;
    run.start(supervised_turn(&thread)).await.unwrap();
    let request = run.requests(1).await.remove(0);
    assert_eq!(request["nativeRequestRef"]["nativeId"], PERMISSION);
    let accept = json!({ "decision": "accept" });
    run.respond(&request["id"], accept).await.unwrap();
    assert_eq!(run.statuses(1).await, ["completed"]);
    run.finish().await;
}

// TS: "settles a request OpenCode no longer lists after the stream came back"
#[tokio::test]
async fn settles_a_request_opencode_no_longer_lists() {
    let mut start = prompt_recorded();
    start.push(event("permission.asked", shell_ask(SESSION)));
    let entries = all([
        start,
        reconnected(&[SESSION], false),
        no_requests(SESSION),
        succeeded(),
    ]);
    let (run, thread) = Run::resumed(entries, Options::supervised()).await;
    run.start(supervised_turn(&thread)).await.unwrap();
    let events = run.ended(1).await;
    let statuses: Vec<Value> = rows(&events, "runtime_request.updated")
        .iter()
        .map(|event| event["runtimeRequest"]["status"].clone())
        .collect();
    assert_eq!(statuses, ["pending", "cancelled"]);
    assert_eq!(run.statuses(1).await, ["completed"]);
    run.finish().await;
}

// TS: "preserves older OpenCode goal command execution for /goal %s"
#[tokio::test]
async fn preserves_older_goal_command_execution() {
    for control in ["", "pause", "clear", "resume", "Write proof.txt"] {
        let text = "Legacy command finished";
        let entries = all([
            command("goal", control, json!([]), command_ran()),
            active(&[SESSION]),
            vec![text_ended(SESSION, "msg_legacy_goal", text)],
            succeeded(),
        ]);
        let options = Options {
            goal: json!({ "objective": "Saved before downgrade", "status": "active" }),
            ..Options::default()
        };
        let (run, thread) = Run::resumed(entries, options).await;
        let session = run.runtime.provider_session();
        assert_eq!(
            session["capabilities"]["turns"]["supportsNativeGoals"],
            false
        );
        let command = format!("/goal {control}");
        run.start(saying(&thread, command.trim())).await.unwrap();
        let events = run.ended(1).await;
        assert_eq!(run.statuses(1).await, ["completed"]);
        assert!(answers(&events).contains(&json!(text)));
        run.finish().await;
    }
}

// TS: "completes /goal clear when OpenCode has no goal to clear"
#[tokio::test]
async fn completes_goal_clear_without_a_goal() {
    let body = json!({
        "_tag": "CommandExecutionError",
        "command": "goal",
        "message": "No goal is set.",
    });
    let refused = failure("session.command", 500, body);
    let entries = command("goal", "clear", json!([]), refused);
    let (run, thread) = Run::resumed(entries, Options::version("2.2.5")).await;
    run.start(saying(&thread, "/goal clear")).await.unwrap();
    assert_eq!(run.statuses(1).await, ["completed"]);
    run.finish().await;
}

// TS: "reads an existing OpenCode 2.2.5 goal when resuming a session"
#[tokio::test]
async fn reads_an_existing_goal_when_resuming() {
    let read = json!({
        "rpcID": "opencode.goal",
        "method": "get",
        "location[directory]": WORK,
        "input": { "sessionID": SESSION },
    });
    let entries = all([
        opening(),
        loaded(SESSION),
        vec![
            out("rpc.call", read),
            reply("rpc.call", json!({ "output": goal("paused") })),
        ],
        empty_shells(),
    ]);
    let run = Run::open(entries, Options::version("2.2.5")).await;
    let thread = run.resume(provider_thread(), policy(false)).await;
    assert_eq!(
        thread["goal"],
        json!({
            "objective": "Write proof.txt",
            "status": "paused",
            "checks": 2,
            "lastCheck": "Checked proof.txt",
        })
    );
    run.finish().await;
}

async fn keeps_a_goal_turn_open(status: &str, reconnects: bool, silent: bool) {
    let completes = status == "complete";
    let mut entries = all([
        command("goal", "Write proof.txt", json!([]), command_ran()),
        active(&[SESSION]),
        vec![goal_changed(goal("active"))],
        succeeded(),
        goal_read(json!({ "output": goal(if silent { status } else { "active" }) })),
    ]);
    if reconnects {
        let mut between = goal_read(json!({ "output": goal("active") }));
        between.extend(empty_shells());
        entries.extend(recovered(between, &[SESSION], gap_history(false, &[])));
        entries.extend(no_requests(SESSION));
    } else if completes {
        entries.push(execution(SESSION, "started"));
    }
    if !silent {
        entries.push(goal_changed(goal(status)));
    }
    if completes {
        entries.push(text_ended(SESSION, "msg_goal_final", "Final goal output"));
        entries.extend(succeeded());
    }
    let (run, thread) = Run::resumed(entries, Options::version("2.2.5")).await;
    let turn = saying(&thread, "/goal Write proof.txt");
    run.start(turn).await.unwrap();
    let events = run.ended(1).await;
    assert_eq!(run.statuses(1).await, ["completed"]);
    let goals: Vec<Value> = rows(&events, "provider_thread.updated")
        .iter()
        .map(|event| event["providerThread"]["goal"]["status"].clone())
        .collect();
    assert!(goals.contains(&json!("active")));
    assert!(goals.contains(&json!(status)));
    if completes {
        assert!(answers(&events).contains(&json!("Final goal output")));
    }
    run.finish().await;
}

// TS: "keeps an OpenCode goal turn open until $status, with reconnect $reconnect and silent
// $silent"
#[tokio::test]
async fn keeps_a_goal_turn_open_until_its_goal_settles() {
    keeps_a_goal_turn_open("complete", false, false).await;
    keeps_a_goal_turn_open("paused", false, false).await;
    keeps_a_goal_turn_open("complete", true, false).await;
    keeps_a_goal_turn_open("paused", false, true).await;
}

// TS: "does not replace a newer goal event with an older goal RPC response"
#[tokio::test]
async fn does_not_replace_a_newer_goal_with_an_older_read() {
    let paused = goal_changed(goal("paused"));
    let entries = vec![
        asked("rpc.call"),
        paused.clone(),
        gated(paused, "release-goal-read"),
        reply("rpc.call", json!({ "output": goal("active") })),
    ];
    let (run, thread) = Run::resumed(entries, Options::version("2.2.5")).await;
    let change = async {
        run.until(|events| {
            let threads = rows(events, "provider_thread.updated");
            let mut threads = threads.iter();
            threads.any(|event| event["providerThread"]["goal"]["status"] == "paused")
        })
        .await;
        run.release("release-goal-read");
    };
    let (started, ()) = tokio::join!(run.start(saying(&thread, "/goal")), change);
    started.unwrap();
    assert_eq!(last_goal(&run.ended(1).await)["status"], "paused");
    run.finish().await;
}

// TS: "settles a completed execution after reconnect when goal refresh is %s"
#[tokio::test]
async fn settles_a_completed_execution_when_the_goal_refresh_fails() {
    for stalled in [false, true] {
        let mut between = goal_read(if stalled {
            json!("<hang>")
        } else {
            json!({ "output": { "unreadable": true } })
        });
        if stalled {
            between.push(goal_changed(Value::Null));
        }
        between.extend(empty_shells());
        let entries = all([
            prompt_recorded(),
            vec![goal_changed(goal("active"))],
            recovered(between, &[], gap_history(true, &[])),
        ]);
        let mut options = Options::version("2.2.5");
        if stalled {
            options.timeouts.inventory = Duration::from_millis(500);
        }
        let (run, thread) = Run::resumed(entries, options).await;
        run.start(turn_input(&thread)).await.unwrap();
        assert_eq!(run.statuses(1).await, ["completed"]);
        run.finish().await;
    }
}

// TS: "a goal refresh that reconnect supersedes leaves the turn to reconnect's read"
#[tokio::test]
async fn a_superseded_goal_refresh_leaves_the_turn_to_the_reconnect() {
    let elsewhere = || {
        event(
            "rpc.opencode.goal.changed",
            json!({ "sessionID": "ses_elsewhere", "goal": null }),
        )
    };
    let mut between = vec![
        asked("rpc.call"),
        gated(elsewhere(), "reconnect-reading"),
        reply("rpc.call", json!({ "output": goal("active") })),
    ];
    between.extend(empty_shells());
    let entries = all([
        prompt_recorded(),
        vec![goal_changed(goal("active"))],
        succeeded(),
        goal_read(json!("<hang>")),
        vec![gated(elsewhere(), "before-reconnect")],
        recovered(between, &[SESSION], gap_history(false, &[])),
        no_requests(SESSION),
        vec![
            execution(SESSION, "started"),
            text_ended(SESSION, "msg_goal_final", "Final goal output"),
            goal_changed(goal("complete")),
        ],
        succeeded(),
    ]);
    let (run, thread) = Run::resumed(entries, Options::version("2.2.5")).await;
    run.start(turn_input(&thread)).await.unwrap();
    run.reached("before-reconnect").await;
    run.release("before-reconnect");
    run.reached("reconnect-reading").await;
    run.release("reconnect-reading");
    let events = run.ended(1).await;
    assert_eq!(run.statuses(1).await, ["completed"]);
    assert!(answers(&events).contains(&json!("Final goal output")));
    run.finish().await;
}

// TS: "recovers unreadable native goal updates when cached goal is $initial and RPC returns
// $recovered"
#[tokio::test]
async fn recovers_unreadable_goal_updates() {
    for (initial, read, last) in [
        ("active", "paused", "paused"),
        ("paused", "active", "complete"),
        ("active", "unreadable", "active"),
    ] {
        let mut unreadable = goal(initial);
        unreadable["status"] = json!("unknown");
        let output = if read == "unreadable" {
            json!({})
        } else {
            goal(read)
        };
        let changed = vec![goal_changed(goal(initial)), goal_changed(unreadable)];
        let goal_answer = goal_read(json!({ "output": output }));
        // Only an execution that ends after the first answer reads an active goal again.
        let (first, second) = if read == "active" {
            (goal_answer, succeeded())
        } else {
            (succeeded(), goal_answer)
        };
        let mut entries = all([prompt_recorded(), changed, first, second]);
        if read == "active" {
            entries.extend(goal_read(json!({ "output": goal("active") })));
            entries.extend([
                execution(SESSION, "started"),
                text_ended(SESSION, "msg_recovered_goal", "Continued work"),
                goal_changed(goal("complete")),
            ]);
            entries.extend(succeeded());
        }
        let (run, thread) = Run::resumed(entries, Options::version("2.2.5")).await;
        run.start(turn_input(&thread)).await.unwrap();
        let events = run.ended(1).await;
        assert_eq!(run.statuses(1).await, ["completed"]);
        assert_eq!(last_goal(&events)["status"], last);
        let continued = answers(&events).contains(&json!("Continued work"));
        assert_eq!(continued, read == "active");
        run.finish().await;
    }
}

// TS: "a delayed /goal %s response cannot finish its replacement turn"
#[tokio::test]
async fn a_delayed_goal_response_cannot_finish_the_next_turn() {
    for control in ["", "pause", "clear"] {
        let (mut entries, answer) = if control.is_empty() {
            let answer = reply("rpc.call", json!({ "output": goal("paused") }));
            (vec![asked("rpc.call")], answer)
        } else {
            let mut entries = command("goal", control, json!([]), command_ran());
            let answer = entries.pop().unwrap();
            (entries, answer)
        };
        let stopped = json!({ "sessionID": SESSION, "reason": "user" });
        entries.push(event("session.execution.interrupted", stopped));
        entries.extend(prompted());
        entries.extend([
            answer,
            text_ended(SESSION, "msg_replacement", "Replacement still tracked"),
        ]);
        entries.extend(succeeded());
        let (run, thread) = Run::resumed(entries, Options::version("2.2.5")).await;
        let command = format!("/goal {control}");
        let replaced = async {
            run.ended(1).await;
            run.start(later_turn(&thread, 2)).await
        };
        let first = run.start(saying(&thread, command.trim()));
        let (first, second) = tokio::join!(first, replaced);
        first.unwrap();
        second.unwrap();
        assert_eq!(run.statuses(2).await, ["interrupted", "completed"]);
        let events = run.ended(2).await;
        assert!(answers(&events).contains(&json!("Replacement still tracked")));
        run.finish().await;
    }
}

// TS: "settles OpenCode /goal %s without waiting for an execution"
#[tokio::test]
async fn settles_goal_controls_without_an_execution() {
    for control in ["", "pause", "clear"] {
        let left = if control == "clear" {
            Value::Null
        } else {
            goal("paused")
        };
        let entries = if control.is_empty() {
            goal_read(json!({ "output": left }))
        } else {
            let mut entries = command("goal", control, json!([]), command_ran());
            entries.insert(entries.len() - 1, goal_changed(left.clone()));
            entries
        };
        let (run, thread) = Run::resumed(entries, Options::version("2.2.5")).await;
        let command = format!("/goal {control}");
        run.start(saying(&thread, command.trim())).await.unwrap();
        let events = run.ended(1).await;
        assert_eq!(run.statuses(1).await, ["completed"]);
        assert_eq!(last_goal(&events)["status"], left["status"]);
        run.finish().await;
    }
}

/// An attachment, and options whose host keeps it at `/attachments/one`.
fn attached(kind: &str, name: &str, mime_type: &str) -> (Value, Options) {
    let attachment = json!({
        "type": kind,
        "id": "one",
        "name": name,
        "mimeType": mime_type,
        "sizeBytes": 4,
    });
    let path = "/attachments/one".to_owned();
    let options = Options {
        attachments: [("one".to_owned(), path)].into(),
        ..Options::default()
    };
    (attachment, options)
}

// TS: "ends a turn OpenCode no longer runs"
#[tokio::test]
async fn ends_a_turn_opencode_no_longer_runs() {
    let entries = all([
        prompted(),
        vec![execution(SESSION, "started")],
        interrupt(SESSION, json!({ "interrupted": false })),
        active(&[]),
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(turn_input(&thread)).await.unwrap();
    run.stop(&thread, &turn_id(), false).await.unwrap();
    assert_eq!(run.statuses(1).await, ["interrupted"]);
    run.finish().await;
}

// TS: "sends nothing for a turn stopped while extracting document text"
#[tokio::test(flavor = "multi_thread")]
async fn sends_nothing_for_a_turn_stopped_while_extracting_text() {
    let nothing_running = json!({ "interrupted": false });
    let entries = all([instructions(SESSION), interrupt(SESSION, nothing_running)]);
    let (report, mut options) = attached("file", "report.rtf", "application/rtf");
    let held = Holding::text_lookup(&mut options);
    let (run, thread) = Run::resumed(entries, options).await;
    let mut turn = turn_input(&thread);
    turn["message"]["attachments"] = json!([report]);
    let started = tokio::spawn(run.runtime.start_turn(input(turn)));
    held.reading().await;
    run.stop(&thread, &turn_id(), false).await.unwrap();
    held.open();
    run.answer(started).await.unwrap().unwrap();
    assert_eq!(run.statuses(1).await, ["interrupted"]);
    assert_eq!(run.prompts(), [] as [Value; 0]);
    run.finish().await;
}

async fn rejects_a_stopped_steer(held_end: bool, lookup: &str, cancel: bool) {
    let done = "Finished before Stop.";
    let mut entries = prompted();
    entries.push(execution(SESSION, "started"));
    if held_end {
        entries.extend([
            gated(execution(SESSION, "succeeded"), "execution-end"),
            text_ended(SESSION, "msg_finished_before_stop", done),
        ]);
    }
    if !cancel {
        let mut stop = interrupt(SESSION, json!({ "interrupted": !held_end }));
        if held_end {
            let usage = event("session.usage.updated", json!({ "sessionID": SESSION }));
            stop.insert(1, gated(usage, "interrupt-reply"));
        } else {
            stop.push(execution(SESSION, "interrupted"));
        }
        entries.extend(stop);
    }
    entries.extend(prompted());
    entries.push(execution(SESSION, "started"));
    entries.extend(succeeded());
    let (image, mut options) = attached("image", "screen.png", "image/png");
    let held = if lookup == "image" {
        Holding::image_lookup(&mut options)
    } else {
        Holding::text_lookup(&mut options)
    };
    let (run, thread) = Run::resumed(entries, options).await;
    run.start(turn_input(&thread)).await.unwrap();
    let not_sent = "Do not send this image after Stop.";
    let mut steer = steer_input(&thread, &turn_id(), not_sent);
    steer["message"]["attachments"] = json!([image]);
    let steer = tokio::spawn(run.runtime.steer_turn(input(steer)));
    held.reading().await;
    if held_end {
        run.release("execution-end");
        run.until(|events| answers(events).contains(&json!(done)))
            .await;
    }
    if cancel {
        steer.abort();
        held.open();
        assert!(steer.await.unwrap_err().is_cancelled());
    } else {
        let running = turn_id();
        let stop = run.stop(&thread, &running, false);
        let rest = async {
            if held_end {
                run.reached("interrupt-reply").await;
            } else {
                run.ended(1).await;
            }
            held.open();
            let steered = run.answer(steer).await.unwrap().unwrap_err();
            assert_eq!(steered.tag(), "ProviderAdapterProtocolError");
            run.ended(1).await;
            run.release("interrupt-reply");
        };
        let (stopped, ()) = tokio::join!(stop, rest);
        stopped.unwrap();
    }
    run.ended(1).await;
    assert_eq!(run.prompts().len(), 1);
    run.start(later_turn(&thread, 2)).await.unwrap();
    let first = if cancel { "completed" } else { "interrupted" };
    assert_eq!(run.statuses(2).await, [first, "completed"]);
    assert_eq!(run.prompts().len(), 2);
    run.finish().await;
}

// TS: "rejects a steer stopped during attachment resolution (held end: %s, lookup: %s, cancel:
// %s)"
#[tokio::test(flavor = "multi_thread")]
async fn rejects_a_steer_stopped_while_its_attachment_is_resolved() {
    for (held_end, lookup, cancel) in [
        (false, "image", false),
        (true, "image", false),
        (false, "text", false),
        (true, "text", false),
        (true, "image", true),
        (true, "text", true),
    ] {
        rejects_a_stopped_steer(held_end, lookup, cancel).await;
    }
}

async fn sends_attachments(external: bool) {
    let folder = tempfile::Builder::new()
        .prefix("t3 oc2 #images-")
        .tempdir()
        .unwrap();
    let attachment = |id: &str, kind: &str, name: &str, mime_type: &str| {
        json!({
            "type": kind,
            "id": id,
            "name": name,
            "mimeType": mime_type,
            "sizeBytes": 4,
        })
    };
    let screenshot = attachment("one", "image", "screen shot.png", "image/png");
    let chart = attachment("two", "image", "chart.webp", "image/webp");
    let missing = attachment("three", "image", "missing.png", "image/png");
    let unsupported = attachment("four", "image", "diagram.svg", "image/svg+xml");
    let document = attachment("five", "file", "requirements.pdf", "application/pdf");
    let mut options = Options {
        external,
        ..Options::default()
    };
    let mut path_of = |attachment: &Value, exists: bool| {
        let id = attachment["id"].as_str().unwrap();
        let path = folder.path().join(id).to_str().unwrap().to_owned();
        if exists {
            std::fs::write(&path, "data").unwrap();
        }
        options.attachments.insert(id.to_owned(), path.clone());
        path
    };
    let paths = [path_of(&screenshot, true), path_of(&chart, true)];
    let missing_path = path_of(&missing, false);
    let unsupported_path = path_of(&unsupported, true);
    let document_path = path_of(&document, true);
    let steer_id = "msg_recorded_steer_image";
    let entries = all([
        prompted(),
        vec![execution(SESSION, "started")],
        steered_as(SESSION, steer_id),
        vec![delivered(SESSION, steer_id)],
        succeeded(),
    ]);
    let (run, thread) = Run::resumed(entries, options).await;
    let texts = ["What is in this image?", "And this one?"];
    let mut turn = saying(&thread, texts[0]);
    turn["message"]["attachments"] = json!([screenshot, missing, unsupported, document]);
    run.start(turn).await.unwrap();
    let mut steer = steer_input(&thread, &turn_id(), texts[1]);
    steer["message"]["attachments"] = json!([chart, missing, unsupported, document]);
    let steered = run.runtime.steer_turn(input(steer));
    run.answer(steered).await.unwrap();
    assert_eq!(run.statuses(1).await, ["completed"]);
    let prompts = run.prompts();
    for (index, attachment) in [screenshot, chart].iter().enumerate() {
        let (path, name) = (&paths[index], attachment["name"].as_str().unwrap());
        let text = [
            texts[index].to_owned(),
            format!("[Attached image \"{name}\" is saved at: {path}]"),
            format!("[Attached image \"missing.png\" is saved at: {missing_path}]"),
            format!("[Attached image \"diagram.svg\" is saved at: {unsupported_path}]"),
            format!("[Attached file \"requirements.pdf\" is saved at: {document_path}]"),
        ];
        assert_eq!(prompts[index]["text"], text.join("\n\n"));
        if external {
            assert_eq!(prompts[index].get("files"), None);
        } else {
            let uri = reqwest::Url::from_file_path(path).unwrap().to_string();
            assert_eq!(
                prompts[index]["files"],
                json!([{ "uri": uri, "name": name }])
            );
        }
    }
    run.finish().await;
}

// TS: "sends only existing supported images as turn and steer prompt files with path text"
#[tokio::test]
async fn sends_only_existing_supported_images_as_files() {
    sends_attachments(false).await;
}

// TS: "keeps turn and steer attachment paths without local files for external servers"
#[tokio::test]
async fn keeps_attachment_paths_without_files_for_external_servers() {
    sends_attachments(true).await;
}

fn mcp_config(thread_id: &str) -> McpProviderSessionConfig {
    McpProviderSessionConfig {
        environment_id: "environment:opencode2-adapter".to_owned(),
        thread_id: thread_id.to_owned(),
        provider_session_id: "mcp:opencode2-adapter".to_owned(),
        provider_instance_id: "opencode".to_owned(),
        project_id: None,
        agent_profile_id: None,
        endpoint: "http://127.0.0.1:3773/mcp".to_owned(),
        authorization_header: "Bearer thread-credential".to_owned(),
        browser_tools_available: false,
        capabilities: None,
        agent_device_environment: None,
        inference_gateway: None,
        has_pending_wake: None,
    }
}

fn mcp_add(server: &str) -> Entry {
    let config = json!({
        "type": "remote",
        "url": "http://127.0.0.1:3773/mcp",
        "headers": { "Authorization": "Bearer thread-credential" },
        "oauth": false,
    });
    let input = json!({ "server": server, "location[directory]": WORK, "config": config });
    out("mcp.add", input)
}

fn mcp_removed(server: &str) -> Vec<Entry> {
    vec![
        out(
            "mcp.remove",
            json!({ "server": server, "location[directory]": WORK }),
        ),
        reply("mcp.remove", Value::Null),
    ]
}

fn plain_instructions() -> String {
    let model = Some("opencode/big-pickle");
    build_runtime_instructions("OpenCode", model, None, None, None, None)
}

fn instructions_put(value: &str) -> Vec<Entry> {
    let input = json!({ "sessionID": SESSION, "key": "t3-code", "value": value });
    vec![
        out("session.instructions.entry.put", input),
        reply("session.instructions.entry.put", Value::Null),
    ]
}

// TS: "re-registers T3 MCP each turn and drops its instructions when adding fails"
#[tokio::test]
async fn re_registers_t3_mcp_each_turn() {
    let body = json!({ "message": "MCP unavailable" });
    let entries = all([
        vec![mcp_add(MCP_SERVER), reply("mcp.add", Value::Null)],
        prompted(),
        succeeded(),
        vec![mcp_add(MCP_SERVER), failure("mcp.add", 500, body)],
        instructions_put(&plain_instructions()),
        prompted(),
        succeeded(),
        mcp_removed(MCP_SERVER),
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.mcp_sessions.set(mcp_config(THREAD));
    let settle = super::OpenCode2Timeouts::default().mcp_tool_reload_settle;
    let begun = std::time::Instant::now();
    run.start(turn_input(&thread)).await.unwrap();
    // OpenCode before 2.2.6 loads a newly added server's tools after a debounce.
    assert!(begun.elapsed() >= settle);
    run.ended(1).await;
    run.start(later_turn(&thread, 2)).await.unwrap();
    assert_eq!(run.statuses(2).await, ["completed", "completed"]);
    run.answer(run.runtime.close()).await;
    run.finish().await;
}

// TS: "puts the agent profile in the session instructions and takes it out again"
#[tokio::test]
async fn puts_the_agent_profile_in_the_instructions_and_takes_it_out() {
    let plain = plain_instructions();
    let profile = "<agent_profile>Only flag real bugs.</agent_profile>";
    let entries = all([
        prompted(),
        succeeded(),
        instructions_put(&format!("{plain}\n\n{profile}")),
        prompted(),
        succeeded(),
        instructions_put(&plain),
        prompted(),
        succeeded(),
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    for ordinal in 1..=3 {
        let mut turn = later_turn(&thread, ordinal);
        if ordinal == 2 {
            turn["appContext"] = json!([
                { "key": "agent_profile", "text": "Only flag real bugs.", "trusted": true },
                { "key": "mcp_app_item-1", "text": "Pressed: blue" },
            ]);
        }
        run.start(turn).await.unwrap();
        run.ended(ordinal as usize).await;
    }
    run.finish().await;
}

// TS: "registers a long thread id's MCP server under a name OpenCode accepts"
#[tokio::test]
async fn registers_a_long_thread_ids_mcp_server() {
    let child = "thread:delegated-task:command%3Amcp%3A48bef2bf-6d0e-4f7a-9c3b-2e5d8a1f7c40\
                 %3Adelegate-task%3Asubproject-b-round1";
    let server = "t3-code-aa73fa1e03099934";
    let mut info = session_info(SESSION);
    info["permissions"] = json!([
        { "action": "*", "resource": "*", "effect": "allow" },
        { "action": "t3-code-*", "resource": "*", "effect": "deny" },
        { "action": format!("{server}_*"), "resource": "*", "effect": "allow" },
    ]);
    let mut session = loaded(SESSION);
    session[1] = reply_data("session.get", info);
    let entries = with_instructions(all([
        opening(),
        session,
        vec![mcp_add(server), reply("mcp.add", Value::Null)],
        prompted(),
        succeeded(),
        mcp_removed(server),
    ]));
    let run = Run::open(entries, Options::default()).await;
    run.mcp_sessions.set(mcp_config(child));
    let mut thread = provider_thread();
    thread["appThreadId"] = json!(child);
    let resumed = run.runtime.resume_thread(input(json!({
        "providerThread": thread,
        "threadId": child,
        "modelSelection": big_pickle(),
        "runtimePolicy": policy(false),
    })));
    let thread = run.answer(resumed).await.unwrap();
    let mut turn = turn_input(&thread);
    turn["threadId"] = json!(child);
    run.start(turn).await.unwrap();
    assert_eq!(run.statuses(1).await, ["completed"]);
    let unload = json!({ "providerThread": thread });
    let unloaded = run.runtime.unload_thread(input(unload)).unwrap();
    run.answer(unloaded).await.unwrap();
    run.finish().await;
}

// TS: "keeps background subagents running when a turn is interrupted to restart it", its MCP
// results: they live under the root thread and outlive its turn.
#[tokio::test]
async fn keeps_a_childs_tool_results_when_its_parent_stops() {
    let entries = all([
        background_launch(CHILD),
        interrupted(SESSION),
        vec![execution(SESSION, "interrupted")],
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(turn_input(&thread)).await.unwrap();
    run.until(|events| !rows(events, "subagent.updated").is_empty())
        .await;
    let (tool, sent) = ("t3_thread_list", json!({ "limit": 1 }));
    let output = json!({ "threads": [] });
    run.mcp_sessions
        .record_tool_result(THREAD, tool, &sent, &output, None, None);
    run.stop(&thread, &turn_id(), false).await.unwrap();
    run.ended(1).await;
    let kept = run.mcp_sessions.take_tool_result(THREAD, tool, &sent, None);
    assert_eq!(kept, Some(output));
    run.finish().await;
}

// TS: "names a session's thread for gateway attribution while the thread is loaded"
#[tokio::test]
async fn names_a_sessions_thread_for_the_gateway_while_loaded() {
    let lookup: Arc<Mutex<Option<ThreadOf>>> = Arc::default();
    let attributed = Arc::clone(&lookup);
    let gateway = InferenceGatewayAccess {
        resolve: Arc::new(|_, _| unreachable!()),
        managed_server: Arc::new(|_, _| unreachable!()),
        background_credential: Arc::new(|_, _| unreachable!()),
        instance_credential: Arc::new(|_, _| unreachable!()),
        attribute_sessions: Arc::new(move |instance_id, thread_of| {
            assert_eq!(instance_id, "opencode");
            *attributed.lock().unwrap() = Some(thread_of);
            let attributed = Arc::clone(&attributed);
            let lease = CredentialLease::new(move || {
                *attributed.lock().unwrap() = None;
                Box::pin(std::future::ready(()))
            });
            Box::pin(std::future::ready(lease))
        }),
    };
    let options = Options {
        gateway: Some(gateway),
        ..Options::default()
    };
    let (run, thread) = Run::resumed(Vec::new(), options).await;
    let thread_of = |session_id: &str| {
        let lookup = lookup.lock().unwrap().clone().unwrap();
        lookup(session_id)
    };
    assert_eq!(thread_of(SESSION).as_deref(), Some(THREAD));
    assert_eq!(thread_of("ses_other"), None);
    let unload = json!({ "providerThread": thread });
    let unloaded = run.runtime.unload_thread(input(unload)).unwrap();
    run.answer(unloaded).await.unwrap();
    assert_eq!(thread_of(SESSION), None);
    run.finish().await;
    assert!(lookup.lock().unwrap().is_none());
}

// TS: "reads user and assistant text from the session's message list"
#[tokio::test]
async fn reads_a_snapshot_from_the_message_list() {
    let question = "Is 391 prime?";
    let answer = "391 is not prime: it's the product 17 × 23.";
    let content = json!([
        { "type": "reasoning", "text": "Check divisibility up to sqrt(391)." },
        { "type": "text", "text": answer },
    ]);
    let history = json!([
        said("msg_question", 1_790_656_585_885, question),
        assistant("msg_answer", 1_790_656_585_925, content),
        idle("msg_idle", 1_790_656_590_745),
    ]);
    let read = json!({ "sessionID": SESSION, "order": "asc", "limit": "100" });
    let entries = all([opening(), messages(read, history)]);
    let run = Run::open(entries, Options::default()).await;
    let snapshot = json!({ "providerThread": provider_thread() });
    let snapshot = run.runtime.read_thread_snapshot(input(snapshot));
    let snapshot = run.answer(snapshot).await.unwrap();
    let shown: Vec<(Value, Value)> = snapshot
        .messages
        .iter()
        .map(|message| (message["role"].clone(), message["text"].clone()))
        .collect();
    assert_eq!(
        shown,
        [
            (json!("user"), json!(question)),
            (json!("assistant"), json!(answer)),
        ]
    );
    let head = &snapshot.provider_thread["nativeConversationHeadRef"];
    assert_eq!(head["nativeId"], "msg_question");
    run.finish().await;
}

// TS: "ends the turn when its terminal event is one this build cannot decode"
#[tokio::test]
async fn ends_the_turn_on_a_terminal_event_it_cannot_decode() {
    let unknown = json!({ "sessionID": SESSION, "reason": "budget" });
    let mut entries = prompted();
    entries.push(event("session.execution.interrupted", unknown));
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(turn_input(&thread)).await.unwrap();
    assert_eq!(run.statuses(1).await, ["interrupted"]);
    run.finish().await;
}

// TS: "keeps a turn running through a start event this build cannot decode"
#[tokio::test]
async fn keeps_a_turn_running_through_a_start_event_it_cannot_decode() {
    let mut started = execution(SESSION, "started");
    if let Entry::Event { event, .. } = &mut started {
        event["durable"] = json!("not-an-envelope");
    }
    let entries = all([
        prompted(),
        vec![started, text_ended(SESSION, "msg_done", "DONE")],
        succeeded(),
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(turn_input(&thread)).await.unwrap();
    let events = run.ended(1).await;
    assert_eq!(run.statuses(1).await, ["completed"]);
    assert!(answers(&events).contains(&json!("DONE")));
    run.finish().await;
}
