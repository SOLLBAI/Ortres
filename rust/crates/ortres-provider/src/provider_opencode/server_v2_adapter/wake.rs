//! Port of `adapter.ts` lines 316–618 (part 2, #2627): permission rules, forms, references and
//! the texts read from native records. The interfaces at its top are in the parent module.

use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};

use super::{OPENCODE_PROVIDER, Rule};
use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_adapter_input::{
    OrchestrationV2Actor, OrchestrationV2CreationSource, ProviderAdapterV2RuntimePolicy,
    ProviderAdapterV2TurnInput, ProviderInteractionMode, RuntimeMode,
};
use crate::provider_opencode::server_adapter::active_open_code_turn::protocol_error;
use crate::provider_opencode::server_adapter::task_session_id::make_provider_ref;
use crate::server_notification::NotificationOutcome;

fn resource_rule(action: &str, resource: &str, effect: &str) -> Rule {
    Rule {
        action: action.to_owned(),
        resource: resource.to_owned(),
        effect: effect.to_owned(),
    }
}

pub fn rule(action: &str, effect: &str) -> Rule {
    resource_rule(action, "*", effect)
}

/// Last match wins: deny all threads' Ortres servers, then allow only this thread's.
fn mcp_rules(mcp_server_name: Option<&str>) -> Vec<Rule> {
    let Some(name) = mcp_server_name else {
        return Vec::new();
    };
    vec![
        rule("t3-code-*", "deny"),
        rule(&format!("{name}_*"), "allow"),
    ]
}

pub fn session_rules(
    policy: &ProviderAdapterV2RuntimePolicy,
    paths: &[Rule],
    grants: &[Rule],
    mcp_server_name: Option<&str>,
) -> Vec<Rule> {
    let mut rules = Vec::new();
    if policy.runtime_mode == RuntimeMode::FullAccess {
        rules.push(rule("*", "allow"));
    } else {
        let edit = match policy.runtime_mode {
            RuntimeMode::AutoAcceptEdits => "allow",
            _ => "ask",
        };
        rules.push(rule("shell", "ask"));
        rules.push(rule("edit", edit));
        rules.push(rule("external_directory", "ask"));
        // The thread's other folders count as workspace; `edit` still decides whether writes ask.
        // A glob character in the path would allow sibling folders, so such a root keeps asking.
        let roots = policy.workspace.iter().flat_map(|it| &it.extra_roots);
        rules.extend(roots.filter(|root| !root.contains(['*', '?'])).map(|root| {
            let root = root.strip_suffix('/').unwrap_or(root);
            resource_rule("external_directory", &format!("{root}/*"), "allow")
        }));
    }
    rules.extend_from_slice(grants);
    // Plan edits are re-allowed only for plan paths; free-tier sessions refuse denied shell/read.
    if policy.interaction_mode == ProviderInteractionMode::Plan {
        rules.push(rule("edit", "deny"));
    }
    rules.extend_from_slice(paths);
    rules.extend(mcp_rules(mcp_server_name));
    rules
}

pub fn same_rules(left: Option<&[Rule]>, right: &[Rule]) -> bool {
    left == Some(right)
}

/// Rejection without a message stops the whole execution, meaning Cancel.
pub const DECLINED: &str = "The user declined this request.";
pub const DISMISSED: &str = "The user dismissed this question. Continue without an answer.";

/// Steer before decline; otherwise the model sees only Unable to execute command and retries.
pub fn declined_note(action: &str, resources: &[String]) -> String {
    let resources = match resources {
        [] => String::new(),
        _ => format!(" ({})", resources.join(", ")),
    };
    format!(
        "The user declined the {action} request{resources}. Do not retry it; continue without it or ask the user how to proceed."
    )
}

pub fn session_grant_label(action: &str, save: &[String]) -> String {
    if save.iter().all(|pattern| pattern == "*") {
        format!("Allow every {action} request this session")
    } else {
        format!("Allow {} this session", save.join(", "))
    }
}

/// `text`.
pub fn text_or(value: Option<&str>, fallback: &str) -> String {
    value
        .map(js_trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(fallback)
        .to_owned()
}

/// `formQuestions`; the error is its `unsupported`.
pub fn form_questions(form: &Value) -> Result<Vec<Value>, String> {
    let mut questions = Vec::new();
    let fields = form["fields"].as_array().into_iter().flatten();
    for (index, field) in fields.enumerate() {
        let kind = field["type"].as_str().unwrap_or_default();
        if kind == "external" {
            return Err("a link to open".to_owned());
        }
        if kind != "string" && kind != "multiselect" {
            return Err(format!("a {kind} value"));
        }
        if field["hidden"] == true {
            return Err("a hidden field".to_owned());
        }
        if field["when"].as_array().is_some_and(|it| !it.is_empty()) {
            return Err("a field that depends on another".to_owned());
        }
        let header = text_or(field["title"].as_str(), &format!("Question {}", index + 1));
        let options: Vec<Value> = field["options"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|option| {
                let value = &option["value"];
                let label = text_or(option["label"].as_str(), &text_or(value.as_str(), "Option"));
                let description = text_or(option["description"].as_str(), &label);
                json!({ "label": label, "description": description, "value": value })
            })
            .collect();
        let multi_select = kind == "multiselect";
        let natural = |key: &str| -> Option<u64> {
            field[key]
                .as_f64()
                .filter(|value| value.is_finite() && *value >= 0.0)
                .map(|value| value.floor() as u64)
        };
        let min_selections = if multi_select {
            natural("minItems").unwrap_or(0)
        } else {
            0
        };
        let max_selections = multi_select
            .then(|| natural("maxItems"))
            .flatten()
            .filter(|max| *max > 0);
        let mut question = json!({
            "id": field["key"],
            "header": header,
            "question": text_or(field["description"].as_str(), &header),
            "options": options,
            "multiSelect": multi_select,
            "allowCustomAnswer": field["custom"] == true || options.is_empty(),
        });
        if field["required"] == true || min_selections > 0 {
            question["required"] = json!(true);
        }
        if min_selections > 1 {
            question["minSelections"] = json!(min_selections);
        }
        if let Some(max) = max_selections {
            question["maxSelections"] = json!(max);
        }
        questions.push(question);
    }
    Ok(questions)
}

/// `formAnswer`.
pub fn form_answer(form: &Value, answers: &Value) -> Map<String, Value> {
    let mut answer = Map::new();
    for field in form["fields"].as_array().into_iter().flatten() {
        let Some(key) = field["key"].as_str() else {
            continue;
        };
        let raw = &answers[key];
        let listed = raw.as_array();
        let values: Vec<&str> = listed
            .map_or(std::slice::from_ref(raw), Vec::as_slice)
            .iter()
            .filter_map(Value::as_str)
            .filter(|value| !js_trim(value).is_empty())
            .collect();
        // An explicit empty list answers an optional multiselect with "none".
        if field["type"] == "multiselect" && (listed.is_some() || !values.is_empty()) {
            answer.insert(key.to_owned(), json!(values));
        } else if !values.is_empty() {
            answer.insert(key.to_owned(), json!(values.join(", ")));
        }
    }
    answer
}

pub fn approves(decision: &str) -> bool {
    ["accept", "acceptForSession", "acceptAlways"].contains(&decision)
}

/// `permissionGone`: the errors that mean a permission request needs no answer any more.
pub const PERMISSION_GONE: [&str; 2] = ["PermissionNotFoundError", "SessionNotFoundError"];
/// `formGone`.
pub const FORM_GONE: [&str; 3] = [
    "FormNotFoundError",
    "FormAlreadySettledError",
    "SessionNotFoundError",
];

pub fn agent_paths(rules: &[Rule]) -> Vec<Rule> {
    rules
        .iter()
        .filter(|entry| {
            entry.effect == "allow"
                && entry.resource != "*"
                && (entry.action == "edit" || entry.action == "external_directory")
        })
        .cloned()
        .collect()
}

/// `ref`, strong.
pub fn native_ref(native_id: &str) -> Value {
    make_provider_ref(OPENCODE_PROVIDER, native_id, "strong")
}

/// `ref(nativeId, "weak")`.
pub fn weak_ref(native_id: &str) -> Value {
    make_provider_ref(OPENCODE_PROVIDER, native_id, "weak")
}

pub fn session_id_of(provider_thread: &Value) -> Result<String, ProviderAdapterV2Error> {
    let native_id = provider_thread["nativeThreadRef"]["nativeId"].as_str();
    native_id.map(str::to_owned).ok_or_else(|| {
        let id = provider_thread["id"].as_str().unwrap_or_default();
        protocol_error(
            OPENCODE_PROVIDER,
            format!("Provider thread {id} has no OpenCode session"),
            None,
        )
    })
}

/// `textOf`: the text parts of a message or a tool result, joined by lines.
pub fn text_of(content: &Value) -> String {
    let parts = content.as_array().into_iter().flatten();
    parts
        .filter(|part| part["type"] == "text")
        .filter_map(|part| part["text"].as_str())
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// A string member with more than whitespace in it.
pub fn string_field<'a>(record: Option<&'a Value>, key: &str) -> Option<&'a str> {
    record?
        .get(key)?
        .as_str()
        .filter(|value| !js_trim(value).is_empty())
}

pub fn report_outcome(state: Option<&str>) -> NotificationOutcome {
    match state {
        Some("completed") => NotificationOutcome::Completed,
        Some("error") => NotificationOutcome::Failed,
        Some("cancelled") => NotificationOutcome::Cancelled,
        _ => NotificationOutcome::Unknown,
    }
}

/// What a `<subagent>` element holds, or the text itself.
pub fn subagent_output(text: &str) -> &str {
    let inner = || {
        let attributes = js_trim(text).strip_prefix("<subagent")?;
        if attributes.starts_with(|it: char| it.is_ascii_alphanumeric() || it == '_') {
            return None;
        }
        let (_, body) = attributes.split_once('>')?;
        let body = body.strip_prefix('\n').unwrap_or(body);
        let body = body.strip_suffix("</subagent>")?;
        Some(body.strip_suffix('\n').unwrap_or(body))
    };
    inner().unwrap_or(text)
}

pub fn is_continuation(turn_input: &ProviderAdapterV2TurnInput) -> bool {
    turn_input.message.created_by == OrchestrationV2Actor::Agent
        && turn_input.message.creation_source == OrchestrationV2CreationSource::Provider
}

pub fn wake_turn_id(session_id: &str, attempt_id: &str) -> String {
    format!("{session_id}:wake:{attempt_id}")
}

pub fn is_wake_turn(turn: &Value) -> bool {
    let native_id = turn["nativeTurnRef"]["nativeId"].as_str();
    native_id.is_some_and(|id| id.contains(":wake:"))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn reads_what_a_subagent_element_holds() {
        assert_eq!(
            subagent_output("<subagent id=\"ses_1\">\nfirst\nsecond\n</subagent>"),
            "first\nsecond"
        );
        assert_eq!(subagent_output("<subagent></subagent>"), "");
        assert_eq!(
            subagent_output("<subagents>x</subagent>"),
            "<subagents>x</subagent>"
        );
        assert_eq!(subagent_output(" plain "), " plain ");
    }

    #[test]
    fn answers_a_form_by_field_type() {
        let form = json!({ "fields": [
            { "key": "one", "type": "string" },
            { "key": "many", "type": "multiselect" },
            { "key": "none", "type": "multiselect" },
            { "key": "blank", "type": "string" },
        ] });
        let answers = json!({ "one": ["a", "b"], "many": "c", "none": [], "blank": " " });
        assert_eq!(
            Value::Object(form_answer(&form, &answers)),
            json!({ "one": "a, b", "many": ["c"], "none": [] })
        );
    }

    #[test]
    fn carries_selection_bounds_for_multiselect_questions() {
        let questions = form_questions(&json!({ "fields": [
            {
                "key": "pair",
                "type": "multiselect",
                "title": "Pick a pair",
                "minItems": 2,
                "maxItems": 3,
                "options": [
                    { "value": "red", "label": "Red" },
                    { "value": "blue", "label": "Blue" },
                ],
            },
            {
                "key": "one",
                "type": "string",
                "title": "One",
                "minItems": 2,
                "maxItems": 3,
            },
        ] }))
        .unwrap();
        assert_eq!(questions[0]["required"], true);
        assert_eq!(questions[0]["minSelections"], 2);
        assert_eq!(questions[0]["maxSelections"], 3);
        assert_eq!(questions[1].get("minSelections"), None);
        assert_eq!(questions[1].get("maxSelections"), None);
    }

    #[test]
    fn names_the_field_a_form_cannot_show() {
        let unsupported = |field: Value| form_questions(&json!({ "fields": [field] }));
        for (field, expected) in [
            (json!({ "type": "external" }), "a link to open"),
            (json!({ "type": "number" }), "a number value"),
            (
                json!({ "type": "string", "hidden": true }),
                "a hidden field",
            ),
            (
                json!({ "type": "string", "when": [{}] }),
                "a field that depends on another",
            ),
        ] {
            assert_eq!(unsupported(field), Err(expected.to_owned()));
        }
    }
}
