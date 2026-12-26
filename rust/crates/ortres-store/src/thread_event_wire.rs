#![allow(dead_code)]

//! The live events of `apps/server/src/orchestration-v2/WireProjection.ts`: what a thread
//! subscriber receives for a stored event, and the bodies its client already holds.
//!
//! Events and stream items are the encoded JSON. A function that changes nothing returns the
//! `Arc` it was given.

use std::collections::VecDeque;
use std::sync::Arc;

use ortres_shared::orchestration_v2_deduped_bodies::{
    DedupedBodySource, dedupe_subagent_bodies, dedupe_turn_item_bodies,
};
use serde_json::{Map, Value, json};

use crate::thread_projection_wire::{
    CHECKPOINT_FIELDS, cap_checkpoint_files, project_context_handoff, project_turn_item,
};

/// `LIVE_DEDUPE_MEMORY`.
const LIVE_DEDUPE_MEMORY: usize = 32;

fn str_of<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key)?.as_str()
}

/// `{ ...object, [key]: value }` for a key the object has, without copying what it replaces.
fn replaced(object: &Value, key: &str, value: Value) -> Option<Value> {
    let mut value = Some(value);
    let mut fields = Map::new();
    for (name, existing) in object.as_object()? {
        let field = if name == key {
            value.take()?
        } else {
            existing.clone()
        };
        fields.insert(name.clone(), field);
    }
    value.is_none().then_some(Value::Object(fields))
}

/// The event with its payload shaped for the wire, or `Some(None)` for a type that ships as it is.
fn projected_event(event: &Value) -> Option<Option<Value>> {
    let payload = || event.get("payload");
    let payload = match str_of(event, "type")? {
        "turn-item.updated" => {
            project_turn_item(payload()?)
                .filter(|item| !item.by_value)?
                .value
        }
        "context-handoff.updated" => project_context_handoff(payload()?)?,
        "checkpoint.captured" => cap_checkpoint_files(payload()?, CHECKPOINT_FIELDS)?,
        _ => return Some(None),
    };
    replaced(event, "payload", payload).map(Some)
}

/// `projectDomainEventForWire(event)`; `None` hands back.
pub fn project_domain_event_for_wire(event: &Arc<Value>) -> Option<Arc<Value>> {
    let projected = projected_event(event)?;
    Some(projected.map_or_else(|| Arc::clone(event), Arc::new))
}

/// `projectStoredEventForWire(stored)`; `None` hands back. Project once and give every subscriber
/// the same `Arc`: Node shares one projection between them.
pub fn project_stored_event_for_wire(stored: &Arc<Value>) -> Option<Arc<Value>> {
    match projected_event(stored.get("event")?)? {
        None => Some(Arc::clone(stored)),
        Some(event) => replaced(stored, "event", event).map(Arc::new),
    }
}

/// `threadStreamEventItem(stored)`, for an event already projected for the wire. `None` when
/// `stored` is not a stored event.
pub fn thread_stream_event_item(stored: &Value) -> Option<Arc<Value>> {
    Some(Arc::new(json!({
        "kind": "event",
        "sequence": stored.get("sequence")?,
        "event": stored.get("event")?,
    })))
}

/// The last `LIVE_DEDUPE_MEMORY` records written, oldest first.
struct Memory<V>(VecDeque<(String, V)>);

impl<V> Memory<V> {
    fn new() -> Self {
        Self(VecDeque::new())
    }

    fn get(&self, id: &str) -> Option<&V> {
        let (_, value) = self.0.iter().find(|(key, _)| key == id)?;
        Some(value)
    }

    fn remember(&mut self, id: &str, value: V) {
        self.0.retain(|(key, _)| key != id);
        self.0.push_back((id.to_owned(), value));
        if self.0.len() > LIVE_DEDUPE_MEMORY {
            self.0.pop_front();
        }
    }
}

struct Delivered {
    message_text: Memory<String>,
    checkpoint_files: Memory<Value>,
    subagents: Memory<Value>,
}

impl DedupedBodySource for Delivered {
    fn message_text(&self, id: &str) -> Option<&str> {
        self.message_text.get(id).map(String::as_str)
    }

    fn checkpoint_files(&self, id: &str) -> Option<&Value> {
        self.checkpoint_files.get(id)
    }

    fn subagent(&self, id: &str) -> Option<&Value> {
        self.subagents.get(id)
    }
}

impl Delivered {
    fn remember_message(&mut self, message: &Value) {
        if let (Some(id), Some(text)) = (str_of(message, "id"), str_of(message, "text")) {
            self.message_text.remember(id, text.to_owned());
        }
    }

    fn remember_checkpoint(&mut self, checkpoint: &Value) {
        if let (Some(id), Some(files)) = (str_of(checkpoint, "id"), checkpoint.get("files")) {
            self.checkpoint_files.remember(id, files.clone());
        }
    }

    fn remember_subagent(&mut self, subagent: &Value) {
        if let Some(id) = str_of(subagent, "id") {
            let bodies = json!({
                "prompt": subagent.get("prompt"),
                "result": subagent.get("result"),
            });
            self.subagents.remember(id, bodies);
        }
    }
}

/// `makeLiveBodyDeduper()`: one per subscription, after coalescing, so it remembers only records
/// the client received. A record event comes before the turn item that repeats its body, so the
/// item (or a repeated subagent record) ships blank and marked. The other order, or a forgotten
/// record, only costs bytes: the repeat ships whole.
pub struct LiveBodyDeduper {
    delivered: Delivered,
}

impl Default for LiveBodyDeduper {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveBodyDeduper {
    pub fn new() -> Self {
        Self {
            delivered: Delivered {
                message_text: Memory::new(),
                checkpoint_files: Memory::new(),
                subagents: Memory::new(),
            },
        }
    }

    /// The `OrchestrationV2ThreadStreamItem` to send for `item`.
    pub fn dedupe(&mut self, item: &Arc<Value>) -> Arc<Value> {
        let deduped = match str_of(item, "kind") {
            Some("snapshot") => {
                self.remember_snapshot(item);
                None
            }
            Some("event") => self.dedupe_event(item),
            _ => None,
        };
        deduped.map_or_else(|| Arc::clone(item), Arc::new)
    }

    /// The client now holds exactly these records; their bodies are never blanked.
    fn remember_snapshot(&mut self, item: &Value) {
        let records = |key: &str| {
            item.get("projection")
                .and_then(|projection| projection.get(key)?.as_array())
                .into_iter()
                .flatten()
        };
        for message in records("messages") {
            self.delivered.remember_message(message);
        }
        for checkpoint in records("checkpoints") {
            self.delivered.remember_checkpoint(checkpoint);
        }
        for subagent in records("subagents") {
            self.delivered.remember_subagent(subagent);
        }
    }

    /// The changed item, or `None` when it ships as it is.
    fn dedupe_event(&mut self, item: &Value) -> Option<Value> {
        let event = item.get("event")?;
        let payload = event.get("payload")?;
        let deduped = match str_of(event, "type")? {
            "message.updated" => {
                self.delivered.remember_message(payload);
                return None;
            }
            "checkpoint.captured" => {
                self.delivered.remember_checkpoint(payload);
                return None;
            }
            "subagent.updated" => {
                let previous = str_of(payload, "id").and_then(|id| self.delivered.subagent(id));
                let deduped = changed(payload, |payload| dedupe_subagent_bodies(payload, previous));
                self.delivered.remember_subagent(payload);
                deduped
            }
            "turn-item.updated" => match str_of(payload, "type")? {
                "user_message" | "assistant_message" | "checkpoint" | "subagent" => {
                    changed(payload, |payload| {
                        dedupe_turn_item_bodies(payload, &self.delivered)
                    })
                }
                _ => None,
            },
            _ => None,
        }?;
        replaced(item, "event", replaced(event, "payload", deduped)?)
    }
}

/// `dedupe`'s answer when it blanked something.
fn changed(payload: &Value, dedupe: impl FnOnce(&Arc<Value>) -> Arc<Value>) -> Option<Value> {
    let payload = Arc::new(payload.clone());
    let deduped = dedupe(&payload);
    if Arc::ptr_eq(&payload, &deduped) {
        return None;
    }
    Some(Arc::unwrap_or_clone(deduped))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use pretty_assertions::assert_eq;

    use super::*;

    const AT: &str = "2026-08-13T00:00:01.000Z";

    fn merged(mut base: Value, extra: Value) -> Value {
        let (Value::Object(base_fields), Value::Object(extra)) = (&mut base, extra) else {
            panic!("not objects");
        };
        base_fields.extend(extra);
        base
    }

    fn base(extra: Value) -> Value {
        merged(
            json!({
                "id": "tool-1",
                "type": "dynamic_tool",
                "threadId": "thread-1",
                "runId": null,
                "nodeId": null,
                "providerThreadId": null,
                "providerTurnId": null,
                "nativeItemRef": null,
                "parentItemId": null,
                "ordinal": 1,
                "status": "completed",
                "title": "MCP tool",
                "toolName": "mcp__github__fetch_pr",
                "input": { "pr": 42 },
                "startedAt": "2026-08-13T00:00:00.000Z",
                "completedAt": AT,
                "updatedAt": AT,
            }),
            extra,
        )
    }

    fn domain_event(id: &str, kind: &str, payload: Value) -> Arc<Value> {
        Arc::new(json!({
            "id": id,
            "type": kind,
            "threadId": "thread-1",
            "occurredAt": AT,
            "payload": payload,
        }))
    }

    fn stream_event(sequence: u64, kind: &str, payload: Value) -> Arc<Value> {
        let event = domain_event(&format!("event-{sequence}"), kind, payload);
        Arc::new(json!({ "kind": "event", "sequence": sequence, "event": &*event }))
    }

    fn message(sequence: u64, id: &str, text: &str) -> Arc<Value> {
        stream_event(
            sequence,
            "message.updated",
            json!({
                "id": id,
                "threadId": "thread-1",
                "runId": null,
                "nodeId": null,
                "role": "assistant",
                "text": text,
                "attachments": [],
                "streaming": true,
                "createdBy": "agent",
                "creationSource": "provider",
                "createdAt": AT,
                "updatedAt": AT,
            }),
        )
    }

    fn reply(sequence: u64, id: &str, text: &str) -> Arc<Value> {
        let item = base(json!({
            "status": "running",
            "type": "assistant_message",
            "messageId": id,
            "text": text,
            "streaming": true,
        }));
        stream_event(sequence, "turn-item.updated", item)
    }

    fn payload_of(item: &Value) -> &Value {
        &item["event"]["payload"]
    }

    /// `WireProjection.test.ts` 63, the live event.
    #[test]
    fn keeps_copied_handoff_transcripts_out_of_live_events() {
        let event = domain_event(
            "handoff:wire",
            "turn-item.updated",
            base(json!({
                "type": "handoff",
                "contextHandoffId": "handoff:wire",
                "fromProviderThreadIds": [],
                "toProviderThreadId": "target",
                "fromProviderInstanceIds": [],
                "toProviderInstanceId": "codex",
                "strategy": "full_thread_summary",
                "summary": "PRIVATE_HANDOFF_TRANSCRIPT",
            })),
        );
        let projected = project_domain_event_for_wire(&event).unwrap();
        assert!(!projected.to_string().contains("PRIVATE_HANDOFF_TRANSCRIPT"));
        assert_eq!(projected["payload"]["contextHandoffId"], "handoff:wire");
        assert_eq!(event["payload"]["summary"], "PRIVATE_HANDOFF_TRANSCRIPT");
    }

    /// `WireProjection.test.ts` 391.
    #[test]
    fn retains_only_result_identities_and_failure_metadata_in_live_tool_events() {
        let output = json!({
            "isError": true,
            "structuredContent": {
                "threadId": "child-thread",
                "messageId": "message",
                "text": "PRIVATE_BODY",
            },
            "content": [{ "type": "text", "text": "PRIVATE_BODY" }],
        });
        let event = domain_event(
            "result-event",
            "turn-item.updated",
            base(json!({ "output": output })),
        );
        let projected = project_domain_event_for_wire(&event).unwrap();
        assert_eq!(
            projected["payload"]["output"],
            json!({ "isError": true, "threadId": "child-thread", "messageId": "message" })
        );
        assert!(!projected.to_string().contains("PRIVATE_BODY"));
        assert_eq!(event["payload"]["output"], output);
        assert_eq!(
            project_domain_event_for_wire(&projected).unwrap(),
            projected
        );
    }

    /// Node sends the half that is left as `\ud83d`, which a `Value` cannot hold.
    #[test]
    fn hands_back_a_render_title_cut_inside_an_emoji() {
        let rendered = |title: String| {
            domain_event(
                "render",
                "turn-item.updated",
                base(json!({
                    "output": {
                        "htmlRender": {
                            "attachmentId": "t-0123abcd-4567-89ab-cdef-0123456789ab",
                            "title": title,
                            "height": 300,
                        },
                    },
                })),
            )
        };
        let whole = project_domain_event_for_wire(&rendered("a".repeat(198) + "😀")).unwrap();
        assert_eq!(
            whole["payload"]["output"]["htmlRender"]["title"],
            "a".repeat(198) + "😀"
        );
        let cut = rendered("a".repeat(199) + "😀");
        assert_eq!(project_domain_event_for_wire(&cut), None);
        let stored = json!({ "sequence": 1, "commandId": null, "event": &*cut });
        assert_eq!(project_stored_event_for_wire(&Arc::new(stored)), None);
    }

    /// `WireProjection.test.ts` 413. Without the global cache, one projection is one call.
    #[test]
    fn projects_a_stored_event_and_returns_an_unchanged_one_itself() {
        let event = domain_event(
            "shared-tool-event",
            "turn-item.updated",
            base(json!({
                "output": { "content": [{ "type": "text", "text": "PRIVATE_BODY" }] },
            })),
        );
        let tool = Arc::new(json!({ "sequence": 1, "commandId": null, "event": &*event }));
        let projected = project_stored_event_for_wire(&tool).unwrap();
        let expected = project_domain_event_for_wire(&event).unwrap();
        assert_eq!(
            projected.to_string(),
            json!({ "sequence": 1, "commandId": null, "event": &*expected }).to_string()
        );
        assert!(!projected.to_string().contains("PRIVATE_BODY"));

        let detached = domain_event(
            "detached-event",
            "provider-session.detached",
            json!({ "providerSessionId": "session", "detachedAt": AT }),
        );
        let detached = Arc::new(json!({ "sequence": 2, "commandId": null, "event": &*detached }));
        let same = project_stored_event_for_wire(&detached).unwrap();
        assert!(Arc::ptr_eq(&same, &detached));
    }

    #[test]
    fn a_context_handoff_event_ships_without_its_history_or_summary() {
        let event = domain_event(
            "handoff",
            "context-handoff.updated",
            json!({
                "id": "handoff",
                "summaryText": "PRIVATE",
                "history": ["PRIVATE"],
                "delivery": "PRIVATE",
                "createdAt": AT,
            }),
        );
        let projected = project_domain_event_for_wire(&event).unwrap();
        assert_eq!(
            projected["payload"],
            json!({ "id": "handoff", "summaryText": "", "createdAt": AT })
        );
    }

    #[test]
    fn a_stream_item_carries_only_the_sequence_and_the_event() {
        let stored = json!({ "sequence": 7, "commandId": "command", "event": { "id": "event" } });
        assert_eq!(
            thread_stream_event_item(&stored).unwrap().to_string(),
            r#"{"kind":"event","sequence":7,"event":{"id":"event"}}"#
        );
    }

    /// `WireProjection.test.ts` 495. `coalesceLiveUpdatedEvents` is in `ortres-orchestration`,
    /// which depends on this crate, so the input is what it keeps of the four events.
    #[test]
    fn blanks_a_reply_that_repeats_the_message_delivered_before_it() {
        let mut deduper = LiveBodyDeduper::new();
        let record = message(3, "message-live", "ab");
        let repeat = reply(4, "message-live", "ab");
        assert!(Arc::ptr_eq(&deduper.dedupe(&record), &record));
        let delivered = deduper.dedupe(&repeat);
        assert_eq!(delivered["sequence"], 4);
        assert_eq!(
            payload_of(&delivered),
            &merged(
                payload_of(&repeat).clone(),
                json!({ "text": "", "textOmitted": true })
            )
        );
    }

    /// `WireProjection.test.ts` 511.
    #[test]
    fn caps_a_large_checkpoints_files_for_the_wire_and_still_dedupes_its_item() {
        let files: Vec<_> = (0..250)
            .map(|index| {
                json!({
                    "path": format!("vendor/file-{index}.ts"),
                    "kind": "modified",
                    "additions": 2,
                    "deletions": 1,
                })
            })
            .collect();
        let captured = domain_event(
            "event-1",
            "checkpoint.captured",
            json!({
                "id": "checkpoint-large",
                "threadId": "thread-1",
                "scopeId": "scope-large",
                "runId": null,
                "nodeId": "node-large",
                "parentCheckpointId": null,
                "ordinalWithinScope": 1,
                "appRunOrdinal": null,
                "ref": "refs/t3/checkpoints/large",
                "status": "ready",
                "files": files,
                "capturedAt": AT,
            }),
        );
        let item = domain_event(
            "event-2",
            "turn-item.updated",
            base(json!({
                "type": "checkpoint",
                "checkpointId": "checkpoint-large",
                "scopeId": "scope-large",
                "files": files,
            })),
        );
        let mut deduper = LiveBodyDeduper::new();
        let mut send = |sequence: u64, event: &Arc<Value>| {
            let event = project_domain_event_for_wire(event).unwrap();
            let stored = json!({ "sequence": sequence, "event": &*event });
            deduper.dedupe(&thread_stream_event_item(&stored).unwrap())
        };
        let (record, card) = (send(1, &captured), send(2, &item));

        let files_total = json!({ "count": 250, "additions": 500, "deletions": 250 });
        assert_eq!(payload_of(&record)["files"], json!(files[..200]));
        assert_eq!(payload_of(&record)["filesTotal"], files_total);
        assert_eq!(payload_of(&card)["files"], json!([]));
        assert_eq!(payload_of(&card)["filesOmitted"], true);
        assert_eq!(payload_of(&card)["filesTotal"], files_total);
    }

    /// `WireProjection.test.ts` 551.
    #[test]
    fn ships_a_reply_whole_when_its_message_arrives_after_it() {
        let mut deduper = LiveBodyDeduper::new();
        let first = reply(1, "message-live", "a");
        assert!(Arc::ptr_eq(&deduper.dedupe(&first), &first));
        deduper.dedupe(&message(2, "message-live", "a"));
    }

    #[test]
    fn forgets_the_oldest_of_more_than_32_records_and_a_rewrite_is_the_newest() {
        let mut deduper = LiveBodyDeduper::new();
        for index in 0..32 {
            deduper.dedupe(&message(index, &format!("m{index}"), "body"));
        }
        deduper.dedupe(&message(32, "m0", "body"));
        deduper.dedupe(&message(33, "m32", "body"));
        let mut blanked = |id: &str| {
            let sent = deduper.dedupe(&reply(40, id, "body"));
            payload_of(&sent)["textOmitted"] == true
        };
        assert!(blanked("m0"));
        assert!(!blanked("m1"));
        assert!(blanked("m2"));
        assert!(blanked("m32"));
    }

    #[test]
    fn a_repeated_subagent_record_is_compared_with_the_bodies_before_blanking() {
        let mut deduper = LiveBodyDeduper::new();
        let subagent = |sequence, result: Value| {
            let payload = json!({ "id": "agent", "prompt": "do it", "result": result });
            stream_event(sequence, "subagent.updated", payload)
        };
        let first = subagent(1, Value::Null);
        assert!(Arc::ptr_eq(&deduper.dedupe(&first), &first));
        assert_eq!(
            payload_of(&deduper.dedupe(&subagent(2, json!("done")))),
            &json!({ "id": "agent", "prompt": "", "result": "done", "promptOmitted": true })
        );
        let blank = json!({
            "id": "agent",
            "prompt": "",
            "result": null,
            "promptOmitted": true,
            "resultOmitted": true,
        });
        assert_eq!(
            payload_of(&deduper.dedupe(&subagent(3, json!("done")))),
            &blank
        );
        assert_eq!(
            payload_of(&deduper.dedupe(&subagent(4, json!("done")))),
            &blank
        );
    }

    #[test]
    fn remembers_the_records_of_a_snapshot_and_never_blanks_it() {
        let mut deduper = LiveBodyDeduper::new();
        let files = json!([{ "path": "a", "kind": "modified", "additions": 1, "deletions": 0 }]);
        let snapshot = Arc::new(json!({
            "kind": "snapshot",
            "projection": {
                "messages": [{ "id": "m", "text": "body" }],
                "checkpoints": [{ "id": "c", "files": files }],
                "subagents": [{ "id": "s", "prompt": "p", "result": "r" }],
            },
        }));
        assert!(Arc::ptr_eq(&deduper.dedupe(&snapshot), &snapshot));
        assert!(Arc::ptr_eq(&deduper.dedupe(&snapshot), &snapshot));

        let sent = deduper.dedupe(&reply(1, "m", "body"));
        assert_eq!(payload_of(&sent)["textOmitted"], true);
        let card = base(json!({ "type": "checkpoint", "checkpointId": "c", "files": files }));
        let sent = deduper.dedupe(&stream_event(2, "turn-item.updated", card));
        assert_eq!(payload_of(&sent)["filesOmitted"], true);
        let child = base(json!({
            "type": "subagent",
            "subagentId": "s",
            "prompt": "p",
            "result": "r",
        }));
        let sent = deduper.dedupe(&stream_event(3, "turn-item.updated", child));
        assert_eq!(payload_of(&sent)["promptOmitted"], true);
        assert_eq!(payload_of(&sent)["resultOmitted"], true);

        let synchronized = Arc::new(json!({ "kind": "synchronized" }));
        assert!(Arc::ptr_eq(&deduper.dedupe(&synchronized), &synchronized));
    }
}
