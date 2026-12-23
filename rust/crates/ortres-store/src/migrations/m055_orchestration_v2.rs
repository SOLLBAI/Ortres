use ortres_shared::js_json::{hide, stringify};
use rusqlite::{Connection, params};
use serde_json::{Map, Value, json};

use super::sql_steps::{execute, text};
use crate::turn_item_payload::{D, record};

struct LegacyV2EventRow {
    event_id: String,
    command_id: Option<String>,
    thread_id: String,
    run_id: Option<String>,
    node_id: Option<String>,
    driver: Option<String>,
    provider_instance_id: Option<String>,
    raw_event_id: Option<String>,
    event_type: String,
    occurred_at: String,
    payload_json: String,
}

struct ProjectProjectionRow {
    project_id: String,
    title: String,
    workspace_root: String,
    default_model_selection_json: Option<String>,
    scripts_json: String,
    created_at: String,
    updated_at: String,
    deleted_at: Option<String>,
}

fn orchestration_v2_base(conn: &Connection) -> Result<(), String> {
    execute(
        conn,
        r"
    CREATE TABLE orchestration_v2_events (
      sequence INTEGER PRIMARY KEY AUTOINCREMENT,
      event_id TEXT NOT NULL UNIQUE,
      command_id TEXT,
      thread_id TEXT NOT NULL,
      run_id TEXT,
      node_id TEXT,
      provider TEXT,
      raw_event_id TEXT,
      event_type TEXT NOT NULL,
      occurred_at TEXT NOT NULL,
      payload_json TEXT NOT NULL
    )
  ",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_events_command_idx ON orchestration_v2_events(command_id, sequence)",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_events_thread_sequence_idx ON orchestration_v2_events(thread_id, sequence)",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_events_thread_type_sequence_idx ON orchestration_v2_events(thread_id, event_type, sequence)",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_events_run_sequence_idx ON orchestration_v2_events(run_id, sequence)",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_events_node_sequence_idx ON orchestration_v2_events(node_id, sequence)",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_events_raw_event_idx ON orchestration_v2_events(raw_event_id)",
    )?;

    execute(
        conn,
        r"
    CREATE TABLE orchestration_v2_command_receipts (
      command_id TEXT PRIMARY KEY,
      thread_id TEXT NOT NULL,
      command_type TEXT NOT NULL,
      accepted_at TEXT NOT NULL,
      result_sequence INTEGER NOT NULL,
      status TEXT NOT NULL,
      error TEXT
    )
  ",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_command_receipts_thread_sequence_idx ON orchestration_v2_command_receipts(thread_id, result_sequence)",
    )?;

    execute(
        conn,
        r"
    CREATE TABLE orchestration_v2_projection_threads (
      thread_id TEXT PRIMARY KEY,
      project_id TEXT NOT NULL,
      title TEXT NOT NULL,
      default_provider TEXT NOT NULL,
      runtime_mode TEXT NOT NULL,
      interaction_mode TEXT NOT NULL,
      active_provider_thread_id TEXT,
      created_at TEXT NOT NULL,
      updated_at TEXT NOT NULL,
      archived_at TEXT,
      deleted_at TEXT,
      payload_json TEXT NOT NULL
    )
  ",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_projection_threads_project_updated_idx ON orchestration_v2_projection_threads(project_id, updated_at)",
    )?;

    execute(
        conn,
        r"
    CREATE TABLE orchestration_v2_projection_runs (
      run_id TEXT PRIMARY KEY,
      thread_id TEXT NOT NULL,
      ordinal INTEGER NOT NULL,
      provider TEXT NOT NULL,
      provider_thread_id TEXT,
      status TEXT NOT NULL,
      requested_at TEXT NOT NULL,
      completed_at TEXT,
      payload_json TEXT NOT NULL
    )
  ",
    )?;
    execute(
        conn,
        "CREATE UNIQUE INDEX orchestration_v2_projection_runs_thread_ordinal_idx ON orchestration_v2_projection_runs(thread_id, ordinal)",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_projection_runs_provider_thread_idx ON orchestration_v2_projection_runs(provider_thread_id)",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_projection_runs_thread_status_idx ON orchestration_v2_projection_runs(thread_id, status)",
    )?;

    execute(
        conn,
        r"
    CREATE TABLE orchestration_v2_projection_run_attempts (
      attempt_id TEXT PRIMARY KEY,
      thread_id TEXT NOT NULL,
      run_id TEXT NOT NULL,
      attempt_ordinal INTEGER NOT NULL,
      root_node_id TEXT NOT NULL,
      provider TEXT NOT NULL,
      provider_thread_id TEXT NOT NULL,
      provider_turn_id TEXT,
      status TEXT NOT NULL,
      payload_json TEXT NOT NULL
    )
  ",
    )?;
    execute(
        conn,
        "CREATE UNIQUE INDEX orchestration_v2_projection_run_attempts_run_ordinal_idx ON orchestration_v2_projection_run_attempts(run_id, attempt_ordinal)",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_projection_run_attempts_thread_idx ON orchestration_v2_projection_run_attempts(thread_id, run_id)",
    )?;

    execute(
        conn,
        r"
    CREATE TABLE orchestration_v2_projection_nodes (
      node_id TEXT PRIMARY KEY,
      thread_id TEXT NOT NULL,
      run_id TEXT,
      parent_node_id TEXT,
      root_node_id TEXT NOT NULL,
      kind TEXT NOT NULL,
      status TEXT NOT NULL,
      provider_thread_id TEXT,
      provider_turn_id TEXT,
      runtime_request_id TEXT,
      checkpoint_scope_id TEXT,
      started_at TEXT,
      completed_at TEXT,
      payload_json TEXT NOT NULL
    )
  ",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_projection_nodes_thread_run_idx ON orchestration_v2_projection_nodes(thread_id, run_id)",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_projection_nodes_parent_idx ON orchestration_v2_projection_nodes(parent_node_id)",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_projection_nodes_provider_turn_idx ON orchestration_v2_projection_nodes(provider_turn_id)",
    )?;

    execute(
        conn,
        r"
    CREATE TABLE orchestration_v2_projection_provider_sessions (
      provider_session_id TEXT PRIMARY KEY,
      thread_id TEXT,
      provider TEXT NOT NULL,
      status TEXT NOT NULL,
      model TEXT,
      updated_at TEXT NOT NULL,
      payload_json TEXT NOT NULL
    )
  ",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_projection_provider_sessions_thread_idx ON orchestration_v2_projection_provider_sessions(thread_id)",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_projection_provider_sessions_provider_status_idx ON orchestration_v2_projection_provider_sessions(provider, status)",
    )?;

    execute(
        conn,
        r"
    CREATE TABLE orchestration_v2_projection_provider_threads (
      provider_thread_id TEXT PRIMARY KEY,
      thread_id TEXT,
      owner_node_id TEXT,
      provider TEXT NOT NULL,
      provider_session_id TEXT,
      status TEXT NOT NULL,
      first_run_ordinal INTEGER,
      last_run_ordinal INTEGER,
      updated_at TEXT NOT NULL,
      payload_json TEXT NOT NULL
    )
  ",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_projection_provider_threads_thread_idx ON orchestration_v2_projection_provider_threads(thread_id)",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_projection_provider_threads_session_idx ON orchestration_v2_projection_provider_threads(provider_session_id)",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_projection_provider_threads_owner_idx ON orchestration_v2_projection_provider_threads(owner_node_id)",
    )?;

    execute(
        conn,
        r"
    CREATE TABLE orchestration_v2_projection_provider_turns (
      provider_turn_id TEXT PRIMARY KEY,
      thread_id TEXT NOT NULL,
      provider_thread_id TEXT NOT NULL,
      node_id TEXT NOT NULL,
      run_attempt_id TEXT,
      ordinal INTEGER NOT NULL,
      status TEXT NOT NULL,
      started_at TEXT,
      completed_at TEXT,
      payload_json TEXT NOT NULL
    )
  ",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_projection_provider_turns_thread_idx ON orchestration_v2_projection_provider_turns(thread_id)",
    )?;
    execute(
        conn,
        "CREATE UNIQUE INDEX orchestration_v2_projection_provider_turns_thread_ordinal_idx ON orchestration_v2_projection_provider_turns(provider_thread_id, ordinal)",
    )?;

    execute(
        conn,
        r"
    CREATE TABLE orchestration_v2_projection_runtime_requests (
      runtime_request_id TEXT PRIMARY KEY,
      thread_id TEXT NOT NULL,
      node_id TEXT NOT NULL,
      provider_turn_id TEXT,
      kind TEXT NOT NULL,
      status TEXT NOT NULL,
      created_at TEXT NOT NULL,
      resolved_at TEXT,
      payload_json TEXT NOT NULL
    )
  ",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_projection_runtime_requests_thread_status_idx ON orchestration_v2_projection_runtime_requests(thread_id, status)",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_projection_runtime_requests_provider_turn_idx ON orchestration_v2_projection_runtime_requests(provider_turn_id)",
    )?;

    execute(
        conn,
        r"
    CREATE TABLE orchestration_v2_projection_messages (
      message_id TEXT PRIMARY KEY,
      thread_id TEXT NOT NULL,
      run_id TEXT,
      node_id TEXT,
      role TEXT NOT NULL,
      streaming INTEGER NOT NULL,
      created_at TEXT NOT NULL,
      updated_at TEXT NOT NULL,
      payload_json TEXT NOT NULL
    )
  ",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_projection_messages_thread_created_idx ON orchestration_v2_projection_messages(thread_id, created_at, message_id)",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_projection_messages_run_idx ON orchestration_v2_projection_messages(run_id)",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_projection_messages_node_idx ON orchestration_v2_projection_messages(node_id)",
    )?;

    execute(
        conn,
        r"
    CREATE TABLE orchestration_v2_projection_plans (
      plan_id TEXT PRIMARY KEY,
      thread_id TEXT NOT NULL,
      run_id TEXT,
      node_id TEXT NOT NULL,
      kind TEXT NOT NULL,
      status TEXT NOT NULL,
      payload_json TEXT NOT NULL
    )
  ",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_projection_plans_thread_idx ON orchestration_v2_projection_plans(thread_id)",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_projection_plans_run_idx ON orchestration_v2_projection_plans(run_id)",
    )?;

    execute(
        conn,
        r"
    CREATE TABLE orchestration_v2_projection_turn_items (
      turn_item_id TEXT PRIMARY KEY,
      thread_id TEXT NOT NULL,
      run_id TEXT,
      node_id TEXT,
      provider_thread_id TEXT,
      provider_turn_id TEXT,
      parent_item_id TEXT,
      ordinal INTEGER NOT NULL,
      type TEXT NOT NULL,
      status TEXT NOT NULL,
      updated_at TEXT NOT NULL,
      payload_json TEXT NOT NULL
    )
  ",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_projection_turn_items_thread_ordinal_idx ON orchestration_v2_projection_turn_items(thread_id, ordinal, turn_item_id)",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_projection_turn_items_run_ordinal_idx ON orchestration_v2_projection_turn_items(run_id, ordinal)",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_projection_turn_items_node_ordinal_idx ON orchestration_v2_projection_turn_items(node_id, ordinal)",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_projection_turn_items_provider_turn_idx ON orchestration_v2_projection_turn_items(provider_turn_id)",
    )?;

    execute(
        conn,
        r"
    CREATE TABLE orchestration_v2_projection_checkpoint_scopes (
      scope_id TEXT PRIMARY KEY,
      thread_id TEXT NOT NULL,
      run_id TEXT,
      node_id TEXT NOT NULL,
      parent_scope_id TEXT,
      provider_thread_id TEXT,
      kind TEXT NOT NULL,
      ordinal_within_parent INTEGER NOT NULL,
      advances_app_run_count INTEGER NOT NULL,
      created_at TEXT NOT NULL,
      payload_json TEXT NOT NULL
    )
  ",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_projection_checkpoint_scopes_thread_idx ON orchestration_v2_projection_checkpoint_scopes(thread_id)",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_projection_checkpoint_scopes_parent_idx ON orchestration_v2_projection_checkpoint_scopes(parent_scope_id)",
    )?;

    execute(
        conn,
        r"
    CREATE TABLE orchestration_v2_projection_checkpoints (
      checkpoint_id TEXT PRIMARY KEY,
      thread_id TEXT NOT NULL,
      scope_id TEXT NOT NULL,
      run_id TEXT,
      node_id TEXT NOT NULL,
      parent_checkpoint_id TEXT,
      ordinal_within_scope INTEGER NOT NULL,
      app_run_ordinal INTEGER,
      status TEXT NOT NULL,
      captured_at TEXT NOT NULL,
      payload_json TEXT NOT NULL
    )
  ",
    )?;
    execute(
        conn,
        "CREATE UNIQUE INDEX orchestration_v2_projection_checkpoints_scope_ordinal_idx ON orchestration_v2_projection_checkpoints(scope_id, ordinal_within_scope)",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_projection_checkpoints_thread_idx ON orchestration_v2_projection_checkpoints(thread_id)",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_projection_checkpoints_parent_idx ON orchestration_v2_projection_checkpoints(parent_checkpoint_id)",
    )?;

    execute(
        conn,
        r"
    CREATE TABLE orchestration_v2_projection_context_handoffs (
      context_handoff_id TEXT PRIMARY KEY,
      thread_id TEXT NOT NULL,
      target_run_id TEXT NOT NULL,
      to_provider_thread_id TEXT NOT NULL,
      strategy TEXT NOT NULL,
      status TEXT NOT NULL,
      updated_at TEXT NOT NULL,
      payload_json TEXT NOT NULL
    )
  ",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_projection_context_handoffs_thread_idx ON orchestration_v2_projection_context_handoffs(thread_id)",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_projection_context_handoffs_target_run_idx ON orchestration_v2_projection_context_handoffs(target_run_id)",
    )?;

    execute(
        conn,
        r"
    CREATE TABLE orchestration_v2_projection_context_transfers (
      context_transfer_id TEXT PRIMARY KEY,
      source_thread_id TEXT NOT NULL,
      target_thread_id TEXT NOT NULL,
      target_run_id TEXT,
      type TEXT NOT NULL,
      status TEXT NOT NULL,
      source_provider TEXT,
      target_provider TEXT,
      updated_at TEXT NOT NULL,
      payload_json TEXT NOT NULL
    )
  ",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_projection_context_transfers_source_thread_idx ON orchestration_v2_projection_context_transfers(source_thread_id)",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_projection_context_transfers_target_thread_idx ON orchestration_v2_projection_context_transfers(target_thread_id, status)",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_projection_context_transfers_target_run_idx ON orchestration_v2_projection_context_transfers(target_run_id)",
    )?;
    Ok(())
}

fn subagents(conn: &Connection) -> Result<(), String> {
    execute(
        conn,
        r"
    CREATE TABLE orchestration_v2_projection_subagents (
      subagent_id TEXT PRIMARY KEY,
      thread_id TEXT NOT NULL,
      run_id TEXT,
      parent_node_id TEXT NOT NULL,
      provider TEXT NOT NULL,
      provider_thread_id TEXT,
      child_thread_id TEXT,
      origin TEXT NOT NULL,
      status TEXT NOT NULL,
      started_at TEXT,
      completed_at TEXT,
      updated_at TEXT NOT NULL,
      payload_json TEXT NOT NULL
    )
  ",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_projection_subagents_thread_idx ON orchestration_v2_projection_subagents(thread_id, started_at, subagent_id)",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_projection_subagents_parent_node_idx ON orchestration_v2_projection_subagents(parent_node_id)",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_projection_subagents_provider_thread_idx ON orchestration_v2_projection_subagents(provider_thread_id)",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_projection_subagents_child_thread_idx ON orchestration_v2_projection_subagents(child_thread_id)",
    )?;
    Ok(())
}

/// Legacy NOT NULL provider columns remain write-through shadows; V2 reads explicit driver/instance columns.
fn foundation(conn: &Connection) -> Result<(), String> {
    execute(
        conn,
        "ALTER TABLE orchestration_v2_events ADD COLUMN driver TEXT",
    )?;
    execute(
        conn,
        "ALTER TABLE orchestration_v2_events ADD COLUMN provider_instance_id TEXT",
    )?;
    execute(
        conn,
        r"
    UPDATE orchestration_v2_events
    SET
      driver = COALESCE(json_extract(payload_json, '$.driver'), provider),
      provider_instance_id = COALESCE(
        json_extract(payload_json, '$.providerInstanceId'),
        provider
      )
  ",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_events_instance_sequence_idx ON orchestration_v2_events(provider_instance_id, sequence)",
    )?;

    execute(
        conn,
        "ALTER TABLE orchestration_v2_projection_threads ADD COLUMN provider_instance_id TEXT",
    )?;
    execute(
        conn,
        r"
    UPDATE orchestration_v2_projection_threads
    SET provider_instance_id = COALESCE(
      json_extract(payload_json, '$.providerInstanceId'),
      default_provider
    )
  ",
    )?;

    execute(
        conn,
        "ALTER TABLE orchestration_v2_projection_runs ADD COLUMN provider_instance_id TEXT",
    )?;
    execute(
        conn,
        r"
    UPDATE orchestration_v2_projection_runs
    SET provider_instance_id = COALESCE(
      json_extract(payload_json, '$.providerInstanceId'),
      provider
    )
  ",
    )?;

    execute(
        conn,
        "ALTER TABLE orchestration_v2_projection_run_attempts ADD COLUMN provider_instance_id TEXT",
    )?;
    execute(
        conn,
        r"
    UPDATE orchestration_v2_projection_run_attempts
    SET provider_instance_id = COALESCE(
      json_extract(payload_json, '$.providerInstanceId'),
      provider
    )
  ",
    )?;

    execute(
        conn,
        "ALTER TABLE orchestration_v2_projection_provider_sessions ADD COLUMN driver TEXT",
    )?;
    execute(
        conn,
        "ALTER TABLE orchestration_v2_projection_provider_sessions ADD COLUMN provider_instance_id TEXT",
    )?;
    execute(
        conn,
        r"
    UPDATE orchestration_v2_projection_provider_sessions
    SET
      driver = COALESCE(json_extract(payload_json, '$.driver'), provider),
      provider_instance_id = COALESCE(
        json_extract(payload_json, '$.providerInstanceId'),
        provider
      )
  ",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_projection_provider_sessions_instance_status_idx ON orchestration_v2_projection_provider_sessions(provider_instance_id, status)",
    )?;

    execute(
        conn,
        "ALTER TABLE orchestration_v2_projection_provider_threads ADD COLUMN driver TEXT",
    )?;
    execute(
        conn,
        "ALTER TABLE orchestration_v2_projection_provider_threads ADD COLUMN provider_instance_id TEXT",
    )?;
    execute(
        conn,
        r"
    UPDATE orchestration_v2_projection_provider_threads
    SET
      driver = COALESCE(json_extract(payload_json, '$.driver'), provider),
      provider_instance_id = COALESCE(
        json_extract(payload_json, '$.providerInstanceId'),
        provider
      )
  ",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_projection_provider_threads_instance_status_idx ON orchestration_v2_projection_provider_threads(provider_instance_id, status)",
    )?;

    execute(
        conn,
        "ALTER TABLE orchestration_v2_projection_subagents ADD COLUMN driver TEXT",
    )?;
    execute(
        conn,
        "ALTER TABLE orchestration_v2_projection_subagents ADD COLUMN provider_instance_id TEXT",
    )?;
    execute(
        conn,
        r"
    UPDATE orchestration_v2_projection_subagents
    SET
      driver = json_extract(payload_json, '$.driver'),
      provider_instance_id = COALESCE(
        json_extract(payload_json, '$.providerInstanceId'),
        provider
      )
  ",
    )?;

    execute(
        conn,
        "ALTER TABLE orchestration_v2_projection_context_transfers ADD COLUMN source_provider_instance_id TEXT",
    )?;
    execute(
        conn,
        "ALTER TABLE orchestration_v2_projection_context_transfers ADD COLUMN target_provider_instance_id TEXT",
    )?;
    execute(
        conn,
        r"
    UPDATE orchestration_v2_projection_context_transfers
    SET
      source_provider_instance_id = COALESCE(
        json_extract(payload_json, '$.sourceProviderInstanceId'),
        source_provider
      ),
      target_provider_instance_id = COALESCE(
        json_extract(payload_json, '$.targetProviderInstanceId'),
        target_provider
      )
  ",
    )?;

    execute(
        conn,
        r"
    CREATE TABLE orchestration_v2_effect_outbox (
      effect_id TEXT PRIMARY KEY,
      command_id TEXT NOT NULL,
      thread_id TEXT NOT NULL,
      effect_type TEXT NOT NULL,
      payload_json TEXT NOT NULL,
      status TEXT NOT NULL CHECK (status IN ('pending', 'running', 'succeeded', 'failed')),
      attempt_count INTEGER NOT NULL DEFAULT 0,
      available_at TEXT NOT NULL,
      lease_owner TEXT,
      lease_expires_at TEXT,
      created_at TEXT NOT NULL,
      updated_at TEXT NOT NULL,
      completed_at TEXT,
      last_error TEXT
    )
  ",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_effect_outbox_claim_idx ON orchestration_v2_effect_outbox(status, available_at, lease_expires_at, created_at)",
    )?;
    execute(
        conn,
        "CREATE INDEX orchestration_v2_effect_outbox_command_idx ON orchestration_v2_effect_outbox(command_id, effect_id)",
    )?;

    execute(
        conn,
        r"
    CREATE TABLE orchestration_v2_turn_item_positions (
      thread_id TEXT NOT NULL,
      turn_item_id TEXT NOT NULL,
      ordinal INTEGER NOT NULL,
      PRIMARY KEY (thread_id, turn_item_id),
      UNIQUE (thread_id, ordinal)
    )
  ",
    )?;
    execute(
        conn,
        r"
    INSERT INTO orchestration_v2_turn_item_positions (
      thread_id,
      turn_item_id,
      ordinal
    )
    SELECT
      item.thread_id,
      item.turn_item_id,
      COALESCE(run.ordinal, 0) * 1000000 + ROW_NUMBER() OVER (
        PARTITION BY item.thread_id, COALESCE(run.ordinal, 0)
        ORDER BY item.ordinal, item.turn_item_id
      )
    FROM orchestration_v2_projection_turn_items AS item
    LEFT JOIN orchestration_v2_projection_runs AS run
      ON run.thread_id = item.thread_id
      AND run.run_id = item.run_id
  ",
    )?;

    execute(
        conn,
        r"
    CREATE TABLE orchestration_v2_projection_metadata (
      projection_name TEXT PRIMARY KEY,
      schema_version INTEGER NOT NULL,
      last_sequence INTEGER NOT NULL,
      updated_at TEXT NOT NULL
    )
  ",
    )?;
    execute(
        conn,
        r"
    INSERT INTO orchestration_v2_projection_metadata (
      projection_name,
      schema_version,
      last_sequence,
      updated_at
    )
    VALUES (
      'thread-projections',
      1,
      COALESCE((SELECT MAX(sequence) FROM orchestration_v2_events), 0),
      strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
    )
  ",
    )?;
    Ok(())
}

fn provider_session_bindings(conn: &Connection) -> Result<(), String> {
    execute(
        conn,
        r"
    CREATE TABLE orchestration_v2_projection_provider_session_bindings (
      provider_session_id TEXT NOT NULL,
      thread_id TEXT NOT NULL,
      PRIMARY KEY (provider_session_id, thread_id)
    )
  ",
    )?;
    execute(
        conn,
        r"
    INSERT OR IGNORE INTO orchestration_v2_projection_provider_session_bindings (
      provider_session_id,
      thread_id
    )
    SELECT provider_session_id, thread_id
    FROM orchestration_v2_projection_provider_sessions
    WHERE thread_id IS NOT NULL
  ",
    )?;
    execute(
        conn,
        r"
    CREATE INDEX orchestration_v2_projection_provider_session_bindings_thread_idx
    ON orchestration_v2_projection_provider_session_bindings(thread_id)
  ",
    )?;
    Ok(())
}

fn thread_launch_workflows(conn: &Connection) -> Result<(), String> {
    execute(
        conn,
        r"
    CREATE TABLE IF NOT EXISTS orchestration_v2_thread_launch_workflows (
      command_id TEXT PRIMARY KEY,
      thread_id TEXT NOT NULL,
      project_id TEXT NOT NULL,
      status TEXT NOT NULL,
      title TEXT NOT NULL,
      worktree_path TEXT,
      branch TEXT,
      setup_committed INTEGER NOT NULL DEFAULT 0,
      thread_committed INTEGER NOT NULL DEFAULT 0,
      message_committed INTEGER NOT NULL DEFAULT 0,
      last_error TEXT,
      created_at TEXT NOT NULL,
      updated_at TEXT NOT NULL
    )
  ",
    )?;
    Ok(())
}

fn encode_json(value: &Value) -> Result<String, String> {
    stringify(value).map_err(|error| error.to_string())
}

/// The value with its keys in the order JavaScript gives a parsed object.
fn js_ordered(value: &Value) -> D {
    match value {
        Value::Object(_) => record(js_ordered)(value),
        Value::Array(items) => items.iter().map(js_ordered).collect(),
        _ => Ok(value.clone()),
    }
}

/// `encodeJson(createdPayload)`, with the two stored JSON columns decoded into it.
fn created_payload_json(project: &ProjectProjectionRow) -> Result<String, String> {
    let selection = project
        .default_model_selection_json
        .as_deref()
        .unwrap_or("null");
    let hidden = hide([selection, &project.scripts_json])
        .ok_or_else(|| format!("project {} holds unreadable JSON", project.project_id))?;
    let [selection, scripts] = &hidden.texts;
    let decode = |json: &str| -> Result<Value, String> {
        let value: Value = serde_json::from_str(json).map_err(|error| error.to_string())?;
        js_ordered(&value).map_err(|error| format!("{error:?}"))
    };
    let payload = json!({
        "projectId": project.project_id,
        "title": project.title,
        "workspaceRoot": project.workspace_root,
        "defaultModelSelection": decode(selection)?,
        "scripts": decode(scripts)?,
        "createdAt": project.created_at,
        "updatedAt": project.updated_at,
    });
    Ok(hidden.show(encode_json(&payload)?))
}

fn legacy_event_metadata(event: &LegacyV2EventRow) -> Result<String, String> {
    let mut metadata = Map::new();
    metadata.insert("applicationEventVersion".to_owned(), json!(2));
    for (key, value) in [
        ("runId", &event.run_id),
        ("nodeId", &event.node_id),
        ("driver", &event.driver),
        ("providerInstanceId", &event.provider_instance_id),
        ("rawEventId", &event.raw_event_id),
    ] {
        if let Some(value) = value {
            metadata.insert(key.to_owned(), json!(value));
        }
    }
    encode_json(&Value::Object(metadata))
}

fn copy_legacy_v2_events(conn: &Connection) -> Result<(), String> {
    let legacy_v2_events = conn
        .prepare(
            r"
    SELECT
      event_id,
      command_id,
      thread_id,
      run_id,
      node_id,
      driver,
      provider_instance_id,
      raw_event_id,
      event_type,
      occurred_at,
      payload_json
    FROM orchestration_v2_events
    ORDER BY sequence ASC
  ",
        )
        .map_err(text)?
        .query_map([], |row| {
            Ok(LegacyV2EventRow {
                event_id: row.get(0)?,
                command_id: row.get(1)?,
                thread_id: row.get(2)?,
                run_id: row.get(3)?,
                node_id: row.get(4)?,
                driver: row.get(5)?,
                provider_instance_id: row.get(6)?,
                raw_event_id: row.get(7)?,
                event_type: row.get(8)?,
                occurred_at: row.get(9)?,
                payload_json: row.get(10)?,
            })
        })
        .map_err(text)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(text)?;
    for event in &legacy_v2_events {
        let actor_kind = if event.raw_event_id.is_none() {
            "server"
        } else {
            "provider"
        };
        conn.execute(
            r"
        INSERT INTO orchestration_events (
          event_id,
          aggregate_kind,
          stream_id,
          stream_version,
          event_type,
          occurred_at,
          command_id,
          causation_event_id,
          correlation_id,
          actor_kind,
          payload_json,
          metadata_json,
          application_event_version
        )
        SELECT
          ?1,
          'thread',
          ?2,
          COALESCE(
            (
              SELECT MAX(stream_version) + 1
              FROM orchestration_events
              WHERE aggregate_kind = 'thread' AND stream_id = ?2
            ),
            0
          ),
          ?3,
          ?4,
          ?5,
          NULL,
          ?5,
          ?6,
          ?7,
          ?8,
          2
        WHERE NOT EXISTS (
          SELECT 1 FROM orchestration_events WHERE event_id = ?1
        )
        ",
            params![
                event.event_id,
                event.thread_id,
                event.event_type,
                event.occurred_at,
                event.command_id,
                actor_kind,
                event.payload_json,
                legacy_event_metadata(event)?,
            ],
        )
        .map_err(text)?;
    }
    Ok(())
}

/// Re-baseline current rows so shared-log rebuilds preserve pre-migration project state.
fn baseline_projects(conn: &Connection) -> Result<(), String> {
    let project_rows = conn
        .prepare(
            r"
    SELECT
      project_id,
      title,
      workspace_root,
      default_model_selection_json,
      scripts_json,
      created_at,
      updated_at,
      deleted_at
    FROM projection_projects
    ORDER BY created_at ASC, project_id ASC
  ",
        )
        .map_err(text)?
        .query_map([], |row| {
            Ok(ProjectProjectionRow {
                project_id: row.get(0)?,
                title: row.get(1)?,
                workspace_root: row.get(2)?,
                default_model_selection_json: row.get(3)?,
                scripts_json: row.get(4)?,
                created_at: row.get(5)?,
                updated_at: row.get(6)?,
                deleted_at: row.get(7)?,
            })
        })
        .map_err(text)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(text)?;
    let migration_metadata_json =
        encode_json(&json!({ "applicationEventVersion": 2, "migration": 39 }))?;
    for project in &project_rows {
        let created_event_id = format!("migration:39:project:{}:baseline", project.project_id);
        conn.execute(
            r"
          INSERT INTO orchestration_events (
            event_id,
            aggregate_kind,
            stream_id,
            stream_version,
            event_type,
            occurred_at,
            command_id,
            causation_event_id,
            correlation_id,
            actor_kind,
            payload_json,
            metadata_json,
            application_event_version
          )
          VALUES (
            ?1,
            'project',
            ?2,
            COALESCE(
              (
                SELECT MAX(stream_version) + 1
                FROM orchestration_events
                WHERE aggregate_kind = 'project' AND stream_id = ?2
              ),
              0
            ),
            'project.created',
            ?3,
            NULL,
            NULL,
            NULL,
            'server',
            ?4,
            ?5,
            2
          )
        ",
            params![
                created_event_id,
                project.project_id,
                project.updated_at,
                created_payload_json(project)?,
                migration_metadata_json,
            ],
        )
        .map_err(text)?;
        let Some(deleted_at) = &project.deleted_at else {
            continue;
        };
        let deleted_payload_json = encode_json(&json!({
            "projectId": project.project_id,
            "deletedAt": deleted_at,
        }))?;
        conn.execute(
            r"
            INSERT INTO orchestration_events (
              event_id,
              aggregate_kind,
              stream_id,
              stream_version,
              event_type,
              occurred_at,
              command_id,
              causation_event_id,
              correlation_id,
              actor_kind,
              payload_json,
              metadata_json,
              application_event_version
            )
            VALUES (
              ?1,
              'project',
              ?2,
              (
                SELECT MAX(stream_version) + 1
                FROM orchestration_events
                WHERE aggregate_kind = 'project' AND stream_id = ?2
              ),
              'project.deleted',
              ?3,
              NULL,
              ?4,
              NULL,
              'server',
              ?5,
              ?6,
              2
            )
          ",
            params![
                format!("migration:39:project:{}:deleted", project.project_id),
                project.project_id,
                deleted_at,
                created_event_id,
                deleted_payload_json,
                migration_metadata_json,
            ],
        )
        .map_err(text)?;
    }
    Ok(())
}

fn application_event_source(conn: &Connection) -> Result<(), String> {
    execute(
        conn,
        r"
    ALTER TABLE orchestration_events
    ADD COLUMN application_event_version INTEGER NOT NULL DEFAULT 1
  ",
    )?;
    execute(
        conn,
        r"
    CREATE INDEX idx_orchestration_events_application_sequence
    ON orchestration_events(application_event_version, sequence)
  ",
    )?;
    execute(
        conn,
        r"
    ALTER TABLE orchestration_command_receipts
    ADD COLUMN command_type TEXT NOT NULL DEFAULT 'legacy'
  ",
    )?;
    copy_legacy_v2_events(conn)?;
    baseline_projects(conn)?;
    execute(
        conn,
        r"
    INSERT INTO orchestration_command_receipts (
      command_id,
      aggregate_kind,
      aggregate_id,
      accepted_at,
      result_sequence,
      status,
      error,
      command_type
    )
    SELECT
      command_id,
      'thread',
      thread_id,
      accepted_at,
      COALESCE(
        (
          SELECT MAX(events.sequence)
          FROM orchestration_events events
          WHERE events.application_event_version = 2
            AND events.command_id = receipts.command_id
        ),
        0
      ),
      status,
      error,
      command_type
    FROM orchestration_v2_command_receipts receipts
    WHERE TRUE
    ON CONFLICT(command_id) DO NOTHING
  ",
    )
}

fn effect_cancellation(conn: &Connection) -> Result<(), String> {
    execute(
        conn,
        r"
    CREATE TABLE orchestration_v2_effect_outbox_next (
      effect_id TEXT PRIMARY KEY,
      command_id TEXT NOT NULL,
      thread_id TEXT NOT NULL,
      effect_type TEXT NOT NULL,
      payload_json TEXT NOT NULL,
      status TEXT NOT NULL CHECK (
        status IN ('pending', 'running', 'succeeded', 'failed', 'cancelled')
      ),
      attempt_count INTEGER NOT NULL DEFAULT 0,
      available_at TEXT NOT NULL,
      lease_owner TEXT,
      lease_expires_at TEXT,
      created_at TEXT NOT NULL,
      updated_at TEXT NOT NULL,
      completed_at TEXT,
      last_error TEXT
    )
  ",
    )?;
    execute(
        conn,
        r"
    INSERT INTO orchestration_v2_effect_outbox_next (
      effect_id,
      command_id,
      thread_id,
      effect_type,
      payload_json,
      status,
      attempt_count,
      available_at,
      lease_owner,
      lease_expires_at,
      created_at,
      updated_at,
      completed_at,
      last_error
    )
    SELECT
      effect_id,
      command_id,
      thread_id,
      effect_type,
      payload_json,
      status,
      attempt_count,
      available_at,
      lease_owner,
      lease_expires_at,
      created_at,
      updated_at,
      completed_at,
      last_error
    FROM orchestration_v2_effect_outbox
  ",
    )?;
    execute(conn, "DROP TABLE orchestration_v2_effect_outbox")?;
    execute(
        conn,
        r"
    ALTER TABLE orchestration_v2_effect_outbox_next
    RENAME TO orchestration_v2_effect_outbox
  ",
    )?;
    execute(
        conn,
        r"
    CREATE INDEX orchestration_v2_effect_outbox_claim_idx
    ON orchestration_v2_effect_outbox(status, available_at, lease_expires_at, created_at)
  ",
    )?;
    execute(
        conn,
        r"
    CREATE INDEX orchestration_v2_effect_outbox_command_idx
    ON orchestration_v2_effect_outbox(command_id, effect_id)
  ",
    )?;
    execute(
        conn,
        r"
    CREATE INDEX orchestration_v2_effect_outbox_thread_status_idx
    ON orchestration_v2_effect_outbox(thread_id, status, effect_type)
  ",
    )?;
    Ok(())
}

fn scheduled_tasks(conn: &Connection) -> Result<(), String> {
    execute(
        conn,
        r"
    CREATE TABLE IF NOT EXISTS scheduled_tasks (
      task_id TEXT PRIMARY KEY,
      title TEXT NOT NULL,
      prompt TEXT NOT NULL,
      enabled INTEGER NOT NULL,
      schedule_json TEXT NOT NULL,
      project_id TEXT NOT NULL,
      thread_id TEXT,
      workspace_strategy_json TEXT NOT NULL,
      model_selection_json TEXT NOT NULL,
      runtime_mode TEXT NOT NULL,
      interaction_mode TEXT NOT NULL,
      created_by TEXT NOT NULL,
      creation_source TEXT NOT NULL,
      created_at TEXT NOT NULL,
      updated_at TEXT NOT NULL,
      next_run_at TEXT,
      last_run_at TEXT,
      last_run_status TEXT NOT NULL,
      last_run_error TEXT,
      run_count INTEGER NOT NULL
    )
  ",
    )?;

    execute(
        conn,
        r"
    CREATE INDEX IF NOT EXISTS idx_scheduled_tasks_due
    ON scheduled_tasks(enabled, next_run_at)
    WHERE enabled = 1 AND next_run_at IS NOT NULL
  ",
    )?;

    execute(
        conn,
        r"
    CREATE INDEX IF NOT EXISTS idx_scheduled_tasks_project
    ON scheduled_tasks(project_id, updated_at)
  ",
    )?;
    Ok(())
}

fn legacy_v1_import_state(conn: &Connection) -> Result<(), String> {
    execute(
        conn,
        r"
    CREATE TABLE orchestration_v2_legacy_imports (
      thread_id TEXT PRIMARY KEY,
      source_updated_at TEXT NOT NULL,
      shell_imported_at TEXT NOT NULL,
      transcript_imported_at TEXT,
      imported_message_count INTEGER NOT NULL DEFAULT 0,
      last_error TEXT
    )
  ",
    )?;

    execute(
        conn,
        r"
    CREATE INDEX orchestration_v2_legacy_imports_pending_transcript_idx
    ON orchestration_v2_legacy_imports(transcript_imported_at, shell_imported_at, thread_id)
  ",
    )?;
    Ok(())
}

fn application_event_sequence_indexes(conn: &Connection) -> Result<(), String> {
    execute(
        conn,
        r"
    CREATE INDEX idx_orchestration_events_application_high_water
    ON orchestration_events(sequence)
    WHERE aggregate_kind = 'project'
      OR (application_event_version = 2 AND aggregate_kind = 'thread')
  ",
    )?;
    execute(
        conn,
        r"
    CREATE INDEX idx_orchestration_events_agent_stream_sequence
    ON orchestration_events(stream_id, sequence)
    WHERE application_event_version = 2 AND aggregate_kind = 'thread'
  ",
    )?;
    Ok(())
}

fn recovery_indexes(conn: &Connection) -> Result<(), String> {
    execute(
        conn,
        r"
    CREATE INDEX orchestration_events_v2_created_threads_idx
    ON orchestration_events(stream_id)
    WHERE application_event_version = 2
      AND aggregate_kind = 'thread'
      AND event_type = 'thread.created'
  ",
    )?;
    execute(
        conn,
        r"
    CREATE INDEX orchestration_v2_projection_runs_recovery_idx
    ON orchestration_v2_projection_runs(status, thread_id)
    WHERE status IN ('queued', 'preparing', 'starting', 'running', 'waiting')
  ",
    )?;
    execute(
        conn,
        r"
    CREATE INDEX orchestration_v2_projection_requests_recovery_idx
    ON orchestration_v2_projection_runtime_requests(thread_id)
    WHERE status = 'pending'
  ",
    )?;
    execute(
        conn,
        r"
    CREATE INDEX orchestration_v2_projection_turn_items_recovery_idx
    ON orchestration_v2_projection_turn_items(thread_id)
    WHERE type IN ('command_execution', 'dynamic_tool', 'subagent')
      AND status IN ('pending', 'running', 'waiting')
  ",
    )?;
    Ok(())
}

fn shell_indexes(conn: &Connection) -> Result<(), String> {
    execute(
        conn,
        r"
    CREATE INDEX orchestration_v2_projection_turn_items_thread_run_idx
    ON orchestration_v2_projection_turn_items(thread_id, run_id)
  ",
    )?;
    // Keep this predicate aligned with ProjectionStore's pending-item query.
    execute(
        conn,
        r"
    CREATE INDEX orchestration_v2_projection_turn_items_shell_pending_idx
    ON orchestration_v2_projection_turn_items(thread_id, run_id)
    WHERE type IN ('command_execution', 'dynamic_tool', 'subagent')
      AND status NOT IN ('completed', 'interrupted', 'failed', 'cancelled')
  ",
    )?;
    execute(
        conn,
        r"
    CREATE INDEX orchestration_v2_projection_messages_latest_user_idx
    ON orchestration_v2_projection_messages(thread_id, updated_at DESC, message_id DESC)
    WHERE role = 'user'
  ",
    )?;
    Ok(())
}

pub fn run(conn: &Connection) -> Result<(), String> {
    orchestration_v2_base(conn)?;
    subagents(conn)?;
    foundation(conn)?;
    provider_session_bindings(conn)?;
    thread_launch_workflows(conn)?;
    application_event_source(conn)?;
    effect_cancellation(conn)?;
    scheduled_tasks(conn)?;
    legacy_v1_import_state(conn)?;
    application_event_sequence_indexes(conn)?;
    recovery_indexes(conn)?;
    shell_indexes(conn)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::super::LATEST_MIGRATION_ID;
    use super::super::fixture_001_065::{database_at, migrate_to, rows};
    use pretty_assertions::assert_eq;
    use serde_json::json;

    #[test]
    fn baselines_current_v1_project_state_in_the_shared_event_log() {
        let conn = database_at(49);
        conn.execute_batch(
            r#"
        INSERT INTO projection_projects (
          project_id,
          title,
          workspace_root,
          default_model_selection_json,
          scripts_json,
          created_at,
          updated_at,
          deleted_at
        ) VALUES (
          'project:existing',
          'Existing project',
          '/work/existing',
          '{"instanceId":"codex","model":"gpt-5.4"}',
          '[]',
          '2026-06-19T00:00:00.000Z',
          '2026-06-20T00:00:00.000Z',
          NULL
        )
      "#,
        )
        .unwrap();
        migrate_to(&conn, LATEST_MIGRATION_ID);
        assert_eq!(
            rows(
                &conn,
                r"
        SELECT aggregate_kind, stream_id, event_type, application_event_version
        FROM orchestration_events
        WHERE stream_id = 'project:existing'
        ORDER BY sequence ASC
      "
            ),
            [json!({
                "aggregate_kind": "project",
                "stream_id": "project:existing",
                "event_type": "project.created",
                "application_event_version": 2,
            })]
        );
    }

    #[test]
    fn writes_the_project_payloads_as_javascript_does() {
        let conn = database_at(54);
        conn.execute_batch(
            r#"
        INSERT INTO projection_projects (
          project_id, title, workspace_root, default_model_selection_json, scripts_json,
          created_at, updated_at, deleted_at
        ) VALUES (
          'p', 'P', '/p', NULL, '[ {"b": 1.0, "2": "\ud83d", "1": null} ]', 'c', 'u', 'd'
        )
      "#,
        )
        .unwrap();
        migrate_to(&conn, 55);
        let events = rows(
            &conn,
            "SELECT event_id, stream_version, occurred_at, causation_event_id, payload_json, metadata_json FROM orchestration_events ORDER BY sequence",
        );
        let metadata = r#"{"applicationEventVersion":2,"migration":39}"#;
        assert_eq!(
            events,
            [
                json!({
                    "event_id": "migration:39:project:p:baseline",
                    "stream_version": 0,
                    "occurred_at": "u",
                    "causation_event_id": null,
                    "payload_json": r#"{"projectId":"p","title":"P","workspaceRoot":"/p","defaultModelSelection":null,"scripts":[{"1":null,"2":"\ud83d","b":1}],"createdAt":"c","updatedAt":"u"}"#,
                    "metadata_json": metadata,
                }),
                json!({
                    "event_id": "migration:39:project:p:deleted",
                    "stream_version": 1,
                    "occurred_at": "d",
                    "causation_event_id": "migration:39:project:p:baseline",
                    "payload_json": r#"{"projectId":"p","deletedAt":"d"}"#,
                    "metadata_json": metadata,
                }),
            ]
        );
    }
}
