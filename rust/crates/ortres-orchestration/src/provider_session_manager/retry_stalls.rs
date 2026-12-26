//! `makeRetryStallWatch`: stops a turn whose provider announced a retry and never resumed.

use std::sync::Arc;

use ortres_provider::adapter_event::ProviderAdapterV2Event;

use super::live_sessions::LiveSessionEntry;
use super::manager::Manager;

/// A turn item of type `error` with a provider thread, a provider turn and `retry`.
pub(super) type ProviderRetryItem = serde_json::Value;

/// What `trackProviderRetry` answers.
pub(super) struct TrackedRetry {
    /// The event to go on with: a terminal that a stall caused is reported as the retry's failure.
    pub(super) event: ProviderAdapterV2Event,
    pub(super) armed: Option<ProviderRetryItem>,
    /// A provider turn id.
    pub(super) settled: Option<String>,
}

/// `makeRetryStallWatch(entry)`. The event pump owns it: dropping it ends its timers.
pub(super) struct RetryStallWatch {
    manager: Arc<Manager>,
    entry: LiveSessionEntry,
}

impl RetryStallWatch {
    pub(super) fn new(manager: &Arc<Manager>, entry: &LiveSessionEntry) -> Self {
        Self {
            manager: Arc::clone(manager),
            entry: entry.clone(),
        }
    }

    /// `track`
    pub(super) fn track(&mut self, event: ProviderAdapterV2Event) -> TrackedRetry {
        // X198: track_provider_retry. Without it no retry is ever watched.
        TrackedRetry {
            event,
            armed: None,
            settled: None,
        }
    }

    /// `update`. It must not wait for a stop it started: the terminal of that stop comes through
    /// the pump that calls this.
    pub(super) async fn update(&mut self, tracked: &TrackedRetry) {
        if tracked.armed.is_none() && tracked.settled.is_none() {
            return;
        }
        todo!("X198: update_retry_stall")
    }
}
