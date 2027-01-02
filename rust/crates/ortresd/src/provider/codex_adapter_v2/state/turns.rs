//! Who a turn is, which stays the same however long something still refers to the turn.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use ortres_provider::adapter_event::{ProviderAdapterV2Event, ProviderTurnUpdated};
use ortres_provider::codex_items::codex_native_item_ref;
use ortres_provider::provider_adapter_input::ProviderAdapterV2TurnInput;
use ortres_provider::provider_core::server_id_allocator::derive;
use serde_json::{Value, json};
use tokio::sync::watch;

use super::super::params::{native_ref, native_thread_id_of};
use super::super::{CODEX_PROVIDER, now_iso};
use super::text_of;

/// Something that happens once, whoever waits for it.
#[derive(Clone)]
pub struct Signal(Arc<watch::Sender<bool>>);

impl Signal {
    pub fn new() -> Self {
        Self(Arc::new(watch::Sender::new(false)))
    }

    pub fn set(&self) {
        self.0.send_replace(true);
    }

    pub async fn wait(&self) {
        let _ = self.0.subscribe().wait_for(|happened| *happened).await;
    }
}

/// The part of `ActiveCodexTurnContext` that never changes. A child agent keeps its parent's after
/// the parent's turn ended.
pub struct TurnContext {
    /// The turn's own input, or that of the root turn a child agent works for.
    pub input: Arc<ProviderAdapterV2TurnInput>,
    pub native_turn_id: String,
    pub app_thread: Value,
    pub thread_id: String,
    /// `None` for a child agent.
    pub run_id: Option<String>,
    pub provider_thread: Value,
    pub provider_turn_id: String,
    pub ordinal: u64,
    /// `providerNodeId`, `itemParentNodeId` and `rootNodeId`, which are the same node.
    pub node_id: String,
    pub started_at: String,
    /// The native thread of the child agent whose turn this is.
    pub subagent: Option<String>,
    /// `completionWake`: whether a command that ends after the turn wakes the agent.
    pub wakes: bool,
    /// `nativeStartReady`, for a turn Codex has queued: set once it runs or ended.
    pub native_start: Option<Signal>,
    /// `itemPositions`: the ordinal and the start of each native item. An approval of a child
    /// takes one in its root turn, which can have ended.
    positions: Mutex<HashMap<String, (u64, String)>>,
}

/// What a native item's node and turn item have in common with every other's.
pub struct ItemFrame<'a> {
    pub native_item_id: &'a str,
    pub node_id: &'a str,
    pub turn_item_id: &'a str,
    pub ordinal: u64,
    pub kind: &'a str,
    pub node_status: &'a str,
    pub status: &'a str,
    pub started_at: &'a str,
    pub completed_at: Option<&'a str>,
    pub updated_at: &'a str,
}

impl TurnContext {
    pub fn of_root(
        input: Arc<ProviderAdapterV2TurnInput>,
        native_turn_id: &str,
        started_at: String,
        wakes: bool,
        native_start: Option<Signal>,
    ) -> Self {
        Self {
            native_turn_id: native_turn_id.to_owned(),
            app_thread: input.app_thread.clone(),
            thread_id: input.thread_id.clone(),
            run_id: Some(input.run_id.clone()),
            provider_thread: input.provider_thread.clone(),
            provider_turn_id: derive::provider_turn(CODEX_PROVIDER, native_turn_id),
            ordinal: input.provider_turn_ordinal,
            node_id: input.root_node_id.clone(),
            started_at,
            subagent: None,
            wakes,
            native_start,
            positions: Mutex::default(),
            input,
        }
    }

    pub fn native_thread_id(&self) -> Option<&str> {
        native_thread_id_of(&self.provider_thread)
    }

    pub fn provider_thread_id(&self) -> &str {
        text_of(&self.provider_thread, "id").unwrap_or_default()
    }

    /// `resolveItemPosition`.
    pub fn position(&self, native_item_id: &str, started_at: Option<String>) -> (u64, String) {
        let mut positions = self
            .positions
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(position) = positions.get(native_item_id) {
            return position.clone();
        }
        let ordinal = self.ordinal * 100 + positions.len() as u64 + 1;
        let position = (ordinal, started_at.unwrap_or_else(now_iso));
        positions.insert(native_item_id.to_owned(), position.clone());
        position
    }

    /// A fresh native item id whose position has not been used yet.
    pub fn fresh_item_id(&self, stem: &str) -> String {
        let positions = self
            .positions
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        format!("{stem}:{}", positions.len())
    }

    /// The `OrchestrationV2ProviderTurn` record, without its optional fields.
    pub fn record(&self, status: &str, completed_at: Option<&str>) -> Value {
        json!({
            "id": self.provider_turn_id,
            "providerThreadId": self.provider_thread["id"],
            "nodeId": self.node_id,
            "runAttemptId": self.subagent.is_none().then_some(&self.input.attempt_id),
            "nativeTurnRef": native_ref(&self.native_turn_id),
            "ordinal": self.ordinal,
            "status": status,
            "startedAt": self.started_at,
            "completedAt": completed_at,
        })
    }

    pub fn updated(&self, provider_turn: Value) -> ProviderAdapterV2Event {
        ProviderAdapterV2Event::ProviderTurnUpdated(ProviderTurnUpdated {
            driver: CODEX_PROVIDER.to_owned(),
            thread_id: Some(self.thread_id.clone()),
            provider_turn,
            retained_runtime_request_ids: None,
        })
    }

    /// The node and the turn item of a native item, which its own type adds to.
    pub fn frame(&self, frame: &ItemFrame<'_>) -> (Value, Value) {
        let provider_thread_id = &self.provider_thread["id"];
        let node = json!({
            "id": frame.node_id,
            "threadId": self.thread_id,
            "runId": self.run_id,
            "parentNodeId": self.node_id,
            "rootNodeId": self.node_id,
            "kind": frame.kind,
            "status": frame.node_status,
            "countsForRun": false,
            "providerThreadId": provider_thread_id,
            "providerTurnId": self.provider_turn_id,
            "nativeItemRef": codex_native_item_ref(frame.native_item_id),
            "runtimeRequestId": null,
            "checkpointScopeId": null,
            "startedAt": frame.started_at,
            "completedAt": frame.completed_at,
        });
        let turn_item = json!({
            "id": frame.turn_item_id,
            "threadId": self.thread_id,
            "runId": self.run_id,
            "nodeId": frame.node_id,
            "providerThreadId": provider_thread_id,
            "providerTurnId": self.provider_turn_id,
            "nativeItemRef": codex_native_item_ref(frame.native_item_id),
            "parentItemId": null,
            "ordinal": frame.ordinal,
            "status": frame.status,
            "title": null,
            "startedAt": frame.started_at,
            "completedAt": frame.completed_at,
            "updatedAt": frame.updated_at,
        });
        (node, turn_item)
    }

    /// [`Self::frame`] with the ids and the position the native item itself has.
    pub fn item(
        &self,
        native_item_id: &str,
        kind: &str,
        (node_status, status): (&str, &str),
        completed: bool,
        updated_at: &str,
    ) -> (Value, Value) {
        let (ordinal, started_at) = self.position(native_item_id, None);
        self.frame(&ItemFrame {
            native_item_id,
            node_id: &derive::node_from_provider_item(CODEX_PROVIDER, native_item_id),
            turn_item_id: &derive::turn_item_from_provider_item(CODEX_PROVIDER, native_item_id),
            ordinal,
            kind,
            node_status,
            status,
            started_at: &started_at,
            completed_at: completed.then_some(updated_at),
            updated_at,
        })
    }
}
