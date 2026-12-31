//! The stored team document as `TeamWorkspaceService`
//! (apps/server/src/team/TeamWorkspaceService.ts) merges and trims it.
//!
//! Values it does not look into stay the text they were, so a document of any size keeps its
//! numbers, key order and unknown fields exactly. A document it cannot rewrite safely is an
//! error, and nothing is written.

use crate::provider::drivers::codex_usage::date_parse::date_parse;
use indexmap::IndexMap;
use ortres_shared::js_json;
use serde::Deserialize;
use serde::ser::SerializeMap as _;
use serde_json::value::RawValue;
use std::collections::HashSet;

const MESSAGE_RETENTION: usize = 2_000;
/// `TASK_RETENTION`, `REQUEST_RETENTION` and `EVENT_RETENTION`.
const LIST_RETENTION: [(&str, usize); 3] =
    [("tasks", 1_000), ("groupRequests", 500), ("events", 200)];
/// Room beyond the longer document for conversations both hold a part of.
const HEADROOM: usize = 64 * 1024;
const UNREADABLE: &str = "The team workspace document could not be rewritten.";

type Object<'a> = IndexMap<String, &'a RawValue>;

/// An object's members, or `None` for any other JSON.
fn object(text: &str) -> Option<Object<'_>> {
    serde_json::from_str(text).ok()
}

fn array(value: &RawValue) -> Option<Vec<&RawValue>> {
    serde_json::from_str(value.get()).ok()
}

fn raw(value: &impl serde::Serialize) -> Result<Box<RawValue>, &'static str> {
    serde_json::value::to_raw_value(value).map_err(|_| UNREADABLE)
}

/// `doc.messages`, `Ok(None)` when it has none. JavaScript throws on `null` here.
fn messages<'a>(doc: &Object<'a>) -> Result<Option<Object<'a>>, &'static str> {
    doc.get("messages")
        .map(|messages| object(messages.get()).ok_or(UNREADABLE))
        .transpose()
}

struct Message<'a> {
    text: &'a RawValue,
    id: Option<String>,
    /// `messageAt`: 0 without a date.
    at: i64,
}

fn message(text: &RawValue) -> Message<'_> {
    #[derive(Deserialize, Default)]
    struct Head {
        #[serde(default)]
        id: serde_json::Value,
        #[serde(default)]
        at: serde_json::Value,
    }
    let head: Head = serde_json::from_str(text.get()).unwrap_or_default();
    Message {
        text,
        id: head.id.as_str().map(str::to_string),
        at: head.at.as_str().and_then(date_parse).unwrap_or(0),
    }
}

/// `mergeMessages`: the browser only holds the latest page, so a save must not drop the older
/// history it never loaded.
fn merge_messages<'a>(
    existing: Vec<&'a RawValue>,
    incoming: Vec<&'a RawValue>,
) -> Vec<&'a RawValue> {
    let Some(first) = incoming.first().map(|first| message(first)) else {
        return Vec::new();
    };
    let ids: HashSet<String> = incoming
        .iter()
        .filter_map(|text| message(text).id)
        .collect();
    let existing: Vec<Message> = existing.into_iter().map(message).collect();
    let overlap = first.id.as_ref().and_then(|id| {
        existing
            .iter()
            .position(|stored| stored.id.as_ref() == Some(id))
    });
    existing
        .iter()
        .take(overlap.unwrap_or(existing.len()))
        .filter(|stored| !ids.contains(stored.id.as_deref().unwrap_or_default()))
        .filter(|stored| overlap.is_some() || stored.at < first.at)
        .map(|stored| stored.text)
        .chain(incoming)
        .collect()
}

/// A conversation as a save keeps it, borrowed from the two documents.
#[derive(serde::Serialize)]
#[serde(untagged)]
enum Conversation<'a> {
    Kept(&'a RawValue),
    Merged(Vec<&'a RawValue>),
}

/// A document with other conversations, written once from the text of both.
struct Rewritten<'d, 'a> {
    doc: &'d Object<'a>,
    messages: &'d IndexMap<&'d str, Conversation<'a>>,
}

impl serde::Serialize for Rewritten<'_, '_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.doc.len()))?;
        for (key, value) in self.doc {
            if key == "messages" {
                map.serialize_entry(key, self.messages)?;
            } else {
                map.serialize_entry(key, value)?;
            }
        }
        map.end()
    }
}

/// `value` as JSON text in one buffer of about `length` bytes: growing it would copy it.
fn text_of(value: &impl serde::Serialize, length: usize) -> Result<String, &'static str> {
    let mut text = Vec::with_capacity(length);
    serde_json::to_writer(&mut text, value).map_err(|_| UNREADABLE)?;
    String::from_utf8(text).map_err(|_| UNREADABLE)
}

/// `mergedState`: the incoming document with every stored conversation kept.
pub fn merged_state(existing: &str, incoming: &str) -> Result<String, &'static str> {
    let hidden = js_json::hide([existing, incoming]).ok_or(UNREADABLE)?;
    let [existing_text, incoming_text] = &hidden.texts;
    let (Some(existing_doc), Some(doc)) = (object(existing_text), object(incoming_text)) else {
        return Ok(incoming.to_string());
    };
    let (Some(stored), Some(saved)) = (messages(&existing_doc)?, messages(&doc)?) else {
        return Ok(incoming.to_string());
    };
    let mut merged: IndexMap<&str, Conversation> = stored
        .iter()
        .map(|(id, list)| (id.as_str(), Conversation::Kept(list)))
        .collect();
    for (id, value) in &saved {
        let lists = stored
            .get(id)
            .and_then(|list| array(list))
            .zip(array(value));
        let value = match lists {
            Some((stored, saved)) => Conversation::Merged(merge_messages(stored, saved)),
            None => Conversation::Kept(value),
        };
        merged.insert(id, value);
    }
    let rewritten = Rewritten {
        doc: &doc,
        messages: &merged,
    };
    let length = existing.len().max(incoming.len()) + HEADROOM;
    Ok(hidden.show(text_of(&rewritten, length)?))
}

fn latest(value: &RawValue, limit: usize) -> Result<Option<Box<RawValue>>, &'static str> {
    match array(value) {
        Some(list) if list.len() > limit => {
            raw(&list.get(list.len() - limit..).unwrap_or_default()).map(Some)
        }
        _ => Ok(None),
    }
}

/// `retainedState`: trims a document to its recent history, so its size stops growing forever.
pub fn retained_state(state: String) -> Result<String, &'static str> {
    let hidden = js_json::hide([state.as_str()]).ok_or(UNREADABLE)?;
    let [text] = &hidden.texts;
    let Some(mut doc) = object(text) else {
        return Ok(state);
    };
    let mut trimmed: Vec<(&str, Box<RawValue>)> = Vec::new();
    if let Some(messages) = messages(&doc)? {
        let mut shorter = Vec::new();
        for (id, list) in &messages {
            if let Some(latest) = latest(list, MESSAGE_RETENTION)? {
                shorter.push((id, latest));
            }
        }
        if !shorter.is_empty() {
            let mut bounded: IndexMap<&str, &RawValue> = messages
                .iter()
                .map(|(id, list)| (id.as_str(), *list))
                .collect();
            for (id, latest) in &shorter {
                bounded.insert(id, latest);
            }
            trimmed.push(("messages", raw(&bounded)?));
        }
    }
    for (key, limit) in LIST_RETENTION {
        if let Some(list) = doc.get(key)
            && let Some(list) = latest(list, limit)?
        {
            trimmed.push((key, list));
        }
    }
    if trimmed.is_empty() {
        return Ok(state);
    }
    for (key, value) in &trimmed {
        doc.insert((*key).to_string(), value);
    }
    Ok(hidden.show(text_of(&doc, state.len())?))
}

/// Whether `workflowWriteRefusal` (apps/server/src/team/teamLiveWork.ts) can refuse a save. It
/// judges two team documents whose members' places, parents and prompts, or links, differ. A team
/// document that would be lost is judged too, which ortresd without Node may refuse.
/// They are compared in order here, so `false` is certain, while `true` means Node has to look.
pub fn workflow_may_differ(stored: &str, merged: &str) -> bool {
    type Fields = Vec<Vec<Option<String>>>;
    fn fields(list: &[&RawValue], names: &[&str]) -> Option<Fields> {
        list.iter()
            .map(|item| {
                let item = object(item.get())?;
                let field = |name: &&str| item.get(*name).map(|value| value.get().to_string());
                Some(names.iter().map(field).collect())
            })
            .collect()
    }
    let Some(hidden) = js_json::hide([stored, merged]) else {
        return true;
    };
    // `parseTeamDocument`: anything without these lists is not a team document.
    let documents = hidden.texts.each_ref().map(|text| {
        let doc = object(text)?;
        let list = |key: &str| doc.get(key).and_then(|list| array(list));
        list("groups")?;
        list("tasks")?;
        Some((list("agents")?, list("edges")?))
    });
    let (stored, merged) = match &documents {
        [Some(stored), Some(merged)] => (stored, merged),
        [stored, _] => return stored.is_some(),
    };
    let workflow = |(agents, edges): &(Vec<&RawValue>, Vec<&RawValue>)| {
        let members = ["id", "groupId", "parentId", "x", "y", "instructions"];
        let links = ["source", "target", "kind", "condition", "maxLoops"];
        Some((fields(agents, &members)?, fields(edges, &links)?))
    };
    match (workflow(stored), workflow(merged)) {
        (Some(stored), Some(merged)) => stored != merged,
        _ => true,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::{Value, json};

    const AT: &str = "2026-01-01T00:00:00.000Z";

    fn parsed(text: &str) -> Value {
        serde_json::from_str(text).expect("json")
    }

    #[test]
    fn keeps_conversations_the_incoming_document_does_not_include() {
        let existing = json!({
            "agents": [{ "id": "a" }],
            "messages": {
                "agent-1": [{ "id": "old-1", "at": AT }],
                "agent-2": [{ "id": "keep-me", "at": AT }],
            },
        });
        let incoming = json!({
            "agents": [{ "id": "a" }],
            "messages": { "agent-1": [{ "id": "new-2", "at": "2026-01-01T00:00:01.000Z" }] },
        });
        let merged = merged_state(&existing.to_string(), &incoming.to_string()).expect("merged");
        assert_eq!(
            merged,
            json!({
                "agents": [{ "id": "a" }],
                "messages": {
                    "agent-1": [
                        { "id": "old-1", "at": AT },
                        { "id": "new-2", "at": "2026-01-01T00:00:01.000Z" },
                    ],
                    "agent-2": [{ "id": "keep-me", "at": AT }],
                },
            })
            .to_string()
        );
    }

    #[test]
    fn takes_the_incoming_document_as_is_without_messages_on_either_side() {
        let incoming = r#"{ "agents": [{"id":"a"}] }"#;
        for existing in [r#"{"agents":[],"messages":{}}"#, "not json", "[]"] {
            assert_eq!(merged_state(existing, incoming).as_deref(), Ok(incoming));
        }
        let full = r#"{"messages":{}}"#;
        assert_eq!(merged_state("{}", full).as_deref(), Ok(full));
        assert_eq!(merged_state(full, "broken").as_deref(), Ok("broken"));
    }

    #[test]
    fn merges_an_overlapping_page_and_an_emptied_conversation() {
        let list = |ids: &[&str]| -> Vec<Value> {
            ids.iter().map(|id| json!({ "id": id, "at": AT })).collect()
        };
        for (stored, saved, expected) in [
            (vec!["a", "b", "c"], vec!["b", "d"], vec!["a", "b", "d"]),
            // No overlap: only what is dated before the page is older history.
            (vec!["a"], vec!["b"], vec!["b"]),
            (vec!["a"], vec![], vec![]),
        ] {
            let doc = |ids: &[&str]| json!({ "messages": { "c": list(ids) } }).to_string();
            assert_eq!(
                merged_state(&doc(&stored), &doc(&saved)),
                Ok(doc(&expected))
            );
        }
    }

    #[test]
    fn rewrites_nothing_it_does_not_own() {
        let stored = r#"{"messages":{"a":[{"id":"1","n":1e400,"text":"cut \ud83d"}],"\ud83d":[]}}"#;
        let saved = r#"{"big":12345678901234567890123,"messages":{"b":[ {"id":"2"} ]},"z":-0}"#;
        assert_eq!(
            merged_state(stored, saved).as_deref(),
            Ok(
                r#"{"big":12345678901234567890123,"messages":{"a":[{"id":"1","n":1e400,"text":"cut \ud83d"}],"\ud83d":[],"b":[ {"id":"2"} ]},"z":-0}"#
            )
        );
    }

    #[test]
    fn refuses_messages_it_cannot_merge() {
        for bad in [r#"{"messages":null}"#, r#"{"messages":[]}"#] {
            assert!(merged_state(r#"{"messages":{}}"#, bad).is_err());
            assert!(retained_state(bad.into()).is_err());
        }
    }

    #[test]
    fn retains_recent_history_only() {
        let ids =
            |count: usize| -> Vec<Value> { (1..=count).map(|id| json!({ "id": id })).collect() };
        let state = json!({
            "version": 1,
            "messages": { "agent-1": ids(2_105), "agent-2": ids(3) },
            "tasks": ids(1_105), "groupRequests": ids(605), "events": ids(255),
        });
        let kept = parsed(&retained_state(state.to_string()).expect("retained"));
        for (path, length, first) in [
            ("/messages/agent-1", 2_000, 106),
            ("/messages/agent-2", 3, 1),
            ("/tasks", 1_000, 106),
            ("/groupRequests", 500, 106),
            ("/events", 200, 56),
        ] {
            let list = kept.pointer(path).and_then(Value::as_array).expect(path);
            assert_eq!((list.len(), &list[0]["id"]), (length, &json!(first)));
        }
        let small = r#"{ "tasks": [] }"#.to_string();
        assert_eq!(retained_state(small.clone()), Ok(small));
        assert_eq!(retained_state("broken".into()).as_deref(), Ok("broken"));
    }

    #[test]
    fn only_a_certain_match_skips_the_workflow_check() {
        let doc = |x: i64, status: &str, edges: Value| {
            json!({
                "agents": [{ "id": "w", "groupId": "g", "x": x, "status": status }],
                "edges": edges, "groups": [], "tasks": [],
            })
            .to_string()
        };
        let base = doc(0, "idle", json!([]));
        assert!(!workflow_may_differ(&base, &doc(0, "running", json!([]))));
        assert!(workflow_may_differ(&base, &doc(1, "idle", json!([]))));
        let edge = json!([{ "source": "w", "target": "w" }]);
        assert!(workflow_may_differ(&base, &doc(0, "idle", edge)));
        let odd = base.replace(r#"[{"#, r#"[1,{"#);
        assert!(workflow_may_differ(&base, &odd));
        assert!(workflow_may_differ(&base, "{}"));
        // Not a team document, which has no work to protect.
        assert!(!workflow_may_differ("not json", &base));
    }

    /// The merge as it was, copy by copy: what the borrowing one must write.
    fn copying_merge(existing: &str, incoming: &str) -> Result<String, &'static str> {
        let hidden = js_json::hide([existing, incoming]).ok_or(UNREADABLE)?;
        let [existing_text, incoming_text] = &hidden.texts;
        let (Some(existing_doc), Some(mut doc)) = (object(existing_text), object(incoming_text))
        else {
            return Ok(incoming.to_string());
        };
        let (Some(stored), Some(saved)) = (messages(&existing_doc)?, messages(&doc)?) else {
            return Ok(incoming.to_string());
        };
        let mut merged: IndexMap<&str, Box<RawValue>> = stored
            .iter()
            .map(|(id, list)| (id.as_str(), (*list).to_owned()))
            .collect();
        for (id, value) in &saved {
            let lists = stored
                .get(id)
                .and_then(|list| array(list))
                .zip(array(value));
            let value = match lists {
                Some((stored, saved)) => raw(&merge_messages(stored, saved))?,
                None => (*value).to_owned(),
            };
            merged.insert(id, value);
        }
        let merged = raw(&merged)?;
        doc.insert("messages".into(), &merged);
        Ok(hidden.show(raw(&doc)?.get().to_string()))
    }

    #[test]
    fn writes_the_bytes_of_the_merge_that_copied() {
        let at = |second: u8| format!("2026-01-01T00:00:0{second}.000Z");
        let message = |id: &str, second: u8| {
            format!(
                r#"{{"id":"{id}","at":"{}","text":"a \ud83d é \n","n":1.50}}"#,
                at(second)
            )
        };
        let stored = format!(
            r#"{{ "version":1, "messages": {{ "a": [ {}, {} ], "b":[{}], "odd": 7 }}, "z":[1.0, -0] }}"#,
            message("1", 1),
            message("2", 2),
            message("3", 3),
        );
        let saved = [
            format!(
                r#"{{"z" : {{"k":1}},"messages":{{"a":[{}, {}],"c":[]}},"last":null}}"#,
                message("2", 2),
                message("4", 4)
            ),
            format!(r#"{{"messages":{{"odd":[{}],"a":[]}}}}"#, message("5", 5)),
            r#"{"no":"messages"}"#.to_string(),
            r#"{"messages":{}}"#.to_string(),
        ];
        for stored in [stored.as_str(), r#"{"messages":{}}"#, "{}", "nothing"] {
            for saved in &saved {
                assert_eq!(
                    merged_state(stored, saved),
                    copying_merge(stored, saved),
                    "{saved}"
                );
            }
        }
    }
}
