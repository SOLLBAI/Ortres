//! What several types of `dispatchThreadMutation` do.

use ortres_shared::date_time::date_time_make;
use ortres_store::payload_scalars::format_iso_millis;

use ortres_store::thread_pull_requests::{
    ThreadPullRequestKeySource, normalize_thread_pull_request_key, thread_pull_request_keys_equal,
    thread_pull_requests_of, visible_thread_pull_requests,
};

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
    date_time_make(time).map(format_iso_millis)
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

/// The pull request `command` names, the thread's links, and where among them it is.
pub(super) struct NamedLink {
    pub key: Value,
    pub links: Vec<Value>,
    pub existing: Option<usize>,
}

impl Orchestrator {
    pub(super) fn named_pull_request_link(&self, command: &Value, thread: &Value) -> NamedLink {
        let hosts = self.services.change_request_hosts.as_ref();
        let key =
            normalize_thread_pull_request_key(hosts, &ThreadPullRequestKeySource::from(command));
        let key = json!({"host": key.host, "repository": key.repository, "number": key.number});
        let links = thread_pull_requests_of(hosts, thread);
        let existing = links
            .iter()
            .position(|link| thread_pull_request_keys_equal(hosts, link, &key));
        NamedLink {
            key,
            links,
            existing,
        }
    }

    /// `legacyThreadPullRequestKey`: a thread with only the legacy field reads as one link under it.
    pub(super) fn legacy_pull_request_key(&self, linked: &Value) -> Value {
        let hosts = self.services.change_request_hosts.as_ref();
        thread_pull_requests_of(hosts, &json!({ "linkedPullRequest": linked }))
            .into_iter()
            .next()
            .unwrap_or_default()
    }

    /// Where among `links` the pull request of `key` is shown.
    pub(super) fn watched_link(&self, links: &[Value], key: &Value) -> Option<usize> {
        let hosts = self.services.change_request_hosts.as_ref();
        links.iter().position(|link| {
            text(link, "source") != Some("stack-dismissed")
                && thread_pull_request_keys_equal(hosts, link, key)
        })
    }

    /// `thread` with `pull_requests`, keeping its `linkedPullRequest` while one of them shows it.
    pub(super) fn with_pull_requests(&self, thread: &Value, pull_requests: Vec<Value>) -> Value {
        let hosts = self.services.change_request_hosts.as_ref();
        let linked = &thread["linkedPullRequest"];
        let shown = !linked.is_null() && {
            let key = self.legacy_pull_request_key(linked);
            visible_thread_pull_requests(&pull_requests)
                .iter()
                .any(|link| thread_pull_request_keys_equal(hosts, link, &key))
        };
        let linked = if shown { linked.clone() } else { Value::Null };
        spread(
            thread,
            json!({"pullRequests": pull_requests, "linkedPullRequest": linked}),
        )
    }

    /// The `linkedPullRequest` of a metadata update or a branch sync, which replaces the link the
    /// thread's old one stood for.
    pub(super) fn replaced_linked_pull_request(
        &self,
        thread: &Value,
        linked: &Value,
        now: &str,
    ) -> Value {
        let hosts = self.services.change_request_hosts.as_ref();
        let old = &thread["linkedPullRequest"];
        let replaced: Vec<Value> = [old, linked]
            .into_iter()
            .filter(|linked| !linked.is_null())
            .map(|linked| self.legacy_pull_request_key(linked))
            .collect();
        let mut pull_requests = thread_pull_requests_of(hosts, thread);
        pull_requests.retain(|link| {
            !replaced
                .iter()
                .any(|key| thread_pull_request_keys_equal(hosts, link, key))
        });
        if !linked.is_null() {
            let canonical = &self.services.canonicalize_git_cafe_pull_request_url;
            pull_requests.push(legacy_pull_request_link(
                hosts,
                |url| canonical(url),
                thread,
                linked,
                now,
            ));
        }
        json!({"linkedPullRequest": linked, "pullRequests": pull_requests})
    }

    /// Emits the one link a sync changed, rather than the thread.
    pub(super) fn emit_pull_request_link_updated(
        &self,
        command: &Value,
        thread: &Value,
        link: &Value,
        now: &str,
        events: &mut Events,
    ) {
        self.emit(
            events,
            command,
            json!({
                "type": "thread.pull-request-link-updated",
                "threadId": command["threadId"],
                "providerInstanceId": thread["providerInstanceId"],
                "occurredAt": now,
                "payload": link,
            }),
        );
    }
}
