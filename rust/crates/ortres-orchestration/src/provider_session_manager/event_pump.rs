//! `startEventPump`: reads a session's events until it ends. Session-scoped events are stored
//! here; the rest goes to the runs that subscribed.

use std::sync::Arc;

use futures::StreamExt;
use ortres_provider::adapter_event::{
    ProviderAdapterV2Event, ProviderSessionUpdated, TurnTerminal,
};
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2EventStream;
use ortres_provider::provider_failure_text::{ProviderFailureInput, make_provider_failure};
use ortres_shared::orchestration_timing::is_orchestration_v2_work_active;
use serde_json::Value;

use super::live_sessions::LiveSessionEntry;
use super::manager::Manager;
use super::release_entry::{ReleaseEntryInput, log_release_failure};
use super::release_records::ProviderSessionEventType;
use super::released_work::ReleasedWork;
use super::retry_stalls::RetryStallWatch;
use super::{Cause, ProviderSessionReleaseReason, session_scoped_artifact_thread_id};
use crate::command_output_hub::CommandOutputTarget;
use crate::provider_event_ingestor::ProviderEventIngestInput;

struct EventPump {
    manager: Arc<Manager>,
    entry: LiveSessionEntry,
    stopped_by_provider: bool,
    last_session_status: Value,
    retry_stalls: RetryStallWatch,
}

impl Manager {
    pub(super) fn start_event_pump(self: &Arc<Self>, entry: &LiveSessionEntry) {
        let Some(events) = entry.runtime.with(|runtime| runtime.events()) else {
            return;
        };
        let pump = EventPump {
            manager: Arc::clone(self),
            entry: entry.clone(),
            stopped_by_provider: false,
            last_session_status: entry.runtime.provider_session()["status"].clone(),
            retry_stalls: RetryStallWatch::new(self, entry),
        };
        self.fibers.fork(pump.run(events));
    }

    /// `persistProviderSessionUpdate`
    async fn persist_provider_session_update(
        &self,
        entry: &LiveSessionEntry,
        event: &ProviderSessionUpdated,
    ) {
        let runtime = &entry.runtime;
        let current = self.sessions.get(&runtime.provider_session_id);
        let Some(current) = current.filter(|current| current.is_same_session(runtime)) else {
            return;
        };
        let written = self.write_provider_session_events(
            runtime,
            &current.attached_thread_ids,
            ProviderSessionEventType::Updated,
            &event.provider_session,
        );
        if let Err(cause) = written.await {
            tracing::warn!(
                provider_session_id = runtime.provider_session_id,
                ?cause,
                "orchestration-v2.driver-session.status-persist-failed"
            );
        }
    }
}

impl EventPump {
    async fn run(mut self, events: ProviderAdapterV2EventStream) {
        let ended = self.consume(events).await;
        self.release_ended_session(ended).await;
    }

    /// Several adapters never end their event stream, and a parked pump retains the whole session,
    /// so the end of the session ends this too. It first takes the events that are already there.
    async fn consume(
        &mut self,
        mut events: ProviderAdapterV2EventStream,
    ) -> Result<(), ProviderAdapterV2Error> {
        let mut closed = std::pin::pin!(self.entry.runtime.closed());
        loop {
            let event = tokio::select! {
                biased;
                event = events.next() => event,
                () = &mut closed => None,
            };
            match event {
                Some(event) => self.handle(event?).await?,
                None => return Ok(()),
            }
        }
    }

    async fn handle(
        &mut self,
        native_event: ProviderAdapterV2Event,
    ) -> Result<(), ProviderAdapterV2Error> {
        let manager = Arc::clone(&self.manager);
        if manager.shutdown_signal_received() {
            return Ok(());
        }
        match &native_event {
            // Live output bypasses persistence and subscribers so floods cannot delay domain
            // events.
            ProviderAdapterV2Event::CommandOutputDelta(delta) => {
                let target = output_target(&delta.thread_id, &delta.item_id);
                manager
                    .services
                    .command_output
                    .append(&target, &delta.chunk);
                return Ok(());
            }
            // A query process can exit under a live session, after the run's last event.
            ProviderAdapterV2Event::BackgroundWorkLost(lost) => {
                let noted = manager.write_released_work_note(ReleasedWork {
                    thread_id: &lost.thread_id,
                    provider_session_id: &self.entry.runtime.provider_session_id,
                    provider_thread_id: &lost.provider_thread_id,
                    lost_tasks: &lost.tasks,
                    lost_items: &[],
                });
                return noted.await.map_err(|cause| self.event_stream_error(cause));
            }
            ProviderAdapterV2Event::PromptSuggestionUpdated(suggestion) => {
                manager.record_prompt_suggestion(suggestion).await;
                return Ok(());
            }
            _ => {}
        }
        let tracked = self.retry_stalls.track(native_event);
        self.note_activity(&tracked.event);
        self.retry_stalls.update(&tracked).await;
        let event = tracked.event;
        if let ProviderAdapterV2Event::ProviderSessionUpdated(updated) = &event {
            manager
                .persist_provider_session_update(&self.entry, updated)
                .await;
        }
        if let ProviderAdapterV2Event::ProviderThreadUpdated(updated) = &event
            && updated.provider_thread["status"] == "error"
            && let Some(thread_id) = updated.provider_thread["appThreadId"].as_str()
        {
            manager.forget_provider_thread_loaded(&self.entry.runtime, thread_id);
        }
        // Requests and recovered background commands can arrive before a run subscribes.
        match session_scoped_artifact_thread_id(&event) {
            Some(thread_id) => self.ingest_session_scoped(thread_id, &event).await?,
            None => self.entry.event_subscribers.publish(&event),
        }
        if let ProviderAdapterV2Event::TurnItemUpdated(updated) = &event {
            let item = &updated.turn_item;
            let active = (item["status"].as_str()).is_some_and(is_orchestration_v2_work_active);
            if item["type"] == "command_execution" && !active {
                let text = |key: &str| item[key].as_str().unwrap_or_default();
                let target = output_target(text("threadId"), text("id"));
                manager.services.command_output.finish(&target);
            }
        }
        Ok(())
    }

    fn note_activity(&mut self, event: &ProviderAdapterV2Event) {
        let provider_session_id = &self.entry.runtime.provider_session_id;
        // Metadata can change while idle without extending the runtime's lifetime.
        let mut metadata_only = false;
        match event {
            ProviderAdapterV2Event::ProviderSessionUpdated(updated) => {
                let status = &updated.provider_session["status"];
                metadata_only = *status == self.last_session_status;
                self.last_session_status = status.clone();
                if status == "stopped" {
                    self.stopped_by_provider = true;
                }
            }
            ProviderAdapterV2Event::TurnTerminal(terminal) => {
                let (provider_thread_id, run_ordinal) = match terminal {
                    TurnTerminal::Failed(ended) => (&ended.provider_thread_id, ended.run_ordinal),
                    TurnTerminal::Settled(ended) => (&ended.provider_thread_id, ended.run_ordinal),
                };
                (self.manager).mark_idle(provider_session_id, provider_thread_id, run_ordinal);
                return;
            }
            _ => {}
        }
        if !metadata_only {
            self.manager.touch_activity(provider_session_id, true);
        }
    }

    /// Stores the event unless the session left the live map, whose removal takes the same permit.
    async fn ingest_session_scoped(
        &self,
        thread_id: &str,
        event: &ProviderAdapterV2Event,
    ) -> Result<(), ProviderAdapterV2Error> {
        let _permit = self.entry.request_event_permit.lock().await;
        let runtime = &self.entry.runtime;
        let current = self.manager.sessions.get(&runtime.provider_session_id);
        let Some(current) = current.filter(|current| current.is_same_session(runtime)) else {
            return Ok(());
        };
        let needs_attachment = match event {
            ProviderAdapterV2Event::ProviderThreadUpdated(_) => true,
            ProviderAdapterV2Event::TurnItemUpdated(updated) => {
                updated.turn_item["type"] == "command_execution"
            }
            _ => false,
        };
        if needs_attachment && !current.is_attached(thread_id) {
            return Ok(());
        }
        let event = serde_json::to_value(event)
            .map_err(|error| self.event_stream_error(super::manager::message_cause(&error)))?;
        let input = ProviderEventIngestInput {
            provider_session_id: runtime.provider_session_id.clone(),
            provider_instance_id: runtime.instance_id.clone(),
            command_id: None,
            thread_id: thread_id.to_owned(),
            run_id: None,
            node_id: None,
            raw_event_id: None,
            event,
            write_if_run_current: None,
            write_if_provider_thread_owner: None,
        };
        let ingestor = &self.manager.services.provider_event_ingestor;
        match ingestor.ingest_normalized(&input).await {
            Ok(_) => Ok(()),
            Err(error) => Err(self.event_stream_error(error.into())),
        }
    }

    fn event_stream_error(&self, cause: Cause) -> ProviderAdapterV2Error {
        ProviderAdapterV2Error::EventStream {
            driver: self.entry.runtime.driver.clone(),
            provider_session_id: self.entry.runtime.provider_session_id.clone(),
            detached_thread_id: None,
            raised_by_t3: Some(true),
            cause: Some(Box::new(cause.0)),
        }
    }

    /// The end of the stream is the end of the session, unless something else released it.
    async fn release_ended_session(&self, ended: Result<(), ProviderAdapterV2Error>) {
        if self.manager.shutdown_signal_received() {
            return;
        }
        let provider_session_id = &self.entry.runtime.provider_session_id;
        let current = self.manager.sessions.get(provider_session_id);
        if !current.is_some_and(|current| current.is_same_session(&self.entry.runtime)) {
            return;
        }
        let input = if self.stopped_by_provider && ended.is_ok() {
            ReleaseEntryInput {
                graceful_subscribers: true,
                ..ReleaseEntryInput::new(
                    provider_session_id,
                    ProviderSessionReleaseReason::ManualShutdown,
                )
            }
        } else {
            // Subscribers read an interrupt as server shutdown, so keep it for that.
            let error = match ended {
                Err(error) if error != ProviderAdapterV2Error::Interrupted => error,
                _ => self.event_stream_error(super::errors::text_cause(
                    "Provider event stream ended unexpectedly.",
                )),
            };
            // `lastError` is the thread banner, so it gets the same bounded message as a failed
            // turn; the raw cause survives only in the log.
            let cause: Cause = error.clone().into();
            tracing::warn!(
                provider_session_id,
                ?cause,
                "orchestration-v2.provider-session-runtime-failed"
            );
            let failure = make_provider_failure(&ProviderFailureInput {
                cause: Some(&cause.0),
                ..ProviderFailureInput::default()
            });
            ReleaseEntryInput {
                detail: Some(failure.message),
                event_stream_cause: Some(error),
                ..ReleaseEntryInput::new(
                    provider_session_id,
                    ProviderSessionReleaseReason::RuntimeError,
                )
            }
        };
        let released = self.manager.release_entry(input).await;
        log_release_failure(provider_session_id, released);
    }
}

fn output_target(thread_id: &str, item_id: &str) -> CommandOutputTarget {
    CommandOutputTarget {
        thread_id: thread_id.to_owned(),
        item_id: item_id.to_owned(),
    }
}
