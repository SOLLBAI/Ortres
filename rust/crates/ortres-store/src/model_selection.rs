use serde_json::{Map, Value};

use crate::payload_scalars::{js_trim, provider_slug, trimmed_non_empty};

fn array_index_rank(key: &str) -> Option<u32> {
    if key.is_empty() || key.len() > 10 || (key.len() > 1 && key.starts_with('0')) {
        return None;
    }
    if !key.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let value = key.parse::<u32>().ok()?;
    if value == u32::MAX { None } else { Some(value) }
}

fn parse_options_array(items: &[Value]) -> Option<Vec<Value>> {
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let object = item.as_object()?;
        let id = trimmed_non_empty(object.get("id")?)?;
        let raw_value = object.get("value")?;
        let value = match raw_value {
            Value::String(_) => Value::String(trimmed_non_empty(raw_value)?),
            Value::Bool(flag) => Value::Bool(*flag),
            _ => return None,
        };
        let mut selection = Map::new();
        selection.insert("id".to_owned(), Value::String(id));
        selection.insert("value".to_owned(), value);
        out.push(Value::Object(selection));
    }
    Some(out)
}

fn parse_legacy_options(record: &Map<String, Value>) -> Vec<Value> {
    let mut ranked: Vec<(Option<u32>, usize, &String, &Value)> = record
        .iter()
        .enumerate()
        .map(|(index, (key, value))| (array_index_rank(key), index, key, value))
        .collect();
    ranked.sort_by_key(|(rank, index, _, _)| (rank.is_none(), rank.unwrap_or(0), *index));
    let mut out = Vec::new();
    for (_, _, raw_key, raw_value) in ranked {
        let id = js_trim(raw_key);
        if id.is_empty() {
            continue;
        }
        let value = match raw_value {
            Value::String(text) => {
                let trimmed = js_trim(text);
                if trimmed.is_empty() {
                    continue;
                }
                Value::String(trimmed.to_owned())
            }
            Value::Bool(flag) => Value::Bool(*flag),
            _ => continue,
        };
        let mut selection = Map::new();
        selection.insert("id".to_owned(), Value::String(id.to_owned()));
        selection.insert("value".to_owned(), value);
        out.push(Value::Object(selection));
    }
    out
}

/// `ModelSelection` decode then encode. `None` when Node would reject the value.
pub fn normalize_model_selection(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let instance_source = match object.get("instanceId") {
        Some(instance_id) => instance_id,
        None => match object.get("provider") {
            Some(provider) if provider.is_string() => provider,
            _ => return None,
        },
    };
    let instance_id = provider_slug(instance_source)?;
    let model = trimmed_non_empty(object.get("model")?)?;
    let options = match object.get("options") {
        None => None,
        Some(option) if option.is_null() => None,
        Some(Value::Array(items)) => Some(parse_options_array(items)?),
        Some(Value::Object(record)) => Some(parse_legacy_options(record)),
        Some(_) => return None,
    };
    let mut out = Map::new();
    out.insert("instanceId".to_owned(), Value::String(instance_id));
    out.insert("model".to_owned(), Value::String(model));
    if let Some(options) = options {
        out.insert("options".to_owned(), Value::Array(options));
    }
    Some(Value::Object(out))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    fn check(input: Value, expected: Option<Value>) {
        let actual = normalize_model_selection(&input);
        match expected {
            Some(expected) => assert_eq!(
                serde_json::to_string(&actual.expect("decodes")).expect("serializes"),
                serde_json::to_string(&expected).expect("serializes"),
                "input: {input}"
            ),
            None => assert_eq!(actual, None, "input: {input}"),
        }
    }

    #[test]
    fn decodes_model_selections() {
        check(
            json!({"instanceId": "codex", "model": "gpt-5"}),
            Some(json!({"instanceId": "codex", "model": "gpt-5"})),
        );
        check(
            json!({"provider": "claudeAgent", "model": " opus "}),
            Some(json!({"instanceId": "claudeAgent", "model": "opus"})),
        );
        check(
            json!({"provider": "claudeAgent", "instanceId": "claude2", "model": "opus"}),
            Some(json!({"instanceId": "claude2", "model": "opus"})),
        );
        check(json!({"model": "x"}), None);
        check(
            json!({"instanceId": "codex", "model": "gpt-5", "options": null}),
            Some(json!({"instanceId": "codex", "model": "gpt-5"})),
        );
        check(
            json!({
                "instanceId": "codex",
                "model": "gpt-5",
                "options": [
                    {"id": " effort ", "value": " high "},
                    {"id": "fast", "value": true}
                ]
            }),
            Some(json!({
                "instanceId": "codex",
                "model": "gpt-5",
                "options": [
                    {"id": "effort", "value": "high"},
                    {"id": "fast", "value": true}
                ]
            })),
        );
        check(
            json!({
                "instanceId": "codex",
                "model": "gpt-5",
                "options": {
                    "effort": " high ",
                    "": "x",
                    "fast": false,
                    "n": 3,
                    "blank": "  "
                }
            }),
            Some(json!({
                "instanceId": "codex",
                "model": "gpt-5",
                "options": [
                    {"id": "effort", "value": "high"},
                    {"id": "fast", "value": false}
                ]
            })),
        );
        check(
            json!({
                "instanceId": "codex",
                "model": "gpt-5",
                "options": [{"id": "e", "value": 3}]
            }),
            None,
        );
        check(
            json!({"instanceId": "codex", "model": "gpt-5", "options": "bad"}),
            None,
        );
        check(
            json!({"model": "gpt-5", "instanceId": "codex", "extra": 1}),
            Some(json!({"instanceId": "codex", "model": "gpt-5"})),
        );
        check(json!({"provider": 5, "model": "m"}), None);
        check(json!({"instanceId": "codex", "model": "  "}), None);
        check(
            json!({
                "instanceId": "codex",
                "model": "m",
                "options": {"z": "a", " k ": "b", "1": "c", "0": true}
            }),
            Some(json!({
                "instanceId": "codex",
                "model": "m",
                "options": [
                    {"id": "0", "value": true},
                    {"id": "1", "value": "c"},
                    {"id": "z", "value": "a"},
                    {"id": "k", "value": "b"}
                ]
            })),
        );
    }
}
