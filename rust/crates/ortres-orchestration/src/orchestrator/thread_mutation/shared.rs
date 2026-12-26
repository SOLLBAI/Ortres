//! What several types of `dispatchThreadMutation` do.

use ortres_shared::date_parse::date_parse;
use ortres_store::payload_scalars::format_iso_millis;

use crate::orchestrator::prelude::*;

/// Why a command detaches the live sessions of its thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DetachReason {
    Archived,
    Settled,
    WorkspaceChanged,
    RuntimeModeChanged,
    SelectionChanged,
}

impl DetachReason {
    fn detail(self) -> &'static str {
        match self {
            Self::Archived => "Thread archived.",
            Self::Settled => "Thread settled.",
            Self::WorkspaceChanged => "Workspace changed.",
            Self::RuntimeModeChanged => "Runtime mode changed.",
            Self::SelectionChanged => "Provider or model selection changed.",
        }
    }
}

/// The thread before and after a command, and the event that says so.
pub(super) struct UpdatedThread<'a> {
    pub event_type: &'a str,
    pub thread: &'a Value,
    pub updated: &'a Value,
    pub now: &'a str,
}

/// A provider session that a command may still have to detach.
pub(super) fn is_live_session(session: &&Value) -> bool {
    !matches!(text(session, "status"), Some("stopped" | "error"))
}

/// An encoded `DateTime` in the form the contract stores, `None` when it is no time.
pub(super) fn encoded_time(time: &str) -> Option<String> {
    date_parse(time).map(format_iso_millis)
}

/// Refuses settle, unsettle, snooze, unsnooze, auto-settle.set, pin, unpin, pin.reorder,
/// active.reorder and pull-request.sync on an archived thread.
pub(super) fn refuse_archived(command: &Value, thread: &Value) -> Dispatched {
    if thread["archivedAt"].is_null() {
        return Ok(());
    }
    let thread_id = required(command, "threadId");
    Err(dispatch_error(
        command,
        format!("Thread {thread_id} is archived."),
    ))
}

impl Orchestrator {
    /// Emits `change`, frees the files of a guest share that ended with it, and
    /// tells the provider session a title that a rename or a finished regeneration changed.
    ///
    /// These do more or less than this: an archive, a settle, a pull request link's own sync, a
    /// watch's sync and `checks-reopen`. A `thread.metadata.update` with `regenerateTitle: true`
    /// also adds `pendingThreadTitleGenerationEffect`, and a `thread.model-selection.set` can add
    /// `provider-session.apply-model-selection`.
    pub(super) fn emit_updated_thread(
        &self,
        command: &Value,
        change: &UpdatedThread<'_>,
        events: &mut Events,
        effects: &mut Effects,
    ) {
        let UpdatedThread {
            event_type,
            thread,
            updated,
            now,
        } = *change;
        self.emit(
            events,
            command,
            json!({
                "type": event_type,
                "threadId": command["threadId"],
                "providerInstanceId": updated["providerInstanceId"],
                "occurredAt": now,
                "payload": updated,
            }),
        );
        self.release_guest_attachments(
            command,
            thread.get("guestShare"),
            updated.get("guestShare"),
            effects,
        );
        // Queued even while no session is live: it runs after any in-flight turn start publishes
        // one.
        if matches!(
            command_type(command),
            "thread.metadata.update" | "thread.title.regeneration.complete"
        ) && updated["title"] != thread["title"]
        {
            effects.push(PendingOrchestrationEffectV2 {
                id: format!(
                    "effect:{}:provider-session.apply-thread-title",
                    command_id(command)
                ),
                command_id: command_id(command).to_owned(),
                thread_id: required(command, "threadId").to_owned(),
                request: OrchestrationEffectRequestV2::ProviderSessionApplyThreadTitle {
                    title: required(updated, "title").to_owned(),
                },
                available_at: None,
            });
        }
    }

    /// [`Self::refuse_session_background_work`] over every provider thread of the thread: the
    /// provider context holds only the active and target ones, and a session kept busy by an
    /// earlier queued hand-off owns neither.
    pub(super) async fn refuse_live_background_work(
        &self,
        command: &Value,
        live_sessions: &[Value],
    ) -> Dispatched {
        if live_sessions.is_empty() {
            return Ok(());
        }
        let records = self
            .projection_store
            .get_thread_records(
                required(command, "threadId"),
                &[ProjectionRecordField::ProviderThreads],
                ProjectionRecordFilter {
                    omit_settled_subagent_records: true,
                    ..ProjectionRecordFilter::default()
                },
            )
            .await
            .map_err(map_dispatch_error(command))?;
        self.refuse_session_background_work(command, live_sessions, &records.provider_threads)
            .await
    }

    /// Refuses to detach a session whose background work the change would end.
    pub(super) async fn refuse_session_background_work(
        &self,
        command: &Value,
        live_sessions: &[Value],
        provider_threads: &[Value],
    ) -> Dispatched {
        for session in live_sessions {
            if self
                .session_has_background_work(session, provider_threads)
                .await
            {
                return Err(dispatch_error(
                    command,
                    "The current session is still running background agents or commands, and this change would end them. Wait for them to finish, or press Stop, then try again.",
                ));
            }
        }
        Ok(())
    }

    /// Detaches `live_sessions`. It comes after every other event of the command.
    pub(super) fn detach_live_sessions(
        &self,
        command: &Value,
        live_sessions: &[Value],
        reason: DetachReason,
        now: &str,
        events: &mut Events,
        effects: &mut Effects,
    ) {
        for session in live_sessions {
            let session_id = required(session, "id");
            self.emit(
                events,
                command,
                json!({
                    "type": "provider-session.detached",
                    "threadId": command["threadId"],
                    "driver": session["driver"],
                    "providerInstanceId": session["providerInstanceId"],
                    "occurredAt": now,
                    "payload": {
                        "providerSessionId": session_id,
                        "detachedAt": now,
                        "reason": reason.detail(),
                    },
                }),
            );
            effects.push(PendingOrchestrationEffectV2 {
                id: format!(
                    "effect:{}:provider-session.detach:{session_id}",
                    command_id(command)
                ),
                command_id: command_id(command).to_owned(),
                thread_id: required(command, "threadId").to_owned(),
                request: OrchestrationEffectRequestV2::ProviderSessionDetach {
                    provider_session_id: session_id.to_owned(),
                    detail: Some(reason.detail().to_owned()),
                    // Terminal detaches revoke MCP credentials; reattachments need other detach
                    // reasons to preserve them.
                    revoke_mcp_credential: (reason == DetachReason::Archived).then_some(true),
                },
                available_at: None,
            });
        }
    }
}
