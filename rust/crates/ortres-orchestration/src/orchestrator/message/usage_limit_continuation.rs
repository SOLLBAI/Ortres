use ortres_shared::date_parse::date_parse;
use ortres_store::payload_scalars::format_iso_millis;

use crate::orchestrator::message::manual_continuation::has_pending_request;
use crate::orchestrator::prelude::*;
use crate::orchestrator::projection_in_memory::thread_shell_from_projection;

impl Orchestrator {
    /// O:7426–7463: whether the thread still waits for its usage limit to end. When not, it emits
    /// what TypeScript emits there, and the command ends. The command has a
    /// `usageLimitContinuationOfRunId`.
    pub(super) fn usage_limit_continuation_applies(
        &self,
        command: &Value,
        projection: &ThreadRecords,
        events: &mut Events,
    ) -> Dispatched<bool> {
        let thread = &projection.thread;
        let recovery = &thread["limitRecovery"];
        let now = self.services.clock.now();
        let snoozed = !thread["snoozedUntil"].is_null() && millis(thread, "snoozedUntil") > now;
        let asked_for = recovery["autoResume"] == true
            && recovery.get("requestId") == command.get("usageLimitRecoveryRequestId");
        let run = usage_limit_blocked_run(&projection.runs, &projection.turn_items, None);
        let resumes = match run {
            Some(run) => {
                asked_for
                    && !snoozed
                    && run["id"] == command["usageLimitContinuationOfRunId"]
                    && recovery["runId"] == run["id"]
                    && thread["providerInstanceId"] == run["providerInstanceId"]
                    && self.limit_was_reset(projection, run, now)?
                    && thread["archivedAt"].is_null()
                    && thread["deletedAt"].is_null()
                    && text(thread, "settledOverride") != Some("settled")
                    && !has_pending_request(projection)
            }
            None => false,
        };
        if resumes {
            return Ok(true);
        }
        let mut payload = thread.clone();
        // A snoozed thread keeps its wait, and asks again under a new id once it wakes.
        if asked_for && snoozed && recovery["runId"] == command["usageLimitContinuationOfRunId"] {
            payload["limitRecovery"]["requestId"] = json!(command_id(command));
        }
        self.emit(
            events,
            command,
            json!({
                "type": "thread.metadata-updated",
                "threadId": required(command, "threadId"),
                "occurredAt": format_iso_millis(now),
                "payload": payload,
            }),
        );
        Ok(false)
    }

    /// Whether the limit that stopped `run` is still the thread's error, and its reset has passed.
    fn limit_was_reset(
        &self,
        projection: &ThreadRecords,
        run: &Value,
        now: i64,
    ) -> Dispatched<bool> {
        let recovery = &projection.thread["limitRecovery"];
        let failure = latest_root_provider_failure(run, &projection.turn_items);
        let Some(failure) = failure.filter(|failure| {
            text(failure, "class") == Some("usage_limit")
                && recovery.get("resetAt") == failure.get("resetAt")
        }) else {
            return Ok(false);
        };
        let hosts = self.services.change_request_hosts.as_ref();
        let shell = thread_shell_from_projection(projection, hosts, 0)?;
        let reset_is_ahead = text(failure, "resetAt")
            .and_then(date_parse)
            .is_some_and(|reset_at| reset_at > now);
        Ok(text(&shell, "lastErrorClass") == Some("usage_limit") && !reset_is_ahead)
    }
}

#[cfg(test)]
mod tests;
