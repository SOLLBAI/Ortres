//! What a prompt carries around compactions, and native `/compact`.

use pretty_assertions::assert_eq;

use super::super::super::ACP_LOADED_COMMANDS_WAIT;
use super::*;
use crate::provider_acp_registry::server_copilot_acp::{
    make_copilot_subagent_routing, register_copilot_extensions,
};
use crate::provider_acp_registry::server_devin_acp::normalize_devin_session_update;

fn stopping(reason: &str) -> ScriptedPrompt {
    answer(Ok(json!({ "stopReason": reason })))
}

fn compaction(id: &str, status: &str) -> Value {
    in_session(json!({
        "sessionUpdate": "compaction_update",
        "compactionId": id,
        "status": status,
    }))
}

fn compacting(id: &str, statuses: &[&str]) -> ScriptedPrompt {
    ScriptedPrompt {
        updates: statuses
            .iter()
            .map(|status| compaction(id, status))
            .collect(),
        ..answer(ended())
    }
}

fn texts(prompt: &Value) -> Vec<String> {
    let blocks = prompt["prompt"].as_array().unwrap();
    blocks
        .iter()
        .map(|block| block["text"].as_str().unwrap().to_owned())
        .collect()
}

/// Runs a turn that must end with `status`; the text blocks of its prompt.
async fn run(open: &mut Open, ordinal: u64, text: &str, status: &str) -> Vec<String> {
    let events = open.run_text(ordinal, text).await;
    assert_eq!(events.last().unwrap()["status"], status, "{text}");
    texts(open.agents.prompts().last().unwrap())
}

/// `assertReinjectedInstructions`; the test host marks the instructions with a prefix.
fn assert_reinjected(sent: &[String], text: &str) {
    assert_eq!(sent[0], format!("[instructions]{text}"));
    assert!(sent[1].contains("<runtime_info>"), "{text}");
}

// 2728
#[tokio::test]
async fn reinjects_instructions_after_a_compaction_whenever_it_happens() {
    for stop_reason in ["cancelled", "refusal", "error"] {
        let trims = stop_reason == "error";
        let during: Arc<Mutex<Option<Value>>> = Arc::default();
        let started: Arc<std::sync::OnceLock<Arc<Agents>>> = Arc::default();
        let prepare: Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync> = {
            let (during, started) = (Arc::clone(&during), Arc::clone(&started));
            Arc::new(move || {
                let update = lock(&during).take();
                let started = Arc::clone(&started);
                Box::pin(async move {
                    if let Some(update) = update {
                        let native = started.get().unwrap().native(0);
                        native.update_handler().unwrap()(update).await.unwrap();
                    }
                })
            })
        };
        let harness = adapter(
            |flavor| {
                flavor.supports_compaction = true;
                let routing = Arc::new(Mutex::new(make_copilot_subagent_routing()));
                flavor.register_extensions = Some(Arc::new(move |context| {
                    register_copilot_extensions(&routing, context)
                }));
                flavor.normalize_session_update = Some(Arc::new(|notification| {
                    vec![normalize_devin_session_update(&notification)]
                }));
                if trims {
                    flavor.build_attachment_prompt = Some(Arc::new(move |_| {
                        let prepared = prepare();
                        Box::pin(async move {
                            prepared.await;
                            Ok(vec![])
                        })
                    }));
                } else {
                    flavor.rewrite_user_text = Some(Arc::new(move |text, _| {
                        let prepared = prepare();
                        Box::pin(async move {
                            prepared.await;
                            text
                        })
                    }));
                }
            },
            move |native, _| {
                for ordinal in 1..=19 {
                    play(
                        native,
                        match ordinal {
                            1 | 18 => stopping(stop_reason),
                            2 | 4 => {
                                let id = format!("compact-{ordinal}");
                                compacting(&id, &["in_progress", "completed"])
                            }
                            13 => compacting("compact-13", &["in_progress"]),
                            _ => answer(ended()),
                        },
                    );
                }
            },
        )
        .await;
        let _ = started.set(Arc::clone(&harness.agents));
        let mut open = harness.open(None).await;
        let stopped = if stop_reason == "cancelled" {
            "cancelled"
        } else {
            "failed"
        };
        let copilot_compacted = async |open: &Open, event: Value| {
            let handler = lock(&open.agents.native(0).ext_notification_handlers)
                .get("github.com/copilot/sessionEvent")
                .cloned();
            let mut event = event;
            event["sessionId"] = json!("mock-session-1");
            event["type"] = json!("session.compaction_complete");
            handler.unwrap()(event).await.unwrap();
        };

        let sent = run(&mut open, 1, "Start work.", stopped).await;
        assert_reinjected(&sent, "Start work.");
        let text = "Continue until context compacts.";
        assert_reinjected(&run(&mut open, 2, text, "completed").await, text);
        let skill = if trims {
            "/repro-skill"
        } else {
            "  /repro-skill"
        };
        assert_eq!(
            run(&mut open, 3, "  /repro-skill", "completed").await,
            [skill]
        );
        let text = "Continue after compaction.";
        assert_reinjected(&run(&mut open, 4, text, "completed").await, text);
        let text = "Continue after the second compaction.";
        assert_reinjected(&run(&mut open, 5, text, "completed").await, text);
        let text = "Finish work.";
        assert_eq!(run(&mut open, 6, text, "completed").await, [text]);

        open.emit_update(compaction("compact-idle", "completed"))
            .await;
        let text = "Continue after idle compaction.";
        assert_reinjected(&run(&mut open, 7, text, "completed").await, text);
        open.emit_update(compaction("compact-idle", "completed"))
            .await;
        let text = "Continue after a repeated compaction update.";
        assert_eq!(run(&mut open, 8, text, "completed").await, [text]);

        let applied = json!({ "success": true, "outcome": "applied", "trigger": "threshold" });
        copilot_compacted(&open, json!({ "agentId": "agent-a", "data": applied })).await;
        let text = "Continue after subagent compaction.";
        assert_eq!(run(&mut open, 9, text, "completed").await, [text]);
        copilot_compacted(&open, json!({ "data": applied })).await;
        let text = "Continue after Copilot compaction.";
        assert_reinjected(&run(&mut open, 10, text, "completed").await, text);
        let legacy = json!({ "data": { "success": true, "trigger": "threshold" } });
        copilot_compacted(&open, legacy).await;
        let text = "Continue after legacy Copilot compaction.";
        assert_reinjected(&run(&mut open, 11, text, "completed").await, text);

        let mut child = compaction("compact-child", "completed");
        child["update"]["_meta"] =
            json!({ "cognition.ai/subagent_context": { "parentAgentId": "agent-b" } });
        open.emit_update(child).await;
        let text = "Continue after child compaction.";
        assert_eq!(run(&mut open, 12, text, "completed").await, [text]);

        let text = "End this turn while compaction is still running.";
        run(&mut open, 13, text, "completed").await;
        let text = "Continue after the turn ended mid-compaction.";
        assert_reinjected(&run(&mut open, 14, text, "completed").await, text);
        open.emit_update(compaction("compact-13", "completed"))
            .await;
        let text = "Continue after the compaction really finished.";
        assert_reinjected(&run(&mut open, 15, text, "completed").await, text);

        *lock(&during) = Some(compaction("compact-while-preparing", "completed"));
        let text = "Continue after a compaction during prompt preparation.";
        assert_reinjected(&run(&mut open, 16, text, "completed").await, text);
        assert!(lock(&during).is_none());
        let text = "Finish after that reinjection.";
        assert_eq!(run(&mut open, 17, text, "completed").await, [text]);

        open.emit_update(compaction("compact-before-undelivered-prompt", "completed"))
            .await;
        let text = "Do not retain this prompt.";
        assert_reinjected(&run(&mut open, 18, text, stopped).await, text);
        let text = "Continue after the undelivered prompt.";
        assert_reinjected(&run(&mut open, 19, text, "completed").await, text);
    }
}

// 2859
#[tokio::test]
async fn reinjects_instructions_after_a_successful_native_compact_but_not_a_failed_one() {
    let harness = adapter(
        |flavor| flavor.supports_compaction = true,
        |native, _| {
            play(native, answer(ended()));
            play(native, answer(Err(internal_error("Mock prompt failure"))));
        },
    )
    .await;
    let mut open = harness.open(None).await;
    run(&mut open, 1, "Start work.", "completed").await;
    let sent = run(&mut open, 2, "/compact", "failed").await;
    assert_eq!(sent, ["/compact"]);
    for (ordinal, text, reinjects) in [
        (3, "Continue after failure.", false),
        (4, "/compact", false),
        (5, "/repro-skill", false),
        (6, "Continue work.", true),
        (7, "Finish work.", false),
        // Agents such as Grok accept preservation instructions after the command.
        (8, "/compact keep the plan", false),
        (9, "Continue after the focused compact.", true),
    ] {
        let sent = run(&mut open, ordinal, text, "completed").await;
        if reinjects {
            assert_reinjected(&sent, text);
        } else {
            assert_eq!(sent, [text]);
        }
    }
}

fn commands(session_id: &str, names: &[&str]) -> Value {
    let commands: Vec<Value> = names
        .iter()
        .map(|name| json!({ "name": name, "description": name }))
        .collect();
    json!({
        "sessionId": session_id,
        "update": { "sessionUpdate": "available_commands_update", "availableCommands": commands },
    })
}

impl Open {
    fn compact_input(&self) -> Value {
        let mut input = self.turn_json(1);
        input["message"]["text"] = json!("Compact the conversation.");
        input
    }

    fn compact(&self, input: Value) -> BoxFuture<'static, Result<(), ProviderAdapterV2Error>> {
        self.runtime
            .compact_thread(serde_json::from_value(input).unwrap())
            .expect("a flavor that compacts")
    }
}

// 2888
#[tokio::test]
async fn sends_a_bare_compact_prompt_with_and_without_protocol_compaction() {
    for structured in [false, true] {
        let harness = adapter(
            |flavor| flavor.compact_via_advertised_command = true,
            move |native, _| {
                if structured {
                    play(
                        native,
                        compacting("compact-1", &["in_progress", "completed"]),
                    );
                }
            },
        )
        .await;
        let mut open = harness.open(None).await;
        open.emit_update(commands("mock-session-1", &["compact", "plan"]))
            .await;
        let mut input = open.compact_input();
        input["providerThread"]["contextUsage"] = json!({ "usedTokens": 1234 });
        soon(open.compact(input)).await.unwrap();
        let events = open.until(|event| event["type"] == "turn.terminal").await;
        assert_eq!(texts(&open.agents.prompts()[0]), ["/compact"]);
        assert!(events.iter().any(|event| {
            event["type"] == "provider_thread.updated"
                && event["providerThread"].get("contextUsage") == Some(&Value::Null)
        }));
        let titles: Vec<&Value> = events
            .iter()
            .map(|event| &event["turnItem"])
            .filter(|item| item["type"] == "compaction" && item["status"] == "completed")
            .map(|item| &item["title"])
            .collect();
        let title = if structured {
            "Compact context"
        } else {
            "Context compacted"
        };
        assert_eq!(titles, [title]);
    }
}

// 2931
#[tokio::test]
async fn validates_the_target_sessions_compact_command() {
    for (active, target, allowed) in [
        ("plan", Some("compact"), true),
        ("compact", Some("plan"), false),
        ("compact", None, false),
    ] {
        // The agent names a loaded session's commands a moment after `session/load`.
        let harness = adapter(
            |flavor| flavor.compact_via_advertised_command = true,
            |native, _| {
                for method in ["load_session", "resume_session"] {
                    native
                        .calls
                        .queue::<Started>(method, Ok(started("other-session")));
                }
            },
        )
        .await;
        let mut open = harness.open(None).await;
        open.emit_update(commands("mock-session-1", &[active]))
            .await;
        let mut input = open.compact_input();
        input["providerThread"]["nativeThreadRef"] =
            json!({ "driver": "test", "nativeId": "other-session", "strength": "strong" });
        let compacting = tokio::spawn(open.compact(input));
        open.sleeps_for(ACP_LOADED_COMMANDS_WAIT).await;
        if let Some(target) = target {
            open.emit_update(commands("other-session", &[target])).await;
        } else {
            open.advance(MINUTE).await;
        }
        let compacted = soon(compacting).await.unwrap();
        if allowed {
            compacted.unwrap();
            assert_eq!(open.terminal().await["status"], "completed");
            assert_eq!(texts(&open.agents.prompts()[0]), ["/compact"]);
            continue;
        }
        let ProviderAdapterV2Error::TurnStart {
            refused_before_prompt,
            cause: Some(cause),
            ..
        } = compacted.unwrap_err()
        else {
            panic!("another error");
        };
        assert_eq!(cause["_tag"], "ProviderCompactionUnsupportedError");
        assert_eq!(refused_before_prompt, Some(true));
        assert!(open.agents.prompts().is_empty());
    }
}

/// The names can come between the load and the check, or before both.
#[tokio::test]
async fn keeps_the_commands_that_a_session_named_before_the_compaction_looked() {
    let harness = adapter(
        |flavor| flavor.compact_via_advertised_command = true,
        |native, _| {
            for method in ["load_session", "resume_session"] {
                native
                    .calls
                    .queue::<Started>(method, Ok(started("other-session")));
            }
        },
    )
    .await;
    let mut open = harness.open(None).await;
    open.emit_update(commands("other-session", &["compact"]))
        .await;
    let mut input = open.compact_input();
    input["providerThread"]["nativeThreadRef"] =
        json!({ "driver": "test", "nativeId": "other-session", "strength": "strong" });
    soon(open.compact(input)).await.unwrap();
    assert_eq!(open.terminal().await["status"], "completed");
    assert_eq!(texts(&open.agents.prompts()[0]), ["/compact"]);
}
