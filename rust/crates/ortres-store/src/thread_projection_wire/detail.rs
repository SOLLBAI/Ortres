//! `projectTurnItemForDetail`: one turn item, as an expanded row asks for it.

use ortres_provider::tool_output::{omit_tool_output_image_data, tool_output_images};
use serde_json::{Map, Value, json};

use super::{
    COMMAND_EXECUTION_FIELDS, DYNAMIC_TOOL_FIELDS, FILE_CHANGE_FIELDS, MAX_ON_DEMAND_BYTES,
    SUBAGENT_FIELDS, bound_dynamic_value, js_trim, set_field, truncate_detail,
};
use crate::tool_output_attachments::{MCP_APP_OUTPUT_KEY, read_mcp_app_reference};

/// `boundDynamicValue(value)`.
fn bounded(value: &Value) -> Value {
    bound_dynamic_value(value)
        .unwrap_or_else(|| Value::String("Unserializable tool value".to_owned()))
}

/// `boundToolResult`: preserve ordered image markers in truncated output so clients can load images
/// by index.
fn bound_tool_result(output: &Value) -> Value {
    let omitted = omit_tool_output_image_data(output);
    let bounded = bounded(&omitted);
    if !bounded.is_string() || omitted.is_string() {
        return bounded;
    }
    let images = tool_output_images(&omitted);
    if images.is_empty() {
        return bounded;
    }
    let markers = images
        .into_iter()
        .map(|image| json!({ "type": "image", "mimeType": image.mime_type }));
    std::iter::once(json!({ "type": "text", "text": bounded }))
        .chain(markers)
        .collect()
}

/// `boundToolOutput`.
fn bound_tool_output(output: &Value) -> Value {
    let app = output.get("result").and_then(|result| {
        Some((
            read_mcp_app_reference(output.get(MCP_APP_OUTPUT_KEY))?,
            result,
        ))
    });
    let Some((app, result)) = app else {
        return bound_tool_result(output);
    };
    // The app receives this result, so its image data stays unless it is too large to send.
    let fits = bounded(result) == *result;
    json!({
        MCP_APP_OUTPUT_KEY: app,
        "result": if fits { result.clone() } else { bound_tool_result(result) },
    })
}

fn on_demand(text: &str) -> Value {
    Value::String(truncate_detail(text, MAX_ON_DEMAND_BYTES))
}

/// A text field, or the `null` that the schema writes for `undefined`.
fn on_demand_or_null(object: &Map<String, Value>, key: &str) -> Value {
    object
        .get(key)
        .and_then(Value::as_str)
        .map_or(Value::Null, on_demand)
}

/// `projectTurnItemForDetail(item)`, encoded.
pub fn project_turn_item_for_detail(item: Value) -> Value {
    let Value::Object(mut object) = item else {
        return item;
    };
    match object.get("type").and_then(Value::as_str) {
        Some("command_execution") => {
            let output = on_demand_or_null(&object, "output");
            let input = on_demand(object.get("input").and_then(Value::as_str).unwrap_or(""));
            set_field(&mut object, "input", input, COMMAND_EXECUTION_FIELDS);
            set_field(&mut object, "output", output, COMMAND_EXECUTION_FIELDS);
        }
        Some("dynamic_tool") => {
            let output = object.get("output").map_or(Value::Null, bound_tool_output);
            let input = object.get("input").map_or(Value::Null, bounded);
            set_field(&mut object, "input", input, DYNAMIC_TOOL_FIELDS);
            set_field(&mut object, "output", output, DYNAMIC_TOOL_FIELDS);
        }
        Some("subagent") => {
            let progress = on_demand_or_null(&object, "progress");
            let result = on_demand_or_null(&object, "result");
            let prompt = on_demand(object.get("prompt").and_then(Value::as_str).unwrap_or(""));
            set_field(&mut object, "prompt", prompt, SUBAGENT_FIELDS);
            set_field(&mut object, "progress", progress, SUBAGENT_FIELDS);
            set_field(&mut object, "result", result, SUBAGENT_FIELDS);
        }
        Some("file_change") => {
            let mut take = |key: &str| match object.shift_remove(key) {
                Some(Value::String(text)) => Some(text),
                _ => None,
            };
            let (diff, old, new) = (take("diffStr"), take("oldStr"), take("newStr"));
            let has_diff = diff.as_ref().is_some_and(|diff| !js_trim(diff).is_empty());
            let texts = [
                ("diffStr", diff),
                ("oldStr", old.filter(|_| !has_diff)),
                ("newStr", new.filter(|_| !has_diff)),
            ];
            for (key, text) in texts {
                if let Some(text) = text {
                    set_field(&mut object, key, on_demand(&text), FILE_CHANGE_FIELDS);
                }
            }
        }
        Some("handoff") => {
            object.shift_remove("summary");
        }
        _ => {}
    }
    Value::Object(object)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests;
