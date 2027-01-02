//! `getLimitRecoveryCandidates` and `getLimitRecoveryWakeAt`, ported from
//! `apps/server/src/orchestration-v2/ProjectionStore.ts`. Rows are answered encoded.

use rusqlite::{Connection, named_params};
use serde_json::{Value, json};

use crate::control_reads::ProjectionStoreSetupError;
use crate::payload_scalars::format_iso_millis;
use crate::settlement_candidates::{decode_thread, encoded_time, readable, rejected, setup};
use crate::shell_latest_run::thread_error_summary;
use crate::shell_turn_item::decode_failure;
use crate::turn_item_payload::{TurnItemPayload, decode_turn_item_payload};

const CANDIDATES: &str = r#"
SELECT t.payload_json, r.run_id, r.completed_at,
  item.payload_json AS failure_payload_json,
  (
    SELECT json_extract(session.payload_json, '$.lastError')
    -- Keep bindings outermost: one provider instance can hold every session.
    FROM orchestration_v2_projection_provider_session_bindings binding
    CROSS JOIN orchestration_v2_projection_provider_sessions session
      ON session.provider_session_id = binding.provider_session_id
    WHERE binding.thread_id = t.thread_id
      AND session.provider_instance_id = t.provider_instance_id
    ORDER BY session.updated_at DESC, session.provider_session_id DESC
    LIMIT 1
  ) AS last_error
FROM orchestration_v2_projection_threads t
INNER JOIN orchestration_v2_projection_runs r ON r.run_id = (
  SELECT latest.run_id FROM orchestration_v2_projection_runs latest
  WHERE latest.thread_id = t.thread_id
    AND latest.status <> 'queued'
    AND NOT (
      latest.status = 'cancelled'
      AND json_extract(latest.payload_json, '$.startedAt') IS NULL
    )
  -- latestExecutedRun: the run that ended last (runRanAfter).
  ORDER BY latest.completed_at IS NULL DESC, latest.completed_at DESC,
    latest.ordinal DESC, latest.run_id DESC
  LIMIT 1
) AND r.status = 'failed'
INNER JOIN orchestration_v2_projection_turn_items item ON item.turn_item_id = (
  SELECT error.turn_item_id FROM orchestration_v2_projection_turn_items error
  WHERE error.thread_id = t.thread_id AND error.run_id = r.run_id
    AND error.type = 'error' AND error.status = 'failed'
    AND error.node_id IS json_extract(r.payload_json, '$.rootNodeId')
  ORDER BY error.updated_at DESC, error.ordinal DESC, error.turn_item_id DESC
  LIMIT 1
)
WHERE t.deleted_at IS NULL
  -- The sweep runs every scheduler tick. Without this list the latest-run
  -- lookup above sorts every run of every thread, tens of milliseconds
  -- for one long thread; only threads with a usage-limit failure qualify.
  AND t.thread_id IN (
    SELECT failure.thread_id FROM orchestration_v2_projection_turn_items failure
    -- Spelled as in 099_BackgroundRecoveryIndexes so the partial index serves it.
    WHERE failure.type = 'error' AND failure.status = 'failed'
      AND CASE WHEN json_valid(failure.payload_json) THEN
        json_extract(failure.payload_json, '$.failure.class') = 'usage_limit'
        ELSE 0 END
  )
  AND t.archived_at IS NULL
  -- A workflow step holds and resumes its own agent; it must not resume outside the run.
  AND json_extract(t.payload_json, '$.workflowRun') IS NULL
  AND json_extract(t.payload_json, '$.settledOverride') IS NOT 'settled'
  AND json_valid(item.payload_json)
  AND json_extract(item.payload_json, '$.failure.class') = 'usage_limit'
  AND json_extract(item.payload_json, '$.failure.resetAt') IS NOT NULL
  AND julianday(json_extract(item.payload_json, '$.failure.resetAt')) > julianday(COALESCE(r.completed_at, json_extract(t.payload_json, '$.updatedAt')))
  AND (
    (
      json_extract(t.payload_json, '$.limitRecovery.runId') IS r.run_id
      AND json_extract(t.payload_json, '$.limitRecovery.resetAt') IS json_extract(item.payload_json, '$.failure.resetAt')
      AND json_extract(t.payload_json, '$.limitRecovery.autoResume') = 1
      AND julianday(json_extract(item.payload_json, '$.failure.resetAt')) <= julianday(:now)
      AND (
        json_extract(t.payload_json, '$.snoozedUntil') IS NULL
        OR julianday(json_extract(t.payload_json, '$.snoozedUntil')) <= julianday(:now)
      )
    )
    OR (
      (
        json_extract(t.payload_json, '$.limitRecovery.runId') IS NOT r.run_id
        OR json_extract(t.payload_json, '$.limitRecovery.resetAt') IS NOT json_extract(item.payload_json, '$.failure.resetAt')
      )
      AND (
        :autoResume
        OR (:snooze AND julianday(json_extract(item.payload_json, '$.failure.resetAt')) > julianday(:now))
      )
      -- A subagent of a settled, archived or deleted parent is abandoned work.
      AND NOT EXISTS (
        SELECT 1 FROM orchestration_v2_projection_threads parent
        WHERE json_extract(t.payload_json, '$.lineage.relationshipToParent') = 'subagent'
          AND parent.thread_id = json_extract(t.payload_json, '$.lineage.parentThreadId')
          AND (
            json_extract(parent.payload_json, '$.settledOverride') = 'settled'
            OR json_extract(parent.payload_json, '$.archivedAt') IS NOT NULL
            OR parent.deleted_at IS NOT NULL
          )
      )
    )
  )
  AND NOT EXISTS (
    SELECT 1 FROM orchestration_v2_projection_runtime_requests request
    WHERE request.thread_id = t.thread_id AND request.status = 'pending'
  )
ORDER BY t.thread_id"#;

const WAKE_AT: &str = r#"
SELECT
  MIN(CASE WHEN julianday(reset_at) > julianday(:now)
    THEN (julianday(reset_at) - 2440587.5) * 86400000 END) AS reset_ms,
  MIN(CASE WHEN julianday(snoozed_until) > julianday(:now)
    THEN (julianday(snoozed_until) - 2440587.5) * 86400000 END) AS snooze_ms
FROM (
  SELECT json_extract(payload_json, '$.limitRecovery.resetAt') AS reset_at,
    json_extract(payload_json, '$.snoozedUntil') AS snoozed_until
  FROM orchestration_v2_projection_threads
  WHERE deleted_at IS NULL
    AND json_extract(payload_json, '$.limitRecovery.autoResume') = 1
)"#;

struct CandidateRow {
    payload_json: String,
    run_id: String,
    completed_at: Option<String>,
    failure_payload_json: String,
    last_error: Option<String>,
}

fn candidate(row: CandidateRow) -> Result<Option<Value>, ProjectionStoreSetupError> {
    let thread = decode_thread(row.payload_json)?;
    let item = match decode_turn_item_payload(&readable(row.failure_payload_json)) {
        TurnItemPayload::Item(item) | TurnItemPayload::ByValue(item) => item,
        TurnItemPayload::Rejected | TurnItemPayload::Deferred => return Err(rejected()),
    };
    let failure = match &item["failure"] {
        Value::Null => None,
        failure => Some(decode_failure(failure).ok_or_else(rejected)?),
    };
    let summary = thread_error_summary(failure.as_ref(), row.last_error.as_deref());
    if summary.last_error_class.as_deref() != Some("usage_limit") {
        return Ok(None);
    }
    Ok(Some(json!({
        "id": thread["id"],
        "status": "failed",
        "lastErrorClass": summary.last_error_class,
        "usageLimitResetAt": summary.usage_limit_reset_at,
        "latestRunId": row.run_id,
        "latestRunCompletedAt": encoded_time(row.completed_at)?,
        "updatedAt": thread["updatedAt"],
        "archivedAt": thread["archivedAt"],
        "settledOverride": thread["settledOverride"],
        "pendingRuntimeRequest": null,
        "limitRecovery": thread["limitRecovery"],
        "snoozedUntil": thread["snoozedUntil"],
    })))
}

/// `getLimitRecoveryCandidates`: `ProjectionLimitRecoveryCandidate`s.
pub fn get_limit_recovery_candidates(
    connection: &Connection,
    now_ms: i64,
    auto_resume: bool,
    snooze: bool,
) -> Result<Vec<Value>, ProjectionStoreSetupError> {
    let mut statement = connection.prepare(CANDIDATES).map_err(setup)?;
    let params = named_params! {
        ":now": format_iso_millis(now_ms),
        ":autoResume": auto_resume,
        ":snooze": snooze,
    };
    let rows = statement
        .query_map(params, |row| {
            Ok(CandidateRow {
                payload_json: row.get("payload_json")?,
                run_id: row.get("run_id")?,
                completed_at: row.get("completed_at")?,
                failure_payload_json: row.get("failure_payload_json")?,
                last_error: row.get("last_error")?,
            })
        })
        .and_then(Iterator::collect::<rusqlite::Result<Vec<_>>>)
        .map_err(setup)?;
    rows.into_iter()
        .filter_map(|row| candidate(row).transpose())
        .collect()
}

/// `getLimitRecoveryWakeAt`, in epoch milliseconds.
pub fn get_limit_recovery_wake_at(
    connection: &Connection,
    now_ms: i64,
) -> Result<Option<i64>, ProjectionStoreSetupError> {
    let params = named_params! { ":now": format_iso_millis(now_ms) };
    let (reset_ms, snooze_ms) = connection
        .query_row(WAKE_AT, params, |row| {
            Ok((
                row.get::<_, Option<f64>>("reset_ms")?,
                row.get::<_, Option<f64>>("snooze_ms")?,
            ))
        })
        .map_err(setup)?;
    #[allow(clippy::cast_possible_truncation)]
    let rounded = |millis: f64| (millis + 0.5).floor() as i64;
    let wakes = [reset_ms, snooze_ms].into_iter().flatten();
    Ok(wakes.reduce(f64::min).map(rounded))
}

#[cfg(test)]
#[path = "limit_recovery_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
