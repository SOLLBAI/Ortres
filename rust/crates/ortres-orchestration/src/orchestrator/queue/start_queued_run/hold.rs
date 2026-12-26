use ortres_shared::server_settings::{ServerSettings, resolve_provider_instance_enabled};

use crate::notification_mailbox::is_buffered_provider_notification;
use crate::orchestrator::prelude::*;
use crate::orchestrator::queue::StartNextQueuedRun;

/// Whether the project, or else the machine, turned `instance_id` off. An instance that is not
/// configured is not off.
fn is_disabled_for_project(settings: &ServerSettings, project_id: &str, instance_id: &str) -> bool {
    let project_override = settings
        .get("projectSettingsOverrides")
        .and_then(|projects| {
            projects[project_id]["providerInstances"][instance_id]["enabled"].as_bool()
        });
    match project_override {
        Some(enabled) => !enabled,
        None => settings
            .get("providerInstances")
            .and_then(|instances| instances.get(instance_id))
            .is_some_and(|instance| !resolve_provider_instance_enabled(instance)),
    }
}

impl Orchestrator {
    /// Holds every queued run but those in `unheld`.
    pub(super) async fn hold_queued_runs(
        &self,
        projection: &ThreadRecords,
        unheld: &[&Value],
        now: &str,
    ) -> Dispatched {
        let thread_id = required(&projection.thread, "id");
        let events = projection
            .runs
            .iter()
            .filter(|run| {
                text(run, "status") == Some("queued")
                    && !unheld.iter().any(|wake| wake["id"] == run["id"])
            })
            .map(|run| {
                json!({
                    "type": "run.updated",
                    "threadId": thread_id,
                    "runId": run["id"],
                    "providerInstanceId": run["providerInstanceId"],
                    "occurredAt": now,
                    "payload": spread(run, json!({"queueHeld": true})),
                })
            })
            .collect();
        self.write_system_events(events, Vec::new())
            .await
            .map_err(projection_error(thread_id))
    }

    /// Holds the queue when `run` cannot start until a person acts. `None` when it can start, else
    /// whether a wake is left that may start in its place.
    pub(super) async fn hold_queue_after_failure(
        &self,
        projection: &ThreadRecords,
        run: &Value,
        options: &StartNextQueuedRun,
        ended_run_id: Option<&str>,
        settings: &ServerSettings,
    ) -> Dispatched<Option<bool>> {
        let thread = &projection.thread;
        let instance_id = required(run, "providerInstanceId");
        let last_run = latest_executed_run(&projection.runs);
        let last_run_id = last_run.and_then(|last| text(last, "id"));
        let last_run_failed = last_run.is_some_and(|last| text(last, "status") == Some("failed"));
        let failed_run_id = if options.latest_run_ended && last_run_failed {
            last_run_id
        } else {
            options.failed_run_id.as_deref()
        };
        let failure_class = last_run
            .filter(|_| failed_run_id.is_some() && last_run_id == failed_run_id)
            .and_then(|last| latest_root_provider_failure(last, &projection.turn_items))
            .and_then(|failure| text(failure, "class"));
        // Failed worktree creation would run queued work in the project checkout; wait for the user.
        let worktree_missing = ended_run_id.is_some()
            && last_run_id == ended_run_id
            && last_run.is_some_and(|last| {
                last["startedAt"].is_null()
                    && text(&last["workspacePreparation"], "type") == Some("worktree")
            })
            && thread["worktreePath"].is_null();
        let is_disabled =
            is_disabled_for_project(settings, required(thread, "projectId"), instance_id);
        let provider_failed = failure_class.is_some_and(|class| class != "validation_error")
            && last_run.is_some_and(|last| text(last, "providerInstanceId") == Some(instance_id));
        if !worktree_missing && !is_disabled && !provider_failed {
            return Ok(None);
        }
        // A buffered wake prompts nothing: it replays output the CLI already produced.
        let wakes: Vec<&Value> = if worktree_missing || is_disabled {
            Vec::new()
        } else {
            projection
                .runs
                .iter()
                .filter(|run| {
                    text(run, "status") == Some("queued")
                        && run["queueHeld"] != true
                        && find(&projection.messages, text(run, "userMessageId")).is_some_and(
                            |message| {
                                is_buffered_provider_notification(&notification_mailbox_message(
                                    message,
                                ))
                            },
                        )
                })
                .collect()
        };
        self.hold_queued_runs(projection, &wakes, &self.now())
            .await?;
        Ok(Some(!wakes.is_empty()))
    }
}
