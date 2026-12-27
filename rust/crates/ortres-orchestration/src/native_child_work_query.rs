#![allow(dead_code)]
//! Port of `apps/server/src/orchestration-v2/NativeChildWorkQuery.ts`.

use std::error::Error;
use std::fmt;
use std::sync::Arc;

use futures::future::BoxFuture;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::{Map, Value, json};

use crate::event_sink::write_effect::WriteCause;
use crate::orchestrator::OrchestratorError;
use crate::thread_management_inputs::ThreadRecordReads;

/// `BatchLaunch`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntigravityBatchLaunch {
    pub title: Option<String>,
    pub prompt: String,
}

/// Another batch of the thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntigravitySiblingBatch {
    pub native_task_id: String,
    pub launch: AntigravityBatchLaunch,
}

/// The input of `readAntigravityChildWork`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntigravityChildWorkInput {
    pub profile_directory: String,
    pub root_session_id: String,
    pub native_task_id: String,
    pub launch: AntigravityBatchLaunch,
    pub siblings: Vec<AntigravitySiblingBatch>,
}

pub trait AntigravityChildWork: Send + Sync {
    /// The profile directory of `resolveAntigravityInstanceDirectories`.
    fn resolve_antigravity_instance_directories(&self, instance_id: &str) -> String;

    /// `readAntigravityChildWork`: encoded `OrchestrationV2NativeChildWork`s.
    fn read_antigravity_child_work(
        &self,
        input: AntigravityChildWorkInput,
    ) -> BoxFuture<'_, Result<Vec<Value>, WriteCause>>;
}

/// `OrchestrationV2GetNativeChildWorkError`.
#[derive(Debug)]
pub struct OrchestrationV2GetNativeChildWorkError {
    pub thread_id: String,
    pub cause: Option<WriteCause>,
}

impl OrchestrationV2GetNativeChildWorkError {
    /// As the contract encodes it.
    pub fn to_value(&self) -> Value {
        let mut fields = json!({
            "_tag": "OrchestrationV2GetNativeChildWorkError",
            "threadId": self.thread_id,
        });
        if let Some(cause) = &self.cause {
            fields["cause"] = defect(cause.as_ref());
        }
        fields
    }
}

/// `Schema.Defect` of an error: its name, message and cause.
fn defect(error: &(dyn Error + 'static)) -> Value {
    let name = error
        .downcast_ref::<OrchestratorError>()
        .map_or("Error", OrchestratorError::tag);
    let mut fields = Map::new();
    fields.insert("name".to_owned(), json!(name));
    fields.insert("message".to_owned(), json!(error.to_string()));
    if let Some(cause) = error.source() {
        fields.insert("cause".to_owned(), defect(cause));
    }
    Value::Object(fields)
}

impl fmt::Display for OrchestrationV2GetNativeChildWorkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Failed to read the subagent's work.")
    }
}

impl Error for OrchestrationV2GetNativeChildWorkError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.cause
            .as_ref()
            .map(|cause| cause.as_ref() as &(dyn Error + 'static))
    }
}

/// `isProviderNativeSubagentThread`.
fn is_provider_native_subagent_thread(thread: &Value) -> bool {
    thread["lineage"]["relationshipToParent"] == "subagent"
        && thread["creationSource"] == "provider"
}

fn find_by_id<'a>(records: &'a [Value], id: Option<&str>) -> Option<&'a Value> {
    let id = id?;
    records.iter().find(|record| record["id"] == id)
}

fn text_of(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

fn launch_of(subagent: &Value) -> AntigravityBatchLaunch {
    AntigravityBatchLaunch {
        title: subagent["title"].as_str().map(str::to_owned),
        prompt: text_of(&subagent["prompt"]),
    }
}

fn native_task_id_of(subagent: &Value) -> Option<&str> {
    subagent["nativeTaskRef"]["nativeId"]
        .as_str()
        .filter(|id| !id.is_empty())
}

fn is_antigravity_native(subagent: &Value) -> bool {
    subagent["driver"] == "antigravity" && subagent["origin"] == "provider_native"
}

fn no_children() -> Value {
    json!({ "children": [] })
}

/// Reads what a provider-native subagent's children did, on demand. Other providers stream real
/// child sessions.
pub struct NativeChildWorkQuery {
    threads: Arc<dyn ThreadRecordReads>,
    antigravity: Arc<dyn AntigravityChildWork>,
}

impl NativeChildWorkQuery {
    pub fn new(
        threads: Arc<dyn ThreadRecordReads>,
        antigravity: Arc<dyn AntigravityChildWork>,
    ) -> Self {
        Self {
            threads,
            antigravity,
        }
    }

    /// `getNativeChildWork`: an `OrchestrationV2GetNativeChildWorkResult`.
    pub async fn get_native_child_work(
        &self,
        thread_id: &str,
    ) -> Result<Value, OrchestrationV2GetNativeChildWorkError> {
        self.read(thread_id)
            .await
            .map_err(|cause| OrchestrationV2GetNativeChildWorkError {
                thread_id: thread_id.to_owned(),
                cause: Some(cause),
            })
    }

    async fn read(&self, thread_id: &str) -> Result<Value, WriteCause> {
        let records = self
            .threads
            .get_thread_records(thread_id, &[], ProjectionRecordFilter::default())
            .await?;
        let thread = records.thread;
        let Some(parent_thread_id) = thread["lineage"]["parentThreadId"].as_str() else {
            return Ok(no_children());
        };
        if !is_provider_native_subagent_thread(&thread) || thread["forkedFrom"]["type"] != "node" {
            return Ok(no_children());
        }
        let subagent_id = &thread["forkedFrom"]["nodeId"];
        let subagents = self
            .threads
            .get_thread_records(
                parent_thread_id,
                &[ProjectionRecordField::Subagents],
                ProjectionRecordFilter::default(),
            )
            .await?
            .subagents;
        let found = subagents.iter().find(|candidate| {
            candidate["id"] == *subagent_id && candidate["childThreadId"] == thread["id"]
        });
        let Some(subagent) = found else {
            return Ok(no_children());
        };
        let Some(native_task_id) = native_task_id_of(subagent) else {
            return Ok(no_children());
        };
        if !is_antigravity_native(subagent) || subagent["runId"].is_null() {
            return Ok(no_children());
        }
        let instance_id = &subagent["providerInstanceId"];
        let others: Vec<&Value> = subagents
            .iter()
            .filter(|candidate| {
                candidate["id"] != subagent["id"]
                    && is_antigravity_native(candidate)
                    && candidate["providerInstanceId"] == *instance_id
            })
            .collect();
        let run_ids = std::iter::once(subagent)
            .chain(others.iter().copied())
            .filter_map(|record| record["runId"].as_str().map(str::to_owned))
            .collect();
        let parent = self
            .threads
            .get_thread_records(
                parent_thread_id,
                &[
                    ProjectionRecordField::Runs,
                    ProjectionRecordField::ProviderThreads,
                ],
                ProjectionRecordFilter {
                    run_ids: Some(run_ids),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await?;
        let (runs, provider_threads) = (parent.runs, parent.provider_threads);
        let attempt_ids = runs
            .iter()
            .filter_map(|run| run["activeAttemptId"].as_str().map(str::to_owned))
            .collect();
        let attempts = self
            .threads
            .get_thread_records(
                parent_thread_id,
                &[ProjectionRecordField::Attempts],
                ProjectionRecordFilter {
                    attempt_ids: Some(attempt_ids),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await?
            .attempts;
        let provider_thread_of = |run_id: &Value| {
            let run = find_by_id(&runs, run_id.as_str())?;
            find_by_id(&provider_threads, run["providerThreadId"].as_str())
        };
        // Rollback moves the provider thread to a fresh session; a batch's records stay where it ran.
        let session_of = |run_id: &Value| {
            let attempt_id =
                find_by_id(&runs, run_id.as_str()).and_then(|run| run["activeAttemptId"].as_str());
            find_by_id(&attempts, attempt_id)
                .and_then(|attempt| attempt["nativeThreadId"].as_str())
                .or_else(|| {
                    provider_thread_of(run_id)
                        .and_then(|thread| thread["nativeThreadRef"]["nativeId"].as_str())
                })
                .map(str::to_owned)
        };
        let provider_thread = provider_thread_of(&subagent["runId"]);
        let Some(root_session_id) = session_of(&subagent["runId"]).filter(|id| !id.is_empty())
        else {
            return Ok(no_children());
        };
        if provider_thread.map(|thread| &thread["providerInstanceId"]) != Some(instance_id) {
            return Ok(no_children());
        }
        let profile_directory = self
            .antigravity
            .resolve_antigravity_instance_directories(instance_id.as_str().unwrap_or_default());
        // Only batches from the same agent session can share its records.
        let siblings = others
            .iter()
            .filter_map(|other| {
                let id = native_task_id_of(other)?;
                (session_of(&other["runId"]).as_ref() == Some(&root_session_id)).then(|| {
                    AntigravitySiblingBatch {
                        native_task_id: id.to_owned(),
                        launch: launch_of(other),
                    }
                })
            })
            .collect();
        let input = AntigravityChildWorkInput {
            profile_directory,
            root_session_id,
            native_task_id: native_task_id.to_owned(),
            launch: launch_of(subagent),
            siblings,
        };
        let children = self.antigravity.read_antigravity_child_work(input).await?;
        Ok(json!({ "children": children }))
    }
}

#[cfg(test)]
#[path = "native_child_work_query_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
