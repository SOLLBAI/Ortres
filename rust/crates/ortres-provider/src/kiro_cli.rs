use serde_json::{Map, Value, json};

pub const KIRO_AGENT_CONFIG_ID: &str = "mode";
pub const KIRO_DEFAULT_MODEL_SLUG: &str = "default";
pub const KIRO_FALLBACK_DEFAULT_MODEL: &str = "auto";
pub const KIRO_ACP_ARGS: [&str; 3] = ["acp", "--agent-engine=v3", "--auth-method=cli"];

/// Exit code and stdout of a finished CLI run.
pub struct CliOutput<'a> {
    pub code: i32,
    pub stdout: &'a str,
}

fn is_js_whitespace(c: char) -> bool {
    c.is_whitespace() || c == '\u{feff}'
}

fn trim(text: &str) -> &str {
    text.trim_matches(is_js_whitespace)
}

fn trim_start(text: &str) -> &str {
    text.trim_start_matches(is_js_whitespace)
}

/// `kiro-cli` unless `binary_path` is a non-empty string. Returns `(command, args)`.
pub fn kiro_acp_command(binary_path: Option<&str>) -> (String, Vec<String>) {
    let command = binary_path
        .filter(|path| !path.is_empty())
        .unwrap_or("kiro-cli")
        .to_owned();
    let args = KIRO_ACP_ARGS.iter().map(|arg| (*arg).to_owned()).collect();
    (command, args)
}

/// The decoded first-line account: `(accountType, email)`.
fn decode_whoami_account(stdout: &str) -> Option<(Option<String>, Option<String>)> {
    let first_line = trim_start(stdout).split('\n').next().unwrap_or("");
    let parsed: Value = serde_json::from_str(trim(first_line)).ok()?;
    let obj = parsed.as_object()?;
    let account_type = match obj.get("accountType") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) => Some(value.clone()),
        Some(_) => return None,
    };
    let email = match obj.get("email") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) => Some(value.clone()),
        Some(_) => return None,
    };
    Some((account_type, email))
}

/// `api_key_env` is the value of the `KIRO_API_KEY` environment variable, if set.
/// Returns a `ServerProviderAuth` JSON object.
pub fn kiro_auth_from_whoami(output: Option<&CliOutput>, api_key_env: Option<&str>) -> Value {
    let Some(output) = output else {
        return json!({"status": "unknown"});
    };
    if output.code != 0 {
        return if output.stdout.contains("\"account\":null") {
            json!({"status": "unauthenticated"})
        } else {
            json!({"status": "unknown"})
        };
    }
    let account = decode_whoami_account(output.stdout);
    let api_key_env_set = api_key_env.is_some_and(|value| !trim(value).is_empty());
    if account
        .as_ref()
        .and_then(|(account_type, _)| account_type.as_deref())
        == Some("ApiKey")
        || api_key_env_set
    {
        return json!({
            "status": "authenticated",
            "type": "api_key",
            "label": "Kiro API key",
        });
    }
    let mut auth = Map::new();
    auth.insert(
        "status".to_owned(),
        Value::String("authenticated".to_owned()),
    );
    auth.insert("label".to_owned(), Value::String("Kiro account".to_owned()));
    if let Some((_, Some(email))) = &account
        && !email.is_empty()
    {
        auth.insert("email".to_owned(), Value::String(email.clone()));
    }
    Value::Object(auth)
}

const CLAUDE_EFFORT_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
const CLAUDE_4_6_EFFORT_LEVELS: [&str; 4] = ["low", "medium", "high", "max"];
const GPT_5_6_EFFORT_LEVELS: [&str; 6] = ["none", "low", "medium", "high", "xhigh", "max"];
const KIMI_K3_EFFORT_LEVELS: [&str; 3] = ["low", "high", "max"];

fn kiro_model_effort(model_id: &str) -> Option<(&'static [&'static str], &'static str)> {
    match model_id {
        "claude-fable-5.1" => Some((&CLAUDE_EFFORT_LEVELS, "high")),
        "claude-opus-5.5" => Some((&CLAUDE_EFFORT_LEVELS, "medium")),
        "claude-opus-5" => Some((&CLAUDE_EFFORT_LEVELS, "high")),
        "claude-opus-4.8" => Some((&CLAUDE_EFFORT_LEVELS, "high")),
        "claude-opus-4.7" => Some((&CLAUDE_EFFORT_LEVELS, "xhigh")),
        "claude-opus-4.6" => Some((&CLAUDE_4_6_EFFORT_LEVELS, "high")),
        "claude-sonnet-5.5" => Some((&CLAUDE_EFFORT_LEVELS, "high")),
        "claude-sonnet-5" => Some((&CLAUDE_EFFORT_LEVELS, "high")),
        "claude-sonnet-4.6" => Some((&CLAUDE_4_6_EFFORT_LEVELS, "high")),
        "gpt-5.6-sol" => Some((&GPT_5_6_EFFORT_LEVELS, "high")),
        "gpt-5.6-terra" => Some((&GPT_5_6_EFFORT_LEVELS, "high")),
        "gpt-5.6-luna" => Some((&GPT_5_6_EFFORT_LEVELS, "high")),
        "kimi-k3" => Some((&KIMI_K3_EFFORT_LEVELS, "max")),
        _ => None,
    }
}

fn effort_label(level: &str) -> &str {
    match level {
        "none" => "None",
        "low" => "Low",
        "medium" => "Medium",
        "high" => "High",
        "xhigh" => "Extra High",
        "max" => "Max",
        other => other,
    }
}

fn empty_capabilities() -> Value {
    json!({"optionDescriptors": []})
}

/// `ModelCapabilities` JSON for one Kiro model id.
pub fn kiro_model_capabilities(model_id: &str) -> Value {
    let Some((levels, default_level)) = kiro_model_effort(model_id) else {
        return empty_capabilities();
    };
    let options: Vec<Value> = levels
        .iter()
        .map(|level| {
            let mut option = Map::new();
            option.insert("id".to_owned(), Value::String((*level).to_owned()));
            option.insert(
                "label".to_owned(),
                Value::String(effort_label(level).to_owned()),
            );
            if *level == default_level {
                option.insert("isDefault".to_owned(), Value::Bool(true));
            }
            Value::Object(option)
        })
        .collect();
    let mut descriptor = Map::new();
    descriptor.insert("id".to_owned(), Value::String("reasoningEffort".to_owned()));
    descriptor.insert("label".to_owned(), Value::String("Reasoning".to_owned()));
    descriptor.insert("type".to_owned(), Value::String("select".to_owned()));
    descriptor.insert("options".to_owned(), Value::Array(options));
    descriptor.insert(
        "currentValue".to_owned(),
        Value::String(default_level.to_owned()),
    );
    json!({"optionDescriptors": [Value::Object(descriptor)]})
}

fn default_model_entry(default_id: &str, name: &str) -> Value {
    let mut entry = Map::new();
    entry.insert(
        "slug".to_owned(),
        Value::String(KIRO_DEFAULT_MODEL_SLUG.to_owned()),
    );
    entry.insert("name".to_owned(), Value::String(name.to_owned()));
    entry.insert(
        "aliases".to_owned(),
        Value::Array(vec![Value::String(default_id.to_owned())]),
    );
    entry.insert("isCustom".to_owned(), Value::Bool(false));
    entry.insert("isDefault".to_owned(), Value::Bool(true));
    entry.insert("capabilities".to_owned(), empty_capabilities());
    Value::Object(entry)
}

fn normal_model_entry(model_id: &str, name: &str) -> Value {
    let mut entry = Map::new();
    entry.insert("slug".to_owned(), Value::String(model_id.to_owned()));
    entry.insert("name".to_owned(), Value::String(name.to_owned()));
    entry.insert("isCustom".to_owned(), Value::Bool(false));
    entry.insert("capabilities".to_owned(), kiro_model_capabilities(model_id));
    Value::Object(entry)
}

/// The `ServerProviderModel` JSON list, or `None` to keep the built-in list.
pub fn kiro_models_from_list(output: Option<&CliOutput>) -> Option<Vec<Value>> {
    let output = output?;
    if output.code != 0 {
        return None;
    }
    let parsed: Value = serde_json::from_str(trim(output.stdout)).ok()?;
    let obj = parsed.as_object()?;
    let raw_models = obj.get("models")?.as_array()?;
    let default_model = match obj.get("default_model") {
        None => None,
        Some(Value::String(value)) => Some(value.clone()),
        Some(_) => return None,
    };
    let mut listed: Vec<(String, Option<String>)> = Vec::with_capacity(raw_models.len());
    for raw in raw_models {
        let model = raw.as_object()?;
        let model_id = model.get("model_id")?.as_str()?.to_owned();
        let model_name = match model.get("model_name") {
            None => None,
            Some(Value::String(value)) => Some(value.clone()),
            Some(_) => return None,
        };
        listed.push((model_id, model_name));
    }
    if listed.is_empty() {
        return None;
    }

    let default_id = default_model.unwrap_or_else(|| KIRO_FALLBACK_DEFAULT_MODEL.to_owned());
    let listed_default = listed.iter().position(|(id, _)| id == &default_id);
    let default_name = listed_default
        .map(|index| {
            listed[index]
                .1
                .clone()
                .unwrap_or_else(|| listed[index].0.clone())
        })
        .unwrap_or_else(|| "Kiro default".to_owned());

    let mut models = Vec::with_capacity(listed.len());
    for (index, (model_id, model_name)) in listed.iter().enumerate() {
        if Some(index) == listed_default {
            models.push(default_model_entry(&default_id, &default_name));
        } else {
            models.push(normal_model_entry(
                model_id,
                model_name.as_deref().unwrap_or(model_id),
            ));
        }
    }
    if listed_default.is_none() {
        models.insert(0, default_model_entry(&default_id, &default_name));
    }
    Some(models)
}

/// `KIRO_BUILT_IN_MODELS` as JSON.
pub fn kiro_built_in_models() -> Vec<Value> {
    vec![normal_model_entry(KIRO_DEFAULT_MODEL_SLUG, "Kiro default")]
}

pub fn kiro_default_model_id(models: &[Value]) -> String {
    for model in models {
        if model.get("slug").and_then(Value::as_str) != Some(KIRO_DEFAULT_MODEL_SLUG) {
            continue;
        }
        if let Some(aliases) = model.get("aliases").and_then(Value::as_array) {
            for alias in aliases {
                if let Some(alias) = alias.as_str() {
                    return alias.to_owned();
                }
            }
        }
        break;
    }
    KIRO_FALLBACK_DEFAULT_MODEL.to_owned()
}

fn validate_config_template(template: &Value) -> Option<&Vec<Value>> {
    let obj = template.as_object()?;
    let config_options = obj.get("configOptions")?.as_array()?;
    for item in config_options {
        let option = item.as_object()?;
        option.get("id")?.as_str()?;
        option.get("type")?.as_str()?;
        if let Some(options) = option.get("options") {
            for choice in options.as_array()? {
                let choice = choice.as_object()?;
                choice.get("value")?.as_str()?;
                choice.get("name")?.as_str()?;
                if let Some(description) = choice.get("description") {
                    match description {
                        Value::Null | Value::String(_) => {}
                        _ => return None,
                    }
                }
            }
        }
    }
    Some(config_options)
}

/// A `ProviderOptionDescriptor` JSON object, or `None` when there is nothing to choose.
pub fn kiro_agent_descriptor(template: &Value) -> Option<Value> {
    let config_options = validate_config_template(template)?;
    let mode = config_options.iter().find(|option| {
        option.get("id").and_then(Value::as_str) == Some(KIRO_AGENT_CONFIG_ID)
            && option.get("type").and_then(Value::as_str) == Some("select")
    });
    let default_agent = mode
        .and_then(|mode| mode.get("currentValue"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let mut choices: Vec<Value> = Vec::new();
    if let Some(options) = mode
        .and_then(|mode| mode.get("options"))
        .and_then(Value::as_array)
    {
        for choice in options {
            let value = choice.get("value").and_then(Value::as_str).unwrap_or("");
            let id = trim(value);
            if id.is_empty() {
                continue;
            }
            let raw_label = choice.get("name").and_then(Value::as_str).unwrap_or("");
            let trimmed_label = trim(raw_label);
            let label = if trimmed_label.is_empty() {
                id
            } else {
                trimmed_label
            };
            let description = choice
                .get("description")
                .and_then(Value::as_str)
                .map(trim)
                .filter(|description| !description.is_empty());
            let mut entry = Map::new();
            entry.insert("id".to_owned(), Value::String(id.to_owned()));
            entry.insert("label".to_owned(), Value::String(label.to_owned()));
            if let Some(description) = description {
                entry.insert(
                    "description".to_owned(),
                    Value::String(description.to_owned()),
                );
            }
            if default_agent.as_deref() == Some(id) {
                entry.insert("isDefault".to_owned(), Value::Bool(true));
            }
            choices.push(Value::Object(entry));
        }
    }
    if choices.len() < 2 {
        return None;
    }
    let has_default = choices
        .iter()
        .any(|choice| choice.get("isDefault") == Some(&Value::Bool(true)));
    let mut descriptor = Map::new();
    descriptor.insert(
        "id".to_owned(),
        Value::String(KIRO_AGENT_CONFIG_ID.to_owned()),
    );
    descriptor.insert("label".to_owned(), Value::String("Agent".to_owned()));
    descriptor.insert("type".to_owned(), Value::String("select".to_owned()));
    descriptor.insert("options".to_owned(), Value::Array(choices));
    if let Some(default_agent) = default_agent
        && has_default
    {
        descriptor.insert("currentValue".to_owned(), Value::String(default_agent));
    }
    Some(Value::Object(descriptor))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn output(code: i32, stdout: &str) -> CliOutput<'_> {
        CliOutput { code, stdout }
    }

    fn model_slugs_and_names(models: &[Value]) -> Vec<(String, String)> {
        models
            .iter()
            .map(|model| {
                (
                    model["slug"].as_str().unwrap().to_owned(),
                    model["name"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    }

    #[test]
    fn builds_the_kiro_acp_command() {
        let args = vec![
            "acp".to_owned(),
            "--agent-engine=v3".to_owned(),
            "--auth-method=cli".to_owned(),
        ];
        assert_eq!(
            kiro_acp_command(None),
            ("kiro-cli".to_owned(), args.clone())
        );
        assert_eq!(
            kiro_acp_command(Some("/opt/kiro/bin/kiro-cli")),
            ("/opt/kiro/bin/kiro-cli".to_owned(), args.clone())
        );
        assert_eq!(kiro_acp_command(Some("")), ("kiro-cli".to_owned(), args));
    }

    #[test]
    fn reads_auth_from_whoami() {
        assert_eq!(
            kiro_auth_from_whoami(Some(&output(1, "{\"account\":null}\n")), None),
            json!({"status": "unauthenticated"})
        );
        assert_eq!(
            kiro_auth_from_whoami(
                Some(&output(0, "{\"accountType\":\"ApiKey\",\"email\":null}\n")),
                None
            ),
            json!({"status": "authenticated", "type": "api_key", "label": "Kiro API key"})
        );
        assert_eq!(
            kiro_auth_from_whoami(
                Some(&output(
                    0,
                    "{\"accountType\":\"BuilderId\",\"email\":\"dev@example.com\"}\n"
                )),
                None
            ),
            json!({"status": "authenticated", "label": "Kiro account", "email": "dev@example.com"})
        );
        assert_eq!(
            kiro_auth_from_whoami(Some(&output(2, "error: service error")), None),
            json!({"status": "unknown"})
        );
        assert_eq!(
            kiro_auth_from_whoami(None, None),
            json!({"status": "unknown"})
        );

        let identity_center = [
            "{\"accountType\":\"IamIdentityCenter\",\"email\":\"jane.doe@example.com\",\"region\":\"us-east-1\",\"startUrl\":\"https://d-0123456789.awsapps.com/start\"}",
            "",
            "Profile:",
            "KiroProfile-us-east-1",
            "arn:aws:codewhisperer:us-east-1:111122223333:profile/EXAMPLE12345",
            "",
        ]
        .join("\n");
        assert_eq!(
            kiro_auth_from_whoami(Some(&output(0, &identity_center)), None),
            json!({"status": "authenticated", "label": "Kiro account", "email": "jane.doe@example.com"})
        );

        let social = output(0, "{\"accountType\":\"SocialGitHub\"}\n");
        assert_eq!(
            kiro_auth_from_whoami(Some(&social), Some("ksk_test")),
            json!({"status": "authenticated", "type": "api_key", "label": "Kiro API key"})
        );
        assert_eq!(
            kiro_auth_from_whoami(Some(&social), Some("  ")),
            json!({"status": "authenticated", "label": "Kiro account"})
        );
    }

    const LIST_JSON: &str = "{\"models\":[{\"model_name\":\"auto\",\"model_id\":\"auto\",\"description\":\"Models chosen by task\"},{\"model_name\":\"claude-sonnet-4.5\",\"model_id\":\"claude-sonnet-4.5\"},{\"model_name\":\"claude-haiku-4.5\",\"model_id\":\"claude-haiku-4.5\"}],\"default_model\":\"auto\"}\n";

    #[test]
    fn builds_models_from_the_cli_list() {
        let stdout = LIST_JSON;
        let models = kiro_models_from_list(Some(&output(0, stdout))).unwrap();
        assert_eq!(
            models,
            vec![
                json!({"slug":"default","name":"auto","aliases":["auto"],"isCustom":false,"isDefault":true,"capabilities":{"optionDescriptors":[]}}),
                json!({"slug":"claude-sonnet-4.5","name":"claude-sonnet-4.5","isCustom":false,"capabilities":{"optionDescriptors":[]}}),
                json!({"slug":"claude-haiku-4.5","name":"claude-haiku-4.5","isCustom":false,"capabilities":{"optionDescriptors":[]}}),
            ]
        );
    }

    #[test]
    fn puts_the_default_slug_on_the_listed_default_and_exposes_its_id() {
        let stdout = LIST_JSON.replace("\"auto\"}", "\"claude-sonnet-4.5\"}");
        let models = kiro_models_from_list(Some(&output(0, &stdout))).unwrap();
        assert_eq!(
            model_slugs_and_names(&models),
            vec![
                ("auto".to_owned(), "auto".to_owned()),
                ("default".to_owned(), "claude-sonnet-4.5".to_owned()),
                ("claude-haiku-4.5".to_owned(), "claude-haiku-4.5".to_owned()),
            ]
        );
        assert_eq!(kiro_default_model_id(&models), "claude-sonnet-4.5");
    }

    #[test]
    fn prepends_a_default_when_the_list_leaves_it_out() {
        let models = kiro_models_from_list(Some(&output(
            0,
            "{\"models\":[{\"model_id\":\"claude-sonnet-4.5\"}]}",
        )))
        .unwrap();
        assert_eq!(
            models[0],
            json!({"slug":"default","name":"Kiro default","aliases":["auto"],"isCustom":false,"isDefault":true,"capabilities":{"optionDescriptors":[]}})
        );
        assert_eq!(
            models[1],
            json!({"slug":"claude-sonnet-4.5","name":"claude-sonnet-4.5","isCustom":false,"capabilities":{"optionDescriptors":[]}})
        );
        assert_eq!(kiro_default_model_id(&models), "auto");
    }

    #[test]
    fn rejects_an_unusable_model_list() {
        assert_eq!(kiro_models_from_list(Some(&output(0, "not json\n"))), None);
        assert_eq!(kiro_models_from_list(Some(&output(1, LIST_JSON))), None);
        assert_eq!(
            kiro_models_from_list(Some(&output(0, "{\"models\":[]}"))),
            None
        );
        assert_eq!(
            kiro_models_from_list(Some(&output(
                0,
                "{\"models\":[{\"model_id\":\"a\",\"model_name\":null}]}"
            ))),
            None
        );
        assert_eq!(kiro_default_model_id(&kiro_built_in_models()), "auto");
        assert_eq!(
            kiro_built_in_models(),
            vec![
                json!({"slug":"default","name":"Kiro default","isCustom":false,"capabilities":{"optionDescriptors":[]}})
            ]
        );
    }

    #[test]
    fn advertises_reasoning_effort_per_model() {
        let stdout = json!({
            "models": [
                {"model_name":"auto","model_id":"auto"},
                {"model_name":"claude-fable-5.1","model_id":"claude-fable-5.1"},
                {"model_name":"claude-opus-5.5","model_id":"claude-opus-5.5"},
                {"model_name":"claude-opus-4.6","model_id":"claude-opus-4.6"},
                {"model_name":"kimi-k3","model_id":"kimi-k3"},
                {"model_name":"claude-sonnet-4.5","model_id":"claude-sonnet-4.5"}
            ],
            "default_model": "auto"
        })
        .to_string();
        let models = kiro_models_from_list(Some(&output(0, &stdout))).unwrap();
        type EffortExpectation = (
            &'static str,
            Option<(&'static [&'static str], &'static str)>,
        );
        let expectations: [EffortExpectation; 6] = [
            ("default", None),
            (
                "claude-fable-5.1",
                Some((&["low", "medium", "high", "xhigh", "max"], "high")),
            ),
            (
                "claude-opus-5.5",
                Some((&["low", "medium", "high", "xhigh", "max"], "medium")),
            ),
            (
                "claude-opus-4.6",
                Some((&["low", "medium", "high", "max"], "high")),
            ),
            ("kimi-k3", Some((&["low", "high", "max"], "max"))),
            ("claude-sonnet-4.5", None),
        ];
        for model in &models {
            let slug = model["slug"].as_str().unwrap();
            let expected = expectations
                .iter()
                .find(|(candidate, _)| *candidate == slug)
                .unwrap()
                .1;
            let descriptors = model["capabilities"]["optionDescriptors"]
                .as_array()
                .unwrap();
            match expected {
                None => assert!(descriptors.is_empty(), "{slug}"),
                Some((levels, current)) => {
                    assert_eq!(descriptors.len(), 1, "{slug}");
                    let descriptor = &descriptors[0];
                    assert_eq!(descriptor["currentValue"], *current, "{slug}");
                    let ids: Vec<&str> = descriptor["options"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|option| option["id"].as_str().unwrap())
                        .collect();
                    assert_eq!(ids, *levels, "{slug}");
                }
            }
        }
        assert_eq!(
            serde_json::to_string(&kiro_model_capabilities("kimi-k3")).unwrap(),
            r#"{"optionDescriptors":[{"id":"reasoningEffort","label":"Reasoning","type":"select","options":[{"id":"low","label":"Low"},{"id":"high","label":"High"},{"id":"max","label":"Max","isDefault":true}],"currentValue":"max"}]}"#
        );
    }

    fn template() -> Value {
        json!({
            "modes": {"currentModeId": "vibe", "availableModes": []},
            "configOptions": [
                {
                    "type": "select",
                    "id": "mode",
                    "name": "Mode",
                    "category": "mode",
                    "currentValue": "vibe",
                    "options": [
                        {"value": "vibe", "name": "Default", "description": "General coding assistance"},
                        {"value": "spec", "name": "Spec", "description": "Structured feature development"},
                        {"value": "plan", "name": "Plan", "description": "Plan-only mode"},
                        {"value": "global-probe", "name": "global-probe", "description": "Global probe agent"},
                        {"value": "planner", "name": "planner", "description": null}
                    ]
                },
                {
                    "type": "select",
                    "id": "autopilot",
                    "name": "Autopilot",
                    "currentValue": "on",
                    "options": [{"value": "on", "name": "Autopilot"}]
                }
            ]
        })
    }

    #[test]
    fn builds_the_agent_picker_descriptor() {
        let descriptor = kiro_agent_descriptor(&template()).unwrap();
        assert_eq!(
            serde_json::to_string(&descriptor).unwrap(),
            r#"{"id":"mode","label":"Agent","type":"select","options":[{"id":"vibe","label":"Default","description":"General coding assistance","isDefault":true},{"id":"spec","label":"Spec","description":"Structured feature development"},{"id":"plan","label":"Plan","description":"Plan-only mode"},{"id":"global-probe","label":"global-probe","description":"Global probe agent"},{"id":"planner","label":"planner"}],"currentValue":"vibe"}"#
        );

        let mut only_first = template();
        only_first["configOptions"]
            .as_array_mut()
            .unwrap()
            .truncate(1);
        only_first["configOptions"][0]["currentValue"] = json!("spec");
        let spec = kiro_agent_descriptor(&only_first).unwrap();
        assert_eq!(spec["currentValue"], "spec");
        let options = spec["options"].as_array().unwrap();
        assert_eq!(options.len(), 5);
        assert_eq!(options[1]["isDefault"], true);
        assert!(options[0].get("isDefault").is_none());
        assert!(options[2].get("isDefault").is_none());

        assert_eq!(kiro_agent_descriptor(&json!({"configOptions": []})), None);
        assert_eq!(kiro_agent_descriptor(&json!("not a template")), None);

        let mut gone = only_first;
        gone["configOptions"][0]["currentValue"] = json!("gone");
        let without_current = kiro_agent_descriptor(&gone).unwrap();
        assert!(without_current.get("currentValue").is_none());
        assert!(
            without_current["options"]
                .as_array()
                .unwrap()
                .iter()
                .all(|option| option.get("isDefault").is_none())
        );
    }
}
