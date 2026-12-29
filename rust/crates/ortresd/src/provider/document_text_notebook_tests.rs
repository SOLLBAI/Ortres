#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use pretty_assertions::assert_eq;
use serde_json::json;

use super::*;

fn golden() -> Value {
    let recorded = include_str!("../../../../fixtures/golden/document_text/node.json");
    serde_json::from_str(recorded).unwrap()
}

fn end_of(text: &str, count: usize) -> String {
    let from = text.chars().count().saturating_sub(count);
    text.chars().skip(from).collect()
}

#[test]
fn extracts_what_node_extracts() {
    for case in golden()["short"].as_array().unwrap() {
        let text = extract(case["source"].as_str().unwrap());
        assert_eq!(
            text.ok().as_deref(),
            case["text"].as_str(),
            "{}",
            case["name"]
        );
    }
}

#[test]
fn stops_where_node_stops() {
    let golden = golden();
    for case in golden["repeated"].as_array().unwrap() {
        let count = usize::try_from(case["count"].as_u64().unwrap()).unwrap();
        let source = case["source"].as_str().unwrap().repeat(count);
        let book = json!({ "cells": [{ "cell_type": "code", "source": source }] });
        let text = extract(&book.to_string()).unwrap();
        assert_eq!(
            text.encode_utf16().count(),
            case["length"],
            "{}",
            case["name"]
        );
        let start: String = text.chars().take(40).collect();
        assert_eq!(start, case["start"], "{}", case["name"]);
        assert_eq!(end_of(&text, 80), case["end"], "{}", case["name"]);
    }
    let cells = vec![json!({}); MAX_CELLS + 1];
    let text = extract(&json!({ "cells": cells }).to_string()).unwrap();
    let expected = &golden["tooManyCells"];
    assert_eq!(text.len(), expected["length"]);
    assert_eq!(end_of(&text, 120), expected["end"]);
}
