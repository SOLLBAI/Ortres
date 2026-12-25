#![allow(dead_code)]

//! Port of the `packages/provider-pi/src/server/adapter.ts` tool-output
//! bounding group (lines 224–327: `contentText`,
//! `MAX_STRUCTURED_TOOL_OUTPUT_BYTES`, `isBoundedStructuredToolValue`,
//! `piToolOutput`) plus the shared `readToolOutputImage` reader
//! (`packages/shared/src/toolOutput.ts` lines 350–362) it depends on.
//! Slice 6 of #1432 (C8). The rest of `adapter.ts` (4666 lines) is left for
//! following sub-slices. Record accessors reuse the slice-3 RPC helpers.

use serde_json::{Map, Value};

use crate::server_rpc::{pi_record_field, pi_record_string};

/// `PROVIDER_SEND_TURN_SUPPORTED_IMAGE_MIME_TYPES` (`chatAttachment.ts`
/// lines 18–23): raster types only, so agent SVG/HTML cannot be served inline.
pub const PROVIDER_SEND_TURN_SUPPORTED_IMAGE_MIME_TYPES: &[&str] =
    &["image/gif", "image/jpeg", "image/png", "image/webp"];

/// `isProviderSendTurnSupportedImageMimeType` (`chatAttachment.ts` lines 28–30).
pub fn is_provider_send_turn_supported_image_mime_type(mime_type: &str) -> bool {
    let lowered = mime_type.to_lowercase();
    PROVIDER_SEND_TURN_SUPPORTED_IMAGE_MIME_TYPES.contains(&lowered.as_str())
}

/// `ToolOutputImage` (`toolOutput.ts`): `{mimeType, data?}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolOutputImage {
    pub mime_type: String,
    pub data: Option<String>,
}

/// `readToolOutputImage` (`toolOutput.ts` lines 351–362): raster types only.
pub fn read_tool_output_image(block: &Value) -> Option<ToolOutputImage> {
    let object = block.as_object()?;
    if object.get("type").and_then(Value::as_str) != Some("image") {
        return None;
    }
    let source = object.get("source").filter(|value| value.is_object());
    if let Some(source) = source
        && source.get("type").and_then(Value::as_str) != Some("base64")
    {
        return None;
    }
    let mime_type = match source {
        Some(source) => source.get("media_type").and_then(Value::as_str),
        None => object.get("mimeType").and_then(Value::as_str),
    }?;
    if !is_provider_send_turn_supported_image_mime_type(mime_type) {
        return None;
    }
    let data = match source {
        Some(source) => source.get("data").and_then(Value::as_str),
        None => object.get("data").and_then(Value::as_str),
    };
    Some(ToolOutputImage {
        mime_type: mime_type.to_lowercase(),
        data: data.map(str::to_string),
    })
}

/// `contentText` (adapter.ts lines 224–234).
pub fn content_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .map(|block| {
                if pi_record_string(block, "type") == Some("text") {
                    pi_record_string(block, "text").unwrap_or("")
                } else {
                    ""
                }
            })
            .collect(),
        _ => String::new(),
    }
}

/// `MAX_STRUCTURED_TOOL_OUTPUT_BYTES` (line 236).
pub const MAX_STRUCTURED_TOOL_OUTPUT_BYTES: i64 = 64 * 1024;
const MAX_STRUCTURED_TOOL_NODES: i64 = 4_096;
const MAX_STRUCTURED_TOOL_DEPTH: u32 = 32;

fn json_stringified_len(value: &Value) -> i64 {
    // Buffer.byteLength(JSON.stringify(entry) ?? "null", "utf8").
    match serde_json::to_string(value) {
        Ok(text) => text.len() as i64,
        Err(_) => 4, // "null"
    }
}

/// `isBoundedStructuredToolValue` (lines 238–262) with the
/// `Buffer.byteLength(JSON.stringify(...))` costs ported exactly.
pub fn is_bounded_structured_tool_value(value: &Value) -> bool {
    fn visit(entry: &Value, depth: u32, bytes: &mut i64, nodes: &mut i64) -> bool {
        if depth > MAX_STRUCTURED_TOOL_DEPTH {
            return false;
        }
        *nodes -= 1;
        if *nodes < 0 || *bytes < 0 {
            return false;
        }
        match entry {
            Value::Array(items) => {
                *bytes -= 2 + items.len() as i64;
                items
                    .iter()
                    .all(|item| visit(item, depth + 1, bytes, nodes))
            }
            Value::Object(object) => {
                *bytes -= 2;
                for (key, child) in object {
                    if key.chars().count() as i64 > *bytes {
                        return false;
                    }
                    *bytes -= json_stringified_len(&Value::String(key.clone())) + 2;
                    if !visit(child, depth + 1, bytes, nodes) {
                        return false;
                    }
                }
                *bytes >= 0
            }
            Value::String(text) => {
                if text.chars().count() as i64 > *bytes {
                    return false;
                }
                *bytes -= json_stringified_len(entry);
                *bytes >= 0
            }
            _ => {
                *bytes -= json_stringified_len(entry);
                *bytes >= 0
            }
        }
    }
    let mut bytes = MAX_STRUCTURED_TOOL_OUTPUT_BYTES;
    let mut nodes = MAX_STRUCTURED_TOOL_NODES;
    visit(value, 0, &mut bytes, &mut nodes)
}

/// `structured_omitted` text block appended when bounding fails (line 310).
const STRUCTURED_OMITTED_TEXT: &str =
    "Structured output omitted because it exceeds the stored result limit.";

fn is_object(value: &Value) -> bool {
    value.is_object()
}

/// `piToolOutput` (lines 264–327).
pub fn pi_tool_output(result: &Value, tool_name: &str) -> Option<Value> {
    let raw_content = pi_record_field(result, "content");
    let content: Vec<Value> = match raw_content {
        Some(Value::Array(blocks)) => blocks.clone(),
        Some(Value::String(text)) => vec![serde_json::json!({"type": "text", "text": text})],
        _ => Vec::new(),
    };
    let mut structured = pi_record_field(result, "structuredContent").cloned();
    let details = pi_record_field(result, "details");
    let has_server = details
        .and_then(|value| pi_record_string(value, "server"))
        .is_some();
    let has_tool = details
        .and_then(|value| pi_record_string(value, "tool"))
        .is_some();
    let structured_content_is_array = structured
        .as_ref()
        .and_then(|value| pi_record_field(value, "content"))
        .map(Value::is_array)
        .unwrap_or(false);
    let is_mcp_result =
        tool_name.starts_with("mcp__") && has_server && has_tool && structured_content_is_array;
    if is_mcp_result {
        // `structured = recordField(structured, "structuredContent")` — absent inner field clears it.
        structured = structured
            .as_ref()
            .and_then(|value| pi_record_field(value, "structuredContent"))
            .cloned();
    }
    if let Some(Value::String(text)) = &structured
        && *text == content_text(&Value::Array(content.clone()))
    {
        structured = None;
    }
    // Native read mirrors image/note in structured output; drop only that mirror, retaining extension metadata.
    if tool_name == "read"
        && let Some(structured_value) = &structured
        && is_object(structured_value)
    {
        let image = read_tool_output_image(structured_value);
        let note = content
            .iter()
            .find(|block| pi_record_string(block, "type") == Some("text"))
            .and_then(|block| pi_record_string(block, "text"))
            .unwrap_or("")
            .to_string();
        let only_image_keys = structured_value
            .as_object()
            .map(|object| {
                object
                    .keys()
                    .all(|key| ["type", "data", "mimeType", "note"].contains(&key.as_str()))
            })
            .unwrap_or(false);
        let note_matches = pi_record_string(structured_value, "note") == Some(note.as_str());
        if let Some(image) = &image
            && only_image_keys
            && note_matches
            && content.iter().any(|block| {
                read_tool_output_image(block).as_ref()
                    == Some(&ToolOutputImage {
                        mime_type: image.mime_type.clone(),
                        data: image.data.clone(),
                    })
            })
        {
            structured = None;
        }
    }
    if let Some(structured_value) = &structured
        && !is_bounded_structured_tool_value(structured_value)
    {
        let mut omitted_content = content.clone();
        omitted_content.push(serde_json::json!({
            "type": "text",
            "text": STRUCTURED_OMITTED_TEXT,
        }));
        let mut envelope = Map::new();
        envelope.insert("content".to_string(), Value::Array(omitted_content));
        return Some(Value::Object(envelope));
    }
    let all_text_blocks = content
        .iter()
        .all(|block| pi_record_string(block, "type") == Some("text"));
    if !is_mcp_result && structured.is_none() && all_text_blocks {
        let text = content_text(&Value::Array(content));
        return if text.is_empty() {
            None
        } else {
            Some(Value::String(text))
        };
    }
    let mut envelope = Map::new();
    envelope.insert("content".to_string(), Value::Array(content));
    if let Some(structured_value) = structured {
        envelope.insert("structuredContent".to_string(), structured_value);
    }
    Some(Value::Object(envelope))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn image_block() -> Value {
        json!({"type": "image", "mimeType": "image/png", "data": "AAAA"})
    }

    // TS: "keeps native and MCP images available..." read-mirror cases
    // (adapter.test.ts lines 3595-3646, piToolOutput level).
    #[test]
    fn native_read_mirror_is_dropped() {
        let note = "Read image file [image/png]";
        let image = image_block();
        let content = json!([{"type": "text", "text": note}, image]);
        let result = json!({
            "content": content,
            "structuredContent": {"type": "image", "mimeType": "image/png", "data": "AAAA", "note": note},
        });
        assert_eq!(
            pi_tool_output(&result, "read"),
            Some(json!({"content": content}))
        );
    }

    #[test]
    fn a_read_result_without_a_note_keeps_its_structured_content() {
        let content = json!([image_block()]);
        let structured = json!({"type": "image", "data": "AAAA", "mimeType": "image/png"});
        let result = json!({"content": content, "structuredContent": structured});
        assert_eq!(
            pi_tool_output(&result, "read"),
            Some(json!({"content": content, "structuredContent": structured}))
        );
    }

    #[test]
    fn distinct_read_metadata_is_retained() {
        let note = "Read image file [image/png]";
        let image = image_block();
        let content = json!([{"type": "text", "text": note}, image]);
        for structured in [
            json!({"type": "image", "data": "AAAA", "mimeType": "image/png", "note": note, "width": 1200}),
            json!({"type": "image", "data": "AAAA", "mimeType": "image/png", "note": "A distinct note"}),
            json!({"type": "image", "data": "AQID", "mimeType": "image/png", "note": note}),
        ] {
            let result = json!({"content": content, "structuredContent": structured});
            assert_eq!(
                pi_tool_output(&result, "read"),
                Some(json!({"content": content, "structuredContent": structured}))
            );
        }
    }

    #[test]
    fn typed_and_mcp_structured_results_pass_through() {
        let content = json!([{"type": "text", "text": "hi"}, image_block()]);
        let structured = json!({"count": 2, "ready": true, "paths": ["one.png", "two.png"]});
        let result = json!({"content": content, "structuredContent": structured});
        assert_eq!(
            pi_tool_output(&result, "image_generate"),
            Some(json!({"content": content, "structuredContent": structured}))
        );

        let script_result =
            json!({"content": content, "structuredContent": {"threadId": "child-thread"}});
        let mcp_result = json!({
            "content": content,
            "structuredContent": script_result,
            "details": {"server": "t3-code", "tool": "preview_snapshot"},
        });
        assert_eq!(
            pi_tool_output(&mcp_result, "mcp__t3-code__preview_snapshot"),
            Some(json!({"content": content, "structuredContent": {"threadId": "child-thread"}}))
        );

        let array_result = json!({
            "content": [],
            "structuredContent": [false, 2, null, {"ready": true}],
        });
        assert_eq!(
            pi_tool_output(&array_result, "structured_tool"),
            Some(json!({"content": [], "structuredContent": [false, 2, null, {"ready": true}]}))
        );
    }

    #[test]
    fn mcp_domain_content_unwrap_only_for_mcp_tools() {
        let content = json!([{"type": "text", "text": "x"}]);
        let result = json!({
            "content": content,
            "structuredContent": {"content": ["domain content"], "ready": true},
        });
        // Not an MCP result (no details): structured kept as-is.
        assert_eq!(
            pi_tool_output(&result, "mcp__custom__extension"),
            Some(
                json!({"content": content, "structuredContent": {"content": ["domain content"], "ready": true}})
            )
        );
    }

    #[test]
    fn mcp_nested_content_without_structured_content_keeps_envelope() {
        let result = json!({
            "content": [{"type": "text", "text": "first"}, {"type": "text", "text": "second"}],
            "structuredContent": {"content": [{"type": "text", "text": "first"}, {"type": "text", "text": "second"}]},
            "details": {"server": "t3-code", "tool": "preview_snapshot"},
        });
        // MCP results unwrap only structuredContent, so the missing inner field clears structured
        // and the content envelope is kept instead of collapsing to text.
        assert_eq!(
            pi_tool_output(&result, "mcp__t3-code__preview_snapshot"),
            Some(json!({
                "content": [
                    {"type": "text", "text": "first"},
                    {"type": "text", "text": "second"}
                ]
            }))
        );
    }

    // TS: "bounds structured values" (adapter.test.ts lines 3704-3758).
    #[test]
    fn bounds_structured_values() {
        let text = "payload";
        let content = json!([{"type": "text", "text": text}]);

        // Identical string structured content collapses to plain text.
        let identical = json!({"content": content, "structuredContent": text});
        assert_eq!(pi_tool_output(&identical, "read"), Some(json!(text)));

        // Oversized string, node-count, and depth cases are omitted with the note.
        let oversized = json!({
            "content": content,
            "structuredContent": {"oversized": "x".repeat(128 * 1024)},
        });
        let many_nodes = json!({
            "content": content,
            "structuredContent": (0..10_000).map(|_| json!(1)).collect::<Vec<_>>(),
        });
        let mut nested = Value::Null;
        for _ in 0..40 {
            nested = json!({"nested": nested});
        }
        let deep = json!({"content": content, "structuredContent": nested});
        for result in [oversized, many_nodes, deep] {
            let output = pi_tool_output(&result, "read").expect("output");
            let object = output.as_object().expect("envelope");
            assert_eq!(object.len(), 1, "only content survives: {output}");
            let blocks = object["content"].as_array().expect("blocks");
            let last = blocks.last().expect("last block");
            assert_eq!(
                last["text"],
                json!("Structured output omitted because it exceeds the stored result limit.")
            );
            assert_eq!(blocks.len(), 2);
            assert_eq!(blocks[0], content[0]);
        }

        // Small distinct metadata is retained.
        let small = json!({
            "content": content,
            "structuredContent": {"path": "read.ts", "ready": true},
        });
        assert_eq!(
            pi_tool_output(&small, "read"),
            Some(
                json!({"content": content, "structuredContent": {"path": "read.ts", "ready": true}})
            )
        );
    }

    // TS: contentText joins only text blocks (adapter.ts lines 224-234).
    #[test]
    fn content_text_joins_text_blocks_only() {
        assert_eq!(content_text(&json!("plain")), "plain");
        assert_eq!(content_text(&json!(42)), "");
        assert_eq!(
            content_text(&json!([
                {"type": "text", "text": "a"},
                {"type": "image", "data": "x"},
                {"type": "text", "text": "b"},
            ])),
            "ab"
        );
    }

    // TS: readToolOutputImage raster-only + source/base64 forms.
    #[test]
    fn read_tool_output_image_raster_only() {
        assert_eq!(
            read_tool_output_image(&image_block()),
            Some(ToolOutputImage {
                mime_type: "image/png".to_string(),
                data: Some("AAAA".to_string()),
            })
        );
        assert_eq!(
            read_tool_output_image(&json!({
                "type": "image",
                "source": {"type": "base64", "media_type": "image/JPEG", "data": "zz"},
            })),
            Some(ToolOutputImage {
                mime_type: "image/jpeg".to_string(),
                data: Some("zz".to_string()),
            })
        );
        assert_eq!(
            read_tool_output_image(
                &json!({"type": "image", "mimeType": "image/svg+xml", "data": "x"})
            ),
            None
        );
        assert_eq!(
            read_tool_output_image(&json!({
                "type": "image",
                "source": {"type": "url", "media_type": "image/png", "data": "x"},
            })),
            None
        );
        assert_eq!(
            read_tool_output_image(&json!({"type": "text", "text": "x"})),
            None
        );
        assert!(is_provider_send_turn_supported_image_mime_type("IMAGE/PNG"));
        assert!(!is_provider_send_turn_supported_image_mime_type(
            "image/svg+xml"
        ));
    }

    // TS: bare-string content becomes a text block; empty text-only drops to None.
    #[test]
    fn bare_string_content_and_empty_text() {
        let bare = json!({"content": "hello"});
        assert_eq!(pi_tool_output(&bare, "read"), Some(json!("hello")));
        let empty = json!({"content": []});
        assert_eq!(pi_tool_output(&empty, "read"), None);
        let missing = json!({});
        assert_eq!(pi_tool_output(&missing, "read"), None);
    }
}
