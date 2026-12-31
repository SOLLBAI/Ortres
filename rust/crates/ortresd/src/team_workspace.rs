//! `teamWorkspace.get`, ported from `TeamWorkspaceService.get` in
//! `apps/server/src/team/TeamWorkspaceService.ts`.
//!
//! The stored document is returned verbatim when no paging is asked for. A
//! paged answer re-encodes JSON that Node parsed with `JSON.parse` and wrote
//! with `JSON.stringify`, so Rust answers only when serde and JavaScript are
//! known to agree on that round trip: no integer-like or `__proto__` keys
//! (JavaScript reorders or special-cases them), numbers `JSON.stringify` writes
//! the way Rust does, and number text serde parses to the same double as a
//! correctly rounding parser. Everything else goes to Node.

use crate::methods::is_untrimmed;
use rusqlite::Connection;
use rusqlite::types::Value as Sql;
use serde::Deserialize;
use serde::de::{Deserializer, MapAccess, Visitor};
use serde_json::value::RawValue;
use serde_json::{Map, Number, Value, json};
use std::collections::HashSet;
use std::fmt;

/// The `isBetween({ minimum: 1, maximum: 500 })` bound on both page sizes in
/// packages/contracts/src/teamWorkspace.ts.
const PAGE_LIMIT_MAX: u64 = 500;
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

/// `TeamWorkspaceGetInput` as Node would decode it unchanged. Fractional page
/// sizes are valid there but slice by JavaScript's truncation, so they go to Node.
pub fn is_valid_input(payload: &Value) -> bool {
    let page_limit = |value: &Value| {
        value
            .as_u64()
            .is_some_and(|limit| (1..=PAGE_LIMIT_MAX).contains(&limit))
    };
    let project = payload
        .get("projectId")
        .and_then(Value::as_str)
        .is_some_and(|id| !id.is_empty() && is_untrimmed(id));
    let per_conversation = payload
        .get("messagesPerConversation")
        .is_none_or(page_limit);
    let window = payload.get("messagesWindow").is_none_or(|window| {
        window
            .get("conversationId")
            .and_then(Value::as_str)
            .is_some_and(|id| id != "__proto__")
            && window.get("before").is_none_or(Value::is_string)
            && window.get("limit").is_some_and(page_limit)
    });
    project && per_conversation && window
}

fn text(value: &Sql) -> Option<&str> {
    match value {
        Sql::Text(text) => Some(text),
        _ => None,
    }
}

/// The `TeamWorkspaceResult` for a payload `is_valid_input` accepted, in the
/// schema's key order. `None` hands the request to Node.
pub fn answer(connection: &Connection, payload: &Value) -> Option<Value> {
    let project_id = payload.get("projectId")?.as_str()?;
    let mut statement = connection
        .prepare("SELECT state_json, updated_at FROM agent_team_workspaces WHERE project_id = ?1")
        .ok()?;
    let mut rows = statement.query([project_id]).ok()?;
    let Some(row) = rows.next().ok()? else {
        return Some(json!({ "state": null, "updatedAt": null, "revision": null }));
    };
    let state = row.get::<_, Sql>(0).ok()?;
    let updated_at = row.get::<_, Sql>(1).ok()?;
    let (state, updated_at) = (text(&state)?, text(&updated_at)?);
    if let Some(window) = payload.get("messagesWindow") {
        let Some(doc) = document(state)? else {
            return Some(json!({
                "state": null,
                "updatedAt": updated_at,
                "revision": updated_at,
                "messages": {},
            }));
        };
        let conversation_id = window.get("conversationId")?.as_str()?;
        let before = match window.get("before") {
            Some(before) => Some(before.as_str()?),
            None => None,
        };
        let limit = usize::try_from(window.get("limit")?.as_u64()?).ok()?;
        let list = conversation(&doc, conversation_id)?;
        let (page, has_older) = earlier_messages(list, before, limit)?;
        let page = page.iter().map(canonical).collect::<Option<Vec<_>>>()?;
        let older = if has_older {
            vec![conversation_id]
        } else {
            Vec::new()
        };
        let mut messages = Map::new();
        messages.insert(conversation_id.to_string(), Value::Array(page));
        return Some(json!({
            "state": null,
            "updatedAt": updated_at,
            "olderMessages": older,
            "messages": messages,
        }));
    }
    let Some(limit) = payload.get("messagesPerConversation") else {
        return Some(json!({ "state": state, "updatedAt": updated_at, "revision": updated_at }));
    };
    let limit = usize::try_from(limit.as_u64()?).ok()?;
    if let Some((state, older)) = bounded_text(state, limit) {
        return Some(paged(state, updated_at, older));
    }
    let Some(doc) = document(state)? else {
        return Some(json!({ "state": state, "updatedAt": updated_at, "revision": updated_at }));
    };
    let (doc, older) = bounded_document(doc, limit)?;
    Some(paged(canonical(&doc)?.to_string(), updated_at, older))
}

/// The state is moved in: `json!` would copy the whole document.
fn paged(state: String, updated_at: &str, older: Vec<String>) -> Value {
    let mut answer = Map::new();
    answer.insert("state".into(), Value::String(state));
    answer.insert("updatedAt".into(), updated_at.into());
    answer.insert("revision".into(), updated_at.into());
    answer.insert("olderMessages".into(), older.into());
    Value::Object(answer)
}

/// The members of one JSON object in order, their values still text.
struct Entries<'a>(Vec<(String, &'a RawValue)>);

impl<'de> Deserialize<'de> for Entries<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Members;
        impl<'de> Visitor<'de> for Members {
            type Value = Entries<'de>;
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut members = Vec::new();
                while let Some(member) = map.next_entry::<String, &RawValue>()? {
                    members.push(member);
                }
                Ok(Entries(members))
            }
        }
        deserializer.deserialize_map(Members)
    }
}

/// `bounded_document` and `canonical` without a tree of the whole document: one message, task or
/// agent is parsed at a time, so a large team leaves no heap full of small freed blocks behind.
/// `None` for anything out of the ordinary, which the whole-document path decides.
fn bounded_text(state: &str, limit: usize) -> Option<(String, Vec<String>)> {
    if !numbers_parse_exactly(state) {
        return None;
    }
    let mut out = Vec::with_capacity(state.len());
    let mut older = Vec::new();
    write_object(&mut out, state, |out, key, value| {
        if key != "messages" {
            return write_by_item(out, value);
        }
        write_object(out, value, |out, conversation_id, value| {
            if !value.starts_with('[') {
                return write_canonical(out, value);
            }
            let list: Vec<&RawValue> = serde_json::from_str(value).ok()?;
            let (dropped, kept) = list.split_at(list.len().saturating_sub(limit));
            if !dropped.is_empty() {
                older.push(conversation_id.to_owned());
                // What the whole-document path cannot parse, this one must not answer.
                for message in dropped {
                    serde_json::from_str::<Value>(message.get()).ok()?;
                }
            }
            write_array(out, kept)
        })
    })?;
    Some((String::from_utf8(out).ok()?, older))
}

/// `None` for text that is not an object, or has a key twice or one `canonical` refuses.
fn write_object(
    out: &mut Vec<u8>,
    text: &str,
    mut write_value: impl FnMut(&mut Vec<u8>, &str, &str) -> Option<()>,
) -> Option<()> {
    let Entries(members) = serde_json::from_str(text).ok()?;
    let mut seen = HashSet::with_capacity(members.len());
    out.push(b'{');
    for (index, (key, value)) in members.iter().enumerate() {
        if !seen.insert(key.as_str()) || is_reordered_key(key) {
            return None;
        }
        if index > 0 {
            out.push(b',');
        }
        serde_json::to_writer(&mut *out, key).ok()?;
        out.push(b':');
        write_value(out, key, value.get())?;
    }
    out.push(b'}');
    Some(())
}

fn write_array(out: &mut Vec<u8>, items: &[&RawValue]) -> Option<()> {
    out.push(b'[');
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            out.push(b',');
        }
        write_canonical(out, item.get())?;
    }
    out.push(b']');
    Some(())
}

/// A list or an object item by item, so only one of them is a tree at a time.
fn write_by_item(out: &mut Vec<u8>, text: &str) -> Option<()> {
    match text.bytes().next() {
        Some(b'[') => write_array(out, &serde_json::from_str::<Vec<&RawValue>>(text).ok()?),
        Some(b'{') => write_object(out, text, |out, _, value| write_canonical(out, value)),
        _ => write_canonical(out, text),
    }
}

fn write_canonical(out: &mut Vec<u8>, text: &str) -> Option<()> {
    let value = serde_json::from_str::<Value>(text).ok()?;
    serde_json::to_writer(out, &canonical(&value)?).ok()
}

/// JavaScript puts integer-like keys first and reads `__proto__` as the prototype.
fn is_reordered_key(key: &str) -> bool {
    (!key.is_empty() && key.bytes().all(|b| b.is_ascii_digit())) || key == "__proto__"
}

/// `parseDocument`: `Some(None)` where Node finds no object. Text serde does
/// not parse (JSON.parse may, e.g. lone surrogates) goes to Node, as does any
/// number serde reads differently.
fn document(state: &str) -> Option<Option<Value>> {
    let doc = serde_json::from_str::<Value>(state).ok()?;
    if !(doc.is_object() || doc.is_array()) {
        return Some(None);
    }
    numbers_parse_exactly(state).then_some(Some(doc))
}

/// `messageArray(doc.messages?.[conversationId]) ?? []`.
fn conversation<'a>(doc: &'a Value, conversation_id: &str) -> Option<&'a [Value]> {
    let Value::Object(doc) = doc else {
        return Some(&[]);
    };
    match doc.get("messages") {
        // An array's index keys would read its elements.
        Some(Value::Array(_)) => None,
        Some(Value::Object(messages)) => match messages.get(conversation_id) {
            Some(Value::Array(list)) => Some(list),
            _ => Some(&[]),
        },
        _ => Some(&[]),
    }
}

/// `earlierMessages`: the page and whether older messages remain.
fn earlier_messages<'a>(
    list: &'a [Value],
    before: Option<&str>,
    limit: usize,
) -> Option<(&'a [Value], bool)> {
    let mut end = list.len();
    if let Some(before) = before {
        for (index, message) in list.iter().enumerate() {
            match message {
                // `message.id` throws on null.
                Value::Null => return None,
                Value::Object(message)
                    if message.get("id").and_then(Value::as_str) == Some(before) =>
                {
                    end = index;
                    break;
                }
                _ => {}
            }
        }
    }
    let start = end.saturating_sub(limit);
    Some((list.get(start..end)?, start > 0))
}

/// `boundedDocument`: the document with each conversation cut to its latest
/// `limit` messages, and the conversations that lost older ones.
fn bounded_document(mut doc: Value, limit: usize) -> Option<(Value, Vec<String>)> {
    let mut older = Vec::new();
    let Some(messages) = doc.as_object_mut().and_then(|doc| doc.get_mut("messages")) else {
        return Some((doc, older));
    };
    // `Object.entries` of anything else is empty, throws, or lists index keys.
    let Value::Object(messages) = messages else {
        return None;
    };
    for (conversation_id, value) in messages.iter_mut() {
        if let Value::Array(list) = value
            && list.len() > limit
        {
            list.drain(..list.len() - limit);
            older.push(conversation_id.clone());
        }
    }
    Some((doc, older))
}

/// The value as `JSON.stringify` would write it after `JSON.parse`, or `None`
/// where this port cannot be sure of that.
fn canonical(value: &Value) -> Option<Value> {
    Some(match value {
        Value::Number(number) => Value::Number(js_number(number)?),
        Value::Array(items) => Value::Array(items.iter().map(canonical).collect::<Option<_>>()?),
        Value::Object(object) => {
            let mut out = Map::new();
            for (key, value) in object {
                if is_reordered_key(key) {
                    return None;
                }
                out.insert(key.clone(), canonical(value)?);
            }
            Value::Object(out)
        }
        other => other.clone(),
    })
}

fn js_number(number: &Number) -> Option<Number> {
    if let Some(integer) = number.as_u64() {
        return (integer <= MAX_SAFE_INTEGER).then(|| integer.into());
    }
    if let Some(integer) = number.as_i64() {
        return (integer.unsigned_abs() <= MAX_SAFE_INTEGER).then(|| integer.into());
    }
    match crate::inference::js_number(number.as_f64()?)? {
        Value::Number(number) => Some(number),
        _ => None,
    }
}

/// Whether every fractional or exponent number in valid JSON text reads in
/// serde as the double a correctly rounding parser (and so `JSON.parse`) gives;
/// serde's default float parsing may be off by one unit in the last place.
fn numbers_parse_exactly(json: &str) -> bool {
    let bytes = json.as_bytes();
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        match byte {
            b'"' => {
                index += 1;
                while let Some(&byte) = bytes.get(index) {
                    match byte {
                        b'\\' => index += 2,
                        b'"' => break,
                        _ => index += 1,
                    }
                }
                index += 1;
            }
            b'-' | b'0'..=b'9' => {
                let start = index;
                while bytes
                    .get(index)
                    .is_some_and(|b| matches!(b, b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E'))
                {
                    index += 1;
                }
                let Some(token) = json.get(start..index) else {
                    return false;
                };
                if token.contains(['.', 'e', 'E']) {
                    let serde = serde_json::from_str::<f64>(token).ok();
                    let exact = token.parse::<f64>().ok();
                    if serde.map(f64::to_bits) != exact.map(f64::to_bits) {
                        return false;
                    }
                }
            }
            _ => index += 1,
        }
    }
    true
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    /// Migration 143.
    fn connection() -> Connection {
        let connection = Connection::open_in_memory().expect("open in-memory database");
        connection
            .execute_batch(
                "CREATE TABLE agent_team_workspaces (
                   project_id TEXT PRIMARY KEY,
                   state_json TEXT NOT NULL,
                   updated_at TEXT NOT NULL
                 );",
            )
            .expect("create workspace table");
        connection
    }

    fn insert(connection: &Connection, project_id: &str, state: &str) {
        connection
            .execute(
                "INSERT INTO agent_team_workspaces VALUES (?1, ?2, '2026-12-01T00:00:00.000Z')",
                [project_id, state],
            )
            .expect("insert workspace");
    }

    fn get(connection: &Connection, payload: Value) -> Option<String> {
        assert!(is_valid_input(&payload), "{payload}");
        answer(connection, &payload).map(|value| value.to_string())
    }

    const DOC: &str = r#"{"version":2, "viewport":{"x":-1106.7396542592282,"zoom":1.0},"messages":{"a":[{"id":"m1"},{"id":"m2"},{"id":"m3"}],"b":[{"id":"n1"}],"c":"odd"},"agents":[]}"#;

    #[test]
    fn validates_like_team_workspace_get_input() {
        assert!(is_valid_input(&json!({ "projectId": "p" })));
        assert!(is_valid_input(&json!({
            "projectId": "p", "messagesPerConversation": 500,
            "messagesWindow": { "conversationId": "", "before": "m", "limit": 1 }
        })));
        for payload in [
            json!({}),
            json!({ "projectId": "" }),
            json!({ "projectId": " p" }),
            json!({ "projectId": 1 }),
            json!({ "projectId": "p", "messagesPerConversation": 0 }),
            json!({ "projectId": "p", "messagesPerConversation": 501 }),
            json!({ "projectId": "p", "messagesPerConversation": 2.5 }),
            json!({ "projectId": "p", "messagesPerConversation": null }),
            json!({ "projectId": "p", "messagesWindow": null }),
            json!({ "projectId": "p", "messagesWindow": { "conversationId": "a" } }),
            json!({ "projectId": "p", "messagesWindow": { "conversationId": 1, "limit": 1 } }),
            json!({ "projectId": "p", "messagesWindow": { "conversationId": "a", "limit": 1, "before": null } }),
            json!({ "projectId": "p", "messagesWindow": { "conversationId": "__proto__", "limit": 1 } }),
        ] {
            assert!(!is_valid_input(&payload), "{payload}");
        }
    }

    #[test]
    fn returns_the_stored_document_verbatim() {
        let connection = connection();
        insert(&connection, "p", DOC);
        assert_eq!(
            get(&connection, json!({ "projectId": "p" })),
            Some(
                json!({ "state": DOC, "updatedAt": "2026-12-01T00:00:00.000Z", "revision": "2026-12-01T00:00:00.000Z" })
                    .to_string()
            )
        );
        assert_eq!(
            get(&connection, json!({ "projectId": "missing" })),
            Some(r#"{"state":null,"updatedAt":null,"revision":null}"#.to_string())
        );
    }

    #[test]
    fn bounds_every_conversation() {
        let connection = connection();
        insert(&connection, "p", DOC);
        let state = r#"{"version":2,"viewport":{"x":-1106.7396542592282,"zoom":1},"messages":{"a":[{"id":"m2"},{"id":"m3"}],"b":[{"id":"n1"}],"c":"odd"},"agents":[]}"#;
        assert_eq!(
            get(
                &connection,
                json!({ "projectId": "p", "messagesPerConversation": 2 })
            ),
            Some(
                json!({
                    "state": state, "updatedAt": "2026-12-01T00:00:00.000Z",
                    "revision": "2026-12-01T00:00:00.000Z", "olderMessages": ["a"]
                })
                .to_string()
            )
        );
        insert(&connection, "plain", "[1, 2.50]");
        assert_eq!(
            get(
                &connection,
                json!({ "projectId": "plain", "messagesPerConversation": 2 })
            ),
            Some(
                json!({
                    "state": "[1,2.5]", "updatedAt": "2026-12-01T00:00:00.000Z",
                    "revision": "2026-12-01T00:00:00.000Z", "olderMessages": []
                })
                .to_string()
            )
        );
        insert(&connection, "scalar", "\"text\"");
        assert_eq!(
            get(
                &connection,
                json!({ "projectId": "scalar", "messagesPerConversation": 2 })
            ),
            Some(
                json!({
                    "state": "\"text\"", "updatedAt": "2026-12-01T00:00:00.000Z",
                    "revision": "2026-12-01T00:00:00.000Z"
                })
                .to_string()
            )
        );
    }

    #[test]
    fn pages_one_conversation() {
        let connection = connection();
        insert(&connection, "p", DOC);
        let window = |window: Value| {
            get(
                &connection,
                json!({ "projectId": "p", "messagesWindow": window }),
            )
        };
        let page = |older: &str, messages: &str| {
            Some(format!(
                r#"{{"state":null,"updatedAt":"2026-12-01T00:00:00.000Z","olderMessages":{older},"messages":{messages}}}"#
            ))
        };
        assert_eq!(
            window(json!({ "conversationId": "a", "limit": 2 })),
            page(r#"["a"]"#, r#"{"a":[{"id":"m2"},{"id":"m3"}]}"#)
        );
        assert_eq!(
            window(json!({ "conversationId": "a", "before": "m3", "limit": 1 })),
            page(r#"["a"]"#, r#"{"a":[{"id":"m2"}]}"#)
        );
        assert_eq!(
            window(json!({ "conversationId": "a", "before": "m2", "limit": 5 })),
            page("[]", r#"{"a":[{"id":"m1"}]}"#)
        );
        assert_eq!(
            window(json!({ "conversationId": "a", "before": "gone", "limit": 3 })),
            page("[]", r#"{"a":[{"id":"m1"},{"id":"m2"},{"id":"m3"}]}"#)
        );
        assert_eq!(
            window(json!({ "conversationId": "c", "limit": 3 })),
            page("[]", r#"{"c":[]}"#)
        );
        assert_eq!(
            window(json!({ "conversationId": "toString", "limit": 3 })),
            page("[]", r#"{"toString":[]}"#)
        );
        insert(&connection, "scalar", "7");
        assert_eq!(
            get(
                &connection,
                json!({ "projectId": "scalar", "messagesWindow": { "conversationId": "a", "limit": 1 } })
            ),
            Some(r#"{"state":null,"updatedAt":"2026-12-01T00:00:00.000Z","revision":"2026-12-01T00:00:00.000Z","messages":{}}"#.to_string())
        );
    }

    /// The answer as the whole-document path writes it, which `bounded_text` must match.
    fn from_tree(state: &str, limit: usize) -> Option<(String, Vec<String>)> {
        let doc = document(state)??;
        let (doc, older) = bounded_document(doc, limit)?;
        Some((canonical(&doc)?.to_string(), older))
    }

    #[test]
    fn pages_item_by_item_the_bytes_of_the_whole_document() {
        let message = |n: usize| {
            format!(
                r#"{{"id":"m{n}","at":{n},"text":"l\u00edne {n}\n\/ \ud83d\ude00 \u0007 é","n":1.0,"e":2E+2,"o":{{"k":1,"k":2}}}}"#
            )
        };
        let messages = (0..9).map(message).collect::<Vec<_>>().join(" , ");
        let recorded = format!(
            r#"{{ "version" : 1, "projectId":"p", "viewport":{{"x":-1106.7396542592282,"zoom":1.0}}, "agents":[ {{"id":"a","role":null,"skills":[],"meta":{{}}}} ], "tasks":{{"t\u0031a":{{"done":false,"cost":0.1}}}}, "cards":[], "empty":{{}}, "messages":{{"a\/b":[{messages}],"b":[{{"id":"n"}}],"c":"odd","d":{{}},"e":[]}}, "events":[1,2.50,"x",null] }}"#
        );
        for state in [
            recorded.as_str(),
            DOC,
            "{}",
            r#"{"messages":{}}"#,
            r#"{"a":1}"#,
        ] {
            for limit in [1, 2, 9, 500] {
                let tree = from_tree(state, limit).expect("the whole document answers");
                assert_eq!(bounded_text(state, limit), Some(tree), "{limit}: {state}");
            }
        }
        for state in [
            "[1]",
            "1",
            "{",
            r#"{"a":1,"a":2}"#,
            r#"{"messages":{"a":[],"a":[{"id":"x"}]}}"#,
            r#"{"messages":[1]}"#,
            r#"{"1":true}"#,
            r#"{"agents":{"__proto__":1}}"#,
            r#"{"messages":{"7":[]}}"#,
            r#"{"messages":{"a":["\ud800",{}]}}"#,
            r#"{"tasks":[9007199254740993]}"#,
        ] {
            assert_eq!(bounded_text(state, 1), None, "{state}");
        }
    }

    #[test]
    fn hands_back_what_javascript_reencodes_differently() {
        for (state, payload) in [
            ("not json", json!({ "messagesPerConversation": 1 })),
            (r#"{"s":"\ud800"}"#, json!({ "messagesPerConversation": 1 })),
            (r#"{"1":true}"#, json!({ "messagesPerConversation": 1 })),
            (
                r#"{"a":{"__proto__":1}}"#,
                json!({ "messagesPerConversation": 1 }),
            ),
            (
                r#"{"n":9007199254740993}"#,
                json!({ "messagesPerConversation": 1 }),
            ),
            (r#"{"n":1e21}"#, json!({ "messagesPerConversation": 1 })),
            (r#"{"n":0.00001}"#, json!({ "messagesPerConversation": 1 })),
            (
                r#"{"messages":null}"#,
                json!({ "messagesPerConversation": 1 }),
            ),
            (
                r#"{"messages":[[1]]}"#,
                json!({ "messagesPerConversation": 1 }),
            ),
            (
                r#"{"messages":{"a":[{"n":1e400}]}}"#,
                json!({ "messagesPerConversation": 1 }),
            ),
            (
                r#"{"messages":{"a":[null,{"id":"x"}]}}"#,
                json!({ "messagesWindow": { "conversationId": "a", "before": "x", "limit": 1 } }),
            ),
            (
                r#"{"messages":{"a":[{"id":"x","1":2}]}}"#,
                json!({ "messagesWindow": { "conversationId": "a", "limit": 1 } }),
            ),
            (
                r#"{"messages":[[1]]}"#,
                json!({ "messagesWindow": { "conversationId": "0", "limit": 1 } }),
            ),
        ] {
            let connection = connection();
            insert(&connection, "p", state);
            let mut payload = payload;
            payload["projectId"] = json!("p");
            assert_eq!(get(&connection, payload.clone()), None, "{state} {payload}");
        }
        let connection = connection();
        connection
            .execute(
                "INSERT INTO agent_team_workspaces VALUES ('p', X'7B7D', 'x')",
                [],
            )
            .expect("insert blob state");
        assert_eq!(get(&connection, json!({ "projectId": "p" })), None);
    }

    #[test]
    fn checks_number_text_against_a_correct_parser() {
        assert!(numbers_parse_exactly(
            r#"{"a":"1.5e\"0.1","b":[0.1,-2.5e3,1E2,7,-0]}"#
        ));
        assert!(numbers_parse_exactly("0.30000000000000004"));
        // serde's default parser reads this one unit in the last place high, but
        // workspace builds can unify in serde_json's float_roundtrip feature.
        let text = "0.10740761458044755";
        let serde_exact = serde_json::from_str::<f64>(text).ok().map(f64::to_bits)
            == text.parse::<f64>().ok().map(f64::to_bits);
        assert_eq!(
            numbers_parse_exactly(r#"{"x":0.10740761458044755}"#),
            serde_exact
        );
        assert!(numbers_parse_exactly(r#"{"x":"0.10740761458044755"}"#));
    }

    #[test]
    fn a_missing_table_hands_back() {
        let connection = Connection::open_in_memory().expect("open in-memory database");
        assert_eq!(answer(&connection, &json!({ "projectId": "p" })), None);
    }
}
