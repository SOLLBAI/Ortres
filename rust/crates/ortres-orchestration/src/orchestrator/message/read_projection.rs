use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// O:7328–7532: the thread a message is judged against. `None` when the message no longer
    /// applies; its command is then answered with [`Orchestrator::emit_unchanged_thread`].
    pub(super) async fn read_message_projection(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched<Option<ThreadRecords>> {
        let thread_id = required(command, "threadId");
        // A compacted thread reads every run, but attempts, nodes, messages, provider turns and
        // prompts only for its recent runs and the runs this command names. An idle compaction
        // reads in full: its busy check looks for a delegated result's message under any old run.
        let recent = command.get("idleCompaction").is_none().then(|| {
            let named = [
                "manualContinuationOfRunId",
                "restartContinuationOfRunId",
                "usageLimitContinuationOfRunId",
                "steerFollowUpOfRunId",
            ];
            let dispatch_mode = &command["dispatchMode"];
            let target = matches!(
                text(dispatch_mode, "type"),
                Some("steer_active" | "restart_active")
            )
            .then(|| text(dispatch_mode, "targetRunId"))
            .flatten();
            SinceLastCompaction {
                keep_run_ids: named
                    .iter()
                    .filter_map(|field| text(command, field))
                    .chain(target)
                    .map(str::to_owned)
                    .collect(),
                keep_message_id: required(command, "messageId").to_owned(),
            }
        });
        let mut projection = self
            .get_projection_with_pending_events(thread_id, events, recent)
            .await?;
        let follow_up = command.get("steerFollowUpOfRunId").is_some();
        let dropped = follow_up && !self.steer_follow_up_applies(command, &projection).await?;
        if dropped
            || self
                .is_stale_question_wake(
                    &projection,
                    required(command, "messageId"),
                    command.get("notification"),
                )
                .await?
        {
            self.emit_unchanged_thread(command, events, &projection.thread);
            return Ok(None);
        }
        let active_provider_thread = find(
            &projection.provider_threads,
            text(&projection.thread, "activeProviderThreadId"),
        );
        let selection = command
            .get("modelSelection")
            .unwrap_or(&projection.thread["modelSelection"]);
        // Another provider is handed what ran since it last saw the thread, which can be older than
        // the compaction, so a provider switch reads the whole history.
        if active_provider_thread
            .is_some_and(|thread| thread["providerInstanceId"] != selection["instanceId"])
        {
            projection = self
                .get_projection_with_pending_events(thread_id, events, None)
                .await?;
        }
        if command.get("manualContinuationOfRunId").is_some() {
            self.check_manual_continuation(command, &projection)?;
        }
        if command.get("usageLimitContinuationOfRunId").is_some()
            && !self.usage_limit_continuation_applies(command, &projection, events)?
        {
            return Ok(None);
        }
        let applies = (command.get("restartContinuationOfRunId").is_none()
            || self
                .restart_continuation_applies(command, &projection)
                .await?)
            && (text(command, "idleCompaction") != Some("beforeCacheExpires")
                || self.idle_compaction_applies(command, &projection)?);
        if !applies {
            self.emit_unchanged_thread(command, events, &projection.thread);
            return Ok(None);
        }
        Ok(Some(projection))
    }
}
