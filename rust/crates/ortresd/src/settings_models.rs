#![allow(dead_code)]
//! The model selection and project script fields of `settings.json`, ported from the
//! schemas in `packages/contracts/src/{settings,modelSelection,model,project}.ts`.

use std::collections::HashSet;

use serde_json::{Map, Value};

use crate::settings_plain::{provider_instance_id, trimmed_non_empty};

const SCRIPT_ICONS: [&str; 6] = ["play", "test", "lint", "configure", "build", "debug"];

/// `ModelSelection` decoded and encoded, or `None`.
pub(crate) fn model_selection(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    // Node rewrites a `provider` key to `instanceId`; this port declines that old format.
    if object.contains_key("provider") {
        return None;
    }
    let instance_id = provider_instance_id(object.get("instanceId")?)?;
    let model = trimmed_non_empty(object.get("model")?)?;
    let mut output = Map::new();
    output.insert("instanceId".to_string(), Value::String(instance_id));
    output.insert("model".to_string(), Value::String(model));
    match object.get("options") {
        None | Some(Value::Null) => {}
        Some(Value::Array(items)) => {
            let mut options = Vec::with_capacity(items.len());
            for item in items {
                let item = item.as_object()?;
                let id = trimmed_non_empty(item.get("id")?)?;
                let raw = item.get("value")?;
                let value = match raw {
                    Value::Bool(flag) => Value::Bool(*flag),
                    Value::String(_) => Value::String(trimmed_non_empty(raw)?),
                    _ => return None,
                };
                let mut option = Map::new();
                option.insert("id".to_string(), Value::String(id));
                option.insert("value".to_string(), value);
                options.push(Value::Object(option));
            }
            output.insert("options".to_string(), Value::Array(options));
        }
        // An options object is the old format Node rewrites to an array; decline it too.
        Some(_) => return None,
    }
    Some(Value::Object(output))
}

fn optional_bool(object: &Map<String, Value>, key: &str) -> Option<Option<bool>> {
    match object.get(key) {
        None => Some(None),
        Some(value) => value.as_bool().map(Some),
    }
}

/// One `ProjectScript` decoded and encoded, or `None`.
pub(crate) fn project_script(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let id = trimmed_non_empty(object.get("id")?)?;
    let name = trimmed_non_empty(object.get("name")?)?;
    let command = trimmed_non_empty(object.get("command")?)?;
    let icon = object.get("icon")?.as_str()?;
    if !SCRIPT_ICONS.contains(&icon) {
        return None;
    }
    let run_on_worktree_create = object.get("runOnWorktreeCreate")?.as_bool()?;
    let run_on_settle = optional_bool(object, "runOnSettle")?;
    let stop_on_settle = optional_bool(object, "stopOnSettle")?;
    let async_flag = optional_bool(object, "async")?;
    let preview_url = match object.get("previewUrl") {
        None => None,
        Some(value) => Some(trimmed_non_empty(value)?),
    };
    let auto_open_preview = optional_bool(object, "autoOpenPreview")?;

    let mut output = Map::new();
    output.insert("id".to_string(), Value::String(id));
    output.insert("name".to_string(), Value::String(name));
    output.insert("command".to_string(), Value::String(command));
    output.insert("icon".to_string(), Value::String(icon.to_string()));
    output.insert(
        "runOnWorktreeCreate".to_string(),
        Value::Bool(run_on_worktree_create),
    );
    if let Some(value) = run_on_settle {
        output.insert("runOnSettle".to_string(), Value::Bool(value));
    }
    if let Some(value) = stop_on_settle {
        output.insert("stopOnSettle".to_string(), Value::Bool(value));
    }
    if let Some(value) = async_flag {
        output.insert("async".to_string(), Value::Bool(value));
    }
    if let Some(value) = preview_url {
        output.insert("previewUrl".to_string(), Value::String(value));
    }
    if let Some(value) = auto_open_preview {
        output.insert("autoOpenPreview".to_string(), Value::Bool(value));
    }
    Some(Value::Object(output))
}

fn nullable_model_selection(value: Option<&Value>) -> Option<Value> {
    match value {
        None | Some(Value::Null) => Some(Value::Null),
        Some(other) => model_selection(other),
    }
}

fn scripts_array(value: &Value) -> Option<Value> {
    let items = value.as_array()?;
    let mut scripts = Vec::with_capacity(items.len());
    for item in items {
        scripts.push(project_script(item)?);
    }
    Some(Value::Array(scripts))
}

fn project_script_overrides(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let mut output = Map::new();
    let mut seen: HashSet<String> = HashSet::new();
    for (raw_key, raw_value) in object {
        let key = trimmed_non_empty(&Value::String(raw_key.clone()))?;
        // Node puts integer-like keys first and merges keys that trim alike; decline both.
        if key.bytes().all(|byte| byte.is_ascii_digit()) || !seen.insert(key.clone()) {
            return None;
        }
        let scripts = match raw_value {
            Value::Null => Value::Null,
            Value::Array(_) => scripts_array(raw_value)?,
            _ => return None,
        };
        output.insert(key, scripts);
    }
    Some(Value::Object(output))
}

fn default_text_generation_model() -> Value {
    let mut option = Map::new();
    option.insert(
        "id".to_string(),
        Value::String("reasoningEffort".to_string()),
    );
    option.insert("value".to_string(), Value::String("low".to_string()));
    let mut selection = Map::new();
    selection.insert("instanceId".to_string(), Value::String("codex".to_string()));
    selection.insert("model".to_string(), Value::String("gpt-6-luna".to_string()));
    selection.insert(
        "options".to_string(),
        Value::Array(vec![Value::Object(option)]),
    );
    Value::Object(selection)
}

/// The model selection and project script fields of `PersistedServerSettings`, in the order
/// of `ServerSettings`.
pub fn decode_model_fields(file: &Map<String, Value>) -> Option<Vec<(&'static str, Value)>> {
    let fields: Vec<(&'static str, Value)> = vec![
        (
            "speechPostProcessingModelSelection",
            nullable_model_selection(file.get("speechPostProcessingModelSelection"))?,
        ),
        (
            "defaultProjectScripts",
            match file.get("defaultProjectScripts") {
                None => Value::Array(Vec::new()),
                Some(value) => scripts_array(value)?,
            },
        ),
        (
            "projectScriptOverrides",
            match file.get("projectScriptOverrides") {
                None => Value::Object(Map::new()),
                Some(value) => project_script_overrides(value)?,
            },
        ),
        (
            "defaultModelSelection",
            nullable_model_selection(file.get("defaultModelSelection"))?,
        ),
        (
            "fallbackModelSelection",
            nullable_model_selection(file.get("fallbackModelSelection"))?,
        ),
        (
            "textGenerationModelSelection",
            match file.get("textGenerationModelSelection") {
                None => default_text_generation_model(),
                Some(value) => model_selection(value)?,
            },
        ),
        (
            "sourceControlWriterModelSelection",
            nullable_model_selection(file.get("sourceControlWriterModelSelection"))?,
        ),
        (
            "reviewGuideModelSelection",
            nullable_model_selection(file.get("reviewGuideModelSelection"))?,
        ),
    ];
    Some(fields)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::{Map, Value, json};

    use super::decode_model_fields;

    fn encoded(input: Value) -> Option<String> {
        let file: Map<String, Value> = input.as_object()?.clone();
        let fields = decode_model_fields(&file)?;
        let output: Map<String, Value> = fields
            .into_iter()
            .map(|(name, value)| (name.to_string(), value))
            .collect();
        Some(serde_json::to_string(&Value::Object(output)).unwrap())
    }

    fn parse(text: &str) -> Value {
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn defaults_for_an_empty_file() {
        assert_eq!(
            encoded(json!({})),
            Some(
                r#"{"speechPostProcessingModelSelection":null,"defaultProjectScripts":[],"projectScriptOverrides":{},"defaultModelSelection":null,"fallbackModelSelection":null,"textGenerationModelSelection":{"instanceId":"codex","model":"gpt-6-luna","options":[{"id":"reasoningEffort","value":"low"}]},"sourceControlWriterModelSelection":null,"reviewGuideModelSelection":null}"#
                    .to_string()
            )
        );
    }

    #[test]
    fn decodes_the_fixture() {
        let input = parse(
            r#"{"speechPostProcessingModelSelection":{"instanceId":"x-1_a","model":"m"},"defaultProjectScripts":[{"command":" vp dev ","id":" dev ","name":"Dev","icon":"play","runOnWorktreeCreate":false,"previewUrl":" http://localhost:5173 ","async":true,"extra":1}],"projectScriptOverrides":{" p ":null,"q":[{"id":"t","name":"Test","command":"vp test","icon":"test","runOnWorktreeCreate":true,"stopOnSettle":false}]},"defaultModelSelection":{"model":" gpt-5 ","instanceId":" codex ","x":1},"fallbackModelSelection":{"instanceId":"codex","model":"m","options":null},"textGenerationModelSelection":{"instanceId":"claudeAgent","model":"haiku","options":[{"value":" high ","id":" effort ","z":1},{"id":"fast","value":true}]},"sourceControlWriterModelSelection":null,"reviewGuideModelSelection":{"instanceId":"codex","model":"m","options":[]}}"#,
        );
        assert_eq!(
            encoded(input),
            Some(
                r#"{"speechPostProcessingModelSelection":{"instanceId":"x-1_a","model":"m"},"defaultProjectScripts":[{"id":"dev","name":"Dev","command":"vp dev","icon":"play","runOnWorktreeCreate":false,"async":true,"previewUrl":"http://localhost:5173"}],"projectScriptOverrides":{"p":null,"q":[{"id":"t","name":"Test","command":"vp test","icon":"test","runOnWorktreeCreate":true,"stopOnSettle":false}]},"defaultModelSelection":{"instanceId":"codex","model":"gpt-5"},"fallbackModelSelection":{"instanceId":"codex","model":"m"},"textGenerationModelSelection":{"instanceId":"claudeAgent","model":"haiku","options":[{"id":"effort","value":"high"},{"id":"fast","value":true}]},"sourceControlWriterModelSelection":null,"reviewGuideModelSelection":{"instanceId":"codex","model":"m","options":[]}}"#
                    .to_string()
            )
        );
    }

    #[test]
    fn rejects_values_that_node_decode_rejects() {
        let cases = [
            r#"{"textGenerationModelSelection":null}"#,
            r#"{"fallbackModelSelection":{"instanceId":"codex","model":" "}}"#,
            r#"{"defaultModelSelection":{"instanceId":"1codex","model":"m"}}"#,
            r#"{"defaultModelSelection":{"instanceId":"codex","model":"m","options":[{"id":"e","value":1}]}}"#,
            r#"{"defaultProjectScripts":[{"id":"d","name":"D","command":"c","icon":"rocket","runOnWorktreeCreate":false}]}"#,
            r#"{"defaultProjectScripts":[{"id":"d","name":"D","command":"c","icon":"play"}]}"#,
            r#"{"defaultProjectScripts":[{"id":"d","name":"D","command":"c","icon":"play","runOnWorktreeCreate":true,"runOnSettle":null}]}"#,
        ];
        for text in cases {
            assert_eq!(encoded(parse(text)), None, "input {text}");
        }
    }

    #[test]
    fn declines_old_formats_that_node_rewrites() {
        let cases = [
            r#"{"defaultModelSelection":{"provider":"codex","model":"m"}}"#,
            r#"{"defaultModelSelection":{"instanceId":"codex","model":"m","options":{"effort":"high"}}}"#,
        ];
        for text in cases {
            assert_eq!(encoded(parse(text)), None, "input {text}");
        }
    }
}
