//! `server.probe` (apps/server/src/ws.ts).

use serde_json::{Value, json};

/// The method takes an empty struct: any object decodes.
pub fn is_valid_input(payload: &Value) -> bool {
    payload.is_object()
}

pub fn answer() -> Value {
    json!({ "serverTime": crate::provider::unavailable_provider_snapshot::now_iso() })
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    /// `value` with its `serverTime` checked to be `DateTime.formatIso`'s shape, then masked.
    fn masked(mut value: Value) -> Value {
        let time = value["serverTime"].as_str().expect("serverTime");
        let shape: String = time
            .chars()
            .map(|c| if c.is_ascii_digit() { '0' } else { c })
            .collect();
        assert_eq!(shape, "0000-00-00T00:00:00.000Z", "{time}");
        value["serverTime"] = json!("<now>");
        value
    }

    #[test]
    fn answers_like_node_for_every_recorded_case() {
        let cases: Vec<Value> = serde_json::from_str(include_str!(
            "../../../fixtures/golden/server.probe/cases.json"
        ))
        .expect("cases");
        let node: Vec<Value> = include_str!("../../../fixtures/golden/server.probe/node.ndjson")
            .lines()
            .map(|line| serde_json::from_str(line).expect("golden line"))
            .collect();
        assert_eq!(cases.len(), node.len());
        for (case, expected) in cases.iter().zip(node) {
            // The client sends `{}` for an omitted payload.
            let payload = case.get("payload").cloned().unwrap_or_else(|| json!({}));
            assert!(is_valid_input(&payload));
            assert_eq!(case["name"], expected["name"]);
            assert_eq!(masked(answer()), masked(expected["exit"]["ok"].clone()));
        }
    }
}
