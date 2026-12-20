#![allow(dead_code)]

use std::collections::HashSet;

use ortres_provider::tool_output::{
    MAX_TOOL_OUTPUT_IMAGE_BASE64_LENGTH, MAX_TOOL_OUTPUT_IMAGES, read_tool_output_image,
};
use serde_json::{Map, Value};

const IMAGE_MIME_KEYS: [&str; 4] = ["mimeType", "mime_type", "media_type", "type"];
const IMAGE_BODY_KEYS: [&str; 3] = ["data", "blob", "base64"];
const MAX_DEPTH: usize = 32;
const MIN_BODY_LENGTH: usize = 64;
const BASE64_BODY: &str = r"^[A-Za-z0-9+/_-]+={0,2}$";

type UnknownRecord = Map<String, Value>;

fn has_image_mime(record: &UnknownRecord) -> bool {
    IMAGE_MIME_KEYS.iter().any(|key| {
        record
            .get(*key)
            .and_then(Value::as_str)
            .is_some_and(|mime| mime.to_ascii_lowercase().starts_with("image/"))
    })
}

fn is_image_body(record: &UnknownRecord, key: Option<&str>) -> bool {
    if record.get("type").and_then(Value::as_str) == Some("image") || key == Some("image") {
        return true;
    }
    if !has_image_mime(record) {
        return false;
    }
    match record.get("type") {
        None => true,
        Some(Value::String(kind)) => {
            kind == "base64" || kind.to_ascii_lowercase().starts_with("image/")
        }
        Some(_) => false,
    }
}

fn is_base64_body(value: &Value) -> bool {
    let Some(text) = value.as_str() else {
        return false;
    };
    if text.encode_utf16().count() < MIN_BODY_LENGTH {
        return false;
    }
    let bytes = text.as_bytes();
    let mut end = bytes.len();
    let mut padding = 0usize;
    while end > 0 && bytes[end - 1] == b'=' && padding < 3 {
        end -= 1;
        padding += 1;
    }
    if padding > 2 || end == 0 {
        return false;
    }
    bytes[..end]
        .iter()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'_' | b'-'))
        && bytes[end..].iter().all(|byte| *byte == b'=')
}

fn base64_decoded_length(encoded: &str) -> usize {
    let bytes = encoded.as_bytes();
    let mut length = bytes.len();
    while length > 0 && bytes[length - 1] == b'=' {
        length -= 1;
    }
    (length * 3) / 4
}

struct StripContext<'a> {
    output: &'a Value,
    served: HashSet<usize>,
    served_computed: bool,
}

impl<'a> StripContext<'a> {
    fn new(output: &'a Value) -> Self {
        Self {
            output,
            served: HashSet::new(),
            served_computed: false,
        }
    }

    fn ensure_served(&mut self) {
        if self.served_computed {
            return;
        }
        self.served = served_block_ptrs(self.output);
        self.served_computed = true;
    }
}

fn served_block_ptrs(output: &Value) -> HashSet<usize> {
    let blocks: Vec<&Value> = match output {
        Value::Array(items) => items.iter().collect(),
        Value::Object(object) => match object.get("content") {
            Some(Value::Array(items)) => items.iter().collect(),
            _ => vec![output],
        },
        _ => vec![output],
    };
    let mut served = HashSet::new();
    let mut count = 0usize;
    for block in blocks {
        if read_tool_output_image(block).is_none() {
            continue;
        }
        served.insert(block as *const Value as usize);
        count += 1;
        if count == MAX_TOOL_OUTPUT_IMAGES {
            break;
        }
    }
    served
}

fn is_served(context: &mut StripContext, record: &Value) -> bool {
    context.ensure_served();
    if !context.served.contains(&(record as *const Value as usize)) {
        return false;
    }
    let Some(image) = read_tool_output_image(record) else {
        return false;
    };
    match image.data {
        None => true,
        Some(data) => data.encode_utf16().count() <= MAX_TOOL_OUTPUT_IMAGE_BASE64_LENGTH,
    }
}

fn strip(value: &Value, key: Option<&str>, context: &mut StripContext, depth: usize) -> Value {
    if depth > MAX_DEPTH {
        return value.clone();
    }
    match value {
        Value::Array(items) => {
            let mut next: Option<Vec<Value>> = None;
            for (index, entry) in items.iter().enumerate() {
                let stripped = strip(entry, None, context, depth + 1);
                if &stripped != entry {
                    let target = next.get_or_insert_with(|| items.clone());
                    if let Some(slot) = target.get_mut(index) {
                        *slot = stripped;
                    }
                }
            }
            match next {
                Some(items) => Value::Array(items),
                None => value.clone(),
            }
        }
        Value::Object(record) => {
            if record.get("type").and_then(Value::as_str) == Some("image")
                && is_served(context, value)
            {
                return value.clone();
            }
            let image_body = is_image_body(record, key);
            let mut next: Option<UnknownRecord> = None;
            let mut removed_body: Option<String> = None;
            for (entry_key, entry) in record {
                if image_body
                    && IMAGE_BODY_KEYS.contains(&entry_key.as_str())
                    && is_base64_body(entry)
                {
                    if let Some(body) = entry.as_str() {
                        removed_body = Some(body.to_owned());
                    }
                    let target = next.get_or_insert_with(|| record.clone());
                    target.remove(entry_key);
                    continue;
                }
                let stripped = strip(entry, Some(entry_key), context, depth + 1);
                if &stripped != entry {
                    let target = next.get_or_insert_with(|| record.clone());
                    target.insert(entry_key.clone(), stripped);
                }
            }
            if let (Some(target), Some(body)) = (next.as_mut(), removed_body.as_deref()) {
                target.insert(
                    "sizeBytes".to_owned(),
                    Value::from(base64_decoded_length(body) as u64),
                );
            }
            match next {
                Some(map) => Value::Object(map),
                None => value.clone(),
            }
        }
        _ => value.clone(),
    }
}

/// Image bytes are stored twice; retain only size-limited toolOutputImageBlocks that are served.
/// Read-file previews use viewedImagePath, and context handoffs skip tools.
pub fn strip_unserved_tool_output_image_bytes(item: &Value) -> Value {
    let Some(object) = item.as_object() else {
        return item.clone();
    };
    if object.get("type").and_then(Value::as_str) != Some("dynamic_tool") {
        return item.clone();
    }
    let Some(output) = object.get("output") else {
        return item.clone();
    };
    if !output.is_object() && !output.is_array() {
        return item.clone();
    }
    let mut context = StripContext::new(output);
    let stripped = strip(output, None, &mut context, 0);
    if &stripped == output {
        return item.clone();
    }
    let mut next = object.clone();
    next.insert("output".to_owned(), stripped);
    Value::Object(next)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use ortres_provider::tool_output::{ToolOutputImage, tool_output_images};
    use serde_json::json;

    use super::*;

    const PNG_BYTES: usize = 3_000;

    fn base64_encode(bytes: &[u8]) -> String {
        const ALPHABET: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
        for chunk in bytes.chunks(3) {
            let first = chunk[0];
            let second = chunk.get(1).copied().unwrap_or(0);
            let third = chunk.get(2).copied().unwrap_or(0);
            out.push(char::from(ALPHABET[usize::from(first >> 2)]));
            out.push(char::from(
                ALPHABET[usize::from(((first & 0x03) << 4) | (second >> 4))],
            ));
            if chunk.len() > 1 {
                out.push(char::from(
                    ALPHABET[usize::from(((second & 0x0f) << 2) | (third >> 6))],
                ));
            } else {
                out.push('=');
            }
            if chunk.len() > 2 {
                out.push(char::from(ALPHABET[usize::from(third & 0x3f)]));
            } else {
                out.push('=');
            }
        }
        out
    }

    fn png_base64() -> String {
        base64_encode(&vec![7u8; PNG_BYTES])
    }

    fn padded_base64() -> String {
        base64_encode(&vec![9u8; PNG_BYTES + 1])
    }

    fn tool_item(output: Value) -> Value {
        tool_item_named(output, "Read")
    }

    fn tool_item_named(output: Value, tool_name: &str) -> Value {
        json!({
            "type": "dynamic_tool",
            "toolName": tool_name,
            "input": {"file_path": "/tmp/shot.png"},
            "output": output,
        })
    }

    fn output_of(item: &Value) -> &Value {
        item.get("output").unwrap()
    }

    #[test]
    fn replaces_the_base64_of_claudes_structured_read_result_with_its_measured_size() {
        let png_base64 = png_base64();
        let item = tool_item(json!({
            "type": "image",
            "file": {
                "base64": png_base64,
                "type": "image/png",
                "originalSize": PNG_BYTES,
                "dimensions": {"originalWidth": 180, "originalHeight": 180},
            },
        }));
        assert_eq!(
            output_of(&strip_unserved_tool_output_image_bytes(&item)),
            &json!({
                "type": "image",
                "file": {
                    "type": "image/png",
                    "originalSize": PNG_BYTES,
                    "dimensions": {"originalWidth": 180, "originalHeight": 180},
                    "sizeBytes": PNG_BYTES,
                },
            })
        );
    }

    #[test]
    fn strips_acp_image_shapes() {
        let png_base64 = png_base64();
        let padded_base64 = padded_base64();
        let item = tool_item(json!({
            "rawOutput": {
                "type": "ReadFile",
                "ImageContent": {"data": png_base64, "mime_type": "image/png"},
            },
            "failed": {
                "error": "partial result",
                "result": [{
                    "type": "image",
                    "data": padded_base64,
                    "mimeType": "image/png",
                }],
            },
        }));
        assert_eq!(
            output_of(&strip_unserved_tool_output_image_bytes(&item)),
            &json!({
                "rawOutput": {
                    "type": "ReadFile",
                    "ImageContent": {"mime_type": "image/png", "sizeBytes": PNG_BYTES},
                },
                "failed": {
                    "error": "partial result",
                    "result": [{
                        "type": "image",
                        "mimeType": "image/png",
                        "sizeBytes": PNG_BYTES + 1,
                    }],
                },
            })
        );
    }

    #[test]
    fn strips_a_cursor_image_part_that_names_no_mime_type() {
        let item = tool_item(json!({
            "content": [
                {"text": {"text": "captured"}},
                {"image": {"data": png_base64()}},
            ],
        }));
        assert_eq!(
            output_of(&strip_unserved_tool_output_image_bytes(&item)),
            &json!({
                "content": [
                    {"text": {"text": "captured"}},
                    {"image": {"sizeBytes": PNG_BYTES}},
                ],
            })
        );
    }

    #[test]
    fn keeps_the_screenshots_a_tool_output_image_asset_serves() {
        let claude_image = json!({
            "type": "image",
            "source": {
                "type": "base64",
                "media_type": "image/png",
                "data": png_base64(),
            },
        });
        let mcp_image = json!({
            "type": "image",
            "data": padded_base64(),
            "mimeType": "image/jpeg",
        });
        let item = tool_item_named(
            json!({
                "content": [
                    {"type": "text", "text": "captured"},
                    claude_image,
                    mcp_image,
                ],
            }),
            "mcp__t3-code__device_screenshot",
        );
        let stripped = strip_unserved_tool_output_image_bytes(&item);
        assert_eq!(stripped, item);
        assert_eq!(
            tool_output_images(output_of(&stripped)),
            vec![
                ToolOutputImage {
                    mime_type: "image/png".to_string(),
                    data: Some(png_base64()),
                },
                ToolOutputImage {
                    mime_type: "image/jpeg".to_string(),
                    data: Some(padded_base64()),
                },
            ]
        );
    }

    #[test]
    fn strips_only_the_images_past_the_last_one_an_asset_can_serve() {
        let png_base64 = png_base64();
        let images: Vec<Value> = (0..MAX_TOOL_OUTPUT_IMAGES + 2)
            .map(|_| {
                json!({
                    "type": "image",
                    "data": png_base64,
                    "mimeType": "image/png",
                })
            })
            .collect();
        let item = tool_item(Value::Array(images.clone()));
        let stripped = strip_unserved_tool_output_image_bytes(&item);
        let output = output_of(&stripped).as_array().expect("array output");
        assert_eq!(
            &output[..MAX_TOOL_OUTPUT_IMAGES],
            &images[..MAX_TOOL_OUTPUT_IMAGES]
        );
        assert_eq!(
            &output[MAX_TOOL_OUTPUT_IMAGES..],
            &[
                json!({"type": "image", "mimeType": "image/png", "sizeBytes": PNG_BYTES}),
                json!({"type": "image", "mimeType": "image/png", "sizeBytes": PNG_BYTES}),
            ]
        );
    }

    #[test]
    fn strips_a_served_position_image_larger_than_an_asset_may_serve() {
        let oversized = "A".repeat(MAX_TOOL_OUTPUT_IMAGE_BASE64_LENGTH + 4);
        let servable = json!({
            "type": "image",
            "data": png_base64(),
            "mimeType": "image/png",
        });
        let item = tool_item(json!({
            "content": [
                {
                    "type": "image",
                    "source": {
                        "type": "base64",
                        "media_type": "image/png",
                        "data": oversized,
                    },
                },
                servable.clone(),
            ],
        }));
        let stripped = strip_unserved_tool_output_image_bytes(&item);
        let content = output_of(&stripped)
            .get("content")
            .and_then(Value::as_array)
            .expect("content");
        assert_eq!(
            content[0],
            json!({
                "type": "image",
                "source": {
                    "type": "base64",
                    "media_type": "image/png",
                    "sizeBytes": ((MAX_TOOL_OUTPUT_IMAGE_BASE64_LENGTH + 4) / 4) * 3,
                },
            })
        );
        assert_eq!(content[1], servable);
    }

    #[test]
    fn keeps_image_fields_whose_value_is_not_a_base64_body() {
        let png_base64 = png_base64();
        let item = tool_item(json!({
            "nested": {
                "byId": {"type": "image", "data": "asset-id-42"},
                "svg": {
                    "mimeType": "image/svg+xml",
                    "data": format!("<svg xmlns='http://www.w3.org/2000/svg'>{}</svg>", "<circle r='4'/>".repeat(8)),
                },
                "dataUrl": {"type": "image", "data": format!("data:image/png;base64,{png_base64}")},
                "remote": {
                    "type": "image",
                    "source": {"type": "url", "url": "https://example.test/shot.png"},
                },
                "tiny": {"type": "image", "data": "AA==", "mimeType": "image/png"},
                "notImage": {"mimeType": "application/pdf", "data": png_base64},
            },
        }));
        assert_eq!(strip_unserved_tool_output_image_bytes(&item), item);
    }

    #[test]
    fn measures_the_size_instead_of_trusting_one_the_provider_supplied() {
        let item = tool_item(json!({
            "type": "image",
            "file": {"base64": png_base64(), "type": "image/png", "sizeBytes": 0},
        }));
        assert_eq!(
            output_of(&strip_unserved_tool_output_image_bytes(&item)),
            &json!({
                "type": "image",
                "file": {"type": "image/png", "sizeBytes": PNG_BYTES},
            })
        );
    }

    #[test]
    fn does_not_mutate_the_providers_item_and_shares_untouched_siblings() {
        let untouched = json!({"type": "text", "text": "captured"});
        let output = json!({
            "error": "partial result",
            "result": [
                untouched.clone(),
                {"type": "image", "data": png_base64(), "mimeType": "image/png"},
            ],
        });
        let item = tool_item(output.clone());
        let stripped = strip_unserved_tool_output_image_bytes(&item);
        assert_eq!(output_of(&item), &output);
        assert_eq!(
            output_of(&stripped)
                .get("result")
                .and_then(Value::as_array)
                .and_then(|items| items.first()),
            Some(&untouched)
        );
    }
}
