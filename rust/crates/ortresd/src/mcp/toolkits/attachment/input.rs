#![allow(dead_code)]

//! Port of `apps/server/src/mcp/toolkits/attachment/input.ts`.
//!
//! The contracts crate's `ChatImageAttachment`, `ChatFileAttachment`, and `PastedTextAttachmentSource`
//! schema types are not yet generated in `ortres-types`; this module mirrors the MCP input union:
//! an image without its `source` field, or a file with an optional pasted-text source.

use serde_json::Value;

const PROVIDER_SEND_TURN_MAX_IMAGE_BYTES: u64 = 10 * 1024 * 1024;
pub(crate) const PROVIDER_SEND_TURN_MAX_FILE_BYTES: u64 = 50 * 1024 * 1024;
const CHAT_ATTACHMENT_ID_MAX_CHARS: usize = 128;
const NAME_MAX_CHARS: usize = 255;
const MIME_TYPE_MAX_CHARS: usize = 100;

/// `PastedTextAttachmentSource` (`Schema.TaggedStruct("pasted-text", {})`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PastedTextAttachmentSource {
    pub _tag: String,
}

impl PastedTextAttachmentSource {
    fn pasted_text() -> Self {
        Self {
            _tag: "pasted-text".to_string(),
        }
    }
}

/// `McpAttachmentInput`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpAttachmentInput {
    /// `ChatImageAttachment` with `source` omitted.
    Image {
        id: String,
        name: String,
        mime_type: String,
        size_bytes: u64,
    },
    /// `ChatFileAttachment`.
    File {
        id: String,
        name: String,
        mime_type: String,
        size_bytes: u64,
        source: Option<PastedTextAttachmentSource>,
    },
}

fn utf16_len(value: &str) -> usize {
    value.encode_utf16().count()
}

fn is_ecma_whitespace(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'
            | '\u{000A}'
            | '\u{000B}'
            | '\u{000C}'
            | '\u{000D}'
            | '\u{0020}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

fn ecma_trim(value: &str) -> &str {
    value.trim_matches(is_ecma_whitespace)
}

fn trimmed_non_empty(value: &Value) -> Option<String> {
    let text = value.as_str()?;
    let trimmed = ecma_trim(text);
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn valid_attachment_id(value: &Value) -> Option<String> {
    let id = trimmed_non_empty(value)?;
    if utf16_len(&id) > CHAT_ATTACHMENT_ID_MAX_CHARS {
        return None;
    }
    if !id
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    {
        return None;
    }
    Some(id)
}

fn valid_name(value: &Value) -> Option<String> {
    let name = trimmed_non_empty(value)?;
    if utf16_len(&name) > NAME_MAX_CHARS {
        return None;
    }
    Some(name)
}

fn valid_mime_type(value: &Value) -> Option<String> {
    let mime = trimmed_non_empty(value)?;
    if utf16_len(&mime) > MIME_TYPE_MAX_CHARS {
        return None;
    }
    Some(mime)
}

fn valid_size(value: &Value, minimum: u64, maximum: u64) -> Option<u64> {
    let size = if let Some(n) = value.as_u64() {
        n
    } else {
        let f = value.as_f64()?;
        if f.fract() != 0.0 || !f.is_finite() || f < 0.0 {
            return None;
        }
        if f > 9_007_199_254_740_991.0 {
            return None;
        }
        f as u64
    };
    (size >= minimum && size <= maximum).then_some(size)
}

fn decode_attachment_source(value: &Value) -> Option<PastedTextAttachmentSource> {
    let object = value.as_object()?;
    if object.get("_tag")?.as_str()? != "pasted-text" {
        return None;
    }
    Some(PastedTextAttachmentSource::pasted_text())
}

impl TryFrom<&Value> for McpAttachmentInput {
    type Error = String;

    fn try_from(value: &Value) -> Result<Self, Self::Error> {
        let object = value
            .as_object()
            .ok_or_else(|| "attachment input must be an object".to_string())?;
        let kind = object
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| "attachment input requires a string type".to_string())?;
        let id = valid_attachment_id(object.get("id").ok_or_else(|| "missing id".to_string())?)
            .ok_or_else(|| "invalid attachment id".to_string())?;
        let name = valid_name(
            object
                .get("name")
                .ok_or_else(|| "missing name".to_string())?,
        )
        .ok_or_else(|| "invalid attachment name".to_string())?;
        match kind {
            "image" => {
                let mime_type = valid_mime_type(
                    object
                        .get("mimeType")
                        .ok_or_else(|| "missing mimeType".to_string())?,
                )
                .ok_or_else(|| "invalid mimeType".to_string())?;
                if !mime_type.to_ascii_lowercase().starts_with("image/") {
                    return Err("image mimeType must start with image/".to_string());
                }
                let size_bytes = valid_size(
                    object
                        .get("sizeBytes")
                        .ok_or_else(|| "missing sizeBytes".to_string())?,
                    0,
                    PROVIDER_SEND_TURN_MAX_IMAGE_BYTES,
                )
                .ok_or_else(|| "invalid sizeBytes".to_string())?;
                Ok(McpAttachmentInput::Image {
                    id,
                    name,
                    mime_type,
                    size_bytes,
                })
            }
            "file" => {
                let mime_type = valid_mime_type(
                    object
                        .get("mimeType")
                        .ok_or_else(|| "missing mimeType".to_string())?,
                )
                .ok_or_else(|| "invalid mimeType".to_string())?;
                let size_bytes = valid_size(
                    object
                        .get("sizeBytes")
                        .ok_or_else(|| "missing sizeBytes".to_string())?,
                    1,
                    PROVIDER_SEND_TURN_MAX_FILE_BYTES,
                )
                .ok_or_else(|| "invalid sizeBytes".to_string())?;
                let source = match object.get("source") {
                    None => None,
                    Some(value) => Some(
                        decode_attachment_source(value)
                            .ok_or_else(|| "invalid attachment source".to_string())?,
                    ),
                };
                Ok(McpAttachmentInput::File {
                    id,
                    name,
                    mime_type,
                    size_bytes,
                    source,
                })
            }
            _ => Err("unsupported attachment type".to_string()),
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use serde_json::json;

    use super::*;

    fn decode(value: Value) -> Result<McpAttachmentInput, String> {
        McpAttachmentInput::try_from(&value)
    }

    #[test]
    fn image_input_has_no_source_field() {
        let image = decode(json!({
            "type": "image",
            "id": "img-1",
            "name": "screenshot.png",
            "mimeType": "image/png",
            "sizeBytes": 42
        }))
        .expect("image");
        assert_eq!(
            image,
            McpAttachmentInput::Image {
                id: "img-1".to_string(),
                name: "screenshot.png".to_string(),
                mime_type: "image/png".to_string(),
                size_bytes: 42,
            }
        );
        let with_extra_source = decode(json!({
            "type": "image",
            "id": "img-1",
            "name": "screenshot.png",
            "mimeType": "image/png",
            "sizeBytes": 42,
            "source": {"kind": "snap-shot"}
        }))
        .expect("image ignores excess source");
        assert_eq!(with_extra_source, image);
    }

    #[test]
    fn file_input_accepts_without_or_with_pasted_text_source() {
        let plain = decode(json!({
            "type": "file",
            "id": "file-1",
            "name": "notes.txt",
            "mimeType": "text/plain",
            "sizeBytes": 12
        }))
        .expect("plain file");
        assert_eq!(
            plain,
            McpAttachmentInput::File {
                id: "file-1".to_string(),
                name: "notes.txt".to_string(),
                mime_type: "text/plain".to_string(),
                size_bytes: 12,
                source: None,
            }
        );
        let pasted = decode(json!({
            "type": "file",
            "id": "file-2",
            "name": "pasted.txt",
            "mimeType": "text/plain",
            "sizeBytes": 3,
            "source": {"_tag": "pasted-text"}
        }))
        .expect("pasted file");
        assert_eq!(
            pasted,
            McpAttachmentInput::File {
                id: "file-2".to_string(),
                name: "pasted.txt".to_string(),
                mime_type: "text/plain".to_string(),
                size_bytes: 3,
                source: Some(PastedTextAttachmentSource::pasted_text()),
            }
        );
    }

    #[test]
    fn rejects_invalid_wire_variants_and_contract_constraints() {
        let base_image = json!({
            "type": "image",
            "id": "img-1",
            "name": "screenshot.png",
            "mimeType": "image/png",
            "sizeBytes": 42
        });
        assert!(decode(json!("not-an-object")).is_err());
        assert!(decode(json!({"type": "audio"})).is_err());
        let mut wrong_mime = base_image.clone();
        wrong_mime["mimeType"] = json!("text/plain");
        assert!(decode(wrong_mime).is_err());
        let mut blank_name = base_image.clone();
        blank_name["name"] = json!("   ");
        assert!(decode(blank_name).is_err());
        let mut bad_id = base_image.clone();
        bad_id["id"] = json!("has space");
        assert!(decode(bad_id).is_err());
        let mut too_big_image = base_image.clone();
        too_big_image["sizeBytes"] = json!(PROVIDER_SEND_TURN_MAX_IMAGE_BYTES + 1);
        assert!(decode(too_big_image).is_err());
        let mut negative = base_image;
        negative["sizeBytes"] = json!(-1);
        assert!(decode(negative).is_err());

        let base_file = json!({
            "type": "file",
            "id": "file-1",
            "name": "notes.txt",
            "mimeType": "text/plain",
            "sizeBytes": 12
        });
        let mut zero_file = base_file.clone();
        zero_file["sizeBytes"] = json!(0);
        assert!(decode(zero_file).is_err());
        let mut huge_file = base_file.clone();
        huge_file["sizeBytes"] = json!(PROVIDER_SEND_TURN_MAX_FILE_BYTES + 1);
        assert!(decode(huge_file).is_err());
        let mut arbitrary_source = base_file;
        arbitrary_source["source"] = json!("pasted-text");
        assert!(decode(arbitrary_source).is_err());
        for source in [
            json!(null),
            json!({"_tag": "path"}),
            json!({"path": "/tmp/file"}),
            json!({"_tag": 1}),
        ] {
            let mut invalid = json!({
                "type": "file",
                "id": "file-1",
                "name": "notes.txt",
                "mimeType": "text/plain",
                "sizeBytes": 12
            });
            invalid["source"] = source;
            assert!(decode(invalid).is_err());
        }
    }

    #[test]
    fn trims_file_name_with_ecma_whitespace_and_returns_trimmed() {
        let with_spaces = decode(json!({
            "type": "file",
            "id": "file-1",
            "name": "  notes.txt  ",
            "mimeType": "text/plain",
            "sizeBytes": 12
        }))
        .expect("should trim spaces");
        match with_spaces {
            McpAttachmentInput::File { name, .. } => assert_eq!(name, "notes.txt"),
            _ => panic!("expected file"),
        }

        // BOM should be trimmed
        let with_bom = decode(json!({
            "type": "file",
            "id": "file-1",
            "name": "\u{FEFF}notes.txt\u{FEFF}",
            "mimeType": "text/plain",
            "sizeBytes": 12
        }))
        .expect("should trim BOM");
        match with_bom {
            McpAttachmentInput::File { name, .. } => assert_eq!(name, "notes.txt"),
            _ => panic!("expected file"),
        }

        // JS `String.prototype.trim` does not strip U+0085 NEXT LINE, so it stays in the name.
        let with_next_line = decode(json!({
            "type": "file",
            "id": "file-1",
            "name": "\u{0085}notes.txt\u{0085}",
            "mimeType": "text/plain",
            "sizeBytes": 12
        }))
        .expect("U+0085 is not whitespace to ECMAScript trim");
        match with_next_line {
            McpAttachmentInput::File { name, .. } => {
                assert_eq!(name, "\u{0085}notes.txt\u{0085}")
            }
            _ => panic!("expected file"),
        }
    }

    #[test]
    fn trims_padded_id_and_mime_type_before_checking_them() {
        let padded = decode(json!({
            "type": "image",
            "id": " \u{FEFF}img-1\t",
            "name": " shot.png ",
            "mimeType": "  IMAGE/png\u{3000}",
            "sizeBytes": 0
        }))
        .expect("padded id and mime type decode after trimming");
        assert_eq!(
            padded,
            McpAttachmentInput::Image {
                id: "img-1".to_string(),
                name: "shot.png".to_string(),
                mime_type: "IMAGE/png".to_string(),
                size_bytes: 0,
            }
        );
    }

    #[test]
    fn accepts_float_integer_for_size_bytes() {
        // JSON numbers have no integer type: `Schema.Int` accepts 1.0 as the integer 1.
        let with_float = decode(json!({
            "type": "file",
            "id": "file-1",
            "name": "notes.txt",
            "mimeType": "text/plain",
            "sizeBytes": 1.0
        }))
        .expect("should accept 1.0 as integer");

        match with_float {
            McpAttachmentInput::File { size_bytes, .. } => assert_eq!(size_bytes, 1),
            _ => panic!("expected file"),
        }

        let with_float_image = decode(json!({
            "type": "image",
            "id": "img-1",
            "name": "screenshot.png",
            "mimeType": "image/png",
            "sizeBytes": 42.0
        }))
        .expect("should accept 42.0 as integer for image");

        match with_float_image {
            McpAttachmentInput::Image { size_bytes, .. } => assert_eq!(size_bytes, 42),
            _ => panic!("expected image"),
        }

        // Non-integer float should be rejected
        let non_integer = decode(json!({
            "type": "file",
            "id": "file-1",
            "name": "notes.txt",
            "mimeType": "text/plain",
            "sizeBytes": 1.5
        }));
        assert!(non_integer.is_err(), "should reject 1.5 as non-integer");
    }
}
