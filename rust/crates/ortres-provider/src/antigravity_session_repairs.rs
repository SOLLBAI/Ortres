//! Antigravity (`agy`) session-update repairs: port of the update normalization, update_steps
//! plans, client read repair, tool summary stripping and "outlives the prompt" checks in
//! `apps/server/src/provider/acp/AntigravityProtocol.ts`.

use std::collections::HashSet;

use serde_json::{Map, Value};

use crate::acp_decode::decode_tool_call_content_v1;
use crate::acp_mcp_identity::extract_mcp_tool_call_identity;
use crate::acp_tool_call::AcpToolCallState;
use crate::antigravity_tool_text::{
    TOOL_TEXT_LIMIT, ToolPayloadBudget, bound_antigravity_tool_text,
    sanitize_antigravity_tool_payload, sanitize_tool_value,
};
use crate::t3_mcp_tools::resolve_t3_mcp_tool_id;

/// agy keeps its own `schedule` call in progress until the wake fires, then replies by itself.
const ANTIGRAVITY_SCHEDULE_TITLES: [&str; 2] = ["Run schedule", "Running schedule"];

const ANTIGRAVITY_CLIENT_READ_TITLES: [&str; 2] =
    ["Running client_view_file", "Run client_view_file?"];

fn is_schedule_title(title: Option<&str>) -> bool {
    title.is_some_and(|title| ANTIGRAVITY_SCHEDULE_TITLES.contains(&title))
}

/// `Predicate.isObject`: a JSON object or array.
fn is_object(value: &Value) -> bool {
    value.is_object() || value.is_array()
}

/// `antigravityToolOutlivesPrompt`: the agent goes on running a command or a scheduled wake after
/// its prompt ends, and replies by itself when it finishes. A daemon may never finish.
pub fn antigravity_tool_outlives_prompt(tool_call: &AcpToolCallState) -> bool {
    if is_schedule_title(tool_call.title.as_deref()) {
        return true;
    }
    antigravity_command_outlives_prompt(tool_call)
}

/// `antigravityCommandOutlivesPrompt`: a non-daemon command the agent awaits; unlike a schedule,
/// it reports progress while it runs.
pub fn antigravity_command_outlives_prompt(tool_call: &AcpToolCallState) -> bool {
    if is_schedule_title(tool_call.title.as_deref()) {
        return false;
    }
    let daemon = tool_call
        .data
        .get("rawInput")
        .and_then(Value::as_object)
        .and_then(|input| input.get("IsDaemon"))
        == Some(&Value::Bool(true));
    tool_call.kind.as_deref() == Some("execute") && !daemon
}

/// `stripAntigravityToolSummary`: drops agy's `toolSummary` from a record and from its
/// `Arguments` record. Non-records are returned unchanged; every other key keeps its order.
pub fn strip_antigravity_tool_summary(value: &Value) -> Value {
    let Some(record) = value.as_object() else {
        return value.clone();
    };
    let mut next = record.clone();
    next.shift_remove("toolSummary");
    if let Some(Value::Object(arguments)) = next.get_mut("Arguments") {
        arguments.shift_remove("toolSummary");
    }
    Value::Object(next)
}

/// `withoutT3McpToolSummary`. agy adds its own `toolSummary` to MCP call arguments. T3 records
/// its MCP results under the arguments it received, so the summary is dropped before the shared
/// adapter matches them. Untitled updates cannot be identified and are stripped too; titled
/// non-T3 calls keep it. `None` when the update has no `rawInput` key.
pub fn without_t3_mcp_tool_summary(update: &Map<String, Value>) -> Option<Value> {
    let raw_input = update.get("rawInput")?;
    if !raw_input.is_object() {
        return Some(raw_input.clone());
    }
    if let Some(Value::String(title)) = update.get("title") {
        let mut data = Map::new();
        data.insert("title".to_owned(), Value::String(title.clone()));
        data.insert("rawInput".to_owned(), raw_input.clone());
        if let Some(meta) = update.get("_meta").filter(|meta| is_object(meta)) {
            data.insert("meta".to_owned(), meta.clone());
        }
        let state = AcpToolCallState {
            tool_call_id: update
                .get("toolCallId")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            kind: None,
            title: Some(title.clone()),
            status: None,
            command: None,
            detail: None,
            data,
        };
        let t3_tool = extract_mcp_tool_call_identity(&state, &[]).and_then(|identity| {
            resolve_t3_mcp_tool_id(Some(&format!("{}.{}", identity.server, identity.tool)))
        });
        if t3_tool.is_none() {
            return Some(raw_input.clone());
        }
    }
    Some(strip_antigravity_tool_summary(raw_input))
}

/// Sets `key`, or drops it for the source's `undefined`, which JSON leaves out.
fn set_or_drop(update: &mut Map<String, Value>, key: &str, value: Option<Value>) {
    match value {
        Some(value) => {
            update.insert(key.to_owned(), value);
        }
        None => {
            update.shift_remove(key);
        }
    }
}

/// `normalizeAntigravitySessionUpdate`: bounds the text of a tool call's update and drops its
/// inline images. `notification` is a decoded `SessionNotification`.
pub fn normalize_antigravity_session_update(notification: &Value) -> Value {
    let Some(update) = tool_call_update(notification) else {
        return notification.clone();
    };
    let mut next = update.clone();
    if let Some(Value::String(title)) = update.get("title") {
        let title = bound_antigravity_tool_text(title, TOOL_TEXT_LIMIT);
        next.insert("title".to_owned(), Value::String(title));
    }
    if let Some(raw_input) = without_t3_mcp_tool_summary(update) {
        let raw_input = sanitize_antigravity_tool_payload(&raw_input);
        set_or_drop(&mut next, "rawInput", raw_input);
    }
    if let Some(raw_output) = update.get("rawOutput") {
        let raw_output = sanitize_antigravity_tool_payload(raw_output);
        set_or_drop(&mut next, "rawOutput", raw_output);
    }
    if let Some(content) = update.get("content") {
        let mut budget = ToolPayloadBudget {
            nodes: 512,
            text: 32_000,
        };
        let content = content
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|entry| {
                let entry = sanitize_tool_value(entry, &mut budget, 0, None)?;
                decode_tool_call_content_v1(&entry).ok()
            })
            .collect();
        next.insert("content".to_owned(), Value::Array(content));
    }
    if let Some(meta) = update.get("_meta") {
        let meta = sanitize_antigravity_tool_payload(meta).filter(Value::is_object);
        next.insert("_meta".to_owned(), meta.unwrap_or(Value::Null));
    }
    with_update(notification, next)
}

/// `antigravityUpdateSteps`: the plan entries of an `update_steps` call, or `None`.
pub fn antigravity_update_steps(raw_input: Option<&Value>) -> Option<Vec<Value>> {
    let steps = raw_input?.as_object()?.get("steps")?.as_array()?;
    Some(
        steps
            .iter()
            .filter_map(|step| {
                let step = step.as_object()?;
                let title = step.get("title")?.as_str()?;
                let status = match step.get("status") {
                    Some(Value::String(status)) if status == "done" => "completed".to_owned(),
                    Some(Value::String(status)) => status.clone(),
                    _ => "pending".to_owned(),
                };
                let mut entry = Map::new();
                entry.insert("content".to_owned(), Value::String(title.to_owned()));
                entry.insert("priority".to_owned(), Value::String("medium".to_owned()));
                entry.insert("status".to_owned(), Value::String(status));
                Some(Value::Object(entry))
            })
            .collect(),
    )
}

/// The `update` of a `tool_call` / `tool_call_update` notification.
fn tool_call_update(notification: &Value) -> Option<&Map<String, Value>> {
    let update = notification.get("update")?.as_object()?;
    match update.get("sessionUpdate").and_then(Value::as_str) {
        Some("tool_call" | "tool_call_update") => Some(update),
        _ => None,
    }
}

/// JS template-literal text of a JSON value (`${value}`) for the ids used as keys.
fn js_text(value: Option<&Value>) -> String {
    match value {
        None => "undefined".to_owned(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) => "null".to_owned(),
        Some(Value::Bool(flag)) => flag.to_string(),
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::Array(_)) | Some(Value::Object(_)) => "[object Object]".to_owned(),
    }
}

/// The notification with its `update` replaced (same key position).
fn with_update(notification: &Value, update: Map<String, Value>) -> Value {
    let mut next = notification.as_object().cloned().unwrap_or_default();
    next.insert("update".to_owned(), Value::Object(update));
    Value::Object(next)
}

/// `makeAntigravityUpdateStepsPlans()`. agy reports its update_steps checklist only as tool
/// calls, never as ACP `plan` updates. Each call carrying steps becomes a plan update; its other
/// updates name it by id only and are dropped.
#[derive(Debug, Default)]
pub struct AntigravityUpdateStepsPlans {
    calls: HashSet<String>,
}

impl AntigravityUpdateStepsPlans {
    /// `notification` is a `SessionNotification` (`{"sessionId", "update"}`). `None` drops it.
    pub fn apply(&mut self, notification: &Value) -> Option<Value> {
        let Some(update) = tool_call_update(notification) else {
            return Some(notification.clone());
        };
        let key = format!(
            "{}\u{0}{}",
            js_text(notification.get("sessionId")),
            js_text(update.get("toolCallId"))
        );
        let untyped = matches!(update.get("kind"), None | Some(Value::Null))
            || update.get("kind").and_then(Value::as_str) == Some("other");
        if update.get("title").and_then(Value::as_str) == Some("Run update_steps") && untyped {
            self.calls.insert(key.clone());
        }
        if !self.calls.contains(&key) {
            return Some(notification.clone());
        }
        if matches!(
            update.get("status").and_then(Value::as_str),
            Some("completed" | "failed")
        ) {
            self.calls.remove(&key);
        }
        let entries = antigravity_update_steps(update.get("rawInput"))?;
        let mut plan = Map::new();
        plan.insert("sessionUpdate".to_owned(), Value::String("plan".to_owned()));
        plan.insert("entries".to_owned(), Value::Array(entries));
        Some(with_update(notification, plan))
    }
}

/// `antigravityClientReadPath`: the file a `client_view_file` call reads.
pub(crate) fn client_read_path(update: &Map<String, Value>) -> Option<String> {
    let title = update.get("title").and_then(Value::as_str)?;
    if !ANTIGRAVITY_CLIENT_READ_TITLES.contains(&title) {
        return None;
    }
    let located = update
        .get("locations")
        .and_then(Value::as_array)
        .and_then(|locations| locations.first())
        .and_then(Value::as_object)
        .and_then(|location| location.get("path"))
        .filter(|path| !path.is_null());
    let target = match located {
        Some(path) => Some(path),
        None => update
            .get("rawInput")
            .and_then(Value::as_object)
            .and_then(|input| input.get("absolute_path")),
    };
    match target {
        Some(Value::String(path)) if !path.is_empty() => Some(path.clone()),
        _ => None,
    }
}

/// A `client_view_file` read T3 served, so its call can be reported completed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServedRead {
    pub session_id: String,
    pub tool_call_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReadOutcome {
    Served,
    Refused,
}

#[derive(Debug)]
struct OpenRead {
    tool_call_id: String,
    path: String,
    session_id: String,
    outcome: Option<ReadOutcome>,
}

/// `makeAntigravityReadRepair()`. The agent never completes a subagent's `client_view_file` call,
/// then fails every open call with the next unrelated step error. Report reads T3 served as
/// completed instead.
#[derive(Debug, Default)]
pub struct AntigravityReadRepair {
    /// Open reads in insertion order (a JS `Map`).
    open_reads: Vec<OpenRead>,
    /// The agent runs a client tool in a background task, so its request can precede the
    /// announcement.
    early_outcomes: Vec<(String, ReadOutcome)>,
}

impl AntigravityReadRepair {
    /// Earlier turns' rows are already settled, and their unanswered reads must not take credit.
    pub fn reset(&mut self) {
        self.open_reads.clear();
        self.early_outcomes.clear();
    }

    /// Each `fs/read_text_file` request answers the oldest open read of its path, in order.
    /// Returns the call a served read completes, so T3 can report it without waiting.
    pub fn attempted(&mut self, path: &str, served: bool) -> Option<ServedRead> {
        let outcome = if served {
            ReadOutcome::Served
        } else {
            ReadOutcome::Refused
        };
        if let Some(read) = self
            .open_reads
            .iter_mut()
            .find(|read| read.path == path && read.outcome.is_none())
        {
            read.outcome = Some(outcome);
            return served.then(|| ServedRead {
                session_id: read.session_id.clone(),
                tool_call_id: read.tool_call_id.clone(),
            });
        }
        self.early_outcomes.push((path.to_owned(), outcome));
        None
    }

    pub fn repair(&mut self, notification: &Value) -> Value {
        let Some(update) = tool_call_update(notification) else {
            return notification.clone();
        };
        let tool_call_id = js_text(update.get("toolCallId"));
        if let Some(path) = client_read_path(update)
            && !self
                .open_reads
                .iter()
                .any(|read| read.tool_call_id == tool_call_id)
        {
            let outcome = self
                .early_outcomes
                .iter()
                .position(|(early, _)| *early == path)
                .map(|index| self.early_outcomes.remove(index).1);
            self.open_reads.push(OpenRead {
                tool_call_id: tool_call_id.clone(),
                path,
                session_id: js_text(notification.get("sessionId")),
                outcome,
            });
        }
        let served = self
            .open_reads
            .iter()
            .find(|read| read.tool_call_id == tool_call_id)
            .is_some_and(|read| read.outcome == Some(ReadOutcome::Served));
        let status = update.get("status").and_then(Value::as_str);
        if matches!(status, Some("pending" | "in_progress")) {
            if !served {
                return notification.clone();
            }
            let mut next = update.clone();
            next.insert("status".to_owned(), Value::String("completed".to_owned()));
            return with_update(notification, next);
        }
        if !matches!(status, Some("completed" | "failed")) {
            return notification.clone();
        }
        self.open_reads
            .retain(|read| read.tool_call_id != tool_call_id);
        if status == Some("completed") || !served {
            return notification.clone();
        }
        let mut next = update.clone();
        next.shift_remove("rawOutput");
        next.insert("status".to_owned(), Value::String("completed".to_owned()));
        with_update(notification, next)
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    fn n(sid: &str, update: Value) -> Value {
        json!({ "sessionId": sid, "update": update })
    }

    fn merge(base: Value, extra: Value) -> Value {
        let mut base = base.as_object().unwrap().clone();
        for (key, value) in extra.as_object().unwrap() {
            base.insert(key.clone(), value.clone());
        }
        Value::Object(base)
    }

    fn state(
        title: Option<&str>,
        kind: Option<&str>,
        raw_input: Option<Value>,
    ) -> AcpToolCallState {
        let mut data = Map::new();
        if let Some(raw_input) = raw_input {
            data.insert("rawInput".to_owned(), raw_input);
        }
        AcpToolCallState {
            tool_call_id: "t".to_owned(),
            kind: kind.map(str::to_owned),
            title: title.map(str::to_owned),
            status: None,
            command: None,
            detail: None,
            data,
        }
    }

    fn outlives(tool_call: &AcpToolCallState) -> [bool; 2] {
        [
            antigravity_tool_outlives_prompt(tool_call),
            antigravity_command_outlives_prompt(tool_call),
        ]
    }

    #[test]
    fn antigravity_session_repairs_outlives() {
        assert_eq!(
            outlives(&state(Some("Run schedule"), None, None)),
            [true, false]
        );
        assert_eq!(
            outlives(&state(Some("Running schedule"), Some("execute"), None)),
            [true, false]
        );
        assert_eq!(outlives(&state(None, Some("execute"), None)), [true, true]);
        assert_eq!(
            outlives(&state(
                None,
                Some("execute"),
                Some(json!({"IsDaemon": true}))
            )),
            [false, false]
        );
        assert_eq!(
            outlives(&state(
                None,
                Some("execute"),
                Some(json!({"IsDaemon": "true"}))
            )),
            [true, true]
        );
        assert_eq!(outlives(&state(None, Some("edit"), None)), [false, false]);
        assert_eq!(
            outlives(&state(Some("Run schedule "), Some("execute"), None)),
            [true, true]
        );
    }

    #[test]
    fn antigravity_session_repairs_strip_tool_summary() {
        assert_eq!(
            strip_antigravity_tool_summary(&json!({"a":1,"toolSummary":"s","b":2})),
            json!({"a":1,"b":2})
        );
        let stripped = strip_antigravity_tool_summary(
            &json!({"Arguments":{"x":1,"toolSummary":"s","y":2},"toolSummary":"t","z":3}),
        );
        assert_eq!(stripped, json!({"Arguments":{"x":1,"y":2},"z":3}));
        assert_eq!(
            serde_json::to_string(&stripped).unwrap(),
            r#"{"Arguments":{"x":1,"y":2},"z":3}"#
        );
        for unchanged in [
            json!({"Arguments":{"x":1}}),
            json!([1, {"toolSummary": 1}]),
            json!("str"),
            json!(null),
            json!({"Arguments":[{"toolSummary":1}]}),
        ] {
            assert_eq!(strip_antigravity_tool_summary(&unchanged), unchanged);
        }
    }

    fn normalized(update: Value) -> Value {
        let mut next = normalize_antigravity_session_update(&n("session-1", update));
        assert_eq!(next["sessionId"], "session-1");
        next["update"].take()
    }

    fn command_completed(raw_output: Value) -> Value {
        json!({
            "toolCallId": "fc28d0af6ad14be8bbba20f4258d4d3e",
            "status": "completed",
            "rawOutput": raw_output,
            "sessionUpdate": "tool_call_update",
        })
    }

    #[test]
    fn leaves_updates_of_other_kinds_alone() {
        let message = n(
            "session-1",
            json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": "x".repeat(40_000) },
            }),
        );
        assert_eq!(normalize_antigravity_session_update(&message), message);
    }

    #[test]
    fn drops_the_formatted_copy_of_a_captured_commands_output() {
        assert_eq!(
            normalized(command_completed(json!({
                "commandLine": "cat probe.txt",
                "workingDir": "/workspace",
                "exitCode": 0,
                "exit_code": 0,
                "combinedOutput": "after\n",
                "formatted_output": "after\n",
            }))),
            command_completed(json!({
                "commandLine": "cat probe.txt",
                "workingDir": "/workspace",
                "exitCode": 0,
                "exit_code": 0,
                "combinedOutput": "after\n",
            }))
        );
    }

    #[test]
    fn bounds_retained_raw_output() {
        for (boundary, kept, field) in [
            ("x", "x", "combinedOutput"),
            ("🚀", "", "combinedOutput"),
            ("🚀", "", "combined_output"),
        ] {
            let tail = format!("{}last line\n", "x".repeat(7_989));
            let output = format!("{}{boundary}{tail}", "output line\n".repeat(20_000));
            let update = normalized(command_completed(json!({
                "exitCode": 0,
                field: output,
                "formatted_output": output,
            })));
            assert_eq!(
                update["rawOutput"],
                json!({
                    "exitCode": 0,
                    field: format!("[Earlier output truncated]\n\n{kept}{tail}"),
                })
            );
        }
    }

    #[test]
    fn keeps_the_start_of_a_long_command_line() {
        let head = "cat > notes.md <<'EOF'";
        let command = format!("{head}\n{}EOF", "note line\n".repeat(1_000));
        let update = normalized(json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "c1",
            "title": "run_command",
            "kind": "execute",
            "status": "in_progress",
            "rawInput": { "CommandLine": command },
        }));
        let kept = update["rawInput"]["CommandLine"].as_str().unwrap();
        assert!(kept.starts_with(head));
        assert!(!kept.contains("[Earlier output truncated]"));
    }

    #[test]
    fn keeps_1_5_command_input_and_output_valid_unicode_when_cut() {
        let tail = format!("{}build completed\r\n", "x".repeat(7_982));
        let output = format!("Command output:\nprefix\r\n🚀{tail}");
        let expected = format!("[Earlier output truncated]\n\n{tail}");
        let head = "x".repeat(7_999);
        let mut update = command_completed(json!({ "output": output, "exit_code": 0 }));
        update["rawInput"] = json!({ "CommandLine": format!("{head}🚀 --flag") });
        update["content"] =
            json!([{ "type": "content", "content": { "type": "text", "text": output } }]);
        let update = normalized(update);
        assert_eq!(
            update["rawInput"],
            json!({ "CommandLine": format!("{head}\n\n[Command truncated]") })
        );
        assert_eq!(update["rawOutput"]["output"], json!(expected));
        assert_eq!(update["content"][0]["content"]["text"], json!(expected));
    }

    #[test]
    fn removes_inline_images_while_preserving_valid_tool_content() {
        let inline_image = "inline-image-bytes".repeat(50_000);
        let text =
            json!({ "type": "content", "content": { "type": "text", "text": "Saved the image." } });
        let diff = json!({ "type": "diff", "path": "/workspace/note.txt", "oldText": "old", "newText": "new" });
        let raw_output = json!({
            "imageName": "result",
            "imagePath": "file:///workspace/brain/result%20image.png",
        });
        let mut update = command_completed(raw_output.clone());
        update["content"] = json!([
            {
                "type": "content",
                "content": { "type": "image", "mimeType": "image/png", "data": inline_image },
            },
            text,
            diff,
            "not content",
        ]);
        let update = normalized(update);
        assert_eq!(update["content"], json!([text, diff]));
        assert_eq!(update["rawOutput"], raw_output);
        assert!(!update.to_string().contains("inline-image-bytes"));
        assert!(crate::acp_decode::decode_session_update(&n("session-1", update)).is_ok());
    }

    #[test]
    fn drops_agys_tool_summary_from_t3_mcp_call_arguments_only() {
        for (title, kept) in [
            (
                "Run mcp_t3-code_send_to_user",
                json!({ "message": "Hello" }),
            ),
            (
                "Run mcp_other_send_to_user",
                json!({ "message": "Hello", "toolSummary": "Send greeting" }),
            ),
        ] {
            let update = normalized(json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "call_send",
                "title": title,
                "kind": "other",
                "status": "in_progress",
                "rawInput": { "message": "Hello", "toolSummary": "Send greeting" },
            }));
            assert_eq!(update["rawInput"], kept);
        }
    }

    #[test]
    fn keeps_the_key_order_and_drops_what_the_source_leaves_undefined() {
        let update = normalized(json!({
            "sessionUpdate": "tool_call",
            "_meta": null,
            "content": null,
            "rawInput": "data:image/png;base64,AAAA",
            "title": "t".repeat(8_001),
            "toolCallId": "c1",
        }));
        assert_eq!(
            serde_json::to_string(&update).unwrap(),
            format!(
                r#"{{"sessionUpdate":"tool_call","_meta":null,"content":[],"title":"[Earlier output truncated]\n\n{}","toolCallId":"c1"}}"#,
                "t".repeat(8_000)
            )
        );
        let update = normalized(json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "c1",
            "_meta": { "is_mcp_tool_call": true, "icon": "data:image/png;base64,AAAA" },
        }));
        assert_eq!(update["_meta"], json!({ "is_mcp_tool_call": true }));
    }

    fn upd(extra: Value) -> Map<String, Value> {
        merge(
            json!({"sessionUpdate":"tool_call","toolCallId":"c1"}),
            extra,
        )
        .as_object()
        .unwrap()
        .clone()
    }

    #[test]
    fn antigravity_session_repairs_without_t3_mcp_tool_summary() {
        let t3 = json!({"ServerName":"t3code","ToolName":"link_pull_request","Arguments":{"url":"u","toolSummary":"x"},"toolSummary":"y"});
        assert_eq!(
            without_t3_mcp_tool_summary(&upd(
                json!({"rawInput": t3, "title":"MCP Tool link_pull_request"})
            )),
            Some(
                json!({"ServerName":"t3code","ToolName":"link_pull_request","Arguments":{"url":"u"}})
            )
        );
        let github = json!({"ServerName":"github","ToolName":"create_issue","Arguments":{"toolSummary":"x"},"toolSummary":"y"});
        assert_eq!(
            without_t3_mcp_tool_summary(&upd(
                json!({"rawInput": github, "title":"MCP Tool create_issue"})
            )),
            Some(github.clone())
        );
        assert_eq!(
            without_t3_mcp_tool_summary(&upd(json!({"rawInput": github}))),
            Some(json!({"ServerName":"github","ToolName":"create_issue","Arguments":{}}))
        );
        assert_eq!(
            without_t3_mcp_tool_summary(&upd(
                json!({"rawInput":{"a":1,"toolSummary":"y"},"title":"Run mcp_t3code_link_pull_request"})
            )),
            Some(json!({"a":1}))
        );
        assert_eq!(
            without_t3_mcp_tool_summary(&upd(
                json!({"rawInput":{"a":1,"toolSummary":"y"},"title":"Run mcp_github_create_issue"})
            )),
            Some(json!({"a":1,"toolSummary":"y"}))
        );
        assert_eq!(
            without_t3_mcp_tool_summary(&upd(
                json!({"rawInput":{"a":1,"toolSummary":"y"},"title":"Edit file"})
            )),
            Some(json!({"a":1,"toolSummary":"y"}))
        );
        assert_eq!(
            without_t3_mcp_tool_summary(&upd(json!({"rawInput":[1],"title":"x"}))),
            Some(json!([1]))
        );
        assert_eq!(
            without_t3_mcp_tool_summary(&upd(json!({"rawInput":"s"}))),
            Some(json!("s"))
        );
        assert_eq!(
            without_t3_mcp_tool_summary(&upd(json!({
                "rawInput":{"server":"t3code","tool":"link_pull_request","toolSummary":"y"},
                "title":"t",
                "_meta":{"is_mcp_tool_call":true}
            }))),
            Some(json!({"server":"t3code","tool":"link_pull_request"}))
        );
        assert_eq!(
            without_t3_mcp_tool_summary(&upd(json!({"title":"t"}))),
            None
        );
    }

    #[test]
    fn antigravity_session_repairs_update_steps() {
        let raw = json!({"steps":[{"title":"A","status":"done"},{"title":"B","status":"in_progress"},{"title":"C"},{"title":5},"x",{"title":"D","status":7},{"title":"","status":"weird"}]});
        assert_eq!(
            antigravity_update_steps(Some(&raw)),
            Some(vec![
                json!({"content":"A","priority":"medium","status":"completed"}),
                json!({"content":"B","priority":"medium","status":"in_progress"}),
                json!({"content":"C","priority":"medium","status":"pending"}),
                json!({"content":"D","priority":"medium","status":"pending"}),
                json!({"content":"","priority":"medium","status":"weird"}),
            ])
        );
        assert_eq!(antigravity_update_steps(Some(&json!({"steps":"no"}))), None);
        assert_eq!(antigravity_update_steps(Some(&json!(null))), None);
        assert_eq!(antigravity_update_steps(Some(&json!([1]))), None);
        assert_eq!(antigravity_update_steps(None), None);
        assert_eq!(
            antigravity_update_steps(Some(&json!({"steps":[]}))),
            Some(vec![])
        );
    }

    fn plan(entries: Value) -> Value {
        n("s", json!({"sessionUpdate":"plan","entries":entries}))
    }

    fn e(title: &str, status: &str) -> Value {
        json!({"content":title,"priority":"medium","status":status})
    }

    #[test]
    fn antigravity_session_repairs_update_steps_plans() {
        let mut plans = AntigravityUpdateStepsPlans::default();
        let same = |plans: &mut AntigravityUpdateStepsPlans, input: Value| {
            assert_eq!(plans.apply(&input), Some(input));
        };
        same(
            &mut plans,
            n(
                "s",
                json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"hi"}}),
            ),
        );
        assert_eq!(
            plans.apply(&n("s", json!({"sessionUpdate":"tool_call","toolCallId":"u1","title":"Run update_steps","kind":"other","status":"pending","rawInput":{"steps":[{"title":"A","status":"done"}]}}))),
            Some(plan(json!([e("A", "completed")])))
        );
        assert_eq!(
            plans.apply(&n(
                "s",
                json!({"sessionUpdate":"tool_call_update","toolCallId":"u1","status":"in_progress"})
            )),
            None
        );
        same(
            &mut plans,
            n(
                "s2",
                json!({"sessionUpdate":"tool_call_update","toolCallId":"u1","status":"in_progress","rawInput":{"steps":[]}}),
            ),
        );
        assert_eq!(
            plans.apply(&n("s", json!({"sessionUpdate":"tool_call_update","toolCallId":"u1","status":"completed","rawInput":{"steps":[{"title":"B"}]}}))),
            Some(plan(json!([e("B", "pending")])))
        );
        same(
            &mut plans,
            n(
                "s",
                json!({"sessionUpdate":"tool_call_update","toolCallId":"u1","status":"completed","rawInput":{"steps":[{"title":"C"}]}}),
            ),
        );
        same(
            &mut plans,
            n(
                "s",
                json!({"sessionUpdate":"tool_call","toolCallId":"u2","title":"Run update_steps","kind":"edit","rawInput":{"steps":[{"title":"A"}]}}),
            ),
        );
        assert_eq!(
            plans.apply(&n("s", json!({"sessionUpdate":"tool_call","toolCallId":"u3","title":"Run update_steps","kind":null,"rawInput":{"steps":[{"title":"Z"}]},"_meta":{"m":1}}))),
            Some(plan(json!([e("Z", "pending")])))
        );
        assert_eq!(
            plans.apply(&n("s", json!({"sessionUpdate":"tool_call_update","toolCallId":"u3","title":"Other","status":"failed"}))),
            None
        );
        same(
            &mut plans,
            n(
                "s",
                json!({"sessionUpdate":"tool_call_update","toolCallId":"u3","status":"in_progress","rawInput":{"steps":[{"title":"Y"}]}}),
            ),
        );
    }

    fn crp(update: Value) -> Option<String> {
        client_read_path(update.as_object().unwrap())
    }

    #[test]
    fn antigravity_session_repairs_client_read_path() {
        assert_eq!(
            crp(
                json!({"title":"Running client_view_file","locations":[{"path":"/a"}],"rawInput":{"absolute_path":"/b"}})
            ),
            Some("/a".to_owned())
        );
        assert_eq!(
            crp(json!({"title":"Run client_view_file?","rawInput":{"absolute_path":"/b"}})),
            Some("/b".to_owned())
        );
        assert_eq!(
            crp(
                json!({"title":"Run client_view_file?","locations":[],"rawInput":{"absolute_path":"/b"}})
            ),
            Some("/b".to_owned())
        );
        assert_eq!(
            crp(
                json!({"title":"Run client_view_file?","locations":[{"path":""}],"rawInput":{"absolute_path":"/b"}})
            ),
            None
        );
        assert_eq!(
            crp(json!({"title":"Running view_file","locations":[{"path":"/a"}]})),
            None
        );
        assert_eq!(
            crp(json!({"title":"Running client_view_file","rawInput":{"absolute_path":5}})),
            None
        );
        assert_eq!(
            crp(
                json!({"title":"Running client_view_file","locations":null,"rawInput":{"absolute_path":"/c"}})
            ),
            Some("/c".to_owned())
        );
    }

    fn read(id: &str, status: Option<&str>, extra: Value, kind: &str, sid: &str) -> Value {
        let mut update =
            json!({"sessionUpdate":kind,"toolCallId":id,"title":"Running client_view_file"});
        if let Some(status) = status {
            update["status"] = json!(status);
        }
        update["locations"] = json!([{"path":"/f"}]);
        n(sid, merge(update, extra))
    }

    fn ru(id: &str, status: &str) -> Value {
        read(id, Some(status), json!({}), "tool_call_update", "s")
    }

    fn with_status(notification: &Value, status: &str) -> Value {
        let mut next = notification.clone();
        next["update"]["status"] = json!(status);
        next
    }

    fn g(id: &str, status: &str, extra: Value) -> Value {
        n(
            "s",
            merge(
                json!({"sessionUpdate":"tool_call","toolCallId":id,"title":"Run client_view_file?","status":status,"rawInput":{"absolute_path":"/g"}}),
                extra,
            ),
        )
    }

    #[test]
    fn antigravity_session_repairs_read_repair() {
        let mut repair = AntigravityReadRepair::default();
        let served = |sid: &str, id: &str| {
            Some(ServedRead {
                session_id: sid.to_owned(),
                tool_call_id: id.to_owned(),
            })
        };
        // 1, 2
        let r1 = read("r1", Some("pending"), json!({}), "tool_call", "s");
        assert_eq!(repair.repair(&r1), r1);
        let r2 = read("r2", Some("pending"), json!({}), "tool_call", "s2");
        assert_eq!(repair.repair(&r2), r2);
        // 3
        assert_eq!(repair.attempted("/f", true), served("s", "r1"));
        // 4
        let input = ru("r1", "in_progress");
        let output = repair.repair(&input);
        assert_eq!(output, with_status(&input, "completed"));
        assert_eq!(
            serde_json::to_string(&output).unwrap(),
            r#"{"sessionId":"s","update":{"sessionUpdate":"tool_call_update","toolCallId":"r1","title":"Running client_view_file","status":"completed","locations":[{"path":"/f"}]}}"#
        );
        // 5
        let input = read(
            "r2",
            Some("in_progress"),
            json!({}),
            "tool_call_update",
            "s2",
        );
        assert_eq!(repair.repair(&input), input);
        // 6
        let output = repair.repair(&read(
            "r1",
            Some("failed"),
            json!({"rawOutput":{"error":"step error"}}),
            "tool_call_update",
            "s",
        ));
        assert_eq!(
            serde_json::to_string(&output).unwrap(),
            r#"{"sessionId":"s","update":{"sessionUpdate":"tool_call_update","toolCallId":"r1","title":"Running client_view_file","status":"completed","locations":[{"path":"/f"}]}}"#
        );
        // 7
        let input = ru("r1", "in_progress");
        assert_eq!(repair.repair(&input), input);
        // 8
        assert_eq!(repair.attempted("/f", false), None);
        // 9
        let input = read(
            "r2",
            Some("failed"),
            json!({"rawOutput":{"error":"e"}}),
            "tool_call_update",
            "s2",
        );
        assert_eq!(repair.repair(&input), input);
        // 10, 11
        assert_eq!(repair.attempted("/g", true), None);
        assert_eq!(repair.attempted("/g", false), None);
        // 12
        let input = g("g1", "pending", json!({}));
        assert_eq!(repair.repair(&input), with_status(&input, "completed"));
        // 13
        let input = g("g2", "in_progress", json!({}));
        assert_eq!(repair.repair(&input), input);
        // 14
        let output = repair.repair(&g("g1", "failed", json!({"rawOutput":1})));
        assert_eq!(
            serde_json::to_string(&output).unwrap(),
            r#"{"sessionId":"s","update":{"sessionUpdate":"tool_call","toolCallId":"g1","title":"Run client_view_file?","status":"completed","rawInput":{"absolute_path":"/g"}}}"#
        );
        // 15
        let input = g("g2", "failed", json!({"rawOutput":1}));
        assert_eq!(repair.repair(&input), input);
        // 16
        let input = n("s", json!({"sessionUpdate":"plan","entries":[]}));
        assert_eq!(repair.repair(&input), input);
        let input = n(
            "s",
            json!({"sessionUpdate":"tool_call","toolCallId":"x","title":"Edit","status":"pending"}),
        );
        assert_eq!(repair.repair(&input), input);
        // 17
        assert_eq!(repair.attempted("/h", true), None);
        repair.reset();
        // 18
        let input = n(
            "s",
            json!({"sessionUpdate":"tool_call","toolCallId":"h1","title":"Running client_view_file","status":"pending","locations":[{"path":"/h"}]}),
        );
        assert_eq!(repair.repair(&input), input);
        // 19
        let input = read(
            "h1",
            Some("completed"),
            json!({"rawOutput":{"ok":1}}),
            "tool_call_update",
            "s",
        );
        assert_eq!(repair.repair(&input), input);
        // 20
        let input = read("r4", None, json!({}), "tool_call_update", "s");
        assert_eq!(repair.repair(&input), input);
        assert_eq!(repair.attempted("/f", true), served("s", "r4"));
        // 21
        let input = n(
            "s",
            json!({"sessionUpdate":"tool_call_update","toolCallId":"r4"}),
        );
        assert_eq!(repair.repair(&input), input);
        // 22
        let output = repair.repair(&n(
            "s",
            json!({"sessionUpdate":"tool_call_update","toolCallId":"r4","status":"failed","rawOutput":1,"content":[]}),
        ));
        assert_eq!(
            serde_json::to_string(&output).unwrap(),
            r#"{"sessionId":"s","update":{"sessionUpdate":"tool_call_update","toolCallId":"r4","status":"completed","content":[]}}"#
        );
    }
}
