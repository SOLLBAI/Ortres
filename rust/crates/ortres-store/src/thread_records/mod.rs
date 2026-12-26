#![allow(dead_code)]

//! `getThreadRecords` of `apps/server/src/orchestration-v2/ProjectionStore.ts`: the collections of
//! one thread a command names, narrowed by a [`ProjectionRecordFilter`]. This is
//! `readCanonicalProjection` without a window; `thread_projection_window` reads with one.
//!
//! These reads run on every command, so the statements keep Node's index hints and its unary `+`,
//! which keeps SQLite off an index.
//!
//! Nothing calls this in production: Node still owns the tables.

mod command_reads;
pub mod deletion;
pub mod providers;
pub mod records;
pub mod rewind;
#[cfg(test)]
pub(crate) mod test_fixture;

use rusqlite::types::Value as Column;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use serde_json::Value;

use crate::control_reads::{ControlReadError, control_read_error, decode_rows, decode_thread_row};
use crate::projection_run_payloads::{
    ProjectionPayload, decode_message_payload, decode_node_payload, decode_plan_payload,
    decode_run_attempt_payload, decode_run_payload, decode_subagent_payload,
};
pub use command_reads::{is_shown_user_message_item, run_ran_after};

/// `ProjectionRecordField`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectionRecordField {
    Runs,
    Attempts,
    Nodes,
    Subagents,
    ProviderSessions,
    ProviderThreads,
    ProviderTurns,
    RuntimeRequests,
    Messages,
    Plans,
    TurnItems,
    CheckpointScopes,
    Checkpoints,
    ContextHandoffs,
    ContextTransfers,
}

/// `omitSettledSubagents`: skips ended subagents whose completion was acknowledged, delivered or
/// disposed, unless their run is active.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OmitSettledSubagents {
    All,
    Except(Vec<String>),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SinceLastCompaction {
    pub keep_run_ids: Vec<String>,
    /// Keeps the run that already holds this message, for a message that is sent again.
    pub keep_message_id: String,
}

/// `ProjectionRecordFilter`. `None` does not filter; an empty list matches nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectionRecordFilter {
    pub provider_thread_ids: Option<Vec<String>>,
    pub provider_turn_ids: Option<Vec<String>>,
    pub provider_turn_attempt_ids: Option<Vec<String>>,
    pub attempt_ids: Option<Vec<String>>,
    pub message_roles: Option<Vec<String>>,
    pub monitor_notifications_only: bool,
    /// User messages that are monitor notifications or delegated-completion wakes, through their
    /// partial index.
    pub delegated_task_messages_only: bool,
    pub turn_item_run_id: Option<String>,
    pub message_ids: Option<Vec<String>>,
    pub message_run_ids: Option<Vec<String>>,
    pub turn_item_run_ids: Option<Vec<Option<String>>>,
    pub turn_item_node_ids: Option<Vec<String>>,
    pub run_ids: Option<Vec<String>>,
    /// Without `include_latest_run`, reads through a status index and sorts the matches, so keep it
    /// to statuses few runs hold.
    pub run_statuses: Option<Vec<String>>,
    /// Keeps the thread's highest-ordinal run even when `run_statuses` excludes it.
    pub include_latest_run: bool,
    /// The thread's N highest-ordinal runs, plus any run `run_statuses` matches. Ignores
    /// `include_latest_run`.
    pub latest_run_limit: Option<u32>,
    /// Keeps the run `latestExecutedRun` picks even when `run_statuses` excludes it. Ignores
    /// `include_latest_run`.
    pub include_latest_executed_run: bool,
    pub provider_turn_thread_ids: Option<Vec<String>>,
    /// Only the provider turn whose token usage was updated last.
    pub latest_provider_turn_usage_only: bool,
    pub runtime_request_statuses: Option<Vec<String>>,
    pub context_transfer_statuses: Option<Vec<String>>,
    pub subagent_ids: Option<Vec<String>>,
    pub subagent_run_ids: Option<Vec<String>>,
    pub subagent_child_thread_ids: Option<Vec<String>>,
    pub node_ids: Option<Vec<String>>,
    pub turn_item_request_ids: Option<Vec<String>>,
    pub turn_item_types: Option<Vec<String>>,
    pub turn_item_statuses: Option<Vec<String>>,
    pub omit_settled_leaf_nodes: bool,
    pub omit_settled_subagents: Option<OmitSettledSubagents>,
    /// Also skips the provider thread of each subagent that [`OmitSettledSubagents::All`] skips,
    /// and with `omit_settled_leaf_nodes` its node. A provider thread that shares a provider
    /// session with the thread stays.
    pub omit_settled_subagent_records: bool,
    /// For a compacted thread, reads attempts, nodes, messages and provider turns of the recent
    /// runs and the runs named here. Runs stay whole.
    pub since_last_compaction: Option<SinceLastCompaction>,
}

impl ProjectionRecordFilter {
    /// `PROMPT_NARROWING_BLOCKING_FILTERS`: whether a run or turn-item filter is set.
    fn blocks_prompt_narrowing(&self) -> bool {
        self.run_ids.is_some()
            || self.run_statuses.is_some()
            || self.latest_run_limit.is_some()
            || self.turn_item_run_id.is_some()
            || self.turn_item_run_ids.is_some()
            || self.turn_item_node_ids.is_some()
            || self.turn_item_request_ids.is_some()
            || self.turn_item_statuses.is_some()
    }
}

/// `matchesNothing`. Empty filters still scan SQLite rows, so their reads are skipped.
pub(crate) fn matches_nothing(filters: &[&Option<Vec<String>>]) -> bool {
    filters
        .iter()
        .any(|ids| ids.as_ref().is_some_and(Vec::is_empty))
}

/// `threadColumn`. An id filter reads by primary key. `+` keeps SQLite off the thread index, which
/// walks every row of the thread to find the few ids.
pub(crate) fn thread_column(by_id: bool, column: &str) -> String {
    format!("{}{column}", if by_id { "+" } else { "" })
}

/// A statement whose `?1` is the thread id.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RecordQuery {
    pub(crate) sql: String,
    pub(crate) params: Vec<Column>,
}

impl RecordQuery {
    pub(crate) fn new(thread_id: &str) -> Self {
        Self {
            sql: String::new(),
            params: vec![Column::Text(thread_id.to_owned())],
        }
    }

    pub(crate) fn bind(&mut self, value: impl Into<Column>) -> String {
        self.params.push(value.into());
        format!("?{}", self.params.len())
    }

    /// `(SELECT value FROM json_each(<ids>))`.
    pub(crate) fn list(&mut self, ids: &[String]) -> String {
        let ids = self.bind(Value::from(ids.to_vec()).to_string());
        format!("(SELECT value FROM json_each({ids}))")
    }

    /// `AND <column> IN <ids>` when the filter is set.
    pub(crate) fn and_in(&mut self, column: &str, ids: &Option<Vec<String>>) -> String {
        ids.as_ref().map_or_else(String::new, |ids| {
            format!("AND {column} IN {}", self.list(ids))
        })
    }

    pub(crate) fn with_sql(mut self, sql: String) -> Self {
        self.sql = sql;
        self
    }
}

/// `CONVERSATION_INDEX_EXCLUDED_TYPES`.
const CONVERSATION_INDEX_EXCLUDED_TYPES: &str = "('command_execution', 'reasoning', 'file_change', 'file_search', 'web_search', 'dynamic_tool')";

/// `DELEGATED_TASK_MESSAGE_CONDITION` (`delegatedTaskMessage.ts`), the text of a partial index.
const DELEGATED_TASK_MESSAGE_CONDITION: &str = "role = 'user' AND json_valid(payload_json) AND (
  json_extract(payload_json, '$.notification.source.kind') = 'monitor'
  OR json_extract(payload_json, '$.delegatedCompletion') IS NOT NULL
)";

/// `settledSubagent`: an ended task whose completion was acknowledged, delivered or disposed,
/// outside an active run.
fn settled_subagent(row: &str) -> String {
    format!(
        "(
      {row}.status IN ('completed', 'failed', 'cancelled', 'interrupted')
      AND COALESCE({row}.completion_delivery_state, '') IN ('acknowledged', 'delivered', 'disposed')
      AND NOT EXISTS (
        SELECT 1 FROM orchestration_v2_projection_runs AS run
          INDEXED BY orchestration_v2_projection_runs_run_status_idx
        WHERE run.run_id = {row}.run_id
          AND run.status IN ('preparing', 'queued', 'starting', 'running', 'waiting')
      )
    )"
    )
}

/// `unsettledSubagentRowids`. The settled index holds every column the check reads, so the settled
/// tasks are dropped there and their rows, each with a full prompt, stay unread.
pub(crate) fn unsettled_subagent_rowids() -> String {
    format!(
        "SELECT candidate.rowid
      FROM orchestration_v2_projection_subagents AS candidate
        INDEXED BY orchestration_v2_projection_subagents_settled_idx
      WHERE candidate.thread_id = ?1
        AND NOT {}",
        settled_subagent("candidate")
    )
}

/// `runIdsSinceLastCompaction`: the ids of the runs whose records a new message reads. `None` when
/// nothing was compacted.
fn run_ids_since_last_compaction(
    connection: &Connection,
    thread_id: &str,
    keep: &SinceLastCompaction,
) -> rusqlite::Result<Option<Vec<String>>> {
    // A held queue can run out of ordinal order, so a run that ended after the compaction's run was
    // requested is recent too.
    let mut statement = connection.prepare_cached(&format!(
        "WITH compaction AS (
            SELECT run.ordinal, run.requested_at
            FROM orchestration_v2_projection_turn_items AS item
              INDEXED BY orchestration_v2_projection_turn_items_conversation_idx
            INNER JOIN orchestration_v2_projection_runs AS run ON run.run_id = item.run_id
            WHERE item.thread_id = ?1
              AND item.type = 'compaction' AND item.status = 'completed'
              AND item.type NOT IN {CONVERSATION_INDEX_EXCLUDED_TYPES}
              AND run.status <> 'rolled_back'
            ORDER BY item.ordinal DESC
            LIMIT 1
          )
          SELECT run.run_id
          FROM compaction
          INNER JOIN orchestration_v2_projection_runs AS run ON run.thread_id = ?1
          WHERE run.ordinal >= compaction.ordinal
            OR run.completed_at IS NULL
            OR run.completed_at >= compaction.requested_at
            OR run.status IN ('queued', 'preparing', 'starting', 'running', 'waiting')
          UNION
          SELECT message.run_id
          FROM compaction
          INNER JOIN orchestration_v2_projection_messages AS message
            ON message.message_id = ?2
          WHERE message.thread_id = ?1 AND message.run_id IS NOT NULL"
    ))?;
    let mut recent = statement
        .query_map(params![thread_id, keep.keep_message_id], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    // The compaction's own run is always recent, so no rows means no compaction.
    if recent.is_empty() {
        return Ok(None);
    }
    recent.extend(keep.keep_run_ids.iter().cloned());
    Ok(Some(recent))
}

/// One `getThreadRecords` call: the thread's row, and what narrows every collection.
pub(crate) struct RecordsRead<'a> {
    pub(crate) connection: &'a Connection,
    pub(crate) thread_id: &'a str,
    pub(crate) fields: &'a [ProjectionRecordField],
    pub(crate) filter: &'a ProjectionRecordFilter,
    pub(crate) thread: Value,
    recent_run_ids: Option<Vec<String>>,
}

impl<'a> RecordsRead<'a> {
    /// The caller holds the read transaction, so every collection sees the same database state.
    pub(crate) fn open(
        connection: &'a Connection,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        filter: &'a ProjectionRecordFilter,
    ) -> Result<Self, ControlReadError> {
        let row = connection
            .prepare_cached(
                "SELECT payload_json
          FROM orchestration_v2_projection_threads
          WHERE thread_id = ?1
          LIMIT 1",
            )
            .and_then(|mut statement| {
                statement
                    .query_row([thread_id], |row| row.get::<_, String>(0))
                    .optional()
            })
            .map_err(control_read_error(thread_id))?;
        let thread = decode_rows(thread_id, row.as_slice(), decode_thread_row)?
            .pop()
            .ok_or_else(|| ControlReadError::thread_not_found(thread_id))?;
        let recent_run_ids = match &filter.since_last_compaction {
            Some(keep) => run_ids_since_last_compaction(connection, thread_id, keep)
                .map_err(control_read_error(thread_id))?,
            None => None,
        };
        Ok(Self {
            connection,
            thread_id,
            fields,
            filter,
            thread,
            recent_run_ids,
        })
    }

    pub(crate) fn reads(&self, field: ProjectionRecordField) -> bool {
        self.fields.contains(&field)
    }

    /// `promptRuns`: the runs whose prompts are read in place of the filtered turn items. Only an
    /// unfiltered read with runs narrows them.
    pub(crate) fn prompt_run_ids(&self) -> Option<&[String]> {
        (self.reads(ProjectionRecordField::Runs) && !self.filter.blocks_prompt_narrowing())
            .then_some(self.recent_run_ids.as_deref())
            .flatten()
    }

    pub(crate) fn is_narrowed_to_recent_runs(&self) -> bool {
        self.recent_run_ids.is_some()
    }

    /// `inRecentRuns`.
    pub(crate) fn in_recent_runs(&self, query: &mut RecordQuery, column: &str) -> String {
        query.and_in(column, &self.recent_run_ids)
    }

    /// `recentRunIndex`. Without the hint SQLite reads every row of the thread to find the recent
    /// runs' rows.
    fn recent_run_index(&self, index: &str) -> String {
        if self.is_narrowed_to_recent_runs() {
            format!("INDEXED BY orchestration_v2_projection_{index}")
        } else {
            String::new()
        }
    }

    /// Runs a statement and decodes its `payload_json` rows. No statement gives no rows.
    pub(crate) fn rows(
        &self,
        query: Option<RecordQuery>,
        decode: fn(&str) -> ProjectionPayload,
    ) -> Result<Vec<Value>, ControlReadError> {
        let Some(query) = query else {
            return Ok(Vec::new());
        };
        let rows = self
            .connection
            .prepare_cached(&query.sql)
            .and_then(|mut statement| {
                statement
                    .query_map(params_from_iter(&query.params), |row| row.get(0))?
                    .collect::<rusqlite::Result<Vec<String>>>()
            })
            .map_err(control_read_error(self.thread_id))?;
        decode_rows(self.thread_id, &rows, decode)
    }

    fn runs_query(&self) -> Option<RecordQuery> {
        let filter = self.filter;
        if !self.reads(ProjectionRecordField::Runs)
            || matches_nothing(&[&filter.run_ids])
            || (matches_nothing(&[&filter.run_statuses])
                && !filter.include_latest_run
                && !filter.include_latest_executed_run
                && filter.latest_run_limit.is_none())
        {
            return None;
        }
        let mut query = RecordQuery::new(self.thread_id);
        let column = thread_column(
            filter.latest_run_limit.is_some()
                || filter.include_latest_executed_run
                || filter.run_ids.is_some(),
            "thread_id",
        );
        let ids = query.and_in("run_id", &filter.run_ids);
        let matches = match (filter.latest_run_limit, &filter.run_statuses) {
            (Some(limit), statuses) => {
                let limit = query.bind(i64::from(limit));
                let statuses = statuses.as_ref().map_or_else(String::new, |statuses| {
                    format!(
                        "UNION
                      SELECT run_id FROM orchestration_v2_projection_runs
                      WHERE thread_id = ?1
                        AND status IN {}",
                        query.list(statuses)
                    )
                });
                format!(
                    "AND run_id IN (
                      SELECT run_id FROM (
                        SELECT run_id FROM orchestration_v2_projection_runs
                        WHERE thread_id = ?1
                        ORDER BY ordinal DESC
                        LIMIT {limit}
                      )
                      {statuses}
                    )
                    ORDER BY ordinal ASC"
                )
            }
            (None, None) => "ORDER BY ordinal ASC".to_owned(),
            // latestExecutedRun: the run that ended last (runRanAfter).
            (None, Some(statuses)) if filter.include_latest_executed_run => format!(
                "AND run_id IN (
                      SELECT run_id FROM orchestration_v2_projection_runs
                      WHERE thread_id = ?1
                        AND status IN {}
                      UNION
                      SELECT run_id FROM (
                        SELECT run_id FROM orchestration_v2_projection_runs
                        WHERE thread_id = ?1
                          AND status <> 'queued'
                          AND NOT (
                            status = 'cancelled'
                            AND json_extract(payload_json, '$.startedAt') IS NULL
                          )
                        ORDER BY completed_at IS NULL DESC, completed_at DESC, ordinal DESC,
                          run_id DESC
                        LIMIT 1
                      )
                    )
                    ORDER BY ordinal ASC",
                query.list(statuses)
            ),
            (None, Some(statuses)) if filter.include_latest_run => format!(
                "AND (status IN {}
                    OR run_id = (
                      SELECT run_id FROM orchestration_v2_projection_runs
                      WHERE thread_id = ?1
                        AND (status <> 'cancelled' OR json_extract(payload_json, '$.startedAt') IS NOT NULL)
                      ORDER BY ordinal DESC
                      LIMIT 1
                    ))
                    ORDER BY ordinal ASC",
                query.list(statuses)
            ),
            // `+ordinal` stops SQLite from walking every run in the (thread_id, ordinal) index to
            // skip a sort; a status index reads only matching runs.
            (None, Some(statuses)) => format!(
                "AND status IN {}
                    ORDER BY +ordinal ASC",
                query.list(statuses)
            ),
        };
        Some(query.with_sql(format!(
            "SELECT payload_json
            FROM orchestration_v2_projection_runs
            WHERE {column} = ?1
              {ids}
              {matches}"
        )))
    }

    fn attempts_query(&self) -> Option<RecordQuery> {
        let ids = &self.filter.attempt_ids;
        if !self.reads(ProjectionRecordField::Attempts) || matches_nothing(&[ids]) {
            return None;
        }
        let mut query = RecordQuery::new(self.thread_id);
        let column = thread_column(ids.is_some(), "thread_id");
        let ids = query.and_in("attempt_id", ids);
        let recent = self.in_recent_runs(&mut query, "run_id");
        Some(query.with_sql(format!(
            "SELECT payload_json
            FROM orchestration_v2_projection_run_attempts
            WHERE {column} = ?1
              {ids}
              {recent}
            ORDER BY run_id ASC, attempt_ordinal ASC"
        )))
    }

    fn nodes_query(&self) -> Option<RecordQuery> {
        let filter = self.filter;
        if !self.reads(ProjectionRecordField::Nodes) || matches_nothing(&[&filter.node_ids]) {
            return None;
        }
        let mut query = RecordQuery::new(self.thread_id);
        let matches = if filter.omit_settled_leaf_nodes {
            // A subagent's node shares its id. Both indexes hold every column read here, so no
            // settled subagent or node row is fetched.
            let settled_subagents = if filter.omit_settled_subagent_records {
                format!(
                    "EXCEPT
                    SELECT settled_node.rowid
                    FROM orchestration_v2_projection_subagents AS settled
                      INDEXED BY orchestration_v2_projection_subagents_thread_idx
                    CROSS JOIN orchestration_v2_projection_nodes AS settled_node
                      ON settled_node.node_id = settled.subagent_id
                    WHERE settled.thread_id = ?1
                      AND settled.rowid NOT IN ({})",
                    unsettled_subagent_rowids()
                )
            } else {
                String::new()
            };
            // Seeks the kept nodes. One filter over the thread reads every settled leaf to drop
            // it. The first predicate must match migration 083's index expression.
            format!(
                "node.rowid IN (
                    SELECT rowid FROM orchestration_v2_projection_nodes
                      {index}
                    WHERE thread_id = ?1
                      AND (kind IN ('tool_call', 'assistant_message', 'reasoning')
                        AND status IN ('completed', 'interrupted', 'failed', 'cancelled', 'rolled_back')
                        AND run_id IS NOT NULL) = 0
                      {recent}
                    {settled_subagents}
                    UNION ALL
                    SELECT rowid FROM orchestration_v2_projection_nodes
                    WHERE thread_id = ?1
                      AND run_id IN (
                        SELECT run_id FROM orchestration_v2_projection_runs
                        WHERE thread_id = ?1
                          AND status IN ('preparing', 'queued', 'starting', 'running', 'waiting')
                      )
                      AND kind IN ('tool_call', 'assistant_message', 'reasoning')
                      AND status IN ('completed', 'interrupted', 'failed', 'cancelled', 'rolled_back')
                  )",
                index = self.recent_run_index("nodes_thread_run_idx"),
                recent = self.in_recent_runs(&mut query, "run_id"),
            )
        } else {
            format!(
                "{} = ?1
                    {}",
                thread_column(filter.node_ids.is_some(), "node.thread_id"),
                self.in_recent_runs(&mut query, "node.run_id")
            )
        };
        let ids = query.and_in("node.node_id", &filter.node_ids);
        Some(query.with_sql(format!(
            "SELECT payload_json
            FROM orchestration_v2_projection_nodes AS node
            WHERE {matches}
              {ids}
            ORDER BY COALESCE(node.started_at, ''), node.node_id ASC"
        )))
    }

    fn subagents_query(&self) -> Option<RecordQuery> {
        let filter = self.filter;
        if !self.reads(ProjectionRecordField::Subagents)
            || matches_nothing(&[
                &filter.subagent_ids,
                &filter.subagent_run_ids,
                &filter.subagent_child_thread_ids,
            ])
        {
            return None;
        }
        let mut query = RecordQuery::new(self.thread_id);
        let column = thread_column(
            filter.subagent_ids.is_some() || filter.subagent_child_thread_ids.is_some(),
            "thread_id",
        );
        let ids = query.and_in("subagent_id", &filter.subagent_ids);
        let child_threads = query.and_in("child_thread_id", &filter.subagent_child_thread_ids);
        let runs = query.and_in("run_id", &filter.subagent_run_ids);
        let settled = match &filter.omit_settled_subagents {
            None => String::new(),
            Some(OmitSettledSubagents::All) => {
                format!("AND subagent.rowid IN ({})", unsettled_subagent_rowids())
            }
            Some(OmitSettledSubagents::Except(ids)) => format!(
                "AND (
                      subagent_id IN {}
                      OR NOT {}
                    )",
                query.list(ids),
                settled_subagent("subagent")
            ),
        };
        Some(query.with_sql(format!(
            "SELECT payload_json
            FROM orchestration_v2_projection_subagents AS subagent
            WHERE {column} = ?1
              {ids}
              {child_threads}
              {runs}
              {settled}
            ORDER BY COALESCE(started_at, ''), subagent_id ASC"
        )))
    }

    fn messages_query(&self) -> Option<RecordQuery> {
        let filter = self.filter;
        if !self.reads(ProjectionRecordField::Messages)
            || matches_nothing(&[
                &filter.message_ids,
                &filter.message_roles,
                &filter.message_run_ids,
            ])
        {
            return None;
        }
        let mut query = RecordQuery::new(self.thread_id);
        let index = self.recent_run_index("messages_run_idx");
        let column = thread_column(
            !self.is_narrowed_to_recent_runs() && filter.message_ids.is_some(),
            "thread_id",
        );
        let recent = self.in_recent_runs(&mut query, "run_id");
        let ids = query.and_in("message_id", &filter.message_ids);
        let roles = query.and_in("role", &filter.message_roles);
        let monitors = if filter.monitor_notifications_only {
            "AND json_extract(payload_json, '$.notification.source.kind') = 'monitor'"
        } else {
            ""
        };
        let delegated_tasks = if filter.delegated_task_messages_only {
            format!("AND {DELEGATED_TASK_MESSAGE_CONDITION}")
        } else {
            String::new()
        };
        let runs = query.and_in("run_id", &filter.message_run_ids);
        Some(query.with_sql(format!(
            "SELECT payload_json FROM orchestration_v2_projection_messages
                {index}
                WHERE {column} = ?1
                  {recent}
                  {ids}
                  {roles}
                  {monitors}
                  {delegated_tasks}
                  {runs}
                ORDER BY created_at ASC, message_id ASC"
        )))
    }

    fn plans_query(&self) -> Option<RecordQuery> {
        self.reads(ProjectionRecordField::Plans).then(|| {
            RecordQuery::new(self.thread_id).with_sql(
                "SELECT payload_json FROM orchestration_v2_projection_plans
                WHERE thread_id = ?1 ORDER BY plan_id ASC"
                    .to_owned(),
            )
        })
    }

    pub(crate) fn run_records(&self) -> Result<RunRecords, ControlReadError> {
        Ok(RunRecords {
            runs: self.rows(self.runs_query(), decode_run_payload)?,
            attempts: self.rows(self.attempts_query(), decode_run_attempt_payload)?,
            nodes: self.rows(self.nodes_query(), decode_node_payload)?,
            subagents: self.rows(self.subagents_query(), decode_subagent_payload)?,
            messages: self.rows(self.messages_query(), decode_message_payload)?,
            plans: self.rows(self.plans_query(), decode_plan_payload)?,
        })
    }
}

/// The run-side collections. One that was not asked for is empty.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct RunRecords {
    pub(crate) runs: Vec<Value>,
    pub(crate) attempts: Vec<Value>,
    pub(crate) nodes: Vec<Value>,
    pub(crate) subagents: Vec<Value>,
    /// By `createdAt`, then id. `getThreadRecords` orders them by their turn items afterwards.
    pub(crate) messages: Vec<Value>,
    pub(crate) plans: Vec<Value>,
}

#[cfg(test)]
mod tests;
