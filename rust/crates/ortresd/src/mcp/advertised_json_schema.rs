#![allow(dead_code)]

//! Port of `apps/server/src/mcp/advertisedJsonSchema.ts`. It takes the schema
//! `Tool.getJsonSchema` would give.

use ortres_shared::js_json::stringify;
use serde_json::{Map, Value, json};

type JsonObject = Map<String, Value>;

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

fn is_type(value: &Value, name: &str) -> bool {
    value.get("type").and_then(Value::as_str) == Some(name)
}

fn is_null_schema(value: &Value) -> bool {
    is_type(value, "null") && value.as_object().is_some_and(|object| object.len() == 1)
}

fn bare_any_of(value: &Value) -> Option<&Vec<Value>> {
    let object = value.as_object().filter(|object| object.len() == 1)?;
    object.get("anyOf")?.as_array()
}

/// A `Schema.fromJsonString` fallback. Advertised beside object shapes, it invites stringified
/// input.
fn is_json_string_schema(value: &Value) -> bool {
    is_type(value, "string")
        && value.get("contentMediaType").and_then(Value::as_str) == Some("application/json")
}

fn is_safe_integer_bound(key: &str, value: &Value) -> bool {
    let bound = match key {
        "maximum" => MAX_SAFE_INTEGER,
        "minimum" => -MAX_SAFE_INTEGER,
        _ => return false,
    };
    value.as_f64() == Some(bound)
}

/// Gemini rejects function declarations whose enums hold anything but strings.
fn is_non_string_enum(key: &str, value: &Value) -> bool {
    key == "enum"
        && value
            .as_array()
            .is_some_and(|items| items.iter().any(|item| !item.is_string()))
}

fn tag_of<'a>(branch: &'a JsonObject, key: &str) -> Option<&'a Value> {
    match branch
        .get("properties")?
        .get(key)?
        .get("enum")?
        .as_array()?
        .as_slice()
    {
        [only] => Some(only),
        _ => None,
    }
}

/// `String(value)`, for the string tags an enum holds.
fn tag_text(tag: Option<&Value>) -> String {
    match tag {
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
        None => "undefined".to_owned(),
    }
}

fn properties_of(object: &JsonObject) -> Option<&JsonObject> {
    object.get("properties").and_then(Value::as_object)
}

/// One object for a tagged union of objects: each property once, the tag listing every value.
fn merge_tagged_objects(branches: &[Value]) -> Option<JsonObject> {
    if branches.len() < 2 {
        return None;
    }
    let objects: Vec<&JsonObject> = branches
        .iter()
        .filter(|branch| {
            is_type(branch, "object") && branch.get("properties").is_some_and(Value::is_object)
        })
        .filter_map(Value::as_object)
        .collect();
    if objects.len() != branches.len() {
        return None;
    }
    let tag = properties_of(objects.first()?)?.keys().find(|key| {
        let values: Vec<Option<&Value>> =
            objects.iter().map(|object| tag_of(object, key)).collect();
        values.iter().enumerate().all(|(index, value)| {
            value.is_some_and(|value| {
                value.is_object() || value.is_array() || !values[..index].contains(&Some(value))
            })
        })
    })?;
    let tags: Vec<Value> = objects
        .iter()
        .filter_map(|object| tag_of(object, tag).cloned())
        .collect();
    let mut properties = JsonObject::new();
    properties.insert(tag.clone(), json!({ "type": "string", "enum": tags }));
    for object in &objects {
        for (name, property) in properties_of(object)? {
            if name == tag {
                continue;
            }
            let Some(seen) = properties.get(name) else {
                properties.insert(name.clone(), property.clone());
                continue;
            };
            let text = stringify(property).ok();
            if stringify(seen).ok() == text {
                continue;
            }
            let mut options = bare_any_of(seen).map_or_else(|| vec![seen.clone()], Clone::clone);
            if !options.iter().any(|option| stringify(option).ok() == text) {
                options.push(property.clone());
                properties.insert(name.clone(), json!({ "anyOf": options }));
            }
        }
    }
    let required: Vec<&[Value]> = objects
        .iter()
        .map(|object| {
            object
                .get("required")
                .and_then(Value::as_array)
                .map_or(&[][..], Vec::as_slice)
        })
        .collect();
    let is_tag = |name: &Value| name.as_str() == Some(tag.as_str());
    let (first, others) = required.split_first()?;
    let required_by_all: Vec<&Value> = first
        .iter()
        .filter(|name| !is_tag(name) && others.iter().all(|required| required.contains(name)))
        .collect();
    // Merging drops each tag's own required fields, so the tag says which they are.
    let own: Vec<Vec<&Value>> = required
        .iter()
        .map(|required| {
            required
                .iter()
                .filter(|name| !is_tag(name) && !required_by_all.contains(name))
                .collect()
        })
        .collect();
    let per_tag: Vec<String> = objects
        .iter()
        .zip(&own)
        .filter(|(_, own)| !own.is_empty())
        .map(|(object, own)| {
            let names: Vec<String> = own
                .iter()
                .map(|name| format!("`{}`", tag_text(Some(name))))
                .collect();
            format!(
                "`{}` requires {}.",
                tag_text(tag_of(object, tag)),
                names.join(", ")
            )
        })
        .collect();
    if !per_tag.is_empty()
        && let Some(property) = properties.get_mut(tag).and_then(Value::as_object_mut)
    {
        property.insert("description".to_owned(), Value::from(per_tag.join(" ")));
    }
    let conditional: Vec<Value> = objects
        .iter()
        .zip(&own)
        .map(|(object, own)| {
            let mut when = JsonObject::new();
            when.insert(tag.clone(), json!({ "const": tag_of(object, tag) }));
            let required: Vec<Value> = std::iter::once(Value::from(tag.as_str()))
                .chain(own.iter().map(|name| (*name).clone()))
                .collect();
            json!({ "if": { "properties": when }, "required": required })
        })
        .collect();
    let required: Vec<Value> = std::iter::once(Value::from(tag.as_str()))
        .chain(required_by_all.into_iter().cloned())
        .collect();
    let mut merged = JsonObject::new();
    merged.insert("type".to_owned(), Value::from("object"));
    merged.insert("properties".to_owned(), Value::Object(properties));
    merged.insert("required".to_owned(), Value::Array(required));
    merged.insert("allOf".to_owned(), Value::Array(conditional));
    Some(merged)
}

fn compact(schema: &Value, optional: bool) -> Value {
    let object = match schema {
        Value::Array(items) => {
            return Value::Array(items.iter().map(|item| compact(item, false)).collect());
        }
        Value::Object(object) => object,
        other => return other.clone(),
    };
    let required: &[Value] = object
        .get("required")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let is_required = |name: &str| required.iter().any(|item| item.as_str() == Some(name));
    let mut result = JsonObject::new();
    for (key, value) in object {
        if (key == "additionalProperties" && value == &Value::Bool(true))
            || is_safe_integer_bound(key, value)
            || is_non_string_enum(key, value)
        {
            continue;
        }
        let compacted = match value {
            Value::Object(properties) if key == "properties" => Value::Object(
                properties
                    .iter()
                    .map(|(name, property)| (name.clone(), compact(property, !is_required(name))))
                    .collect(),
            ),
            _ => compact(value, false),
        };
        result.insert(key.clone(), compacted);
    }
    let Some(any_of) = result.get("anyOf").and_then(Value::as_array) else {
        return Value::Object(result);
    };
    let branches: Vec<Value> = any_of
        .iter()
        .flat_map(|branch| {
            bare_any_of(branch).map_or_else(|| std::slice::from_ref(branch), Vec::as_slice)
        })
        .filter(|branch| !(optional && is_null_schema(branch)) && !is_json_string_schema(branch))
        .cloned()
        .collect();
    let only = match branches.as_slice() {
        [only] => only.as_object().cloned(),
        _ => merge_tagged_objects(&branches),
    };
    let rest = result.into_iter().filter(|(key, _)| key != "anyOf");
    // `{ ...only, ...rest }` keeps the place of a key both have.
    let merged = match only {
        Some(mut only) => {
            only.extend(rest);
            only
        }
        None => {
            let mut rest: JsonObject = rest.collect();
            rest.insert("anyOf".to_owned(), Value::Array(branches));
            rest
        }
    };
    Value::Object(merged)
}

/// `advertisedJsonSchema`: drops `additionalProperties: true`, safe-integer bounds, nested
/// `anyOf`, JSON-string fallbacks and the `null` branch of optional properties, and makes a tagged
/// union of objects one object.
pub fn advertised_json_schema(schema: &Value) -> Value {
    compact(schema, false)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::mcp::mcp_tool_access::LINKED_ENVIRONMENT_TOOLS;

    fn golden() -> Vec<Value> {
        serde_json::from_str(include_str!(
            "../../../../fixtures/golden/mcp_parts/advertised_json_schema.json"
        ))
        .unwrap()
    }

    fn advertised(name: &str) -> Value {
        let golden = golden();
        let tool = golden.iter().find(|tool| tool["name"] == name).unwrap();
        advertised_json_schema(&tool["input"])
    }

    /// The `example` case of the TypeScript test is `drops JSON noise, merges tagged unions, and
    /// keeps null where it is required`.
    #[test]
    fn answers_as_typescript_does_for_every_tool_of_the_catalog() {
        let golden = golden();
        for tool in &golden {
            // As text, so the order of the keys counts.
            assert_eq!(
                advertised_json_schema(&tool["input"]).to_string(),
                tool["output"].to_string(),
                "{}",
                tool["name"]
            );
        }
        let names: Vec<&str> = golden
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        for listed in crate::mcp_tools::listed_tools() {
            assert!(names.contains(&listed.name.as_str()), "{}", listed.name);
        }
        let mut linked: Vec<&str> = golden
            .iter()
            .filter(|tool| tool["linked"] == true)
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        let mut ported = LINKED_ENVIRONMENT_TOOLS;
        linked.sort_unstable();
        ported.sort_unstable();
        assert_eq!(linked, ported);
    }

    #[test]
    fn advertises_only_string_enum_values_which_gemini_requires() {
        fn collect(node: &Value, values: &mut Vec<Value>) {
            match node {
                Value::Array(items) => items.iter().for_each(|item| collect(item, values)),
                Value::Object(object) => {
                    for (key, value) in object {
                        match value.as_array().filter(|_| key == "enum") {
                            Some(items) => values.extend(items.iter().cloned()),
                            None => collect(value, values),
                        }
                    }
                }
                _ => {}
            }
        }
        let mut values = Vec::new();
        collect(&advertised("t3_theme_set"), &mut values);
        assert!(values.iter().all(Value::is_string));
    }

    /// The decoding half of the TypeScript case belongs to `toolkits/project/tools.rs`.
    #[test]
    fn advertises_base_ref_as_required_for_worktree_launch() {
        let schema = advertised("t3_thread_launch");
        let strategy = &schema["properties"]["workspaceStrategy"];
        assert_eq!(strategy["required"], json!(["type"]));
        assert!(strategy["allOf"].as_array().unwrap().iter().any(|branch| {
            branch["if"]["properties"] == json!({ "type": { "const": "worktree" } })
                && branch["required"] == json!(["type", "baseRef"])
        }));
    }
}
