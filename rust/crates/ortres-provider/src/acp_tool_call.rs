use serde_json::{Map, Value};

use crate::acp_content::sanitize_acp_tool_call_content;
use crate::acp_tool_fields::{
    canonical_item_type_from_acp_tool_kind, extract_tool_call_command,
    locations_from_tool_call_input, normalize_tool_call_status, normalize_tool_kind,
};
use crate::acp_tool_output::{
    ExtractedToolCallContent, bound_tool_call_raw_output,
    extract_text_content_from_tool_call_content,
};
use crate::tool_activity::{js_trim, merge_tool_activity_data};
use crate::tool_activity_presentation::{
    ToolActivityPresentationInput, derive_tool_activity_presentation,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpToolCallStatus {
    Pending,
    InProgress,
    RequiresAction,
    Completed,
    Failed,
}

impl AcpToolCallStatus {
    /// "pending", "inProgress", "requiresAction", "completed", "failed".
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "inProgress",
            Self::RequiresAction => "requiresAction",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }

    /// The inverse of `as_str`; `None` for any other string.
    pub fn from_str_value(value: &str) -> Option<Self> {
        match value {
            "pending" => Some(Self::Pending),
            "inProgress" => Some(Self::InProgress),
            "requiresAction" => Some(Self::RequiresAction),
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

/// `AcpToolCallState`. `None` fields are absent in TS.
#[derive(Debug, Clone, PartialEq)]
pub struct AcpToolCallState {
    pub tool_call_id: String,
    pub kind: Option<String>,
    pub title: Option<String>,
    pub status: Option<AcpToolCallStatus>,
    pub command: Option<String>,
    pub detail: Option<String>,
    pub data: Map<String, Value>,
}

impl AcpToolCallState {
    /// The TS object as JSON, keys in this order: toolCallId, kind, title, status, command,
    /// detail, data. `None` fields are left out.
    pub fn to_json(&self) -> Value {
        let mut map = Map::new();
        map.insert(
            "toolCallId".to_owned(),
            Value::String(self.tool_call_id.clone()),
        );
        if let Some(kind) = &self.kind {
            map.insert("kind".to_owned(), Value::String(kind.clone()));
        }
        if let Some(title) = &self.title {
            map.insert("title".to_owned(), Value::String(title.clone()));
        }
        if let Some(status) = self.status {
            map.insert(
                "status".to_owned(),
                Value::String(status.as_str().to_owned()),
            );
        }
        if let Some(command) = &self.command {
            map.insert("command".to_owned(), Value::String(command.clone()));
        }
        if let Some(detail) = &self.detail {
            map.insert("detail".to_owned(), Value::String(detail.clone()));
        }
        map.insert("data".to_owned(), Value::Object(self.data.clone()));
        Value::Object(map)
    }
}

pub const TOOL_FALLBACK_SUMMARY: &str = "Tool";

fn trimmed_string(value: Option<&Value>) -> Option<String> {
    let text = value?.as_str()?;
    let trimmed = js_trim(text);
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|text| !text.is_empty())
}

/// `input` is a JSON object; only these keys are read: toolCallId, name, title, kind, status,
/// rawInput, rawOutput, content, locations, _meta. A missing key is TS `undefined`,
/// a JSON null is TS `null`.
pub fn make_tool_call_state(
    input: &Map<String, Value>,
    fallback_status: Option<&'static str>,
) -> Option<AcpToolCallState> {
    let tool_call_id = trimmed_string(input.get("toolCallId"))?;
    let title = trimmed_string(input.get("title"));
    let null = Value::Null;
    let kind = normalize_tool_kind(input.get("kind").unwrap_or(&null));
    let command =
        extract_tool_call_command(input.get("rawInput"), title.as_deref(), kind.as_deref());
    let ExtractedToolCallContent {
        text: text_content,
        content: extracted_content,
    } = extract_text_content_from_tool_call_content(input.get("content"));
    let normalized_title = title.clone().filter(|value| {
        let lower = value.to_lowercase();
        lower != "terminal" && lower != "tool call"
    });

    let mut data = Map::new();
    data.insert("toolCallId".to_owned(), Value::String(tool_call_id.clone()));
    for (data_key, input_key) in [
        ("name", "name"),
        ("title", "title"),
        ("kind", "kind"),
        ("status", "status"),
        ("content", "content"),
        ("rawInput", "rawInput"),
        ("meta", "_meta"),
    ] {
        if matches!(input.get(input_key), Some(Value::Null)) {
            data.insert(data_key.to_owned(), Value::Null);
        }
    }
    if let Some(name) = input.get("name").filter(|value| !value.is_null()) {
        data.insert("name".to_owned(), name.clone());
    }
    if let Some(kind) = &kind {
        data.insert("kind".to_owned(), Value::String(kind.clone()));
    }
    if let Some(title) = &title {
        data.insert("title".to_owned(), Value::String(title.clone()));
    }
    if let Some(command) = &command {
        data.insert("command".to_owned(), Value::String(command.clone()));
    }
    if let Some(raw_input) = input.get("rawInput") {
        data.insert("rawInput".to_owned(), raw_input.clone());
    }
    if let Some(meta) = input.get("_meta")
        && meta.is_object()
    {
        data.insert("meta".to_owned(), meta.clone());
    }
    if let Some(raw_output) = input.get("rawOutput") {
        let value = bound_tool_call_raw_output(raw_output).unwrap_or_else(|| raw_output.clone());
        data.insert("rawOutput".to_owned(), value);
    }
    if let Some(content) = input.get("content").filter(|value| !value.is_null()) {
        let entries =
            extracted_content.unwrap_or_else(|| content.as_array().cloned().unwrap_or_default());
        data.insert(
            "content".to_owned(),
            Value::Array(sanitize_acp_tool_call_content(&entries)),
        );
    }
    if let Some(locations) = locations_from_tool_call_input(
        input.get("locations"),
        input.get("content"),
        input.get("rawInput"),
        input.get("rawOutput"),
    ) {
        data.insert("locations".to_owned(), Value::Array(locations));
    }

    let fallback_detail = command
        .clone()
        .or_else(|| normalized_title.clone())
        .or_else(|| text_content.clone());
    let has_presentation_seed = title.is_some()
        || kind.is_some()
        || command.is_some()
        || normalized_title.is_some()
        || text_content.is_some();
    let presentation = if has_presentation_seed {
        let data_value = Value::Object(data.clone());
        Some(derive_tool_activity_presentation(
            &ToolActivityPresentationInput {
                item_type: Some(canonical_item_type_from_acp_tool_kind(kind.as_deref())),
                title: title.as_deref(),
                detail: fallback_detail.as_deref(),
                data: Some(&data_value),
                fallback_summary: Some(title.as_deref().unwrap_or(TOOL_FALLBACK_SUMMARY)),
            },
        ))
    } else {
        None
    };
    let presentation_title = presentation.as_ref().and_then(|presentation| {
        if title.is_none() && presentation.summary == TOOL_FALLBACK_SUMMARY {
            None
        } else {
            Some(presentation.summary.clone())
        }
    });
    let detail = presentation
        .as_ref()
        .and_then(|presentation| presentation.detail.clone());
    let status = normalize_tool_call_status(input.get("status").unwrap_or(&null), fallback_status)
        .and_then(AcpToolCallStatus::from_str_value);

    Some(AcpToolCallState {
        tool_call_id,
        kind: non_empty(kind),
        title: non_empty(presentation_title),
        status,
        command: non_empty(command),
        detail: non_empty(detail),
        data,
    })
}

/// `update` is one normalized `tool_call` / `tool_call_update` session update object.
pub fn parse_typed_tool_call_state(
    update: &Map<String, Value>,
    fallback_status: Option<&'static str>,
) -> Option<AcpToolCallState> {
    make_tool_call_state(update, fallback_status)
}

pub fn merge_tool_call_state(
    previous: Option<&AcpToolCallState>,
    next: &AcpToolCallState,
) -> AcpToolCallState {
    let next_kind = next.kind.clone().or_else(|| {
        next.data
            .get("kind")
            .and_then(Value::as_str)
            .map(str::to_owned)
    });
    let kind = if matches!(next.data.get("kind"), Some(Value::Null)) {
        next_kind
    } else {
        next_kind.or_else(|| previous.and_then(|state| state.kind.clone()))
    };
    let title = if matches!(next.data.get("title"), Some(Value::Null)) {
        next.title.clone()
    } else {
        next.title
            .clone()
            .or_else(|| previous.and_then(|state| state.title.clone()))
    };
    let status = if matches!(next.data.get("status"), Some(Value::Null)) {
        next.status
    } else {
        next.status
            .or_else(|| previous.and_then(|state| state.status))
    };
    let command = next
        .command
        .clone()
        .or_else(|| previous.and_then(|state| state.command.clone()));
    let detail = next
        .detail
        .clone()
        .or_else(|| previous.and_then(|state| state.detail.clone()));
    let previous_data = previous.map(|state| Value::Object(state.data.clone()));
    let next_data = Value::Object(next.data.clone());
    let data = merge_tool_activity_data(previous_data.as_ref(), Some(&next_data))
        .unwrap_or_else(|| next.data.clone());
    AcpToolCallState {
        tool_call_id: next.tool_call_id.clone(),
        kind: non_empty(kind),
        title: non_empty(title),
        status,
        command: non_empty(command),
        detail: non_empty(detail),
        data,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn object(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    fn make(input: Value, fallback: Option<&'static str>) -> Option<AcpToolCallState> {
        make_tool_call_state(&object(input), fallback)
    }

    fn json_of(state: &AcpToolCallState) -> String {
        serde_json::to_string(&state.to_json()).unwrap()
    }

    fn merged(previous: Option<&AcpToolCallState>, next: &AcpToolCallState) -> String {
        json_of(&merge_tool_call_state(previous, next))
    }

    #[test]
    fn projects_created_command_and_merges_update() {
        let created = make(
            json!({
                "toolCallId": "tool-1",
                "title": "Terminal",
                "kind": "execute",
                "status": "pending",
                "rawInput": {"executable": "bun", "args": ["run", "typecheck"]},
                "content": [{"type": "content", "content": {"type": "text", "text": "Running checks"}}],
            }),
            Some("pending"),
        )
        .expect("created");
        assert_eq!(
            json_of(&created),
            r#"{"toolCallId":"tool-1","kind":"execute","title":"Ran command","status":"pending","command":"bun run typecheck","detail":"bun run typecheck","data":{"toolCallId":"tool-1","kind":"execute","title":"Terminal","command":"bun run typecheck","rawInput":{"executable":"bun","args":["run","typecheck"]},"content":[{"type":"content","content":{"type":"text","text":"Running checks"}}]}}"#
        );
        let parsed = parse_typed_tool_call_state(
            &object(json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "tool-1",
                "title": "Terminal",
                "kind": "execute",
                "status": "pending",
                "rawInput": {"executable": "bun", "args": ["run", "typecheck"]},
                "content": [{"type": "content", "content": {"type": "text", "text": "Running checks"}}],
            })),
            Some("pending"),
        )
        .expect("parsed");
        assert_eq!(parsed, created);

        let update = make(
            json!({
                "toolCallId": "tool-1",
                "status": "completed",
                "rawOutput": {"exitCode": 0},
            }),
            None,
        )
        .expect("update");
        assert_eq!(
            json_of(&update),
            r#"{"toolCallId":"tool-1","status":"completed","data":{"toolCallId":"tool-1","rawOutput":{"exitCode":0}}}"#
        );
        assert_eq!(
            merged(Some(&created), &update),
            r#"{"toolCallId":"tool-1","kind":"execute","title":"Ran command","status":"completed","command":"bun run typecheck","detail":"bun run typecheck","data":{"toolCallId":"tool-1","kind":"execute","title":"Terminal","command":"bun run typecheck","rawInput":{"executable":"bun","args":["run","typecheck"]},"content":[{"type":"content","content":{"type":"text","text":"Running checks"}}],"rawOutput":{"exitCode":0}}}"#
        );
    }

    #[test]
    fn cancelled_update_ends_tool_call_as_failed() {
        let running = make(
            json!({
                "toolCallId": "tool-1",
                "title": "Run `sleep 60`",
                "kind": "execute",
                "status": "in_progress",
            }),
            Some("pending"),
        )
        .expect("running");
        assert_eq!(
            json_of(&running),
            r#"{"toolCallId":"tool-1","kind":"execute","title":"Ran command","status":"inProgress","command":"sleep 60","detail":"sleep 60","data":{"toolCallId":"tool-1","kind":"execute","title":"Run `sleep 60`","command":"sleep 60"}}"#
        );
        let cancelled = make(
            json!({
                "toolCallId": "tool-1",
                "title": "Run `sleep 60`",
                "kind": "execute",
                "status": "cancelled",
            }),
            None,
        )
        .expect("cancelled");
        assert_eq!(
            merged(Some(&running), &cancelled),
            r#"{"toolCallId":"tool-1","kind":"execute","title":"Ran command","status":"failed","command":"sleep 60","detail":"sleep 60","data":{"toolCallId":"tool-1","kind":"execute","title":"Run `sleep 60`","command":"sleep 60"}}"#
        );
    }

    #[test]
    fn nulls_clear_fields_and_raw_input_is_replaced() {
        let created = make(
            json!({
                "toolCallId": "call-1",
                "name": "old-name",
                "title": "Old title",
                "kind": "read",
                "status": "in_progress",
                "content": [{"type": "content", "content": {"type": "text", "text": "old output"}}],
                "rawInput": {"path": "old.txt", "obsolete": true},
                "_meta": {"old": true},
            }),
            None,
        )
        .expect("created");
        assert_eq!(
            json_of(&created),
            r#"{"toolCallId":"call-1","kind":"read","title":"Read old.txt","status":"inProgress","data":{"toolCallId":"call-1","name":"old-name","kind":"read","title":"Old title","rawInput":{"path":"old.txt","obsolete":true},"meta":{"old":true},"content":[{"type":"content","content":{"type":"text","text":"old output"}}],"locations":[{"path":"old.txt"}]}}"#
        );
        let nulls = make(
            json!({
                "toolCallId": "call-1",
                "name": null,
                "title": null,
                "kind": null,
                "status": null,
                "content": null,
                "rawInput": null,
                "_meta": null,
            }),
            None,
        )
        .expect("nulls");
        assert_eq!(
            json_of(&nulls),
            r#"{"toolCallId":"call-1","data":{"toolCallId":"call-1","name":null,"title":null,"kind":null,"status":null,"content":null,"rawInput":null,"meta":null}}"#
        );
        assert_eq!(
            merged(Some(&created), &nulls),
            r#"{"toolCallId":"call-1","data":{"toolCallId":"call-1","locations":[{"path":"old.txt"}]}}"#
        );
        let replacement = make(
            json!({
                "toolCallId": "call-1",
                "rawInput": {"path": "new.txt"},
            }),
            None,
        )
        .expect("replacement");
        assert_eq!(
            merged(Some(&created), &replacement),
            r#"{"toolCallId":"call-1","kind":"read","title":"Read old.txt","status":"inProgress","data":{"toolCallId":"call-1","name":"old-name","kind":"read","title":"Old title","rawInput":{"path":"new.txt"},"meta":{"old":true},"content":[{"type":"content","content":{"type":"text","text":"old output"}}],"locations":[{"path":"new.txt"}]}}"#
        );
    }

    #[test]
    fn small_cases() {
        assert_eq!(make(json!({"toolCallId": "  "}), None), None);
        assert_eq!(
            json_of(&make(json!({"toolCallId": " x "}), None).expect("trimmed")),
            r#"{"toolCallId":"x","data":{"toolCallId":"x"}}"#
        );
        assert_eq!(
            json_of(
                &make(json!({"toolCallId": "x", "title": "  Tool Call "}), None).expect("title")
            ),
            r#"{"toolCallId":"x","title":"Tool Call","data":{"toolCallId":"x","title":"Tool Call"}}"#
        );
        assert_eq!(
            json_of(
                &make(json!({"toolCallId": "x", "title": "Terminal"}), None).expect("terminal")
            ),
            r#"{"toolCallId":"x","title":"Terminal","data":{"toolCallId":"x","title":"Terminal"}}"#
        );
        let search = make(
            json!({
                "toolCallId": "x",
                "title": "Grep",
                "kind": "search",
                "rawInput": {"pattern": "foo", "path": "src"},
                "locations": [{"path": "src"}],
            }),
            None,
        )
        .expect("search");
        assert_eq!(
            json_of(&search),
            r#"{"toolCallId":"x","kind":"search","title":"Searched foo in src","data":{"toolCallId":"x","kind":"search","title":"Grep","rawInput":{"pattern":"foo","path":"src"},"locations":[{"path":"src"}]}}"#
        );
        let weird = make(
            json!({"toolCallId": "x", "name": "tool", "status": "weird"}),
            Some("completed"),
        )
        .expect("fallback status");
        assert_eq!(
            json_of(&weird),
            r#"{"toolCallId":"x","status":"completed","data":{"toolCallId":"x","name":"tool"}}"#
        );
    }

    #[test]
    fn image_content_is_sanitized() {
        let state = make(
            json!({
                "toolCallId": "tool-with-image",
                "title": "Generated image",
                "content": [{
                    "type": "content",
                    "content": {
                        "type": "image",
                        "data": "AAA",
                        "mimeType": "image/png",
                        "uri": "data:image/png;base64,AAA",
                    },
                }],
            }),
            None,
        )
        .expect("image");
        assert_eq!(
            json_of(&state),
            r#"{"toolCallId":"tool-with-image","title":"Generated image","data":{"toolCallId":"tool-with-image","title":"Generated image","content":[{"type":"content","content":{"type":"text","text":"[ACP image (image/png)]"}}]}}"#
        );
    }

    #[test]
    fn compaction_shaped_input_keeps_meta_before_raw_output() {
        let state = make(
            json!({
                "toolCallId": "acp-compaction:c1",
                "title": "Compact context",
                "kind": "think",
                "status": "inProgress",
                "rawOutput": "summary",
                "_meta": {"a": 1},
            }),
            None,
        )
        .expect("compaction");
        assert_eq!(
            json_of(&state),
            r#"{"toolCallId":"acp-compaction:c1","kind":"think","title":"Compact context","status":"inProgress","data":{"toolCallId":"acp-compaction:c1","kind":"think","title":"Compact context","meta":{"a":1},"rawOutput":"summary"}}"#
        );
    }

    #[test]
    fn raw_output_is_bounded_and_data_order_is_stable() {
        let long = "z".repeat(8001);
        let state = make(
            json!({
                "toolCallId": "x",
                "rawOutput": {"stdout": long},
                "content": [{"type": "content", "content": {"type": "text", "text": "  out  "}}],
                "locations": null,
                "_meta": "notrecord",
            }),
            None,
        )
        .expect("bounded");
        assert_eq!(state.detail.as_deref(), Some("out"));
        assert_eq!(state.title, None);
        assert_eq!(state.kind, None);
        assert_eq!(state.status, None);
        assert_eq!(state.command, None);
        let keys: Vec<&str> = state.data.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            vec!["toolCallId", "rawOutput", "content", "locations"]
        );
        let expected_stdout = format!("[Earlier output truncated]\n\n{}", "z".repeat(8000));
        assert_eq!(state.data["rawOutput"]["stdout"], json!(expected_stdout));
        assert_eq!(
            state.data["content"],
            json!([{"type": "content", "content": {"type": "text", "text": "  out  "}}])
        );
        assert_eq!(state.data["locations"], json!([]));
    }

    #[test]
    fn diff_content_sets_changed_files_presentation() {
        let state = make(
            json!({
                "toolCallId": "x",
                "kind": "edit",
                "title": "Edit file",
                "rawInput": {"file_path": "a.ts"},
                "content": [{"type": "diff", "path": "a.ts", "oldText": "a", "newText": "b"}],
            }),
            None,
        )
        .expect("diff");
        assert_eq!(
            json_of(&state),
            r#"{"toolCallId":"x","kind":"edit","title":"Changed files","detail":"a.ts","data":{"toolCallId":"x","kind":"edit","title":"Edit file","rawInput":{"file_path":"a.ts"},"content":[{"type":"diff","path":"a.ts","oldText":"a","newText":"b"}],"locations":[{"path":"a.ts"}]}}"#
        );
    }

    #[test]
    fn titleless_update_keeps_previous_title_and_kind() {
        let update = make(
            json!({
                "toolCallId": "x",
                "content": [{"type": "content", "content": {"type": "text", "text": "partial"}}],
            }),
            None,
        )
        .expect("update");
        assert_eq!(
            json_of(&update),
            r#"{"toolCallId":"x","detail":"partial","data":{"toolCallId":"x","content":[{"type":"content","content":{"type":"text","text":"partial"}}]}}"#
        );
        let previous = make(
            json!({"toolCallId": "x", "title": "Fetch", "kind": "fetch"}),
            None,
        )
        .expect("previous");
        assert_eq!(
            merged(Some(&previous), &update),
            r#"{"toolCallId":"x","kind":"fetch","title":"Searched files","detail":"partial","data":{"toolCallId":"x","kind":"fetch","title":"Fetch","content":[{"type":"content","content":{"type":"text","text":"partial"}}]}}"#
        );
    }

    #[test]
    fn status_round_trips() {
        for status in [
            AcpToolCallStatus::Pending,
            AcpToolCallStatus::InProgress,
            AcpToolCallStatus::RequiresAction,
            AcpToolCallStatus::Completed,
            AcpToolCallStatus::Failed,
        ] {
            assert_eq!(
                AcpToolCallStatus::from_str_value(status.as_str()),
                Some(status)
            );
        }
        assert_eq!(AcpToolCallStatus::from_str_value("other"), None);
    }
}
