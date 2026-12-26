//! The event queues of a session's run consumers: `publishToSubscribers`, `failSubscribers`,
//! `interruptSubscribers`, `endSubscribers` and `makeEventSubscription`.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use futures::future::BoxFuture;
use futures::stream;
use ortres_provider::adapter_event::ProviderAdapterV2Event;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2EventSubscription;
use tokio::sync::Notify;

/// `afterDrain`: cleanup for what the queued events can still store after the release.
pub(super) type AfterDrain = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;

type Signal = Result<ProviderAdapterV2Event, ProviderAdapterV2Error>;

/// How a queue ends once it is empty.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    /// `Queue.end`.
    Done,
    /// `Queue.interrupt`.
    Interrupted,
}

#[derive(Default)]
struct QueueState {
    signals: VecDeque<Signal>,
    end: Option<End>,
    /// `subscriberReleaseCleanup`.
    after_drain: Option<AfterDrain>,
}

/// `Queue.Queue<ProviderSessionEventSignal, Cause.Done>` of one consumer.
#[derive(Default)]
struct Subscriber {
    state: Mutex<QueueState>,
    changed: Notify,
}

impl Subscriber {
    fn change(&self, change: impl FnOnce(&mut QueueState)) {
        change(&mut self.state.lock().unwrap_or_else(PoisonError::into_inner));
        self.changed.notify_one();
    }

    /// The next signal; `None` once the stream is over. An interrupt is an error of its own, which
    /// a run leaves to restart recovery: a cleanly ended stream without a terminal fails the run.
    async fn next(&self) -> Option<Signal> {
        loop {
            let changed = self.changed.notified();
            {
                let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                if let Some(signal) = state.signals.pop_front() {
                    if signal.is_err() {
                        state.signals.clear();
                        state.end = Some(End::Done);
                    }
                    return Some(signal);
                }
                match state.end {
                    None => {}
                    Some(End::Done) => return None,
                    Some(End::Interrupted) => {
                        state.end = Some(End::Done);
                        return Some(Err(ProviderAdapterV2Error::Interrupted));
                    }
                }
            }
            changed.await;
        }
    }
}

/// `eventSubscribers` of a session.
#[derive(Default)]
pub(super) struct EventSubscribers(Mutex<Vec<Arc<Subscriber>>>);

impl EventSubscribers {
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Arc<Subscriber>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `publishToSubscribers` of an event.
    pub(super) fn publish(&self, event: &ProviderAdapterV2Event) {
        for subscriber in self.lock().iter() {
            subscriber.change(|queue| {
                if queue.end.is_none() {
                    queue.signals.push_back(Ok(event.clone()));
                }
            });
        }
    }

    /// `failSubscribers`: their queued events come before the failure.
    pub(super) fn fail(&self, error: &ProviderAdapterV2Error, after_drain: &AfterDrain) {
        for subscriber in std::mem::take(&mut *self.lock()) {
            subscriber.change(|queue| {
                queue.after_drain = Some(Arc::clone(after_drain));
                queue.signals.push_back(Err(error.clone()));
            });
        }
    }

    /// `interruptSubscribers`: server shutdown leaves run settlement to restart recovery.
    pub(super) fn interrupt(&self) {
        for subscriber in std::mem::take(&mut *self.lock()) {
            subscriber.change(|queue| {
                queue.signals.clear();
                queue.end = Some(End::Interrupted);
            });
        }
    }

    /// `endSubscribers`: a provider that announced its stop lets consumers drain their queues.
    pub(super) fn end(&self, after_drain: &AfterDrain) {
        for subscriber in std::mem::take(&mut *self.lock()) {
            subscriber.change(|queue| {
                queue.after_drain = Some(Arc::clone(after_drain));
                queue.end = Some(End::Done);
            });
        }
    }

    /// `makeEventSubscription`. The subscription closes when its stream ends or is dropped.
    pub(super) fn subscribe(self: &Arc<Self>) -> ProviderAdapterV2EventSubscription {
        let subscriber = Arc::new(Subscriber::default());
        self.lock().push(Arc::clone(&subscriber));
        let subscription = Arc::new(Subscription {
            subscribers: Arc::downgrade(self),
            subscriber,
        });
        let reading = Reading(Arc::clone(&subscription));
        let events = stream::unfold(reading, |reading| async move {
            let signal = reading.0.subscriber.next().await?;
            if signal.is_err() {
                reading.0.close();
            }
            Some((signal, reading))
        });
        ProviderAdapterV2EventSubscription {
            events: Box::pin(events),
            close: Box::new(move || {
                subscription.close();
                Box::pin(async {})
            }),
        }
    }
}

struct Subscription {
    subscribers: Weak<EventSubscribers>,
    subscriber: Arc<Subscriber>,
}

impl Subscription {
    fn close(&self) {
        let removed = self.subscribers.upgrade().is_some_and(|subscribers| {
            let mut subscribers = subscribers.lock();
            let count = subscribers.len();
            subscribers.retain(|other| !Arc::ptr_eq(other, &self.subscriber));
            subscribers.len() < count
        });
        let mut after_drain = None;
        self.subscriber.change(|queue| {
            if removed {
                queue.signals.clear();
                queue.end = Some(End::Done);
            }
            after_drain = queue.after_drain.take();
        });
        // Detached so the consumer's run failure is not ordered behind release cleanup.
        if let (Some(cleanup), Ok(runtime)) = (after_drain, tokio::runtime::Handle::try_current()) {
            runtime.spawn(cleanup());
        }
    }
}

/// The consumer's hold on the stream: `Stream.ensuring(close)`.
struct Reading(Arc<Subscription>);

impl Drop for Reading {
    fn drop(&mut self) {
        self.0.close();
    }
}
