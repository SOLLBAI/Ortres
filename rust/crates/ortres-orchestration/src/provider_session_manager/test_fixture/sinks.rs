//! Event sinks that fail, stop or tell about the writes a case is about.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use serde_json::Value;

use super::super::ProviderSessionEventSink;
use super::{Hook, Latch, Pause, Queue};
use crate::event_sink::EventSinkWriteError;
use crate::event_sink::sql_context::SqlEventSink;
use crate::event_sink::write_effect::{
    ConditionalWriteResult, WriteIfProviderThreadOwnerInput, WriteIfRunCurrentInput,
    WriteIfUnchangedInput, WriteWithEffectsInput,
};
use crate::provider_event_ingestor::normalize::ProviderEventSink;

type Written<'a, T> = BoxFuture<'a, Result<T, EventSinkWriteError>>;

/// `FlakyReleaseWrites.failing`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(in super::super) enum FailingReleaseWrites {
    #[default]
    None,
    Session,
    SessionAndRequests,
}

#[derive(Default)]
pub(in super::super) struct FlakyReleaseWrites {
    pub(in super::super) failing: Mutex<FailingReleaseWrites>,
    pub(in super::super) failures: Queue<()>,
    /// `pauseRequestWrites`: `(paused, resume)`.
    pub(in super::super) pause_request_writes: Option<(Latch, Latch)>,
}

impl FlakyReleaseWrites {
    pub(in super::super) fn set_failing(&self, failing: FailingReleaseWrites) {
        *self.failing.lock().unwrap() = failing;
    }

    async fn before_write(&self, events: &[Value]) -> Result<(), EventSinkWriteError> {
        let failing = *self.failing.lock().unwrap();
        let writes_requests = has_type(events, "runtime-request.updated");
        if let Some((paused, resume)) = &self.pause_request_writes
            && writes_requests
        {
            paused.open();
            resume.wait().await;
        }
        let fails = failing != FailingReleaseWrites::None && ends_session(events)
            || failing == FailingReleaseWrites::SessionAndRequests && writes_requests;
        if fails {
            self.failures.offer(());
            return Err(write_error(events));
        }
        Ok(())
    }
}

#[derive(Clone)]
pub(in super::super) enum SinkHook {
    /// `failReleaseEventWrites`
    FailRelease,
    /// `flakyReleaseWrites`
    Flaky(Arc<FlakyReleaseWrites>),
    /// `pauseAttachWrite`
    PauseAttach(Arc<Pause>),
    /// `releaseRecorded`
    ReleaseRecorded(Latch),
    /// `beforeUnchangedWrite`, which runs once, and `beforeTurnItemsWrite`, one before each write
    /// of a turn item, in order.
    BeforeUnchanged {
        before: Arc<Mutex<Option<Hook<()>>>>,
        before_turn_items: Arc<Mutex<VecDeque<Hook<()>>>>,
    },
}

fn has_type(events: &[Value], event_type: &str) -> bool {
    events.iter().any(|event| event["type"] == event_type)
}

/// Whether the events store that a session stopped or failed.
fn ends_session(events: &[Value]) -> bool {
    events.iter().any(|event| {
        let status = &event["payload"]["status"];
        event["type"] == "provider-session.updated" && (status == "stopped" || status == "error")
    })
}

fn write_error(events: &[Value]) -> EventSinkWriteError {
    EventSinkWriteError {
        event_count: i64::try_from(events.len()).unwrap(),
        command_id: None,
        cause: None,
    }
}

/// `layerConfiguredEventSink`
pub(super) struct HookedSink {
    pub(super) inner: Arc<SqlEventSink>,
    pub(super) hook: Option<SinkHook>,
}

impl HookedSink {
    async fn write_hooked(
        &self,
        input: WriteWithEffectsInput,
    ) -> Result<Vec<Value>, EventSinkWriteError> {
        let events = &input.events;
        let mut recorded = None;
        match &self.hook {
            Some(SinkHook::FailRelease) if ends_session(events) => {
                return Err(write_error(events));
            }
            Some(SinkHook::Flaky(flaky)) => flaky.before_write(events).await?,
            Some(SinkHook::PauseAttach(pause)) if has_type(events, "provider-session.attached") => {
                pause.hold_if_armed().await;
            }
            Some(SinkHook::ReleaseRecorded(latch)) if ends_session(events) => {
                recorded = Some(latch);
            }
            _ => {}
        }
        let stored = SqlEventSink::write(&self.inner, input).await?;
        if let Some(recorded) = recorded {
            recorded.open();
        }
        Ok(stored)
    }
}

impl ProviderSessionEventSink for HookedSink {
    fn write(&self, events: Vec<Value>) -> Written<'_, Vec<Value>> {
        Box::pin(self.write_hooked(WriteWithEffectsInput {
            events,
            ..WriteWithEffectsInput::default()
        }))
    }

    fn write_with_effects(&self, input: WriteWithEffectsInput) -> Written<'_, Vec<Value>> {
        ProviderSessionEventSink::write_with_effects(&*self.inner, input)
    }

    fn write_if_provider_thread_unchanged(
        &self,
        input: WriteIfUnchangedInput,
    ) -> Written<'_, ConditionalWriteResult> {
        Box::pin(async move {
            if let Some(SinkHook::BeforeUnchanged { before, .. }) = &self.hook {
                let before = before.lock().unwrap().take();
                if let Some(before) = before {
                    before().await;
                }
            }
            SqlEventSink::write_if_provider_thread_unchanged(&self.inner, input).await
        })
    }

    fn write_if_turn_item_unchanged(
        &self,
        input: WriteIfUnchangedInput,
    ) -> Written<'_, ConditionalWriteResult> {
        Box::pin(async move {
            if let Some(SinkHook::BeforeUnchanged {
                before_turn_items, ..
            }) = &self.hook
            {
                let before = before_turn_items.lock().unwrap().pop_front();
                if let Some(before) = before {
                    before().await;
                }
            }
            SqlEventSink::write_if_turn_item_unchanged(&self.inner, input).await
        })
    }

    fn write_if_subagent_unchanged(
        &self,
        input: WriteIfUnchangedInput,
    ) -> Written<'_, ConditionalWriteResult> {
        ProviderSessionEventSink::write_if_subagent_unchanged(&*self.inner, input)
    }
}

impl ProviderEventSink for HookedSink {
    fn write(&self, input: WriteWithEffectsInput) -> Written<'_, Vec<Value>> {
        Box::pin(self.write_hooked(input))
    }

    fn write_if_run_current(
        &self,
        input: WriteIfRunCurrentInput,
    ) -> Written<'_, ConditionalWriteResult> {
        ProviderEventSink::write_if_run_current(&*self.inner, input)
    }

    fn write_if_provider_thread_owner(
        &self,
        input: WriteIfProviderThreadOwnerInput,
    ) -> Written<'_, ConditionalWriteResult> {
        ProviderEventSink::write_if_provider_thread_owner(&*self.inner, input)
    }
}
