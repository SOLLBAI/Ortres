//! What one request holds while it is under way, and the row that is written once it ends.

use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::BoxFuture;

use super::InferenceGateway;
use super::request_log::{
    InferenceRequestRecord, InferenceRequestStatus, InferenceSignal, inference_failure_cause,
};
use super::upstream::UpstreamBody;
use super::usage_meter::{InferenceUsage, UsageMeter};
use crate::inference::inference_admission::{AdmissionScope, InferenceRequestPurpose};

/// Who asks, and for what.
#[derive(Clone)]
pub struct Asked {
    pub request_id: String,
    pub model: String,
    pub thread_id: Option<String>,
    pub run_id: Option<String>,
    pub parent_run_id: Option<String>,
    pub purpose: InferenceRequestPurpose,
    pub static_prefix_hash: Option<String>,
    pub received_at: i64,
}

#[derive(Clone)]
pub struct Served {
    pub server_id: String,
    pub fallback_from: Option<String>,
}

#[derive(Default)]
pub struct Milestones {
    pub admitted_at: Option<i64>,
    pub first_content_at: Option<i64>,
}

/// The first end frees the slot, gives the upstream request up and writes the row. A lease that is
/// dropped before one belongs to a client that left.
pub struct Lease {
    pub gateway: Arc<InferenceGateway>,
    pub asked: Asked,
    pub served: Served,
    pub slot: Option<AdmissionScope>,
    pub upstream: Option<UpstreamBody>,
    pub meter: UsageMeter,
    pub marks: Milestones,
    pub upstream_status: Option<u16>,
    /// Set once the reply is over for the client, whatever of it is still to be written.
    pub signal: Option<InferenceSignal>,
    /// Whether a successful reply is being read, which may be whole when its client leaves.
    pub replying: bool,
    pub settled: bool,
}

impl Lease {
    /// `None` once it ended.
    fn settle(&mut self, status: InferenceRequestStatus) -> Option<BoxFuture<'static, ()>> {
        if std::mem::replace(&mut self.settled, true) {
            return None;
        }
        let parts = &self.gateway.parts;
        let completed_at = (parts.now_millis)();
        self.slot = None;
        self.upstream = None;
        let usage = self.meter.finish();
        if let Some(response_id) = self.meter.response_id() {
            let server_id = &self.served.server_id;
            parts.routing.remember_response(response_id, server_id);
        }
        let signal = self.signal.unwrap_or(InferenceSignal::Unknown);
        let is_completed = status == InferenceRequestStatus::Completed;
        let cause = inference_failure_cause(signal, self.upstream_status);
        let first_content_at = self.marks.first_content_at;
        let decoded_since = first_content_at.filter(|_| is_completed);
        let row = InferenceRequestRecord {
            queue_wait_ms: (self.marks.admitted_at).map(|at| at - self.asked.received_at),
            ttft_ms: first_content_at
                .zip(self.marks.admitted_at)
                .map(|(first, at)| first - at),
            decode_ms: decoded_since.map(|first| completed_at - first),
            ..self.row(
                status,
                (!is_completed).then_some(cause),
                completed_at,
                usage,
            )
        };
        let (record, stops) = (Arc::clone(&parts.record), Arc::clone(&parts.stops));
        let ended = async move {
            if let InferenceSignal::Watchdog(reason) = signal {
                let (thread_id, run_id) = (row.thread_id.as_deref(), row.run_id.as_deref());
                let at = completed_at as f64;
                stops
                    .record(thread_id, run_id, &row.server_id, &row.model, reason, at)
                    .await;
            }
            record(row).await;
        };
        Some(ended.boxed())
    }

    fn row(
        &self,
        status: InferenceRequestStatus,
        failure_cause: Option<&'static str>,
        completed_at: i64,
        usage: InferenceUsage,
    ) -> InferenceRequestRecord {
        let (asked, served) = (self.asked.clone(), self.served.clone());
        InferenceRequestRecord {
            request_id: asked.request_id,
            server_id: served.server_id,
            model: asked.model,
            thread_id: asked.thread_id,
            run_id: asked.run_id,
            parent_run_id: asked.parent_run_id,
            purpose: asked.purpose,
            status,
            fallback_from: served.fallback_from,
            static_prefix_hash: asked.static_prefix_hash,
            received_at: asked.received_at,
            queue_wait_ms: None,
            ttft_ms: None,
            decode_ms: None,
            duration_ms: completed_at - asked.received_at,
            usage,
            failure_cause,
            upstream_http_status: self.upstream_status,
        }
    }

    /// Writes the row even when the client leaves meanwhile.
    pub async fn finish(
        &mut self,
        status: InferenceRequestStatus,
        signal: Option<InferenceSignal>,
    ) {
        self.signal = signal.or(self.signal);
        if let Some(ended) = self.settle(status) {
            // A panic in it has been reported already.
            let _ = tokio::spawn(ended).await;
        }
    }

    /// The row of a first try that is made again.
    pub async fn record_retried(&mut self, cause: &'static str, usage: InferenceUsage) {
        self.slot = None;
        let completed_at = (self.gateway.parts.now_millis)();
        let failed = InferenceRequestStatus::Failed;
        let row = InferenceRequestRecord {
            request_id: uuid::Uuid::new_v4().to_string(),
            ..self.row(failed, Some(cause), completed_at, usage)
        };
        let recorded = (self.gateway.parts.record)(row);
        let _ = tokio::spawn(recorded).await;
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let status = if self.signal.is_some() {
            InferenceRequestStatus::Failed
        } else if self.replying && self.meter.finished() {
            InferenceRequestStatus::Completed
        } else {
            self.signal = Some(InferenceSignal::Cancelled);
            InferenceRequestStatus::Cancelled
        };
        // Without a runtime the server is gone, and its database with it.
        if let Some(ended) = self.settle(status)
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(ended);
        }
    }
}
