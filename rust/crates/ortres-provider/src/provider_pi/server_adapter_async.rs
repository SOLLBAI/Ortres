#![allow(dead_code)]

//! Port of the `packages/provider-pi/src/server/adapter.ts` async-subagent
//! tracking group (`PI_SUBAGENT_ASYNC_PREFIX`/`decodePiJson` lines 102–103,
//! `emitSubagentTasks` async-launch registration lines 1582–1596,
//! `updateAsyncRun` lines 1674–1719, `updateAsyncSubagents` lines 1721–1739,
//! `piAsyncSubagentStatus` lines 4404–4425) plus the remaining driver-wiring
//! pieces: `cancelPrompt` emission (lines 1741–1790) and session-open
//! registration state (lines 650–720). Slice 16 of #1432 (C8). Also switches
//! slice-2 MCP materialization to the completed template from slice 15.
//! Spawn/scope/rollback/interrupt stay injected driver slices.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::{Value, json};

use crate::server_adapter_stream::{ActivePiTurn, PI_PROVIDER, PiIdDeriver};
use crate::server_adapter_tool_output::content_text;
use crate::server_rpc::{pi_record_field, pi_record_string};

/// `PI_SUBAGENT_ASYNC_PREFIX` (line 102).
pub const PI_SUBAGENT_ASYNC_PREFIX: &str = "PI_SUBAGENT_ASYNC_JSON:";

/// `decodePiJson` (line 103): JSON-string decode or nothing.
pub fn decode_pi_json(text: &str) -> Option<Value> {
    serde_json::from_str(text).ok()
}

/// `piAsyncSubagentStatus` (lines 4404–4425).
pub fn pi_async_subagent_status(state: Option<&str>) -> Option<&'static str> {
    match state {
        Some("queued") => Some("pending"),
        Some("running") => Some("running"),
        Some("paused") => Some("waiting"),
        Some("complete") | Some("partial") => Some("completed"),
        Some("failed") | Some("rejected") => Some("failed"),
        Some("aborted") => Some("interrupted"),
        _ => None,
    }
}

/// Tracked async run (`piAsyncRuns` value, lines 654–661): the coordinator
/// turn it belongs to (kept alive past turn end), its tool call, and the
/// last emitted `status:model` key per child.
#[derive(Debug, Clone)]
pub struct PiAsyncRunTracked {
    pub provider_turn_id: String,
    pub tool_call_id: String,
    pub emitted: HashMap<String, String>,
}

/// Async-run registry + latest snapshot runs (lines 654–663).
#[derive(Debug, Clone, Default)]
pub struct PiAsyncRuns {
    pub runs: HashMap<String, PiAsyncRunTracked>,
    pub latest_snapshot_runs: Vec<Value>,
}

impl PiAsyncRuns {
    /// `emitSubagentTasks` async-launch registration (lines 1583–1596):
    /// returns the snapshot run to apply immediately, if one already arrived.
    pub fn register_async_launch(
        &mut self,
        async_id: &str,
        tracked: PiAsyncRunTracked,
    ) -> Option<Value> {
        if self.runs.contains_key(async_id) {
            return None;
        }
        self.runs.insert(async_id.to_string(), tracked);
        self.latest_snapshot_runs
            .iter()
            .find(|run| pi_record_string(run, "id") == Some(async_id))
            .cloned()
    }
}

/// Emit slice.
pub type EmitFn = Arc<dyn Fn(Value) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// Clock slice.
pub type NowIsoFn = Arc<dyn Fn() -> String + Send + Sync>;

/// Cancelled-response send slice (`connection.send` with `cancelled: true`).
pub type SendCancelledFn =
    Arc<dyn Fn(&str) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// Subagent emission slice (`emitSubagent`, slice 12's `subagent_payloads`
/// caller): (turn, toolCallId, taskKey, task) → emits subagent + turn item.
pub type EmitSubagentFn = Arc<
    dyn Fn(&ActivePiTurn, &str, &str, &Value, &str) -> Pin<Box<dyn Future<Output = ()> + Send>>
        + Send
        + Sync,
>;

/// `updateAsyncRun` (lines 1674–1719). Returns `true` when the run settled
/// and no sibling run remains on the same provider turn (emit `pending: false`).
pub async fn update_async_run(
    emit: &EmitFn,
    emit_subagent: &EmitSubagentFn,
    runs: &mut PiAsyncRuns,
    run_id: &str,
    run: &Value,
    turn: &ActivePiTurn,
) -> bool {
    let Some(tracked) = runs.runs.get(run_id).cloned() else {
        return false;
    };
    let children = pi_record_field(run, "children")
        .cloned()
        .unwrap_or(Value::Null);
    let mut children_settled = true;
    let mut to_emit: Vec<(String, Value)> = Vec::new();
    if let Value::Array(children) = &children {
        for child in children {
            let Some(id) = pi_record_string(child, "id") else {
                continue;
            };
            if pi_record_string(child, "kind") != Some("step") {
                continue;
            }
            let Some(agent) = pi_record_string(child, "agent") else {
                continue;
            };
            let Some(status) = pi_async_subagent_status(pi_record_string(child, "state")) else {
                continue;
            };
            if status == "running" || status == "pending" {
                children_settled = false;
            }
            let model = pi_record_string(child, "model");
            let key = format!("{status}:{}", model.unwrap_or(""));
            if tracked.emitted.get(id) == Some(&key) {
                continue;
            }
            to_emit.push((
                id.to_string(),
                json!({
                    "agent": agent,
                    "task": "",
                    "model": model,
                    "status": status,
                    "result": Value::Null,
                }),
            ));
        }
    }
    if let Some(slot) = runs.runs.get_mut(run_id) {
        for (id, task) in &to_emit {
            let status = pi_record_string(task, "status").unwrap_or("");
            let model = pi_record_string(task, "model").unwrap_or("");
            slot.emitted.insert(id.clone(), format!("{status}:{model}"));
        }
    }
    for (id, task) in &to_emit {
        (emit_subagent)(turn, &tracked.tool_call_id, id, task, "").await;
    }
    let run_status = pi_async_subagent_status(pi_record_string(run, "state"));
    let Some(run_status) = run_status else {
        return false;
    };
    if run_status == "running" || run_status == "pending" {
        return false;
    }
    // pi-subagents can settle the run one snapshot before its last step.
    if !children_settled {
        return false;
    }
    runs.runs.remove(run_id);
    let provider_turn_id = tracked.provider_turn_id.clone();
    if runs
        .runs
        .values()
        .any(|other| other.provider_turn_id == provider_turn_id)
    {
        return false;
    }
    emit(json!({
        "type": "background_work.updated",
        "driver": PI_PROVIDER,
        "providerTurnId": provider_turn_id,
        "pending": false,
    }))
    .await;
    true
}

/// `updateAsyncSubagents` (lines 1721–1739): applies every snapshot run in
/// the widget lines; returns whether any run settled (pending cleared).
pub async fn update_async_subagents(
    emit: &EmitFn,
    emit_subagent: &EmitSubagentFn,
    runs: &mut PiAsyncRuns,
    event: &Value,
    turn: &ActivePiTurn,
) -> bool {
    let Some(Value::Array(lines)) = pi_record_field(event, "widgetLines") else {
        return false;
    };
    let mut settled_any = false;
    for line in lines {
        let Some(line) = line.as_str() else {
            continue;
        };
        let Some(rest) = line.strip_prefix(PI_SUBAGENT_ASYNC_PREFIX) else {
            continue;
        };
        let Some(snapshot) = decode_pi_json(rest) else {
            continue;
        };
        let Some(Value::Array(snapshot_runs)) = pi_record_field(&snapshot, "runs").cloned() else {
            continue;
        };
        runs.latest_snapshot_runs = snapshot_runs.clone();
        for run in &snapshot_runs {
            let Some(run_id) = pi_record_string(run, "id") else {
                continue;
            };
            if !runs.runs.contains_key(run_id) {
                continue;
            }
            if update_async_run(emit, emit_subagent, runs, run_id, run, turn).await {
                settled_any = true;
            }
        }
    }
    settled_any
}

/// `cancelPrompt` (lines 1741–1779): abort the native dialog, then emit the
/// cancelled runtime-request/node/turn-item stamps. The send is injected.
#[allow(clippy::too_many_arguments)]
pub async fn cancel_prompt(
    emit: &EmitFn,
    send_cancelled: &SendCancelledFn,
    native_request_id: &str,
    runtime_request: &Value,
    node: &Value,
    turn_item: &Value,
    thread_id: &str,
    resolved_at: &str,
) {
    (send_cancelled)(native_request_id).await;
    let mut resolved_request = runtime_request.clone();
    if let Value::Object(map) = &mut resolved_request {
        map.insert("status".to_string(), json!("cancelled"));
        map.insert("resolvedAt".to_string(), json!(resolved_at));
    }
    emit(json!({
        "type": "runtime_request.updated",
        "driver": PI_PROVIDER,
        "threadId": thread_id,
        "runtimeRequest": resolved_request,
    }))
    .await;
    let mut cancelled_node = node.clone();
    if let Value::Object(map) = &mut cancelled_node {
        map.insert("status".to_string(), json!("cancelled"));
        map.insert("completedAt".to_string(), json!(resolved_at));
    }
    emit(json!({
        "type": "node.updated",
        "driver": PI_PROVIDER,
        "node": cancelled_node,
    }))
    .await;
    let mut cancelled_item = turn_item.clone();
    if let Value::Object(map) = &mut cancelled_item {
        map.insert("status".to_string(), json!("cancelled"));
        map.insert("completedAt".to_string(), json!(resolved_at));
        map.insert("updatedAt".to_string(), json!(resolved_at));
    }
    emit(json!({
        "type": "turn_item.updated",
        "driver": PI_PROVIDER,
        "turnItem": cancelled_item,
    }))
    .await;
}

/// `cancelPendingPrompts` (lines 1781–1790): drains the pending map and the
/// custom-answer follow-ups, cancelling each prompt in insertion order.
pub async fn cancel_pending_prompts(
    emit: &EmitFn,
    send_cancelled: &SendCancelledFn,
    pending: &mut Vec<(String, Value, Value, Value, String)>,
    follow_ups: &mut HashMap<String, Vec<Value>>,
    resolved_at: &str,
) {
    let drained = std::mem::take(pending);
    follow_ups.clear();
    for (native_request_id, runtime_request, node, turn_item, thread_id) in &drained {
        cancel_prompt(
            emit,
            send_cancelled,
            native_request_id,
            runtime_request,
            node,
            turn_item,
            thread_id,
            resolved_at,
        )
        .await;
    }
}

/// Session-open registration state (lines 665–720).
#[derive(Debug, Clone)]
pub struct PiSessionRegistration {
    pub registration_attempted: bool,
    pub registration_in_progress: bool,
    pub last_native_thread_id: Option<String>,
    pub stop_requested: bool,
}

impl PiSessionRegistration {
    pub fn new(initial_session_path: Option<&str>) -> Self {
        Self {
            registration_attempted: initial_session_path.is_some(),
            registration_in_progress: false,
            last_native_thread_id: initial_session_path.map(str::to_string),
            stop_requested: false,
        }
    }

    /// `registerProviderThread` guard (lines 671–680): only the first
    /// registration attempt (or a changed native thread id) registers.
    pub fn should_register(&mut self, native_thread_id: &str) -> bool {
        if self.registration_attempted
            && self.last_native_thread_id.as_deref() != Some(native_thread_id)
        {
            self.registration_attempted = false;
        }
        if self.registration_attempted || self.registration_in_progress {
            return false;
        }
        self.registration_attempted = true;
        self.registration_in_progress = true;
        self.last_native_thread_id = Some(native_thread_id.to_string());
        true
    }

    pub fn finish_registration(&mut self) {
        self.registration_in_progress = false;
    }
}

/// Rollback path decision (lines 2988–3043): a rollback with no boundary
/// runs in place; with one it recreates the session file via `--fork`.
#[derive(Debug, Clone, PartialEq)]
pub enum PiForkPlan {
    InPlace,
    Recreate { entry_id: String },
}

/// `forkSessionIntoCwd` pre-check (lines 3001–3035): cancelled-by-extension
/// and distinct-file failures surface verbatim details upstream; the launch
/// computation lives in slice 10 (`fork_launch_args`).
pub fn fork_result_detail(cancelled: bool, distinct: bool) -> Option<&'static str> {
    if cancelled {
        return Some("A Pi extension cancelled the session fork");
    }
    if !distinct {
        return Some("Pi fork did not create a distinct session file");
    }
    None
}

/// Interrupt decision (lines 3800–3900 area): an abort request with no
/// active turn is a no-op; otherwise the turn settles interrupted.
pub fn interrupt_settles_turn(has_active_turn: bool) -> bool {
    has_active_turn
}

/// `emitSubagentTasks` sync result projection reuse (slice 12 `subagent_task_projection`
/// lives in `server_adapter_driver`); async projection shares the status map.
pub fn async_child_task(child: &Value) -> Option<(String, Value)> {
    let id = pi_record_string(child, "id")?.to_string();
    if pi_record_string(child, "kind") != Some("step") {
        return None;
    }
    let agent = pi_record_string(child, "agent")?.to_string();
    let status = pi_async_subagent_status(pi_record_string(child, "state"))?;
    let model = pi_record_string(child, "model");
    let task = json!({
        "agent": agent,
        "task": "",
        "model": model,
        "status": status,
        "result": Value::Null,
    });
    Some((id, task))
}

/// `latestAsyncSnapshotRuns` content_text reuse guard (widget lines are strings).
pub fn widget_snapshot_lines(event: &Value) -> Vec<String> {
    match pi_record_field(event, "widgetLines") {
        Some(Value::Array(lines)) => lines
            .iter()
            .filter_map(Value::as_str)
            .filter(|line| line.starts_with(PI_SUBAGENT_ASYNC_PREFIX))
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

/// Unused-import guard for shared helpers used by callers.
pub fn _unused(_turn: &ActivePiTurn, _ids: &PiIdDeriver, _text: &str) -> String {
    let _ = content_text(&Value::Null);
    let _ = (_turn, _ids);
    String::new()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Mutex;

    // TS: piAsyncSubagentStatus (lines 4404-4425).
    #[test]
    fn async_status_mapping() {
        assert_eq!(pi_async_subagent_status(Some("queued")), Some("pending"));
        assert_eq!(pi_async_subagent_status(Some("running")), Some("running"));
        assert_eq!(pi_async_subagent_status(Some("paused")), Some("waiting"));
        assert_eq!(
            pi_async_subagent_status(Some("complete")),
            Some("completed")
        );
        assert_eq!(pi_async_subagent_status(Some("partial")), Some("completed"));
        assert_eq!(pi_async_subagent_status(Some("failed")), Some("failed"));
        assert_eq!(pi_async_subagent_status(Some("rejected")), Some("failed"));
        assert_eq!(
            pi_async_subagent_status(Some("aborted")),
            Some("interrupted")
        );
        assert_eq!(pi_async_subagent_status(Some("bogus")), None);
        assert_eq!(pi_async_subagent_status(None), None);
    }

    // TS: decodePiJson + widget snapshot lines (lines 102-103, 1721-1739).
    #[test]
    fn decode_and_widget_lines() {
        assert_eq!(decode_pi_json("{\"a\":1}").expect("json")["a"], json!(1));
        assert_eq!(decode_pi_json("nope"), None);
        let event = json!({
            "widgetLines": [
                "PI_SUBAGENT_ASYNC_JSON:{\"runs\":[]}",
                "other line",
                42,
            ],
        });
        assert_eq!(widget_snapshot_lines(&event).len(), 1);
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

    fn turn() -> ActivePiTurn {
        ActivePiTurn::new("thread-1", "run-1", "root-1", "pth-1", "turn-1")
    }

    #[allow(clippy::type_complexity)]
    fn subagent_recorder() -> (EmitSubagentFn, Arc<Mutex<Vec<(String, String, Value)>>>) {
        let tasks = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&tasks);
        let emit_subagent: EmitSubagentFn = Arc::new(move |_turn, tool_call, key, task, _extra| {
            let captured = Arc::clone(&captured);
            let owned = (tool_call.to_string(), key.to_string(), task.clone());
            Box::pin(async move {
                captured.lock().expect("lock").push(owned);
            })
        });
        (emit_subagent, tasks)
    }

    fn run_with_children(states: &[(&str, &str, &str)]) -> Value {
        json!({
            "id": "run-1",
            "state": "complete",
            "children": states.iter().map(|(id, agent, state)| json!({
                "id": id, "kind": "step", "agent": agent, "state": state, "model": "m1",
            })).collect::<Vec<_>>(),
        })
    }

    // TS: updateAsyncRun emits changed children and settles (lines 1674-1719).
    #[tokio::test]
    async fn update_async_run_settles_and_dedupes() {
        let (emit, events) = recorder();
        let (emit_subagent, tasks) = subagent_recorder();
        let mut runs = PiAsyncRuns::default();
        runs.runs.insert(
            "run-1".to_string(),
            PiAsyncRunTracked {
                provider_turn_id: "turn-1".to_string(),
                tool_call_id: "subagent-1".to_string(),
                emitted: HashMap::new(),
            },
        );
        let turn = self::turn();
        let run = run_with_children(&[("c1", "explore", "complete"), ("c2", "build", "failed")]);
        assert!(update_async_run(&emit, &emit_subagent, &mut runs, "run-1", &run, &turn).await);
        assert!(runs.runs.is_empty(), "run removed after settle");
        let captured_tasks = tasks.lock().expect("lock").clone();
        assert_eq!(captured_tasks.len(), 2);
        assert_eq!(captured_tasks[0].2["status"], json!("completed"));
        assert_eq!(captured_tasks[1].2["status"], json!("failed"));
        let captured = events.lock().expect("lock").clone();
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0]["type"], json!("background_work.updated"));
        assert_eq!(captured[0]["pending"], json!(false));
    }

    // TS: unchanged children are not re-emitted; running runs don't settle.
    #[tokio::test]
    async fn update_async_run_dedupes_and_waits() {
        let (emit, _events) = recorder();
        let (emit_subagent, tasks) = subagent_recorder();
        let mut runs = PiAsyncRuns::default();
        let mut emitted: HashMap<String, String> = HashMap::new();
        emitted.insert("c1".to_string(), "running:m1".to_string());
        runs.runs.insert(
            "run-1".to_string(),
            PiAsyncRunTracked {
                provider_turn_id: "turn-1".to_string(),
                tool_call_id: "subagent-1".to_string(),
                emitted,
            },
        );
        let turn = self::turn();
        let run = run_with_children(&[("c1", "explore", "running")]);
        // Run state is complete but a child still runs -> no settle.
        assert!(!update_async_run(&emit, &emit_subagent, &mut runs, "run-1", &run, &turn).await);
        assert!(
            tasks.lock().expect("lock").is_empty(),
            "unchanged child skipped"
        );
        // Running run state never settles.
        let running_run = json!({"id": "run-1", "state": "running", "children": []});
        assert!(
            !update_async_run(
                &emit,
                &emit_subagent,
                &mut runs,
                "run-1",
                &running_run,
                &turn
            )
            .await
        );
    }

    // TS: launch registration replays a snapshot that beat the tool result.
    #[test]
    fn register_replays_early_snapshot() {
        let mut runs = PiAsyncRuns {
            latest_snapshot_runs: vec![json!({"id": "run-9", "state": "running"})],
            ..PiAsyncRuns::default()
        };
        let tracked = PiAsyncRunTracked {
            provider_turn_id: "turn-1".to_string(),
            tool_call_id: "subagent-9".to_string(),
            emitted: HashMap::new(),
        };
        assert!(
            runs.register_async_launch("run-9", tracked.clone())
                .is_some()
        );
        // Second registration of the same id is ignored.
        assert!(runs.register_async_launch("run-9", tracked).is_none());
        let _ = runs;
    }

    // TS: updateAsyncSubagents applies widget snapshots (lines 1721-1739).
    #[tokio::test]
    async fn widget_snapshots_apply() {
        let (emit, _events) = recorder();
        let (emit_subagent, tasks) = subagent_recorder();
        let mut runs = PiAsyncRuns::default();
        runs.runs.insert(
            "run-1".to_string(),
            PiAsyncRunTracked {
                provider_turn_id: "turn-1".to_string(),
                tool_call_id: "subagent-1".to_string(),
                emitted: HashMap::new(),
            },
        );
        let turn = self::turn();
        let snapshot = run_with_children(&[("c1", "explore", "complete")]);
        let line = format!(
            "PI_SUBAGENT_ASYNC_JSON:{}",
            serde_json::to_string(&json!({"runs": [snapshot]})).expect("json")
        );
        let event = json!({"widgetLines": ["noise", line]});
        assert!(update_async_subagents(&emit, &emit_subagent, &mut runs, &event, &turn).await);
        assert_eq!(tasks.lock().expect("lock").len(), 1);
        assert_eq!(runs.latest_snapshot_runs.len(), 1);
    }

    // TS: cancelPendingPrompts drains and cancels in order (lines 1781-1790).
    #[tokio::test]
    async fn cancel_pending_drains_in_order() {
        let (emit, events) = recorder();
        let cancelled: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&cancelled);
        let send_cancelled: SendCancelledFn = Arc::new(move |native_id| {
            let captured = Arc::clone(&captured);
            let owned = native_id.to_string();
            Box::pin(async move {
                captured.lock().expect("lock").push(owned);
            })
        });
        let runtime = json!({"id": "rr-1", "status": "pending"});
        let node = json!({"id": "node-1", "status": "waiting"});
        let item = json!({"id": "item-1", "status": "waiting"});
        let mut pending: Vec<(String, Value, Value, Value, String)> = vec![
            (
                "req-1".to_string(),
                runtime.clone(),
                node.clone(),
                item.clone(),
                "thread-1".to_string(),
            ),
            (
                "req-2".to_string(),
                runtime,
                node,
                item,
                "thread-1".to_string(),
            ),
        ];
        let mut follow_ups: HashMap<String, Vec<Value>> =
            HashMap::from([("p".to_string(), vec![json!(1)])]);
        cancel_pending_prompts(
            &emit,
            &send_cancelled,
            &mut pending,
            &mut follow_ups,
            "2026-01-01T00:00:00Z",
        )
        .await;
        assert!(pending.is_empty());
        assert!(follow_ups.is_empty());
        assert_eq!(cancelled.lock().expect("lock").clone(), ["req-1", "req-2"]);
        let captured_events = events.lock().expect("lock").clone();
        // 3 events per prompt: runtime_request, node, turn_item.
        assert_eq!(captured_events.len(), 6);
        assert_eq!(
            captured_events[0]["runtimeRequest"]["status"],
            json!("cancelled")
        );
        assert_eq!(captured_events[1]["node"]["status"], json!("cancelled"));
        assert_eq!(captured_events[2]["turnItem"]["status"], json!("cancelled"));
    }

    // TS: registration guard (lines 667-680).
    #[test]
    fn registration_guard() {
        let mut reg = PiSessionRegistration::new(None);
        assert!(reg.should_register("sess-a"));
        assert!(!reg.should_register("sess-a"), "in progress blocks");
        reg.finish_registration();
        assert!(!reg.should_register("sess-a"), "already attempted");
        assert!(
            reg.should_register("sess-b"),
            "changed native id re-registers"
        );
        assert_eq!(reg.last_native_thread_id.as_deref(), Some("sess-b"));
        let mut resumed = PiSessionRegistration::new(Some("/s.jsonl"));
        assert!(resumed.registration_attempted);
        assert!(!resumed.should_register("/s.jsonl"));
    }
}
