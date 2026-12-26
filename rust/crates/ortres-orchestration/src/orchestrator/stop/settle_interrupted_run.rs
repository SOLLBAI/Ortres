use std::collections::HashSet;

use super::run_event;
use crate::orchestrator::prelude::*;
use crate::run_execution_service::{
    CascadeTerminalizeInput, OpenRunOwnedSubagentProjection, Records,
    cascade_terminalize_run_owned_subagents,
};
use crate::run_interrupt_result::{
    InterruptResultTurnItemInput, OrchestrationV2ExecutionNode, OrchestrationV2ProviderThread,
    make_interrupt_result_turn_item,
};

/// `command` is a `run.interrupt` or a `thread.background-work.settle`.
pub(crate) struct SettleInterruptedRun<'a> {
    pub command: &'a Value,
    pub projection: &'a ThreadRecords,
    pub provider_turn: &'a Value,
    pub events: &'a mut Events,
    pub effects: &'a mut Effects,
    pub now: &'a str,
}

/// `new Map(records.map((record) => [record.id, record]))`.
fn by_id<'a>(records: impl Iterator<Item = &'a Value>) -> Records {
    records
        .map(|record| (required(record, "id").to_owned(), record.clone()))
        .collect()
}

impl Orchestrator {
    /// `settleInterruptedRun`: a successful Stop may have no terminal event to ingest. The session
    /// or native turn already died, or its final write failed when storage filled.
    pub(crate) async fn settle_interrupted_run(
        &self,
        input: SettleInterruptedRun<'_>,
    ) -> Dispatched {
        let SettleInterruptedRun {
            command,
            projection,
            provider_turn,
            events,
            effects,
            now,
        } = input;
        let Some(attempt) = find(&projection.attempts, text(provider_turn, "runAttemptId")) else {
            return Ok(());
        };
        let Some(run) = find(&projection.runs, text(attempt, "runId")) else {
            return Ok(());
        };
        let Some(root_node) = find(&projection.nodes, text(run, "rootNodeId")) else {
            return Ok(());
        };
        if run["activeAttemptId"] != attempt["id"]
            || text(run, "status") != Some("running")
            || text(attempt, "status") == Some("pending")
        {
            return Ok(());
        }
        let run_id = required(run, "id");
        let interrupted = json!({"status": "interrupted", "completedAt": now});
        let event = |event_type, payload| run_event(command, run, event_type, now, payload);
        if text(provider_turn, "status") == Some("running") {
            let turn = spread(provider_turn, interrupted.clone());
            self.emit(events, command, event("provider-turn.updated", turn));
        }
        // An attempt that already ended keeps its status; only its run was left running.
        if text(attempt, "status") == Some("running") {
            let attempt = spread(attempt, interrupted.clone());
            self.emit(events, command, event("run-attempt.updated", attempt));
        }
        let provider_thread = find(
            &projection.provider_threads,
            text(provider_turn, "providerThreadId"),
        );
        if let Some(provider_thread) = provider_thread
            && text(provider_thread, "status") == Some("active")
            && provider_thread["lastRunOrdinal"] == run["ordinal"]
        {
            let idle = spread(provider_thread, json!({"status": "idle", "updatedAt": now}));
            self.emit(events, command, event("provider-thread.updated", idle));
        }
        for message in &projection.messages {
            if text(message, "runId") != Some(run_id) || message["streaming"] != true {
                continue;
            }
            let complete = spread(message, json!({"streaming": false, "updatedAt": now}));
            let mut updated = event("message.updated", complete);
            if !message["nodeId"].is_null() {
                updated["nodeId"] = message["nodeId"].clone();
            }
            self.emit(events, command, updated);
        }
        self.end_work_of_run(command, projection, run, events, now)
            .await?;
        for request in &projection.runtime_requests {
            let of_run = projection
                .nodes
                .iter()
                .any(|node| node["id"] == request["nodeId"] && text(node, "runId") == Some(run_id));
            if text(request, "status") != Some("pending") || !of_run {
                continue;
            }
            let cancelled = spread(
                request,
                json!({
                    "status": "cancelled",
                    "resolvedAt": now,
                    "responseCapability": {
                        "type": "not_resumable",
                        "reason": "The run was interrupted.",
                    },
                }),
            );
            let mut updated = event("runtime-request.updated", cancelled);
            updated["nodeId"] = request["nodeId"].clone();
            self.emit(events, command, updated);
        }
        if let Some(provider_thread) = provider_thread {
            let forced = (command_type(command) == "thread.background-work.settle")
                .then(|| text(command, "reason"))
                .flatten();
            let reason = match forced {
                Some(reason) => Some(reason.to_owned()),
                None => self.run_interrupt_reason(command, events, run_id).await?,
            };
            let result = make_interrupt_result_turn_item(&InterruptResultTurnItemInput {
                run: &run_interrupt_result_run(run)?,
                root_node: &OrchestrationV2ExecutionNode {
                    id: required(root_node, "id").to_owned(),
                    provider_turn_id: text(root_node, "providerTurnId").map(str::to_owned),
                },
                provider_thread: &OrchestrationV2ProviderThread {
                    id: required(provider_thread, "id").to_owned(),
                },
                reason: reason.as_deref(),
                completed_at: now,
            });
            self.emit(events, command, event("turn-item.updated", result));
        }
        let mut ended = spread(run, interrupted);
        if let Some(ended) = ended.as_object_mut() {
            ended.shift_remove("delegatedCompletion");
        }
        self.emit(events, command, event("run.updated", ended));
        if let Some(scope_id) = text(root_node, "checkpointScopeId") {
            effects.push(PendingOrchestrationEffectV2 {
                id: format!("effect:checkpoint.capture:{run_id}"),
                command_id: format!("command:effect:checkpoint.capture:{run_id}"),
                thread_id: thread_id(command).to_owned(),
                request: OrchestrationEffectRequestV2::CheckpointCapture {
                    run_id: run_id.to_owned(),
                    scope_id: scope_id.to_owned(),
                },
                available_at: None,
            });
        }
        Ok(())
    }

    /// The part of `settleInterruptedRun` that ends the native subagents, nodes, texts and request
    /// cards of the run. App-owned tasks go on in their own threads.
    async fn end_work_of_run(
        &self,
        command: &Value,
        projection: &ThreadRecords,
        run: &Value,
        events: &mut Events,
        now: &str,
    ) -> Dispatched {
        let (run_id, run_thread_id) = (required(run, "id"), required(run, "threadId"));
        let is_app_owned = |task: &Value| text(task, "origin") == Some("app_owned");
        let delegated_node_ids: HashSet<&str> = projection
            .subagents
            .iter()
            .filter(|task| is_app_owned(task))
            .filter_map(|task| text(task, "id"))
            .collect();
        // Callers load only tool and message items; the request cards close with the requests.
        let request_cards = self
            .projection_store
            .get_thread_records(
                run_thread_id,
                &[ProjectionRecordField::TurnItems],
                ProjectionRecordFilter {
                    turn_item_types: strings(&["approval_request", "user_input_request"]),
                    turn_item_run_ids: Some(vec![Some(run_id.to_owned())]),
                    turn_item_statuses: strings(&["waiting"]),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await
            .map_err(map_dispatch_error(command))?
            .turn_items;
        let of_run = |row: &&Value| text(row, "runId") == Some(run_id);
        let texts =
            projection.turn_items.iter().filter(of_run).filter(|item| {
                matches!(text(item, "type"), Some("assistant_message" | "reasoning"))
            });
        let open = OpenRunOwnedSubagentProjection {
            subagents: by_id(
                (projection.subagents.iter())
                    .filter(of_run)
                    .filter(|task| !is_app_owned(task)),
            ),
            nodes: by_id((projection.nodes.iter()).filter(of_run).filter(|node| {
                !text(node, "id").is_some_and(|id| delegated_node_ids.contains(id))
            })),
            turn_items: Records::new(),
            child_turn_items: by_id(texts.chain(&request_cards)),
            linked_child_thread_ids: HashSet::from([run_thread_id.to_owned()]),
        };
        events.extend(cascade_terminalize_run_owned_subagents(
            CascadeTerminalizeInput {
                run,
                open: &open,
                status: "interrupted",
                completed_at: now,
                allocate_event_id: &|| self.allocate_event_id(command),
            },
        ));
        Ok(())
    }
}
