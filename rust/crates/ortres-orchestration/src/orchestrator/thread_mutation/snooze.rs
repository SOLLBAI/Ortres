use ortres_shared::date_time::date_time_make;
use ortres_store::payload_scalars::format_iso_millis;

use super::shared::{UpdatedThread, refuse_archived};
use crate::orchestrator::prelude::*;

/// The far-future wake stored for an indefinite snooze, so older clients still see it snoozed.
pub(crate) const INDEFINITE_SNOOZE_UNTIL: &str = "9999-12-31T23:59:59.000Z";

fn is_indefinite_snooze(command: &Value) -> bool {
    if command["snoozedIndefinitely"] == true {
        return true;
    }
    let Some(asked) = text(command, "snoozedUntil") else {
        return false;
    };
    match (
        date_time_make(asked),
        date_time_make(INDEFINITE_SNOOZE_UNTIL),
    ) {
        (Some(until), Some(indefinite)) => until == indefinite,
        _ => false,
    }
}

impl Orchestrator {
    /// The wake time of a `thread.snooze`, after every refusal of one.
    async fn snooze_wake_time(&self, command: &Value, now: &str) -> Dispatched<String> {
        use ProjectionRecordField as Field;
        let thread_id = required(command, "threadId");
        let projection = self
            .load_projection_for_command(
                command,
                &[Field::Runs, Field::RuntimeRequests],
                ProjectionRecordFilter {
                    turn_item_types: strings(&[]),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await?;
        let indefinite = is_indefinite_snooze(command);
        let asked = if indefinite {
            INDEFINITE_SNOOZE_UNTIL
        } else {
            required(command, "snoozedUntil")
        };
        let now_millis = date_time_make(now);
        // As numbers: the text of a year past 9999 sorts before this one's.
        let Some(snoozed_until) = date_time_make(asked).filter(|until| Some(*until) > now_millis)
        else {
            return Err(dispatch_error(
                command,
                format!("Thread {thread_id} snooze wake time {asked} is not in the future."),
            ));
        };
        let snoozed_until = format_iso_millis(snoozed_until);
        if projection.runtime_requests.iter().any(|request| {
            text(request, "status") == Some("pending")
                && text(request, "kind") != Some("user_input")
        }) {
            return Err(dispatch_error(
                command,
                format!("Thread {thread_id} has a pending approval and cannot be snoozed."),
            ));
        }
        let queued: Vec<&Value> = projection
            .runs
            .iter()
            .filter(|run| text(run, "status") == Some("queued"))
            .collect();
        if queued.is_empty() {
            return Ok(snoozed_until);
        }
        let message_ids = queued
            .iter()
            .map(|run| required(run, "userMessageId").to_owned())
            .collect();
        let messages = self
            .load_projection_for_command(
                command,
                &[Field::Messages],
                ProjectionRecordFilter {
                    message_ids: Some(message_ids),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await?
            .messages;
        let automatic = |run: &Value| {
            messages.iter().any(|message| {
                message["id"] == run["userMessageId"]
                    && (message.get("notification").is_some()
                        || message.get("delegatedCompletion").is_some())
            })
        };
        let user_runs: Vec<&Value> = queued.into_iter().filter(|run| !automatic(run)).collect();
        if user_runs.is_empty() {
            return Ok(snoozed_until);
        }
        // User work waiting behind a usage limit cannot start until the reset or the user acts.
        let failed = latest_executed_run(&projection.runs)
            .filter(|run| text(run, "status") == Some("failed"));
        if let Some(latest) = failed {
            let mut records = self
                .load_projection_for_command(
                    command,
                    &[Field::TurnItems, Field::ProviderSessions],
                    ProjectionRecordFilter {
                        turn_item_types: strings(&["error"]),
                        turn_item_run_ids: Some(vec![text(latest, "id").map(str::to_owned)]),
                        ..ProjectionRecordFilter::default()
                    },
                )
                .await?;
            records.runs.clone_from(&projection.runs);
            if user_runs.iter().all(|run| {
                usage_limit_holds_queue(&records, required(run, "providerInstanceId"), None)
            }) {
                return Ok(snoozed_until);
            }
        }
        Err(dispatch_error(
            command,
            format!("Thread {thread_id} has a queued run and cannot be snoozed."),
        ))
    }
}

impl Orchestrator {
    /// `thread.snooze` of `dispatchThreadMutation`.
    pub(super) async fn thread_snooze(
        &self,
        command: &Value,
        thread: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        refuse_archived(command, thread)?;
        let now = self.now();
        let indefinite = is_indefinite_snooze(command);
        let snoozed_until = self.snooze_wake_time(command, &now).await?;
        let limit_recovery = if thread["limitRecovery"].is_null() {
            Value::Null
        } else {
            spread(&thread["limitRecovery"], json!({"snooze": false}))
        };
        let mut changes = json!({
            "snoozedUntil": snoozed_until,
            "limitRecovery": limit_recovery,
            "snoozedAt": now,
            "updatedAt": now,
        });
        if indefinite || thread.get("snoozedIndefinitely").is_some() {
            changes["snoozedIndefinitely"] = json!(indefinite);
        }
        // Snoozing again acknowledges the latest wake even at the same time.
        let updated = spread(thread, changes);
        self.emit_updated_thread(
            command,
            &UpdatedThread {
                event_type: "thread.snoozed",
                thread,
                updated: &updated,
                now: &now,
            },
            events,
            effects,
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests;
