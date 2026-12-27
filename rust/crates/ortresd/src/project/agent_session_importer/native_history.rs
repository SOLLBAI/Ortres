//! `importNativeHistory`.

use std::collections::HashSet;
use std::error::Error;
use std::fmt;
use std::time::Duration;

use ortres_orchestration::event_sink::EventSinkWriteError;
use ortres_orchestration::event_sink::write_effect::WriteWithEffectsInput;
use ortres_orchestration::orchestrator::OrchestratorError;
use ortres_orchestration::provider_adapter_registry::ProviderAdapterRegistryV2Error;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::ProviderAdapterV2OpenSessionInput;
use ortres_provider::provider_core::server_id_allocator::allocate;
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2ReadThreadSnapshotInput, ProviderAdapterV2ThreadSnapshot,
};
use ortres_shared::js_text::js_trim;
use ortres_store::payload_scalars::format_iso_millis;
use ortres_store::thread_records::ProjectionRecordField;
use ortres_store::thread_records::records::ThreadRecords;
use serde_json::{Value, json};

use super::events::message_events;
use super::inputs::{HistoryMessage, HistoryRole};
use super::{AgentSessionImporter, IMPORT_EVENT_PREFIX};

/// ACP imports read the history while holding the session-mutation lock, and an agent can leave
/// session/resume or initialize unanswered. Longer than session/load's own deadline.
const NATIVE_HISTORY_READ_TIMEOUT: Duration = Duration::from_secs(120);

/// What `importNativeHistory` fails with.
#[derive(Debug)]
pub enum NativeHistoryError {
    Threads(OrchestratorError),
    Write(EventSinkWriteError),
    Registry(Box<ProviderAdapterRegistryV2Error>),
    Adapter(Box<ProviderAdapterV2Error>),
    /// `TimeoutError`.
    Timeout,
}

impl fmt::Display for NativeHistoryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Threads(error) => error.fmt(formatter),
            Self::Write(error) => error.fmt(formatter),
            Self::Registry(error) => error.fmt(formatter),
            Self::Adapter(error) => error.fmt(formatter),
            Self::Timeout => {
                formatter.write_str("The agent did not answer with the session's history in time.")
            }
        }
    }
}

impl Error for NativeHistoryError {}

/// `isNativeHistoryPending`: whether a thread bound to a native session still lacks its native
/// history. Once a turn has run, the native session also holds that turn's messages, so its history
/// can no longer be imported as run-less items.
pub fn is_native_history_pending(history_origin: Option<&str>, has_run: bool) -> bool {
    history_origin != Some("v1_import") && !has_run
}

/// The messages of a snapshot that are worth keeping.
fn history_messages(snapshot: &ProviderAdapterV2ThreadSnapshot) -> Vec<HistoryMessage> {
    let reasoning_ids: HashSet<&str> = snapshot
        .reasoning_message_ids
        .iter()
        .flatten()
        .map(String::as_str)
        .collect();
    let messages = snapshot.messages.iter().filter_map(|message| {
        let text = message["text"].as_str().unwrap_or_default();
        let role = match message["role"].as_str() {
            Some("user") => HistoryRole::User,
            Some("assistant") => HistoryRole::Assistant,
            _ => return None,
        };
        if js_trim(text).is_empty() {
            return None;
        }
        let id = message["id"].as_str();
        let is_reasoning = id.is_some_and(|id| reasoning_ids.contains(id));
        Some(HistoryMessage {
            role: if is_reasoning {
                HistoryRole::Reasoning
            } else {
                role
            },
            text: text.to_owned(),
            created_at: message["createdAt"].as_str().unwrap_or_default().to_owned(),
        })
    });
    messages.collect()
}

impl AgentSessionImporter {
    /// `importNativeHistory`: how many messages it copied.
    ///
    /// Loading a native session replays its history only into the adapter's own snapshot, so copy
    /// that snapshot into the thread as run-less history. The `v1_import` origin keeps it in forks
    /// and marks the import done, so a call after a failed read repairs the thread and any later
    /// call does nothing.
    pub async fn import_native_history(
        &self,
        thread_id: &str,
        workspace_root: &str,
    ) -> Result<usize, NativeHistoryError> {
        let Some(records) = self.pending_thread(thread_id).await? else {
            return Ok(0);
        };
        let provider_thread = records.provider_threads.iter().find(|candidate| {
            candidate["appThreadId"] == thread_id && !candidate["nativeThreadRef"].is_null()
        });
        let Some((provider_thread, native_thread_id)) = provider_thread.and_then(|found| {
            let native_id = found["nativeThreadRef"]["nativeId"].as_str()?;
            Some((found, native_id))
        }) else {
            return Ok(0);
        };
        let input = open_session_input(
            thread_id,
            workspace_root,
            &records.thread,
            provider_thread,
            native_thread_id,
        )
        .map_err(|cause| {
            NativeHistoryError::Threads(OrchestratorError::Projection {
                thread_id: thread_id.to_owned(),
                cause: Some(Box::new(cause)),
            })
        })?;
        let snapshot = self.read_native_thread(input, provider_thread).await?;
        // Loading the session can take a while, and the thread is usable meanwhile.
        self.commit_history(thread_id, &history_messages(&snapshot))
            .await
    }

    /// The thread, unless its history was imported or a turn has run.
    async fn pending_thread(
        &self,
        thread_id: &str,
    ) -> Result<Option<ThreadRecords>, NativeHistoryError> {
        let fields = [
            ProjectionRecordField::ProviderThreads,
            ProjectionRecordField::Runs,
        ];
        let records = self.threads.get_thread_records(thread_id, &fields).await;
        let records = records.map_err(NativeHistoryError::Threads)?;
        let history_origin = records.thread["historyOrigin"].as_str();
        let pending = is_native_history_pending(history_origin, !records.runs.is_empty());
        Ok(pending.then_some(records))
    }

    /// Opens the session only to read it, and closes it before this returns. A runtime without a
    /// `close` ends once it is dropped, which can be later.
    async fn read_native_thread(
        &self,
        input: ProviderAdapterV2OpenSessionInput,
        provider_thread: &Value,
    ) -> Result<ProviderAdapterV2ThreadSnapshot, NativeHistoryError> {
        // The registry admits this open against sign-in changes, like any other open.
        let adapter = self.registry.get(&input.model_selection.instance_id).await;
        let adapter = adapter.map_err(|error| NativeHistoryError::Registry(Box::new(error)))?;
        let mut opened = None;
        let read = tokio::time::timeout(NATIVE_HISTORY_READ_TIMEOUT, async {
            let session = opened.insert(adapter.open_session(input).await?);
            let input = ProviderAdapterV2ReadThreadSnapshotInput {
                provider_thread: provider_thread.clone(),
            };
            session.read_thread_snapshot(input).await
        })
        .await;
        if let Some(closing) = opened.as_ref().and_then(|session| session.close()) {
            closing.await;
        }
        match read {
            Ok(read) => read.map_err(|error| NativeHistoryError::Adapter(Box::new(error))),
            Err(_) => Err(NativeHistoryError::Timeout),
        }
    }

    /// Thread commands write whole thread rows, so this holds their lock from the re-read through
    /// the write to keep both the marker and their changes.
    async fn commit_history(
        &self,
        thread_id: &str,
        messages: &[HistoryMessage],
    ) -> Result<usize, NativeHistoryError> {
        let commit = async {
            let Some(current) = self.pending_thread(thread_id).await? else {
                return Ok(0);
            };
            let mut events: Vec<Value> = messages
                .iter()
                .enumerate()
                .flat_map(|(index, message)| message_events(thread_id, index, message))
                .collect();
            let mut thread = current.thread;
            let provider_instance_id = thread["providerInstanceId"].clone();
            thread["historyOrigin"] = "v1_import".into();
            events.push(json!({
                "id": format!("{IMPORT_EVENT_PREFIX}:thread:{thread_id}:native-history"),
                "type": "thread.metadata-updated",
                "threadId": thread_id,
                "providerInstanceId": provider_instance_id,
                "occurredAt": format_iso_millis((self.now)()),
                "payload": thread,
            }));
            let write = self.event_sink.write(WriteWithEffectsInput {
                events,
                ..WriteWithEffectsInput::default()
            });
            write.await.map_err(NativeHistoryError::Write)?;
            Ok(messages.len())
        };
        self.thread_commands
            .with_lock(thread_id.to_owned(), commit)
            .await
    }
}

fn open_session_input(
    thread_id: &str,
    workspace_root: &str,
    thread: &Value,
    provider_thread: &Value,
    native_thread_id: &str,
) -> serde_json::Result<ProviderAdapterV2OpenSessionInput> {
    let provider_instance_id = provider_thread["providerInstanceId"].as_str();
    let mut input = json!({
        "threadId": thread_id,
        "providerSessionId":
            allocate::provider_session(provider_instance_id.unwrap_or_default(), thread_id),
        "modelSelection": thread["modelSelection"],
        "runtimePolicy": {
            "runtimeMode": thread["runtimeMode"],
            "interactionMode": thread["interactionMode"],
            "cwd": thread["worktreePath"].as_str().unwrap_or(workspace_root),
        },
        "initialNativeThreadId": native_thread_id,
    });
    if let Some(version) = provider_thread["nativeMetadata"].get("itemIdentityVersion") {
        input["initialProviderItemIdentityVersion"] = version.clone();
    }
    serde_json::from_value(input)
}
