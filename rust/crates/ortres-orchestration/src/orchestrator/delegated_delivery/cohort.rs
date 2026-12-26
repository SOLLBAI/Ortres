use crate::orchestrator::delegated_delivery::records::completion_delivery_run;
use crate::orchestrator::prelude::*;

/// The input of `disposeDelegatedCompletionCohort`.
pub(crate) struct DisposeDelegatedCompletionCohort<'a> {
    pub command: &'a Value,
    pub events: &'a mut Events,
    /// `runs`, `subagents`, `messages`, `nodes` and `attempts`.
    pub projection: &'a ThreadRecords,
    pub parent_run_id: &'a str,
    /// `"stopped"` or `"disposed"`.
    pub disposition: &'static str,
    pub now: &'a str,
    /// `true` when TypeScript leaves it out.
    pub cancel_queued_delivery: bool,
    /// An interrupted or cancelled wake disposes only the results it carried. The cohort stays
    /// open, and its delivery stays the wake's, so the wake's terminal reserves any sibling's
    /// result.
    pub interrupted_wake_task_ids: Option<&'a [Value]>,
}

/// The input of `disposeAllDelegatedCompletionCohorts`, as
/// [`DisposeDelegatedCompletionCohort`] has it.
pub(crate) struct DisposeAllDelegatedCompletionCohorts<'a> {
    pub command: &'a Value,
    pub events: &'a mut Events,
    pub projection: &'a ThreadRecords,
    pub now: &'a str,
    pub cancel_queued_delivery: bool,
}

fn is_handed_over(task: &Value) -> bool {
    matches!(
        text(&task["completionDelivery"], "state"),
        Some("acknowledged" | "delivered" | "disposed")
    )
}

impl Orchestrator {
    /// `disposeDelegatedCompletionCohort`.
    pub(crate) fn dispose_delegated_completion_cohort(
        &self,
        input: DisposeDelegatedCompletionCohort<'_>,
    ) {
        let DisposeDelegatedCompletionCohort {
            command,
            events,
            projection,
            parent_run_id,
            now,
            ..
        } = input;
        let Some(parent_run) = find(&projection.runs, Some(parent_run_id)) else {
            return;
        };
        let cohort = parent_run.get("delegatedCompletion");
        let tasks: Vec<&Value> = projection
            .subagents
            .iter()
            .filter(|task| {
                text(task, "origin") == Some("app_owned")
                    && text(task, "runId") == Some(parent_run_id)
            })
            .collect();
        if cohort.is_none() && tasks.is_empty() {
            return;
        }
        let disposition = cohort.and_then(|cohort| text(cohort, "disposition"));
        let kept: Vec<&Value> = match input.interrupted_wake_task_ids {
            Some(wake_task_ids) if disposition == Some("open") => tasks
                .iter()
                .filter(|task| !wake_task_ids.contains(&task["id"]) && !is_handed_over(task))
                .map(|task| &task["id"])
                .collect(),
            _ => Vec::new(),
        };
        let next_cohort = match cohort {
            Some(cohort) if !kept.is_empty() => cohort.clone(),
            _ => json!({
                "disposition": if disposition == Some("disposed") {
                    "disposed"
                } else {
                    input.disposition
                },
                "nextGeneration": cohort
                    .and_then(|cohort| cohort.get("nextGeneration"))
                    .cloned()
                    .unwrap_or_else(|| json!(1)),
                "delivery": null,
            }),
        };
        let mut updated = json!({
            "type": "run.updated",
            "threadId": parent_run["threadId"],
            "runId": parent_run["id"],
        });
        if !parent_run["rootNodeId"].is_null() {
            updated["nodeId"] = parent_run["rootNodeId"].clone();
        }
        self.emit(
            events,
            command,
            spread(
                &updated,
                json!({
                    "providerInstanceId": parent_run["providerInstanceId"],
                    "occurredAt": now,
                    "payload": spread(parent_run, json!({"delegatedCompletion": next_cohort})),
                }),
            ),
        );
        for task in tasks {
            if kept.contains(&&task["id"]) || is_handed_over(task) {
                continue;
            }
            let mut updated = json!({
                "type": "subagent.updated",
                "threadId": parent_run["threadId"],
            });
            if !task["runId"].is_null() {
                updated["runId"] = task["runId"].clone();
            }
            self.emit(
                events,
                command,
                spread(
                    &updated,
                    json!({
                        "nodeId": task["id"],
                        "driver": task["driver"],
                        "providerInstanceId": task["providerInstanceId"],
                        "occurredAt": now,
                        "payload": spread(
                            task,
                            json!({
                                "completionDelivery": {"state": "disposed", "observedByRunId": null},
                                "updatedAt": now,
                            }),
                        ),
                    }),
                ),
            );
        }
        let delivery = cohort.map_or(&Value::Null, |cohort| &cohort["delivery"]);
        if kept.is_empty()
            && input.cancel_queued_delivery
            && let Some(delivery_run) = completion_delivery_run(projection, delivery)
            && text(delivery_run, "status") == Some("queued")
        {
            self.emit_queued_run_cancellation(command, events, projection, delivery_run, now);
        }
    }

    /// `disposeAllDelegatedCompletionCohorts`.
    pub(crate) fn dispose_all_delegated_completion_cohorts(
        &self,
        input: DisposeAllDelegatedCompletionCohorts<'_>,
    ) {
        let projection = input.projection;
        let runs = projection
            .runs
            .iter()
            .filter(|run| run.get("delegatedCompletion").is_some())
            .filter_map(|run| text(run, "id"));
        let owners = projection
            .subagents
            .iter()
            .filter(|task| text(task, "origin") == Some("app_owned"))
            .filter_map(|task| text(task, "runId"));
        let mut parent_run_ids: Vec<&str> = Vec::new();
        for id in runs.chain(owners) {
            if !parent_run_ids.contains(&id) {
                parent_run_ids.push(id);
            }
        }
        for parent_run_id in parent_run_ids {
            self.dispose_delegated_completion_cohort(DisposeDelegatedCompletionCohort {
                command: input.command,
                events: &mut *input.events,
                projection,
                parent_run_id,
                disposition: "disposed",
                now: input.now,
                cancel_queued_delivery: input.cancel_queued_delivery,
                interrupted_wake_task_ids: None,
            });
        }
    }
}
