use rusqlite::Connection;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryKind {
    QueuedRuns,
    UnreadSteers,
    DelegatedCompletions,
    SubagentResults,
    RestartContinuations,
    Runtime,
}

impl RecoveryKind {
    /// The TS name: `queued-runs`, `unread-steers`, `delegated-completions`, `subagent-results`,
    /// `restart-continuations`, `runtime`.
    pub fn as_str(self) -> &'static str {
        match self {
            RecoveryKind::QueuedRuns => "queued-runs",
            RecoveryKind::UnreadSteers => "unread-steers",
            RecoveryKind::DelegatedCompletions => "delegated-completions",
            RecoveryKind::SubagentResults => "subagent-results",
            RecoveryKind::RestartContinuations => "restart-continuations",
            RecoveryKind::Runtime => "runtime",
        }
    }
}

pub const QUEUED_RUNS_CANDIDATES: &str = r#"-- queued-runs
SELECT thread_id FROM orchestration_v2_projection_runs
WHERE status = 'queued'
  AND NOT EXISTS (
    SELECT 1 FROM orchestration_v2_projection_runs AS active
    WHERE active.thread_id = orchestration_v2_projection_runs.thread_id
      AND active.status IN ('preparing', 'starting', 'running', 'waiting')
  )"#;

pub const UNREAD_STEERS_CANDIDATES: &str = r#"-- unread-steers
SELECT item.thread_id FROM orchestration_v2_projection_turn_items AS item
JOIN orchestration_v2_projection_runs AS run ON run.run_id = item.run_id
WHERE item.type = 'user_message' AND item.status = 'pending'
  AND run.status IN ('completed', 'interrupted', 'failed', 'cancelled')
  AND CASE WHEN json_valid(item.payload_json)
    THEN json_extract(item.payload_json, '$.inputIntent') IN ('steer', 'promoted_queued_to_steer')
    ELSE 0 END"#;

pub const DELEGATED_COMPLETIONS_CANDIDATES: &str = r#"-- delegated-completions
SELECT thread_id FROM orchestration_v2_projection_runs
WHERE CASE WHEN json_valid(payload_json)
  THEN json_type(payload_json, '$.delegatedCompletion.delivery') = 'object'
  ELSE 0 END"#;

pub const SUBAGENT_RESULTS_CANDIDATES: &str = r#"-- subagent-results
SELECT child.thread_id FROM orchestration_v2_projection_threads AS child
WHERE CASE WHEN json_valid(child.payload_json) THEN
  json_extract(child.payload_json, '$.lineage.relationshipToParent') = 'subagent'
  AND json_extract(child.payload_json, '$.lineage.parentThreadId') IS NOT NULL
  AND json_extract(child.payload_json, '$.forkedFrom.type') = 'node'
  ELSE 0 END
  AND (EXISTS (
    SELECT 1 FROM orchestration_v2_projection_runs AS requested
    JOIN orchestration_v2_projection_subagents AS task
      ON task.subagent_id = CASE WHEN json_valid(requested.payload_json)
        THEN json_extract(requested.payload_json, '$.delegatedTaskId') END
    WHERE requested.thread_id = child.thread_id
      AND requested.status IN ('completed', 'interrupted', 'failed', 'cancelled', 'rolled_back')
      AND task.child_thread_id = child.thread_id
      AND CASE WHEN json_valid(task.payload_json)
        THEN json_extract(task.payload_json, '$.origin') = 'app_owned'
          AND json_extract(task.payload_json, '$.result') IS NULL
        ELSE 0 END
  ) OR (
    -- The original task still waits for the latest unheld work.
    (SELECT status FROM orchestration_v2_projection_runs
     WHERE thread_id = child.thread_id
       AND NOT (status = 'queued' AND CASE WHEN json_valid(payload_json)
         THEN json_extract(payload_json, '$.queueHeld') IS 1
         ELSE 0 END)
     ORDER BY ordinal DESC LIMIT 1
    ) IN ('completed', 'interrupted', 'failed', 'cancelled', 'rolled_back')
    AND NOT EXISTS (
    SELECT 1 FROM orchestration_v2_projection_context_transfers
    WHERE source_thread_id = child.thread_id
      AND target_thread_id = CASE WHEN json_valid(child.payload_json)
        THEN json_extract(child.payload_json, '$.lineage.parentThreadId') END
      AND type = 'subagent_result'
  )))"#;

pub const RESTART_CONTINUATIONS_CANDIDATES: &str = r#"-- restart-continuations
SELECT thread_id FROM (
  SELECT bindings.thread_id
  FROM orchestration_v2_projection_provider_sessions AS sessions
  JOIN orchestration_v2_projection_provider_session_bindings AS bindings
    ON bindings.provider_session_id = sessions.provider_session_id
  WHERE sessions.status NOT IN ('stopped', 'error')
  UNION
  SELECT thread_id FROM orchestration_v2_projection_provider_sessions AS sessions
  WHERE status NOT IN ('stopped', 'error') AND thread_id IS NOT NULL
    AND NOT EXISTS (
      SELECT 1 FROM orchestration_v2_projection_provider_session_bindings AS bindings
      WHERE bindings.provider_session_id = sessions.provider_session_id
    )
)
-- A live session alone continues nothing: restartContinuationRun
-- also needs an active provider thread or open background work.
WHERE thread_id IN (
  SELECT thread_id FROM orchestration_v2_projection_provider_threads
  WHERE status = 'active'
    OR CASE WHEN json_valid(payload_json)
      THEN json_array_length(payload_json, '$.pendingBackgroundTasks') > 0
      ELSE 0 END
  UNION
  SELECT thread_id FROM orchestration_v2_projection_turn_items
  WHERE type IN ('command_execution', 'dynamic_tool', 'subagent')
    AND status IN ('pending', 'running', 'waiting')
)
UNION
SELECT thread_id FROM orchestration_v2_projection_runs
WHERE status = 'starting'
  AND CASE WHEN json_valid(payload_json)
    THEN json_extract(payload_json, '$.restartContinuationOfRunId') IS NOT NULL
    ELSE 0 END"#;

pub const RUNTIME_CANDIDATES: &str = r#"-- runtime
WITH pending_provider_threads AS MATERIALIZED (
  SELECT provider_thread_id, thread_id, owner_node_id
  FROM orchestration_v2_projection_provider_threads
  WHERE status = 'active'
    OR CASE WHEN json_valid(payload_json)
      THEN json_array_length(payload_json, '$.pendingBackgroundTasks') > 0
      ELSE 0 END
)
SELECT thread_id FROM orchestration_v2_projection_runs
WHERE status IN ('preparing', 'starting', 'running', 'waiting')
UNION
-- A held queue already went through recovery; rereading it on
-- every boot costs a projection read per held thread.
SELECT thread_id FROM orchestration_v2_projection_runs
WHERE status = 'queued'
  AND CASE WHEN json_valid(payload_json)
    THEN json_extract(payload_json, '$.queueHeld') IS NOT 1
    ELSE 1 END
UNION
SELECT thread_id FROM orchestration_v2_projection_runtime_requests
WHERE status = 'pending'
UNION
-- One bound thread stops a session; the other arms select the
-- bound threads with work, so idle threads on a shared session stay out.
SELECT (
  SELECT bindings.thread_id
  FROM orchestration_v2_projection_provider_session_bindings AS bindings
  JOIN orchestration_v2_projection_threads AS threads
    ON threads.thread_id = bindings.thread_id
  WHERE bindings.provider_session_id = sessions.provider_session_id
    AND threads.deleted_at IS NULL
  ORDER BY bindings.thread_id LIMIT 1
)
FROM orchestration_v2_projection_provider_sessions AS sessions
WHERE sessions.status NOT IN ('stopped', 'error')
  OR (sessions.status = 'error' AND CASE WHEN json_valid(sessions.payload_json)
    THEN json_array_length(sessions.payload_json, '$.extensionStatuses') > 0
    ELSE 0 END)
UNION
-- A detach drops the binding but keeps the session's status.
SELECT sessions.thread_id
FROM orchestration_v2_projection_provider_sessions AS sessions
WHERE sessions.status NOT IN ('stopped', 'error')
  AND sessions.thread_id IS NOT NULL
  AND NOT EXISTS (
    SELECT 1 FROM orchestration_v2_projection_provider_session_bindings AS bindings
    WHERE bindings.provider_session_id = sessions.provider_session_id
  )
UNION
SELECT thread_id FROM pending_provider_threads
UNION
SELECT nodes.thread_id FROM pending_provider_threads
CROSS JOIN orchestration_v2_projection_nodes AS nodes
  ON nodes.node_id = pending_provider_threads.owner_node_id
UNION
SELECT subagents.thread_id FROM pending_provider_threads
CROSS JOIN orchestration_v2_projection_subagents AS subagents
  ON subagents.provider_thread_id = pending_provider_threads.provider_thread_id
-- A delegated task's provider thread belongs to its child thread.
WHERE subagents.origin = 'provider_native'
UNION
SELECT subagents.child_thread_id FROM orchestration_v2_projection_subagents AS subagents
WHERE subagents.child_thread_id IS NOT NULL
  AND EXISTS (
    SELECT 1 FROM orchestration_v2_projection_nodes AS node
      INDEXED BY orchestration_v2_projection_nodes_live_idx
    WHERE node.thread_id = subagents.child_thread_id
      AND node.status IN ('pending', 'starting', 'running', 'waiting')
      AND node.run_id IS NULL
      AND node.kind = 'root_turn'
  )
UNION
-- No native subagent outlives the provider process that ran it.
SELECT thread_id FROM orchestration_v2_projection_subagents
WHERE origin = 'provider_native'
  AND status IN ('pending', 'running', 'waiting')
UNION
SELECT item.thread_id FROM orchestration_v2_projection_turn_items AS item
WHERE NOT EXISTS (
    SELECT 1 FROM orchestration_v2_projection_runs AS run
    WHERE run.run_id = item.run_id AND run.status = 'rolled_back'
  )
  AND type IN ('command_execution', 'dynamic_tool', 'subagent')
  AND status IN ('pending', 'running', 'waiting')
UNION
SELECT thread_id FROM orchestration_v2_effect_outbox
WHERE status IN ('pending', 'running')"#;

/// `getRecoveryThreadIds`. `None` when SQLite fails.
pub fn get_recovery_thread_ids(
    connection: &Connection,
    kind: RecoveryKind,
    include: Option<&[String]>,
    exclude: Option<&[String]>,
) -> Option<Vec<String>> {
    let candidates = match kind {
        RecoveryKind::QueuedRuns => QUEUED_RUNS_CANDIDATES,
        RecoveryKind::UnreadSteers => UNREAD_STEERS_CANDIDATES,
        RecoveryKind::DelegatedCompletions => DELEGATED_COMPLETIONS_CANDIDATES,
        RecoveryKind::SubagentResults => SUBAGENT_RESULTS_CANDIDATES,
        RecoveryKind::RestartContinuations => RESTART_CONTINUATIONS_CANDIDATES,
        RecoveryKind::Runtime => RUNTIME_CANDIDATES,
    };
    let mut sql = format!(
        "SELECT thread_id FROM orchestration_v2_projection_threads\nWHERE deleted_at IS NULL\n  AND thread_id IN (\n{candidates}\n)"
    );
    let mut params: Vec<String> = Vec::new();
    if let Some(include) = include {
        sql.push_str("\n  AND project_id IN (SELECT value FROM json_each(?))");
        params.push(serde_json::to_string(include).ok()?);
    }
    if let Some(exclude) = exclude {
        sql.push_str("\n  AND project_id NOT IN (SELECT value FROM json_each(?))");
        params.push(serde_json::to_string(exclude).ok()?);
    }
    if kind == RecoveryKind::QueuedRuns {
        sql.push_str("\n  AND archived_at IS NULL");
    }
    sql.push_str("\nORDER BY updated_at ASC, thread_id ASC");

    let mut statement = connection.prepare(&sql).ok()?;
    let rows = statement
        .query_map(rusqlite::params_from_iter(params.iter()), |row| {
            row.get::<_, String>(0)
        })
        .ok()?;
    let mut ids = Vec::new();
    for row in rows {
        ids.push(row.ok()?);
    }
    Some(ids)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    const SCHEMA_SQL: &str = r#"CREATE TABLE orchestration_v2_projection_threads (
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
, provider_instance_id TEXT);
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
, provider_instance_id TEXT);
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
, inline_work_output INTEGER NOT NULL DEFAULT 0);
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
, driver TEXT, provider_instance_id TEXT, completion_delivery_state TEXT);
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
, source_provider_instance_id TEXT, target_provider_instance_id TEXT);
CREATE TABLE orchestration_v2_projection_provider_sessions (
  provider_session_id TEXT PRIMARY KEY,
  thread_id TEXT,
  provider TEXT NOT NULL,
  status TEXT NOT NULL,
  model TEXT,
  updated_at TEXT NOT NULL,
  payload_json TEXT NOT NULL
, driver TEXT, provider_instance_id TEXT);
CREATE TABLE orchestration_v2_projection_provider_session_bindings (
  provider_session_id TEXT NOT NULL,
  thread_id TEXT NOT NULL,
  PRIMARY KEY (provider_session_id, thread_id)
);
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
, driver TEXT, provider_instance_id TEXT);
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
);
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
);
CREATE TABLE "orchestration_v2_effect_outbox" (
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
);
CREATE INDEX orchestration_v2_projection_nodes_live_idx
  ON orchestration_v2_projection_nodes(thread_id)
  WHERE status IN ('pending', 'starting', 'running', 'waiting')
;"#;
    const ROWS_SQL: &str = r#"INSERT INTO orchestration_v2_projection_threads (thread_id, project_id, title, default_provider, runtime_mode, interaction_mode, created_at, updated_at, archived_at, deleted_at, payload_json) VALUES
 ('q1','p1','x','x','x','x','2026-01-01T00:00:00.000Z','2026-01-01T00:09:00.000Z',NULL,NULL,'{}'),
 ('q2','p1','x','x','x','x','2026-01-01T00:00:00.000Z','2026-01-01T00:02:00.000Z',NULL,NULL,'{}'),
 ('q3','p2','x','x','x','x','2026-01-01T00:00:00.000Z','2026-01-01T00:03:00.000Z','2026-01-02T00:00:00.000Z',NULL,'{}'),
 ('q4','p2','x','x','x','x','2026-01-01T00:00:00.000Z','2026-01-01T00:04:00.000Z',NULL,'2026-01-02T00:00:00.000Z','{}'),
 ('s1','p1','x','x','x','x','2026-01-01T00:00:00.000Z','2026-01-01T00:05:00.000Z',NULL,NULL,'{}'),
 ('s2','p2','x','x','x','x','2026-01-01T00:00:00.000Z','2026-01-01T00:05:00.000Z',NULL,NULL,'{}'),
 ('dc','p1','x','x','x','x','2026-01-01T00:00:00.000Z','2026-01-01T00:06:00.000Z','2026-01-02T00:00:00.000Z',NULL,'{}'),
 ('par','p1','x','x','x','x','2026-01-01T00:00:00.000Z','2026-01-01T00:07:00.000Z',NULL,NULL,'{}'),
 ('ch1','p1','x','x','x','x','2026-01-01T00:00:00.000Z','2026-01-01T00:08:00.000Z',NULL,NULL,'{"lineage":{"relationshipToParent":"subagent","parentThreadId":"par"},"forkedFrom":{"type":"node","nodeId":"n0"}}'),
 ('ch2','p1','x','x','x','x','2026-01-01T00:00:00.000Z','2026-01-01T00:08:30.000Z',NULL,NULL,'{"lineage":{"relationshipToParent":"subagent","parentThreadId":"par"},"forkedFrom":{"type":"node","nodeId":"n0"}}'),
 ('ch3','p1','x','x','x','x','2026-01-01T00:00:00.000Z','2026-01-01T00:08:40.000Z',NULL,NULL,'{"lineage":{"relationshipToParent":"subagent","parentThreadId":"par"},"forkedFrom":{"type":"node","nodeId":"n0"}}'),
 ('ch4','p1','x','x','x','x','2026-01-01T00:00:00.000Z','2026-01-01T00:08:50.000Z',NULL,NULL,'{"lineage":{"relationshipToParent":"subagent","parentThreadId":"par"},"forkedFrom":{"type":"run","threadId":"par","runId":"x"}}'),
 ('ses','p2','x','x','x','x','2026-01-01T00:00:00.000Z','2026-01-01T00:10:00.000Z',NULL,NULL,'{}'),
 ('ses2','p2','x','x','x','x','2026-01-01T00:00:00.000Z','2026-01-01T00:11:00.000Z',NULL,NULL,'{}'),
 ('rs','p2','x','x','x','x','2026-01-01T00:00:00.000Z','2026-01-01T00:12:00.000Z',NULL,NULL,'{}'),
 ('rq','p2','x','x','x','x','2026-01-01T00:00:00.000Z','2026-01-01T00:13:00.000Z',NULL,NULL,'{}'),
 ('ob','p1','x','x','x','x','2026-01-01T00:00:00.000Z','2026-01-01T00:14:00.000Z',NULL,NULL,'{}'),
 ('it','p1','x','x','x','x','2026-01-01T00:00:00.000Z','2026-01-01T00:15:00.000Z',NULL,NULL,'{}'),
 ('nd','p1','x','x','x','x','2026-01-01T00:00:00.000Z','2026-01-01T00:16:00.000Z',NULL,NULL,'{}'),
 ('bad','p1','x','x','x','x','2026-01-01T00:00:00.000Z','2026-01-01T00:17:00.000Z',NULL,NULL,'not json');
INSERT INTO orchestration_v2_projection_runs (run_id, thread_id, ordinal, provider, status, requested_at, payload_json) VALUES
 ('r-q1','q1',1,'x','queued','x','{}'),
 ('r-q2a','q2',1,'x','queued','x','{"queueHeld":true}'),
 ('r-q3','q3',1,'x','queued','x','{}'),
 ('r-q4','q4',1,'x','queued','x','{}'),
 ('r-s1','s1',1,'x','completed','x','{}'),
 ('r-s1b','s1',2,'x','running','x','{}'),
 ('r-s1c','s1',3,'x','queued','x','{}'),
 ('r-s2','s2',1,'x','completed','x','{}'),
 ('r-dc','dc',1,'x','completed','x','{"delegatedCompletion":{"delivery":{"state":"pending"}}}'),
 ('r-dc2','dc',2,'x','completed','x','{"delegatedCompletion":{"delivery":null}}'),
 ('r-ch1','ch1',1,'x','completed','x','{"delegatedTaskId":"sa1"}'),
 ('r-ch2','ch2',1,'x','failed','x','{}'),
 ('r-ch2b','ch2',2,'x','queued','x','{"queueHeld":true}'),
 ('r-ch3','ch3',1,'x','completed','x','{}'),
 ('r-ch4','ch4',1,'x','completed','x','{}'),
 ('r-rs','rs',1,'x','starting','x','{"restartContinuationOfRunId":"r-old"}'),
 ('r-bad','bad',1,'x','queued','x','not json');
INSERT INTO orchestration_v2_projection_turn_items (turn_item_id, thread_id, run_id, ordinal, type, status, updated_at, payload_json) VALUES
 ('i-s1','s1','r-s1',1,'user_message','pending','x','{"inputIntent":"steer"}'),
 ('i-s2','s2','r-s2',1,'user_message','pending','x','{"inputIntent":"queued_turn"}'),
 ('i-it','it',NULL,1,'command_execution','running','x','{}'),
 ('i-ses','ses',NULL,1,'dynamic_tool','waiting','x','{}');
INSERT INTO orchestration_v2_projection_subagents (subagent_id, thread_id, parent_node_id, provider, child_thread_id, origin, status, updated_at, payload_json) VALUES
 ('sa1','par','n0','x','ch1','app_owned','completed','x','{"origin":"app_owned","result":null}'),
 ('sa2','nd','n0','x',NULL,'provider_native','running','x','{}');
INSERT INTO orchestration_v2_projection_context_transfers (context_transfer_id, source_thread_id, target_thread_id, type, status, updated_at, payload_json) VALUES
 ('ct3','ch3','par','subagent_result','delivered','x','{}');
INSERT INTO orchestration_v2_projection_provider_sessions (provider_session_id, thread_id, provider, status, updated_at, payload_json) VALUES
 ('ps1',NULL,'x','ready','x','{}'),
 ('ps2','ses2','x','ready','x','{}'),
 ('ps3',NULL,'x','error','x','{"extensionStatuses":[{"id":"e"}]}'),
 ('ps4',NULL,'x','stopped','x','{}');
INSERT INTO orchestration_v2_projection_provider_session_bindings (provider_session_id, thread_id) VALUES ('ps1','ses'),('ps1','zz'),('ps3','q2'),('ps4','q1');
INSERT INTO orchestration_v2_projection_runtime_requests (runtime_request_id, thread_id, node_id, kind, status, created_at, payload_json) VALUES
 ('rr1','rq','n','command','pending','x','{}'),
 ('rr2','q1','n','command','resolved','x','{}');
INSERT INTO orchestration_v2_effect_outbox (effect_id, command_id, thread_id, effect_type, payload_json, status, available_at, created_at, updated_at) VALUES
 ('ef1','c','ob','x','{}','pending','x','x','x'),
 ('ef2','c','par','x','{}','succeeded','x','x','x');
INSERT INTO orchestration_v2_projection_threads (thread_id, project_id, title, default_provider, runtime_mode, interaction_mode, created_at, updated_at, archived_at, deleted_at, payload_json) VALUES
 ('pa','p1','x','x','x','x','2026-01-01T00:00:00.000Z','2026-01-01T00:18:00.000Z',NULL,NULL,'{}'),
 ('po','p2','x','x','x','x','2026-01-01T00:00:00.000Z','2026-01-01T00:19:00.000Z',NULL,NULL,'{}'),
 ('nat','p1','x','x','x','x','2026-01-01T00:00:00.000Z','2026-01-01T00:20:00.000Z',NULL,NULL,'{}'),
 ('kid','p2','x','x','x','x','2026-01-01T00:00:00.000Z','2026-01-01T00:21:00.000Z',NULL,NULL,'{}'),
 ('rb','p1','x','x','x','x','2026-01-01T00:00:00.000Z','2026-01-01T00:22:00.000Z',NULL,NULL,'{}'),
 ('pb','p1','x','x','x','x','2026-01-01T00:00:00.000Z','2026-01-01T00:23:00.000Z',NULL,NULL,'{}');
INSERT INTO orchestration_v2_projection_provider_threads (provider_thread_id, thread_id, owner_node_id, provider, status, updated_at, payload_json) VALUES
 ('pt-a','pa',NULL,'x','active','x','{}'),
 ('pt-o',NULL,'nd-o','x','idle','x','{"pendingBackgroundTasks":[{"taskId":"t"}]}'),
 ('pt-n',NULL,NULL,'x','active','x','{}'),
 ('pt-b','pb',NULL,'x','idle','x','{"pendingBackgroundTasks":[]}'),
 ('pt-bad','pb',NULL,'x','idle','x','not json');
INSERT INTO orchestration_v2_projection_nodes (node_id, thread_id, run_id, root_node_id, kind, status, payload_json) VALUES
 ('nd-o','po','r-po','nd-o','root_turn','completed','{}'),
 ('nd-k','kid',NULL,'nd-k','root_turn','running','{}'),
 ('nd-k2','pb',NULL,'nd-k2','tool','running','{}');
INSERT INTO orchestration_v2_projection_subagents (subagent_id, thread_id, parent_node_id, provider, provider_thread_id, child_thread_id, origin, status, updated_at, payload_json) VALUES
 ('sa3','nat','n0','x','pt-n',NULL,'provider_native','completed','x','{}'),
 ('sa4','par','n0','x',NULL,'kid','app_owned','completed','x','{}'),
 ('sa5','pb','n0','x',NULL,'pb','app_owned','completed','x','{}');
INSERT INTO orchestration_v2_projection_runs (run_id, thread_id, ordinal, provider, status, requested_at, payload_json) VALUES
 ('r-rb','rb',1,'x','rolled_back','x','{}');
INSERT INTO orchestration_v2_projection_turn_items (turn_item_id, thread_id, run_id, ordinal, type, status, updated_at, payload_json) VALUES
 ('i-rb','rb','r-rb',1,'command_execution','running','x','{}');
INSERT INTO orchestration_v2_projection_provider_sessions (provider_session_id, thread_id, provider, status, updated_at, payload_json) VALUES
 ('ps5',NULL,'x','running','x','{}');
INSERT INTO orchestration_v2_projection_provider_session_bindings (provider_session_id, thread_id) VALUES ('ps5','pa'),('ps5','pb');"#;

    fn seeded() -> Connection {
        let connection = Connection::open_in_memory().expect("open in-memory database");
        connection.execute_batch(SCHEMA_SQL).expect("create schema");
        connection.execute_batch(ROWS_SQL).expect("insert rows");
        connection
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn recovery_kind_names_match_the_ts_names() {
        assert_eq!(RecoveryKind::QueuedRuns.as_str(), "queued-runs");
        assert_eq!(RecoveryKind::UnreadSteers.as_str(), "unread-steers");
        assert_eq!(
            RecoveryKind::DelegatedCompletions.as_str(),
            "delegated-completions"
        );
        assert_eq!(RecoveryKind::SubagentResults.as_str(), "subagent-results");
        assert_eq!(
            RecoveryKind::RestartContinuations.as_str(),
            "restart-continuations"
        );
        assert_eq!(RecoveryKind::Runtime.as_str(), "runtime");
    }

    #[test]
    fn queued_runs_are_ordered_by_update_time_and_skip_held_and_deleted_threads() {
        let connection = seeded();
        assert_eq!(
            get_recovery_thread_ids(&connection, RecoveryKind::QueuedRuns, None, None),
            Some(strings(&["q2", "ch2", "q1", "bad"]))
        );
    }

    #[test]
    fn queued_runs_honor_include_filters() {
        let connection = seeded();
        let include = strings(&["p1"]);
        assert_eq!(
            get_recovery_thread_ids(&connection, RecoveryKind::QueuedRuns, Some(&include), None),
            Some(strings(&["q2", "ch2", "q1", "bad"]))
        );
        assert_eq!(
            get_recovery_thread_ids(&connection, RecoveryKind::QueuedRuns, Some(&[]), None),
            Some(Vec::new())
        );
    }

    #[test]
    fn unread_steers_are_pending_steers_on_finished_runs() {
        let connection = seeded();
        assert_eq!(
            get_recovery_thread_ids(&connection, RecoveryKind::UnreadSteers, None, None),
            Some(strings(&["s1"]))
        );
    }

    #[test]
    fn delegated_completions_need_an_object_delivery() {
        let connection = seeded();
        assert_eq!(
            get_recovery_thread_ids(&connection, RecoveryKind::DelegatedCompletions, None, None),
            Some(strings(&["dc"]))
        );
    }

    #[test]
    fn subagent_results_include_unreported_app_owned_and_unheld_children() {
        let connection = seeded();
        assert_eq!(
            get_recovery_thread_ids(&connection, RecoveryKind::SubagentResults, None, None),
            Some(strings(&["ch1", "ch2"]))
        );
    }

    #[test]
    fn subagent_results_guard_damaged_rows_and_recover_other_delegated_tasks() {
        let connection = seeded();
        connection
            .execute_batch(
                "UPDATE orchestration_v2_projection_runs
                   SET payload_json = 'not json' WHERE run_id = 'r-ch1';",
            )
            .expect("damage run row");
        assert_eq!(
            get_recovery_thread_ids(&connection, RecoveryKind::SubagentResults, None, None),
            Some(strings(&["ch1", "ch2"]))
        );
    }

    #[test]
    fn a_missing_table_returns_none() {
        let connection = seeded();
        connection
            .execute_batch("DROP TABLE orchestration_v2_projection_subagents;")
            .expect("drop subagents table");
        assert_eq!(
            get_recovery_thread_ids(&connection, RecoveryKind::SubagentResults, None, None),
            None
        );
    }

    #[test]
    fn restart_continuations_need_live_work_or_a_starting_continuation() {
        let connection = seeded();
        assert_eq!(
            get_recovery_thread_ids(&connection, RecoveryKind::RestartContinuations, None, None),
            Some(strings(&["ses", "rs", "pa"]))
        );
    }

    #[test]
    fn runtime_lists_every_live_thread() {
        let connection = seeded();
        assert_eq!(
            get_recovery_thread_ids(&connection, RecoveryKind::Runtime, None, None),
            Some(strings(&[
                "q2", "q3", "s1", "q1", "ses", "ses2", "rs", "rq", "ob", "it", "nd", "bad", "pa",
                "po", "nat", "kid",
            ]))
        );
    }

    #[test]
    fn runtime_honors_include_and_exclude() {
        let connection = seeded();
        let exclude = strings(&["p2"]);
        assert_eq!(
            get_recovery_thread_ids(&connection, RecoveryKind::Runtime, None, Some(&exclude)),
            Some(strings(&[
                "q2", "s1", "q1", "ob", "it", "nd", "bad", "pa", "nat",
            ]))
        );
        assert_eq!(
            get_recovery_thread_ids(&connection, RecoveryKind::Runtime, Some(&[]), None),
            Some(Vec::new())
        );
        let include = strings(&["p1", "p2"]);
        let exclude = strings(&["p1"]);
        assert_eq!(
            get_recovery_thread_ids(
                &connection,
                RecoveryKind::Runtime,
                Some(&include),
                Some(&exclude)
            ),
            Some(strings(&["q3", "ses", "ses2", "rs", "rq", "po", "kid"]))
        );
    }

    #[test]
    fn runtime_requires_the_live_nodes_index() {
        let connection = seeded();
        connection
            .execute_batch("DROP INDEX orchestration_v2_projection_nodes_live_idx;")
            .expect("drop live nodes index");
        assert_eq!(
            get_recovery_thread_ids(&connection, RecoveryKind::Runtime, None, None),
            None
        );
    }
}
