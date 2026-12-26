//! `open`: reuses the live session or starts one, one caller at a time per session.

use std::collections::HashSet;
use std::io;
use std::sync::Arc;

use futures::future::BoxFuture;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::ProviderAdapterV2OpenSessionInput;
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2, ProviderAdapterV2SessionRuntime,
};
use serde_json::json;

use super::admission::AdmitInput;
use super::errors::{interrupt_cause, text_cause};
use super::event_subscribers::EventSubscribers;
use super::exposed_runtime::ExposedRuntime;
use super::fibers::{Interrupt, Stopped};
use super::live_sessions::{
    IdleTimer, LinkedEnvironments, LiveSessionEntry, OrderedMap, SessionRuntime,
};
use super::manager::Manager;
use super::mcp_credentials::PreparedMcpCredential;
use super::release_entry::{ReleaseEntryInput, log_release_failure};
use super::release_records::ProviderSessionEventType;
use super::{
    Cause, OpenProviderSessionInput, ProviderSessionManagerV2Error, ProviderSessionManagerV2Result,
    ProviderSessionReleaseReason, ProviderWorkspaceMissingError,
};
use crate::run_execution_service::RunExecutionCause;

type Opened = Arc<dyn ProviderAdapterV2SessionRuntime>;
type Step<T> = Result<T, Stopped<ProviderSessionManagerV2Error>>;

impl Manager {
    pub(super) fn open(
        self: &Arc<Self>,
        input: OpenProviderSessionInput,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<Opened>> {
        let manager = Arc::clone(self);
        self.owned.run(move |interrupt| async move {
            let interrupted = open_error(&input, Some(interrupt_cause()));
            let key = input.provider_session_id.clone();
            let open = manager.open_locked(input, &interrupt);
            let opened = interrupt.locked(&manager.session_open, key, open);
            opened.await.map_err(|stopped| match stopped {
                Stopped::Interrupted => interrupted,
                Stopped::Failed(error) => error,
            })
        })
    }

    async fn open_locked(
        self: &Arc<Self>,
        input: OpenProviderSessionInput,
        interrupt: &Interrupt,
    ) -> Step<Opened> {
        self.check_workspace(&input, interrupt).await?;
        let provider_session_id = &input.provider_session_id;
        if let Some(live) = self.sessions.get(provider_session_id) {
            (interrupt.run(self.release_for_linked_environments(&live))).await?;
        }
        if let Some(existing) = self.sessions.get(provider_session_id) {
            return self.reuse_session(&input, &existing, interrupt).await;
        }
        self.start_session(input, interrupt).await
    }

    async fn check_workspace(
        &self,
        input: &OpenProviderSessionInput,
        interrupt: &Interrupt,
    ) -> Step<()> {
        let Some(cwd) = &input.runtime_policy.cwd else {
            return Ok(());
        };
        let stat = interrupt.run(self.services.file_system.is_directory(cwd));
        let is_directory = match stat.await? {
            Ok(is_directory) => is_directory,
            Err(error) => error.kind() != io::ErrorKind::NotFound,
        };
        if is_directory {
            return Ok(());
        }
        let missing = ProviderWorkspaceMissingError {
            thread_id: input.thread_id.clone(),
            cwd: cwd.clone(),
        };
        Err(ProviderSessionManagerV2Error::WorkspaceMissing(missing).into())
    }

    async fn reuse_session(
        self: &Arc<Self>,
        input: &OpenProviderSessionInput,
        existing: &LiveSessionEntry,
        interrupt: &Interrupt,
    ) -> Step<Opened> {
        let runtime = &existing.runtime;
        if !existing.is_attached(&input.thread_id) {
            if !existing.supports_multiple_provider_threads {
                let cause = text_cause(format!(
                    "Provider {} does not support attaching multiple app threads to one session.",
                    runtime.driver
                ));
                return Err(open_error(input, Some(cause)).into());
            }
            let clear = self.services.agent_scope.clear(input.thread_id.clone());
            interrupt.run(clear).await?;
        }
        let provider_session_id = &input.provider_session_id;
        self.ensure_thread_attached(
            provider_session_id,
            &input.thread_id,
            &runtime.instance_id,
            interrupt,
        )
        .await?;
        self.touch_activity(provider_session_id, false);
        Ok(Arc::clone(&existing.exposed_runtime) as Opened)
    }

    async fn start_session(
        self: &Arc<Self>,
        mut input: OpenProviderSessionInput,
        interrupt: &Interrupt,
    ) -> Step<Opened> {
        let instance_id = input.model_selection.instance_id.clone();
        let adapter = interrupt
            .run(self.services.registry.get(&instance_id))
            .await?;
        let adapter = adapter.map_err(|error| {
            let cause = json!({ "_tag": error.tag(), "message": error.to_string() });
            open_error(&input, Some(RunExecutionCause(cause)))
        })?;
        let on_waiting = input.on_waiting_for_capacity.take();
        let admit = self.admit(AdmitInput {
            instance_id: instance_id.clone(),
            driver: adapter.driver().to_owned(),
            provider_session_id: input.provider_session_id.clone(),
            cwd: match &input.runtime_policy.cwd {
                Some(cwd) => cwd.clone(),
                None => current_dir(),
            },
            supports_shared_processes: adapter.supports_shared_processes() == Some(true),
            on_waiting,
        });
        let ticket = interrupt.run(admit).await?;
        let linked_environments = interrupt.run(self.read_linked_environments()).await?;
        let prepare = self.prepare_mcp_session(&input.thread_id, &instance_id);
        let prepared = interrupt.run(prepare).await?;
        let runtime = match self.open_session(&input, &*adapter, interrupt).await {
            Ok(runtime) => runtime,
            Err(stopped) => {
                // Whoever issued it: an open that reused it can be the last one that has it.
                if let (Some(mcp_credential_id), _) = prepared.give_up() {
                    self.revoke_unless_used(&input.thread_id, &mcp_credential_id)
                        .await;
                }
                return Err(match stopped {
                    Stopped::Interrupted => Stopped::Interrupted,
                    Stopped::Failed(error) => open_error(&input, Some(error.into())).into(),
                });
            }
        };
        let entry = self.publish(&input, runtime, linked_environments, prepared);
        self.record_attached(&entry, &input.thread_id, interrupt)
            .await?;
        ticket.settle_opened();
        self.start_event_pump(&entry);
        self.schedule_idle_release_internal(&input.provider_session_id, false);
        Ok(entry.exposed_runtime)
    }

    /// `adapter.openSession` behind the installation gate. Dropping it ends what the adapter
    /// started, so a stopped open needs no close.
    async fn open_session(
        &self,
        input: &OpenProviderSessionInput,
        adapter: &dyn ProviderAdapterV2,
        interrupt: &Interrupt,
    ) -> Result<Opened, Stopped<ProviderAdapterV2Error>> {
        let clear = self.services.agent_scope.clear(input.thread_id.clone());
        interrupt.run(clear).await?;
        let prompt_suggestions = interrupt.run(self.prompt_suggestions_enabled()).await?;
        let opening = adapter.open_session(ProviderAdapterV2OpenSessionInput {
            thread_id: input.thread_id.clone(),
            provider_session_id: input.provider_session_id.clone(),
            model_selection: input.model_selection.clone(),
            runtime_policy: input.runtime_policy.clone(),
            prompt_suggestions: Some(prompt_suggestions),
            resume_from_session: input.resume_from_session.clone(),
            initial_native_thread_id: input.initial_native_thread_id.clone(),
            initial_provider_item_identity_version: input.initial_provider_item_identity_version,
        });
        let gate = &self.services.installation_gate;
        interrupt
            .attempt(gate.execute(&input.model_selection.instance_id, opening))
            .await
    }

    /// Puts the session into the live map, then lets go of its credential's reservation.
    fn publish(
        self: &Arc<Self>,
        input: &OpenProviderSessionInput,
        runtime: Opened,
        opened_with_linked_environments: LinkedEnvironments,
        prepared: PreparedMcpCredential,
    ) -> LiveSessionEntry {
        let runtime = SessionRuntime::new(runtime);
        let event_subscribers = Arc::new(EventSubscribers::default());
        let mut mcp_credential_id_by_thread = OrderedMap::default();
        if let Some(mcp_credential_id) = prepared.mcp_credential_id() {
            mcp_credential_id_by_thread.insert(&input.thread_id, mcp_credential_id.to_owned());
        }
        let sessions = &runtime.provider_session()["capabilities"]["sessions"];
        let entry = LiveSessionEntry {
            revision: 0,
            attached_thread_ids: vec![input.thread_id.clone()],
            loaded_provider_thread_key_by_thread: OrderedMap::default(),
            opened_with_linked_environments,
            linked_environments_by_thread: OrderedMap::default(),
            mcp_credential_id_by_thread,
            supports_multiple_provider_threads: sessions["supportsMultipleProviderThreadsPerSession"]
                == true,
            exposed_runtime: ExposedRuntime::new(self, &runtime, &event_subscribers),
            runtime,
            event_subscribers,
            request_event_permit: Arc::default(),
            idle: IdleTimer::new(self.now()),
            busy_turns: HashSet::new(),
            pinned_since_ms: None,
            idle_thread_unloads: OrderedMap::default(),
        };
        self.sessions.insert(entry.clone());
        drop(prepared);
        entry
    }

    /// Stores the attachment. A stop releases the session: no event pump or idle timer exists to
    /// clean up yet.
    async fn record_attached(
        self: &Arc<Self>,
        entry: &LiveSessionEntry,
        thread_id: &str,
        interrupt: &Interrupt,
    ) -> Step<()> {
        let runtime = &entry.runtime;
        let payload = runtime.provider_session();
        let thread_ids = [thread_id.to_owned()];
        let written = self.write_provider_session_events(
            runtime,
            &thread_ids,
            ProviderSessionEventType::Attached,
            &payload,
        );
        let Err(stopped) = interrupt.attempt(written).await else {
            return Ok(());
        };
        let (reason, detail) = match &stopped {
            Stopped::Interrupted => (
                ProviderSessionReleaseReason::ManualShutdown,
                "The provider session start was interrupted.",
            ),
            Stopped::Failed(_) => (
                ProviderSessionReleaseReason::RuntimeError,
                "Failed to persist the provider-session attachment.",
            ),
        };
        let provider_session_id = &runtime.provider_session_id;
        let release = self.release_entry(ReleaseEntryInput {
            detail: Some(detail.to_owned()),
            ..ReleaseEntryInput::new(provider_session_id, reason)
        });
        log_release_failure(provider_session_id, release.await);
        Err(match stopped {
            Stopped::Interrupted => Stopped::Interrupted,
            Stopped::Failed(cause) => Stopped::Failed(ProviderSessionManagerV2Error::Activity {
                provider_session_id: provider_session_id.clone(),
                cause: Some(cause),
            }),
        })
    }
}

fn open_error(
    input: &OpenProviderSessionInput,
    cause: Option<Cause>,
) -> ProviderSessionManagerV2Error {
    ProviderSessionManagerV2Error::Open {
        instance_id: input.model_selection.instance_id.clone(),
        provider_session_id: input.provider_session_id.clone(),
        cause,
    }
}

/// `process.cwd()`
fn current_dir() -> String {
    let current = std::env::current_dir().unwrap_or_default();
    current.to_string_lossy().into_owned()
}
