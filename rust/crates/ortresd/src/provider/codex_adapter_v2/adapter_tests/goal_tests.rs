//! `/goal`.

use std::sync::Arc;

use futures::FutureExt as _;
use ortres_provider::codex_developer_instructions::T3CodeToolAvailability;
use ortres_provider::provider_adapter_input::ProviderAdapterV2SteerInput;
use ortres_provider::provider_core::server_id_allocator::derive;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::super::params::{CodexTurnStartInput, build_codex_turn_start_params};
use super::failure_tests::{failed, retrying};
use super::harness::{
    Entry, Harness, Setup, delayed, exchange, expect, held, labelled, model_selection, notify,
    of_type, preamble, replay_turn, runtime_policy, thread_config, turn_completed, turn_items,
    with_id,
};
use super::thread_tests::{mcp_session, resume};

const THREAD: &str = "goal-thread";
const TURN: &str = "goal-turn";
const NEXT_TURN: &str = "goal-turn-2";
const OBJECTIVE: &str = "Ship the feature";
const PROMPT: &str = "Keep going";

/// `codexGoal`.
fn goal(status: &str, tokens_used: u64) -> Value {
    json!({
        "threadId": THREAD,
        "objective": OBJECTIVE,
        "status": status,
        "tokenBudget": null,
        "tokensUsed": tokens_used,
        "timeUsedSeconds": 3,
        "createdAt": 1_782_622_440,
        "updatedAt": 1_782_622_450,
    })
}

fn updated(goal: Value) -> Entry {
    notify(
        "thread/goal/updated",
        json!({ "threadId": THREAD, "turnId": null, "goal": goal }),
    )
}

fn started(turn: &str) -> Entry {
    notify(
        "turn/started",
        json!({ "threadId": THREAD, "turn": replay_turn(turn, "inProgress") }),
    )
}

/// `thread/goal/get`.
fn read(id: u64, goal: Value) -> [Entry; 2] {
    exchange(
        id,
        "thread/goal/get",
        json!({ "threadId": THREAD }),
        json!({ "result": { "goal": goal } }),
    )
}

/// `thread/goal/set` of the status alone.
fn change(id: u64, status: &str, goal: Value) -> [Entry; 2] {
    exchange(
        id,
        "thread/goal/set",
        json!({ "threadId": THREAD, "status": status }),
        json!({ "result": { "goal": goal } }),
    )
}

fn interrupt(id: u64, turn: &str) -> [Entry; 2] {
    exchange(
        id,
        "turn/interrupt",
        json!({ "threadId": THREAD, "turnId": turn }),
        json!({ "result": {} }),
    )
}

fn session_start() -> Vec<Entry> {
    preamble(THREAD, "unused", "unused")[..5].to_vec()
}

/// The request that starts `turn`, its answer and its start.
fn turn_start(id: u64, turn: &str, prompt: &str) -> [Entry; 3] {
    let script = preamble(THREAD, turn, prompt);
    [
        with_id(&script[5], id),
        with_id(&script[6], id),
        script[7].clone(),
    ]
}

/// A turn that completes while the thread's goal is active.
fn held_run() -> Vec<Entry> {
    let mut entries = preamble(THREAD, TURN, PROMPT);
    entries.push(updated(goal("active", 10)));
    entries.push(turn_completed(THREAD, TURN, "completed"));
    entries
}

async fn until_tokens(harness: &Harness, tokens: u64) {
    harness
        .until_events(|events| {
            of_type(events, "provider_thread.updated")
                .iter()
                .any(|event| event["providerThread"]["goal"]["tokensUsed"] == tokens)
        })
        .await;
}

/// `providerGoals`.
fn goals(events: &[Value]) -> Vec<Value> {
    of_type(events, "provider_thread.updated")
        .iter()
        .map(|event| event["providerThread"]["goal"]["status"].clone())
        .collect()
}

fn terminals(harness: &Harness) -> Vec<(Value, Value)> {
    harness
        .terminals()
        .iter()
        .map(|event| (event["providerTurnId"].clone(), event["status"].clone()))
        .collect()
}

fn terminal(turn: &str, status: &str) -> (Value, Value) {
    (json!(derive::provider_turn("codex", turn)), json!(status))
}

fn turn_records(harness: &Harness) -> Vec<Value> {
    of_type(&harness.events(), "provider_turn.updated")
        .iter()
        .map(|event| event["providerTurn"].clone())
        .collect()
}

/// `This thread's goal is already set. …`
fn goal_prompt(objective: &str) -> String {
    format!(
        "This thread's goal is already set. Do not call create_goal. Start working on it now: {objective}"
    )
}

// CodexAdapterV2.test.ts:12601
#[tokio::test]
async fn keeps_a_goal_run_open_across_the_turns_codex_continues() {
    let mut entries = session_start();
    entries.extend(read(3, Value::Null));
    entries.extend(exchange(
        4,
        "thread/goal/set",
        json!({ "threadId": THREAD, "objective": OBJECTIVE, "status": "paused" }),
        json!({ "result": { "goal": goal("paused", 0) } }),
    ));
    entries.extend(turn_start(5, TURN, &goal_prompt(OBJECTIVE)));
    entries.extend(change(6, "active", goal("active", 0)));
    entries.extend([
        updated(goal("active", 0)),
        turn_completed(THREAD, TURN, "completed"),
        started(NEXT_TURN),
        updated(goal("complete", 1200)),
        turn_completed(THREAD, NEXT_TURN, "completed"),
    ]);
    let harness = Setup::new("goal-continuation", entries).start().await;
    harness
        .run_turn("goal-attempt", &format!("/goal {OBJECTIVE}"))
        .await;
    harness.await_terminals(1).await;
    assert_eq!(terminals(&harness), [terminal(NEXT_TURN, "completed")]);
    let running: Vec<_> = turn_records(&harness)
        .into_iter()
        .filter(|turn| turn["status"] == "running")
        .map(|turn| {
            (
                turn["id"].clone(),
                turn["runAttemptId"].clone(),
                turn["ordinal"].clone(),
            )
        })
        .collect();
    let attempt = json!("goal-attempt");
    assert_eq!(
        running,
        [
            (terminal(TURN, "").0, attempt.clone(), json!(1)),
            (terminal(NEXT_TURN, "").0, attempt, json!(2)),
        ]
    );
    // The goal is set paused until its first turn starts; only the result shows.
    let goals = goals(&harness.events());
    assert!(!goals.contains(&json!("paused")), "{goals:?}");
    assert_eq!(goals.last().unwrap(), "complete");
}

// CodexAdapterV2.test.ts:12700
#[tokio::test]
async fn refuses_an_oversized_objective_before_any_goal_request() {
    let harness = Setup::new("goal-oversized", session_start()).start().await;
    let input = harness.turn("goal-attempt", &format!("/goal {}", "x".repeat(4001)));
    let refused = harness.session.start_turn(input).await.unwrap_err();
    let cause = refused.to_cause()["cause"].clone();
    assert_eq!(cause["_tag"], "CodexGoalObjectiveTooLongError");
    let message = cause["message"].as_str().unwrap();
    assert!(
        message.contains("4001") && message.contains("4000"),
        "{message}"
    );
    for method in ["thread/goal/get", "thread/goal/set", "turn/start"] {
        assert_eq!(harness.seen.params_of(method), Vec::<Value>::new());
    }
}

// CodexAdapterV2.test.ts:12739
#[tokio::test]
async fn sends_an_objective_at_the_limit_unchanged() {
    let objective = "y".repeat(4000);
    let goal = |status: &str| {
        let mut goal = goal(status, 0);
        goal["objective"] = json!(objective);
        goal
    };
    let mut entries = session_start();
    entries.extend(read(3, Value::Null));
    entries.extend(exchange(
        4,
        "thread/goal/set",
        json!({ "threadId": THREAD, "objective": objective, "status": "paused" }),
        json!({ "result": { "goal": goal("paused") } }),
    ));
    entries.extend(turn_start(5, TURN, &goal_prompt(&objective)));
    entries.extend(change(6, "active", goal("active")));
    entries.push(updated(goal("complete")));
    entries.push(turn_completed(THREAD, TURN, "completed"));
    let harness = Setup::new("goal-at-limit", entries).start().await;
    harness
        .run_turn("goal-attempt", &format!("/goal {objective}"))
        .await;
    harness.await_terminals(1).await;
    assert_eq!(harness.terminal_statuses(), ["completed"]);
}

// CodexAdapterV2.test.ts:12801
#[tokio::test]
async fn settles_a_held_run_when_a_stop_comes_between_two_turns() {
    let mut entries = held_run();
    entries.push(updated(goal("active", 11)));
    entries.extend(change(4, "paused", goal("paused", 10)));
    entries.push(updated(goal("paused", 10)));
    let harness = Setup::new("goal-stop-between-turns", entries).start().await;
    harness.run_turn("goal-hold-attempt", PROMPT).await;
    until_tokens(&harness, 11).await;
    let statuses = || -> Vec<Value> {
        let records = turn_records(&harness);
        records.iter().map(|turn| turn["status"].clone()).collect()
    };
    assert_eq!(statuses(), ["running"]);
    assert_eq!(harness.terminals(), Vec::<Value>::new());
    harness.interrupt(TURN).await.unwrap();
    harness.await_terminals(1).await;
    assert_eq!(
        harness.seen.params_of("turn/interrupt"),
        Vec::<Value>::new()
    );
    assert_eq!(statuses(), ["running", "completed"]);
    assert_eq!(harness.terminal_statuses(), ["interrupted"]);
}

// CodexAdapterV2.test.ts:12898
#[tokio::test]
async fn moves_a_stop_of_an_earlier_goal_turn_to_the_one_codex_continued_with() {
    let mut entries = held_run();
    entries.push(started(NEXT_TURN));
    entries.push(updated(goal("active", 11)));
    entries.extend(change(4, "paused", goal("paused", 11)));
    entries.extend(interrupt(5, NEXT_TURN));
    entries.push(turn_completed(THREAD, NEXT_TURN, "interrupted"));
    let harness = Setup::new("goal-stop-after-continuation", entries)
        .start()
        .await;
    harness.run_turn("goal-successor-attempt", PROMPT).await;
    until_tokens(&harness, 11).await;
    let mut stop = harness.stop_of(TURN);
    stop.request_runtime_restart = Some(true);
    harness.session.interrupt_turn(stop).await.unwrap();
    harness.await_terminals(1).await;
    assert_eq!(harness.terminal_statuses(), ["interrupted"]);
}

// CodexAdapterV2.test.ts:12984
#[tokio::test(start_paused = true)]
async fn pauses_a_goal_codex_does_not_continue_before_its_run_settles() {
    let mut entries = held_run();
    entries.push(updated(goal("active", 11)));
    entries.extend(change(4, "paused", goal("paused", 11)));
    let harness = Setup::new("goal-continuation-expired", entries)
        .start()
        .await;
    harness.run_turn("goal-expired-attempt", PROMPT).await;
    until_tokens(&harness, 11).await;
    assert_eq!(harness.terminals(), Vec::<Value>::new());
    harness.await_terminals(1).await;
    assert_eq!(goals(&harness.events()), ["active", "active", "paused"]);
    assert_eq!(harness.terminal_statuses(), ["completed"]);
}

// CodexAdapterV2.test.ts:13052
#[tokio::test(start_paused = true)]
async fn pauses_a_goal_at_once_while_a_delegated_task_will_wake_the_thread() {
    let with_mcp = |id: u64, turn: &str, text: &str| {
        let params = build_codex_turn_start_params(&CodexTurnStartInput {
            native_thread_id: THREAD,
            codex_input: &[json!({ "type": "text", "text": text })],
            runtime_policy: &runtime_policy(),
            model_selection: &model_selection(),
            models: &[],
            t3_mcp: Some(T3CodeToolAvailability {
                browser: true,
                device: false,
            }),
            omit_service_tier: false,
            app_context: &[],
            cyber_access: None,
            configured_reasoning_summary: None,
        })
        .unwrap();
        let [_, answered, started] = turn_start(id, turn, text);
        [expect(id, "turn/start", params), answered, started]
    };
    let mut entries = session_start();
    entries.extend(with_mcp(3, TURN, "Delegate and wait"));
    entries.push(updated(goal("active", 10)));
    entries.push(turn_completed(THREAD, TURN, "completed"));
    // Codex continues before the wake lookup answers.
    entries.push(started(NEXT_TURN));
    entries.extend(change(4, "paused", goal("paused", 10)));
    entries.extend(change(5, "paused", goal("paused", 10)));
    entries.extend(interrupt(6, NEXT_TURN));
    entries.extend(read(7, goal("paused", 10)));
    entries.extend(with_mcp(8, "wake-turn", "Child finished"));
    entries.extend(change(9, "active", goal("active", 10)));
    entries.push(updated(goal("active", 10)));
    let setup = Setup::new("goal-paused-for-wake", entries);
    let sessions = setup.mcp_sessions.clone();
    let (looked_up, lookup) = tokio::sync::watch::channel(false);
    let (answer, answered) = tokio::sync::watch::channel(false);
    let looked_up = Arc::new(looked_up);
    let mut mcp_session = mcp_session(&setup);
    mcp_session.has_pending_wake = Some(Arc::new(move || {
        let (looked_up, mut answered) = (Arc::clone(&looked_up), answered.clone());
        async move {
            looked_up.send_replace(true);
            let _ = answered.wait_for(|answered| *answered).await;
            true
        }
        .boxed()
    }));
    let harness = setup.start().await;
    sessions.set(mcp_session);
    harness.run_turn("goal-attempt", "Delegate and wait").await;
    let mut lookup = lookup;
    lookup.wait_for(|started| *started).await.unwrap();
    let before = tokio::time::Instant::now();
    answer.send_replace(true);
    harness.await_terminals(1).await;
    // It does not wait for the next turn of the goal.
    assert_eq!(before.elapsed().as_secs(), 0);
    assert_eq!(goals(&harness.events()), ["active", "paused"]);
    assert_eq!(harness.terminal_statuses(), ["completed"]);
    harness.until_sent("turn/interrupt", 1).await;
    let running: Vec<_> = turn_records(&harness)
        .into_iter()
        .filter(|turn| turn["status"] == "running")
        .map(|turn| turn["ordinal"].clone())
        .collect();
    assert_eq!(running, [json!(1)]);

    // Looking at the goal must not cancel its resume on the wake.
    harness.run_turn("goal-show-attempt", "/goal").await;
    harness
        .run_turn("goal-wake-attempt", "Child finished")
        .await;
    harness
        .until_events(|events| goals(events).last().is_some_and(|goal| goal == "active"))
        .await;
}

// CodexAdapterV2.test.ts:13191
#[tokio::test(start_paused = true)]
async fn stops_a_turn_codex_starts_while_the_expired_goal_is_paused() {
    let mut entries = held_run();
    entries.push(updated(goal("active", 11)));
    let [pause, paused] = change(4, "paused", goal("paused", 11));
    entries.extend([pause, updated(goal("paused", 11)), started(NEXT_TURN)]);
    entries.extend(change(5, "paused", goal("paused", 11)));
    entries.extend(interrupt(6, NEXT_TURN));
    entries.push(paused);
    let harness = Setup::new("goal-continuation-during-expiry", entries)
        .start()
        .await;
    harness.run_turn("goal-race-attempt", PROMPT).await;
    harness.await_terminals(1).await;
    assert_eq!(terminals(&harness), [terminal(TURN, "completed")]);
    assert_eq!(goals(&harness.events()).last().unwrap(), "paused");
    assert_eq!(harness.seen.params_of("turn/interrupt").len(), 1);
}

// CodexAdapterV2.test.ts:13295
#[tokio::test(start_paused = true)]
async fn settles_the_run_when_codex_never_answers_the_pause() {
    let mut entries = held_run();
    let [pause, _] = change(4, "paused", Value::Null);
    entries.push(pause);
    let harness = Setup::new("goal-expiry-pause-unanswered", entries)
        .start()
        .await;
    harness.run_turn("goal-unanswered-attempt", PROMPT).await;
    harness.await_terminals(1).await;
    assert_eq!(harness.terminal_statuses(), ["completed"]);
    assert_eq!(harness.seen.params_of("thread/goal/set").len(), 1);
}

// CodexAdapterV2.test.ts:13365
#[tokio::test(start_paused = true)]
async fn prevents_a_capacity_retry_while_a_stop_pauses_the_goal() {
    let at_capacity = json!({
        "message": "Selected model is at capacity.",
        "codexErrorInfo": "serverOverloaded",
    });
    let mut entries = preamble(THREAD, TURN, PROMPT);
    entries.push(updated(goal("active", 10)));
    entries.push(failed(THREAD, TURN, &at_capacity));
    let [asked, paused] = change(4, "paused", goal("paused", 10));
    entries.extend([asked, labelled("paused", paused)]);
    let harness = Setup::new("goal-capacity-stop", entries)
        .gate(delayed(&[("paused", 3_000)]))
        .start()
        .await;
    harness.run_turn("goal-capacity-stop", PROMPT).await;
    retrying(&harness, 1).await;
    harness.interrupt(TURN).await.unwrap();
    assert_eq!(harness.seen.params_of("turn/start").len(), 1);
    harness.await_terminals(1).await;
    assert_eq!(harness.terminal_statuses(), ["interrupted"]);
}

// CodexAdapterV2.test.ts:13460
#[tokio::test]
async fn pauses_an_active_goal_before_a_stop_interrupts_its_turn() {
    let mut entries = preamble(THREAD, TURN, PROMPT);
    entries.push(updated(goal("active", 10)));
    entries.extend(change(4, "paused", goal("paused", 10)));
    entries.extend(interrupt(5, TURN));
    entries.push(turn_completed(THREAD, TURN, "interrupted"));
    let harness = Setup::new("goal-stop", entries).start().await;
    harness.run_turn("goal-stop-attempt", PROMPT).await;
    until_tokens(&harness, 10).await;
    harness.interrupt(TURN).await.unwrap();
    harness.await_terminals(1).await;
    // The script takes the pause and the interrupt in this order only.
    assert_eq!(harness.seen.params_of("turn/interrupt").len(), 1);
    assert_eq!(harness.terminal_statuses(), ["interrupted"]);
}

// CodexAdapterV2.test.ts:13532
#[tokio::test]
async fn pauses_a_goal_turn_codex_starts_on_a_resumed_thread() {
    for decoded in [true, false] {
        let mut thread = json!({ "id": THREAD });
        if decoded {
            thread["updatedAt"] = json!(1_782_622_450);
        }
        let mut entries = session_start();
        entries.extend(exchange(
            3,
            "thread/resume",
            json!({ "threadId": THREAD, "excludeTurns": true, "config": thread_config() }),
            json!({ "result": { "thread": thread } }),
        ));
        entries.push(updated(goal("active", 10)));
        entries.push(started("orphan-goal-turn"));
        entries.extend(change(4, "paused", goal("paused", 10)));
        entries.extend(interrupt(5, "orphan-goal-turn"));
        entries.push(turn_completed(THREAD, "orphan-goal-turn", "interrupted"));
        let harness = Setup::new("goal-turn-after-resume", entries).start().await;
        assert_eq!(resume(&harness).await.is_ok(), decoded);
        harness.until_sent("turn/interrupt", 1).await;
        harness
            .until_events(|events| !goals(events).is_empty())
            .await;
        assert_eq!(goals(&harness.events()), ["active"]);
    }
}

/// No Node case: the commands that never reach Codex as a turn.
#[tokio::test]
async fn answers_the_goal_commands_that_start_no_turn() {
    let mut entries = session_start();
    entries.extend(read(3, Value::Null));
    entries.extend(read(4, goal("usageLimited", 10)));
    entries.extend(read(5, goal("active", 10)));
    entries.extend(change(6, "paused", goal("paused", 10)));
    entries.extend(read(7, goal("paused", 10)));
    entries.extend(exchange(
        8,
        "thread/goal/clear",
        json!({ "threadId": THREAD }),
        json!({ "result": { "cleared": true } }),
    ));
    entries.extend(read(9, Value::Null));
    let harness = Setup::new("goal-commands", entries).start().await;
    for command in [
        "/goal",
        "/goal",
        "/goal pause",
        "/goal clear",
        "/goal resume",
    ] {
        harness.run_turn("goal-command-attempt", command).await;
    }
    harness.await_terminals(5).await;
    let texts: Vec<_> = turn_items(&harness.events(), "assistant_message")
        .iter()
        .map(|item| item["text"].clone())
        .collect();
    assert_eq!(
        texts,
        [
            "No goal is set.",
            "Goal usage limited: Ship the feature",
            "No goal is set.",
        ]
    );
    // They must not count towards a native rollback.
    for turn in turn_records(&harness) {
        assert_eq!(turn["nativeTurnRef"], Value::Null);
    }
    assert_eq!(harness.seen.params_of("turn/start"), Vec::<Value>::new());
}

/// No Node case: a message sent between two turns of a goal steers the next one.
#[tokio::test]
async fn steers_the_turn_that_continues_a_held_run() {
    let mut entries = held_run();
    entries.push(updated(goal("active", 11)));
    entries.push(labelled("continues", started(NEXT_TURN)));
    entries.extend(exchange(
        4,
        "turn/steer",
        json!({
            "threadId": THREAD,
            "expectedTurnId": NEXT_TURN,
            "input": [{ "type": "text", "text": "Hurry up." }],
        }),
        json!({ "result": { "turnId": NEXT_TURN } }),
    ));
    entries.push(updated(goal("complete", 12)));
    entries.push(turn_completed(THREAD, NEXT_TURN, "completed"));
    let (continues, gate) = held("continues");
    let harness = Setup::new("goal-steer", entries).gate(gate).start().await;
    harness.run_turn("goal-steer-attempt", PROMPT).await;
    until_tokens(&harness, 11).await;
    let turn = harness.turn("goal-steer-attempt", "Hurry up.");
    let steer = harness.session.steer_turn(ProviderAdapterV2SteerInput {
        thread_id: turn.thread_id,
        run_id: turn.run_id,
        provider_thread: turn.provider_thread,
        provider_turn_id: derive::provider_turn("codex", TURN),
        message: turn.message,
        model_selection: None,
        app_context: None,
    });
    let open = async {
        tokio::task::yield_now().await;
        continues.send_replace(true);
    };
    let (steered, ()) = tokio::join!(steer, open);
    steered.unwrap();
    harness.await_terminals(1).await;
    assert_eq!(terminals(&harness), [terminal(NEXT_TURN, "completed")]);
}
