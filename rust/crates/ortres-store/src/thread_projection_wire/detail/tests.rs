use pretty_assertions::assert_eq;

use super::*;
use crate::thread_projection_wire::TRUNCATION_MARKER;

/// `(name, item, detail)`, recorded from `projectTurnItemForDetail` in Node and written as
/// `OrchestrationV2GetTurnItemResult` encodes it, which gives an `undefined` field `null`.
const CASES: &[(&str, &str, &str)] = &[
    (
        "command",
        r#"{"id":"item","threadId":"t","status":"completed","type":"command_execution","input":"ls","output":"a"}"#,
        r#"{"id":"item","threadId":"t","status":"completed","type":"command_execution","input":"ls","output":"a"}"#,
    ),
    (
        "command_no_output",
        r#"{"id":"item","threadId":"t","status":"completed","type":"command_execution","input":"ls"}"#,
        r#"{"id":"item","threadId":"t","status":"completed","type":"command_execution","input":"ls","output":null}"#,
    ),
    (
        "dynamic_plain",
        r#"{"id":"item","threadId":"t","status":"completed","type":"dynamic_tool","toolName":"x","input":{"a":1},"output":{"b":[1,2]}}"#,
        r#"{"id":"item","threadId":"t","status":"completed","type":"dynamic_tool","toolName":"x","input":{"a":1},"output":{"b":[1,2]}}"#,
    ),
    (
        "dynamic_no_output",
        r#"{"id":"item","threadId":"t","status":"completed","type":"dynamic_tool","toolName":"x","input":null}"#,
        r#"{"id":"item","threadId":"t","status":"completed","type":"dynamic_tool","toolName":"x","input":null,"output":null}"#,
    ),
    (
        "dynamic_image",
        r#"{"id":"item","threadId":"t","status":"completed","type":"dynamic_tool","toolName":"x","input":{},"output":[{"type":"text","text":"hi"},{"type":"image","mimeType":"image/png","data":"iVBORw0KGgo="}]}"#,
        r#"{"id":"item","threadId":"t","status":"completed","type":"dynamic_tool","toolName":"x","input":{},"output":[{"type":"text","text":"hi"},{"type":"image","mimeType":"image/png"}]}"#,
    ),
    (
        "dynamic_app",
        r#"{"id":"item","threadId":"t","status":"completed","type":"dynamic_tool","toolName":"x","input":{},"output":{"t3McpApp":{"attachmentId":"a","server":"s","tool":"t","resourceUri":"ui://x","extra":1},"result":{"content":[{"type":"image","mimeType":"image/png","data":"iVBORw0KGgo="}]},"other":1}}"#,
        r#"{"id":"item","threadId":"t","status":"completed","type":"dynamic_tool","toolName":"x","input":{},"output":{"t3McpApp":{"attachmentId":"a","server":"s","tool":"t","resourceUri":"ui://x"},"result":{"content":[{"type":"image","mimeType":"image/png","data":"iVBORw0KGgo="}]}}}"#,
    ),
    (
        "dynamic_bad_app",
        r#"{"id":"item","threadId":"t","status":"completed","type":"dynamic_tool","toolName":"x","input":{},"output":{"t3McpApp":{"attachmentId":""},"result":{"ok":true}}}"#,
        r#"{"id":"item","threadId":"t","status":"completed","type":"dynamic_tool","toolName":"x","input":{},"output":{"t3McpApp":{"attachmentId":""},"result":{"ok":true}}}"#,
    ),
    (
        "dynamic_result",
        r#"{"id":"item","threadId":"t","status":"completed","type":"dynamic_tool","toolName":"x","input":{},"output":{"result":{"content":[{"type":"image","mimeType":"image/png","data":"iVBORw0KGgo="}]}}}"#,
        r#"{"id":"item","threadId":"t","status":"completed","type":"dynamic_tool","toolName":"x","input":{},"output":{"result":{"content":[{"type":"image","mimeType":"image/png","data":"iVBORw0KGgo="}]}}}"#,
    ),
    (
        "subagent",
        r#"{"id":"item","threadId":"t","status":"completed","type":"subagent","prompt":"p","progress":"g","result":null}"#,
        r#"{"id":"item","threadId":"t","status":"completed","type":"subagent","prompt":"p","progress":"g","result":null}"#,
    ),
    (
        "subagent_result",
        r#"{"id":"item","threadId":"t","status":"completed","type":"subagent","prompt":"p","result":"done"}"#,
        r#"{"id":"item","threadId":"t","status":"completed","type":"subagent","prompt":"p","progress":null,"result":"done"}"#,
    ),
    (
        "file_diff",
        r#"{"id":"item","threadId":"t","status":"completed","type":"file_change","fileName":"a","diffStr":"+a","oldStr":"o","newStr":"n"}"#,
        r#"{"id":"item","threadId":"t","status":"completed","type":"file_change","fileName":"a","diffStr":"+a"}"#,
    ),
    (
        "file_old_new",
        r#"{"id":"item","threadId":"t","status":"completed","type":"file_change","fileName":"a","diffStr":"  ","oldStr":"o","newStr":"n"}"#,
        r#"{"id":"item","threadId":"t","status":"completed","type":"file_change","fileName":"a","diffStr":"  ","oldStr":"o","newStr":"n"}"#,
    ),
    (
        "file_only_new",
        r#"{"id":"item","threadId":"t","status":"completed","type":"file_change","fileName":"a","newStr":"n"}"#,
        r#"{"id":"item","threadId":"t","status":"completed","type":"file_change","fileName":"a","newStr":"n"}"#,
    ),
    (
        "file_stripped",
        r#"{"id":"item","threadId":"t","status":"failed","type":"file_change","fileName":"a"}"#,
        r#"{"id":"item","threadId":"t","status":"failed","type":"file_change","fileName":"a"}"#,
    ),
    (
        "handoff",
        r#"{"id":"item","threadId":"t","status":"completed","type":"handoff","summary":"s","other":1}"#,
        r#"{"id":"item","threadId":"t","status":"completed","type":"handoff","other":1}"#,
    ),
    (
        "message",
        r#"{"id":"item","threadId":"t","status":"completed","type":"assistant_message","text":"xxxxxxxxxx","streaming":false}"#,
        r#"{"id":"item","threadId":"t","status":"completed","type":"assistant_message","text":"xxxxxxxxxx","streaming":false}"#,
    ),
];

#[test]
fn gives_an_expanded_row_the_detail_node_gives_it() {
    for (name, item, detail) in CASES {
        let item = serde_json::from_str(item).unwrap();
        let projected = project_turn_item_for_detail(item).to_string();
        assert_eq!(&projected, detail, "{name}");
    }
}

fn is_cut(value: &Value, head: &str) -> bool {
    let text = value.as_str().unwrap();
    text.len() == MAX_ON_DEMAND_BYTES && text.starts_with(head) && text.ends_with(TRUNCATION_MARKER)
}

#[test]
fn cuts_each_large_text_at_the_on_demand_limit() {
    let big = "x".repeat(300 * 1024);
    let command = project_turn_item_for_detail(json!({
        "type": "command_execution", "input": big, "output": big,
    }));
    assert!(is_cut(&command["input"], "xxx"));
    assert!(is_cut(&command["output"], "xxx"));

    let subagent = project_turn_item_for_detail(json!({
        "type": "subagent", "prompt": big, "progress": big, "result": big,
    }));
    for key in ["prompt", "progress", "result"] {
        assert!(is_cut(&subagent[key], "xxx"), "{key}");
    }

    let edit = project_turn_item_for_detail(json!({ "type": "file_change", "newStr": big }));
    assert!(is_cut(&edit["newStr"], "xxx"));
}

#[test]
fn keeps_image_markers_of_a_result_too_large_to_send() {
    let big = "x".repeat(300 * 1024);
    let image = json!({ "type": "image", "mimeType": "image/png", "data": "iVBORw0KGgo=" });
    let marker = json!({ "type": "image", "mimeType": "image/png" });
    let blocks = json!([{ "type": "text", "text": big }, image]);
    let detail = project_turn_item_for_detail(json!({
        "type": "dynamic_tool", "toolName": "x", "input": { "a": big }, "output": blocks,
    }));
    assert!(is_cut(&detail["input"], r#"{"a":"xxx"#));
    assert!(is_cut(
        &detail["output"][0]["text"],
        r#"[{"type":"text","text":"xxx"#
    ));
    assert_eq!(detail["output"][1], marker);

    let app = json!({ "attachmentId": "a", "server": "s", "tool": "t", "resourceUri": "ui://x" });
    let detail = project_turn_item_for_detail(json!({
        "type": "dynamic_tool", "toolName": "x", "input": big,
        "output": { "t3McpApp": app, "result": { "content": blocks } },
    }));
    assert!(is_cut(&detail["input"], "xxx"));
    assert_eq!(detail["output"]["t3McpApp"], app);
    let result = &detail["output"]["result"];
    assert!(is_cut(
        &result[0]["text"],
        r#"{"content":[{"type":"text","text":"xxx"#
    ));
    assert_eq!(result[1], marker);
}
