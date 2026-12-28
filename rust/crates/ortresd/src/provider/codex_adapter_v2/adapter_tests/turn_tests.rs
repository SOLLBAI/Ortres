use std::collections::HashSet;

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::harness::{
    Entry, Harness, Setup, answer, assistant_texts, notify, of_type, preamble, replay_turn,
    turn_completed, turn_items, with_id,
};
use ortres_provider::provider_adapter_input::ProviderAdapterV2ResumeTurnInput;

/// Codex holds an item's completion back until its streamed text was flushed.
fn gate_completions() -> super::harness::Gate {
    use futures::FutureExt as _;
    std::sync::Arc::new(|label| {
        async move {
            if label == "item/completed" {
                tokio::time::sleep(std::time::Duration::from_millis(60)).await;
            }
        }
        .boxed()
    })
}

async fn run_turn(harness: &Harness, attempt_id: &str, text: &str) {
    harness
        .session
        .start_turn(harness.turn(attempt_id, text))
        .await
        .unwrap();
    harness.await_terminals(1).await;
}

/// The last record of every reasoning part, in the order they first appeared.
fn latest_reasoning(events: &[Value]) -> Vec<Value> {
    let mut latest: Vec<Value> = Vec::new();
    for item in turn_items(events, "reasoning") {
        match latest.iter_mut().find(|known| known["id"] == item["id"]) {
            Some(known) => *known = item,
            None => latest.push(item),
        }
    }
    latest
}

// CodexAdapterV2.test.ts:2230
#[tokio::test]
async fn resumes_codex_without_a_prompt_only_for_an_existing_conversation() {
    for native in [true, false] {
        let mut entries = preamble("resume-thread", "resume-turn", "Hello");
        if native && let Entry::Expect(frame) = &mut entries[5] {
            frame["params"]["input"] = json!([]);
        }
        entries.push(turn_completed("resume-thread", "resume-turn", "completed"));
        let harness = Setup::new("manual-resume", entries).start().await;
        let mut input = harness.turn("resume", "Hello");
        input.native_thread_has_turns = Some(true);
        if native {
            harness
                .session
                .resume_turn(ProviderAdapterV2ResumeTurnInput {
                    app_thread: input.app_thread,
                    thread_id: input.thread_id,
                    run_id: input.run_id,
                    run_ordinal: input.run_ordinal,
                    native_thread_has_turns: input.native_thread_has_turns,
                    provider_turn_ordinal: input.provider_turn_ordinal,
                    restart_continuation_of_run_id: None,
                    attempt_id: input.attempt_id,
                    root_node_id: input.root_node_id,
                    provider_thread: input.provider_thread,
                    message_id: input.message.message_id,
                    inline_context_length: None,
                    model_selection: input.model_selection,
                    runtime_policy: input.runtime_policy,
                    app_context: None,
                })
                .await
                .unwrap();
        } else {
            harness.session.start_turn(input).await.unwrap();
        }
        harness.await_terminals(1).await;
        assert_eq!(harness.terminals()[0]["status"], "completed");
    }
}

// CodexAdapterV2.test.ts:2632
#[tokio::test]
async fn rejects_a_previous_runs_native_turn() {
    let (thread, turn) = ("reused-turn-thread", "reused-turn");
    for completes_before_the_answer in [true, false] {
        let script = preamble(thread, turn, "work");
        let retry = preamble(thread, "retry-turn", "work");
        let completion = turn_completed(thread, turn, "completed");
        let mut entries = script.clone();
        entries.push(with_id(&script[5], 4));
        let answer = with_id(&script[6], 4);
        entries.extend(if completes_before_the_answer {
            [completion, answer]
        } else {
            [answer, completion]
        });
        entries.extend(retry[5..7].iter().map(|entry| with_id(entry, 5)));
        entries.push(turn_completed(thread, "retry-turn", "completed"));
        let harness = Setup::new("reused-turn", entries).start().await;
        harness
            .session
            .start_turn(harness.turn("original", "work"))
            .await
            .unwrap();

        let mut replacement = harness.turn("replacement", "work");
        replacement.run_ordinal = 2;
        replacement.provider_turn_ordinal = 2;
        let error = harness
            .session
            .start_turn(replacement)
            .await
            .unwrap_err()
            .to_cause();
        assert_eq!(error["_tag"], "ProviderAdapterTurnStartError");
        assert_eq!(error["cause"]["_tag"], "ProviderAdapterProtocolError");
        harness.await_terminals(1).await;

        let mut retried = harness.turn("retry", "work");
        retried.run_ordinal = 3;
        retried.provider_turn_ordinal = 3;
        harness.session.start_turn(retried).await.unwrap();
        harness.await_terminals(2).await;
        let settled: Vec<_> = harness
            .terminals()
            .iter()
            .map(|event| json!([event["runOrdinal"], event["status"]]))
            .collect();
        assert_eq!(settled, [json!([1, "completed"]), json!([3, "completed"])]);
    }
}

// CodexAdapterV2.test.ts:3965
#[tokio::test]
async fn records_the_model_codex_reports_on_the_root_provider_turn() {
    let (thread, turn) = ("reported-model-thread", "reported-model-turn");
    let mut entries = preamble(thread, turn, "say hi");
    entries.push(notify(
        "model/rerouted",
        json!({
            "threadId": thread,
            "turnId": turn,
            "fromModel": "gpt-6-astra",
            "toModel": "gpt-5.6-sol",
            "reason": "highRiskCyberActivity",
        }),
    ));
    entries.push(turn_completed(thread, turn, "completed"));
    let harness = Setup::new("codex-reported-model", entries).start().await;
    run_turn(&harness, "reported-model-attempt", "say hi").await;
    let turns = of_type(&harness.events(), "provider_turn.updated");
    let completed = &turns.last().unwrap()["providerTurn"];
    assert_eq!(completed["status"], "completed");
    assert_eq!(
        completed["turnTokenUsage"]["models"],
        json!(["gpt-5.6-sol"])
    );
    assert_eq!(completed["model"], "gpt-5.6-sol");
}

// CodexAdapterV2.test.ts:6529.
#[tokio::test]
async fn retains_codex_reasoning_parts() {
    for status in ["completed", "interrupted"] {
        let (thread, turn) = ("native-codex-reasoning", "native-codex-reasoning-turn");
        let event = |method: &str, params: Value| {
            let mut params = params;
            params["threadId"] = json!(thread);
            params["turnId"] = json!(turn);
            notify(method, params)
        };
        let summary = |index: u64, delta: &str| {
            event(
                "item/reasoning/summaryTextDelta",
                json!({ "itemId": "thought", "summaryIndex": index, "delta": delta }),
            )
        };
        let raw = |item_id: &str, delta: &str| {
            event(
                "item/reasoning/textDelta",
                json!({ "itemId": item_id, "contentIndex": 0, "delta": delta }),
            )
        };
        let completed = |id: &str, summary: &[&str], content: &[&str]| {
            event(
                "item/completed",
                json!({
                    "item": {
                        "type": "reasoning", "id": id, "summary": summary, "content": content,
                    },
                }),
            )
        };
        let mut entries = preamble(thread, turn, "Explain the check.");
        entries.extend([
            summary(0, "Summary "),
            summary(0, "one"),
            summary(1, "Summary two"),
            raw("thought", "Raw trace"),
            event(
                "item/completed",
                json!({
                    "item": {
                        "type": "commandExecution",
                        "id": "after-thought",
                        "command": "pwd",
                        "status": "completed",
                        "aggregatedOutput": "/workspace",
                        "exitCode": 0,
                    },
                }),
            ),
        ]);
        if status == "completed" {
            entries.extend([
                completed(
                    "thought",
                    &["Final summary one", "Summary two"],
                    &["Raw trace"],
                ),
                completed("completion-only", &["Completion without deltas"], &[]),
                raw("delta-only", "Retained when completion omits content"),
                completed("delta-only", &[], &[]),
            ]);
        }
        entries.push(turn_completed(thread, turn, status));
        let harness = Setup::new("codex-reasoning", entries).start().await;
        run_turn(&harness, "attempt-codex-reasoning", "Explain the check.").await;

        let events = harness.events();
        let latest = latest_reasoning(&events);
        let texts: Vec<_> = latest.iter().map(|item| item["text"].clone()).collect();
        let expected: &[&str] = if status == "completed" {
            &[
                "Final summary one",
                "Summary two",
                "Raw trace",
                "Completion without deltas",
                "Retained when completion omits content",
            ]
        } else {
            &["Summary one", "Summary two", "Raw trace"]
        };
        assert_eq!(texts, expected);
        for item in &latest {
            assert_eq!(item["status"], status);
            assert_eq!(item["streaming"], false);
            assert!(item["runId"].is_string() && item["providerTurnId"].is_string());
            assert!(item.get("messageId").is_none());
        }
        assert_eq!(latest[0]["nativeItemRef"]["nativeId"], "thought");
        let ordinals: HashSet<_> = latest.iter().map(|item| item["ordinal"].as_u64()).collect();
        assert_eq!(ordinals.len(), latest.len());
        let command = &turn_items(&events, "command_execution")[0];
        for item in &latest[..3] {
            assert!(item["ordinal"].as_u64() < command["ordinal"].as_u64());
        }
        assert_eq!(assistant_texts(&events), Vec::<Value>::new());
    }
}

struct Answer {
    id: &'static str,
    text: &'static str,
    phase: &'static str,
}

/// `finalAnswerTranscript`.
fn final_answers(answers: &[Answer], streamed: bool) -> Vec<Entry> {
    let (thread, turn) = ("native-answers-thread", "native-answers-turn");
    let mut entries = preamble(thread, turn, "Reply with the requested recovery marker.");
    for (index, answer) in answers.iter().enumerate() {
        let item = |text: &str| {
            json!({
                "type": "agentMessage",
                "id": answer.id,
                "text": text,
                "phase": answer.phase,
                "memoryCitation": null,
            })
        };
        if streamed {
            entries.push(notify(
                "item/started",
                json!({
                    "item": item(""),
                    "threadId": thread,
                    "turnId": turn,
                    "startedAtMs": 1_782_622_440_500_u64 + index as u64,
                }),
            ));
            entries.push(notify(
                "item/agentMessage/delta",
                json!({
                    "threadId": thread,
                    "turnId": turn,
                    "itemId": answer.id,
                    "delta": answer.text,
                }),
            ));
        }
        entries.push(notify(
            "item/completed",
            json!({
                "item": item(answer.text),
                "threadId": thread,
                "turnId": turn,
                "completedAtMs": 1_782_622_441_000_u64 + index as u64,
            }),
        ));
    }
    entries.push(turn_completed(thread, turn, "completed"));
    entries
}

// CodexAdapterV2.test.ts:6798
#[tokio::test(start_paused = true)]
async fn preserves_a_final_answer_that_repeats_a_preceding_partial_answer() {
    let answers = [
        ("status", "Checking the files", "commentary"),
        ("partial", "CODEX_RECOVERY_OK", "partial_answer"),
        ("final", "CODEX_RECOVERY_OK", "final_answer"),
    ];
    for streamed in [false, true] {
        let script = answers.map(|(id, text, phase)| Answer { id, text, phase });
        let mut setup = Setup::new("codex-partial-then-final", final_answers(&script, streamed));
        if streamed {
            setup = setup.gate(gate_completions());
        }
        let harness = setup.start().await;
        run_turn(
            &harness,
            "attempt-codex-partial-then-final",
            "Reply with the requested recovery marker.",
        )
        .await;
        let events = harness.events();
        assert_eq!(
            assistant_texts(&events),
            answers.map(|(_, text, _)| json!(text))
        );
        let items = turn_items(&events, "assistant_message");
        for (id, text, phase) in answers {
            let updates: Vec<_> = items
                .iter()
                .filter(|item| item["nativeItemRef"]["nativeId"] == id)
                .map(|item| json!([item["text"], item["phase"], item["streaming"]]))
                .collect();
            let mut expected = vec![json!([text, phase, false])];
            if streamed {
                expected.insert(0, json!([text, phase, true]));
            }
            assert_eq!(updates, expected);
        }
    }
}

// CodexAdapterV2.test.ts:7183
#[tokio::test]
async fn suppresses_a_trailing_empty_final_answer_after_a_non_empty_one() {
    let answers = [
        ("answer-non-empty", "CODEX_RECOVERY_OK"),
        ("answer-empty", ""),
    ];
    let script = answers.map(|(id, text)| Answer {
        id,
        text,
        phase: "final_answer",
    });
    let harness = Setup::new("codex-redundant-empty-final", final_answers(&script, false))
        .start()
        .await;
    run_turn(
        &harness,
        "attempt-codex-redundant-empty-final",
        "Reply with the requested recovery marker.",
    )
    .await;
    assert_eq!(assistant_texts(&harness.events()), ["CODEX_RECOVERY_OK"]);
}

/// No Node case of its own: a failed turn is classified from its own error.
#[tokio::test]
async fn a_failed_turn_ends_with_its_failure() {
    let (thread, turn) = ("failed-thread", "failed-turn");
    let mut failed = replay_turn(turn, "failed");
    failed["error"] = json!({ "message": "The model is gone.", "codexErrorInfo": "badRequest" });
    let mut entries = preamble(thread, turn, "work");
    entries.push(notify(
        "turn/completed",
        json!({ "threadId": thread, "turn": failed }),
    ));
    let harness = Setup::new("failed-turn", entries).start().await;
    run_turn(&harness, "attempt-failed", "work").await;
    let terminal = &harness.terminals()[0];
    assert_eq!(terminal["status"], "failed");
    assert_eq!(terminal["failure"]["class"], "provider_error");
    assert_eq!(terminal["failure"]["code"], "badRequest");
    assert_eq!(terminal["failureItemOrdinal"], 101);
    assert_eq!(terminal["threadDisposition"], "reusable");
}

/// No Node case of its own: `toCodexInput` refuses an empty turn before Codex sees it.
#[tokio::test]
async fn a_turn_without_text_or_attachments_is_refused() {
    let mut entries = preamble("empty-thread", "unused", "unused")[..5].to_vec();
    entries.push(super::harness::expect(
        3,
        "thread/name/set",
        json!({ "threadId": "empty-thread", "name": super::harness::THREAD_TITLE }),
    ));
    entries.push(answer(3, "thread/name/set", json!({})));
    let harness = Setup::new("empty-turn", entries).start().await;
    let error = harness
        .session
        .start_turn(harness.turn("attempt-empty", ""))
        .await
        .unwrap_err()
        .to_cause();
    assert_eq!(
        error["cause"]["detail"],
        "Turn requires non-empty text or attachments."
    );
}
