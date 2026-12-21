#![allow(dead_code)]

//! Port of the `packages/provider-pi/src/server/adapter.ts` stream/compaction
//! emission group (lines 100–110 constants, 329–366 state/title helpers, and
//! 901, 1128–1424: `itemOrdinal`, `providerRef`, `baseItemFields`,
//! `emitItemNode`, `emitProviderRetry`, `compactionNativeItemId`,
//! `emitCompaction`, `emitStreamItem`, `scheduleStreamFlush`, `streamItemId`,
//! `streamItemFor`, `completeStreamItem`, `completeOpenStreamItems`,
//! `emitCommandOutputDelta`). Slice 7 of #1432 (C8). Events are JSON values
//! over an injected emit slice; ids/clock are injected (the `IdAllocator`
//! and `DateTime` services are later ports). The rest of `adapter.ts`
//! (4666 lines) is left for following sub-slices.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use crate::server_adapter_tool_output::content_text;
use crate::server_rpc::{pi_record_field, pi_record_number};

/// `PI_PROVIDER` (line 93).
pub const PI_PROVIDER: &str = "pi";
/// `PI_DRIVER_KIND` (line 94).
pub const PI_DRIVER_KIND: &str = PI_PROVIDER;
/// `STREAM_FLUSH_MS` (line 100).
pub const STREAM_FLUSH_MS: u64 = 50;
/// `PI_REQUEST_TIMEOUT_MS` (line 101).
pub const PI_REQUEST_TIMEOUT_MS: u64 = 15_000;
/// `PI_THINKING_LEVELS` (line 329).
pub const PI_THINKING_LEVELS: &[&str] =
    &["off", "minimal", "low", "medium", "high", "xhigh", "max"];

/// `providerRef` (lines 478–481): `{driver, nativeId, strength}`.
pub fn provider_ref(native_id: &str, strength: &str) -> Value {
    json!({"driver": PI_PROVIDER, "nativeId": native_id, "strength": strength})
}

/// Kind of a streamed item (`PiStreamItemState.kind`, lines 331–339).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PiStreamItemKind {
    AssistantMessage,
    Reasoning,
}

impl PiStreamItemKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AssistantMessage => "assistant_message",
            Self::Reasoning => "reasoning",
        }
    }
}

/// `PiStreamItemState` (lines 331–339); `started_at` is an ISO string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PiStreamItemState {
    pub native_item_id: String,
    pub kind: PiStreamItemKind,
    pub text: String,
    pub completed: bool,
    pub flush_scheduled: bool,
    pub published: bool,
    pub started_at: String,
}

/// `PiCompactionStatus` (line 341).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PiCompactionStatus {
    Running,
    Completed,
    Failed,
    Cancelled,
}

impl PiCompactionStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

/// `compactionTitle` (lines 355–366).
pub fn compaction_title(status: PiCompactionStatus) -> &'static str {
    match status {
        PiCompactionStatus::Running => "Compacting context...",
        PiCompactionStatus::Completed => "Context compacted",
        PiCompactionStatus::Failed => "Context compaction failed",
        PiCompactionStatus::Cancelled => "Context compaction stopped",
    }
}

/// `PiCompactionState` (lines 343–346).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PiCompactionState {
    pub native_item_id: String,
    pub started_at: String,
}

/// `PiProviderRetryState` (lines 348–353); failure/retry are the
/// `makeProviderFailure`/`makeProviderRetryTurnItem` payloads (JSON here).
#[derive(Debug, Clone, PartialEq)]
pub struct PiProviderRetryState {
    pub retry: Value,
    pub failure: Value,
    pub started_at: String,
    pub item_ordinal: i64,
}

/// `PiProviderRetry` emission status (line 1203).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PiProviderRetryStatus {
    Running,
    Completed,
    Failed,
    Interrupted,
    Cancelled,
}

impl PiProviderRetryStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
            Self::Cancelled => "cancelled",
        }
    }
}

/// `ActivePiTurn` fields this group reads/writes (lines 373–407); the full
/// turn type lands with the driver sub-slice. Timestamps are ISO strings.
#[derive(Debug, Clone, PartialEq)]
pub struct ActivePiTurn {
    pub thread_id: String,
    pub run_id: String,
    pub root_node_id: String,
    pub provider_thread_id: String,
    pub provider_turn_id: String,
    pub item_ordinals: HashMap<String, i64>,
    pub next_item_ordinal: i64,
    pub message_ordinal: i64,
    pub stream_items: HashMap<String, PiStreamItemState>,
    pub command_output_bytes: HashMap<String, i64>,
    pub active_compaction: Option<PiCompactionState>,
    pub active_provider_retry: Option<PiProviderRetryState>,
}

impl ActivePiTurn {
    pub fn new(
        thread_id: &str,
        run_id: &str,
        root_node_id: &str,
        provider_thread_id: &str,
        provider_turn_id: &str,
    ) -> Self {
        Self {
            thread_id: thread_id.to_string(),
            run_id: run_id.to_string(),
            root_node_id: root_node_id.to_string(),
            provider_thread_id: provider_thread_id.to_string(),
            provider_turn_id: provider_turn_id.to_string(),
            item_ordinals: HashMap::new(),
            next_item_ordinal: 0,
            message_ordinal: 0,
            stream_items: HashMap::new(),
            command_output_bytes: HashMap::new(),
            active_compaction: None,
            active_provider_retry: None,
        }
    }
}

/// `itemOrdinal` (lines 901–907).
pub fn item_ordinal(turn: &mut ActivePiTurn, native_item_id: &str) -> i64 {
    if let Some(existing) = turn.item_ordinals.get(native_item_id) {
        return *existing;
    }
    let ordinal = turn.next_item_ordinal;
    turn.next_item_ordinal += 1;
    turn.item_ordinals
        .insert(native_item_id.to_string(), ordinal);
    ordinal
}

/// Id derivation fn slice (`IdAllocator.derive.*`).
pub type DeriveIdFn = Arc<dyn Fn(&str, &str) -> String + Send + Sync>;

/// Id derivation slice (`IdAllocator.derive.*`): injected for determinism.
#[derive(Clone)]
pub struct PiIdDeriver {
    pub turn_item_from_provider_item: DeriveIdFn,
    pub node_from_provider_item: DeriveIdFn,
    pub message_from_provider_item: DeriveIdFn,
}

impl PiIdDeriver {
    pub fn turn_item(&self, native_item_id: &str) -> String {
        (self.turn_item_from_provider_item)(PI_PROVIDER, native_item_id)
    }

    pub fn node(&self, native_item_id: &str) -> String {
        (self.node_from_provider_item)(PI_PROVIDER, native_item_id)
    }

    pub fn message(&self, native_item_id: &str) -> String {
        (self.message_from_provider_item)(PI_PROVIDER, native_item_id)
    }
}

/// Clock slice (`DateTime.now` formatted ISO): injected for determinism.
pub type NowIsoFn = Arc<dyn Fn() -> String + Send + Sync>;

/// Emit slice (`emit`): appends one provider-adapter event.
pub type EmitFn = Arc<dyn Fn(Value) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// `baseItemFields` (lines 1128–1158).
pub fn base_item_fields(
    ids: &PiIdDeriver,
    turn: &mut ActivePiTurn,
    native_item_id: &str,
    started_at: &str,
    updated_at: &str,
    parent_native_item_id: Option<&str>,
) -> Value {
    let ordinal = item_ordinal(turn, native_item_id);
    json!({
        "id": ids.turn_item(native_item_id),
        "threadId": turn.thread_id,
        "runId": turn.run_id,
        "nodeId": ids.node(native_item_id),
        "providerThreadId": turn.provider_thread_id,
        "providerTurnId": turn.provider_turn_id,
        "nativeItemRef": provider_ref(native_item_id, "strong"),
        "parentItemId": parent_native_item_id.map(|parent| ids.turn_item(parent)),
        "ordinal": ordinal,
        "startedAt": started_at,
        "updatedAt": updated_at,
    })
}

/// `emitItemNode` (lines 1160–1198): emits a `node.updated` event.
#[allow(clippy::too_many_arguments)]
pub async fn emit_item_node(
    emit: &EmitFn,
    ids: &PiIdDeriver,
    turn: &ActivePiTurn,
    native_item_id: &str,
    kind: &str,
    status: &str,
    started_at: &str,
    completed_at: Option<&str>,
    parent_native_item_id: Option<&str>,
) {
    let parent_node_id = match parent_native_item_id {
        None => turn.root_node_id.clone(),
        Some(parent) => ids.node(parent),
    };
    emit(json!({
        "type": "node.updated",
        "driver": PI_PROVIDER,
        "node": {
            "id": ids.node(native_item_id),
            "threadId": turn.thread_id,
            "runId": turn.run_id,
            "parentNodeId": parent_node_id,
            "rootNodeId": turn.root_node_id,
            "kind": kind,
            "status": status,
            "countsForRun": false,
            "providerThreadId": turn.provider_thread_id,
            "providerTurnId": turn.provider_turn_id,
            "nativeItemRef": provider_ref(native_item_id, "strong"),
            "runtimeRequestId": null,
            "checkpointScopeId": null,
            "startedAt": started_at,
            "completedAt": completed_at,
        },
    }))
    .await;
}

/// `makeProviderRetryTurnItem` payload shape (failure.ts): the retry turn item
/// built by `emitProviderRetry` (lines 1200–1224).
pub fn provider_retry_turn_item(
    turn: &ActivePiTurn,
    retry_state: &PiProviderRetryState,
    status: PiProviderRetryStatus,
    updated_at: &str,
) -> Value {
    json!({
        "threadId": turn.thread_id,
        "runId": turn.run_id,
        "nodeId": turn.root_node_id,
        "providerThreadId": turn.provider_thread_id,
        "providerTurnId": turn.provider_turn_id,
        "ordinal": retry_state.item_ordinal,
        "failure": retry_state.failure,
        "retry": retry_state.retry,
        "status": status.as_str(),
        "startedAt": retry_state.started_at,
        "updatedAt": updated_at,
        "type": "provider_retry",
        "driver": PI_PROVIDER,
        "id": format!("provider-retry:{}", retry_state.item_ordinal),
    })
}

/// `emitProviderRetry` (lines 1200–1224).
pub async fn emit_provider_retry(
    emit: &EmitFn,
    turn: &ActivePiTurn,
    retry_state: &PiProviderRetryState,
    status: PiProviderRetryStatus,
    updated_at: &str,
) {
    emit(json!({
        "type": "turn_item.updated",
        "driver": PI_PROVIDER,
        "turnItem": provider_retry_turn_item(turn, retry_state, status, updated_at),
    }))
    .await;
}

/// `compactionNativeItemId` (lines 1226–1227).
pub fn compaction_native_item_id(turn: &ActivePiTurn) -> String {
    format!(
        "compaction:{}:{}",
        turn.provider_turn_id, turn.next_item_ordinal
    )
}

/// `emitCompaction` (lines 1229–1262). `details` carries summary/token counts.
#[allow(clippy::too_many_arguments)]
pub async fn emit_compaction(
    emit: &EmitFn,
    ids: &PiIdDeriver,
    turn: &mut ActivePiTurn,
    compaction: &PiCompactionState,
    status: PiCompactionStatus,
    summary: Option<&str>,
    before_token_count: Option<i64>,
    after_token_count: Option<i64>,
    now_iso: &NowIsoFn,
) {
    let emitted_at = now_iso();
    let completed_at: Option<String> = if status == PiCompactionStatus::Running {
        None
    } else {
        Some(emitted_at.clone())
    };
    emit_item_node(
        emit,
        ids,
        turn,
        &compaction.native_item_id,
        "system",
        status.as_str(),
        &compaction.started_at,
        completed_at.as_deref(),
        None,
    )
    .await;
    let mut turn_item = base_item_fields(
        ids,
        turn,
        &compaction.native_item_id,
        &compaction.started_at,
        &emitted_at,
        None,
    );
    if let Value::Object(map) = &mut turn_item {
        map.insert("status".to_string(), json!(status.as_str()));
        map.insert("title".to_string(), json!(compaction_title(status)));
        map.insert(
            "completedAt".to_string(),
            completed_at
                .as_ref()
                .map_or(Value::Null, |value| json!(value)),
        );
        map.insert("type".to_string(), json!("compaction"));
        map.insert("driver".to_string(), json!(PI_PROVIDER));
        if let Some(summary) = summary {
            map.insert("summary".to_string(), json!(summary));
        }
        if let Some(before) = before_token_count {
            map.insert("beforeTokenCount".to_string(), json!(before));
        }
        if let Some(after) = after_token_count {
            map.insert("afterTokenCount".to_string(), json!(after));
        }
    }
    emit(json!({
        "type": "turn_item.updated",
        "driver": PI_PROVIDER,
        "turnItem": turn_item,
    }))
    .await;
}

/// `emitStreamItem` (lines 1264–1337).
pub async fn emit_stream_item(
    emit: &EmitFn,
    ids: &PiIdDeriver,
    turn: &mut ActivePiTurn,
    native_item_id: &str,
    streaming: bool,
    now_iso: &NowIsoFn,
) {
    let item = match turn.stream_items.get_mut(native_item_id) {
        Some(item) => item,
        None => return,
    };
    item.published = true;
    let emitted_at = now_iso();
    let (kind, native_item_id_owned, started_at, text) = (
        item.kind,
        item.native_item_id.clone(),
        item.started_at.clone(),
        item.text.clone(),
    );
    let base = base_item_fields(
        ids,
        turn,
        &native_item_id_owned,
        &started_at,
        &emitted_at,
        None,
    );
    let node_status = if streaming { "running" } else { "completed" };
    emit_item_node(
        emit,
        ids,
        turn,
        &native_item_id_owned,
        kind.as_str(),
        node_status,
        &started_at,
        if streaming {
            None
        } else {
            Some(emitted_at.as_str())
        },
        None,
    )
    .await;
    let mut turn_item = base;
    if let Value::Object(map) = &mut turn_item {
        map.insert("status".to_string(), json!(node_status));
        map.insert("title".to_string(), Value::Null);
        map.insert(
            "completedAt".to_string(),
            if streaming {
                Value::Null
            } else {
                json!(emitted_at)
            },
        );
        map.insert("text".to_string(), json!(text));
        map.insert("streaming".to_string(), Value::Bool(streaming));
    }
    match kind {
        PiStreamItemKind::AssistantMessage => {
            let message_id = ids.message(&native_item_id_owned);
            if let Value::Object(map) = &mut turn_item {
                map.insert("type".to_string(), json!("assistant_message"));
                map.insert("messageId".to_string(), json!(message_id));
            }
            emit(json!({
                "type": "turn_item.updated",
                "driver": PI_PROVIDER,
                "turnItem": turn_item,
            }))
            .await;
            emit(json!({
                "type": "message.updated",
                "driver": PI_PROVIDER,
                "message": {
                    "id": message_id,
                    "threadId": turn.thread_id,
                    "runId": turn.run_id,
                    "nodeId": ids.node(&native_item_id_owned),
                    "role": "assistant",
                    "text": text,
                    "attachments": [],
                    "streaming": streaming,
                    "createdBy": "agent",
                    "creationSource": "provider",
                    "createdAt": started_at,
                    "updatedAt": emitted_at,
                },
            }))
            .await;
        }
        PiStreamItemKind::Reasoning => {
            if let Value::Object(map) = &mut turn_item {
                map.insert("type".to_string(), json!("reasoning"));
            }
            emit(json!({
                "type": "turn_item.updated",
                "driver": PI_PROVIDER,
                "turnItem": turn_item,
            }))
            .await;
        }
    }
}

/// `scheduleStreamFlush` decision (lines 1339–1353): whether a flush must be
/// scheduled now, and the flush itself after `STREAM_FLUSH_MS`.
pub fn stream_flush_needed(item: &PiStreamItemState) -> bool {
    !item.flush_scheduled && !item.completed
}

/// `flush_stream_item` (lines 1344–1352): waits, clears the flag, re-emits.
pub async fn flush_stream_item(
    emit: &EmitFn,
    ids: &PiIdDeriver,
    turn: &mut ActivePiTurn,
    native_item_id: &str,
    now_iso: &NowIsoFn,
) {
    tokio::time::sleep(Duration::from_millis(STREAM_FLUSH_MS)).await;
    let should_emit = match turn.stream_items.get_mut(native_item_id) {
        Some(item) => {
            item.flush_scheduled = false;
            !item.completed
        }
        None => false,
    };
    if should_emit {
        emit_stream_item(emit, ids, turn, native_item_id, true, now_iso).await;
    }
}

/// `streamItemId` (lines 1355–1356).
pub fn stream_item_id(turn: &ActivePiTurn, content_index: i64) -> String {
    format!(
        "{}:m{}:c{}",
        turn.provider_turn_id, turn.message_ordinal, content_index
    )
}

/// `streamItemFor` (lines 1358–1379).
pub fn stream_item_for(
    turn: &mut ActivePiTurn,
    kind: PiStreamItemKind,
    content_index: i64,
    now_iso: &NowIsoFn,
) -> String {
    let native_item_id = stream_item_id(turn, content_index);
    if turn.stream_items.contains_key(&native_item_id) {
        return native_item_id;
    }
    let started_at = now_iso();
    turn.stream_items.insert(
        native_item_id.clone(),
        PiStreamItemState {
            native_item_id: native_item_id.clone(),
            kind,
            text: String::new(),
            completed: false,
            flush_scheduled: false,
            published: false,
            started_at,
        },
    );
    item_ordinal(turn, &native_item_id);
    native_item_id
}

/// `completeStreamItem` decision (lines 1381–1390): returns whether an emit
/// happens; a shown-then-restarted-empty block still replaces what it showed.
pub fn complete_stream_item_decision(item: &PiStreamItemState, text: Option<&str>) -> bool {
    if item.completed {
        return false;
    }
    let effective_len = match text {
        Some(text) if !text.is_empty() => text.chars().count(),
        _ => item.text.chars().count(),
    };
    effective_len > 0 || item.published
}

/// `completeStreamItem` (lines 1381–1390) over the emit slice.
pub async fn complete_stream_item(
    emit: &EmitFn,
    ids: &PiIdDeriver,
    turn: &mut ActivePiTurn,
    native_item_id: &str,
    text: Option<&str>,
    now_iso: &NowIsoFn,
) {
    let item = match turn.stream_items.get_mut(native_item_id) {
        Some(item) => item,
        None => return,
    };
    if item.completed {
        return;
    }
    item.completed = true;
    if let Some(text) = text
        && !text.is_empty()
    {
        item.text = text.to_string();
    }
    let should_emit = !(item.text.is_empty() && !item.published);
    if should_emit {
        emit_stream_item(emit, ids, turn, native_item_id, false, now_iso).await;
    }
}

/// `completeOpenStreamItems` (lines 1392–1397).
pub async fn complete_open_stream_items(
    emit: &EmitFn,
    ids: &PiIdDeriver,
    turn: &mut ActivePiTurn,
    now_iso: &NowIsoFn,
) {
    let open: Vec<String> = turn
        .stream_items
        .values()
        .filter(|item| !item.completed)
        .map(|item| item.native_item_id.clone())
        .collect();
    for native_item_id in open {
        complete_stream_item(emit, ids, turn, &native_item_id, None, now_iso).await;
    }
}

/// `emitCommandOutputDelta` chunk computation (lines 1400–1424): Pi resends
/// the whole output tail on every update; stored snapshots grow quadratically.
pub fn command_output_delta_chunk(
    turn: &mut ActivePiTurn,
    tool_call_id: &str,
    result: &Value,
) -> Option<String> {
    let content = pi_record_field(result, "content")
        .cloned()
        .unwrap_or(Value::Null);
    let text = content_text(&content);
    let tail = text.as_bytes();
    let truncation = pi_record_field(result, "details")
        .and_then(|details| pi_record_field(details, "truncation"));
    let total_bytes = truncation
        .and_then(|value| pi_record_number(value, "totalBytes"))
        .map(|value| value as i64)
        .unwrap_or(tail.len() as i64);
    let previous_bytes = turn
        .command_output_bytes
        .get(tool_call_id)
        .copied()
        .unwrap_or(0);
    turn.command_output_bytes
        .insert(tool_call_id.to_string(), total_bytes);
    if total_bytes <= previous_bytes {
        return None;
    }
    let mut start = (tail.len() as i64 - (total_bytes - previous_bytes)).max(0) as usize;
    while start < tail.len() && (tail[start] & 0xc0) == 0x80 {
        start += 1;
    }
    let chunk = String::from_utf8_lossy(&tail[start..]).into_owned();
    if chunk.is_empty() { None } else { Some(chunk) }
}

/// `emitCommandOutputDelta` emission (lines 1414–1423).
pub async fn emit_command_output_delta(
    emit: &EmitFn,
    ids: &PiIdDeriver,
    turn: &mut ActivePiTurn,
    tool_call_id: &str,
    result: &Value,
) {
    let Some(chunk) = command_output_delta_chunk(turn, tool_call_id, result) else {
        return;
    };
    emit(json!({
        "type": "command_output.delta",
        "driver": PI_PROVIDER,
        "threadId": turn.thread_id,
        "itemId": ids.turn_item(tool_call_id),
        "chunk": chunk,
    }))
    .await;
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Mutex;

    fn ids() -> PiIdDeriver {
        PiIdDeriver {
            turn_item_from_provider_item: Arc::new(|driver, native| {
                format!("turn-item:{driver}:{native}")
            }),
            node_from_provider_item: Arc::new(|driver, native| format!("node:{driver}:{native}")),
            message_from_provider_item: Arc::new(|driver, native| {
                format!("message:{driver}:{native}")
            }),
        }
    }

    fn turn() -> ActivePiTurn {
        ActivePiTurn::new("thread-1", "run-1", "root-1", "provider-thread-1", "turn-1")
    }

    fn recorder() -> (EmitFn, Arc<Mutex<Vec<Value>>>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&events);
        let emit: EmitFn = Arc::new(move |event| {
            let captured = Arc::clone(&captured);
            Box::pin(async move {
                captured.lock().expect("events lock").push(event);
            })
        });
        (emit, events)
    }

    fn clock() -> NowIsoFn {
        Arc::new(|| "2026-01-01T00:00:00Z".to_string())
    }

    // TS: compactionTitle (lines 355-366).
    #[test]
    fn compaction_titles() {
        assert_eq!(
            compaction_title(PiCompactionStatus::Running),
            "Compacting context..."
        );
        assert_eq!(
            compaction_title(PiCompactionStatus::Completed),
            "Context compacted"
        );
        assert_eq!(
            compaction_title(PiCompactionStatus::Failed),
            "Context compaction failed"
        );
        assert_eq!(
            compaction_title(PiCompactionStatus::Cancelled),
            "Context compaction stopped"
        );
        assert_eq!(PI_THINKING_LEVELS.len(), 7);
        assert_eq!(STREAM_FLUSH_MS, 50);
        assert_eq!(PI_REQUEST_TIMEOUT_MS, 15_000);
    }

    // TS: providerRef + itemOrdinal allocation (lines 478-481, 901-907).
    #[test]
    fn provider_ref_and_ordinals() {
        assert_eq!(
            provider_ref("native-1", "strong"),
            json!({"driver": "pi", "nativeId": "native-1", "strength": "strong"})
        );
        let mut turn = self::turn();
        assert_eq!(item_ordinal(&mut turn, "a"), 0);
        assert_eq!(item_ordinal(&mut turn, "b"), 1);
        assert_eq!(item_ordinal(&mut turn, "a"), 0, "existing ordinal reused");
        assert_eq!(turn.next_item_ordinal, 2);
    }

    // TS: streamItemId/streamItemFor dedupe (lines 1355-1379).
    #[test]
    fn stream_items_dedupe_by_id() {
        let mut turn = self::turn();
        let first = stream_item_for(&mut turn, PiStreamItemKind::AssistantMessage, 0, &clock());
        assert_eq!(first, "turn-1:m0:c0");
        turn.stream_items.get_mut(&first).expect("item").text = "hello".to_string();
        let again = stream_item_for(&mut turn, PiStreamItemKind::Reasoning, 0, &clock());
        assert_eq!(again, first);
        assert_eq!(
            turn.stream_items.get(&first).expect("item").text,
            "hello",
            "existing item returned untouched"
        );
        assert_eq!(turn.item_ordinals.get(&first), Some(&0));
    }

    // TS: completeStreamItem empty-unpublished suppression (lines 1381-1390).
    #[tokio::test]
    async fn complete_suppresses_empty_unpublished() {
        let (emit, events) = recorder();
        let ids = ids();
        let mut turn = self::turn();
        let native = stream_item_for(&mut turn, PiStreamItemKind::AssistantMessage, 0, &clock());
        complete_stream_item(&emit, &ids, &mut turn, &native, None, &clock()).await;
        assert!(events.lock().expect("lock").is_empty(), "nothing emitted");

        // With replacement text it emits a completed assistant message + message.updated.
        let native2 = stream_item_for(&mut turn, PiStreamItemKind::AssistantMessage, 1, &clock());
        complete_stream_item(&emit, &ids, &mut turn, &native2, Some("done"), &clock()).await;
        let captured = events.lock().expect("lock").clone();
        assert_eq!(captured.len(), 3, "{captured:?}");
        assert_eq!(captured[0]["type"], json!("node.updated"));
        assert_eq!(captured[1]["type"], json!("turn_item.updated"));
        assert_eq!(captured[1]["turnItem"]["type"], json!("assistant_message"));
        assert_eq!(captured[1]["turnItem"]["text"], json!("done"));
        assert_eq!(captured[1]["turnItem"]["streaming"], json!(false));
        assert_eq!(captured[2]["type"], json!("message.updated"));
        assert_eq!(captured[2]["message"]["text"], json!("done"));
        assert_eq!(captured[2]["message"]["role"], json!("assistant"));
    }

    // TS: reasoning items emit turn_item only (no message.updated).
    #[tokio::test]
    async fn reasoning_emits_turn_item_only() {
        let (emit, events) = recorder();
        let ids = ids();
        let mut turn = self::turn();
        let native = stream_item_for(&mut turn, PiStreamItemKind::Reasoning, 0, &clock());
        turn.stream_items.get_mut(&native).expect("item").text = "thinking".to_string();
        complete_stream_item(&emit, &ids, &mut turn, &native, None, &clock()).await;
        let captured = events.lock().expect("lock").clone();
        assert_eq!(captured.len(), 2, "{captured:?}");
        assert_eq!(captured[1]["turnItem"]["type"], json!("reasoning"));
        assert_eq!(captured[1]["turnItem"]["text"], json!("thinking"));
    }

    // TS: emitCompaction running vs completed completedAt handling (lines 1229-1262).
    #[tokio::test]
    async fn compaction_emission() {
        let (emit, events) = recorder();
        let ids = ids();
        let mut turn = self::turn();
        let compaction = PiCompactionState {
            native_item_id: compaction_native_item_id(&turn),
            started_at: "2026-01-01T00:00:00Z".to_string(),
        };
        assert_eq!(compaction.native_item_id, "compaction:turn-1:0");
        emit_compaction(
            &emit,
            &ids,
            &mut turn,
            &compaction,
            PiCompactionStatus::Running,
            None,
            None,
            None,
            &clock(),
        )
        .await;
        emit_compaction(
            &emit,
            &ids,
            &mut turn,
            &compaction,
            PiCompactionStatus::Completed,
            Some("summary text"),
            Some(1_000),
            Some(200),
            &clock(),
        )
        .await;
        let captured = events.lock().expect("lock").clone();
        assert_eq!(captured.len(), 4, "{captured:?}");
        assert_eq!(captured[0]["node"]["status"], json!("running"));
        assert_eq!(captured[0]["node"]["completedAt"], Value::Null);
        assert_eq!(
            captured[1]["turnItem"]["title"],
            json!("Compacting context...")
        );
        assert_eq!(captured[2]["node"]["status"], json!("completed"));
        assert_eq!(captured[3]["turnItem"]["title"], json!("Context compacted"));
        assert_eq!(captured[3]["turnItem"]["summary"], json!("summary text"));
        assert_eq!(captured[3]["turnItem"]["beforeTokenCount"], json!(1_000));
        assert_eq!(captured[3]["turnItem"]["afterTokenCount"], json!(200));
        assert_eq!(captured[3]["turnItem"]["type"], json!("compaction"));
    }

    // TS: emitProviderRetry turn-item shape (lines 1200-1224).
    #[tokio::test]
    async fn provider_retry_emission() {
        let (emit, events) = recorder();
        let turn = self::turn();
        let retry_state = PiProviderRetryState {
            retry: json!({"delayMs": 1000}),
            failure: json!({"message": "boom"}),
            started_at: "2026-01-01T00:00:00Z".to_string(),
            item_ordinal: 3,
        };
        emit_provider_retry(
            &emit,
            &turn,
            &retry_state,
            PiProviderRetryStatus::Running,
            "2026-01-01T00:00:01Z",
        )
        .await;
        let captured = events.lock().expect("lock").clone();
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0]["type"], json!("turn_item.updated"));
        assert_eq!(captured[0]["turnItem"]["ordinal"], json!(3));
        assert_eq!(captured[0]["turnItem"]["status"], json!("running"));
        assert_eq!(captured[0]["turnItem"]["retry"]["delayMs"], json!(1000));
    }

    // TS: emitCommandOutputDelta tail-diffing (lines 1400-1424).
    #[test]
    fn command_output_delta_tail_diffing() {
        let mut turn = self::turn();
        let first = json!({
            "content": [{"type": "text", "text": "hello"}],
            "details": {"truncation": {"totalBytes": 5}},
        });
        assert_eq!(
            command_output_delta_chunk(&mut turn, "bash-1", &first).as_deref(),
            Some("hello")
        );
        // Replay of the same tail yields nothing; growth yields the suffix only.
        assert_eq!(
            command_output_delta_chunk(&mut turn, "bash-1", &first),
            None
        );
        let grown = json!({
            "content": [{"type": "text", "text": "hello world"}],
            "details": {"truncation": {"totalBytes": 11}},
        });
        assert_eq!(
            command_output_delta_chunk(&mut turn, "bash-1", &grown).as_deref(),
            Some(" world")
        );
        // Without truncation info, byte length is the total.
        let plain = json!({"content": [{"type": "text", "text": "abc"}]});
        assert_eq!(
            command_output_delta_chunk(&mut turn, "bash-2", &plain).as_deref(),
            Some("abc")
        );
        assert_eq!(
            command_output_delta_chunk(&mut turn, "bash-2", &plain),
            None
        );
    }

    // TS: baseItemFields parent derivation (lines 1128-1158).
    #[test]
    fn base_fields_parent_derivation() {
        let ids = ids();
        let mut turn = self::turn();
        let with_parent = base_item_fields(
            &ids,
            &mut turn,
            "child-1",
            "2026-01-01T00:00:00Z",
            "2026-01-01T00:00:01Z",
            Some("parent-1"),
        );
        assert_eq!(with_parent["parentItemId"], json!("turn-item:pi:parent-1"));
        assert_eq!(with_parent["ordinal"], json!(0));
        let without_parent = base_item_fields(
            &ids,
            &mut turn,
            "solo-1",
            "2026-01-01T00:00:00Z",
            "2026-01-01T00:00:01Z",
            None,
        );
        assert_eq!(without_parent["parentItemId"], Value::Null);
        assert_eq!(without_parent["ordinal"], json!(1));
    }
}
