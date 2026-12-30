//! Prompts that are commands for the provider's account, and prompts or models that are refused
//! before a session opens.

use std::sync::Arc;

use ortres_provider::provider_acp_registry::server_driver::CHECKING_AGENT;
use ortres_provider::provider_options::ModelSelection;
use ortres_shared::assistant_citations::{
    AssistantCitation, expand_assistant_citations_for_provider, serialize_assistant_citation,
};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::super::*;
use super::harness::*;
use crate::orchestrator::helpers::find;
use crate::orchestrator::steer::ensure_steering_message::PROVIDER_SEND_TURN_MAX_INPUT_CHARS;

fn last_run_status(world: &World) -> Value {
    world.projection().runs.last().unwrap()["status"].clone()
}

fn set_thread_status(world: &World, status: &str) {
    for thread in &mut world.state().projection.provider_threads {
        if thread["id"] == PROVIDER_THREAD {
            thread["status"] = json!(status);
        }
    }
}

#[tokio::test]
async fn signs_out_the_existing_native_provider_before_opening_the_newly_selected_provider() {
    for status in ["not_loaded", "error"] {
        let world = World::new(Options {
            text: "/logout".to_owned(),
            previous_native_session: true,
            ..Options::default()
        });
        set_thread_status(&world, status);

        assert_eq!(world.start().await, Ok(()), "{status}");
        assert_eq!(world.start().await, Ok(()), "{status}");

        let commands = world.state().commands.clone();
        let logout = TryHandlePromptCommandInput {
            instance_id: OLD_INSTANCE.to_owned(),
            text: "/logout".to_owned(),
            has_attachments: false,
            sent_by_person: true,
        };
        assert_eq!(commands, [logout], "{status}");
        assert_eq!(world.count("open"), 0, "{status}");
        assert_eq!(world.count("startRootRun"), 0, "{status}");
        let projection = world.projection();
        assert_eq!(last_run_status(&world), "completed", "{status}");
        assert_eq!(projection.attempts[0]["status"], "completed", "{status}");
        assert_eq!(projection.nodes[0]["status"], "completed", "{status}");
        let item = json!([{
            "type": "command_execution",
            "title": "Provider signed out",
            "output": "Provider signed out",
            "status": "completed",
        }]);
        let items = json!(projection.turn_items);
        assert!(matches(&items, &item), "{status}: {items}");
        assert_eq!(projection.provider_turns, Vec::<Value>::new(), "{status}");
        assert_eq!(projection.checkpoints, Vec::<Value>::new(), "{status}");
        let thread = find(&projection.provider_threads, Some(PROVIDER_THREAD)).unwrap();
        assert_eq!(thread["status"], status, "{status}");
    }
}

#[tokio::test]
async fn does_not_let_name_sign_a_provider_out() {
    let rows = [
        ("an agent", Some("agent"), None),
        // A scheduled delivery keeps its task author's createdBy.
        ("a scheduled task", None, Some("task")),
    ];
    for (name, created_by, scheduled_task_id) in rows {
        let world = World::new(Options {
            text: "/logout".to_owned(),
            created_by,
            scheduled_task_id,
            previous_native_session: true,
            ..Options::default()
        });

        assert_eq!(world.start().await, Ok(()), "{name}");

        let commands = world.state().commands.clone();
        assert_eq!(commands.len(), 1, "{name}");
        assert!(!commands[0].sent_by_person, "{name}");
    }
}

#[tokio::test]
async fn rejects_compaction_without_conversation_context_after_prior_compactions() {
    let rows: [&'static [&'static str]; 2] = [&[], &["/compact", " /COMPACT "]];
    for previous_messages in rows {
        let name = format!("{} prior compactions", previous_messages.len());
        let world = World::new(Options {
            text: "/compact".to_owned(),
            previous_messages,
            ..Options::default()
        });

        assert_eq!(world.start().await, Ok(()), "{name}");

        assert_eq!(world.count("open"), 0, "{name}");
        assert_eq!(world.count("tryHandlePromptCommand"), 0, "{name}");
        assert_eq!(world.count("startRootRun"), 0, "{name}");
        assert_eq!(last_run_status(&world), "failed", "{name}");
        let item = json!([{
            "type": "error",
            "failure": {
                "class": "validation_error",
                "message": "Start a conversation before compacting this thread.",
            },
        }]);
        let items = json!(world.turn_items());
        assert!(matches(&items, &item), "{name}: {items}");
    }
}

#[tokio::test]
async fn rejects_citation_expansion_before_opening_a_provider_session() {
    let marker = serialize_assistant_citation(&AssistantCitation {
        version: 1,
        environment_id: "env".to_owned(),
        thread_id: "thread".to_owned(),
        message_id: "assistant".to_owned(),
        text: "\u{1}".repeat(8_000),
        comment: None,
        start: 0,
        end: 8_000,
        prefix: String::new(),
        suffix: String::new(),
    });
    let text = "x".repeat(80_000) + &marker;
    let units = |text: &str| text.encode_utf16().count() as u64;
    assert!(units(&text) < PROVIDER_SEND_TURN_MAX_INPUT_CHARS);
    let expanded = expand_assistant_citations_for_provider(&text);
    assert!(units(&expanded) > PROVIDER_SEND_TURN_MAX_INPUT_CHARS);
    let world = World::new(Options {
        text: text.clone(),
        ..Options::default()
    });

    assert_eq!(world.start().await, Ok(()));

    assert_eq!(world.count("open"), 0);
    assert_eq!(world.count("startTurn"), 0);
    assert_eq!(last_run_status(&world), "failed");
    let items = world.turn_items();
    assert_matches(
        &json!(items),
        &json!([{ "type": "error", "failure": { "class": "validation_error" } }]),
    );
    let message = items[0]["failure"]["message"].as_str().unwrap();
    assert!(message.contains("120,000"), "{message}");
    assert_eq!(world.projection().messages[0]["text"], text.as_str());
}

/// A run on a saved `gpt-5.4`, with a ready catalog that holds only `model`.
fn with_catalog(model: Value) -> Arc<World> {
    with_announced_catalog(model, None)
}

fn with_announced_catalog(model: Value, message: Option<&str>) -> Arc<World> {
    World::new(Options {
        text: "Continue".to_owned(),
        previous_turn: Some(PreviousTurn {
            run_status: "completed",
            turn_status: "completed",
            ..PreviousTurn::default()
        }),
        providers: Some(vec![json!({
            "instanceId": "codex-personal",
            "driver": "codex",
            "displayName": "Codex Personal",
            "enabled": true,
            "installed": true,
            "version": "2.0.0",
            "status": "ready",
            "message": message,
            "auth": { "status": "authenticated" },
            "checkedAt": "2026-10-30T00:00:00.000Z",
            "models": [model],
            "slashCommands": [],
            "skills": [],
        })]),
        ..Options::default()
    })
}

#[tokio::test]
async fn fails_with_an_actionable_error_before_opening_a_session_when_the_saved_model_is_no_longer_in_a_ready_catalog()
 {
    let world = with_catalog(json!({
        "slug": "gpt-5.6", "name": "GPT-5.6", "isCustom": false, "capabilities": null,
    }));

    assert_eq!(world.start().await, Ok(()));

    assert_eq!(world.count("open"), 0);
    assert_eq!(world.count("startTurn"), 0);
    assert_eq!(last_run_status(&world), "failed");
    let items = world.turn_items();
    assert_matches(
        &json!(items),
        &json!([{
            "type": "error",
            "title": "Model is no longer available",
            "failure": { "class": "validation_error" },
        }]),
    );
    let message = items[0]["failure"]["message"].as_str().unwrap();
    assert!(
        message.contains("Model \"gpt-5.4\" is no longer available"),
        "{message}"
    );
    assert!(message.contains("GPT-5.6 (gpt-5.6)"), "{message}");
}

#[tokio::test]
async fn runs_a_saved_model_while_the_agent_is_still_asked_for_its_models() {
    let placeholder = json!({
        "slug": "default", "name": "Default", "isCustom": false, "capabilities": null,
    });
    let world = with_announced_catalog(placeholder, Some(CHECKING_AGENT));

    assert_eq!(world.start().await, Ok(()));

    let opens = world.state().opens.clone();
    assert!(!opens.is_empty());
    assert!(
        (opens.iter()).all(|(selection, _)| selection.model == "gpt-5.4"),
        "{opens:?}"
    );
}

#[tokio::test]
async fn remaps_a_saved_model_matching_a_successor_alias_before_opening_the_provider_session() {
    let world = with_catalog(json!({
        "slug": "gpt-5.6",
        "name": "GPT-5.6",
        "aliases": ["gpt-5.4"],
        "isCustom": false,
        "capabilities": null,
    }));

    assert_eq!(world.start().await, Ok(()));

    let opens = world.state().opens.clone();
    let remapped = ModelSelection {
        instance_id: "codex-personal".to_owned(),
        model: "gpt-5.6".to_owned(),
        options: None,
    };
    assert!(opens.iter().any(|(selection, _)| *selection == remapped));
}

#[tokio::test]
async fn fails_with_the_models_unavailable_reason_when_a_reconciled_custom_model_is_no_longer_offered()
 {
    let reason = "Model \"gpt-5.4\" is no longer offered by this provider.";
    let world = with_catalog(json!({
        "slug": "gpt-5.4",
        "name": "gpt-5.4",
        "isCustom": true,
        "unavailableReason": reason,
        "capabilities": null,
    }));

    assert_eq!(world.start().await, Ok(()));

    assert_eq!(world.count("open"), 0);
    assert_eq!(last_run_status(&world), "failed");
    assert_matches(
        &json!(world.turn_items()),
        &json!([{
            "type": "error",
            "failure": { "class": "validation_error", "message": reason },
        }]),
    );
}
