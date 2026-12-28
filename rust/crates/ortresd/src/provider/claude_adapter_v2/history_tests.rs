use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2ForkThreadInput, ProviderAdapterV2RollbackThreadInput,
};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::*;

fn turn(ordinal: u64, native_id: &str, status: &str) -> Value {
    json!({
        "id": format!("turn-{ordinal}"),
        "providerThreadId": "thread",
        "nativeTurnRef": { "driver": DRIVER, "nativeId": native_id, "strength": "weak" },
        "ordinal": ordinal,
        "status": status,
    })
}

fn silent(ordinal: u64) -> Value {
    turn(ordinal, "turn:attempt", "completed")
}

fn rollback(turns: &[Value], text: &str) -> Result<Option<String>, Failure> {
    let input: ProviderAdapterV2RollbackThreadInput = serde_json::from_value(json!({
        "providerThread": { "id": "thread" },
        "target": {
            "type": "provider_turn",
            "checkpointId": "checkpoint",
            "appRunOrdinal": 1,
            "providerTurn": silent(2),
            "message": { "role": "user", "text": text, "attachments": [] },
        },
        "providerThreadTurns": turns,
    }))
    .unwrap();
    rollback_resume_session_at(&input)
}

fn fork(head: Value, turns: &[Value]) -> Result<Option<String>, Failure> {
    let input: ProviderAdapterV2ForkThreadInput = serde_json::from_value(json!({
        "sourceProviderThread": { "id": "thread", "nativeConversationHeadRef": head },
        "sourceProviderTurns": turns,
        "providerTurnId": "turn-2",
        "targetThreadId": "target",
    }))
    .unwrap();
    fork_up_to_message_id(&input)
}

// 10075 "never records a subagent uuid for a turn with no main-thread assistant message", from
// its rollback on
#[test]
fn a_turn_without_a_message_bounds_only_what_is_safe() {
    assert_eq!(rollback(&[silent(2)], "Done.").unwrap(), None);
    let refused = rollback(&[silent(2), silent(3)], "Done.").unwrap_err();
    assert!(
        refused
            .to_cause()
            .to_string()
            .contains("no SDK assistant message cursor")
    );

    let turns = [turn(1, "earlier-cursor", "completed"), silent(2), silent(3)];
    assert!(rollback(&turns, "Done.").is_err());
    let past = rollback(&turns, "/compact").unwrap();
    assert_eq!(past.as_deref(), Some("earlier-cursor"));

    // Rollback pins the head but leaves the rolled-back turns in Claude's transcript.
    let head = json!({ "driver": DRIVER, "nativeId": "earlier-cursor", "strength": "weak" });
    let bounded = fork(head.clone(), &turns[..2]).unwrap();
    assert_eq!(bounded.as_deref(), Some("earlier-cursor"));
    // A running later turn writes past the head.
    let running = [turns[0].clone(), silent(2), turn(3, "turn:next", "running")];
    let busy = fork(head, &running).unwrap_err();
    assert!(
        busy.to_cause()
            .to_string()
            .contains("no SDK assistant message cursor")
    );
}

#[test]
fn a_fork_needs_its_source_turn() {
    let refused = fork(Value::Null, &[silent(1)]).unwrap_err();
    assert!(
        refused
            .to_cause()
            .to_string()
            .contains("was not found in provider thread")
    );
}
