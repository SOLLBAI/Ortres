#![allow(dead_code)]

//! Port of `apps/server/src/orchestration-v2/EffectOutbox.ts` lines 301–808.

use serde_json::Value;

use super::{
    EffectOutboxError, EffectRow, OrchestrationEffectStatusV2, OrchestrationEffectV2,
    decode_request,
};

/// `rowToEffect`: decodes the request payload and parses the stored status.
pub fn row_to_effect(row: &EffectRow) -> Result<OrchestrationEffectV2, serde_json::Error> {
    let request = decode_request(&row.payload_json)?;
    let status: OrchestrationEffectStatusV2 =
        serde_json::from_value(Value::String(row.status.clone()))?;
    Ok(OrchestrationEffectV2 {
        id: row.effect_id.clone(),
        command_id: row.command_id.clone(),
        thread_id: row.thread_id.clone(),
        request,
        status,
        attempt_count: row.attempt_count,
        available_at: row.available_at.clone(),
        lease_owner: row.lease_owner.clone(),
        created_at: row.created_at.clone(),
        updated_at: row.updated_at.clone(),
        completed_at: row.completed_at.clone(),
        last_error: row.last_error.clone(),
    })
}

/// `decodeRows(operation, rows)`: decodes rows or wraps the first failure in an `EffectOutboxError`.
pub fn decode_rows(
    operation: &str,
    rows: &[EffectRow],
) -> Result<Vec<OrchestrationEffectV2>, EffectOutboxError> {
    let mut effects = Vec::with_capacity(rows.len());
    for row in rows {
        match row_to_effect(row) {
            Ok(effect) => effects.push(effect),
            Err(cause) => {
                return Err(EffectOutboxError {
                    operation: operation.to_string(),
                    effect_id: None,
                    cause: Some(Value::String(cause.to_string())),
                });
            }
        }
    }
    Ok(effects)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::effect_outbox::{OrchestrationEffectRequestV2, PendingOrchestrationEffectV2};
    use serde_json::json;

    fn row(status: &str, payload_json: &str) -> EffectRow {
        EffectRow {
            effect_id: "effect-1".to_string(),
            command_id: "cmd-1".to_string(),
            thread_id: "thread-1".to_string(),
            effect_type: "preview.cleanup".to_string(),
            payload_json: payload_json.to_string(),
            status: status.to_string(),
            attempt_count: 2,
            available_at: "2026-01-01T00:00:00.000Z".to_string(),
            lease_owner: Some("worker-1".to_string()),
            created_at: "2026-01-01T00:00:00.000Z".to_string(),
            updated_at: "2026-01-01T00:00:00.000Z".to_string(),
            completed_at: Some("2026-01-01T00:01:00.000Z".to_string()),
            last_error: Some("boom".to_string()),
        }
    }

    #[test]
    fn row_to_effect_maps_every_column_and_every_status() {
        for (status_text, status) in [
            ("pending", OrchestrationEffectStatusV2::Pending),
            ("running", OrchestrationEffectStatusV2::Running),
            ("succeeded", OrchestrationEffectStatusV2::Succeeded),
            ("failed", OrchestrationEffectStatusV2::Failed),
            ("cancelled", OrchestrationEffectStatusV2::Cancelled),
        ] {
            let effect = row_to_effect(&row(status_text, r#"{"type":"preview.cleanup"}"#))
                .expect("decode row");
            assert_eq!(
                effect,
                OrchestrationEffectV2 {
                    id: "effect-1".to_string(),
                    command_id: "cmd-1".to_string(),
                    thread_id: "thread-1".to_string(),
                    request: OrchestrationEffectRequestV2::PreviewCleanup,
                    status,
                    attempt_count: 2,
                    available_at: "2026-01-01T00:00:00.000Z".to_string(),
                    lease_owner: Some("worker-1".to_string()),
                    created_at: "2026-01-01T00:00:00.000Z".to_string(),
                    updated_at: "2026-01-01T00:00:00.000Z".to_string(),
                    completed_at: Some("2026-01-01T00:01:00.000Z".to_string()),
                    last_error: Some("boom".to_string()),
                }
            );
        }
    }

    #[test]
    fn row_to_effect_rejects_bad_payload_json_and_bad_status() {
        assert!(row_to_effect(&row("pending", "not json")).is_err());
        assert!(row_to_effect(&row("pending", r#"{"type":"unknown"}"#)).is_err());
        assert!(row_to_effect(&row("bogus", r#"{"type":"preview.cleanup"}"#)).is_err());
    }

    #[test]
    fn decode_rows_maps_success_and_wraps_failures_with_the_operation_name() {
        let good = row("succeeded", r#"{"type":"terminal.cleanup"}"#);
        let decoded = decode_rows("list", std::slice::from_ref(&good)).expect("decode rows");
        assert_eq!(decoded.len(), 1);
        assert_eq!(
            decoded[0].request,
            OrchestrationEffectRequestV2::TerminalCleanup
        );
        assert!(decode_rows("first-steer", &[]).expect("empty").is_empty());

        let bad = row("pending", "not json");
        let error = decode_rows("list", &[good, bad]).expect_err("bad row fails");
        assert_eq!(error.operation, "list");
        assert_eq!(error.effect_id, None);
        assert!(error.cause.is_some());
        assert_eq!(error.message(), "Orchestration effect outbox list failed.");
    }

    #[test]
    fn pending_effect_shape_is_available_from_part_one() {
        let pending = PendingOrchestrationEffectV2 {
            id: "effect-1".to_string(),
            command_id: "cmd-1".to_string(),
            thread_id: "thread-1".to_string(),
            request: OrchestrationEffectRequestV2::ScheduledTasksCleanup,
            available_at: Some("2026-01-01T00:00:00.000Z".to_string()),
        };
        assert_eq!(
            serde_json::to_value(&pending).expect("serialize pending"),
            json!({
                "id": "effect-1",
                "commandId": "cmd-1",
                "threadId": "thread-1",
                "request": {"type": "scheduled-tasks.cleanup"},
                "availableAt": "2026-01-01T00:00:00.000Z"
            })
        );
    }
}
