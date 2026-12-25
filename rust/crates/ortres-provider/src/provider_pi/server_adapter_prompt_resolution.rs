#![allow(dead_code)]

//! `/compact` parsing and the prompt records sent to Pi.

use serde_json::{Value, json};

/// `PiCompactCommand` (`commands.ts` lines 11–13).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PiCompactCommand {
    pub custom_instructions: Option<String>,
}

fn js_trim(value: &str) -> &str {
    value.trim_matches(|c: char| {
        matches!(
            c,
            '\u{9}'..='\u{d}'
                | '\u{20}'
                | '\u{a0}'
                | '\u{1680}'
                | '\u{2000}'..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
        )
    })
}

/// `parsePiCompactCommand` (`commands.ts` lines 15–24).
pub fn parse_pi_compact_command(text: &str) -> Option<PiCompactCommand> {
    let trimmed = js_trim(text);
    if trimmed == "/compact" {
        return Some(PiCompactCommand {
            custom_instructions: None,
        });
    }
    if !trimmed.starts_with("/compact") {
        return None;
    }
    let rest = &trimmed["/compact".len()..];
    if rest.is_empty() {
        return Some(PiCompactCommand {
            custom_instructions: None,
        });
    }
    if !rest.starts_with([' ', '\t', '\n', '\r']) {
        return None;
    }
    let custom = js_trim(rest);
    Some(PiCompactCommand {
        custom_instructions: if custom.is_empty() {
            None
        } else {
            Some(custom.to_string())
        },
    })
}

/// `compactRpcRecord` (line 760).
pub fn compact_rpc_record(command: &PiCompactCommand) -> Value {
    match &command.custom_instructions {
        None => json!({"type": "compact"}),
        Some(custom) => json!({"type": "compact", "customInstructions": custom}),
    }
}

/// `PiPromptSend` kind (line 452).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PiPromptSendKind {
    TurnStart,
    Steer,
}

impl PiPromptSendKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TurnStart => "turn_start",
            Self::Steer => "steer",
        }
    }
}

/// `PiPromptSend` (lines 450–455).
#[derive(Debug, Clone, PartialEq)]
pub struct PiPromptSend {
    pub provider_turn_id: String,
    pub kind: PiPromptSendKind,
    pub record: Value,
    pub message_id: Option<String>,
}

/// `PiPromptPayload` (`resolvePromptPayload` return, lines 3401–3425).
#[derive(Debug, Clone, PartialEq)]
pub struct PiPromptPayload {
    pub message: String,
    pub images: Vec<PiPromptImage>,
}

/// One inline image block in a prompt payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PiPromptImage {
    pub data_base64: String,
    pub mime_type: String,
}

pub fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut result = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        result.push(TABLE[(triple >> 18) as usize & 63] as char);
        result.push(TABLE[(triple >> 12) as usize & 63] as char);
        result.push(if chunk.len() > 1 {
            TABLE[(triple >> 6) as usize & 63] as char
        } else {
            '='
        });
        result.push(if chunk.len() > 2 {
            TABLE[triple as usize & 63] as char
        } else {
            '='
        });
    }
    result
}

/// `sendPrompt` send records (lines 3627–3636, 3725–3735).
pub fn prompt_rpc_record(payload: &PiPromptPayload) -> Value {
    let mut record = json!({
        "type": "prompt",
        "message": payload.message,
        "streamingBehavior": "steer",
    });
    if !payload.images.is_empty() {
        let images: Vec<Value> = payload
            .images
            .iter()
            .map(|image| {
                json!({"type": "image", "data": image.data_base64, "mimeType": image.mime_type})
            })
            .collect();
        if let Value::Object(map) = &mut record {
            map.insert("images".to_string(), Value::Array(images));
        }
    }
    record
}

/// `promptMayBeCommandOnly` (lines 3579–3580): `/compact` or a message whose
/// trimmed start begins with `/` (after attachment-text resolution).
pub fn prompt_may_be_command_only(
    compact_command: Option<&PiCompactCommand>,
    payload_message: Option<&str>,
) -> bool {
    compact_command.is_some()
        || payload_message
            .map(|message| message.trim_start().starts_with('/'))
            .unwrap_or(false)
}

/// `syntheticNativeTurnId` (line 3546).
pub fn synthetic_native_turn_id(provider_thread_id: &str, attempt_id: &str) -> String {
    format!("{provider_thread_id}:attempt:{attempt_id}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // TS: parsePiCompactCommand (commands.ts lines 15-24).
    #[test]
    fn compact_command_parsing() {
        assert_eq!(
            parse_pi_compact_command("/compact"),
            Some(PiCompactCommand {
                custom_instructions: None
            })
        );
        assert_eq!(
            parse_pi_compact_command("  /compact  "),
            Some(PiCompactCommand {
                custom_instructions: None
            })
        );
        assert_eq!(
            parse_pi_compact_command("/compact focus on tests"),
            Some(PiCompactCommand {
                custom_instructions: Some("focus on tests".to_string()),
            })
        );
        assert_eq!(parse_pi_compact_command("/compacting"), None);
        assert_eq!(parse_pi_compact_command("hello"), None);
        assert_eq!(parse_pi_compact_command("/compactx"), None);
    }

    // TS: compactRpcRecord (line 760).
    #[test]
    fn compact_rpc_records() {
        assert_eq!(
            compact_rpc_record(&PiCompactCommand {
                custom_instructions: None
            }),
            json!({"type": "compact"})
        );
        assert_eq!(
            compact_rpc_record(&PiCompactCommand {
                custom_instructions: Some("summarize".to_string()),
            }),
            json!({"type": "compact", "customInstructions": "summarize"})
        );
    }

    #[test]
    fn command_only_prompts_and_synthetic_turn_ids() {
        assert!(prompt_may_be_command_only(
            Some(&PiCompactCommand {
                custom_instructions: None
            }),
            None
        ));
        assert!(prompt_may_be_command_only(None, Some("  /model x")));
        assert!(!prompt_may_be_command_only(None, Some("hello")));
        assert_eq!(
            synthetic_native_turn_id("thread-1", "attempt-2"),
            "thread-1:attempt:attempt-2"
        );
    }
}
