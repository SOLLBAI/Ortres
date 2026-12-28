#![allow(dead_code)]

//! `getSettlementCandidates` and `getThreadsWithPullRequests`, ported from
//! `apps/server/src/orchestration-v2/ProjectionStore.ts`. Rows are answered encoded.

use std::collections::HashMap;

use ortres_shared::js_json;
use rusqlite::types::Value as Column;
use rusqlite::{Connection, params_from_iter};
use serde_json::{Map, Value, json};

use crate::control_reads::ProjectionStoreSetupError;
use crate::payload_scalars::iso_time;
use crate::pending_background_work::{
    PendingTurnItem, PendingWorkInput, derive_pending_background_work,
};
use crate::provider_thread_payload::{ShellProviderThread, decode_shell_provider_thread};
use crate::shell_latest_run::shell_status_from_stored_run_status;
use crate::shell_turn_item::decode_shell_turn_item;
use crate::shell_work_rows::{
    select_shell_pending_turn_item_rows, select_shell_provider_thread_rows,
};
use crate::thread_issues_guest_share::pending_guest_message_count;
use crate::thread_payload::decode_thread_payload;

const IDLE_COMPACTION_TEXT: &str = "/compact";

const SETTLEMENT_ROWS: &str = r#"
            SELECT t.thread_id, t.payload_json,
              r.run_id AS latest_run_id,
              r.status AS latest_run_status,
              r.requested_at AS latest_run_requested_at,
              json_extract(r.payload_json, '$.startedAt') AS latest_run_started_at,
              r.completed_at AS latest_run_completed_at,
              (
                SELECT message.updated_at
                FROM orchestration_v2_projection_messages message
                WHERE message.thread_id = t.thread_id AND message.role = 'user'
                  AND NOT (
        message.role = 'user'
        AND lower(trim(json_extract(message.payload_json, '$.text'),
          char(9, 10, 11, 12, 13, 32, 160, 5760, 8192, 8193, 8194, 8195,
            8196, 8197, 8198, 8199, 8200, 8201, 8202, 8232, 8233, 8239, 8287, 12288, 65279)
        )) = ?
        AND coalesce(json_array_length(message.payload_json, '$.attachments'), 0) = 0
        AND (
          json_extract(message.payload_json, '$.idleCompaction') IS NOT NULL
          OR (
            json_extract(message.payload_json, '$.createdBy') = 'agent'
            AND json_extract(message.payload_json, '$.creationSource') = 'server'
          )
        )
      )
                ORDER BY message.updated_at DESC, message.message_id DESC
                LIMIT 1
              ) AS latest_user_message_at,
              (
                SELECT message.updated_at
                FROM orchestration_v2_projection_messages message
                WHERE message.thread_id = t.thread_id AND message.role = 'user'
                  AND NOT (
        message.role = 'user'
        AND lower(trim(json_extract(message.payload_json, '$.text'),
          char(9, 10, 11, 12, 13, 32, 160, 5760, 8192, 8193, 8194, 8195,
            8196, 8197, 8198, 8199, 8200, 8201, 8202, 8232, 8233, 8239, 8287, 12288, 65279)
        )) = ?
        AND coalesce(json_array_length(message.payload_json, '$.attachments'), 0) = 0
        AND (
          json_extract(message.payload_json, '$.idleCompaction') IS NOT NULL
          OR (
            json_extract(message.payload_json, '$.createdBy') = 'agent'
            AND json_extract(message.payload_json, '$.creationSource') = 'server'
          )
        )
      )
                  AND (
                    json_extract(message.payload_json, '$.createdBy') = 'user'
                    OR (
                      json_extract(message.payload_json, '$.createdBy') = 'agent'
                      AND json_extract(message.payload_json, '$.creationSource') = 'mcp'
                    )
                  )
                ORDER BY message.updated_at DESC, message.message_id DESC
                LIMIT 1
              ) AS latest_resuming_message_at
            FROM orchestration_v2_projection_threads t
            LEFT JOIN orchestration_v2_projection_runs r ON r.run_id = (
              SELECT latest.run_id FROM orchestration_v2_projection_runs latest
              WHERE latest.thread_id = t.thread_id
                AND NOT (
        latest.status <> 'failed'
        AND EXISTS (
          SELECT 1 FROM orchestration_v2_projection_messages prompt
          WHERE prompt.message_id = json_extract(latest.payload_json, '$.userMessageId')
            AND (
        prompt.role = 'user'
        AND lower(trim(json_extract(prompt.payload_json, '$.text'),
          char(9, 10, 11, 12, 13, 32, 160, 5760, 8192, 8193, 8194, 8195,
            8196, 8197, 8198, 8199, 8200, 8201, 8202, 8232, 8233, 8239, 8287, 12288, 65279)
        )) = ?
        AND coalesce(json_array_length(prompt.payload_json, '$.attachments'), 0) = 0
        AND (
          json_extract(prompt.payload_json, '$.idleCompaction') IS NOT NULL
          OR (
            json_extract(prompt.payload_json, '$.createdBy') = 'agent'
            AND json_extract(prompt.payload_json, '$.creationSource') = 'server'
          )
        )
      )
        ) AND NOT EXISTS (
          SELECT 1 FROM orchestration_v2_projection_turn_items compaction
          WHERE compaction.thread_id = latest.thread_id AND compaction.run_id = latest.run_id
            AND compaction.type = 'compaction'
            AND compaction.status = 'failed'
        )
      )
              ORDER BY latest.ordinal DESC, latest.run_id DESC
              LIMIT 1
            )
            WHERE t.deleted_at IS NULL"#;

const SETTLEMENT_ROWS_TAIL: &str = r#"
              AND json_extract(t.payload_json, '$.archivedAt') IS NULL
              AND json_extract(t.payload_json, '$.settledOverride') IS NULL
              AND json_extract(t.payload_json, '$.pinnedAt') IS NULL
              AND json_extract(t.payload_json, '$.autoSettleDisabledAt') IS NULL
              AND (
                json_extract(t.payload_json, '$.lineage.relationshipToParent') IS NOT 'subagent'
                OR NOT EXISTS (
                  SELECT 1 FROM orchestration_v2_projection_threads parent
                  WHERE parent.thread_id = json_extract(t.payload_json, '$.lineage.parentThreadId')
                    AND parent.deleted_at IS NULL
                    AND json_extract(parent.payload_json, '$.archivedAt') IS NULL
                    AND json_extract(parent.payload_json, '$.settledOverride') IS NOT 'settled'
                )
              )
              AND NOT EXISTS (
                SELECT 1 FROM orchestration_v2_projection_runs active
                WHERE active.thread_id = t.thread_id
                  AND active.status IN ('preparing', 'starting', 'running', 'waiting')
              )
              AND NOT EXISTS (
                SELECT 1 FROM orchestration_v2_projection_runtime_requests request
                WHERE request.thread_id = t.thread_id AND request.status = 'pending'
              )
              AND NOT EXISTS (
                SELECT 1 FROM orchestration_v2_projection_turn_items link
                  INDEXED BY orchestration_v2_projection_turn_items_waiting_link_idx
                WHERE link.thread_id = t.thread_id
                  AND link.type = 'link_request' AND link.status = 'waiting'
                  -- linkCardStillAsks: once the user writes after the card, it stops asking.
                  AND NOT EXISTS (
                    SELECT 1 FROM orchestration_v2_projection_messages message
                    WHERE message.thread_id = t.thread_id AND message.role = 'user'
                      AND json_extract(message.payload_json, '$.createdBy') = 'user'
                      AND NOT (
        message.role = 'user'
        AND lower(trim(json_extract(message.payload_json, '$.text'),
          char(9, 10, 11, 12, 13, 32, 160, 5760, 8192, 8193, 8194, 8195,
            8196, 8197, 8198, 8199, 8200, 8201, 8202, 8232, 8233, 8239, 8287, 12288, 65279)
        )) = ?
        AND coalesce(json_array_length(message.payload_json, '$.attachments'), 0) = 0
        AND (
          json_extract(message.payload_json, '$.idleCompaction') IS NOT NULL
          OR (
            json_extract(message.payload_json, '$.createdBy') = 'agent'
            AND json_extract(message.payload_json, '$.creationSource') = 'server'
          )
        )
      )
                      AND message.updated_at > COALESCE(
                        json_extract(link.payload_json, '$.startedAt'), link.updated_at
                      )
                  )
              )
            ORDER BY t.updated_at ASC, t.thread_id ASC
          "#;

const PULL_REQUEST_ROWS: &str = r#"
          SELECT payload_json
          FROM orchestration_v2_projection_threads
          WHERE deleted_at IS NULL"#;

const PULL_REQUEST_ROWS_MIDDLE: &str = r#"
            "#;

const PULL_REQUEST_ROWS_TAIL: &str = r#"
            AND json_array_length(payload_json, '$.pullRequests') > 0
          ORDER BY updated_at ASC, thread_id ASC
        "#;

struct SettlementThreadRow {
    thread_id: String,
    payload_json: String,
    latest_run_id: Option<String>,
    latest_run_status: Option<String>,
    latest_run_requested_at: Option<String>,
    latest_run_started_at: Option<String>,
    latest_run_completed_at: Option<String>,
    latest_user_message_at: Option<String>,
    latest_resuming_message_at: Option<String>,
}

type PendingData = (
    HashMap<String, Vec<ShellProviderThread>>,
    HashMap<String, Vec<PendingTurnItem>>,
);

pub(crate) fn setup(cause: rusqlite::Error) -> ProjectionStoreSetupError {
    ProjectionStoreSetupError { cause: Some(cause) }
}

/// A stored row that does not decode, or a read that has already lost its SQLite error.
pub(crate) fn rejected() -> ProjectionStoreSetupError {
    ProjectionStoreSetupError { cause: None }
}

/// Half an emoji, which serde_json cannot read and Node can, becomes U+FFFD.
pub(crate) fn readable(payload: String) -> String {
    if (payload.contains(r"\ud") || payload.contains(r"\uD"))
        && let Some(value) = js_json::parse(&payload)
    {
        return value.to_string();
    }
    payload
}

pub(crate) fn decode_thread(payload: String) -> Result<Value, ProjectionStoreSetupError> {
    decode_thread_payload(&readable(payload)).ok_or_else(rejected)
}

pub(crate) fn encoded_time(stored: Option<String>) -> Result<Value, ProjectionStoreSetupError> {
    match stored {
        None => Ok(Value::Null),
        Some(text) => iso_time(&Value::String(text))
            .map(Value::String)
            .ok_or_else(rejected),
    }
}

fn select_settlement_rows(
    connection: &Connection,
    thread_id: Option<&str>,
) -> rusqlite::Result<Vec<SettlementThreadRow>> {
    let idle = || Column::Text(IDLE_COMPACTION_TEXT.to_owned());
    let mut query = SETTLEMENT_ROWS.to_owned();
    let mut params = vec![idle(), idle(), idle()];
    if let Some(thread_id) = thread_id {
        query.push_str(" AND t.thread_id = ?");
        params.push(Column::Text(thread_id.to_owned()));
    }
    query.push_str(SETTLEMENT_ROWS_TAIL);
    params.push(idle());
    let mut statement = connection.prepare(&query)?;
    let rows = statement.query_map(params_from_iter(params), |row| {
        Ok(SettlementThreadRow {
            thread_id: row.get("thread_id")?,
            payload_json: row.get("payload_json")?,
            latest_run_id: row.get("latest_run_id")?,
            latest_run_status: row.get("latest_run_status")?,
            latest_run_requested_at: row.get("latest_run_requested_at")?,
            latest_run_started_at: row.get("latest_run_started_at")?,
            latest_run_completed_at: row.get("latest_run_completed_at")?,
            latest_user_message_at: row.get("latest_user_message_at")?,
            latest_resuming_message_at: row.get("latest_resuming_message_at")?,
        })
    })?;
    rows.collect()
}

/// `pendingBackgroundDataByThreadId` of the rows `selectShellProviderThreadRows` and
/// `selectShellPendingTurnItemRows` answer for `thread_ids`.
fn pending_background_data(
    connection: &Connection,
    thread_ids: &[String],
) -> Result<PendingData, ProjectionStoreSetupError> {
    let mut provider_threads: HashMap<String, Vec<ShellProviderThread>> = HashMap::new();
    for row in select_shell_provider_thread_rows(connection, thread_ids).ok_or_else(rejected)? {
        let provider_thread =
            decode_shell_provider_thread(&readable(row.payload_json)).ok_or_else(rejected)?;
        let thread_id = if row.thread_id.is_empty() {
            match &provider_thread.app_thread_id {
                Some(id) => id.clone(),
                None => continue,
            }
        } else {
            row.thread_id
        };
        provider_threads
            .entry(thread_id)
            .or_default()
            .push(provider_thread);
    }
    let mut turn_items: HashMap<String, Vec<PendingTurnItem>> = HashMap::new();
    for row in
        select_shell_pending_turn_item_rows(connection, thread_ids, &[]).ok_or_else(rejected)?
    {
        let item = decode_shell_turn_item(&readable(row.payload_json)).ok_or_else(rejected)?;
        turn_items
            .entry(row.thread_id)
            .or_default()
            .push(PendingTurnItem {
                item,
                owning_provider_instance_id: row.owning_provider_instance_id,
            });
    }
    Ok((provider_threads, turn_items))
}

fn settlement_candidate(
    row: SettlementThreadRow,
    (provider_threads, turn_items): &PendingData,
) -> Result<Value, ProjectionStoreSetupError> {
    let mut thread = decode_thread(row.payload_json)?;
    let status = shell_status_from_stored_run_status(row.latest_run_status.as_deref());
    let id = thread["id"].as_str().ok_or_else(rejected)?;
    let pending_background_tasks = derive_pending_background_work(&PendingWorkInput {
        latest_run_status: row
            .latest_run_id
            .as_ref()
            .filter(|_| status != "idle")
            .map(|_| status.as_str()),
        has_active_run: false,
        active_provider_thread_id: thread["activeProviderThreadId"].as_str(),
        provider_threads: provider_threads.get(id).map_or(&[], Vec::as_slice),
        turn_items: turn_items.get(id).map_or(&[], Vec::as_slice),
        pull_requests: thread["pullRequests"].as_array().map_or(&[], Vec::as_slice),
    });
    let guest_messages = pending_guest_message_count(thread.get("guestShare"));
    let fields: &mut Map<String, Value> = thread.as_object_mut().ok_or_else(rejected)?;
    for key in [
        "pinnedAt",
        "autoSettleDisabledAt",
        "snoozedUntil",
        "snoozedAt",
    ] {
        fields.entry(key).or_insert(Value::Null);
    }
    let mut put = |key: &str, value: Value| {
        fields.insert(key.to_owned(), value);
    };
    put("status", Value::String(status));
    put("latestRunId", json!(row.latest_run_id));
    put(
        "latestRunRequestedAt",
        encoded_time(row.latest_run_requested_at)?,
    );
    put(
        "latestRunStartedAt",
        encoded_time(row.latest_run_started_at)?,
    );
    put(
        "latestRunCompletedAt",
        encoded_time(row.latest_run_completed_at)?,
    );
    put(
        "latestUserMessageAt",
        encoded_time(row.latest_user_message_at)?,
    );
    put(
        "latestResumingMessageAt",
        encoded_time(row.latest_resuming_message_at)?,
    );
    put("activityRunStatus", Value::Null);
    put("activityRunStartedAt", Value::Null);
    put("pendingRuntimeRequest", Value::Null);
    put("pendingGuestMessageCount", Value::from(guest_messages));
    put(
        "pendingBackgroundTasks",
        Value::Array(pending_background_tasks),
    );
    Ok(thread)
}

/// `getSettlementCandidates`, in one transaction.
pub fn get_settlement_candidates(
    connection: &mut Connection,
    thread_id: Option<&str>,
) -> Result<Vec<Value>, ProjectionStoreSetupError> {
    let transaction = connection.savepoint().map_err(setup)?;
    let rows = select_settlement_rows(&transaction, thread_id).map_err(setup)?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let thread_ids: Vec<String> = rows.iter().map(|row| row.thread_id.clone()).collect();
    let pending = pending_background_data(&transaction, &thread_ids)?;
    let candidates = rows
        .into_iter()
        .map(|row| settlement_candidate(row, &pending))
        .collect::<Result<Vec<_>, _>>()?;
    transaction.commit().map_err(setup)?;
    Ok(candidates)
}

/// `getThreadsWithPullRequests`: `ProjectionThreadPullRequests` rows.
pub fn get_threads_with_pull_requests(
    connection: &Connection,
    thread_id: Option<&str>,
    include_archived: bool,
) -> Result<Vec<Value>, ProjectionStoreSetupError> {
    let mut query = PULL_REQUEST_ROWS.to_owned();
    if thread_id.is_some() {
        query.push_str(" AND thread_id = ?");
    }
    query.push_str(PULL_REQUEST_ROWS_MIDDLE);
    if !include_archived {
        query.push_str("AND json_extract(payload_json, '$.archivedAt') IS NULL");
    }
    query.push_str(PULL_REQUEST_ROWS_TAIL);
    let mut statement = connection.prepare(&query).map_err(setup)?;
    let payloads = statement
        .query_map(params_from_iter(thread_id), |row| {
            row.get::<_, String>("payload_json")
        })
        .and_then(Iterator::collect::<rusqlite::Result<Vec<_>>>)
        .map_err(setup)?;
    payloads
        .into_iter()
        .map(|payload| {
            let thread = decode_thread(payload)?;
            let mut row = Map::new();
            for key in ["id", "projectId", "lineage", "settledOverride", "settledAt"] {
                if let Some(value) = thread.get(key) {
                    row.insert(key.to_owned(), value.clone());
                }
            }
            row.insert(
                "pullRequests".to_owned(),
                thread
                    .get("pullRequests")
                    .cloned()
                    .unwrap_or_else(|| Value::Array(Vec::new())),
            );
            Ok(Value::Object(row))
        })
        .collect()
}
