//! Port of `packages/provider-pi/src/server/adapter.ts` lines 4213–4521 (#2609): the session tree
//! and the entry a fork starts from. The walk itself is in `server_adapter_discovery_fork`.

use std::future::Future;

use ortres_shared::date_parse::date_parse;
use serde_json::Value;

use super::{PI_PROVIDER, PiFailure, native_thread_id};
use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_core::server_provider_adapter::{
    ProviderAdapterV2RollbackTarget, ProviderAdapterV2ThreadSnapshot,
};
use crate::server_adapter_discovery_fork::pi_fork_entry as fork_entry_in;
pub use crate::server_adapter_discovery_fork::{
    PiForkBoundary, PiForkTurn, PiSessionEntry, historical_fork_candidate, pi_fork_boundary,
    pi_session_listing, pi_turn_entry_id, read_pi_session_entry,
};

/// `decodeSessionLine`.
pub fn decode_session_line(line: &[u8]) -> Option<Value> {
    serde_json::from_str(&String::from_utf8_lossy(line)).ok()
}

/// What the fork functions read of an `OrchestrationV2ProviderTurn`.
pub fn fork_turn(turn: &Value) -> PiForkTurn {
    let reference = |key: &str| Some(turn[key].clone()).filter(|value| !value.is_null());
    let time = |key: &str| turn[key].as_str().map(str::to_owned);
    PiForkTurn {
        ordinal: turn["ordinal"].as_i64().unwrap_or_default(),
        native_turn_ref: reference("nativeTurnRef"),
        native_thread_ref: reference("nativeThreadRef"),
        started_at: time("startedAt"),
        completed_at: time("completedAt"),
    }
}

/// `piForkBoundary(rollbackInput)`.
pub fn rollback_boundary(
    target: &ProviderAdapterV2RollbackTarget,
    provider_thread_turns: &[Value],
) -> PiForkBoundary {
    let target = match target {
        ProviderAdapterV2RollbackTarget::ThreadStart { .. } => None,
        ProviderAdapterV2RollbackTarget::ProviderTurn { provider_turn, .. } => {
            Some(fork_turn(provider_turn))
        }
    };
    let turns: Vec<PiForkTurn> = provider_thread_turns.iter().map(fork_turn).collect();
    pi_fork_boundary(target.as_ref(), &turns, None)
}

/// `boundary.turn.nativeThreadRef?.nativeId`.
pub fn boundary_file(boundary: &PiForkBoundary) -> Option<String> {
    match boundary {
        PiForkBoundary::Nothing => None,
        PiForkBoundary::Entry { turn, .. } | PiForkBoundary::Uncaptured { turn, .. } => turn
            .native_thread_ref
            .as_ref()
            .and_then(|reference| reference["nativeId"].as_str())
            .map(str::to_owned),
    }
}

/// `piForkEntry`; `None` when the boundary is nothing. Reads the session tree only for an
/// uncaptured boundary.
pub async fn pi_fork_entry(
    boundary: &PiForkBoundary,
    provider_thread_created_at: &str,
    read_entries: impl Future<Output = Result<Value, PiFailure>> + Send,
) -> Result<Option<String>, PiFailure> {
    let listing = match boundary {
        PiForkBoundary::Nothing => return Ok(None),
        PiForkBoundary::Entry { entry_id, .. } => return Ok(Some(entry_id.clone())),
        PiForkBoundary::Uncaptured { .. } => pi_session_listing(&read_entries.await?),
    };
    let created_at = date_parse(provider_thread_created_at).unwrap_or(i64::MAX);
    fork_entry_in(boundary, listing.as_ref(), created_at)
        .map(Some)
        .map_err(|detail| {
            PiFailure::Adapter(ProviderAdapterV2Error::Protocol {
                driver: PI_PROVIDER.to_owned(),
                detail,
                reason: None,
                payload: None,
                cause: None,
            })
        })
}

/// `piThreadSnapshot`.
pub fn pi_thread_snapshot(provider_thread: Value) -> ProviderAdapterV2ThreadSnapshot {
    ProviderAdapterV2ThreadSnapshot {
        provider_thread,
        messages: Vec::new(),
        reasoning_message_ids: None,
        runtime_requests: Vec::new(),
        provider_payload: None,
    }
}

/// `turn?.nativeThreadRef?.nativeId ?? undefined`.
pub fn turn_session_file(turn: Option<&Value>) -> Option<String> {
    turn.and_then(native_thread_id).map(str::to_owned)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    fn turn(ordinal: u64, reference: Value) -> Value {
        json!({
            "id": format!("turn-{ordinal}"),
            "ordinal": ordinal,
            "nativeTurnRef": reference,
            "nativeThreadRef": { "driver": "pi", "nativeId": "/s/a.jsonl", "strength": "strong" },
            "startedAt": format!("2026-01-01T00:0{ordinal}:00.000Z"),
            "completedAt": format!("2026-01-01T00:0{ordinal}:30.000Z"),
        })
    }

    fn strong(entry: &str) -> Value {
        json!({ "driver": "pi", "nativeId": entry, "strength": "strong" })
    }

    fn weak() -> Value {
        json!({ "driver": "pi", "nativeId": "synthetic", "strength": "weak" })
    }

    fn after(target: &Value, turns: &[Value]) -> PiForkBoundary {
        rollback_boundary(
            &ProviderAdapterV2RollbackTarget::ProviderTurn {
                checkpoint_id: "checkpoint".to_owned(),
                app_run_ordinal: 1,
                provider_turn: target.clone(),
                message: None,
            },
            turns,
        )
    }

    async fn unread() -> Result<Value, PiFailure> {
        Err(PiFailure::Platform("the tree was read".to_owned()))
    }

    #[tokio::test]
    async fn a_captured_boundary_never_reads_the_tree() {
        let turns = [
            turn(1, strong("one")),
            turn(2, Value::Null),
            turn(3, strong("three")),
        ];
        let boundary = after(&turns[0], &turns);
        assert_eq!(boundary_file(&boundary).as_deref(), Some("/s/a.jsonl"));
        let entry = pi_fork_entry(&boundary, "2026-01-01T00:00:00.000Z", unread()).await;
        assert_eq!(entry, Ok(Some("three".to_owned())));
        let nothing = after(&turns[2], &turns);
        let entry = pi_fork_entry(&nothing, "2026-01-01T00:00:00.000Z", unread()).await;
        assert_eq!(entry, Ok(None));
    }

    #[tokio::test]
    async fn an_uncaptured_boundary_is_found_by_its_time() {
        let turns = [turn(1, strong("one")), turn(2, weak())];
        let boundary = after(&turns[0], &turns);
        let entry = |id: &str, parent: Value, at: &str| {
            json!({
                "id": id, "parentId": parent, "type": "message", "timestamp": at,
                "message": { "role": "user" },
            })
        };
        let tree = json!({
            "leafId": "two",
            "entries": [
                entry("one", Value::Null, "2026-01-01T00:01:00.000Z"),
                entry("two", json!("one"), "2026-01-01T00:02:01.000Z"),
            ],
        });
        let created = "2026-01-01T00:00:00.000Z";
        let found = pi_fork_entry(&boundary, created, async { Ok(tree) }).await;
        assert_eq!(found, Ok(Some("two".to_owned())));
        let missing = pi_fork_entry(&boundary, created, async { Ok(Value::Null) }).await;
        assert_eq!(
            missing.unwrap_err().to_cause()["message"],
            "pi provider protocol error: Pi turn 2 has no captured session-tree entry and none was found in the session tree."
        );
    }
}
