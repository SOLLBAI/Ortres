use std::time::Instant;

use serde_json::{Value, json};

use super::*;

/// What the TypeScript decoders gave, from `rust-thread-decode-parity.ts`.
const CASES: &str = include_str!("../../../fixtures/thread_decode/cases.json");

fn run(root: &str, input: &Value) -> Option<Value> {
    match root {
        "stream_item" => decode_stream_item(&input.to_string()),
        "history_page" => decode_history_page(input.clone()).ok(),
        "turn_item" => decode_turn_item(input.clone()).ok(),
        other => panic!("unknown root {other}"),
    }
}

/// Where two values first differ, so a failure stays readable.
fn difference(expected: Option<&Value>, actual: Option<&Value>) -> String {
    let (Some(expected), Some(actual)) = (expected, actual) else {
        let state = |value: Option<&Value>| {
            if value.is_some() {
                "decoded"
            } else {
                "refused"
            }
        };
        return format!("expected {}, actual {}", state(expected), state(actual));
    };
    match (expected, actual) {
        (Value::Object(left), Value::Object(right)) => left
            .keys()
            .chain(right.keys())
            .find(|key| left.get(*key) != right.get(*key))
            .map(|key| format!(".{key}: {}", difference(left.get(key), right.get(key))))
            .unwrap_or_default(),
        (Value::Array(left), Value::Array(right)) => (0..left.len().max(right.len()))
            .find(|index| left.get(*index) != right.get(*index))
            .map(|index| {
                format!(
                    "[{index}]: {}",
                    difference(left.get(index), right.get(index))
                )
            })
            .unwrap_or_default(),
        _ => format!("expected {expected}, actual {actual}"),
    }
}

#[test]
fn decodes_every_case_as_typescript_does() {
    let cases: Vec<Value> = serde_json::from_str(CASES).expect("fixtures");
    assert!(cases.len() > 100);
    let mut failures = Vec::new();
    for case in &cases {
        let name = case["name"].as_str().expect("name");
        let root = case["root"].as_str().expect("root");
        let expected = case.get("output");
        let actual = run(root, &case["input"]);
        if actual.as_ref() != expected {
            failures.push(format!("{name}: {}", difference(expected, actual.as_ref())));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} cases differ:\n{}",
        failures.len(),
        cases.len(),
        failures[..failures.len().min(8)].join("\n")
    );
}

#[test]
fn reports_how_long_a_large_history_page_takes() {
    let cases: Vec<Value> = serde_json::from_str(CASES).expect("fixtures");
    let rows: Vec<Value> = cases
        .iter()
        .filter(|case| {
            // Rows of a page with an ID table hold indexes into it.
            case["root"] == "history_page"
                && case.get("output").is_some()
                && case["input"].get("ids").is_none()
        })
        .flat_map(|case| {
            case["input"]["items"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .collect();
    let items: Vec<Value> = rows.iter().cycle().take(2000).cloned().collect();
    let page = json!({ "snapshotSequence": 1, "items": items, "nextCursor": null,
        "hasMoreHistory": false });
    decode_history_page(page.clone()).expect("warm up loads the table");
    let bytes = page.to_string().len();
    let started = Instant::now();
    let decoded = decode_history_page(page).expect("page");
    let elapsed = started.elapsed();
    assert_eq!(decoded["items"].as_array().map(Vec::len), Some(2000));
    println!("history page: 2000 items, {bytes} bytes, decoded in {elapsed:?}");
}
