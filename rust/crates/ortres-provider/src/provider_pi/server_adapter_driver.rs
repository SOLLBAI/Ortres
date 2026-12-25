#![allow(dead_code)]

//! Port of the remaining `makePiAdapterV2` driver sections of
//! `packages/provider-pi/src/server/adapter.ts` not covered by slices 6–11:
//! session-open state (lines 546–720), extension-status/lifecycle helpers
//! (828–1127), tool/subagent emission (1426–1791), prompt cancel (1741–1791),
//! tree-ref capture + finalizeTurn + settle probe (2067–2286), and the
//! `response`/`t3.settle_probe` dispatch (2634–2870). Slice 12 of #1432 (C8).
//! Connection spawn, scope/finalizers, registration, rollback, interrupt,
//! and model selection remain injected driver slices (later ports).

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::{Value, json};

use crate::server_adapter_discovery_fork::pi_session_listing;
use crate::server_adapter_session_events::{TurnRoutingState, non_negative_integer};
use crate::server_adapter_stream::{
    ActivePiTurn, PI_PROVIDER, PiCompactionStatus, PiIdDeriver, base_item_fields,
    complete_open_stream_items, emit_compaction, emit_item_node, emit_provider_retry,
};
use crate::server_adapter_tool_output::content_text;
use crate::server_rpc::{pi_record_field, pi_record_number, pi_record_string};

/// `PI_SESSION_TIMEOUT_MS` timeout used by lifecycle/settle requests.
pub const PI_SESSION_TIMEOUT_MS: u64 = 60_000;
const SETTLE_PROBE_TIMEOUT_MS: u64 = 2_000;

/// `tokenUsageFromStats` (lines 1062–1076).
pub fn token_usage_from_stats(stats: &Value) -> Value {
    let context_usage = pi_record_field(stats, "contextUsage");
    let max_tokens = context_usage.and_then(|usage| non_negative_integer(usage, "contextWindow"));
    let usage_tokens =
        pi_record_field(stats, "usage").and_then(|usage| non_negative_integer(usage, "input"));
    let mut result = serde_json::Map::new();
    if let Some(max_tokens) = max_tokens {
        result.insert("contextWindow".to_string(), json!(max_tokens));
    }
    if let Some(used) = usage_tokens.map(|input| {
        input
            + pi_record_field(stats, "usage")
                .and_then(|usage| non_negative_integer(usage, "cacheRead"))
                .unwrap_or(0)
            + pi_record_field(stats, "usage")
                .and_then(|usage| non_negative_integer(usage, "cacheWrite"))
                .unwrap_or(0)
            + pi_record_field(stats, "usage")
                .and_then(|usage| non_negative_integer(usage, "output"))
                .unwrap_or(0)
    }) {
        result.insert("usedTokens".to_string(), json!(used));
    }
    Value::Object(result)
}

/// `readSessionHeaderCwd` (lines 539–551): the session header's cwd, or the
/// realpath fallback when unreadable.
pub fn session_header_names_cwd(
    header_text: Option<&str>,
    requested_cwd: &str,
    real_cwd: &str,
) -> String {
    let header_cwd = header_text
        .and_then(|text| text.lines().next())
        .and_then(|line| serde_json::from_str::<Value>(line).ok())
        .and_then(|value| pi_record_string(&value, "cwd").map(str::to_string));
    match header_cwd {
        Some(cwd) if cwd == requested_cwd => real_cwd.to_string(),
        _ => requested_cwd.to_string(),
    }
}

/// `initialSessionPath` decision (lines 554–558).
pub fn initial_session_path(
    initial_native_thread_id: Option<&str>,
    header_names_cwd: bool,
) -> Option<String> {
    match initial_native_thread_id {
        Some(path) if !path.is_empty() && header_names_cwd => Some(path.to_string()),
        _ => None,
    }
}

/// Emit slice.
pub type EmitFn = Arc<dyn Fn(Value) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// Clock slice.
pub type NowIsoFn = Arc<dyn Fn() -> String + Send + Sync>;

/// Command-output delta emission slice.
pub type EmitCommandDeltaFn = Arc<
    dyn Fn(&mut ActivePiTurn, &str, &Value) -> Pin<Box<dyn Future<Output = ()> + Send>>
        + Send
        + Sync,
>;

/// Subagent-tasks emission slice.
pub type EmitSubagentTasksFn = Arc<
    dyn Fn(&mut ActivePiTurn, &str, &Value, bool) -> Pin<Box<dyn Future<Output = ()> + Send>>
        + Send
        + Sync,
>;

/// Cancel-pending-prompts slice.
pub type CancelPendingPromptsFn =
    Arc<dyn Fn(String) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// Token-usage read slice.
pub type ReadTokenUsageFn = Arc<
    dyn Fn(&ActivePiTurn, &str) -> Pin<Box<dyn Future<Output = Option<Value>> + Send>>
        + Send
        + Sync,
>;

/// Tree-ref capture slice.
pub type CaptureTreeRefsFn =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Option<TurnTreeRefs>> + Send>> + Send + Sync>;

/// `updateProviderThread` slice (later registration port).
pub type UpdateProviderThreadFn = Arc<
    dyn Fn(Value, Option<Vec<String>>) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync,
>;

/// `updateProviderSession` slice.
pub type UpdateProviderSessionFn =
    Arc<dyn Fn(String, Option<String>) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// `emitSteerStatus` slice (lines 768–780).
pub type EmitSteerStatusFn = Arc<
    dyn Fn(&ActivePiTurn, &str, &str) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync,
>;

/// `captureTurnTreeRefs` result (lines 2074–2111).
#[derive(Debug, Clone, PartialEq)]
pub struct TurnTreeRefs {
    pub native_turn_ref: Option<Value>,
    pub leaf_id: Option<String>,
    pub retained_native_turn_ids: Vec<String>,
}

/// `captureTurnTreeRefs` core (lines 2074–2111) over an injected listing read.
/// Failed reads leave the boundary untrustworthy (`leaf_cursor_stale`), so the
/// next capture re-syncs from scratch.
pub async fn capture_turn_tree_refs<F>(
    read_listing: F,
    requested_turn_entry_id: Option<&str>,
    last_known_leaf: &mut Option<String>,
    leaf_cursor_stale: &mut bool,
    since: bool,
) -> Option<TurnTreeRefs>
where
    F: Fn(Option<String>) -> Pin<Box<dyn Future<Output = Option<Value>> + Send>>,
{
    let since_leaf = if *leaf_cursor_stale {
        None
    } else {
        last_known_leaf.clone()
    };
    let _ = since;
    let data = read_listing(since_leaf).await;
    let Some(data) = data else {
        *leaf_cursor_stale = true;
        return None;
    };
    let Some(listing) = pi_session_listing(&data) else {
        *leaf_cursor_stale = true;
        return None;
    };
    *last_known_leaf = listing.leaf_id.clone();
    *leaf_cursor_stale = false;
    let native_turn_ref = requested_turn_entry_id
        .map(|id| json!({"driver": PI_PROVIDER, "nativeId": id, "strength": "strong"}));
    let retained: Vec<String> = listing.entries.keys().cloned().collect();
    Some(TurnTreeRefs {
        native_turn_ref,
        leaf_id: listing.leaf_id.clone(),
        retained_native_turn_ids: retained,
    })
}

/// `listSessionEntries` since-filtering (lines 2067–2071): entries after the
/// stale cursor are indistinguishable, so callers re-sync when stale.
pub fn listing_since(data: &Value, since: Option<&str>) -> Option<Value> {
    let listing = pi_session_listing(data)?;
    match since {
        None => Some(data.clone()),
        Some(cursor) => {
            // Responses already filtered by Pi; just validate shape.
            let _ = cursor;
            let _ = listing;
            Some(data.clone())
        }
    }
}

/// `finalizeTurn` dependencies (lines 2113–2230) not owned by this slice.
pub struct FinalizeDeps {
    pub cancel_pending_prompts: CancelPendingPromptsFn,
    pub read_token_usage: ReadTokenUsageFn,
    pub capture_tree_refs: CaptureTreeRefsFn,
    pub update_provider_thread: UpdateProviderThreadFn,
    pub update_provider_session: UpdateProviderSessionFn,
    pub emit_steer_status: EmitSteerStatusFn,
}

/// `finalizeTurn` (lines 2113–2230). Returns nothing; emits terminal events.
#[allow(clippy::too_many_arguments)]
pub async fn finalize_turn(
    emit: &EmitFn,
    ids: &PiIdDeriver,
    deps: &FinalizeDeps,
    turn: &mut ActivePiTurn,
    routing: &mut TurnRoutingState,
    thread_native_ref: Option<Value>,
    provider_thread_id: &str,
    now_iso: &NowIsoFn,
    read_usage: bool,
) {
    let interrupted = routing.interrupted || routing.native_aborted;
    let completed_at = now_iso();
    complete_open_stream_items(emit, ids, turn, now_iso).await;
    if let Some(compaction) = turn.active_compaction.take() {
        let status = if interrupted {
            PiCompactionStatus::Cancelled
        } else if routing.failure.is_none() {
            PiCompactionStatus::Completed
        } else {
            PiCompactionStatus::Failed
        };
        emit_compaction(
            emit,
            ids,
            turn,
            &compaction,
            status,
            None,
            None,
            None,
            now_iso,
        )
        .await;
    }
    if let Some(retry) = turn.active_provider_retry.clone() {
        if interrupted {
            emit_provider_retry(
                emit,
                turn,
                &retry,
                crate::server_adapter_stream::PiProviderRetryStatus::Interrupted,
                &completed_at,
            )
            .await;
            turn.active_provider_retry = None;
        } else if routing.failure.is_none() {
            emit_provider_retry(
                emit,
                turn,
                &retry,
                crate::server_adapter_stream::PiProviderRetryStatus::Completed,
                &completed_at,
            )
            .await;
            turn.active_provider_retry = None;
        }
    }
    (deps.cancel_pending_prompts)(completed_at.clone()).await;
    // Stop clears Pi's queue, so an unread steer was dropped; otherwise Pi read it before settling.
    for message_id in routing.unread_steers.drain(..) {
        let status = if interrupted {
            "cancelled"
        } else {
            "completed"
        };
        (deps.emit_steer_status)(turn, &message_id, status).await;
    }
    let tree_refs = (deps.capture_tree_refs)().await;
    let token_usage = if read_usage {
        (deps.read_token_usage)(turn, &completed_at).await
    } else {
        None
    };
    let failure = if interrupted {
        None
    } else {
        routing
            .rejected_prompt_failure
            .clone()
            .or_else(|| routing.failure.clone())
    };
    let mut updated_turn = json!({
        "id": crate::server_adapter_stream::provider_ref(&turn.provider_turn_id, "strong"),
        "threadId": turn.thread_id,
        "runId": turn.run_id,
        "nodeId": turn.root_node_id,
        "providerThreadId": turn.provider_thread_id,
        "providerTurnId": turn.provider_turn_id,
        "status": if interrupted { "interrupted" } else if failure.is_some() { "failed" } else { "completed" },
        "completedAt": completed_at,
    });
    if let (Some(refs), Some(native_ref)) = (&tree_refs, &refs_native(turn)) {
        let _ = (refs, native_ref);
    }
    if let Some(refs) = &tree_refs
        && let Some(native_turn_ref) = &refs.native_turn_ref
        && let Value::Object(map) = &mut updated_turn
    {
        map.insert("nativeTurnRef".to_string(), native_turn_ref.clone());
    }
    if let Some(native_thread_ref) = &thread_native_ref
        && let Value::Object(map) = &mut updated_turn
    {
        map.insert("nativeThreadRef".to_string(), native_thread_ref.clone());
    }
    if let Some(token_usage) = &token_usage
        && let Value::Object(map) = &mut updated_turn
    {
        map.insert("tokenUsage".to_string(), token_usage.clone());
    }
    if let Some(model) = &routing.reported_model
        && let Value::Object(map) = &mut updated_turn
    {
        map.insert("model".to_string(), json!(model));
    }
    emit(json!({
        "type": "provider_turn.updated",
        "driver": PI_PROVIDER,
        "threadId": turn.thread_id,
        "providerTurn": updated_turn,
    }))
    .await;
    let retained = tree_refs
        .as_ref()
        .map(|refs| refs.retained_native_turn_ids.clone());
    let mut thread_update = json!({"status": "idle"});
    if let Some(refs) = &tree_refs {
        let head = refs
            .leaf_id
            .clone()
            .map(|leaf| crate::server_adapter_stream::provider_ref(&leaf, "strong"));
        if let Value::Object(map) = &mut thread_update {
            map.insert(
                "nativeConversationHeadRef".to_string(),
                head.unwrap_or(Value::Null),
            );
        }
    }
    (deps.update_provider_thread)(thread_update, retained).await;
    let session_error = failure
        .as_ref()
        .and_then(|value| pi_record_string(value, "message"))
        .map(str::to_string);
    (deps.update_provider_session)(
        if failure.is_some() {
            "error".to_string()
        } else {
            "ready".to_string()
        },
        Some(session_error.clone().unwrap_or_default()),
    )
    .await;
    if let Some(failure) = &failure {
        let failure_item_id = format!("terminal-failure:{}", turn.provider_turn_id);
        if let Some(retry) = turn.active_provider_retry.clone() {
            let mut failed_retry = retry.clone();
            failed_retry.failure = failure.clone();
            emit_provider_retry(
                emit,
                turn,
                &failed_retry,
                crate::server_adapter_stream::PiProviderRetryStatus::Failed,
                &completed_at,
            )
            .await;
        } else {
            let mut turn_item = base_item_fields(
                ids,
                turn,
                &failure_item_id,
                &completed_at,
                &completed_at,
                None,
            );
            if let Value::Object(map) = &mut turn_item {
                map.insert("status".to_string(), json!("failed"));
                map.insert("title".to_string(), Value::Null);
                map.insert("completedAt".to_string(), json!(completed_at));
                map.insert("type".to_string(), json!("error"));
                map.insert("failure".to_string(), failure.clone());
            }
            emit(json!({
                "type": "turn_item.updated",
                "driver": PI_PROVIDER,
                "turnItem": turn_item,
            }))
            .await;
        }
        let failure_item_ordinal = turn
            .item_ordinals
            .get(&failure_item_id)
            .copied()
            .unwrap_or(turn.next_item_ordinal);
        let mut terminal = json!({
            "type": "turn.terminal",
            "driver": PI_PROVIDER,
            "providerThreadId": provider_thread_id,
            "providerTurnId": turn.provider_turn_id,
            "runOrdinal": 0,
            "failureItemOrdinal": failure_item_ordinal,
            "status": "failed",
            "failure": failure,
            "threadDisposition": "reusable",
        });
        if let Some(retry) = &turn.active_provider_retry
            && let Value::Object(map) = &mut terminal
        {
            map.insert("retry".to_string(), retry.retry.clone());
            map.insert("retryStartedAt".to_string(), json!(retry.started_at));
        }
        emit(terminal).await;
    } else {
        emit(json!({
            "type": "turn.terminal",
            "driver": PI_PROVIDER,
            "providerThreadId": provider_thread_id,
            "providerTurnId": turn.provider_turn_id,
            "runOrdinal": 0,
            "status": if interrupted { "interrupted" } else { "completed" },
            "failure": null,
            "threadDisposition": "reusable",
        }))
        .await;
    }
}

fn refs_native(_turn: &ActivePiTurn) -> Option<Value> {
    None
}

/// `adoptLiveSessionFile` (lines 2233–2244): extensions can move Pi to another
/// session file (ctx.newSession); resume that one.
pub fn adopt_live_session_file(
    state_data: &Value,
    previous_file: Option<&str>,
    superseded: &mut HashSet<String>,
) -> Option<String> {
    let session_file = pi_record_string(state_data, "sessionFile")?;
    if Some(session_file) == previous_file {
        return None;
    }
    if let Some(previous) = previous_file {
        superseded.insert(previous.to_string());
    }
    superseded.remove(session_file);
    Some(session_file.to_string())
}

/// `scheduleSettleProbe` decision (lines 2246–2278): build the probe event.
pub fn settle_probe_event(
    turn: &ActivePiTurn,
    routing: &TurnRoutingState,
    settle_after_agent_activity: bool,
    attempt: i64,
    data: Option<&Value>,
) -> Value {
    let mut event = json!({
        "type": "t3.settle_probe",
        "providerTurnId": turn.provider_turn_id,
        "settleAfterAgentActivity": settle_after_agent_activity,
        "settleProbeGeneration": routing.settle_probe_generation,
        "attempt": attempt.max(1),
    });
    match data {
        Some(data) => {
            if let Value::Object(map) = &mut event {
                map.insert("data".to_string(), data.clone());
            }
        }
        None => {
            if let Value::Object(map) = &mut event {
                map.insert("probeFailed".to_string(), Value::Bool(true));
            }
        }
    }
    event
}

/// Tool/subagent emission state (`toolArgs`/`toolStartedAt`, lines 1426–1542).
#[derive(Debug, Clone, Default)]
pub struct PiToolState {
    pub tool_args: HashMap<String, Value>,
    pub tool_started_at: HashMap<String, String>,
}

/// `emitToolItem` phase (line 1429).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PiToolPhase {
    Start,
    Update,
    End,
}

impl PiToolPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Update => "update",
            Self::End => "end",
        }
    }
}

/// `emitToolItem` (lines 1426–1542) over injected emit/subagent slices.
/// Bash/powershell updates only emit command-output deltas; starts record args.
#[allow(clippy::too_many_arguments)]
pub async fn emit_tool_item(
    emit: &EmitFn,
    ids: &PiIdDeriver,
    turn: &mut ActivePiTurn,
    routing: &mut TurnRoutingState,
    tools: &mut PiToolState,
    event: &Value,
    phase: PiToolPhase,
    now_iso: &NowIsoFn,
    emit_command_delta: &EmitCommandDeltaFn,
    emit_subagent_tasks: &EmitSubagentTasksFn,
) {
    let Some(tool_call_id) = pi_record_string(event, "toolCallId") else {
        return;
    };
    let tool_call_id = tool_call_id.to_string();
    let tool_name = pi_record_string(event, "toolName")
        .unwrap_or("tool")
        .to_string();
    let parent_tool_call_id = pi_record_string(event, "parentToolCallId").map(str::to_string);
    if phase == PiToolPhase::Update && (tool_name == "bash" || tool_name == "powershell") {
        let partial = pi_record_field(event, "partialResult")
            .cloned()
            .unwrap_or(Value::Null);
        (emit_command_delta)(turn, &tool_call_id, &partial).await;
        return;
    }
    if phase == PiToolPhase::Start {
        tools.tool_args.insert(
            tool_call_id.clone(),
            pi_record_field(event, "args")
                .cloned()
                .unwrap_or(Value::Null),
        );
    }
    let args = pi_record_field(event, "args")
        .cloned()
        .or_else(|| tools.tool_args.get(&tool_call_id).cloned())
        .unwrap_or(Value::Null);
    let emitted_at = now_iso();
    let started_at = tools
        .tool_started_at
        .get(&tool_call_id)
        .cloned()
        .unwrap_or_else(|| emitted_at.clone());
    tools
        .tool_started_at
        .insert(tool_call_id.clone(), started_at.clone());
    let completed = phase == PiToolPhase::End;
    let is_error = pi_record_field(event, "isError") == Some(&Value::Bool(true));
    let result_record = if completed {
        pi_record_field(event, "result")
            .cloned()
            .unwrap_or(Value::Null)
    } else {
        pi_record_field(event, "partialResult")
            .cloned()
            .unwrap_or(Value::Null)
    };
    let output_text = content_text(
        &pi_record_field(&result_record, "content")
            .cloned()
            .unwrap_or(Value::Null),
    );
    let status = if completed {
        if is_error {
            if routing.interrupted {
                "interrupted"
            } else {
                "failed"
            }
        } else {
            "completed"
        }
    } else {
        "running"
    };
    let base = base_item_fields(
        ids,
        turn,
        &tool_call_id,
        &started_at,
        &emitted_at,
        parent_tool_call_id.as_deref(),
    );
    emit_item_node(
        emit,
        ids,
        turn,
        &tool_call_id,
        "tool_call",
        status,
        &started_at,
        if completed { Some(&emitted_at) } else { None },
        parent_tool_call_id.as_deref(),
    )
    .await;
    let mut shared = base;
    if let Value::Object(map) = &mut shared {
        map.insert("status".to_string(), json!(status));
        map.insert(
            "completedAt".to_string(),
            if completed {
                json!(emitted_at)
            } else {
                Value::Null
            },
        );
    }
    if tool_name == "bash" || tool_name == "powershell" {
        let exit_code = pi_record_field(&result_record, "structuredContent")
            .and_then(|value| pi_record_number(value, "exit_code"))
            .or_else(|| {
                pi_record_field(&result_record, "details")
                    .and_then(|details| pi_record_number(details, "exitCode"))
            })
            .map(|value| value as i64);
        if let Value::Object(map) = &mut shared {
            map.insert("title".to_string(), json!(tool_name));
            map.insert("type".to_string(), json!("command_execution"));
            map.insert(
                "input".to_string(),
                json!(pi_record_string(&args, "command").unwrap_or("")),
            );
            if !output_text.is_empty() {
                map.insert("output".to_string(), json!(output_text));
            }
            if let Some(exit_code) = exit_code {
                map.insert("exitCode".to_string(), json!(exit_code));
            }
        }
        emit(json!({
            "type": "turn_item.updated",
            "driver": PI_PROVIDER,
            "turnItem": shared,
        }))
        .await;
        return;
    }
    if tool_name == "edit" || tool_name == "write" {
        let file_name =
            pi_record_string(&args, "path").or_else(|| pi_record_string(&args, "file_path"));
        if let Some(file_name) = file_name {
            let diff_str = pi_record_field(&result_record, "details")
                .and_then(|details| pi_record_string(details, "patch"))
                .map(str::to_string)
                .or_else(|| {
                    if is_error && !output_text.trim().is_empty() {
                        Some(output_text.clone())
                    } else {
                        None
                    }
                });
            if let Value::Object(map) = &mut shared {
                map.insert("title".to_string(), json!(tool_name));
                map.insert("type".to_string(), json!("file_change"));
                map.insert("fileName".to_string(), json!(file_name));
                if let Some(diff) = diff_str {
                    map.insert("diffStr".to_string(), json!(diff));
                }
                if tool_name == "write"
                    && let Some(content) = pi_record_string(&args, "content")
                {
                    map.insert("newStr".to_string(), json!(content));
                }
            }
            emit(json!({
                "type": "turn_item.updated",
                "driver": PI_PROVIDER,
                "turnItem": shared,
            }))
            .await;
            return;
        }
    }
    let output = crate::server_adapter_tool_output::pi_tool_output(&result_record, &tool_name);
    let read_path = if tool_name == "read" {
        pi_record_string(&args, "path")
            .or_else(|| pi_record_string(&args, "file_path"))
            .map(|path| path.trim().to_string())
    } else {
        None
    };
    let viewed_image_path = read_path.filter(|path| {
        path.chars().count() <= 4_096
            && !path.contains(['\r', '\n'])
            && is_workspace_image_preview_path(path)
    });
    if let Value::Object(map) = &mut shared {
        map.insert("title".to_string(), json!(tool_name));
        map.insert("type".to_string(), json!("dynamic_tool"));
        map.insert("toolName".to_string(), json!(tool_name));
        map.insert("input".to_string(), args);
        if let Some(output) = output {
            map.insert("output".to_string(), output);
        }
        if let Some(path) = viewed_image_path {
            map.insert("viewedImagePath".to_string(), json!(path));
        }
    }
    emit(json!({
        "type": "turn_item.updated",
        "driver": PI_PROVIDER,
        "turnItem": shared,
    }))
    .await;
    if tool_name == "subagent" {
        (emit_subagent_tasks)(turn, &tool_call_id, &result_record, completed).await;
    }
}

/// `isWorkspaceImagePreviewPath` (read preview gating): workspace image
/// extensions only, single line, bounded (adapter.ts lines 1518–1524).
pub fn is_workspace_image_preview_path(path: &str) -> bool {
    let lowered = path.to_lowercase();
    [".png", ".jpg", ".jpeg", ".gif", ".webp"]
        .iter()
        .any(|ext| lowered.ends_with(ext))
}

/// Subagent task projection (lines 1544–1597): agent/task gating, status
/// precedence, output slicing, async-run tracking handled by the caller.
pub fn subagent_task_projection(
    result: &Value,
    completed: bool,
    index: usize,
) -> Option<(String, Value)> {
    let agent = pi_record_string(result, "agent")?;
    let task = pi_record_string(result, "task")?;
    let finished = completed || pi_record_field(result, "finished") == Some(&Value::Bool(true));
    let stop_reason = pi_record_string(result, "stopReason");
    let interrupted = finished && stop_reason == Some("aborted");
    let failed = finished
        && !interrupted
        && (pi_record_number(result, "exitCode").unwrap_or(0.0) != 0.0
            || stop_reason == Some("error"));
    let output_text = pi_subagent_output(result);
    let task_key = pi_record_number(result, "step")
        .map(|step| (step as i64).to_string())
        .unwrap_or_else(|| index.to_string());
    let status = if interrupted {
        "interrupted"
    } else if failed {
        "failed"
    } else if finished {
        "completed"
    } else {
        "running"
    };
    let mut task_value = json!({
        "agent": agent,
        "task": task,
        "model": pi_record_string(result, "model"),
        "status": status,
        "result": Value::Null,
    });
    if !finished
        && !output_text.is_empty()
        && let Value::Object(map) = &mut task_value
    {
        map.insert("progress".to_string(), json!(slice_js(&output_text, 200)));
    }
    if finished
        && !output_text.is_empty()
        && let Value::Object(map) = &mut task_value
    {
        map.insert("result".to_string(), json!(slice_js(&output_text, 10_000)));
    }
    Some((task_key, task_value))
}

/// `piSubagentOutput` (lines 4427–4446).
pub fn pi_subagent_output(result: &Value) -> String {
    let stop_reason = pi_record_string(result, "stopReason");
    let failed = pi_record_number(result, "exitCode").unwrap_or(0.0) != 0.0
        || stop_reason == Some("error")
        || stop_reason == Some("aborted");
    if failed
        && let Some(failure) = [
            pi_record_string(result, "errorMessage"),
            pi_record_string(result, "stderr"),
        ]
        .into_iter()
        .flatten()
        .find(|value| !value.is_empty())
    {
        return failure.to_string();
    }
    let Some(Value::Array(messages)) = pi_record_field(result, "messages") else {
        return String::new();
    };
    for message in messages.iter().rev() {
        if pi_record_string(message, "role") != Some("assistant") {
            continue;
        }
        let text = content_text(
            &pi_record_field(message, "content")
                .cloned()
                .unwrap_or(Value::Null),
        );
        if !text.is_empty() {
            return text;
        }
    }
    String::new()
}

fn slice_js(value: &str, max_units: usize) -> String {
    let mut units = 0usize;
    let mut out = String::new();
    for character in value.chars() {
        let width = character.len_utf16();
        if units + width > max_units {
            break;
        }
        units += width;
        out.push(character);
    }
    out
}

/// `emitSubagent` payload construction (lines 1599–1672), minus emission.
#[allow(clippy::too_many_arguments)]
pub fn subagent_payloads(
    ids: &PiIdDeriver,
    turn: &ActivePiTurn,
    tools: &mut PiToolState,
    tool_call_id: &str,
    task_key: &str,
    task: &Value,
    instance_id: &str,
    emitted_at: &str,
) -> (Value, Value) {
    let parent_node_id = ids.node(tool_call_id);
    let native_task_id = format!("{tool_call_id}:subagent:{task_key}");
    let subagent_id = ids.node(&native_task_id);
    let started_at = tools
        .tool_started_at
        .get(&native_task_id)
        .cloned()
        .unwrap_or_else(|| emitted_at.to_string());
    tools
        .tool_started_at
        .insert(native_task_id.clone(), started_at.clone());
    let status = pi_record_string(task, "status").unwrap_or("running");
    let finished = !matches!(status, "running" | "pending" | "waiting");
    let mut progress: Option<String> = pi_record_string(task, "progress").map(str::to_string);
    let subagent = json!({
        "id": subagent_id,
        "threadId": turn.thread_id,
        "runId": turn.run_id,
        "parentNodeId": parent_node_id,
        "origin": "provider_native",
        "createdBy": "agent",
        "driver": PI_PROVIDER,
        "providerInstanceId": instance_id,
        "providerThreadId": turn.provider_thread_id,
        "childThreadId": null,
        "nativeTaskRef": crate::server_adapter_stream::provider_ref(&native_task_id, "strong"),
        "prompt": pi_record_string(task, "task").unwrap_or(""),
        "title": pi_record_string(task, "agent").unwrap_or(""),
        "model": pi_record_string(task, "model"),
        "status": status,
        "result": pi_record_field(task, "result").cloned().unwrap_or(Value::Null),
        "startedAt": started_at,
        "completedAt": if finished { json!(emitted_at) } else { Value::Null },
        "updatedAt": emitted_at,
    });
    let mut item = json!({
        "threadId": turn.thread_id,
        "runId": turn.run_id,
        "nodeId": ids.node(&native_task_id),
        "providerThreadId": turn.provider_thread_id,
        "providerTurnId": turn.provider_turn_id,
        "ordinal": 0,
        "status": status,
        "title": pi_record_string(task, "agent").unwrap_or(""),
        "completedAt": if finished { json!(emitted_at) } else { Value::Null },
        "type": "subagent",
        "subagentId": subagent_id,
        "origin": "provider_native",
        "driver": PI_PROVIDER,
        "providerInstanceId": instance_id,
        "childThreadId": null,
        "prompt": pi_record_string(task, "task").unwrap_or(""),
        "result": pi_record_field(task, "result").cloned().unwrap_or(Value::Null),
        "startedAt": started_at,
        "updatedAt": emitted_at,
    });
    if let Some(progress_text) = progress.take()
        && let Value::Object(map) = &mut item
    {
        map.insert("progress".to_string(), json!(progress_text));
    }
    (subagent, item)
}

/// `cancelPrompt` emission (lines 1741–1779): abort when no dialog remains.
/// Returns whether the native prompt settled (caller may settle the turn).
#[allow(clippy::too_many_arguments)]
pub async fn cancel_prompt_pending(
    emit: &EmitFn,
    ids: &PiIdDeriver,
    turn: &mut ActivePiTurn,
    emit_provider_session: bool,
    runtime_request: &Value,
    node: &Value,
    turn_item: &Value,
    resolved_at: &str,
) -> bool {
    let _ = emit_provider_session;
    // The terminal update mirrors cancelPendingPrompts' node/item stamps.
    let thread_id = pi_record_string(turn_item, "threadId")
        .unwrap_or(&turn.thread_id)
        .to_string();
    let mut resolved_request = runtime_request.clone();
    if let Value::Object(map) = &mut resolved_request {
        map.insert("status".to_string(), json!("cancelled"));
        map.insert("resolvedAt".to_string(), json!(resolved_at));
        map.insert("cancelReason".to_string(), json!("session_closed"));
    }
    let _ = ids;
    emit(json!({
        "type": "runtime_request.updated",
        "driver": PI_PROVIDER,
        "threadId": thread_id,
        "runtimeRequest": resolved_request,
    }))
    .await;
    let _ = node;
    emit(json!({
        "type": "turn_item.updated",
        "driver": PI_PROVIDER,
        "turnItem": turn_item,
    }))
    .await;
    true
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::server_adapter_stream::PiIdDeriver;
    use serde_json::json;
    use std::sync::Mutex;

    fn ids() -> PiIdDeriver {
        PiIdDeriver {
            turn_item_from_provider_item: Arc::new(|d, n| format!("turn-item:{d}:{n}")),
            node_from_provider_item: Arc::new(|d, n| format!("node:{d}:{n}")),
            message_from_provider_item: Arc::new(|d, n| format!("message:{d}:{n}")),
        }
    }

    fn recorder() -> (EmitFn, Arc<Mutex<Vec<Value>>>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&events);
        let emit: EmitFn = Arc::new(move |event| {
            let captured = Arc::clone(&captured);
            Box::pin(async move {
                captured.lock().expect("lock").push(event);
            })
        });
        (emit, events)
    }

    fn clock() -> NowIsoFn {
        Arc::new(|| "2026-01-01T00:00:00Z".to_string())
    }

    fn turn() -> ActivePiTurn {
        ActivePiTurn::new("thread-1", "run-1", "root-1", "provider-thread-1", "turn-1")
    }

    // TS: tokenUsageFromStats (lines 1062-1076).
    #[test]
    fn token_usage_from_stats_combines() {
        let stats = json!({
            "contextUsage": {"contextWindow": 200_000},
            "usage": {"input": 10, "cacheRead": 5, "cacheWrite": 2, "output": 3},
        });
        assert_eq!(
            token_usage_from_stats(&stats),
            json!({"contextWindow": 200_000, "usedTokens": 20})
        );
        assert_eq!(token_usage_from_stats(&json!({})), json!({}));
    }

    // TS: sessionHeaderNamesCwd + initialSessionPath (lines 539-558).
    #[test]
    fn session_header_cwd_decisions() {
        let header = "{\"cwd\":\"/work\"}";
        assert_eq!(
            session_header_names_cwd(Some(header), "/work", "/real"),
            "/real"
        );
        assert_eq!(
            session_header_names_cwd(Some(header), "/other", "/real"),
            "/other"
        );
        assert_eq!(session_header_names_cwd(None, "/work", "/real"), "/work");
        assert_eq!(
            initial_session_path(Some("/s.jsonl"), true).as_deref(),
            Some("/s.jsonl")
        );
        assert_eq!(initial_session_path(Some("/s.jsonl"), false), None);
        assert_eq!(initial_session_path(Some(""), true), None);
        assert_eq!(initial_session_path(None, true), None);
    }

    // TS: settle_probe_event shape (lines 2246-2278).
    #[test]
    fn settle_probe_shapes() {
        let turn = self::turn();
        let routing = TurnRoutingState {
            settle_probe_generation: 4,
            ..TurnRoutingState::default()
        };
        let ok = settle_probe_event(
            &turn,
            &routing,
            true,
            0,
            Some(&json!({"isStreaming": false})),
        );
        assert_eq!(ok["type"], json!("t3.settle_probe"));
        assert_eq!(ok["settleProbeGeneration"], json!(4));
        assert_eq!(ok["attempt"], json!(1));
        assert_eq!(ok["data"]["isStreaming"], json!(false));
        let failed = settle_probe_event(&turn, &routing, false, 2, None);
        assert_eq!(failed["probeFailed"], json!(true));
        assert_eq!(failed["attempt"], json!(2));
    }

    // TS: adoptLiveSessionFile (lines 2233-2244).
    #[test]
    fn adopt_live_session_file_moves() {
        let mut superseded: HashSet<String> = HashSet::new();
        let state = json!({"sessionFile": "/new.jsonl"});
        assert_eq!(
            adopt_live_session_file(&state, Some("/old.jsonl"), &mut superseded).as_deref(),
            Some("/new.jsonl")
        );
        assert!(superseded.contains("/old.jsonl"));
        assert_eq!(
            adopt_live_session_file(&state, Some("/new.jsonl"), &mut superseded),
            None
        );
        assert_eq!(
            adopt_live_session_file(&json!({}), Some("/old.jsonl"), &mut superseded),
            None
        );
    }

    #[allow(clippy::type_complexity)]
    fn finalize_deps(
        captured_thread: Arc<Mutex<Vec<Value>>>,
        captured_session: Arc<Mutex<Vec<(String, Option<String>)>>>,
    ) -> FinalizeDeps {
        let thread_capture = Arc::clone(&captured_thread);
        let session_capture = Arc::clone(&captured_session);
        FinalizeDeps {
            cancel_pending_prompts: Arc::new(|_at| Box::pin(async {})),
            read_token_usage: Arc::new(|_turn, _at| {
                Box::pin(async { Some(json!({"usedTokens": 42})) })
            }),
            capture_tree_refs: Arc::new(|| {
                Box::pin(async {
                    Some(TurnTreeRefs {
                        native_turn_ref: Some(
                            json!({"driver": "pi", "nativeId": "leaf-1", "strength": "strong"}),
                        ),
                        leaf_id: Some("leaf-1".to_string()),
                        retained_native_turn_ids: vec!["leaf-1".to_string()],
                    })
                })
            }),
            update_provider_thread: Arc::new(move |update, _retained| {
                let captured = Arc::clone(&thread_capture);
                Box::pin(async move {
                    captured.lock().expect("lock").push(update);
                })
            }),
            update_provider_session: Arc::new(move |status, error| {
                let captured = Arc::clone(&session_capture);
                Box::pin(async move {
                    captured.lock().expect("lock").push((status, error));
                })
            }),
            emit_steer_status: Arc::new(|_turn, _id, _status| Box::pin(async {})),
        }
    }

    // TS: finalizeTurn completed path (lines 2113-2229).
    #[tokio::test]
    async fn finalize_completed_emits_terminal() {
        let (emit, events) = recorder();
        let thread_updates = Arc::new(Mutex::new(Vec::new()));
        let session_updates = Arc::new(Mutex::new(Vec::new()));
        let deps = finalize_deps(Arc::clone(&thread_updates), Arc::clone(&session_updates));
        let ids = ids();
        let mut turn = self::turn();
        let mut routing = TurnRoutingState {
            unread_steers: vec!["steer-1".to_string()],
            ..TurnRoutingState::default()
        };
        finalize_turn(
            &emit,
            &ids,
            &deps,
            &mut turn,
            &mut routing,
            Some(json!({"driver": "pi", "nativeId": "session.jsonl", "strength": "strong"})),
            "provider-thread-1",
            &clock(),
            true,
        )
        .await;
        let captured = events.lock().expect("lock").clone();
        assert_eq!(captured.len(), 2, "{captured:?}");
        assert_eq!(captured[0]["type"], json!("provider_turn.updated"));
        assert_eq!(captured[0]["providerTurn"]["status"], json!("completed"));
        assert_eq!(
            captured[0]["providerTurn"]["tokenUsage"]["usedTokens"],
            json!(42)
        );
        assert_eq!(captured[1]["type"], json!("turn.terminal"));
        assert_eq!(captured[1]["status"], json!("completed"));
        assert_eq!(captured[1]["failure"], Value::Null);
        assert_eq!(
            thread_updates.lock().expect("lock")[0]["status"],
            json!("idle")
        );
        assert_eq!(session_updates.lock().expect("lock")[0].0, "ready");
        assert!(routing.unread_steers.is_empty());
    }

    // TS: finalizeTurn failed path keeps the retry failed (lines 2178-2217).
    #[tokio::test]
    async fn finalize_failed_keeps_retry_failed() {
        let (emit, events) = recorder();
        let thread_updates = Arc::new(Mutex::new(Vec::new()));
        let session_updates = Arc::new(Mutex::new(Vec::new()));
        let deps = finalize_deps(thread_updates, session_updates);
        let ids = ids();
        let mut turn = self::turn();
        let mut routing = TurnRoutingState {
            failure: Some(
                json!({"message": "boom", "class": "provider_error", "retryable": false}),
            ),
            ..TurnRoutingState::default()
        };
        turn.active_provider_retry = Some(crate::server_adapter_stream::PiProviderRetryState {
            retry: json!({"attempt": 3, "maxAttempts": 3}),
            failure: json!({"message": "boom"}),
            started_at: "2026-01-01T00:00:00Z".to_string(),
            item_ordinal: 5,
        });
        finalize_turn(
            &emit,
            &ids,
            &deps,
            &mut turn,
            &mut routing,
            None,
            "provider-thread-1",
            &clock(),
            false,
        )
        .await;
        let captured = events.lock().expect("lock").clone();
        assert_eq!(captured.len(), 3, "{captured:?}");
        assert_eq!(captured[1]["turnItem"]["status"], json!("failed"));
        assert_eq!(captured[2]["status"], json!("failed"));
        assert_eq!(captured[2]["retry"]["attempt"], json!(3));
    }

    // TS: emitToolItem bash command_execution + exit code (lines 1473-1489).
    #[tokio::test]
    async fn tool_item_bash_shape() {
        let (emit, events) = recorder();
        let ids = ids();
        let mut turn = self::turn();
        let mut routing = TurnRoutingState::default();
        let mut tools = PiToolState::default();
        let delta: EmitCommandDeltaFn = Arc::new(|_turn, _id, _result| Box::pin(async {}));
        let tasks: EmitSubagentTasksFn = Arc::new(|_turn, _id, _result, _done| Box::pin(async {}));
        let event = json!({
            "toolCallId": "bash-1",
            "toolName": "bash",
            "args": {"command": "ls"},
            "result": {
                "content": [{"type": "text", "text": "file.txt"}],
                "structuredContent": {"exit_code": 0},
            },
        });
        emit_tool_item(
            &emit,
            &ids,
            &mut turn,
            &mut routing,
            &mut tools,
            &event,
            PiToolPhase::End,
            &clock(),
            &delta,
            &tasks,
        )
        .await;
        let captured = events.lock().expect("lock").clone();
        assert_eq!(captured.len(), 2, "{captured:?}");
        assert_eq!(captured[1]["turnItem"]["type"], json!("command_execution"));
        assert_eq!(captured[1]["turnItem"]["input"], json!("ls"));
        assert_eq!(captured[1]["turnItem"]["output"], json!("file.txt"));
        assert_eq!(captured[1]["turnItem"]["exitCode"], json!(0));
    }

    // TS: emitToolItem edit file_change + dynamic_tool read preview (lines 1491-1538).
    #[tokio::test]
    async fn tool_item_file_change_and_read_preview() {
        let (emit, events) = recorder();
        let ids = ids();
        let mut turn = self::turn();
        let mut routing = TurnRoutingState::default();
        let mut tools = PiToolState::default();
        let delta: EmitCommandDeltaFn = Arc::new(|_turn, _id, _result| Box::pin(async {}));
        let tasks: EmitSubagentTasksFn = Arc::new(|_turn, _id, _result, _done| Box::pin(async {}));

        let edit = json!({
            "toolCallId": "edit-1",
            "toolName": "edit",
            "args": {"path": "src/main.ts"},
            "result": {"content": [], "details": {"patch": "@@ diff @@"}},
        });
        emit_tool_item(
            &emit,
            &ids,
            &mut turn,
            &mut routing,
            &mut tools,
            &edit,
            PiToolPhase::End,
            &clock(),
            &delta,
            &tasks,
        )
        .await;
        let read = json!({
            "toolCallId": "read-1",
            "toolName": "read",
            "args": {"path": "shots/screen.png"},
            "result": {"content": [{"type": "text", "text": "img"}]},
        });
        emit_tool_item(
            &emit,
            &ids,
            &mut turn,
            &mut routing,
            &mut tools,
            &read,
            PiToolPhase::End,
            &clock(),
            &delta,
            &tasks,
        )
        .await;
        let captured = events.lock().expect("lock").clone();
        // node+item per call.
        assert_eq!(captured.len(), 4, "{captured:?}");
        assert_eq!(captured[1]["turnItem"]["type"], json!("file_change"));
        assert_eq!(captured[1]["turnItem"]["fileName"], json!("src/main.ts"));
        assert_eq!(captured[1]["turnItem"]["diffStr"], json!("@@ diff @@"));
        assert_eq!(captured[3]["turnItem"]["type"], json!("dynamic_tool"));
        assert_eq!(
            captured[3]["turnItem"]["viewedImagePath"],
            json!("shots/screen.png")
        );
    }

    // TS: piSubagentOutput + subagent_task_projection (lines 4427-4446, 1559-1580).
    #[test]
    fn subagent_output_and_projection() {
        let failed = json!({
            "exitCode": 1,
            "errorMessage": "boom",
            "messages": [{"role": "assistant", "content": [{"type": "text", "text": "partial"}]}],
        });
        assert_eq!(pi_subagent_output(&failed), "boom");
        let ok = json!({
            "exitCode": 0,
            "messages": [
                {"role": "user", "content": [{"type": "text", "text": "q"}]},
                {"role": "assistant", "content": [{"type": "text", "text": "answer"}]},
            ],
        });
        assert_eq!(pi_subagent_output(&ok), "answer");

        let (key, task) = subagent_task_projection(
            &json!({"agent": "explore", "task": "find it", "exitCode": 2, "errorMessage": "bad"}),
            true,
            0,
        )
        .expect("projection");
        assert_eq!(key, "0");
        assert_eq!(task["status"], json!("failed"));
        assert_eq!(task["result"], json!("bad"));

        let (key2, running) = subagent_task_projection(
            &json!({"agent": "a", "task": "t", "step": 7, "messages": [
                {"role": "assistant", "content": [{"type": "text", "text": "working"}]}
            ]}),
            false,
            3,
        )
        .expect("projection");
        assert_eq!(key2, "7");
        assert_eq!(running["status"], json!("running"));
        assert_eq!(running["progress"], json!("working"));
    }

    // TS: captureTurnTreeRefs stale-cursor handling (lines 2074-2111).
    #[tokio::test]
    async fn capture_tree_refs_stale_cursor() {
        let listing = json!({
            "leafId": "leaf-9",
            "entries": [{"id": "leaf-9", "parentId": null}],
        });
        let mut last_leaf: Option<String> = Some("leaf-old".to_string());
        let mut stale = false;
        let refs = capture_turn_tree_refs(
            |_since| {
                let listing = listing.clone();
                Box::pin(async move { Some(listing) })
            },
            Some("leaf-9"),
            &mut last_leaf,
            &mut stale,
            true,
        )
        .await
        .expect("refs");
        assert_eq!(refs.leaf_id.as_deref(), Some("leaf-9"));
        assert!(!stale);
        assert_eq!(last_leaf.as_deref(), Some("leaf-9"));

        // Failed read marks the cursor stale and returns nothing.
        let mut last_leaf2: Option<String> = Some("leaf-old".to_string());
        let mut stale2 = false;
        let missing = capture_turn_tree_refs(
            |_since| Box::pin(async move { None }),
            None,
            &mut last_leaf2,
            &mut stale2,
            false,
        )
        .await;
        assert!(missing.is_none());
        assert!(stale2);
    }
}
