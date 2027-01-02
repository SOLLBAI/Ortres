use ortres_shared::date_parse::date_parse;

use super::shared::{DetachReason, UpdatedThread, encoded_time, is_live_session};
use crate::orchestrator::prelude::*;

/// The thread as a `thread.metadata.update` leaves it.
fn updated_metadata(command: &Value, thread: &Value, now: &str) -> Value {
    let mut updated = thread.clone();
    let Some(fields) = updated.as_object_mut() else {
        return updated;
    };
    let recovery = command.get("limitRecovery");
    let limit_recovery = recovery
        .filter(|recovery| !recovery.is_null())
        .map(|recovery| {
            let previous = Some(&thread["limitRecovery"]).filter(|previous| {
                previous["runId"] == recovery["runId"] && previous["resetAt"] == recovery["resetAt"]
            });
            let choice = |key: &str| {
                let chosen = recovery.get(key).or_else(|| previous?.get(key));
                chosen.cloned().unwrap_or(Value::Bool(false))
            };
            let changes = json!({
                "autoResume": choice("autoResume"),
                "snooze": choice("snooze"),
                "requestId": command["commandId"],
            });
            spread(recovery, changes)
        });
    if let Some(profile) = command.get("agentProfileId") {
        fields.insert("agentProfileId".to_owned(), profile.clone());
    }
    if fields.get("agentProfileId").is_some_and(Value::is_null) {
        fields.remove("agentProfileId");
    }
    if let Some(title) = command.get("title") {
        fields.insert("title".to_owned(), title.clone());
        fields.insert("titleRenamed".to_owned(), Value::Bool(true));
    }
    if recovery.is_some() {
        let next = limit_recovery.clone().unwrap_or(Value::Null);
        fields.insert("limitRecovery".to_owned(), next);
        let reset_at = |recovery: &Value| text(recovery, "resetAt").and_then(date_parse);
        let now_millis = date_parse(now);
        let previous = &thread["limitRecovery"];
        if let Some(next) = limit_recovery
            .as_ref()
            .filter(|next| next["snooze"] == true && reset_at(next) > now_millis)
        {
            let until = text(next, "resetAt").and_then(encoded_time);
            fields.insert("snoozedUntil".to_owned(), json!(until));
            if snoozed_indefinitely(thread) {
                fields.insert("snoozedIndefinitely".to_owned(), Value::Bool(false));
            }
            // Recovery updates acknowledge the same stopped run; their timestamps must not
            // trigger fresh failure wakes.
            fields.insert("snoozedAt".to_owned(), json!(now));
        } else if previous["snooze"] == true
            && !thread["snoozedUntil"].is_null()
            && text(thread, "snoozedUntil").and_then(date_parse) == reset_at(previous)
        {
            fields.insert("snoozedUntil".to_owned(), Value::Null);
            fields.insert("snoozedAt".to_owned(), Value::Null);
            if snoozed_indefinitely(thread) {
                fields.insert("snoozedIndefinitely".to_owned(), Value::Bool(false));
            }
            fields.insert("lastSnoozeWakeAt".to_owned(), json!(now));
        }
    }
    for key in ["branch", "worktreePath"] {
        if let Some(value) = command.get(key) {
            fields.insert(key.to_owned(), value.clone());
        }
    }
    if command["regenerateTitle"] == true {
        let regeneration = json!({"requestId": command["commandId"], "startedAt": now});
        fields.insert("titleRegeneration".to_owned(), regeneration);
    } else if command.get("regenerateTitle").is_some() || command.get("title").is_some() {
        fields.insert("titleRegeneration".to_owned(), Value::Null);
    }
    fields.insert("updatedAt".to_owned(), json!(now));
    updated
}

impl Orchestrator {
    /// The `expectedWorktreePath`, `expectedBranch` and `expectedEmpty` checks.
    async fn refuse_changed_workspace(&self, command: &Value, thread: &Value) -> Dispatched {
        let thread_id = required(command, "threadId");
        for (expected, key, name) in [
            ("expectedWorktreePath", "worktreePath", "worktree"),
            ("expectedBranch", "branch", "branch"),
        ] {
            if command
                .get(expected)
                .is_some_and(|value| *value != thread[key])
            {
                return Err(dispatch_error(
                    command,
                    format!(
                        "Thread {thread_id} {name} changed before the metadata update could be applied."
                    ),
                ));
            }
        }
        if command["expectedEmpty"] != true {
            return Ok(());
        }
        let records = self
            .projection_store
            .get_thread_records(
                thread_id,
                &[ProjectionRecordField::Runs],
                ProjectionRecordFilter::default(),
            )
            .await
            .map_err(map_dispatch_error(command))?;
        let message_count = self
            .projection_store
            .get_message_count(thread_id)
            .await
            .map_err(map_dispatch_error(command))?;
        if message_count > 0 || !records.runs.is_empty() {
            return Err(dispatch_error(
                command,
                format!("Thread {thread_id} is no longer empty."),
            ));
        }
        Ok(())
    }

    /// Refuses to configure the recovery of a usage limit that no longer stops the thread.
    async fn refuse_stale_limit_recovery(
        &self,
        command: &Value,
        thread: &Value,
        now: &str,
    ) -> Dispatched {
        use ProjectionRecordField as Field;
        let projection = self
            .load_projection_for_command(
                command,
                &[Field::Runs, Field::RuntimeRequests, Field::TurnItems],
                ProjectionRecordFilter {
                    turn_item_types: strings(&["error"]),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await?;
        let run = usage_limit_blocked_run(&projection.runs, &projection.turn_items, None);
        let failure = run.and_then(|run| latest_root_provider_failure(run, &projection.turn_items));
        let recovery = &command["limitRecovery"];
        let reset = text(recovery, "resetAt").and_then(date_parse);
        if recovery["snooze"] == true && reset.is_some() && reset <= date_parse(now) {
            return Err(dispatch_error(
                command,
                "The reset time has passed. Retry the thread manually.",
            ));
        }
        if text(thread, "settledOverride") == Some("settled") {
            return Err(dispatch_error(
                command,
                "The thread is settled. Un-settle it to resume at the reset.",
            ));
        }
        let stopped = |run: &Value| {
            text(run, "completedAt")
                .or_else(|| text(run, "requestedAt"))
                .and_then(date_parse)
        };
        let recovers = reset.is_some()
            && thread["archivedAt"].is_null()
            && run.is_some_and(|run| run["id"] == recovery["runId"] && reset > stopped(run))
            && failure.is_some_and(|failure| {
                text(failure, "class") == Some("usage_limit")
                    && failure.get("resetAt") == recovery.get("resetAt")
            })
            && !projection
                .runtime_requests
                .iter()
                .any(|request| text(request, "status") == Some("pending"));
        if !recovers {
            return Err(dispatch_error(
                command,
                "The provider limit changed before recovery could be configured.",
            ));
        }
        Ok(())
    }
}

impl Orchestrator {
    /// `thread.metadata.update` of `dispatchThreadMutation`.
    pub(super) async fn thread_metadata_update(
        &self,
        command: &Value,
        thread: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let thread_id = required(command, "threadId");
        self.refuse_changed_workspace(command, thread).await?;
        let moves_workspace = command
            .get("worktreePath")
            .is_some_and(|path| *path != thread["worktreePath"]);
        let live_sessions: Vec<Value> = if moves_workspace {
            let context = self
                .projection_store
                .get_thread_provider_context(thread_id, None)
                .await
                .map_err(map_dispatch_error(command))?;
            context
                .provider_sessions
                .iter()
                .filter(is_live_session)
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        self.refuse_live_background_work(command, &live_sessions)
            .await?;
        let now = self.now();
        if !command["limitRecovery"].is_null() {
            self.refuse_stale_limit_recovery(command, thread, &now)
                .await?;
        }
        let mut updated = updated_metadata(command, thread, &now);
        if let Some(linked) = command.get("linkedPullRequest") {
            let changes = self.replaced_linked_pull_request(thread, linked, &now);
            updated = spread(&updated, changes);
        }
        self.emit_updated_thread(
            command,
            &UpdatedThread {
                event_type: "thread.metadata-updated",
                thread,
                updated: &updated,
                now: &now,
            },
            events,
            effects,
        );
        if command["regenerateTitle"] == true {
            effects.push(pending_thread_title_generation_effect(
                command_id(command),
                thread_id,
                json!({"type": "regenerate"}),
            ));
        }
        self.detach_live_sessions(
            command,
            &live_sessions,
            DetachReason::WorkspaceChanged,
            &now,
            events,
            effects,
        );
        Ok(())
    }
}

#[cfg(test)]
mod limit_recovery_tests;
#[cfg(test)]
mod tests;
