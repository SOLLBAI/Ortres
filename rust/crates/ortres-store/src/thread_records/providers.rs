//! The provider, request, checkpoint and context collections of `getThreadRecords`
//! (`apps/server/src/orchestration-v2/ProjectionStore.ts`).

use serde_json::Value;

use super::{
    ProjectionRecordField, RecordQuery, RecordsRead, matches_nothing, thread_column,
    unsettled_subagent_rowids,
};
use crate::control_reads::ControlReadError;
use crate::projection_provider_payloads::{
    decode_checkpoint_payload, decode_checkpoint_scope_payload, decode_context_handoff_payload,
    decode_context_transfer_payload, decode_provider_session_payload,
    decode_provider_thread_payload, decode_provider_turn_payload, decode_runtime_request_payload,
};

/// `nodesOwningProviderThreads`. Starts from the few owned provider threads; a thread can have a
/// large settled node history.
pub(crate) const NODES_OWNING_PROVIDER_THREADS: &str = "SELECT owner.node_id
      FROM orchestration_v2_projection_provider_threads AS owned
        INDEXED BY orchestration_v2_projection_provider_threads_owner_idx
      CROSS JOIN orchestration_v2_projection_nodes AS owner
        ON owner.node_id = owned.owner_node_id
      WHERE owned.owner_node_id IS NOT NULL AND owner.thread_id = ?1";

const PROVIDER_SESSIONS_SQL: &str = "SELECT sessions.payload_json
            FROM orchestration_v2_projection_provider_sessions AS sessions
            INNER JOIN orchestration_v2_projection_provider_session_bindings AS bindings
              ON bindings.provider_session_id = sessions.provider_session_id
            WHERE bindings.thread_id = ?1
            ORDER BY sessions.updated_at ASC, sessions.provider_session_id ASC";

const CHECKPOINT_SCOPES_SQL: &str = "SELECT payload_json
            FROM orchestration_v2_projection_checkpoint_scopes
            WHERE thread_id = ?1
            ORDER BY ordinal_within_parent ASC, scope_id ASC";

const CHECKPOINTS_SQL: &str = "SELECT payload_json
            FROM orchestration_v2_projection_checkpoints
            WHERE thread_id = ?1
            ORDER BY scope_id ASC, ordinal_within_scope ASC";

const CONTEXT_HANDOFFS_SQL: &str =
    "SELECT payload_json FROM orchestration_v2_projection_context_handoffs
                WHERE thread_id = ?1 ORDER BY rowid ASC";

/// The provider-side collections. One that was not asked for is empty.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct ProviderRecords {
    pub(crate) provider_sessions: Vec<Value>,
    pub(crate) provider_threads: Vec<Value>,
    pub(crate) provider_turns: Vec<Value>,
    pub(crate) runtime_requests: Vec<Value>,
    pub(crate) checkpoint_scopes: Vec<Value>,
    pub(crate) checkpoints: Vec<Value>,
    pub(crate) context_handoffs: Vec<Value>,
    pub(crate) context_transfers: Vec<Value>,
}

impl RecordsRead<'_> {
    fn unfiltered_query(&self, field: ProjectionRecordField, sql: &str) -> Option<RecordQuery> {
        self.reads(field)
            .then(|| RecordQuery::new(self.thread_id).with_sql(sql.to_owned()))
    }

    fn provider_threads_query(&self) -> Option<RecordQuery> {
        let ids = &self.filter.provider_thread_ids;
        if !self.reads(ProjectionRecordField::ProviderThreads) || matches_nothing(&[ids]) {
            return None;
        }
        let mut query = RecordQuery::new(self.thread_id);
        let matches = if self.filter.omit_settled_subagent_records {
            // A dispatcher's settled tasks' provider threads belong to the child threads; only a
            // session this thread also uses is probed when it detaches. Most rows lack an owner or
            // session, so ANALYZE rates those indexes as matching every row and SQLite scans for an
            // OR of them; each union branch seeks instead.
            format!(
                "rowid IN (
              SELECT rowid FROM orchestration_v2_projection_provider_threads
              WHERE thread_id = ?1
              UNION
              SELECT rowid FROM orchestration_v2_projection_provider_threads
                INDEXED BY orchestration_v2_projection_provider_threads_owner_idx
              WHERE owner_node_id IN ({NODES_OWNING_PROVIDER_THREADS})
              UNION
              SELECT rowid FROM orchestration_v2_projection_provider_threads
              WHERE provider_thread_id IN (
                SELECT provider_thread_id
                FROM orchestration_v2_projection_subagents
                WHERE rowid IN ({})
                  AND provider_thread_id IS NOT NULL
              )
              UNION
              SELECT rowid FROM orchestration_v2_projection_provider_threads AS shared
                INDEXED BY orchestration_v2_projection_provider_threads_session_idx
              WHERE provider_session_id IN (
                  SELECT provider_session_id
                  FROM orchestration_v2_projection_provider_session_bindings
                  WHERE thread_id = ?1
                )
                AND EXISTS (
                  SELECT 1 FROM orchestration_v2_projection_subagents AS owner
                  WHERE owner.provider_thread_id = shared.provider_thread_id
                    AND owner.thread_id = ?1
                )
            )",
                unsettled_subagent_rowids()
            )
        } else {
            format!(
                "(thread_id = ?1
               OR owner_node_id IN ({NODES_OWNING_PROVIDER_THREADS})
               OR provider_thread_id IN (
                 SELECT provider_thread_id
                 FROM orchestration_v2_projection_subagents
                 WHERE thread_id = ?1
                   AND provider_thread_id IS NOT NULL
               ))"
            )
        };
        let ids = query.and_in("provider_thread_id", ids);
        Some(query.with_sql(format!(
            "SELECT payload_json
            FROM orchestration_v2_projection_provider_threads
            WHERE {matches}
              {ids}
            ORDER BY COALESCE(first_run_ordinal, 0), provider_thread_id ASC"
        )))
    }

    fn provider_turns_query(&self) -> Option<RecordQuery> {
        let filter = self.filter;
        if !self.reads(ProjectionRecordField::ProviderTurns)
            || matches_nothing(&[
                &filter.provider_turn_ids,
                &filter.provider_turn_attempt_ids,
                &filter.provider_turn_thread_ids,
            ])
        {
            return None;
        }
        let mut query = RecordQuery::new(self.thread_id);
        let column = thread_column(
            filter.provider_turn_ids.is_some() || filter.provider_turn_attempt_ids.is_some(),
            "thread_id",
        );
        let ids = query.and_in("provider_turn_id", &filter.provider_turn_ids);
        let recent = if self.is_narrowed_to_recent_runs() {
            format!(
                "AND run_attempt_id IN (
                      SELECT attempt_id FROM orchestration_v2_projection_run_attempts
                      WHERE thread_id = ?1 {})",
                self.in_recent_runs(&mut query, "run_id")
            )
        } else {
            String::new()
        };
        let attempts = query.and_in("run_attempt_id", &filter.provider_turn_attempt_ids);
        let provider_threads = query.and_in("provider_thread_id", &filter.provider_turn_thread_ids);
        let order = if filter.latest_provider_turn_usage_only {
            "AND json_extract(payload_json, '$.tokenUsage') IS NOT NULL
            ORDER BY julianday(json_extract(payload_json, '$.tokenUsage.updatedAt')) DESC,
              provider_thread_id ASC, ordinal ASC
            LIMIT 1"
        } else {
            "ORDER BY provider_thread_id ASC, ordinal ASC"
        };
        Some(query.with_sql(format!(
            "SELECT payload_json
            FROM orchestration_v2_projection_provider_turns
            WHERE {column} = ?1
              {ids}
              {recent}
              {attempts}
              {provider_threads}
              {order}"
        )))
    }

    fn runtime_requests_query(&self) -> Option<RecordQuery> {
        let statuses = &self.filter.runtime_request_statuses;
        if !self.reads(ProjectionRecordField::RuntimeRequests) || matches_nothing(&[statuses]) {
            return None;
        }
        let mut query = RecordQuery::new(self.thread_id);
        let statuses = query.and_in("status", statuses);
        Some(query.with_sql(format!(
            "SELECT payload_json
            FROM orchestration_v2_projection_runtime_requests
            WHERE thread_id = ?1
              {statuses}
            ORDER BY created_at ASC, runtime_request_id ASC"
        )))
    }

    fn context_transfers_query(&self) -> Option<RecordQuery> {
        let statuses = &self.filter.context_transfer_statuses;
        if !self.reads(ProjectionRecordField::ContextTransfers) || matches_nothing(&[statuses]) {
            return None;
        }
        let mut query = RecordQuery::new(self.thread_id);
        let matches = match statuses {
            None => "(source_thread_id = ?1 OR target_thread_id = ?1)".to_owned(),
            // Each side seeks its (thread, status) index. One OR over both sides checks the status
            // on every row the thread ever sent or received.
            Some(statuses) => {
                let statuses = query.list(statuses);
                format!(
                    "rowid IN (
                    SELECT rowid FROM orchestration_v2_projection_context_transfers
                    WHERE source_thread_id = ?1
                      AND status IN {statuses}
                    UNION
                    SELECT rowid FROM orchestration_v2_projection_context_transfers
                    WHERE target_thread_id = ?1
                      AND status IN {statuses}
                  )"
                )
            }
        };
        Some(query.with_sql(format!(
            "SELECT payload_json
            FROM orchestration_v2_projection_context_transfers
            WHERE {matches}
            ORDER BY rowid ASC"
        )))
    }

    pub(crate) fn provider_records(&self) -> Result<ProviderRecords, ControlReadError> {
        use ProjectionRecordField::{
            CheckpointScopes, Checkpoints, ContextHandoffs, ProviderSessions,
        };
        Ok(ProviderRecords {
            provider_sessions: self.rows(
                self.unfiltered_query(ProviderSessions, PROVIDER_SESSIONS_SQL),
                decode_provider_session_payload,
            )?,
            provider_threads: self.rows(
                self.provider_threads_query(),
                decode_provider_thread_payload,
            )?,
            provider_turns: self.rows(self.provider_turns_query(), decode_provider_turn_payload)?,
            runtime_requests: self.rows(
                self.runtime_requests_query(),
                decode_runtime_request_payload,
            )?,
            checkpoint_scopes: self.rows(
                self.unfiltered_query(CheckpointScopes, CHECKPOINT_SCOPES_SQL),
                decode_checkpoint_scope_payload,
            )?,
            checkpoints: self.rows(
                self.unfiltered_query(Checkpoints, CHECKPOINTS_SQL),
                decode_checkpoint_payload,
            )?,
            context_handoffs: self.rows(
                self.unfiltered_query(ContextHandoffs, CONTEXT_HANDOFFS_SQL),
                decode_context_handoff_payload,
            )?,
            context_transfers: self.rows(
                self.context_transfers_query(),
                decode_context_transfer_payload,
            )?,
        })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use rusqlite::Connection;
    use serde_json::json;

    use super::super::ProjectionRecordField::*;
    use super::super::test_fixture::*;
    use super::super::{ProjectionRecordFilter, SinceLastCompaction};
    use super::*;

    fn provider_records(
        connection: &Connection,
        thread_id: &str,
        fields: &[ProjectionRecordField],
        filter: &ProjectionRecordFilter,
    ) -> ProviderRecords {
        read(connection, thread_id, fields, filter, |read| {
            read.provider_records().unwrap()
        })
    }

    // ProjectionStore.test.ts:417 "record reads restrict provider histories to delivery
    // identities".
    #[test]
    fn restricts_provider_histories_to_delivery_identities() {
        let connection = database();
        let thread_id = recovery_candidate(&connection, "delivery");
        for id in ["provider-thread:selected", "provider-thread:history"] {
            let value = with(
                provider_thread(id, &thread_id),
                json!({ "firstRunOrdinal": 1 }),
            );
            apply(&connection, "provider-thread.updated", &thread_id, value);
        }
        for (ordinal, id, attempt) in [
            (1, "turn:selected", Some("current")),
            (2, "turn:history", Some("old")),
            (3, "turn:runless", None),
        ] {
            let value = with(
                provider_turn(id, "provider-thread:selected", ordinal),
                json!({ "runAttemptId": attempt }),
            );
            apply(&connection, "provider-turn.updated", &thread_id, value);
        }
        let turns = |attempts: &[&str]| {
            let filter = ProjectionRecordFilter {
                provider_turn_attempt_ids: some(attempts),
                ..Default::default()
            };
            provider_records(&connection, &thread_id, &[ProviderTurns], &filter).provider_turns
        };
        assert_eq!(ids(&turns(&["current"])), ["turn:selected"]);
        assert_eq!(turns(&[]), Vec::<Value>::new());
        let threads = |provider_thread_ids: Option<Vec<String>>| {
            let filter = ProjectionRecordFilter {
                provider_thread_ids,
                ..Default::default()
            };
            provider_records(&connection, &thread_id, &[ProviderThreads], &filter).provider_threads
        };
        let selected = some(&["provider-thread:selected"]);
        assert_eq!(
            ids(&threads(selected.clone())),
            ["provider-thread:selected"]
        );
        assert_eq!(threads(some(&[])), Vec::<Value>::new());

        // A provider thread of another app thread that a node here owns.
        let owner = run(&thread_id, "run:delivery:rolled-back", 1, "rolled_back");
        apply(
            &connection,
            "node.updated",
            &thread_id,
            node(&thread_id, "node:owner", &owner, "subagent", "completed"),
        );
        apply(
            &connection,
            "provider-thread.updated",
            &thread_id,
            with(
                provider_thread("provider-thread:owned", "thread:child"),
                json!({ "ownerNodeId": "node:owner", "firstRunOrdinal": 2 }),
            ),
        );
        assert_eq!(
            ids(&threads(None)),
            [
                "provider-thread:history",
                "provider-thread:selected",
                "provider-thread:owned"
            ]
        );
        // Unselected history must not be decoded, even if its payload is unreadable.
        connection
            .execute(
                "UPDATE orchestration_v2_projection_provider_threads SET payload_json = '{}'
                 WHERE provider_thread_id = 'provider-thread:history'",
                [],
            )
            .unwrap();
        assert_eq!(threads(selected).len(), 1);
        read(
            &connection,
            &thread_id,
            &[ProviderThreads],
            &ProjectionRecordFilter::default(),
            |read| assert!(read.provider_records().is_err()),
        );
    }

    fn transfer(id: &str, source: &str, target: &str, status: &str) -> Value {
        json!({
            "id": id,
            "type": "merge_back",
            "sourceThreadId": source,
            "targetThreadId": target,
            "sourcePoint": { "threadId": source },
            "basePoint": null,
            "sourceProviderInstanceId": "codex",
            "targetProviderInstanceId": "codex",
            "targetRunId": null,
            "status": status,
            "resolution": null,
            "createdBy": "user",
            "error": null,
            "createdAt": NOW,
            "updatedAt": NOW,
            "consumedAt": if status == "pending" { None } else { Some(NOW) },
        })
    }

    // ProjectionStore.test.ts:565 "idle compaction filters keep the latest run, live work and the
    // newest usage", the provider side.
    #[test]
    fn keeps_live_work_and_the_newest_usage() {
        let connection = database();
        let thread_id = recovery_candidate(&connection, "idle");
        for (id, provider_thread_id, ordinal, usage_at) in [
            ("turn:old", "selected", 1, Some(60)),
            ("turn:newest", "selected", 2, Some(180)),
            ("turn:later-ordinal", "selected", 3, Some(120)),
            ("turn:no-usage", "selected", 4, None),
            ("turn:other-thread", "other", 1, Some(540)),
        ] {
            let mut value = provider_turn(id, provider_thread_id, ordinal);
            if let Some(seconds) = usage_at {
                value = with(
                    value,
                    json!({ "tokenUsage": { "usedTokens": 150_000, "updatedAt": at(seconds) } }),
                );
            }
            apply(&connection, "provider-turn.updated", &thread_id, value);
        }
        for status in ["pending", "resolved"] {
            let request = runtime_request(&format!("request:{status}"), status);
            apply(&connection, "runtime-request.updated", &thread_id, request);
        }
        for (id, source, target, status) in [
            ("transfer:pending", "side", thread_id.as_str(), "pending"),
            ("transfer:consumed", "side", &thread_id, "consumed"),
            ("transfer:sent", &thread_id, "side", "pending"),
        ] {
            let value = transfer(id, source, target, status);
            apply(&connection, "context-transfer.created", &thread_id, value);
        }
        let fields = &[ProviderTurns, RuntimeRequests, ContextTransfers];
        let filter = ProjectionRecordFilter {
            provider_turn_thread_ids: some(&["selected"]),
            latest_provider_turn_usage_only: true,
            runtime_request_statuses: some(&["pending"]),
            context_transfer_statuses: some(&["pending"]),
            ..Default::default()
        };
        let records = provider_records(&connection, &thread_id, fields, &filter);
        assert_eq!(ids(&records.provider_turns), ["turn:newest"]);
        assert_eq!(ids(&records.runtime_requests), ["request:pending"]);
        assert_eq!(
            ids(&records.context_transfers),
            ["transfer:pending", "transfer:sent"]
        );
        let transfers = read(&connection, &thread_id, fields, &filter, |read| {
            plan(&connection, read.context_transfers_query())
        });
        for seek in [
            "source_thread_status_idx (source_thread_id=? AND status=?)",
            "target_thread_idx (target_thread_id=? AND status=?)",
        ] {
            assert!(transfers.contains(seek), "{seek} in {transfers}");
        }

        let everything = ProjectionRecordFilter::default();
        let all = provider_records(&connection, &thread_id, fields, &everything);
        assert_eq!(all.provider_turns.len(), 5);
        assert_eq!(all.runtime_requests.len(), 2);
        assert_eq!(all.context_transfers.len(), 3);
        let nothing = ProjectionRecordFilter {
            provider_turn_thread_ids: some(&[]),
            latest_provider_turn_usage_only: true,
            runtime_request_statuses: some(&[]),
            context_transfer_statuses: some(&[]),
            ..Default::default()
        };
        assert_eq!(
            provider_records(&connection, &thread_id, fields, &nothing),
            ProviderRecords::default()
        );

        let by_id = ProjectionRecordFilter {
            provider_turn_ids: some(&["turn:old"]),
            ..Default::default()
        };
        read(&connection, &thread_id, fields, &by_id, |read| {
            let records = read.provider_records().unwrap();
            assert_eq!(ids(&records.provider_turns), ["turn:old"]);
            let turns = plan(&connection, read.provider_turns_query());
            assert!(
                turns.contains(
                    "USING INDEX sqlite_autoindex_orchestration_v2_projection_provider_turns_1"
                ),
                "{turns}"
            );
        });
    }

    fn session(id: &str) -> Value {
        let all = |names: &[&str]| -> Value {
            names
                .iter()
                .map(|&name| (name.to_owned(), json!(true)))
                .collect::<serde_json::Map<_, _>>()
                .into()
        };
        json!({
            "id": id,
            "driver": "codex",
            "providerInstanceId": "codex",
            "status": "error",
            "cwd": "/workspace",
            "model": "gpt-5.4",
            "capabilities": {
                "sessions": all(&[
                    "supportsMultipleProviderThreadsPerSession", "supportsModelSwitchInSession",
                    "supportsProviderSwitchingViaHandoff", "supportsRuntimeModeSwitchInSession",
                    "pendingRequestsSurviveRestart",
                ]),
                "threads": all(&[
                    "canCreateEmptyThread", "canReadThreadSnapshot", "canRollbackThread",
                    "canForkThread", "canForkFromTurn", "canForkWhileSourceRunning",
                    "canForkFromSubagentThread", "exposesNativeThreadId",
                ]),
                "turns": with(
                    all(&[
                        "exposesNativeTurnId", "emitsTurnStarted", "emitsTurnCompleted",
                        "supportsInterrupt", "supportsNativeResume", "supportsActiveSteering",
                        "activeSteeringDuringCompaction", "supportsSteeringByInterruptRestart",
                        "supportsQueuedMessages",
                    ]),
                    json!({ "terminalStatusQuality": "strong" }),
                ),
                "streaming": all(&[
                    "streamsAssistantText", "streamsReasoning", "streamsToolOutput",
                    "streamsPlanText", "emitsMessageCompleted",
                ]),
                "tools": all(&[
                    "exposesToolItemIds", "emitsToolStarted", "emitsToolCompleted",
                    "emitsToolOutput", "supportsMcpTools", "supportsDynamicToolCallbacks",
                ]),
                "approvals": all(&[
                    "supportsCommandApproval", "supportsFileReadApproval",
                    "supportsFileChangeApproval", "supportsApplyPatchApproval",
                    "approvalsHaveNativeRequestIds", "approvalCallbacksAreLiveOnly",
                    "approvalsCanOriginateFromSubagents",
                ]),
                "planning": all(&[
                    "emitsPlanUpdated", "emitsTodoList", "emitsProposedPlan",
                    "supportsStructuredQuestions", "planDeltasHaveItemIds",
                ]),
                "subagents": all(&[
                    "supportsSubagents", "exposesSubagentThreadIds", "emitsSubagentLifecycle",
                    "canWaitForSubagents", "canCloseSubagents", "canForkSubagentThread",
                ]),
                "context": with(
                    all(&[
                        "acceptsSystemContext", "acceptsDeveloperContext",
                        "acceptsSyntheticUserContext", "canGenerateSummaries",
                        "canConsumeHandoffSummaries", "supportsDeltaHandoff",
                        "supportsFullThreadHandoff",
                    ]),
                    json!({ "maxRecommendedHandoffChars": null }),
                ),
                "checkpointing": all(&[
                    "appCanCheckpointFilesystem", "supportsNestedCheckpointScopes",
                    "providerCanRollbackConversation", "providerRollbackReturnsSnapshot",
                    "providerCanReadConversationSnapshot",
                ]),
                "identity": {
                    "nativeThreadIds": "strong",
                    "nativeTurnIds": "strong",
                    "nativeItemIds": "strong",
                    "nativeRequestIds": "strong",
                },
                "runtimePolicy": { "enforcement": "native" },
            },
            "createdAt": NOW,
            "updatedAt": NOW,
            "lastError": "provider process exited",
        })
    }

    // ProjectionStore.test.ts:6845 "scopes actionable provider state to the requested bounded
    // thread", through this read, and :9511 "projects one shared provider session into multiple
    // thread bindings".
    #[test]
    fn scopes_provider_state_to_the_thread_and_shares_sessions() {
        let connection = database();
        let fields = &[ProviderSessions, ProviderThreads];
        for id in ["first", "second"] {
            apply(&connection, "thread.created", id, thread(id));
            for session_id in [&format!("session:{id}"), "session:shared"] {
                apply(
                    &connection,
                    "provider-session.attached",
                    id,
                    session(session_id),
                );
            }
            let value = provider_thread(&format!("provider-thread:{id}"), id);
            apply(&connection, "provider-thread.updated", id, value);
        }
        let everything = ProjectionRecordFilter::default();
        let first = provider_records(&connection, "first", fields, &everything);
        assert_eq!(
            ids(&first.provider_sessions),
            ["session:first", "session:shared"]
        );
        assert_eq!(ids(&first.provider_threads), ["provider-thread:first"]);

        apply(
            &connection,
            "provider-session.detached",
            "first",
            json!({ "providerSessionId": "session:shared", "detachedAt": NOW }),
        );
        let sessions = |thread_id: &str| {
            provider_records(&connection, thread_id, fields, &everything)
                .provider_sessions
                .len()
        };
        assert_eq!((sessions("first"), sessions("second")), (1, 2));
    }

    // ProjectionStore.test.ts:4027 "command reads skip finished leaf nodes of finished runs", the
    // provider threads.
    #[test]
    fn command_reads_skip_provider_threads_of_settled_tasks() {
        let connection = database();
        let thread_id = settled_records(&connection);
        let command = ProjectionRecordFilter {
            omit_settled_subagent_records: true,
            ..Default::default()
        };
        let kept = |filter: &ProjectionRecordFilter| {
            let records = provider_records(&connection, &thread_id, &[ProviderThreads], filter);
            let mut names = strings(&ids(&records.provider_threads));
            names.sort();
            names
        };
        // The provider thread in the shared session stays: detaching that session probes it.
        let mut expected = vec!["provider-thread:acknowledged".to_owned()];
        expected.extend(
            KEPT_TASKS
                .iter()
                .map(|name| format!("provider-thread:{name}")),
        );
        expected.sort();
        assert_eq!(kept(&command), expected);
        assert_eq!(
            kept(&ProjectionRecordFilter::default()).len(),
            SETTLED_TASKS.len()
        );

        // A dispatcher's statistics: the mostly NULL owner and session indexes match every row.
        connection
            .execute_batch(
                "ANALYZE orchestration_v2_projection_provider_threads;
                 DELETE FROM sqlite_stat1 WHERE tbl = 'orchestration_v2_projection_provider_threads';
                 INSERT INTO sqlite_stat1 VALUES
                   ('orchestration_v2_projection_provider_threads', 'sqlite_autoindex_orchestration_v2_projection_provider_threads_1', '5531 1'),
                   ('orchestration_v2_projection_provider_threads', 'orchestration_v2_projection_provider_threads_thread_idx', '5531 1'),
                   ('orchestration_v2_projection_provider_threads', 'orchestration_v2_projection_provider_threads_owner_idx', '5531 5531'),
                   ('orchestration_v2_projection_provider_threads', 'orchestration_v2_projection_provider_threads_session_idx', '5531 2766');
                 ANALYZE sqlite_schema;",
            )
            .unwrap();
        let threads = read(
            &connection,
            &thread_id,
            &[ProviderThreads],
            &command,
            |read| plan(&connection, read.provider_threads_query()),
        );
        for seek in [
            "SEARCH orchestration_v2_projection_provider_threads USING INTEGER PRIMARY KEY",
            "provider_threads_session_idx (provider_session_id=?)",
            "SEARCH run USING COVERING INDEX orchestration_v2_projection_runs_run_status_idx",
        ] {
            assert!(threads.contains(seek), "{seek} in {threads}");
        }
        assert!(!threads.contains("SCAN orchestration_v2_projection_provider_threads"));
    }

    // ProjectionStore.test.ts:811 "a compacted thread reads every run, but records and prompts only
    // for recent ones", the provider turns.
    #[test]
    fn a_compacted_thread_reads_provider_turns_of_recent_runs() {
        let connection = database();
        let thread_id = recovery_candidate(&connection, "compacted");
        for ordinal in 2..=4 {
            let run_id = format!("run:{ordinal}");
            let attempt_id = format!("attempt:{ordinal}");
            let value = with(
                run(&thread_id, &run_id, ordinal, "completed"),
                json!({ "requestedAt": at(ordinal * 60), "completedAt": at(ordinal * 60 + 30) }),
            );
            apply(&connection, "run.created", &thread_id, value);
            apply(
                &connection,
                "run-attempt.created",
                &thread_id,
                json!({
                    "id": attempt_id,
                    "runId": run_id,
                    "attemptOrdinal": 1,
                    "rootNodeId": "root",
                    "providerInstanceId": "codex",
                    "providerThreadId": "provider-thread",
                    "providerTurnId": null,
                    "reason": "initial",
                    "status": "completed",
                    "startedAt": NOW,
                    "completedAt": NOW,
                }),
            );
            let turn = with(
                provider_turn(&format!("turn:{ordinal}"), "provider-thread", ordinal),
                json!({ "runAttemptId": attempt_id }),
            );
            apply(&connection, "provider-turn.updated", &thread_id, turn);
        }
        let filter = ProjectionRecordFilter {
            since_last_compaction: Some(SinceLastCompaction::default()),
            ..Default::default()
        };
        let turns =
            || provider_records(&connection, &thread_id, &[ProviderTurns], &filter).provider_turns;
        assert_eq!(ids(&turns()), ["turn:2", "turn:3", "turn:4"]);
        let compaction = turn_item(
            &thread_id,
            "compaction",
            31,
            json!({ "runId": "run:3", "type": "compaction", "driver": "codex" }),
        );
        apply(&connection, "turn-item.updated", &thread_id, compaction);
        assert_eq!(ids(&turns()), ["turn:3", "turn:4"]);
    }

    #[test]
    fn reads_checkpoints_and_handoffs_in_order() {
        let connection = database();
        apply(&connection, "thread.created", "t", thread("t"));
        for (ordinal, id) in [(2, "checkpoint:b"), (1, "checkpoint:a")] {
            let value = json!({
                "id": id,
                "threadId": "t",
                "scopeId": "scope",
                "runId": null,
                "nodeId": "node",
                "parentCheckpointId": null,
                "ordinalWithinScope": ordinal,
                "appRunOrdinal": ordinal,
                "ref": "refs/t3/1",
                "status": "ready",
                "files": [],
                "capturedAt": NOW,
            });
            apply(&connection, "checkpoint.captured", "t", value);
        }
        let filter = ProjectionRecordFilter::default();
        let fields = &[CheckpointScopes, Checkpoints, ContextHandoffs];
        let records = provider_records(&connection, "t", fields, &filter);
        assert_eq!(ids(&records.checkpoints), ["checkpoint:a", "checkpoint:b"]);
        assert_eq!(records.checkpoint_scopes, Vec::<Value>::new());
        assert_eq!(records.context_handoffs, Vec::<Value>::new());
        assert_eq!(
            provider_records(&connection, "t", &[ContextHandoffs], &filter).checkpoints,
            Vec::<Value>::new()
        );
    }
}
