#![allow(dead_code)]

//! Port of the `packages/provider-pi/src/server/adapter.ts` prompt-resolution
//! group (`PiPromptSend` line 450, `resolvePromptPayload` line 3401,
//! `sendPrompt` line 743, `compactRpcRecord` line 760, turn-start payload
//! planning lines 3536–3649, `steerTurn` payload planning lines 3696–3739)
//! plus `parsePiCompactCommand` (`commands.ts` lines 15–24) it consumes.
//! Slice 11 of #1432 (C8). Attachment text/path resolution and file reads
//! run over injected host slices; the `makePiAdapterV2` driver itself is a
//! later slice. The rest of `adapter.ts` (4666 lines) is left for following
//! sub-slices.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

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

/// Attachment shape read by `resolvePromptPayload` (subset of `ChatAttachment`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PiPromptAttachment {
    pub mime_type: String,
}

/// Host attachment-text slice (`providerMessageTextWithAttachmentPaths`).
pub type ResolveMessageTextFn = Arc<
    dyn Fn(
            String,
            &[PiPromptAttachment],
        ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send>>
        + Send
        + Sync,
>;

/// Host path resolution slice (`host.resolveAttachmentPath`).
pub type ResolveAttachmentPathFn = Arc<dyn Fn(&PiPromptAttachment) -> Option<String> + Send + Sync>;

/// File-read slice (`fileSystem.readFile`).
pub type ReadFileFn = Arc<
    dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, String>> + Send>> + Send + Sync,
>;

/// `resolvePromptPayload` (lines 3401–3425). Attachments without a local
/// path are skipped; `image/*` attachments are inlined base64; other
/// attachments contribute only through the message-text resolution.
pub async fn resolve_prompt_payload(
    resolve_message_text: &ResolveMessageTextFn,
    resolve_path: &ResolveAttachmentPathFn,
    read_file: &ReadFileFn,
    text: &str,
    attachments: &[PiPromptAttachment],
) -> Result<PiPromptPayload, String> {
    let message = resolve_message_text(text.to_string(), attachments).await?;
    let mut images: Vec<PiPromptImage> = Vec::new();
    for attachment in attachments {
        let Some(path) = resolve_path(attachment) else {
            continue;
        };
        if attachment.mime_type.starts_with("image/") {
            let bytes = read_file(path).await?;
            images.push(PiPromptImage {
                data_base64: base64_encode(&bytes),
                mime_type: attachment.mime_type.clone(),
            });
        }
    }
    Ok(PiPromptPayload { message, images })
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

/// Prompt queues (`pendingPromptResponses`/`heldPrompts`/`pendingCompactResponses`,
/// lines 730–741): correlation ids are `t3-prompt-<n>`.
#[derive(Debug, Clone, Default)]
pub struct PiPromptQueues {
    pub next_prompt_id: i64,
    pub pending_responses: Vec<(String, PiPromptSend)>,
    pub held: Vec<PiPromptSend>,
    pub rejected_held_count: usize,
    pub pending_compact: Vec<(String, PiPromptSendKind)>,
    pub native_compacting: bool,
    pub drained: bool,
}

impl PiPromptQueues {
    /// `sendPrompt` (lines 743–755): held while Pi compacts; otherwise sends
    /// with a fresh correlation id and records the pending response.
    pub fn send_prompt(&mut self, prompt: PiPromptSend) -> Option<Value> {
        if self.native_compacting {
            self.held.push(prompt);
            return None;
        }
        let id = format!("t3-prompt-{}", self.next_prompt_id);
        self.next_prompt_id += 1;
        let mut record = prompt.record.clone();
        if let Value::Object(map) = &mut record {
            map.insert("id".to_string(), json!(id.clone()));
        }
        self.pending_responses.push((id, prompt));
        self.drained = true;
        Some(record)
    }

    /// Release held prompts after compaction ends (driver slice calls this
    /// per prompt; correlation ids are allocated there via `send_prompt`).
    pub fn take_held(&mut self) -> Vec<PiPromptSend> {
        std::mem::take(&mut self.held)
    }

    /// Record a compact RPC send (lines 3620–3625, 3717–3723).
    pub fn record_compact_response(&mut self, provider_turn_id: &str, kind: PiPromptSendKind) {
        self.pending_compact
            .push((provider_turn_id.to_string(), kind));
    }
}

/// Turn-start plan decision (lines 3536–3544): continuation skips payload
/// resolution entirely; `/compact` text routes to the compact RPC.
#[derive(Debug, Clone, PartialEq)]
pub enum TurnStartPlan {
    /// Continuation turn: no payload resolution, no send (wake replay/finalize).
    Continuation,
    /// `/compact` command: send the compact RPC record.
    Compact { record: Value },
    /// Ordinary prompt: send the prompt RPC record.
    Prompt { record: Value },
}

/// Plan a turn start from the message text + resolved payload (lines
/// 3538–3544, 3579–3580, 3620–3636). `payload` must be pre-resolved by the
/// caller only when the plan is `Prompt`; pass `None` for continuation/compact.
pub fn plan_turn_start(
    continuation: bool,
    message_text: &str,
    payload: Option<&PiPromptPayload>,
) -> TurnStartPlan {
    if continuation {
        return TurnStartPlan::Continuation;
    }
    if let Some(command) = parse_pi_compact_command(message_text) {
        return TurnStartPlan::Compact {
            record: compact_rpc_record(&command),
        };
    }
    match payload {
        Some(payload) => TurnStartPlan::Prompt {
            record: prompt_rpc_record(payload),
        },
        None => TurnStartPlan::Continuation,
    }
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

/// `syntheticNativeTurnId` + initial ordinal (lines 3546, 3569).
pub fn synthetic_native_turn_id(provider_thread_id: &str, attempt_id: &str) -> String {
    format!("{provider_thread_id}:attempt:{attempt_id}")
}

/// Initial `nextItemOrdinal` for a turn (line 3569).
pub fn initial_next_item_ordinal(provider_turn_ordinal: i64) -> i64 {
    provider_turn_ordinal * 100 + 1
}

/// Steer plan decision (lines 3702–3736): `_compact` uses the compact RPC;
/// ordinary steers send a prompt record with the message id.
#[derive(Debug, Clone, PartialEq)]
pub enum SteerPlan {
    Compact { record: Value },
    Prompt { record: Value },
}

/// Plan a steer from text + pre-resolved payload.
pub fn plan_steer(message_text: &str, payload: Option<&PiPromptPayload>) -> Option<SteerPlan> {
    if let Some(command) = parse_pi_compact_command(message_text) {
        return Some(SteerPlan::Compact {
            record: compact_rpc_record(&command),
        });
    }
    payload.map(|payload| SteerPlan::Prompt {
        record: prompt_rpc_record(payload),
    })
}

/// Held-prompt release decision after a compaction rejection (lines 2698–2707):
/// rejected-held prompts precede prompts held since compaction started.
pub fn reinsert_rejected_held(queues: &mut PiPromptQueues, prompt: PiPromptSend) {
    let index = queues.rejected_held_count.min(queues.held.len());
    queues.held.insert(index, prompt);
    queues.rejected_held_count += 1;
}

/// `isLiveSessionOf` (lines 464–466): the thread's native id or a superseded file.
pub fn is_live_session_of(
    provider_thread_native_id: Option<&str>,
    superseded: &std::collections::HashSet<String>,
    native_id: Option<&str>,
) -> bool {
    match native_id {
        None => provider_thread_native_id.is_none(),
        Some(id) => provider_thread_native_id == Some(id) || superseded.contains(id),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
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

    fn attachment(mime: &str) -> PiPromptAttachment {
        PiPromptAttachment {
            mime_type: mime.to_string(),
        }
    }

    // TS: resolvePromptPayload inlines image/* attachments, skips path-less ones.
    #[tokio::test]
    async fn resolve_payload_inlines_images() {
        let resolve_text: ResolveMessageTextFn = Arc::new(|text, attachments| {
            let count = attachments.len();
            Box::pin(async move { Ok(format!("{text} [{count} attachments]")) })
        });
        let resolve_path: ResolveAttachmentPathFn = Arc::new(|attachment| {
            if attachment.mime_type == "image/png" {
                Some("/tmp/a.png".to_string())
            } else if attachment.mime_type == "text/plain" {
                Some("/tmp/a.txt".to_string())
            } else {
                None
            }
        });
        let read_file: ReadFileFn = Arc::new(|path| {
            Box::pin(async move {
                Ok(match path.as_str() {
                    "/tmp/a.png" => vec![0x89, b'P', b'N'],
                    _ => vec![b'x'],
                })
            })
        });
        let payload = resolve_prompt_payload(
            &resolve_text,
            &resolve_path,
            &read_file,
            "look",
            &[
                attachment("image/png"),
                attachment("text/plain"),
                attachment("application/pdf"),
            ],
        )
        .await
        .expect("payload");
        assert_eq!(payload.message, "look [3 attachments]");
        assert_eq!(payload.images.len(), 1, "only the image is inlined");
        assert_eq!(payload.images[0].mime_type, "image/png");
        assert_eq!(payload.images[0].data_base64, "iVBO");
    }

    // TS: sendPrompt correlation ids + compaction holding (lines 743-755).
    #[test]
    fn send_prompt_queues() {
        let mut queues = PiPromptQueues::default();
        let prompt = PiPromptSend {
            provider_turn_id: "turn-1".to_string(),
            kind: PiPromptSendKind::TurnStart,
            record: json!({"type": "prompt", "message": "hi"}),
            message_id: None,
        };
        let sent = queues.send_prompt(prompt.clone()).expect("sent");
        assert_eq!(sent["id"], json!("t3-prompt-0"));
        assert_eq!(queues.pending_responses.len(), 1);
        assert!(queues.drained);

        queues.native_compacting = true;
        assert_eq!(queues.send_prompt(prompt), None, "held while compacting");
        assert_eq!(queues.held.len(), 1);
        queues.native_compacting = false;
        let mut released = queues.take_held();
        assert_eq!(released.len(), 1);
        let sent2 = queues
            .send_prompt(released.remove(0))
            .expect("sent after release");
        assert_eq!(sent2["id"], json!("t3-prompt-1"));
    }

    // TS: planTurnStart routing (lines 3538-3580, 3620-3636).
    #[test]
    fn turn_start_plans() {
        let payload = PiPromptPayload {
            message: "hello".to_string(),
            images: vec![],
        };
        assert_eq!(
            plan_turn_start(true, "hello", Some(&payload)),
            TurnStartPlan::Continuation
        );
        assert_eq!(
            plan_turn_start(false, "/compact now", None),
            TurnStartPlan::Compact {
                record: json!({"type": "compact", "customInstructions": "now"}),
            }
        );
        assert_eq!(
            plan_turn_start(false, "hello", Some(&payload)),
            TurnStartPlan::Prompt {
                record: json!({"type": "prompt", "message": "hello", "streamingBehavior": "steer"}),
            }
        );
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
        assert_eq!(initial_next_item_ordinal(3), 301);
    }

    // TS: planSteer routing (lines 3702-3736).
    #[test]
    fn steer_plans() {
        let payload = PiPromptPayload {
            message: "go".to_string(),
            images: vec![PiPromptImage {
                data_base64: "AAAA".to_string(),
                mime_type: "image/png".to_string(),
            }],
        };
        match plan_steer("/compact", None) {
            Some(SteerPlan::Compact { record }) => assert_eq!(record["type"], json!("compact")),
            other => panic!("expected compact plan, got {other:?}"),
        }
        match plan_steer("go", Some(&payload)) {
            Some(SteerPlan::Prompt { record }) => {
                assert_eq!(record["streamingBehavior"], json!("steer"));
                assert_eq!(record["images"][0]["mimeType"], json!("image/png"));
            }
            other => panic!("expected prompt plan, got {other:?}"),
        }
        assert_eq!(plan_steer("go", None), None);
    }

    // TS: rejected-held ordering + isLiveSessionOf (lines 464-466, 2705).
    #[test]
    fn held_reinsertion_and_live_session() {
        let mut queues = PiPromptQueues::default();
        let make = |id: &str| PiPromptSend {
            provider_turn_id: id.to_string(),
            kind: PiPromptSendKind::Steer,
            record: json!({"type": "prompt"}),
            message_id: None,
        };
        queues.held = vec![make("held-1")];
        reinsert_rejected_held(&mut queues, make("rejected-1"));
        reinsert_rejected_held(&mut queues, make("rejected-2"));
        let order: Vec<&str> = queues
            .held
            .iter()
            .map(|prompt| prompt.provider_turn_id.as_str())
            .collect();
        assert_eq!(order, ["rejected-1", "rejected-2", "held-1"]);

        let superseded: std::collections::HashSet<String> =
            ["old.jsonl".to_string()].into_iter().collect();
        assert!(is_live_session_of(
            Some("cur.jsonl"),
            &superseded,
            Some("cur.jsonl")
        ));
        assert!(is_live_session_of(
            Some("cur.jsonl"),
            &superseded,
            Some("old.jsonl")
        ));
        assert!(!is_live_session_of(
            Some("cur.jsonl"),
            &superseded,
            Some("other.jsonl")
        ));
        assert!(is_live_session_of(None, &superseded, None));
        assert!(!is_live_session_of(Some("cur.jsonl"), &superseded, None));
    }
}
