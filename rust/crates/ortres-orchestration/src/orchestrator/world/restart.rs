//! A server that ends and starts again on the store of a [`World`].

use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::World;
use crate::effect_worker::test_support::{FakeSettings, worked};
use crate::event_sink::EventSinkWriteError;
use crate::event_sink::sql_context::SqlEventSink;
use crate::event_sink::write_effect::{CommitCommandInput, WriteCause, WriteWithEffectsInput};
use crate::orchestrator::recorded::counted_ids::CountedIds;
use crate::provider_runtime_recovery_service::inputs::RecoveryEvents;
use crate::provider_runtime_recovery_service::test_support::BrokenThread;
use crate::provider_runtime_recovery_service::{
    ProviderRuntimeRecoveryService, ProviderRuntimeRecoveryServices, RecoveryTrigger, layer,
};
use crate::provider_session_manager::ProviderSessionClock;
use crate::sql_client::Clock;

/// The event sink, with ids that count in place of the random ones of the recovery.
struct CountedEvents {
    sink: Arc<SqlEventSink>,
    ids: CountedIds,
}

impl CountedEvents {
    fn count(&self, events: &mut [Value]) {
        for event in events {
            event["id"] = json!(self.ids.count(event["id"].as_str().unwrap()));
        }
    }
}

impl RecoveryEvents for CountedEvents {
    fn commit_command(
        &self,
        mut input: CommitCommandInput,
    ) -> BoxFuture<'_, Result<usize, EventSinkWriteError>> {
        self.count(&mut input.events);
        RecoveryEvents::commit_command(self.sink.as_ref(), input)
    }

    fn write_with_effects(
        &self,
        mut input: WriteWithEffectsInput,
    ) -> BoxFuture<'_, Result<(), EventSinkWriteError>> {
        self.count(&mut input.events);
        RecoveryEvents::write_with_effects(self.sink.as_ref(), input)
    }

    fn with_provider_batch<'a>(
        &'a self,
        work: BoxFuture<'a, Result<(), WriteCause>>,
    ) -> BoxFuture<'a, Result<(), WriteCause>> {
        RecoveryEvents::with_provider_batch(self.sink.as_ref(), work)
    }
}

impl World {
    /// The recovery on the settings and the counted ids of a recorded sequence.
    pub fn recorded_recovery(&self) -> ProviderRuntimeRecoveryService {
        layer(ProviderRuntimeRecoveryServices {
            settings: self.settings.clone(),
            projections: Arc::new(self.sql.clone()),
            event_sink: Arc::new(CountedEvents {
                sink: Arc::clone(&self.sink),
                ids: CountedIds::default(),
            }),
            outbox: self.sink.effect_outbox.clone(),
            now: self.shared_clock(),
        })
    }

    /// The recovery, on settings that continue threads. It fails to read `broken_thread`.
    pub fn recovery(&self, broken_thread: Option<&str>) -> ProviderRuntimeRecoveryService {
        layer(ProviderRuntimeRecoveryServices {
            settings: Arc::new(FakeSettings::continuing(true)),
            projections: Arc::new(BrokenThread {
                sql: self.sql.clone(),
                thread_id: broken_thread.map(str::to_owned),
            }),
            event_sink: self.sink.clone(),
            outbox: self.sink.effect_outbox.clone(),
            now: self.shared_clock(),
        })
    }

    /// One pass of the recovery, a minute after the last operation, which reads every thread.
    pub async fn recovered(&self, trigger: RecoveryTrigger) {
        self.advance(60_000);
        if trigger == RecoveryTrigger::Shutdown {
            self.recovery(None).prepare_for_shutdown().await.unwrap();
        }
        let summary = self.recovery(None).reconcile(trigger).await.unwrap();
        assert!(summary.skipped_threads.is_empty(), "{summary:?}");
        self.settled().await;
    }

    /// The server quits and starts again, and neither pass of the recovery can read `thread_id`.
    /// The run of the thread still says that it runs, so the worker declines to continue it.
    pub async fn restarted_without(&self, thread_id: &str) {
        self.recovery(None).prepare_for_shutdown().await.unwrap();
        for trigger in [RecoveryTrigger::Shutdown, RecoveryTrigger::Startup] {
            self.advance(60_000);
            let summary = self.recovery(Some(thread_id)).reconcile(trigger).await;
            assert_eq!(summary.unwrap().skipped_threads, [thread_id]);
        }
        assert!(self.worked().await.is_empty());
    }

    /// The effect worker does all that waits. Answers the commands that continue runs, for the test
    /// to dispatch.
    pub async fn worked(&self) -> Vec<Value> {
        let outbox = self.sink.effect_outbox.clone();
        let commands = worked(self.sql.clone(), outbox, self.shared_clock()).await;
        self.settled().await;
        commands
    }

    fn shared_clock(&self) -> Clock {
        let clock = self.clock.clone();
        Arc::new(move || clock.now())
    }
}
