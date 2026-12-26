//! What a release stores of the session: its status, the requests it can no longer answer, and the
//! work its process took along (`released_work.rs`).

use std::sync::Arc;

use ortres_provider::provider_core::server_id_allocator::allocate;
use ortres_shared::orchestration_timing::parse_time_ms;
use ortres_store::payload_scalars::format_iso_millis;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::{Value, json};

use super::errors::Cause;
use super::live_sessions::{LiveSessionEntry, SessionRuntime};
use super::manager::Manager;
use super::released_work::ReleasedProviderThread;
use super::{
    ProviderSessionReleaseReason, release_status_for, released_runtime_request_status_for,
};
use crate::provider_event_ingestor::normalize::with;
use crate::run_execution_service::RunExecutionCause;

/// The input of `writeReleaseRecords`, without `replaced`.
#[derive(Clone)]
pub(super) struct ReleaseRecords {
    pub(super) entry: LiveSessionEntry,
    pub(super) reason: ProviderSessionReleaseReason,
    pub(super) detail: Option<String>,
    pub(super) released_provider_threads: Arc<Vec<ReleasedProviderThread>>,
    /// In epoch milliseconds.
    pub(super) released_at: i64,
    pub(super) detached_thread_id: Option<String>,
}

/// `provider-session.attached` or `provider-session.updated`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ProviderSessionEventType {
    Attached,
    Updated,
}

impl ProviderSessionEventType {
    fn as_str(self) -> &'static str {
        match self {
            Self::Attached => "provider-session.attached",
            Self::Updated => "provider-session.updated",
        }
    }
}

/// `releasedThreadIds`: a detach removes its thread before releasing, but that thread's records
/// still need releasing.
pub(super) fn released_thread_ids(
    entry: &LiveSessionEntry,
    detached_thread_id: Option<&str>,
) -> Vec<String> {
    let mut thread_ids = entry.attached_thread_ids.clone();
    if let Some(detached) = detached_thread_id
        && !entry.is_attached(detached)
    {
        thread_ids.push(detached.to_owned());
    }
    thread_ids
}

pub(super) fn allocate_event_id(thread_id: &str, provider_session_id: &str) -> String {
    allocate::event(allocate::EventInput {
        thread_id: Some(thread_id),
        provider_session_id: Some(provider_session_id),
        ..allocate::EventInput::default()
    })
}

/// `Exit.asVoidAll`
fn all_done(outcomes: impl IntoIterator<Item = Result<(), Cause>>) -> Result<(), Cause> {
    let mut causes: Vec<Cause> = (outcomes.into_iter()).filter_map(Result::err).collect();
    match causes.len() {
        0 => Ok(()),
        1 => Err(causes.remove(0)),
        _ => {
            let message = causes[0].to_string();
            let causes: Vec<Value> = causes.into_iter().map(|cause| cause.0).collect();
            Err(RunExecutionCause(
                json!({ "message": message, "causes": causes }),
            ))
        }
    }
}

impl Manager {
    /// `writeProviderSessionEvents`
    pub(super) async fn write_provider_session_events(
        &self,
        runtime: &SessionRuntime,
        thread_ids: &[String],
        event_type: ProviderSessionEventType,
        payload: &Value,
    ) -> Result<(), Cause> {
        let now = format_iso_millis(self.now());
        let events: Vec<Value> = (thread_ids.iter())
            .map(|thread_id| {
                json!({
                    "id": allocate_event_id(thread_id, &runtime.provider_session_id),
                    "type": event_type.as_str(),
                    "threadId": thread_id,
                    "driver": runtime.driver,
                    "providerInstanceId": runtime.instance_id,
                    "occurredAt": now,
                    "payload": payload,
                })
            })
            .collect();
        if !events.is_empty() {
            self.services.event_sink.write(events).await?;
        }
        Ok(())
    }

    /// `writeReleasedSessionEvents`
    async fn write_released_session_events(&self, input: &ReleaseRecords) -> Result<(), Cause> {
        let runtime = &input.entry.runtime;
        let session = runtime.provider_session();
        let last_error = (input.reason == ProviderSessionReleaseReason::RuntimeError).then(|| {
            input
                .detail
                .as_deref()
                .unwrap_or("Provider runtime failed.")
        });
        let has_extension_statuses = session.get("extensionStatuses").is_some();
        let mut payload = with(
            session,
            [("status", json!(release_status_for(input.reason)))],
        );
        if has_extension_statuses {
            payload["extensionStatuses"] = json!([]);
        }
        payload["updatedAt"] = json!(format_iso_millis(self.now()));
        payload["lastError"] = json!(last_error);
        self.write_provider_session_events(
            runtime,
            &input.entry.attached_thread_ids,
            ProviderSessionEventType::Updated,
            &payload,
        )
        .await
    }

    /// `writeReleasedRuntimeRequestEvents`. The caller holds the session's `request_event_permit`.
    async fn write_released_runtime_request_events(
        &self,
        input: &ReleaseRecords,
    ) -> Result<(), Cause> {
        let runtime = &input.entry.runtime;
        let provider_session_id = &runtime.provider_session_id;
        let now = format_iso_millis(self.now());
        let failed = input.reason == ProviderSessionReleaseReason::RuntimeError;
        let status = if failed { "failed" } else { "cancelled" };
        let request_status = released_runtime_request_status_for(input.reason);
        let reason = if failed {
            "Provider session failed before this runtime request was resolved."
        } else {
            "Provider session was closed before this runtime request was resolved."
        };
        let mut events = Vec::new();
        let detached_thread_id = input.detached_thread_id.as_deref();
        for thread_id in released_thread_ids(&input.entry, detached_thread_id) {
            let pending = ProjectionRecordFilter {
                runtime_request_statuses: Some(vec!["pending".to_owned()]),
                ..ProjectionRecordFilter::default()
            };
            let fields = [ProjectionRecordField::RuntimeRequests];
            let projection = self
                .get_thread_records(&thread_id, &fields, &pending)
                .await?;
            let mut released_requests = projection.runtime_requests;
            released_requests.retain(|request| {
                let capability = &request["responseCapability"];
                request["status"] == "pending"
                    && capability["type"] == "live"
                    && capability["providerSessionId"] == provider_session_id.as_str()
                    && (request["createdAt"].as_str().and_then(parse_time_ms))
                        .is_some_and(|created_at| created_at <= input.released_at)
                    // Shutdown reconciliation decides which questions can survive the lost
                    // callback.
                    && !(input.reason == ProviderSessionReleaseReason::ServerShutdown
                        && request["kind"] == "user_input")
            });
            if released_requests.is_empty() {
                continue;
            }
            let ids = |key: &str| {
                let id = |request: &Value| request[key].as_str().map(str::to_owned);
                Some(released_requests.iter().filter_map(id).collect())
            };
            let item_types = ["approval_request", "user_input_request"];
            let of_requests = ProjectionRecordFilter {
                node_ids: ids("nodeId"),
                turn_item_request_ids: ids("id"),
                turn_item_types: Some(item_types.map(str::to_owned).to_vec()),
                ..ProjectionRecordFilter::default()
            };
            let fields = [
                ProjectionRecordField::Nodes,
                ProjectionRecordField::TurnItems,
            ];
            let records = self
                .get_thread_records(&thread_id, &fields, &of_requests)
                .await?;
            let event = |event_type: &str, record: &Value, node_key: &str, payload: Value| {
                let mut event = json!({
                    "id": allocate_event_id(&thread_id, provider_session_id),
                    "type": event_type,
                    "threadId": thread_id,
                });
                for (key, id) in [("runId", &record["runId"]), ("nodeId", &record[node_key])] {
                    if !id.is_null() {
                        event[key] = id.clone();
                    }
                }
                event["driver"] = json!(runtime.driver);
                event["occurredAt"] = json!(now);
                event["payload"] = payload;
                event
            };
            for request in &released_requests {
                let capability = json!({ "type": "not_resumable", "reason": reason });
                let payload = with(
                    request.clone(),
                    [
                        ("status", json!(request_status)),
                        ("responseCapability", capability),
                        ("resolvedAt", json!(now)),
                    ],
                );
                events.push(event("runtime-request.updated", request, "nodeId", payload));
                let node = (records.nodes.iter()).find(|node| node["id"] == request["nodeId"]);
                if let Some(node) = node {
                    let ended = [("status", json!(status)), ("completedAt", json!(now))];
                    let payload = with(node.clone(), ended);
                    events.push(event("node.updated", node, "id", payload));
                }
                let item = (records.turn_items.iter()).find(|item| {
                    item_types
                        .iter()
                        .any(|item_type| item["type"] == *item_type)
                        && item["requestId"] == request["id"]
                });
                if let Some(item) = item {
                    let payload = with(
                        item.clone(),
                        [
                            ("status", json!(status)),
                            ("completedAt", json!(now)),
                            ("updatedAt", json!(now)),
                        ],
                    );
                    events.push(event("turn-item.updated", item, "nodeId", payload));
                }
            }
        }
        if !events.is_empty() {
            self.services.event_sink.write(events).await?;
        }
        Ok(())
    }

    /// `writeReleasedBackgroundWorkEvents`
    async fn write_released_background_work_events(
        &self,
        released: &[ReleasedProviderThread],
        released_at: i64,
    ) -> Result<(), Cause> {
        for thread in released {
            self.write_released_roster_events(thread).await?;
            self.write_released_tool_call_events(thread, released_at)
                .await?;
            self.write_released_subagent_events(thread, released_at)
                .await?;
            self.write_released_work_note(thread.work()).await?;
        }
        Ok(())
    }

    /// `writeReleaseRecords`: a failure of one kind does not keep the others from being stored.
    pub(super) async fn write_release_records(
        &self,
        input: &ReleaseRecords,
        replaced: bool,
    ) -> Result<(), Cause> {
        let session = if replaced {
            Ok(())
        } else {
            self.write_released_session_events(input).await
        };
        let requests = {
            let _permit = input.entry.request_event_permit.lock().await;
            self.write_released_runtime_request_events(input).await
        };
        let released = &input.released_provider_threads;
        let work = self.write_released_background_work_events(released, input.released_at);
        all_done([session, requests, work.await])
    }

    /// `retryReleaseRecords`: a later release cannot clear stale ready sessions and approvals, so
    /// this goes on in `release_record_retries` until the records are stored. It takes
    /// `session_open`, which the caller may hold.
    pub(super) fn retry_release_records(self: &Arc<Self>, input: ReleaseRecords) {
        const FIRST_DELAY_MS: i64 = 1000;
        const MAX_DELAY_MS: i64 = 30_000;
        let manager = Arc::clone(self);
        self.release_record_retries.fork(async move {
            let provider_session_id = input.entry.runtime.provider_session_id.clone();
            manager.sleep(FIRST_DELAY_MS).await;
            let mut delay_ms = FIRST_DELAY_MS;
            loop {
                let attempt = async {
                    let replaced = manager.sessions.contains(&provider_session_id);
                    manager.write_release_records(&input, replaced).await
                };
                let key = provider_session_id.clone();
                let Err(cause) = manager.session_open.with_lock(key, attempt).await else {
                    return;
                };
                tracing::warn!(
                    provider_session_id,
                    ?cause,
                    "orchestration-v2.provider-session-release-records-failed"
                );
                manager.sleep(delay_ms).await;
                delay_ms = (delay_ms * 2).min(MAX_DELAY_MS);
            }
        });
    }
}
