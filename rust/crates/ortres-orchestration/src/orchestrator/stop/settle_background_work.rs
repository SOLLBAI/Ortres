use std::collections::HashMap;
use std::panic::AssertUnwindSafe;

use futures::FutureExt;

use super::end_native_subagent_trees::dying_native_subagent;
use crate::orchestrator::prelude::*;

/// `command` is a `run.interrupt` or a `thread.background-work.settle`.
pub(crate) struct SettleBackgroundWork<'a> {
    pub command: &'a Value,
    pub events: &'a mut Events,
    pub projection: &'a ThreadRecords,
    pub stopped_provider_thread_id: Option<&'a str>,
    pub through_run_ordinal: i64,
    pub now: &'a str,
}

/// `hasLiveSession` with the answers it gave, as every item of a provider thread asks it.
struct Liveness<'a> {
    orchestrator: &'a Orchestrator,
    provider_threads: &'a [Value],
    known: HashMap<String, bool>,
}

impl Liveness<'_> {
    async fn has_live_session(&mut self, provider_thread_id: &str) -> bool {
        if let Some(known) = self.known.get(provider_thread_id) {
            return *known;
        }
        let session_id = find(self.provider_threads, Some(provider_thread_id))
            .and_then(|thread| text(thread, "providerSessionId"));
        let live = self.orchestrator.is_live_session(session_id).await;
        self.known.insert(provider_thread_id.to_owned(), live);
        live
    }
}

impl Orchestrator {
    /// `stillReportsBackgroundWork`.
    async fn still_reports_background_work(&self, provider_thread: &Value) -> bool {
        let Some(session_id) = text(provider_thread, "providerSessionId") else {
            return false;
        };
        let Ok(Some(session)) = self.services.provider_sessions.get(session_id).await else {
            return false;
        };
        let probe = session.has_pending_background_work_for_thread(provider_thread.clone(), None);
        match probe {
            None => false,
            // A failed probe cannot confirm that the work ended.
            Some(probe) => AssertUnwindSafe(probe).catch_unwind().await.unwrap_or(true),
        }
    }

    /// `settleBackgroundWork`.
    pub(crate) async fn settle_background_work(
        &self,
        input: SettleBackgroundWork<'_>,
    ) -> Dispatched {
        let SettleBackgroundWork {
            command,
            events,
            projection,
            stopped_provider_thread_id,
            through_run_ordinal,
            now,
        } = input;
        let mut child_thread_ids = Vec::new();
        let mut liveness = Liveness {
            orchestrator: self,
            provider_threads: &projection.provider_threads,
            known: HashMap::new(),
        };
        for item in pending_background_turn_items(&projection.turn_items, &projection.runs) {
            let run = find(&projection.runs, text(item, "runId"));
            if run.is_some_and(|run| number(run, "ordinal") > through_run_ordinal) {
                continue;
            }
            let provider_thread_id = text(item, "providerThreadId");
            if let Some(provider_thread_id) = provider_thread_id
                && Some(provider_thread_id) != stopped_provider_thread_id
                && liveness.has_live_session(provider_thread_id).await
            {
                continue;
            }
            let mut event = json!({
                "type": "turn-item.updated",
                "threadId": command["threadId"],
            });
            for key in ["runId", "nodeId"] {
                if !item[key].is_null() {
                    event[key] = item[key].clone();
                }
            }
            if let Some(run) = run {
                event["providerInstanceId"] = run["providerInstanceId"].clone();
            }
            event["occurredAt"] = json!(now);
            event["payload"] = spread(
                item,
                json!({"status": "interrupted", "completedAt": now, "updatedAt": now}),
            );
            self.emit(events, command, event);
            if text(item, "type") != Some("subagent") {
                continue;
            }
            // A native subagent died with the process too.
            self.end_native_subagent_trees(EndNativeSubagentTrees {
                command,
                events: &mut *events,
                dying: &[dying_native_subagent(projection, item)],
                child_thread_ids: &mut child_thread_ids,
                now,
            })
            .await?;
        }
        for provider_thread in &projection.provider_threads {
            if list(provider_thread, "pendingBackgroundTasks").is_empty() {
                continue;
            }
            let id = required(provider_thread, "id");
            let works_on = if Some(id) == stopped_provider_thread_id {
                // A refused newer start can take ownership and reject the stopped turn's roster
                // clear. Reconcile it without hiding surviving work.
                self.still_reports_background_work(provider_thread).await
            } else {
                liveness.has_live_session(id).await
            };
            if works_on {
                continue;
            }
            let ran_until_the_stop = provider_thread["lastRunOrdinal"]
                .as_i64()
                .is_some_and(|ordinal| ordinal <= through_run_ordinal);
            let status = if text(provider_thread, "status") == Some("active") && ran_until_the_stop
            {
                json!("idle")
            } else {
                provider_thread["status"].clone()
            };
            let event = json!({
                "type": "provider-thread.updated",
                "threadId": command["threadId"],
                "driver": provider_thread["driver"],
                "providerInstanceId": provider_thread["providerInstanceId"],
                "occurredAt": now,
                "payload": spread(
                    provider_thread,
                    json!({"status": status, "pendingBackgroundTasks": [], "updatedAt": now}),
                ),
            });
            self.emit(events, command, event);
        }
        Ok(())
    }
}
