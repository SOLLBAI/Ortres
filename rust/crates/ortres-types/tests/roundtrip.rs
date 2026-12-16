//! Every recorded value of a generated method reads into its type and writes back unchanged.

#![allow(clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, HashMap};

use ortres_types::{Part, roundtrip};
use pretty_assertions::assert_eq;
use serde_json::Value;

type Recorded = Vec<(String, Part, Value)>;

#[test]
fn recorded_traffic_round_trips() {
    let fixtures = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures");
    let mut values = recorded_sessions(&format!("{fixtures}/ws"));
    values.extend(golden_answers(&format!("{fixtures}/golden")));
    let mut checked: BTreeMap<String, usize> = BTreeMap::new();
    let mut failures = Vec::new();
    for (tag, part, value) in values {
        let Some(result) = roundtrip(&tag, part, &value) else {
            continue;
        };
        *checked.entry(format!("{tag} {part:?}")).or_default() += 1;
        match result {
            Ok(written) if written == value => {}
            Ok(written) => failures.push(format!(
                "{tag} {part:?} changed at {}",
                difference(&value, &written, String::new())
            )),
            Err(error) => {
                failures.push(format!("{tag} {part:?} failed to read: {error}\n  {value}"))
            }
        }
    }
    for (method, count) in &checked {
        println!("{method}: {count}");
    }
    let total: usize = checked.values().sum();
    println!("total: {total}");
    assert_eq!(failures, Vec::<String>::new());
    assert!(total >= 20, "only {total} values checked");
}

/// Requests and their answers in the recorded client sessions (`fixtures/ws`).
fn recorded_sessions(dir: &str) -> Recorded {
    let mut found = Vec::new();
    let mut paths: Vec<_> = std::fs::read_dir(dir)
        .expect("fixtures")
        .map(|entry| entry.expect("entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "ndjson"))
        .collect();
    paths.sort();
    for path in paths {
        let mut tags: HashMap<String, String> = HashMap::new();
        let text = std::fs::read_to_string(&path).expect("read");
        for line in text.lines() {
            let record: Value = serde_json::from_str(line).expect("json");
            let messages = match &record["msg"] {
                Value::Array(messages) => messages.clone(),
                message => vec![message.clone()],
            };
            for message in messages {
                let tag = || tags.get(&message["requestId"].to_string()).cloned();
                match message["_tag"].as_str() {
                    Some("Request") => {
                        let tag = message["tag"].as_str().expect("tag").to_string();
                        tags.insert(message["id"].to_string(), tag.clone());
                        found.push((tag, Part::Payload, message["payload"].clone()));
                    }
                    Some("Exit") => {
                        let Some(tag) = tag() else { continue };
                        let exit = &message["exit"];
                        if exit["_tag"] == "Success" {
                            found.push((tag.clone(), Part::Success, exit["value"].clone()));
                        }
                        for reason in exit["cause"].as_array().into_iter().flatten() {
                            if reason["_tag"] == "Fail" {
                                found.push((tag.clone(), Part::Error, reason["error"].clone()));
                            }
                        }
                    }
                    Some("Chunk") => {
                        let Some(tag) = tag() else { continue };
                        for value in message["values"].as_array().into_iter().flatten() {
                            found.push((tag.clone(), Part::Success, value.clone()));
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    found
}

/// Payloads and successes Node gave for the golden tests
/// (`fixtures/golden/<method>/node.ndjson`). Their errors are trimmed to a few keys
/// there, so they are not wire values and are skipped.
fn golden_answers(dir: &str) -> Recorded {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).expect("golden") {
        let dir = entry.expect("entry").path();
        let Ok(text) = std::fs::read_to_string(dir.join("node.ndjson")) else {
            continue;
        };
        let method = dir
            .file_name()
            .and_then(|name| name.to_str())
            .expect("method")
            .to_string();
        for line in text.lines() {
            let record: Value = serde_json::from_str(line).expect("json");
            if let Some(payload) = record.get("payload") {
                found.push((method.clone(), Part::Payload, payload.clone()));
            }
            // Large file contents are recorded as a hash, which is not the wire value.
            if let Some(value) = record["exit"]
                .get("ok")
                .filter(|value| value.get("contentsSha256").is_none())
            {
                found.push((method.clone(), Part::Success, value.clone()));
            }
        }
    }
    found
}

/// Where `written` first differs from `read`, as a JSON pointer and both values.
fn difference(read: &Value, written: &Value, at: String) -> String {
    match (read, written) {
        (Value::Object(left), Value::Object(right)) => {
            for key in left.keys().chain(right.keys()) {
                match (left.get(key), right.get(key)) {
                    (Some(l), Some(r)) if l == r => {}
                    (Some(l), Some(r)) => return difference(l, r, format!("{at}/{key}")),
                    (l, r) => return format!("{at}/{key}: {l:?} => {r:?}"),
                }
            }
        }
        (Value::Array(left), Value::Array(right)) if left.len() == right.len() => {
            for (index, (l, r)) in left.iter().zip(right).enumerate() {
                if l != r {
                    return difference(l, r, format!("{at}/{index}"));
                }
            }
        }
        _ => {}
    }
    format!("{at}: {read} => {written}")
}
