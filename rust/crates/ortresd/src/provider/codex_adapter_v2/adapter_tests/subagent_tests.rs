//! The agents Codex starts by itself.

use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt as _;
use ortres_provider::claude_result_failure::iso_from_epoch_ms;
use ortres_provider::provider_core::server_provider_continuation_requests::ContinuationDelivery;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio::time::sleep;

use super::failure_tests::{failed, retry_start, retrying, turn_answer};
use super::harness::{
    Entry, Harness, Setup, assistant_texts, both, exchange, held, labelled, lock, notify, of_type,
    preamble, refuse, replay_turn, subagents, turn_completed, with_id,
};

const THREAD: &str = "native-codex-resume-thread";
const TURN: &str = "native-codex-resume-root-turn";
const CHILD: &str = "native-codex-resume-child-thread";
const CHILD_TURN: &str = "native-codex-resume-child-turn-1";
const CHILD_TURN_2: &str = "native-codex-resume-child-turn-2";
const SPAWN: &str = "call-codex-resume-spawn";
const PROMPT: &str = "Spawn a sub-agent, nudge it, and reply NUDGED.";

fn root_item(item: Value) -> Entry {
    notify(
        "item/completed",
        json!({ "threadId": THREAD, "turnId": TURN, "item": item }),
    )
}

fn activity(kind: &str, thread: &str, id: &str) -> Value {
    json!({
        "type": "subAgentActivity",
        "id": id,
        "kind": kind,
        "agentThreadId": thread,
        "agentPath": "/root/resume_agent",
    })
}

fn spawned() -> Entry {
    root_item(activity("started", CHILD, SPAWN))
}

/// `childAgentMessage`.
fn message(thread: &str, turn: &str, id: &str, text: &str) -> Entry {
    notify(
        "item/completed",
        json!({
            "threadId": thread,
            "turnId": turn,
            "item": { "type": "agentMessage", "id": id, "text": text, "phase": "final_answer" },
        }),
    )
}

fn started(thread: &str, turn: &str, started_at: u64) -> Entry {
    let mut native = replay_turn(turn, "inProgress");
    native["startedAt"] = json!(started_at);
    notify(
        "turn/started",
        json!({ "threadId": thread, "turn": native }),
    )
}

/// A turn whose child has begun one of its own.
fn with_child() -> Vec<Entry> {
    let mut entries = preamble(THREAD, TURN, PROMPT);
    entries.push(spawned());
    entries.push(started(CHILD, CHILD_TURN, 1_782_622_440));
    entries
}

fn root_ends() -> [Entry; 2] {
    [
        message(THREAD, TURN, "root-answer-resume", "NUDGED"),
        turn_completed(THREAD, TURN, "completed"),
    ]
}

/// `resumeSubagentTranscript`. The labels name what a test may hold back.
fn resumed_child() -> Vec<Entry> {
    let mut entries = with_child();
    entries.push(message(CHILD, CHILD_TURN, "first", "CODEX_FIRST_DONE"));
    entries.push(notify(
        "item/completed",
        json!({
            "threadId": CHILD,
            "turnId": CHILD_TURN,
            "item": { "type": "agentMessage", "id": "empty", "text": "" },
        }),
    ));
    entries.push(message(CHILD, CHILD_TURN, "duplicate", "CODEX_FIRST_DONE"));
    entries.push(turn_completed(CHILD, CHILD_TURN, "completed"));
    entries.extend(root_ends());
    entries.push(labelled(
        "resumes",
        started(CHILD, CHILD_TURN_2, 1_782_622_470),
    ));
    entries.push(labelled(
        "resumed answer",
        message(CHILD, CHILD_TURN_2, "resumed", "CODEX_RESUME_DONE"),
    ));
    entries.push(turn_completed(CHILD, CHILD_TURN_2, "completed"));
    entries
}

fn last_subagent(harness: &Harness) -> Value {
    harness.subagents().pop().unwrap()
}

fn option(selection: &Value, id: &str) -> Option<Value> {
    let options = selection["options"].as_array()?;
    let option = options.iter().find(|option| option["id"] == id)?;
    Some(option["value"].clone())
}

// CodexAdapterV2.test.ts:10827
#[tokio::test]
async fn wakes_the_parent_when_a_child_finishes_after_the_parents_turn() {
    let mut entries = with_child();
    entries.extend(root_ends());
    let answer = message(CHILD, CHILD_TURN, "late", "NATIVE_CHILD_16900_DONE");
    entries.push(labelled("late", answer));
    entries.push(turn_completed(CHILD, CHILD_TURN, "completed"));
    let (finish, gate) = held("late");
    let harness = Setup::new("late-child", entries).gate(gate).start().await;
    harness.run_turn("late-child-attempt", PROMPT).await;
    harness.await_terminals(1).await;
    assert_eq!(harness.terminal_statuses(), ["completed"]);
    assert_eq!(harness.wakes(), Vec::<String>::new());
    assert!(harness.session.has_pending_background_work());
    finish.send_replace(true);
    harness.await_continuations(1).await;
    let subagent = last_subagent(&harness);
    assert_eq!(subagent["status"], "completed");
    assert_eq!(subagent["result"], "NATIVE_CHILD_16900_DONE");
    assert!(harness.wakes()[0].contains("NATIVE_CHILD_16900_DONE"));
    let delivery = lock(&harness.collected.continuations)[0].delivery;
    assert_eq!(delivery, Some(ContinuationDelivery::MessageText));
}

// CodexAdapterV2.test.ts:10895
#[tokio::test(start_paused = true)]
async fn wakes_a_parent_that_went_on_after_a_capacity_failure() {
    let retried = "native-capacity-recovered-parent";
    let at_capacity = json!({
        "message": "Selected model is at capacity.",
        "codexErrorInfo": "serverOverloaded",
    });
    for (case, wakes) in [
        ("completed", 1),
        ("failed", 0),
        ("interrupted", 0),
        ("starting", 0),
        ("replied-last", 1),
    ] {
        let failure = failed(THREAD, TURN, &at_capacity);
        let begun = started(THREAD, retried, 1_782_622_440);
        let mut entries = with_child();
        entries.extend([failure, retry_start(4, THREAD)]);
        if case == "starting" {
            entries.push(turn_completed(CHILD, CHILD_TURN, "completed"));
        }
        // Codex may answer the start only after everything else.
        let answered = turn_answer(4, retried);
        if case != "replied-last" {
            entries.push(answered.clone());
        }
        entries.push(begun);
        entries.push(match case {
            "failed" => {
                let error = json!({
                    "message": "Recovery failed.",
                    "codexErrorInfo": "internalServerError",
                });
                failed(THREAD, retried, &error)
            }
            "interrupted" => turn_completed(THREAD, retried, "interrupted"),
            _ => turn_completed(THREAD, retried, "completed"),
        });
        let text = message(CHILD, CHILD_TURN, "child-after", "CAPACITY_CHILD_DONE");
        entries.push(labelled("late", text));
        entries.push(turn_completed(CHILD, CHILD_TURN, "completed"));
        if case == "replied-last" {
            entries.push(answered);
        }
        let (finish, gate) = held("late");
        let harness = Setup::new("capacity-late-child", entries)
            .gate(gate)
            .start()
            .await;
        harness.run_turn("capacity-late-child", PROMPT).await;
        retrying(&harness, 1).await;
        if case == "interrupted" {
            // An interrupted run ends once its child has.
            sleep(Duration::from_secs(3)).await;
            assert_eq!(harness.terminals(), Vec::<Value>::new());
        } else {
            harness.await_terminals(1).await;
            if case == "failed" {
                assert_eq!(harness.terminals()[0]["childTurnsContinue"], true);
            }
        }
        finish.send_replace(true);
        harness
            .until_events(|events| {
                subagents(events)
                    .last()
                    .is_some_and(|subagent| subagent["status"] == "completed")
            })
            .await;
        harness.await_terminals(1).await;
        harness.await_continuations(wakes).await;
        sleep(Duration::from_secs(1)).await;
        assert_eq!(harness.wakes().len(), wakes, "{case}");
        for wake in harness.wakes() {
            assert!(wake.contains("CAPACITY_CHILD_DONE"), "{case}: {wake}");
        }
    }
}

// CodexAdapterV2.test.ts:11040
#[tokio::test(start_paused = true)]
async fn stops_the_children_of_a_turn_whose_retry_does_not_start() {
    let at_capacity = json!({ "message": "At capacity", "codexErrorInfo": "serverOverloaded" });
    let mut entries = with_child();
    entries.push(failed(THREAD, TURN, &at_capacity));
    entries.push(retry_start(4, THREAD));
    let refused = refuse(4, "turn/start", -32603, "Start failed");
    entries.push(labelled("refused", refused));
    entries.extend(exchange(
        5,
        "turn/interrupt",
        json!({ "threadId": CHILD, "turnId": CHILD_TURN }),
        json!({ "result": {} }),
    ));
    entries.push(turn_completed(CHILD, CHILD_TURN, "interrupted"));
    let (refuse_start, gate) = held("refused");
    let harness = Setup::new("capacity-start-fails", entries)
        .gate(gate)
        .start()
        .await;
    harness.run_turn("capacity-start-fails", PROMPT).await;
    harness.until_sent("turn/start", 2).await;
    let release = async {
        tokio::task::yield_now().await;
        refuse_start.send_replace(true);
    };
    let (stopped, ()) = tokio::join!(harness.interrupt(TURN), release);
    stopped.unwrap();
    assert_eq!(harness.seen.params_of("turn/interrupt").len(), 1);
    assert_eq!(last_subagent(&harness)["status"], "interrupted");
}

// CodexAdapterV2.test.ts:11160
#[tokio::test]
async fn names_a_late_child_without_a_prompt_in_its_wake() {
    let mut entries = preamble(THREAD, TURN, PROMPT);
    entries.push(root_item(json!({
        "type": "collabAgentToolCall",
        "id": SPAWN,
        "tool": "spawnAgent",
        "status": "completed",
        "senderThreadId": THREAD,
        "receiverThreadIds": [CHILD],
        "agentsStates": {},
    })));
    entries.push(started(CHILD, CHILD_TURN, 1_782_622_440));
    entries.extend(root_ends());
    entries.push(message(CHILD, CHILD_TURN, "late", "UNPROMPTED_CHILD_DONE"));
    entries.push(turn_completed(CHILD, CHILD_TURN, "completed"));
    let harness = Setup::new("unprompted-child", entries).start().await;
    harness.run_turn("unprompted-child-attempt", PROMPT).await;
    harness.await_continuations(1).await;
    let subagent = last_subagent(&harness);
    assert_eq!(subagent["prompt"], "");
    let id = subagent["id"].as_str().unwrap();
    assert_eq!(
        harness.wakes(),
        [format!(
            "Subagent completed: {id}\n\nResult:\nUNPROMPTED_CHILD_DONE"
        )]
    );
}

// CodexAdapterV2.test.ts:11235
#[tokio::test]
async fn wakes_the_root_for_its_own_child_and_not_for_a_grandchild() {
    let grandchild = "native-codex-resume-grandchild-thread";
    let grandchild_turn = "native-codex-resume-grandchild-turn";
    let mut entries = with_child();
    entries.push(notify(
        "item/completed",
        json!({
            "threadId": CHILD,
            "turnId": CHILD_TURN,
            "item": activity("started", grandchild, "call-codex-grandchild-spawn"),
        }),
    ));
    entries.push(started(grandchild, grandchild_turn, 1_782_622_440));
    entries.extend(root_ends());
    let answer = message(grandchild, grandchild_turn, "nested", "GRANDCHILD_DONE");
    entries.push(answer);
    entries.push(turn_completed(grandchild, grandchild_turn, "completed"));
    let answer = message(CHILD, CHILD_TURN, "late", "CHILD_AFTER_GRANDCHILD");
    entries.push(labelled("late", answer));
    entries.push(turn_completed(CHILD, CHILD_TURN, "completed"));
    let (finish, gate) = held("late");
    let harness = Setup::new("late-grandchild", entries)
        .gate(gate)
        .start()
        .await;
    harness.run_turn("late-grandchild-attempt", PROMPT).await;
    harness
        .until_events(|events| {
            subagents(events).iter().any(|subagent| {
                subagent["result"] == "GRANDCHILD_DONE" && subagent["status"] == "completed"
            })
        })
        .await;
    assert_eq!(harness.wakes(), Vec::<String>::new());
    finish.send_replace(true);
    harness.await_continuations(1).await;
    let wakes = harness.wakes();
    assert_eq!(wakes.len(), 1);
    assert!(wakes[0].contains("CHILD_AFTER_GRANDCHILD"));
}

// CodexAdapterV2.test.ts:11352
#[tokio::test]
async fn leaves_a_late_childs_result_to_a_root_turn_that_runs() {
    let second = "native-codex-resume-root-turn-2";
    let second_prompt = "Wait for the sub-agent.";
    let mut entries = with_child();
    entries.extend(root_ends());
    entries.extend(
        preamble(THREAD, second, second_prompt)[5..]
            .iter()
            .map(|entry| match entry {
                Entry::Emit { frame, .. } if !frame["method"].is_null() => entry.clone(),
                _ => with_id(entry, 4),
            }),
    );
    let answer = message(CHILD, CHILD_TURN, "late", "CHILD_DURING_SECOND_TURN");
    entries.push(answer);
    entries.push(turn_completed(CHILD, CHILD_TURN, "completed"));
    entries.push(turn_completed(THREAD, second, "completed"));
    let harness = Setup::new("active-root", entries).start().await;
    harness.run_turn("active-root-1", PROMPT).await;
    harness.await_terminals(1).await;
    let mut input = harness.turn("active-root-2", second_prompt);
    input.run_ordinal = 2;
    input.provider_turn_ordinal = 2;
    harness.session.start_turn(input).await.unwrap();
    harness.await_terminals(2).await;
    assert_eq!(
        last_subagent(&harness)["result"],
        "CHILD_DURING_SECOND_TURN"
    );
    assert_eq!(harness.wakes(), Vec::<String>::new());
}

// CodexAdapterV2.test.ts:11433
#[tokio::test]
async fn keeps_a_childs_rerouted_model_when_an_older_lookup_finishes_later() {
    let mut entries = resumed_child();
    let settings = json!({
        "threadId": CHILD,
        "threadSettings": { "model": "gpt-6-astra", "effort": "low", "serviceTier": "ultrafast" },
    });
    let rerouted = json!({
        "threadId": CHILD,
        "turnId": CHILD_TURN,
        "fromModel": "gpt-6-astra",
        "toModel": "gpt-5.6-sol",
    });
    entries.truncate(entries.len() - 3);
    entries.push(notify("thread/settings/updated", settings));
    entries.push(notify("model/rerouted", rerouted));
    entries.extend(exchange(
        4,
        "thread/unsubscribe",
        json!({ "threadId": THREAD }),
        json!({ "result": { "status": "unsubscribed" } }),
    ));
    let (answer, answered) = watch::channel(false);
    let mut setup = Setup::new("child-model-update", entries);
    setup.child_metadata = Arc::new(move |thread_id| {
        let mut answered = answered.clone();
        let metadata = json!({ "thread": { "id": thread_id, "model": "gpt-6-astra" } });
        async move {
            let _ = answered.wait_for(|answered| *answered).await;
            metadata
        }
        .boxed()
    });
    let harness = setup.start().await;
    harness.run_turn("child-model-attempt", PROMPT).await;
    harness
        .until_events(|events| {
            subagents(events)
                .iter()
                .any(|subagent| subagent["model"] == "gpt-5.6-sol")
        })
        .await;
    assert_eq!(last_subagent(&harness)["status"], "completed");
    answer.send_replace(true);
    harness.unload().await;
    let subagent = last_subagent(&harness);
    assert_eq!(subagent["model"], "gpt-5.6-sol");
    assert_eq!(
        subagent["modelSelection"]["options"],
        json!([
            { "id": "reasoningEffort", "value": "low" },
            { "id": "serviceTier", "value": "ultrafast" },
        ])
    );
}

// CodexAdapterV2.test.ts:11523
#[tokio::test]
async fn creates_a_child_without_its_parents_effort() {
    let spawn = json!({
        "type": "collabAgentToolCall",
        "id": SPAWN,
        "tool": "spawnAgent",
        "status": "completed",
        "senderThreadId": THREAD,
        "receiverThreadIds": [CHILD],
        "model": "gpt-5.4",
        "reasoningEffort": "high",
        "agentsStates": { CHILD: { "status": "completed", "message": "finished" } },
    });
    let activity = activity("started", CHILD, SPAWN);
    for (source, items) in [
        ("activity", vec![activity.clone()]),
        ("spawn", vec![spawn.clone()]),
        ("activity then spawn", vec![activity, spawn]),
    ] {
        let mut entries = preamble(THREAD, TURN, PROMPT);
        if let Entry::Expect(frame) = &mut entries[5] {
            frame["params"]["effort"] = json!("low");
            frame["params"]["collaborationMode"]["settings"]["reasoning_effort"] = json!("low");
        }
        entries.extend(items.into_iter().map(root_item));
        entries.push(turn_completed(THREAD, TURN, "completed"));
        let harness = Setup::new("child-effort", entries).start().await;
        let mut input = harness.turn("child-effort-attempt", PROMPT);
        input.model_selection = serde_json::from_value(json!({
            "instanceId": "codex",
            "model": "gpt-5.4",
            "options": [{ "id": "reasoningEffort", "value": "low" }],
        }))
        .unwrap();
        harness.session.start_turn(input).await.unwrap();
        harness.await_terminals(1).await;
        let created = of_type(&harness.events(), "app_thread.created");
        assert_eq!(created.len(), 1, "{source}");
        let effort = option(
            &created[0]["appThread"]["modelSelection"],
            "reasoningEffort",
        );
        assert_eq!(
            effort,
            (source == "spawn").then(|| json!("high")),
            "{source}"
        );
        if source != "activity" {
            let task = last_subagent(&harness);
            assert_eq!(task["status"], "completed");
            assert_eq!(
                option(&task["modelSelection"], "reasoningEffort"),
                Some(json!("high"))
            );
        }
    }
}

// CodexAdapterV2.test.ts:11621
#[tokio::test]
async fn preserves_a_childs_result_across_an_empty_final_answer_and_a_resume() {
    let (resume, resume_gate) = held("resumes");
    let (finish, finish_gate) = held("resumed answer");
    let harness = Setup::new("codex-resume-subagent", resumed_child())
        .gate(both(resume_gate, finish_gate))
        .start()
        .await;
    harness.run_turn("resume-attempt", PROMPT).await;
    harness.await_terminals(1).await;
    assert_eq!(harness.terminal_statuses(), ["completed"]);
    let settled = harness.subagents();
    let reports = settled
        .iter()
        .filter(|subagent| subagent["status"] == "running" && subagent["result"].is_string());
    assert_eq!(reports.count(), 1);
    let first = settled.last().unwrap();
    assert_eq!(first["status"], "completed");
    assert_eq!(first["result"], "CODEX_FIRST_DONE");
    assert!(!harness.session.has_pending_background_work());

    resume.send_replace(true);
    harness
        .until_events(|events| subagents(events).len() > settled.len())
        .await;
    let reopened = &harness.subagents()[settled.len()];
    assert_eq!(reopened["status"], "running");
    assert_eq!(
        reopened["startedAt"],
        json!(iso_from_epoch_ms(1_782_622_470_000))
    );
    assert_eq!(reopened["completedAt"], Value::Null);
    assert!(harness.session.has_pending_background_work());

    finish.send_replace(true);
    // The first child turn finished inside the root turn; only the resume wakes it.
    harness.await_continuations(1).await;
    let last = last_subagent(&harness);
    assert_eq!(last["status"], "completed");
    assert_eq!(last["result"], "CODEX_RESUME_DONE");
    assert!(!harness.session.has_pending_background_work());
    assert_eq!(harness.terminals().len(), 1);
    let wakes = harness.wakes();
    assert_eq!(wakes.len(), 1);
    assert!(wakes[0].contains("CODEX_RESUME_DONE"));
}

// CodexAdapterV2.test.ts:11687
#[tokio::test]
async fn normalizes_a_childs_status_without_losing_its_lifecycle() {
    let state = |status: &str, id: &str| {
        root_item(json!({
            "type": "collabAgentToolCall",
            "id": id,
            "tool": "listAgents",
            "status": "completed",
            "senderThreadId": THREAD,
            "receiverThreadIds": [CHILD],
            "agentsStates": { CHILD: { "status": status, "message": null } },
        }))
    };
    let marker = || message(THREAD, TURN, "marker", "LIFECYCLE_MARKER");
    let done = || root_item(activity("completed", CHILD, "activity-done"));
    for (case, updates, expected) in [
        (
            "shutdown",
            vec![state("shutdown", "update"), marker()],
            "cancelled",
        ),
        ("activity-completed", vec![done(), marker()], "completed"),
        (
            "stale-running",
            vec![
                state("completed", "child-completed"),
                state("running", "trailing"),
                marker(),
            ],
            "completed",
        ),
        (
            "duplicate-completed",
            vec![
                state("completed", "child-completed"),
                state("completed", "trailing"),
                marker(),
            ],
            "completed",
        ),
    ] {
        let mut entries = preamble(THREAD, TURN, PROMPT);
        entries.push(spawned());
        entries.extend(updates);
        let harness = Setup::new("subagent-status", entries).start().await;
        harness.run_turn("subagent-status-attempt", PROMPT).await;
        harness
            .until_events(|events| !assistant_texts(events).is_empty())
            .await;
        let updates = harness.subagents();
        let last = updates.last().unwrap();
        assert_eq!(last["status"], expected, "{case}");
        let first = updates
            .iter()
            .find(|update| update["status"] == expected)
            .unwrap();
        assert_eq!(last["completedAt"], first["completedAt"], "{case}");
    }
}

// CodexAdapterV2.test.ts:11687, the late-activity-completed row.
#[tokio::test]
async fn completes_a_child_after_its_parents_turn() {
    let mut entries = preamble(THREAD, TURN, PROMPT);
    entries.push(spawned());
    entries.push(turn_completed(THREAD, TURN, "completed"));
    entries.push(root_item(activity("completed", CHILD, "activity-done")));
    let harness = Setup::new("subagent-late-activity", entries).start().await;
    harness.run_turn("late-activity-attempt", PROMPT).await;
    harness
        .until_events(|events| {
            subagents(events)
                .last()
                .is_some_and(|subagent| subagent["status"] == "completed")
        })
        .await;
    assert_eq!(harness.terminal_statuses(), ["completed"]);
}
