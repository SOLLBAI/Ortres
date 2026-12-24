//! Port of `packages/provider-acp-registry/src/server/kiloCompaction.ts`. `KILO_COMPACT_COMMAND`
//! is `kilo_compact_command` of the probe.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Value, json};

use crate::acp_content::session_update_is_replay;
use crate::provider_acp_registry::server_adapter::acp_registry_adapter::KiloCompactionNormalizer;

/// How Kilo's compaction template makes every summary start.
const SUMMARY_OPENING: &str = "## Objective\n- ";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Until the text shows whether it opens like a summary.
    Held,
    Reply,
    Summary,
}

struct OpenMessage {
    message_id: String,
    text: String,
    kind: Kind,
}

/// Open messages by whether they are replayed history, then by session.
type Open = HashMap<(bool, String), OpenMessage>;

/// Kilo streams the summary of a compaction as an ordinary agent message, so it read as the
/// agent's answer and nothing recorded that the session was compacted. This turns such a message
/// into ACP compaction updates. A message is held back only while it could still be a summary.
pub fn make_kilo_compaction_normalizer() -> KiloCompactionNormalizer {
    let open = Mutex::new(Open::new());
    Arc::new(move |notification| {
        normalize(
            &mut open.lock().unwrap_or_else(PoisonError::into_inner),
            notification,
        )
    })
}

fn normalize(open: &mut Open, notification: Value) -> Vec<Value> {
    let session_id = notification["sessionId"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    // Replayed history never ends a message that is still streaming, or the other way round.
    let key = (session_update_is_replay(&notification), session_id.clone());
    let update = &notification["update"];
    let current = open.get(&key).map(|message| message.message_id.as_str());
    let message_id = update["messageId"].as_str();
    match update["sessionUpdate"].as_str() {
        Some("agent_message_chunk") => {
            let content = &update["content"];
            let text = (content["type"] == "text")
                .then(|| content["text"].as_str().unwrap_or_default().to_owned());
            let (Some(message_id), Some(text)) = (message_id.map(str::to_owned), text) else {
                let mut closed = close(open, &key);
                closed.push(notification);
                return closed;
            };
            let mut closed = if current == Some(message_id.as_str()) {
                Vec::new()
            } else {
                close(open, &key)
            };
            let message = open.entry(key).or_insert_with(|| OpenMessage {
                message_id: message_id.clone(),
                text: String::new(),
                kind: Kind::Held,
            });
            if message.kind == Kind::Reply {
                closed.push(notification);
                return closed;
            }
            message.text.push_str(&text);
            if message.kind == Kind::Summary {
                closed.push(summary_chunk(&session_id, &message_id, &text));
            } else if message.text.starts_with(SUMMARY_OPENING) {
                message.kind = Kind::Summary;
                closed.push(summary_chunk(&session_id, &message_id, &message.text));
            } else if !SUMMARY_OPENING.starts_with(&message.text) {
                message.kind = Kind::Reply;
                closed.push(reply_chunk(&session_id, message));
            }
            closed
        }
        Some("agent_thought_chunk") if current.is_some() && current == message_id => {
            vec![notification]
        }
        Some("agent_thought_chunk" | "tool_call" | "usage_update" | "user_message_chunk") => {
            let mut closed = close(open, &key);
            closed.push(notification);
            closed
        }
        _ => vec![notification],
    }
}

fn close(open: &mut Open, key: &(bool, String)) -> Vec<Value> {
    let Some(message) = open.remove(key) else {
        return Vec::new();
    };
    match message.kind {
        Kind::Reply => Vec::new(),
        Kind::Held => vec![reply_chunk(&key.1, &message)],
        Kind::Summary => {
            // A summary cut off in its first section replaced nothing.
            let status = if message.text.contains("\n## ") {
                "completed"
            } else {
                "cancelled"
            };
            vec![json!({
                "sessionId": key.1,
                "update": {
                    "sessionUpdate": "compaction_update",
                    "compactionId": message.message_id,
                    "status": status,
                    "summary": [{ "type": "text", "text": message.text }],
                },
            })]
        }
    }
}

fn reply_chunk(session_id: &str, message: &OpenMessage) -> Value {
    json!({
        "sessionId": session_id,
        "update": {
            "sessionUpdate": "agent_message_chunk",
            "messageId": message.message_id,
            "content": { "type": "text", "text": message.text },
        },
    })
}

fn summary_chunk(session_id: &str, compaction_id: &str, text: &str) -> Value {
    json!({
        "sessionId": session_id,
        "update": {
            "sessionUpdate": "compaction_summary_chunk",
            "compactionId": compaction_id,
            "content": { "type": "text", "text": text },
        },
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::provider_acp_registry::server_probe::acp_registry_probe_result::is_kilo_acp_agent;
    use crate::settings::AcpRegistrySettings;

    // The chunks Kilo 7.10 sent for a session that compacted before answering.
    const SUMMARY: [&str; 8] = [
        "## Obj",
        "ective",
        "\n- Do ",
        "the th",
        "ing\n\n#",
        "# Impo",
        "rtant\n- a\n",
        "",
    ];

    fn chunk(message_id: &str, text: &str) -> Value {
        json!({
            "sessionUpdate": "agent_message_chunk",
            "messageId": message_id,
            "content": { "type": "text", "text": text },
        })
    }

    fn usage() -> Value {
        json!({ "sessionUpdate": "usage_update", "used": 500, "size": 32_000 })
    }

    fn run(updates: Vec<Value>) -> Vec<Value> {
        let normalize = make_kilo_compaction_normalizer();
        updates
            .into_iter()
            .flat_map(|update| normalize(json!({ "sessionId": "ses_1", "update": update })))
            .map(|notification| notification["update"].clone())
            .collect()
    }

    fn summary_chunks() -> Vec<Value> {
        (SUMMARY.iter())
            .filter(|text| !text.is_empty())
            .map(|text| chunk("summary", text))
            .collect()
    }

    fn replies(updates: &[Value]) -> Value {
        let mut replies = serde_json::Map::new();
        for update in updates {
            if update["sessionUpdate"] != "agent_message_chunk" {
                continue;
            }
            let id = update["messageId"].as_str().unwrap_or_default();
            let mut text = (replies.get(id).and_then(Value::as_str))
                .unwrap_or_default()
                .to_owned();
            text.push_str(update["content"]["text"].as_str().unwrap());
            replies.insert(id.to_owned(), json!(text));
        }
        Value::Object(replies)
    }

    // kiloCompaction.test.ts:36
    #[test]
    fn turns_a_summary_into_a_compaction_and_keeps_the_reply_after_it() {
        let mut updates = summary_chunks();
        updates.extend([chunk("answer", "Answer"), chunk("answer", " 3."), usage()]);
        let updates = run(updates);
        assert_eq!(replies(&updates), json!({ "answer": "Answer 3." }));
        let completed: Vec<&Value> = (updates.iter())
            .filter(|update| update["sessionUpdate"] == "compaction_update")
            .collect();
        assert_eq!(
            completed,
            [&json!({
                "sessionUpdate": "compaction_update",
                "compactionId": "summary",
                "status": "completed",
                "summary": [{ "type": "text", "text": SUMMARY.concat() }],
            })]
        );
        let at = |kind: &str| {
            (updates.iter())
                .position(|update| update["sessionUpdate"] == kind)
                .unwrap()
        };
        assert!(at("compaction_update") < at("agent_message_chunk"));
    }

    // kiloCompaction.test.ts:58
    #[test]
    fn completes_a_compact_which_ends_without_a_reply() {
        let mut updates = summary_chunks();
        updates.push(usage());
        let updates = run(updates);
        assert_eq!(replies(&updates), json!({}));
        assert_eq!(updates[updates.len() - 2]["status"], "completed");
        assert_eq!(updates.last(), Some(&usage()));
    }

    // kiloCompaction.test.ts:64
    #[test]
    fn does_not_count_a_summary_cut_off_at_its_start() {
        let updates = run(vec![chunk("summary", "## Objective\n- Do the"), usage()]);
        assert_eq!(updates.len(), 3);
        assert_eq!(updates[0]["sessionUpdate"], "compaction_summary_chunk");
        assert_eq!(updates[1]["sessionUpdate"], "compaction_update");
        assert_eq!(updates[1]["status"], "cancelled");
        assert_eq!(updates[2], usage());
    }

    // kiloCompaction.test.ts:72
    #[test]
    fn leaves_ordinary_replies_whole_headings_included() {
        let updates = run(vec![
            chunk("a", "##"),
            chunk("a", " Objectives\n- one"),
            chunk("b", "Plain"),
            chunk("c", "#"),
            usage(),
        ]);
        assert_eq!(
            replies(&updates),
            json!({ "a": "## Objectives\n- one", "b": "Plain", "c": "#" })
        );
    }

    // kiloCompaction.test.ts:88
    #[test]
    fn knows_kilo_from_the_registry_and_as_a_local_binary() {
        let local = AcpRegistrySettings {
            source: "local".to_owned(),
            agent_id: String::new(),
            command_path: r"C:\x\bin\kilo.exe".to_owned(),
            ..AcpRegistrySettings::default()
        };
        assert!(is_kilo_acp_agent(&local));
        assert!(is_kilo_acp_agent(&AcpRegistrySettings {
            source: "registry".to_owned(),
            agent_id: "kilo".to_owned(),
            ..AcpRegistrySettings::default()
        }));
        assert!(!is_kilo_acp_agent(&AcpRegistrySettings {
            command_path: "/usr/bin/opencode".to_owned(),
            ..local
        }));
    }
}
