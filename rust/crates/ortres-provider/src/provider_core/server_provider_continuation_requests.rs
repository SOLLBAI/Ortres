#![allow(dead_code, clippy::type_complexity)]

//! Port of `packages/provider-core/src/server/ProviderContinuationRequests.ts`.
//!
//! A per-server service carrying provider continuation requests from adapters to the worker that
//! drains them. The default service drops offers and waits forever; `layer` shares an unbounded
//! FIFO queue between producers and the single consumer.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::Value;
use tokio::sync::{Mutex, mpsc};

/// A boxed future standing in for an Effect produced by a continuation callback.
pub type EffectFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// What a dispatched continuation ends with.
pub type DispatchExit = Result<Value, Arc<dyn std::error::Error + Send + Sync>>;

/// `dispatchIfCurrent`: run `effect` only if this request is still the current one. The adapter
/// runs it, so that it can hold its own lock until the dispatch ended.
pub type DispatchIfCurrent =
    Arc<dyn Fn(EffectFuture<DispatchExit>) -> EffectFuture<Option<DispatchExit>> + Send + Sync>;

/// `clearIfCurrent`: clear this request if it is still the current one.
pub type ClearIfCurrent = Arc<dyn Fn() -> EffectFuture<()> + Send + Sync>;

/// `onRunEndedWithoutStarting`: called when the dispatched run ends without starting.
pub type OnRunEndedWithoutStarting = Arc<dyn Fn() -> EffectFuture<()> + Send + Sync>;

/// `delegatedCompletion` inline object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DelegatedCompletion {
    pub parent_run_id: String,
    pub generation: i64,
    pub message_id: String,
}

/// `delivery`: `adapter_buffered` (default) ingests existing CLI output; `message_text` delivers
/// app-owned wake text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContinuationDelivery {
    AdapterBuffered,
    MessageText,
}

impl ContinuationDelivery {
    /// The string values the TS union carries.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AdapterBuffered => "adapter_buffered",
            Self::MessageText => "message_text",
        }
    }
}

/// `ProviderContinuationRequest`: a continuation handed to the server's drain worker.
///
/// `ThreadId`, `ProviderThreadId`, `ProviderDriverKind`, `RunId`, and `MessageId` are branded
/// contract strings; they are carried as `String` because their generated aliases are absent.
/// `OrchestrationV2Notification` is likewise not generated in `ortres-types` and is a JSON value.
#[derive(Clone)]
pub struct ProviderContinuationRequest {
    pub thread_id: String,
    pub provider_thread_id: String,
    pub driver: String,
    pub detail: Option<String>,
    pub notification: Option<Value>,
    pub delegated_completion: Option<DelegatedCompletion>,
    /// Optional backoff before dispatching a retried delegated completion wake.
    pub delay_ms: Option<u64>,
    pub delivery: Option<ContinuationDelivery>,
    pub message_id: Option<String>,
    pub dispatch_if_current: Option<DispatchIfCurrent>,
    pub clear_if_current: Option<ClearIfCurrent>,
    pub on_run_ended_without_starting: Option<OnRunEndedWithoutStarting>,
}

impl ProviderContinuationRequest {
    /// Required `threadId`, `providerThreadId`, `driver`, and `detail` fields; optional fields
    /// stay absent (`None`).
    pub fn new(
        thread_id: impl Into<String>,
        provider_thread_id: impl Into<String>,
        driver: impl Into<String>,
        detail: Option<String>,
    ) -> Self {
        Self {
            thread_id: thread_id.into(),
            provider_thread_id: provider_thread_id.into(),
            driver: driver.into(),
            detail,
            notification: None,
            delegated_completion: None,
            delay_ms: None,
            delivery: None,
            message_id: None,
            dispatch_if_current: None,
            clear_if_current: None,
            on_run_ended_without_starting: None,
        }
    }
}

struct Shared {
    sender: Option<mpsc::UnboundedSender<ProviderContinuationRequest>>,
    receiver: Mutex<Option<mpsc::UnboundedReceiver<ProviderContinuationRequest>>>,
}

/// `ProviderContinuationRequests`: `offer` enqueues a request; `take` awaits the next one.
#[derive(Clone)]
pub struct ProviderContinuationRequests {
    shared: Arc<Shared>,
}

impl Default for ProviderContinuationRequests {
    /// `defaultValue`: offers are dropped and `take` never resolves.
    fn default() -> Self {
        Self {
            shared: Arc::new(Shared {
                sender: None,
                receiver: Mutex::new(None),
            }),
        }
    }
}

impl ProviderContinuationRequests {
    /// The default service: drops requests, `take` waits forever.
    pub fn new() -> Self {
        Self::default()
    }

    /// `offer`: enqueue a request; the default service drops it.
    pub fn offer(&self, request: ProviderContinuationRequest) {
        if let Some(sender) = &self.shared.sender {
            let _ = sender.send(request);
        }
    }

    /// `take`: await the next request; the default service never resolves.
    pub async fn take(&self) -> ProviderContinuationRequest {
        let mut guard = self.shared.receiver.lock().await;
        match guard.as_mut() {
            Some(receiver) => match receiver.recv().await {
                Some(request) => request,
                None => std::future::pending().await,
            },
            None => std::future::pending().await,
        }
    }
}

/// `layer`: the live service backed by an unbounded queue, shared with the worker draining it.
pub fn layer() -> ProviderContinuationRequests {
    let (sender, receiver) = mpsc::unbounded_channel();
    ProviderContinuationRequests {
        shared: Arc::new(Shared {
            sender: Some(sender),
            receiver: Mutex::new(Some(receiver)),
        }),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn request(thread_id: &str) -> ProviderContinuationRequest {
        ProviderContinuationRequest::new(thread_id, "provider-thread", "claude", None)
    }

    #[test]
    fn request_fields_and_delivery_defaults() {
        let continuation = request("thread-1");
        assert_eq!(continuation.thread_id, "thread-1");
        assert_eq!(continuation.provider_thread_id, "provider-thread");
        assert_eq!(continuation.driver, "claude");
        assert_eq!(continuation.detail, None);
        assert!(continuation.delivery.is_none());
        assert!(continuation.notification.is_none());
        assert!(continuation.delegated_completion.is_none());
        assert_eq!(
            ContinuationDelivery::AdapterBuffered.as_str(),
            "adapter_buffered"
        );
        assert_eq!(ContinuationDelivery::MessageText.as_str(), "message_text");

        let delegated = DelegatedCompletion {
            parent_run_id: "run-1".to_string(),
            generation: 2,
            message_id: "message-1".to_string(),
        };
        assert_eq!(delegated.generation, 2);
    }

    #[tokio::test]
    async fn default_service_drops_offers_and_never_takes() {
        let service = ProviderContinuationRequests::new();
        service.offer(request("dropped"));
        let waited = tokio::time::timeout(Duration::from_millis(20), service.take()).await;
        assert!(waited.is_err());
    }

    #[tokio::test]
    async fn live_layer_delivers_requests_in_offer_order() {
        let service = layer();
        service.offer(request("thread-1"));
        service.offer(request("thread-2"));
        assert_eq!(service.take().await.thread_id, "thread-1");
        assert_eq!(service.take().await.thread_id, "thread-2");

        let cloned = service.clone();
        cloned.offer(request("thread-3"));
        assert_eq!(service.take().await.thread_id, "thread-3");
    }
}
