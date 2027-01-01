#![allow(dead_code)]

use std::collections::HashMap;

use serde_json::{Map, Value};

use crate::settings_plain::js_trim;

pub type NullableMcpElicitationString = Option<String>;

pub type McpElicitationPersistenceDecision = String;

#[allow(non_snake_case)]
#[derive(Debug, Clone, Default, PartialEq)]
pub struct McpElicitationMetadata {
    pub app: Option<NullableMcpElicitationString>,
    pub app_name: Option<NullableMcpElicitationString>,
    pub appName: Option<NullableMcpElicitationString>,
    pub connector_name: Option<NullableMcpElicitationString>,
    pub connectorName: Option<NullableMcpElicitationString>,
    pub allowPersistentApproval: Option<Option<bool>>,
    pub persist: Option<Option<Value>>,
    pub target: Option<Option<Value>>,
    pub tool_params: Option<Option<Value>>,
}

type OneOfOptions = Vec<(String, Option<String>)>;

#[allow(non_snake_case)]
#[derive(Debug, Clone, Default, PartialEq)]
pub struct McpElicitationFormField {
    pub r#type: Option<NullableMcpElicitationString>,
    pub title: Option<NullableMcpElicitationString>,
    pub description: Option<NullableMcpElicitationString>,
    /// Absent vs present (any JSON including `null`).
    pub default: Option<Value>,
    pub r#enum: Option<Option<Vec<String>>>,
    pub enumNames: Option<Option<Vec<String>>>,
    pub oneOf: Option<Option<OneOfOptions>>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct McpElicitationForm {
    pub properties: Option<Vec<(String, McpElicitationFormField)>>,
    pub required: Option<Option<Vec<String>>>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct McpElicitationResponseInput {
    pub mode: String,
    pub requested_schema: Option<Value>,
}

fn optional_nullable_string(
    object: &Map<String, Value>,
    key: &str,
) -> Result<Option<Option<String>>, ()> {
    match object.get(key) {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(Value::String(value)) => Ok(Some(Some(value.clone()))),
        Some(_) => Err(()),
    }
}

fn optional_nullable_string_array(
    object: &Map<String, Value>,
    key: &str,
) -> Result<Option<Option<Vec<String>>>, ()> {
    match object.get(key) {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(Value::Array(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    Value::String(value) => out.push(value.clone()),
                    _ => return Err(()),
                }
            }
            Ok(Some(Some(out)))
        }
        Some(_) => Err(()),
    }
}

fn validate_nullable_string_field(object: &Map<String, Value>, key: &str) -> Result<(), ()> {
    optional_nullable_string(object, key).map(|_| ())
}

fn parse_metadata(value: &Value) -> Option<McpElicitationMetadata> {
    let object = value.as_object()?;
    let app = optional_nullable_string(object, "app").ok()?;
    let app_name = optional_nullable_string(object, "app_name").ok()?;
    let app_name_camel = optional_nullable_string(object, "appName").ok()?;
    let connector_name = optional_nullable_string(object, "connector_name").ok()?;
    let connector_name_camel = optional_nullable_string(object, "connectorName").ok()?;
    let allow_persistent = match object.get("allowPersistentApproval") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(Value::Bool(value)) => Some(Some(*value)),
        Some(_) => return None,
    };
    let persist = match object.get("persist") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(Value::String(value)) => Some(Some(Value::String(value.clone()))),
        Some(Value::Array(items)) => {
            if !items.iter().all(Value::is_string) {
                return None;
            }
            Some(Some(Value::Array(items.clone())))
        }
        Some(_) => return None,
    };
    let target = match object.get("target") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(Value::Object(target)) => {
            validate_nullable_string_field(target, "app").ok()?;
            validate_nullable_string_field(target, "name").ok()?;
            Some(Some(Value::Object(target.clone())))
        }
        Some(_) => return None,
    };
    let tool_params = match object.get("tool_params") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(Value::Object(params)) => {
            validate_nullable_string_field(params, "app").ok()?;
            validate_nullable_string_field(params, "app_name").ok()?;
            Some(Some(Value::Object(params.clone())))
        }
        Some(_) => return None,
    };
    Some(McpElicitationMetadata {
        app,
        app_name,
        appName: app_name_camel,
        connector_name,
        connectorName: connector_name_camel,
        allowPersistentApproval: allow_persistent,
        persist,
        target,
        tool_params,
    })
}

/// `isMcpElicitationMetadata`.
pub fn is_mcp_elicitation_metadata(value: &Value) -> bool {
    parse_metadata(value).is_some()
}

fn parse_form_field(value: &Value) -> Option<McpElicitationFormField> {
    let object = value.as_object()?;
    let field_type = optional_nullable_string(object, "type").ok()?;
    let title = optional_nullable_string(object, "title").ok()?;
    let description = optional_nullable_string(object, "description").ok()?;
    let default = object.get("default").cloned();
    let field_enum = optional_nullable_string_array(object, "enum").ok()?;
    let enum_names = optional_nullable_string_array(object, "enumNames").ok()?;
    let one_of = match object.get("oneOf") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(Value::Array(options)) => {
            let mut out = Vec::with_capacity(options.len());
            for option in options {
                let option = option.as_object()?;
                let const_value = match option.get("const")? {
                    Value::String(value) => value.clone(),
                    _ => return None,
                };
                let title = optional_nullable_string(option, "title").ok()?;
                out.push((const_value, title.flatten()));
            }
            Some(Some(out))
        }
        Some(_) => return None,
    };
    Some(McpElicitationFormField {
        r#type: field_type,
        title,
        description,
        default,
        r#enum: field_enum,
        enumNames: enum_names,
        oneOf: one_of,
    })
}

fn parse_form(value: &Value) -> Option<McpElicitationForm> {
    let object = value.as_object()?;
    let properties = match object.get("properties") {
        None => None,
        Some(Value::Object(properties)) => {
            let mut out = Vec::with_capacity(properties.len());
            for (key, field) in properties {
                out.push((key.clone(), parse_form_field(field)?));
            }
            Some(out)
        }
        Some(_) => return None,
    };
    let required = optional_nullable_string_array(object, "required").ok()?;
    Some(McpElicitationForm {
        properties,
        required,
    })
}

/// `isMcpElicitationForm`.
pub fn is_mcp_elicitation_form(value: &Value) -> bool {
    parse_form(value).is_some()
}

pub fn mcp_elicitation_persistence_decision(
    value: &str,
) -> Option<McpElicitationPersistenceDecision> {
    let normalized = value.to_lowercase();
    if normalized.contains("session") {
        return Some("acceptForSession".to_owned());
    }
    if normalized.contains("always")
        || normalized.contains("permanent")
        || normalized.contains("forever")
        || normalized.contains("persistent")
    {
        return Some("acceptAlways".to_owned());
    }
    None
}

fn mcp_elicitation_form_fields(payload: &Value) -> Option<McpElicitationForm> {
    let mode = payload.get("mode").and_then(Value::as_str).unwrap_or("");
    if mode == "url" {
        return None;
    }
    parse_form(payload.get("requestedSchema")?)
}

fn mcp_elicitation_field_options(field: &McpElicitationFormField) -> Vec<(String, Option<String>)> {
    if let Some(Some(options)) = &field.oneOf {
        return options.clone();
    }
    let values = match &field.r#enum {
        Some(Some(values)) => values.as_slice(),
        _ => &[],
    };
    let names = match &field.enumNames {
        Some(Some(names)) => names.as_slice(),
        _ => &[],
    };
    values
        .iter()
        .enumerate()
        .map(|(index, value)| (value.clone(), names.get(index).cloned()))
        .collect()
}

fn is_mcp_elicitation_persistence_field(key: &str, field: &McpElicitationFormField) -> bool {
    mcp_elicitation_persistence_decision(key).is_some()
        || key.to_lowercase() == "persist"
        || mcp_elicitation_persistence_decision(
            field.title.clone().flatten().unwrap_or_default().as_str(),
        )
        .is_some()
        || mcp_elicitation_persistence_decision(
            field
                .description
                .clone()
                .flatten()
                .unwrap_or_default()
                .as_str(),
        )
        .is_some()
}

fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\u{9}'..='\u{d}'
            | '\u{20}'
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}
fn matches_once_or_time_option(trimmed: &str) -> bool {
    let lowered = trimmed.to_ascii_lowercase();
    let mut rest = match ["once", "accept", "approve", "allow"]
        .iter()
        .find(|base| lowered.starts_with(*base))
    {
        Some(base) => &lowered[base.len()..],
        None => return false,
    };
    if rest.is_empty() {
        return true;
    }
    while let Some(c) = rest.chars().next() {
        if c == '_' || c == '-' || is_js_space(c) {
            rest = &rest[c.len_utf8()..];
        } else {
            break;
        }
    }
    if rest == "once" {
        return true;
    }
    if let Some(after_once) = rest.strip_prefix("once") {
        let after_separators =
            after_once.trim_start_matches(|c: char| c == '_' || c == '-' || is_js_space(c));
        if (after_once.is_empty() || after_once.len() != after_separators.len())
            && after_separators == "only"
        {
            return true;
        }
    }
    if let Some(after_this) = rest.strip_prefix("this") {
        let after_separators =
            after_this.trim_start_matches(|c: char| c == '_' || c == '-' || is_js_space(c));
        if after_this.len() != after_separators.len() && after_separators == "time" {
            return true;
        }
    }
    false
}

fn allow_chatgpt_app_name(message: &Value) -> Option<String> {
    let message = message.as_str()?;
    if message
        .chars()
        .any(|c| matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}'))
    {
        return None;
    }
    const PREFIX: &str = "allow chatgpt to use ";
    if message.len() <= PREFIX.len() || !message[..PREFIX.len()].eq_ignore_ascii_case(PREFIX) {
        return None;
    }
    let rest = &message[PREFIX.len()..];
    let without_question = rest.strip_suffix('?')?;
    if without_question.is_empty() {
        None
    } else {
        Some(without_question.to_owned())
    }
}

fn nullable_metadata_string(value: &Option<Option<String>>) -> Option<&str> {
    value.as_ref().and_then(|inner| inner.as_deref())
}

fn nested_metadata_string(target: &Option<Option<Value>>, key: &str) -> Option<String> {
    target
        .as_ref()
        .and_then(|inner| inner.as_ref())
        .and_then(|value| value.get(key))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

/// `describeMcpElicitation`: `{appName, options}`.
pub fn describe_mcp_elicitation(payload: &Value) -> Value {
    let metadata = payload
        .get("_meta")
        .filter(|value| is_mcp_elicitation_metadata(value))
        .and_then(parse_metadata);
    let app_name = metadata
        .as_ref()
        .and_then(|metadata| nullable_metadata_string(&metadata.app_name))
        .map(str::to_owned)
        .or_else(|| {
            metadata
                .as_ref()
                .and_then(|metadata| nullable_metadata_string(&metadata.appName))
                .map(str::to_owned)
        })
        .or_else(|| {
            metadata
                .as_ref()
                .and_then(|metadata| nullable_metadata_string(&metadata.app))
                .map(str::to_owned)
        })
        .or_else(|| {
            metadata
                .as_ref()
                .and_then(|metadata| nested_metadata_string(&metadata.target, "app"))
        })
        .or_else(|| {
            metadata
                .as_ref()
                .and_then(|metadata| nested_metadata_string(&metadata.target, "name"))
        })
        .or_else(|| {
            metadata
                .as_ref()
                .and_then(|metadata| nested_metadata_string(&metadata.tool_params, "app_name"))
        })
        .or_else(|| {
            metadata
                .as_ref()
                .and_then(|metadata| nested_metadata_string(&metadata.tool_params, "app"))
        })
        .or_else(|| payload.get("message").and_then(allow_chatgpt_app_name))
        .or_else(|| {
            metadata
                .as_ref()
                .and_then(|metadata| nullable_metadata_string(&metadata.connector_name))
                .map(str::to_owned)
        })
        .or_else(|| {
            metadata
                .as_ref()
                .and_then(|metadata| nullable_metadata_string(&metadata.connectorName))
                .map(str::to_owned)
        })
        .or_else(|| {
            payload
                .get("serverName")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_default();

    let mut persistence_options: HashMap<String, String> = HashMap::new();
    if let Some(persist) = metadata
        .as_ref()
        .and_then(|metadata| metadata.persist.as_ref())
    {
        match persist {
            Some(Value::String(value)) => {
                if let Some(decision) = mcp_elicitation_persistence_decision(value) {
                    persistence_options.insert(decision, String::new());
                }
            }
            Some(Value::Array(values)) => {
                for value in values {
                    if let Some(value) = value.as_str()
                        && let Some(decision) = mcp_elicitation_persistence_decision(value)
                    {
                        persistence_options.insert(decision, String::new());
                    }
                }
            }
            _ => {}
        }
    }
    if metadata
        .as_ref()
        .is_some_and(|metadata| metadata.allowPersistentApproval == Some(Some(true)))
    {
        persistence_options.insert("acceptAlways".to_owned(), String::new());
    }

    let form = mcp_elicitation_form_fields(payload);
    if let Some(properties) = form.as_ref().and_then(|form| form.properties.as_ref()) {
        for (key, field) in properties {
            for (value, label) in mcp_elicitation_field_options(field) {
                if let Some(decision) = mcp_elicitation_persistence_decision(&value) {
                    persistence_options.insert(decision, label.unwrap_or_default());
                }
            }
            if field.r#type == Some(Some("boolean".to_owned()))
                && is_mcp_elicitation_persistence_field(key, field)
            {
                persistence_options.insert(
                    "acceptAlways".to_owned(),
                    field.title.clone().flatten().unwrap_or_default(),
                );
            }
        }
    }

    let mut options: Vec<Value> = Vec::new();
    let mut push_option = |decision: &str, label: &str| {
        let mut option = Map::new();
        option.insert("decision".to_owned(), Value::String(decision.to_owned()));
        option.insert("label".to_owned(), Value::String(label.to_owned()));
        options.push(Value::Object(option));
    };
    push_option("cancel", "Cancel");
    push_option("decline", "Decline");
    if persistence_options.contains_key("acceptForSession")
        && to_mcp_elicitation_response(payload, "acceptForSession").get("action")
            == Some(&Value::String("accept".to_owned()))
    {
        let label = persistence_options
            .get("acceptForSession")
            .filter(|label| !label.is_empty())
            .cloned()
            .unwrap_or_else(|| "Always allow this session".to_owned());
        push_option("acceptForSession", &label);
    }
    if persistence_options.contains_key("acceptAlways")
        && to_mcp_elicitation_response(payload, "acceptAlways").get("action")
            == Some(&Value::String("accept".to_owned()))
    {
        let label = persistence_options
            .get("acceptAlways")
            .filter(|label| !label.is_empty())
            .cloned()
            .unwrap_or_else(|| "Always allow".to_owned());
        push_option("acceptAlways", &label);
    }
    push_option("accept", "Approve");

    let mut out = Map::new();
    out.insert("appName".to_owned(), Value::String(app_name));
    out.insert("options".to_owned(), Value::Array(options));
    Value::Object(out)
}

fn response_action(response: &Value) -> Option<&str> {
    response.get("action").and_then(Value::as_str)
}

/// The form a form-mode elicitation asks for, when approval buttons cannot fill it. Compaction and
/// other plain calls of an approval card keep the buttons.
pub fn mcp_elicitation_form(
    payload: &Value,
) -> Option<ortres_provider::server_elicitation_form::ElicitationForm> {
    if payload["mode"] != "form" {
        return None;
    }
    let schema = payload
        .get("requestedSchema")
        .filter(|schema| !schema.is_null())?;
    let message = payload["message"].as_str().unwrap_or_default();
    let form =
        ortres_provider::server_elicitation_form::parse_elicitation_form(schema, message, false)?;
    (!form.questions.is_empty()).then_some(form)
}

/// `toMcpElicitationResponse`: `{action, _meta?, content?}`.
pub fn to_mcp_elicitation_response(payload: &Value, decision: &str) -> Value {
    if decision == "decline" || decision == "cancel" {
        let mut out = Map::new();
        out.insert("action".to_owned(), Value::String(decision.to_owned()));
        return Value::Object(out);
    }
    if payload.get("mode").and_then(Value::as_str) == Some("url") {
        let mut out = Map::new();
        out.insert("action".to_owned(), Value::String("cancel".to_owned()));
        return Value::Object(out);
    }
    let persist = match decision {
        "acceptForSession" => Some("session"),
        "acceptAlways" => Some("always"),
        _ => None,
    };
    let form = mcp_elicitation_form_fields(payload);
    let mut content: Map<String, Value> = Map::new();

    if let Some(properties) = form.as_ref().and_then(|form| form.properties.as_ref()) {
        for (key, field) in properties {
            let options = mcp_elicitation_field_options(field);
            let chosen = options.iter().find(|(value, _)| match persist {
                Some(_) => mcp_elicitation_persistence_decision(value).as_deref() == Some(decision),
                None => {
                    matches_once_or_time_option(js_trim(value))
                        && mcp_elicitation_persistence_decision(value).is_none()
                }
            });
            if let Some((value, _)) = chosen {
                content.insert(key.clone(), Value::String(value.clone()));
            } else if field.r#type == Some(Some("boolean".to_owned()))
                && is_mcp_elicitation_persistence_field(key, field)
            {
                content.insert(key.clone(), Value::Bool(decision == "acceptAlways"));
            } else if let Some(default) = &field.default
                && !default.is_null()
            {
                content.insert(key.clone(), default.clone());
            }
        }
    }

    let missing_required = form
        .as_ref()
        .and_then(|form| form.required.as_ref())
        .and_then(|required| required.as_ref())
        .is_some_and(|required| required.iter().any(|key| !content.contains_key(key)));
    if missing_required {
        let mut out = Map::new();
        out.insert("action".to_owned(), Value::String("cancel".to_owned()));
        return Value::Object(out);
    }

    let mut out = Map::new();
    out.insert("action".to_owned(), Value::String("accept".to_owned()));
    if let Some(persist) = persist {
        let mut meta = Map::new();
        meta.insert("persist".to_owned(), Value::String(persist.to_owned()));
        out.insert("_meta".to_owned(), Value::Object(meta));
    }
    if form.is_some() {
        out.insert("content".to_owned(), Value::Object(content));
    }
    let _ = response_action;
    Value::Object(out)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    fn request() -> Value {
        json!({
            "mode": "form",
            "message": "Allow ChatGPT to use Safari?",
            "serverName": "computer-use",
            "threadId": "provider-thread-1",
            "turnId": "turn-1",
            "_meta": {
                "app_name": "Safari",
                "persist": ["session", "always"]
            },
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "approval": {
                        "type": "string",
                        "oneOf": [
                            {"const": "once", "title": "Allow once"},
                            {"const": "session", "title": "Allow for this session"},
                            {"const": "always", "title": "Always allow Safari"}
                        ]
                    }
                },
                "required": ["approval"]
            }
        })
    }

    #[test]
    fn preserves_the_app_name_and_advertised_persistence_choices() {
        assert_eq!(
            describe_mcp_elicitation(&request()),
            json!({
                "appName": "Safari",
                "options": [
                    {"decision": "cancel", "label": "Cancel"},
                    {"decision": "decline", "label": "Decline"},
                    {"decision": "acceptForSession", "label": "Allow for this session"},
                    {"decision": "acceptAlways", "label": "Always allow Safari"},
                    {"decision": "accept", "label": "Approve"}
                ]
            })
        );
    }

    #[test]
    fn returns_the_accepted_form_option_to_codex() {
        assert_eq!(
            to_mcp_elicitation_response(&request(), "accept"),
            json!({"action": "accept", "content": {"approval": "once"}})
        );
    }

    #[test]
    fn returns_session_scoped_approval_in_the_mcp_response() {
        assert_eq!(
            to_mcp_elicitation_response(&request(), "acceptForSession"),
            json!({
                "action": "accept",
                "_meta": {"persist": "session"},
                "content": {"approval": "session"}
            })
        );
    }

    #[test]
    fn returns_persistent_approval_in_the_mcp_response() {
        assert_eq!(
            to_mcp_elicitation_response(&request(), "acceptAlways"),
            json!({
                "action": "accept",
                "_meta": {"persist": "always"},
                "content": {"approval": "always"}
            })
        );
    }

    #[test]
    fn supports_boolean_permanent_approval_fields() {
        let boolean_request = json!({
            "mode": "form",
            "message": "Allow ChatGPT to use Safari?",
            "serverName": "computer-use",
            "threadId": "provider-thread-1",
            "turnId": "turn-1",
            "_meta": {"app_name": "Safari"},
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "always": {"type": "boolean", "title": "Always allow Safari"}
                }
            }
        });
        assert!(
            describe_mcp_elicitation(&boolean_request)["options"]
                .as_array()
                .unwrap()
                .iter()
                .any(|option| option["decision"] == "acceptAlways")
        );
        assert_eq!(
            to_mcp_elicitation_response(&boolean_request, "acceptAlways"),
            json!({
                "action": "accept",
                "_meta": {"persist": "always"},
                "content": {"always": true}
            })
        );
    }

    #[test]
    fn maps_a_required_choice_form_to_question_options() {
        let payload = json!({
            "mode": "form",
            "message": "Pick a color.",
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "color": {
                        "type": "string",
                        "title": "Color",
                        "description": "Which color?",
                        "enum": ["red", "green"],
                    },
                },
                "required": ["color"],
            },
        });
        let form = mcp_elicitation_form(&payload).expect("form");
        let question = serde_json::to_value(&form.questions[0]).unwrap();
        assert_eq!(question["header"], "Color");
        assert_eq!(question["question"], "Which color?");
        assert_eq!(question["options"][0]["label"], "red");
        assert_eq!(question["options"][1]["value"], "green");
        assert_eq!(question["allowCustomAnswer"], false);

        let answers = json!({ "color": "green" }).as_object().unwrap().clone();
        assert_eq!(
            serde_json::to_value(form.content(&answers).unwrap()).unwrap(),
            json!({ "color": "green" })
        );
        let empty = serde_json::Map::new();
        assert_eq!(form.content(&empty), None);
    }

    #[test]
    fn maps_text_and_boolean_form_fields() {
        let payload = json!({
            "mode": "form",
            "message": "Deploy?",
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "reason": { "type": "string", "title": "Reason", "description": "Why?" },
                    "confirm": { "type": "boolean", "title": "Confirm", "description": "Sure?" },
                },
                "required": ["confirm"],
            },
        });
        let form = mcp_elicitation_form(&payload).expect("form");
        let questions: Vec<Value> = form
            .questions
            .iter()
            .map(|question| serde_json::to_value(question).unwrap())
            .collect();
        let reason = questions
            .iter()
            .find(|question| question["id"] == "reason")
            .unwrap();
        let confirm = questions
            .iter()
            .find(|question| question["id"] == "confirm")
            .unwrap();
        assert_eq!(reason["options"], json!([]));
        assert_eq!(reason["required"], false);
        assert_eq!(confirm["options"][0]["label"], "true");
        assert_eq!(confirm["options"][1]["value"], "false");
        let answers = json!({ "reason": "now", "confirm": "true" })
            .as_object()
            .unwrap()
            .clone();
        assert_eq!(
            serde_json::to_value(form.content(&answers).unwrap()).unwrap(),
            json!({ "reason": "now", "confirm": true })
        );
        assert!(
            mcp_elicitation_form(&json!({ "mode": "url", "url": "https://example.com" })).is_none()
        );
    }

    #[test]
    fn preserves_valid_nullable_mcp_form_fields_and_persistence_choices() {
        let nullable_request = json!({
            "mode": "form",
            "message": "Allow ChatGPT to use Safari?",
            "serverName": "computer-use",
            "threadId": "provider-thread-1",
            "turnId": "turn-1",
            "_meta": {
                "app_name": null,
                "appName": "Safari",
                "connector_name": null,
                "persist": null,
                "target": null,
                "tool_params": null
            },
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "approval": {
                        "type": "string",
                        "title": null,
                        "description": null,
                        "default": null,
                        "enum": ["once", "always"],
                        "enumNames": null
                    }
                },
                "required": ["approval"]
            }
        });
        assert_eq!(
            describe_mcp_elicitation(&nullable_request)["appName"],
            "Safari"
        );
        assert!(
            describe_mcp_elicitation(&nullable_request)["options"]
                .as_array()
                .unwrap()
                .iter()
                .any(|option| option["decision"] == "acceptAlways")
        );
        assert_eq!(
            to_mcp_elicitation_response(&nullable_request, "acceptAlways"),
            json!({
                "action": "accept",
                "_meta": {"persist": "always"},
                "content": {"approval": "always"}
            })
        );
    }

    #[test]
    fn declines_required_form_fields_that_an_approval_prompt_cannot_collect() {
        let input_request = json!({
            "mode": "form",
            "message": "Allow ChatGPT to use Safari?",
            "serverName": "computer-use",
            "threadId": "provider-thread-1",
            "turnId": "turn-1",
            "_meta": {"app_name": "Safari", "persist": ["session", "always"]},
            "requestedSchema": {
                "type": "object",
                "properties": {"email": {"type": "string", "format": "email"}},
                "required": ["email"]
            }
        });
        assert_eq!(
            to_mcp_elicitation_response(&input_request, "accept"),
            json!({"action": "cancel"})
        );
    }

    #[test]
    fn does_not_approve_url_elicitations_without_opening_their_requested_url() {
        let url_request = json!({
            "mode": "url",
            "message": "Finish signing in to continue.",
            "serverName": "computer-use",
            "threadId": "provider-thread-1",
            "turnId": "turn-1",
            "elicitationId": "sign-in-1",
            "url": "https://example.com/authorize"
        });
        assert_eq!(
            to_mcp_elicitation_response(&url_request, "accept"),
            json!({"action": "cancel"})
        );
    }

    #[test]
    fn omits_persistence_choices_that_cannot_satisfy_required_form_fields() {
        let once_only_request = json!({
            "mode": "form",
            "message": "Allow ChatGPT to use Safari?",
            "serverName": "computer-use",
            "threadId": "provider-thread-1",
            "turnId": "turn-1",
            "_meta": {"app_name": "Safari", "persist": ["session", "always"]},
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "approval": {"type": "string", "enum": ["once"]}
                },
                "required": ["approval"]
            }
        });
        assert_eq!(
            describe_mcp_elicitation(&once_only_request)["options"],
            json!([
                {"decision": "cancel", "label": "Cancel"},
                {"decision": "decline", "label": "Decline"},
                {"decision": "accept", "label": "Approve"}
            ])
        );
    }
}
