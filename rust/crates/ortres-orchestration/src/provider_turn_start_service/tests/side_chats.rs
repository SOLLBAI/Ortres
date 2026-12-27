//! Side chats: the context they get inline, their planned native fork of the parent, and the
//! manual continuations that resume them.

use std::sync::Arc;

use ortres_provider::provider_adapter_input::RuntimeMode;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::harness::*;
use crate::context_handoff_delivery::with_inline_context;
use crate::orchestrator::helpers::spread;

fn side_chat(context_run: &'static str) -> SideChat {
    SideChat {
        context_run,
        ..SideChat::default()
    }
}

/// A manual continuation of a side chat.
fn resume(side_chat: SideChat) -> Options {
    Options {
        manual_continuation: true,
        side_chat: Some(side_chat),
        ..Options::default()
    }
}

#[tokio::test]
async fn sends_new_steering_text_when_restarting_a_manual_continuation() {
    let world = World::new(Options {
        text: "New steering instruction".to_owned(),
        steering_restart: true,
        native_resume_unsupported: true,
        ..resume(side_chat("delivered"))
    });
    assert_eq!(world.start().await, Ok(()));
    assert_eq!(
        world.state().turns[0].message.text,
        "New steering instruction"
    );
    assert_eq!(world.root_run().resume, Some(false));
}

#[tokio::test]
async fn refuses_unsupported_resume_instead_of_manufacturing_a_user_prompt() {
    let world = World::new(Options {
        native_resume_unsupported: true,
        ..resume(side_chat("delivered"))
    });
    assert_eq!(world.start().await, Ok(()));
    assert_eq!(world.sent(), Vec::<String>::new());
    assert_eq!(world.count("startRootRun"), 0);
    let failure = json!({
        "type": "error",
        "failure": {
            "message": "This provider cannot resume without a new message. Send a message to continue.",
        },
    });
    let items = world.turn_items();
    assert!(
        items.iter().any(|item| matches(item, &failure)),
        "{items:?}"
    );
}

#[tokio::test]
async fn a_resume_that_carries_pending_context_asks_a_provider_without_native_resume_to_continue() {
    let switched = SideChat {
        switched_provider: true,
        ..side_chat("failed")
    };
    for (name, chat) in [
        ("current", side_chat("current")),
        ("failed, switched", switched),
    ] {
        let world = World::new(Options {
            native_resume_unsupported: true,
            ..resume(chat)
        });
        assert_eq!(world.start().await, Ok(()), "{name}");
        let expected = with_inline_context("SIDE_CHAT_CONTEXT", "Continue where you left off.");
        assert_eq!(world.sent(), [expected], "{name}");
    }
}

/// The side chat, the runtime mode its session opens in, and the context its turn carries.
fn inline_rows() -> [(&'static str, SideChat, RuntimeMode, &'static str); 10] {
    let full = RuntimeMode::FullAccess;
    let context = "SIDE_CHAT_CONTEXT";
    let switched = SideChat {
        switched_provider: true,
        ..side_chat("failed")
    };
    let unsent = SideChat {
        unsent_resume: true,
        ..side_chat("delivered")
    };
    let repeated = SideChat {
        repeated_resume: true,
        ..unsent.clone()
    };
    let accepted = SideChat {
        accepted_resume: true,
        ..unsent.clone()
    };
    let restarted = SideChat {
        restarted_resume: true,
        ..accepted.clone()
    };
    let approval = SideChat {
        thread_runtime_mode: Some("approval-required"),
        ..side_chat("current")
    };
    [
        ("current", side_chat("current"), full, context),
        ("failed", side_chat("failed"), full, context),
        ("cancelled", side_chat("cancelled"), full, context),
        ("failed, switched provider", switched, full, context),
        ("delivered", side_chat("delivered"), full, ""),
        ("unsent resume", unsent, full, ""),
        ("repeated resume", repeated, full, ""),
        ("accepted resume", accepted, full, ""),
        ("restarted resume", restarted, full, ""),
        (
            "approval required",
            approval,
            RuntimeMode::ApprovalRequired,
            context,
        ),
    ]
}

#[tokio::test]
async fn sends_side_chat_context_inline_once_for_the_first_turn_that_reaches_the_provider() {
    for (name, chat, runtime_mode, context) in inline_rows() {
        let resends_original =
            chat.unsent_resume && (!chat.accepted_resume || chat.restarted_resume);
        let world = World::new(resume(chat));

        assert_eq!(world.start().await, Ok(()), "{name}");

        let opened =
            (world.state().opens.iter()).any(|(_, policy)| policy.runtime_mode == runtime_mode);
        assert!(opened, "{name}");
        let texts = world.sent();
        assert_eq!(texts.len(), 1, "{name}");
        if resends_original || context.is_empty() {
            let original = if resends_original {
                "Original request"
            } else {
                ""
            };
            assert_eq!(texts[0], with_inline_context(context, original), "{name}");
        } else {
            // A resume that has to carry context still tells the agent to continue.
            let prefix = with_inline_context(context, "");
            let rest = texts[0].strip_prefix(&prefix);
            assert!(
                rest.is_some_and(|rest| !rest.trim().is_empty()),
                "{name}: {}",
                texts[0]
            );
        }
        let resumed = world.state().turns[0].resume == Some(true);
        assert_eq!(resumed, context.is_empty() && !resends_original, "{name}");
        let expected = json!([{
            "id": "side-chat-context",
            "toProviderThreadId": PROVIDER_THREAD,
            "delivery": { "nativeThreadId": "side-chat-native", "status": "inline" },
        }]);
        let handoffs = json!(world.projection().context_handoffs);
        assert!(matches(&handoffs, &expected), "{name}: {handoffs}");
    }
}

/// Makes the run start on a fresh session, after two failed sends that each left a note.
fn start_fresh(world: &World, scheduled: bool) {
    let projection = &mut world.state().projection;
    let current = projection.runs.last_mut().unwrap();
    current["freshContext"] = json!(true);
    let current = current.clone();
    // Each send that fails before the side chat's fork resolves leaves its own note.
    let retry = json!({ "id": "side-chat-context-retry" });
    let retry = spread(&projection.context_handoffs[0], retry);
    projection.context_handoffs.push(retry);
    if !scheduled {
        return;
    }
    projection.turn_items.push(json!({
        "type": "user_message",
        "id": "scheduled-fresh-message",
        "threadId": THREAD,
        "runId": current["id"],
        "nodeId": null,
        "providerThreadId": current["providerThreadId"],
        "providerTurnId": null,
        "nativeItemRef": null,
        "parentItemId": null,
        "ordinal": 0,
        "status": "completed",
        "title": null,
        "startedAt": AT,
        "completedAt": AT,
        "updatedAt": AT,
        "createdBy": "user",
        "creationSource": "server",
        "messageId": current["userMessageId"],
        "text": "Start over",
        "inputIntent": "turn_start",
        "attachments": [],
        "scheduledTaskId": "fresh-session-task",
    }));
}

#[tokio::test]
async fn a_fresh_run_starts_without_failed_runs_side_chat_notes_an_unscheduled_one_retires_them() {
    for (scheduled, status) in [(false, "superseded"), (true, "ready")] {
        let world = World::new(Options {
            text: "Start over".to_owned(),
            side_chat: Some(side_chat("failed")),
            ..Options::default()
        });
        start_fresh(&world, scheduled);

        assert_eq!(world.start().await, Ok(()), "scheduled: {scheduled}");

        assert_eq!(
            world.state().turns[0].message.text,
            "Start over",
            "scheduled: {scheduled}"
        );
        let handoffs = world.projection().context_handoffs;
        let notes: Vec<(Option<&Value>, Option<&Value>)> = (handoffs.iter())
            .map(|handoff| (handoff.get("status"), handoff.get("delivery")))
            .collect();
        let status = json!(status);
        let expected = [(Some(&status), None), (Some(&status), None)];
        assert_eq!(notes, expected, "scheduled: {scheduled}");
    }
}

/// A planned native fork of the parent, and what comes of it.
struct ForkCase {
    native_fork_from: &'static str,
    can_fork_while_source_running: bool,
    exposes_native_turn_id: Option<bool>,
    synthetic_source_boundary: bool,
    forks: bool,
}

#[tokio::test]
async fn runs_a_planned_native_side_chat_fork_when_the_parent_is_idle_or_busy() {
    let row = |native_fork_from, can_fork_while_source_running, synthetic, forks| ForkCase {
        native_fork_from,
        can_fork_while_source_running,
        exposes_native_turn_id: None,
        synthetic_source_boundary: synthetic,
        forks,
    };
    let cases = [
        row("idle", false, false, true),
        row("busy", true, false, true),
        row("busy", false, false, false),
        row("busy", true, true, false),
        ForkCase {
            exposes_native_turn_id: Some(false),
            ..row("busy", true, true, true)
        },
    ];
    for (index, case) in cases.into_iter().enumerate() {
        let name = format!("row {index}, parent {}", case.native_fork_from);
        let world = World::new(Options {
            text: "What is the main thread doing?".to_owned(),
            can_fork_while_source_running: Some(case.can_fork_while_source_running),
            exposes_native_turn_id: case.exposes_native_turn_id,
            side_chat: Some(SideChat {
                native_fork_from: Some(case.native_fork_from),
                synthetic_source_boundary: case.synthetic_source_boundary,
                ..side_chat("current")
            }),
            ..Options::default()
        });

        assert_eq!(world.start().await, Ok(()), "{name}");

        assert_fork(&world, case.forks, &name);
    }
}

#[track_caller]
fn assert_fork(world: &World, forks: bool, name: &str) {
    let calls = world.state().forks.clone();
    assert_eq!(calls.len(), usize::from(forks), "{name}");
    // The parent's rolled-back turn is gone from its native conversation.
    let turns = (calls.first())
        .and_then(|call| call.source_provider_turns.as_ref())
        .map(|turns| {
            turns
                .iter()
                .map(|turn| turn["id"].clone())
                .collect::<Vec<_>>()
        });
    let expected = forks.then(|| vec![json!("side-chat-parent-turn-1")]);
    assert_eq!(turns, expected, "{name}");
    if forks {
        let turn = calls[0].provider_turn_id.as_deref();
        assert_eq!(turn, Some("side-chat-parent-turn-1"), "{name}");
    }
    let (status, handoff_ids) = if forks {
        ("consumed", json!([]))
    } else {
        ("resolved_portable", json!(["side-chat-fork-context"]))
    };
    let projection = world.projection();
    let transfers = json!(projection.context_transfers);
    let expected = json!([{ "id": "side-chat-fork", "status": status }]);
    assert!(matches(&transfers, &expected), "{name}: {transfers}");
    let text = world.sent().swap_remove(0);
    assert_eq!(text.contains("PARENT_HISTORY"), !forks, "{name}");
    assert_eq!(
        projection.provider_threads[0]["handoffIds"], handoff_ids,
        "{name}"
    );
}

#[tokio::test]
async fn goal_prompts_go_verbatim_whether_or_not_goals_are_native() {
    for goal_driver in ["opencode", "antigravity"] {
        for (native_goals, resuming) in [(false, false), (false, true), (true, false), (true, true)]
        {
            let name = format!("{goal_driver}, native: {native_goals}, resuming: {resuming}");
            let text = if resuming { "" } else { "/goal all tests pass" };
            let world = World::new(Options {
                text: text.to_owned(),
                manual_continuation: resuming,
                goal_driver: Some(goal_driver),
                native_goals: Some(native_goals),
                side_chat: Some(SideChat {
                    switched_provider: true,
                    unsent_resume: resuming,
                    ..side_chat("failed")
                }),
                ..Options::default()
            });
            if resuming {
                for message in &mut world.state().projection.messages {
                    if message["id"] == "original-unsent-message" {
                        message["text"] = json!("/goal all tests pass");
                    }
                }
            }
            world.on("tryHandlePromptCommand", |_, _| async { Go::Interrupt });
            assert_eq!(world.start().await, Ok(()), "{name}");
            assert_eq!(
                world.state().turns[0].message.text,
                "/goal all tests pass",
                "{name}"
            );
        }
    }
}

fn parent_message(ordinal: u8, run: &Value, text: &str) -> Value {
    json!({
        "type": "user_message",
        "id": format!("parent-item-{ordinal}"),
        "threadId": PARENT,
        "runId": run["id"],
        "nodeId": null,
        "providerThreadId": run["providerThreadId"],
        "providerTurnId": null,
        "nativeItemRef": null,
        "parentItemId": null,
        "ordinal": ordinal,
        "status": "completed",
        "title": null,
        "startedAt": AT,
        "completedAt": AT,
        "updatedAt": AT,
        "createdBy": "user",
        "creationSource": "server",
        "messageId": format!("parent-message-{ordinal}"),
        "text": text,
        "inputIntent": "turn_start",
        "attachments": [],
    })
}

/// Puts a kept run before the parent's selected one, each with a message of its own.
fn add_kept_run(world: &World) {
    let parent = &mut world.state().parent;
    let selected = parent.runs[0].clone();
    let kept = json!({
        "id": "side-chat-kept-run",
        "ordinal": 1,
        "activeAttemptId": null,
        "status": "completed",
    });
    let kept = spread(&selected, kept);
    parent.turn_items = vec![
        parent_message(0, &kept, "KEPT_HISTORY"),
        parent_message(1, &selected, "ROLLED_BACK_HISTORY"),
    ];
    for run in &mut parent.runs {
        run["ordinal"] = json!(run["ordinal"].as_i64().unwrap() + 1);
    }
    parent.runs.insert(0, kept);
}

/// The parent rolls back the selected run while its fork is under way.
async fn roll_back_during_fork(world: Arc<World>, _nth: usize) -> Go {
    for run in &mut world.state().parent.runs {
        if run["id"] == "side-chat-parent-run" {
            run["status"] = json!("rolled_back");
        }
    }
    Go::Fail
}

#[tokio::test]
async fn recovers_a_planned_native_fork_after_the_parent_rolls_back() {
    for (rollback, fork_calls) in [("before-start", 0), ("during-fork", 1)] {
        let world = World::new(Options {
            text: "Continue from the selected turn".to_owned(),
            side_chat: Some(SideChat {
                native_fork_from: Some("idle"),
                source_rolled_back: rollback == "before-start",
                ..side_chat("current")
            }),
            ..Options::default()
        });
        add_kept_run(&world);
        world.on("forkThread", roll_back_during_fork);

        assert_eq!(world.start().await, Ok(()), "{rollback}");

        assert_eq!(world.state().forks.len(), fork_calls, "{rollback}");
        let projection = world.projection();
        let transfers = json!(projection.context_transfers);
        let expected = json!([{ "id": "side-chat-fork", "status": "resolved_portable" }]);
        assert!(matches(&transfers, &expected), "{rollback}: {transfers}");
        assert!(world.sent()[0].contains("PARENT_HISTORY"), "{rollback}");
        let handoff_ids = &projection.provider_threads[0]["handoffIds"];
        assert_eq!(
            *handoff_ids,
            json!(["side-chat-fork-context"]),
            "{rollback}"
        );
        let items: Vec<Value> = (world.state().handoffs[0].items.iter())
            .map(|item| item["id"].clone())
            .collect();
        assert_eq!(items, [json!("parent-item-0")], "{rollback}");
    }
}
