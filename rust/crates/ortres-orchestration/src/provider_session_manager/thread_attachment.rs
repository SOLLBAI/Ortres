//! Which threads a session serves, and which turns keep it busy.

use std::sync::Arc;

use futures::future::BoxFuture;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use serde_json::{Value, json};

use super::fibers::{Interrupt, Stopped};
use super::live_sessions::{LiveSessionEntry, SessionRuntime};
use super::manager::Manager;
use super::mcp_credentials::PreparedMcpCredential;
use super::release_records::ProviderSessionEventType;
use super::{Cause, ProviderSessionManagerV2Error, busy_turn_key, busy_turn_prefix};

/// What a start, continuation or compaction says of its turn.
#[derive(Debug, Clone)]
pub(super) struct BusyTurnInput {
    pub(super) thread_id: String,
    pub(super) provider_thread: Value,
    pub(super) run_ordinal: u64,
    pub(super) run_id: String,
}

impl BusyTurnInput {
    fn provider_thread_id(&self) -> &str {
        self.provider_thread["id"].as_str().unwrap_or_default()
    }
}

/// `hasBusyTurn`
pub(super) fn has_busy_turn(entry: &LiveSessionEntry, provider_thread_id: &str) -> bool {
    let prefix = busy_turn_prefix(provider_thread_id);
    entry
        .busy_turns
        .iter()
        .any(|turn| turn.starts_with(&prefix))
}

fn activity_error(provider_session_id: &str, cause: Cause) -> ProviderSessionManagerV2Error {
    ProviderSessionManagerV2Error::Activity {
        provider_session_id: provider_session_id.to_owned(),
        cause: Some(cause),
    }
}

impl Manager {
    /// `threadAttachmentKey`
    pub(super) fn thread_attachment_key(
        provider_session_id: &str,
        thread_id: &str,
    ) -> (String, String) {
        (provider_session_id.to_owned(), thread_id.to_owned())
    }

    /// `attachThread`: the session, when this call attached the thread to it.
    fn attach_thread(
        &self,
        provider_session_id: &str,
        thread_id: &str,
    ) -> Option<Arc<SessionRuntime>> {
        let attached = self.sessions.update(provider_session_id, |entry| {
            if entry.is_attached(thread_id) {
                return None;
            }
            entry.attached_thread_ids.push(thread_id.to_owned());
            Some(Arc::clone(&entry.runtime))
        });
        attached.flatten()
    }

    /// `removeThreadAttachment`
    fn remove_thread_attachment(&self, runtime: &Arc<SessionRuntime>, thread_id: &str) {
        self.sessions.update_same(runtime, |entry| {
            if entry.is_attached(thread_id) {
                entry.attached_thread_ids.retain(|id| id != thread_id);
                entry.loaded_provider_thread_key_by_thread.remove(thread_id);
                entry.linked_environments_by_thread.remove(thread_id);
            }
        });
    }

    /// `ensureThreadAttached`. An interrupt undoes what this call did before it returns, so run it
    /// in [`super::fibers::OwnedWork`].
    pub(super) async fn ensure_thread_attached(
        &self,
        provider_session_id: &str,
        thread_id: &str,
        provider_instance_id: &str,
        interrupt: &Interrupt,
    ) -> Result<(), Stopped<ProviderSessionManagerV2Error>> {
        let key = Self::thread_attachment_key(provider_session_id, thread_id);
        // Lock attach through rollback so concurrent attaches cannot observe an attachment about
        // to be undone.
        let attach = async {
            let Some(runtime) = self.attach_thread(provider_session_id, thread_id) else {
                return Ok(());
            };
            let mut prepared = None;
            let attached = self
                .finish_attach(
                    &runtime,
                    thread_id,
                    provider_instance_id,
                    interrupt,
                    &mut prepared,
                )
                .await;
            let credential = prepared.map(PreparedMcpCredential::give_up);
            let live = self.sessions.get(provider_session_id);
            if !live.is_some_and(|live| live.is_same_session(&runtime)) {
                // The release did not see this credential, or left it because it was reserved.
                if let Some((Some(mcp_credential_id), _)) = credential {
                    self.revoke_unless_used(thread_id, &mcp_credential_id).await;
                }
            } else if attached.is_err() {
                self.undo_attach(&runtime, thread_id, credential).await;
            }
            attached
        };
        interrupt.locked(&self.thread_attachment, key, attach).await
    }

    async fn finish_attach(
        &self,
        runtime: &Arc<SessionRuntime>,
        thread_id: &str,
        provider_instance_id: &str,
        interrupt: &Interrupt,
        prepared: &mut Option<PreparedMcpCredential>,
    ) -> Result<(), Stopped<ProviderSessionManagerV2Error>> {
        let provider_session_id = &runtime.provider_session_id;
        let prepare = self.prepare_mcp_session(thread_id, provider_instance_id);
        let credential = prepared.insert(interrupt.run(prepare).await?);
        if let Some(mcp_credential_id) = credential.mcp_credential_id() {
            self.sessions.update(provider_session_id, |entry| {
                (entry.mcp_credential_id_by_thread).insert(thread_id, mcp_credential_id.to_owned());
            });
        }
        if let Some(entry) = self.sessions.get(provider_session_id) {
            let payload = entry.runtime.provider_session();
            let thread_ids = [thread_id.to_owned()];
            let written = self.write_provider_session_events(
                &entry.runtime,
                &thread_ids,
                ProviderSessionEventType::Attached,
                &payload,
            );
            let written = interrupt.run(written).await?;
            written.map_err(|cause| activity_error(provider_session_id, cause))?;
        }
        Ok(())
    }

    /// The `onError` of `ensureThreadAttached`.
    async fn undo_attach(
        &self,
        runtime: &Arc<SessionRuntime>,
        thread_id: &str,
        credential: Option<(Option<String>, bool)>,
    ) {
        self.remove_thread_attachment(runtime, thread_id);
        let Some((mcp_credential_id, issued)) = credential else {
            return;
        };
        // Other live processes hold reused MCP credentials; revocation would break their clients.
        if !issued {
            return;
        }
        let mcp_credential_id = mcp_credential_id.as_deref();
        let reserved = mcp_credential_id.is_some_and(|id| self.mcp.is_reserved(thread_id, id));
        let held_elsewhere = self.sessions.values().iter().any(|other| {
            let held = other.mcp_credential_id_by_thread.get(thread_id);
            !other.is_same_session(runtime)
                && (other.is_attached(thread_id)
                    || (mcp_credential_id.is_some()
                        && held.map(String::as_str) == mcp_credential_id))
        });
        if !reserved && !held_elsewhere {
            self.clear_mcp_session(thread_id, mcp_credential_id).await;
        }
    }

    /// `markBusy`: marks only the session this runtime belongs to, since a released or replaced
    /// one must not gain a busy turn that never ends. Answers whether the turn was marked.
    pub(super) async fn mark_busy(&self, runtime: &Arc<SessionRuntime>, turn_key: &str) -> bool {
        let marked = self.sessions.update_same(runtime, |entry| {
            entry.busy_turns.insert(turn_key.to_owned());
            entry.pinned_since_ms = None;
            entry.idle.with(|idle| idle.generation += 1);
            Arc::clone(&entry.idle)
        });
        match marked {
            Some(idle) => {
                idle.cancel().await;
                true
            }
            None => false,
        }
    }

    /// `markIdle`
    pub(super) fn mark_idle(
        self: &Arc<Self>,
        provider_session_id: &str,
        provider_thread_id: &str,
        run_ordinal: u64,
    ) {
        self.sessions.update(provider_session_id, |entry| {
            (entry.busy_turns).remove(&busy_turn_key(provider_thread_id, run_ordinal));
        });
        self.schedule_idle_release_internal(provider_session_id, false);
        self.schedule_thread_unload(provider_session_id, provider_thread_id);
    }

    /// `observeActivity(ensureThreadAttached(…))`: a failed attach is logged and the call goes on.
    pub(super) async fn observe_attach(
        &self,
        runtime: &SessionRuntime,
        thread_id: &str,
        interrupt: &Interrupt,
    ) -> Result<(), Stopped<ProviderAdapterV2Error>> {
        let provider_session_id = &runtime.provider_session_id;
        let attached = self
            .ensure_thread_attached(
                provider_session_id,
                thread_id,
                &runtime.instance_id,
                interrupt,
            )
            .await;
        match attached {
            Ok(()) => Ok(()),
            Err(Stopped::Interrupted) => Err(Stopped::Interrupted),
            Err(Stopped::Failed(error)) => {
                tracing::warn!(
                    provider_session_id,
                    cause = ?error.to_cause(),
                    "orchestration-v2.driver-session.activity-failed"
                );
                Ok(())
            }
        }
    }

    /// `busyTurn`: a start, continuation or compaction keeps the session busy until its
    /// `turn.terminal`. A failed or stopped one may omit that, so it clears its turn itself.
    pub(super) fn busy_turn(
        self: &Arc<Self>,
        runtime: &Arc<SessionRuntime>,
        input: BusyTurnInput,
        run: impl FnOnce(&SessionRuntime) -> BoxFuture<'static, Result<(), ProviderAdapterV2Error>>
        + Send
        + 'static,
    ) -> BoxFuture<'static, Result<(), ProviderAdapterV2Error>> {
        let manager = Arc::clone(self);
        let runtime = Arc::clone(runtime);
        self.owned.run(move |interrupt| async move {
            let started = manager
                .run_busy_turn(&runtime, &input, run, &interrupt)
                .await;
            started.map_err(adapter_error)
        })
    }

    async fn run_busy_turn(
        self: &Arc<Self>,
        runtime: &Arc<SessionRuntime>,
        input: &BusyTurnInput,
        run: impl FnOnce(&SessionRuntime) -> BoxFuture<'static, Result<(), ProviderAdapterV2Error>>
        + Send
        + 'static,
        interrupt: &Interrupt,
    ) -> Result<(), Stopped<ProviderAdapterV2Error>> {
        self.observe_attach(runtime, &input.thread_id, interrupt)
            .await?;
        let provider_session_id = &runtime.provider_session_id;
        let hold = self.hold_thread_loaded(
            provider_session_id,
            &input.thread_id,
            &input.provider_thread,
        );
        interrupt.run(hold).await?;
        let provider_thread_id = input.provider_thread_id();
        let turn_key = busy_turn_key(provider_thread_id, input.run_ordinal);
        // A release between attach and mark_busy leaves nothing to mark: fail the start instead of
        // running it on a runtime being torn down.
        if !self.mark_busy(runtime, &turn_key).await {
            return Err(Stopped::Failed(ProviderAdapterV2Error::TurnStart {
                driver: runtime.driver.clone(),
                thread_id: input.thread_id.clone(),
                provider_thread_id: provider_thread_id.to_owned(),
                run_id: input.run_id.clone(),
                cause: Some(Box::new(json!(
                    "The provider session was released while the turn started."
                ))),
                refused_before_prompt: None,
            }));
        }
        let mark = BusyMark {
            manager: self,
            runtime,
            input,
        };
        let started = interrupt.attempt(run(runtime)).await;
        if started.is_ok() {
            // The turn's `turn.terminal` clears it.
            std::mem::forget(mark);
        }
        started
    }
}

/// The release of `busyTurn`, for a start that failed, stopped or panicked.
struct BusyMark<'a> {
    manager: &'a Arc<Manager>,
    runtime: &'a Arc<SessionRuntime>,
    input: &'a BusyTurnInput,
}

impl Drop for BusyMark<'_> {
    fn drop(&mut self) {
        self.manager.mark_idle(
            &self.runtime.provider_session_id,
            self.input.provider_thread_id(),
            self.input.run_ordinal,
        );
        // A failed start can leave its native thread gone (Claude rejecting a resume), so the next
        // start must ask the adapter to resume it again.
        (self.manager).forget_provider_thread_loaded(self.runtime, &self.input.thread_id);
    }
}

pub(super) fn adapter_error(stopped: Stopped<ProviderAdapterV2Error>) -> ProviderAdapterV2Error {
    match stopped {
        Stopped::Interrupted => ProviderAdapterV2Error::Interrupted,
        Stopped::Failed(error) => error,
    }
}
