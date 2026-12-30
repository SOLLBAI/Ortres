//! Reads `sequences.jsonl` and undoes what `shorten.mts` did to it.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};

pub type Cells = Map<String, Value>;
/// `{table: {key: row}}`: the cells that changed, or `None` for a deleted row.
pub type Changes = BTreeMap<String, BTreeMap<String, Option<Cells>>>;

pub struct Recording {
    pub providers: Vec<Value>,
    pub sequences: Vec<Sequence>,
}

pub struct Sequence {
    pub name: String,
    pub lot: String,
    pub uses: Vec<String>,
    pub options: Value,
    pub operations: Vec<Operation>,
}

#[derive(Clone)]
pub struct Operation {
    /// The recorded line without its changes.
    pub line: Value,
    pub changes: Changes,
    /// The whole prompt of each event whose row only names an earlier event with the same one.
    prompts: BTreeMap<u64, Value>,
}

impl Operation {
    /// The events a `write` stored: `result` names their rows.
    pub fn written(&self) -> Vec<Value> {
        let rows = self.changes.get("orchestration_events");
        let sequences = self.line["result"].as_array().unwrap().iter();
        sequences
            .map(|sequence| {
                let row = rows.and_then(|rows| rows[&sequence.to_string()].as_ref());
                self.domain_event(row.unwrap())
            })
            .collect()
    }

    /// The domain event that was stored as this row of `orchestration_events`.
    pub fn domain_event(&self, row: &Cells) -> Value {
        let mut event = domain_event(row);
        if let Some(prompt) = self.prompts.get(&row["sequence"].as_u64().unwrap()) {
            let payload = event["payload"].as_object_mut().unwrap();
            payload.shift_remove("promptSequence");
            payload["prompt"] = prompt.clone();
        }
        event
    }
}

pub fn read(text: &str) -> Recording {
    let all: Vec<&str> = text.lines().collect();
    let parse = |line: &str| serde_json::from_str::<Value>(line).unwrap();
    let mut header = parse(all[0]);
    let names: Vec<String> = serde_json::from_value(header["names"].take()).unwrap();
    let providers: Vec<Value> = serde_json::from_value(header["providers"].take()).unwrap();
    let lines = all[1..].iter().map(|line| {
        let line = parse(line);
        let line = match line["$line"].as_u64() {
            Some(first) => parse(all[usize::try_from(first).unwrap() - 1]),
            None => line,
        };
        with_names(line, &names)
    });
    let mut sequences: Vec<Sequence> = Vec::new();
    let mut payloads = BTreeMap::new();
    for mut line in lines {
        if let Some(name) = line["sequence"].as_str() {
            payloads.clear();
            sequences.push(Sequence {
                name: name.to_owned(),
                lot: line["lot"].as_str().unwrap().to_owned(),
                uses: serde_json::from_value(line["uses"].take()).unwrap(),
                options: line["options"].take(),
                operations: Vec::new(),
            });
            continue;
        }
        let changes = line
            .as_object_mut()
            .unwrap()
            .shift_remove("changes")
            .unwrap_or_default();
        let changes = expand(changes, &mut payloads, &providers);
        let events = changes.get("orchestration_events").into_iter();
        let prompts = events
            .flat_map(BTreeMap::values)
            .flatten()
            .filter_map(|row| {
                let first = row["payload_json"]["promptSequence"].as_u64()?;
                Some((
                    row["sequence"].as_u64()?,
                    payloads[&first]["prompt"].clone(),
                ))
            });
        sequences.last_mut().unwrap().operations.push(Operation {
            prompts: prompts.collect(),
            line,
            changes,
        });
    }
    Recording {
        providers,
        sequences,
    }
}

/// `value` with each `"$7"` replaced by the name with that number, in the keys as well.
fn with_names(value: Value, names: &[String]) -> Value {
    let name = |text: String| match text.strip_prefix('$').and_then(|n| n.parse::<usize>().ok()) {
        Some(number) => names[number].clone(),
        None => text,
    };
    match value {
        Value::String(text) => name(text).into(),
        Value::Array(items) => {
            let items = items.into_iter().map(|item| with_names(item, names));
            items.collect()
        }
        Value::Object(fields) => {
            let fields = fields.into_iter();
            let fields = fields.map(|(key, value)| (name(key), with_names(value, names)));
            Value::Object(fields.collect())
        }
        other => other,
    }
}

fn expand(changes: Value, payloads: &mut BTreeMap<u64, Cells>, providers: &[Value]) -> Changes {
    let Value::Object(tables) = changes else {
        return Changes::new();
    };
    let mut expanded: Changes = tables
        .into_iter()
        .map(|(table, rows)| (table, share(rows)))
        .collect();
    if let Some(events) = expanded.get_mut("orchestration_events") {
        let mut events: Vec<_> = events.values_mut().flatten().collect();
        events.sort_by_key(|row| row["sequence"].as_u64());
        for row in events {
            restore(&mut row["payload_json"], payloads);
            if row["payload_json"]["capabilities"] == json!({ "$provider": true }) {
                let instance = &row["payload_json"]["providerInstanceId"];
                let mut providers = providers.iter();
                let provider = providers.find(|provider| provider["instanceId"] == *instance);
                row["payload_json"]["capabilities"] = provider.unwrap()["capabilities"].clone();
            }
            let payload = row["payload_json"].as_object().unwrap().clone();
            payloads.insert(row["sequence"].as_u64().unwrap(), payload);
        }
    }
    let cells = expanded.values_mut().flat_map(BTreeMap::values_mut);
    for cell in cells.flatten().flat_map(Map::values_mut) {
        restore(cell, payloads);
    }
    let events = expanded.get_mut("orchestration_events");
    for row in events.into_iter().flat_map(BTreeMap::values_mut).flatten() {
        fill_defaults(row);
    }
    expanded
}

fn domain_event(row: &Cells) -> Value {
    let mut event = json!({
        "id": row["event_id"],
        "type": row["event_type"],
        "threadId": row["stream_id"],
        "occurredAt": row["occurred_at"],
        "payload": row["payload_json"],
    });
    let metadata = row["metadata_json"].as_object().unwrap().clone();
    event.as_object_mut().unwrap().extend(metadata);
    event
}

/// The fields that the contract fills in when it decodes a payload without them.
fn decoding_defaults(event_type: &Value) -> Vec<(&'static str, Value)> {
    if event_type != "provider-thread.updated" {
        return Vec::new();
    }
    vec![
        ("pendingBackgroundTasks", json!([])),
        ("contextUsage", Value::Null),
        ("nativeMetadata", Value::Null),
        ("goal", Value::Null),
    ]
}

/// Rust's event store writes the contract's decoding defaults into a payload. Node's leaves them
/// out, and fills them in when it reads. Everything else stays what Node stored.
fn fill_defaults(row: &mut Cells) {
    for (field, default) in decoding_defaults(&row["event_type"]) {
        let payload = row["payload_json"].as_object_mut().unwrap();
        payload.entry(field).or_insert(default);
    }
}

/// Gives every row the cells written once under `*`.
fn share(rows: Value) -> BTreeMap<String, Option<Cells>> {
    let Value::Object(mut rows) = rows else {
        panic!("rows are written by key");
    };
    let shared = match rows.shift_remove("*") {
        Some(Value::Object(shared)) => shared,
        _ => Cells::new(),
    };
    rows.into_iter()
        .map(|(key, row)| {
            let row = match row {
                Value::Object(cells) => Some(shared.clone().into_iter().chain(cells).collect()),
                _ => None,
            };
            (key, row)
        })
        .collect()
}

/// Puts back a payload written as another event's payload with changes.
fn restore(cell: &mut Value, payloads: &BTreeMap<u64, Cells>) {
    let Some(sequence) = cell.get("$event").and_then(Value::as_u64) else {
        return;
    };
    let mut payload = payloads[&sequence].clone();
    if let Some(set) = cell["set"].as_object() {
        payload.extend(set.clone());
    }
    for field in cell["unset"].as_array().into_iter().flatten() {
        payload.shift_remove(field.as_str().unwrap());
    }
    *cell = Value::Object(payload);
}

#[test]
fn restores_shared_cells_and_payloads() {
    let text = [
        r#"{"providers":[{"instanceId":"codex","capabilities":{"x":1}}],"names":["w","b"]}"#,
        r#"{"sequence":"one","lot":"frame","from":"","uses":["thread.create"]}"#,
        r#"{"op":"dispatch","at":1,"changes":{"orchestration_events":{"*":{"event_type":"thread.created"},
            "9":{"sequence":9,"payload_json":{"id":"a","x":1,"y":2}},
            "10":{"sequence":10,"payload_json":{"$event":9,"set":{"x":3},"unset":["y"]}},
            "11":{"sequence":11,"payload_json":{"providerInstanceId":"codex","capabilities":{"$provider":true}}}},
            "threads":{"a":{"payload_json":{"$event":10,"set":{"z":null}}},"$1":null}}}"#,
        r#"{"$line":3}"#,
    ]
    .map(|line| line.replace('\n', ""))
    .join("\n");
    let recording = read(&text);
    let operation = &recording.sequences[0].operations[0];
    assert_eq!(operation.line, json!({ "op": "dispatch", "at": 1 }));
    let events = &operation.changes["orchestration_events"];
    assert_eq!(
        Value::Object(events["10"].clone().unwrap()),
        json!({
            "event_type": "thread.created", "sequence": 10, "payload_json": { "id": "a", "x": 3 },
        })
    );
    assert_eq!(
        events["11"].as_ref().unwrap()["payload_json"]["capabilities"],
        json!({ "x": 1 })
    );
    let threads = &operation.changes["threads"];
    assert_eq!(
        threads["a"].as_ref().unwrap()["payload_json"],
        json!({ "id": "a", "x": 3, "z": null })
    );
    assert!(threads["b"].is_none());
    let again = &recording.sequences[0].operations[1];
    assert_eq!(again.changes["threads"], operation.changes["threads"]);
}

/// The replay may expect a default only because this holds: a field that Rust's event store drops,
/// changes or adds without the contract is found here, by event type.
#[test]
fn the_event_store_only_adds_the_contracts_defaults() {
    use ortres_store::domain_event::normalize_domain_event;

    use super::tables::difference;

    let mut found = BTreeSet::new();
    let recordings = [super::sequences(), super::recoveries()].into_iter();
    for sequence in recordings.flat_map(|recording| recording.sequences) {
        for operation in sequence.operations {
            let rows = operation.changes.get("orchestration_events");
            let rows = rows.into_iter().flat_map(BTreeMap::values).flatten();
            for row in rows.filter(|row| row["aggregate_kind"] == "thread") {
                let node = operation.domain_event(row);
                let mut event = node.clone();
                let payload = event["payload"].as_object_mut().unwrap();
                for (field, default) in decoding_defaults(&row["event_type"]) {
                    if payload.get(field) == Some(&default) {
                        payload.shift_remove(field);
                    }
                }
                let path = row["event_type"].as_str().unwrap();
                let rust = normalize_domain_event(&event).unwrap();
                found.extend(difference(path, Some(&node), Some(&rust)));
            }
        }
    }
    let found: Vec<String> = found.into_iter().collect();
    assert!(found.is_empty(), "{}", found.join("\n"));
}
