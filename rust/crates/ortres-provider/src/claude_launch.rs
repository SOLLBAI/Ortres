//! How `@anthropic-ai/claude-agent-sdk` `query()` (0.3.321) turns its options into the Claude
//! CLI's launch: the command and argv, the environment, and the `initialize` control request it
//! writes first. This is the SDK half of what `ClaudeAdapterV2` hands to `query()`; the adapter's
//! own `makeClaudeQueryOptions` builds [`ClaudeQueryOptions`] on top of it.
//!
//! Ported from `sdk.mjs`: the option split in `query()` (`Kk`), `ProcessTransport.initialize`
//! (argv and environment) and `Query.buildInitializeRequest`.
//!
//! Only the options the adapter passes are modelled. The adapter always supplies
//! `spawnClaudeCodeProcess`, which is why `--debug-file` and `--await-initialize` never appear,
//! and it registers MCP servers with `setMcpServers` after `initialize`, so `--mcp-config` is never
//! built here either.

use ortres_shared::host_process;
use ortres_shared::shell::resolve_command_path_on;
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Number, Value};

/// The SDK version `query()` writes into the CLI environment.
pub const CLAUDE_AGENT_SDK_VERSION: &str = "0.3.321";

/// What runs a Claude Code that is a script.
const NODE: &str = "node";

/// The first argv entries of every launch.
const BASE_ARGS: [&str; 5] = [
    "--output-format",
    "stream-json",
    "--verbose",
    "--input-format",
    "stream-json",
];

/// The `query()` options this port reads, in the SDK's camelCase shape.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ClaudeQueryOptions {
    /// `pathToClaudeCodeExecutable`, or the bundled native binary the SDK resolves when unset.
    pub path_to_claude_code_executable: String,
    /// The runtime for a script entry (`.js`, `.mjs`, `.ts`, `.tsx`, `.jsx`). Default `node`.
    pub executable: Option<String>,
    pub executable_args: Vec<String>,
    /// The CLI's full environment, in insertion order. The adapter always passes one.
    #[serde(deserialize_with = "string_entries")]
    pub env: Vec<(String, String)>,
    pub cwd: Option<String>,
    pub additional_directories: Vec<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub title: Option<String>,
    pub tools: Option<ClaudeTools>,
    pub allowed_tools: Vec<String>,
    pub disallowed_tools: Vec<String>,
    pub permission_mode: Option<String>,
    pub allow_dangerously_skip_permissions: bool,
    /// A `canUseTool` callback is installed (`--permission-prompt-tool=stdio`).
    pub can_use_tool: bool,
    pub include_partial_messages: bool,
    pub prompt_suggestions: Option<bool>,
    pub resume: Option<String>,
    pub resume_session_at: Option<String>,
    pub session_id: Option<String>,
    pub thinking: Option<ClaudeThinking>,
    pub settings: Option<ClaudeSettingsOption>,
    pub system_prompt: Option<ClaudeSystemPrompt>,
    #[serde(deserialize_with = "hook_entries")]
    pub hooks: Option<Vec<(String, Vec<ClaudeHookMatcher>)>>,
    pub plugins: Vec<ClaudePlugin>,
    pub supported_dialog_kinds: Option<Vec<String>>,
    /// An `onUserDialog` callback is installed.
    pub on_user_dialog: bool,
    /// An `onElicitation` callback is installed.
    pub on_elicitation: bool,
    #[serde(deserialize_with = "nullable_string_entries")]
    pub extra_args: Vec<(String, Option<String>)>,
}

/// `options.tools`: a list of tool names, or the `claude_code` preset (any non-array value).
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum ClaudeTools {
    Names(Vec<String>),
    Preset(Map<String, Value>),
}

/// `options.thinking`.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ClaudeThinking {
    Adaptive {
        #[serde(default)]
        display: Option<String>,
    },
    Enabled {
        #[serde(default, rename = "budgetTokens")]
        budget_tokens: Option<u64>,
        #[serde(default)]
        display: Option<String>,
    },
    Disabled,
}

/// `options.settings`: a settings file path, or inline settings the SDK serialises.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum ClaudeSettingsOption {
    Path(String),
    Inline(Map<String, Value>),
}

/// `options.systemPrompt`.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum ClaudeSystemPrompt {
    Text(String),
    Parts(Vec<String>),
    Config(ClaudeSystemPromptConfig),
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ClaudeSystemPromptConfig {
    Custom {
        prompt: Value,
    },
    Preset {
        #[serde(default)]
        append: Option<String>,
        #[serde(default, rename = "excludeDynamicSections")]
        exclude_dynamic_sections: Option<bool>,
    },
}

/// One hook matcher of `options.hooks[event]`; the callbacks are counted, not carried.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ClaudeHookMatcher {
    pub matcher: Option<String>,
    pub hook_count: usize,
    pub timeout: Option<Number>,
    pub on_failure: Option<String>,
}

/// `options.plugins[]`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudePlugin {
    #[serde(rename = "type")]
    pub kind: String,
    pub path: String,
    #[serde(default)]
    pub skip_mcp_discovery: bool,
}

/// A hook callback id the SDK registers, and the callback it stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeHookCallback {
    /// `hook_<n>`, counted from 0 per query.
    pub id: String,
    pub event: String,
    pub matcher_index: usize,
    pub hook_index: usize,
}

/// What `query()` launches and sends first.
#[derive(Debug, Clone, PartialEq)]
pub struct ClaudeLaunch {
    pub command: String,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub env: Vec<(String, String)>,
    /// The `initialize` request's fields after `subtype`, for [`crate::claude_session::ClaudeSession::initialize`].
    pub initialize_fields: Map<String, Value>,
    pub hook_callbacks: Vec<ClaudeHookCallback>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ClaudeLaunchError {
    #[error(
        "supportedDialogKinds requires an onUserDialog callback -- declaring dialog kinds without a handler would park dialogs nothing can answer. Provide onUserDialog, or omit supportedDialogKinds."
    )]
    DialogKindsWithoutHandler,
    #[error("Unsupported plugin type: {0}")]
    UnsupportedPluginType(String),
    /// Inline settings hold a number `JSON.stringify` would write differently from serde_json.
    #[error("inline Claude settings hold a number this port cannot serialise like JSON.stringify")]
    UnsupportedSettingsNumber,
    #[error(
        "This Claude Code is a script that runs in Node.js, and node is not on PATH. Install the native Claude Code program or Node.js, then retry."
    )]
    NodeMissing,
}

impl ClaudeLaunch {
    /// Fails if this starts a script and the environment's PATH has no Node for it.
    pub fn with_its_node(self) -> Result<Self, ClaudeLaunchError> {
        let has_path = |(name, _): &(String, String)| name.eq_ignore_ascii_case("PATH");
        if self.command == NODE && self.env.iter().any(has_path) {
            let env = self.env.iter().cloned().collect();
            resolve_command_path_on(host_process::platform(), NODE, &env)
                .ok_or(ClaudeLaunchError::NodeMissing)?;
        }
        Ok(self)
    }
}

/// `query()` up to the spawn and the first `initialize` write.
pub fn build_claude_launch(
    options: &ClaudeQueryOptions,
) -> Result<ClaudeLaunch, ClaudeLaunchError> {
    if options
        .supported_dialog_kinds
        .as_ref()
        .is_some_and(|kinds| !kinds.is_empty())
        && !options.on_user_dialog
    {
        return Err(ClaudeLaunchError::DialogKindsWithoutHandler);
    }
    let env = launch_env(&options.env);
    let args = cli_args(options)?;
    let path = &options.path_to_claude_code_executable;
    let (command, args) = if is_native_binary(path) {
        let mut all = options.executable_args.clone();
        all.extend(args);
        (path.clone(), all)
    } else {
        let mut all = options.executable_args.clone();
        all.push(path.clone());
        all.extend(args);
        (
            options
                .executable
                .clone()
                .unwrap_or_else(|| NODE.to_owned()),
            all,
        )
    };
    let (initialize_fields, hook_callbacks) = initialize_fields(options);
    Ok(ClaudeLaunch {
        command,
        args,
        cwd: options.cwd.clone(),
        env,
        initialize_fields,
        hook_callbacks,
    })
}

/// `VXe`: anything but a script entry runs directly.
fn is_native_binary(path: &str) -> bool {
    ![".js", ".mjs", ".tsx", ".ts", ".jsx"]
        .iter()
        .any(|extension| path.ends_with(extension))
}

fn truthy(value: Option<&String>) -> Option<&str> {
    value.map(String::as_str).filter(|text| !text.is_empty())
}

/// `Ae`: the SDK's env-flag reading.
fn env_flag(value: Option<&str>) -> bool {
    value.is_some_and(|text| matches!(text.to_lowercase().trim(), "1" | "true" | "yes" | "on"))
}

fn env_get<'a>(env: &'a [(String, String)], key: &str) -> Option<&'a str> {
    env.iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.as_str())
}

fn env_set(env: &mut Vec<(String, String)>, key: &str, value: &str) {
    match env.iter_mut().find(|(name, _)| name == key) {
        Some(entry) => entry.1 = value.to_owned(),
        None => env.push((key.to_owned(), value.to_owned())),
    }
}

fn env_delete(env: &mut Vec<(String, String)>, key: &str) {
    env.retain(|(name, _)| name != key);
}

/// The environment `query()` and `ProcessTransport.initialize` hand to the spawn.
fn launch_env(input: &[(String, String)]) -> Vec<(String, String)> {
    let mut env = input.to_vec();
    if env_get(&env, "CLAUDE_CODE_ENTRYPOINT").is_none_or(str::is_empty) {
        env_set(&mut env, "CLAUDE_CODE_ENTRYPOINT", "sdk-ts");
    }
    if env_get(&env, "CLAUDE_AGENT_SDK_VERSION").is_none_or(str::is_empty) {
        env_set(
            &mut env,
            "CLAUDE_AGENT_SDK_VERSION",
            CLAUDE_AGENT_SDK_VERSION,
        );
    }
    if !env
        .iter()
        .any(|(name, _)| name.to_uppercase() == "CLAUDE_CODE_SDK_READS_SESSION_STATE")
    {
        env_set(&mut env, "CLAUDE_CODE_SDK_READS_SESSION_STATE", "1");
    }
    env_delete(&mut env, "NODE_OPTIONS");
    if env_flag(env_get(&env, "DEBUG_CLAUDE_AGENT_SDK")) {
        env_set(&mut env, "DEBUG", "1");
    } else {
        env_delete(&mut env, "DEBUG");
    }
    env
}

/// `Ye`.
fn flag(name: &str, value: &str) -> String {
    format!("{name}={value}")
}

/// `iS` / `AJ`: `--name value`, or `--name=value` when the value would read as a flag.
fn push_flag_value(args: &mut Vec<String>, name: &str, value: &str) {
    let flag_name = format!("--{name}");
    if value.chars().count() > 1 && value.starts_with('-') {
        args.push(format!("{flag_name}={value}"));
    } else {
        args.push(flag_name);
        args.push(value.to_owned());
    }
}

fn cli_args(options: &ClaudeQueryOptions) -> Result<Vec<String>, ClaudeLaunchError> {
    let mut args: Vec<String> = BASE_ARGS.iter().map(|arg| (*arg).to_owned()).collect();
    if let Some(thinking) = &options.thinking {
        let display = match thinking {
            ClaudeThinking::Enabled {
                budget_tokens: Some(budget),
                display,
            } => {
                args.push(flag("--max-thinking-tokens", &budget.to_string()));
                display
            }
            ClaudeThinking::Enabled {
                budget_tokens: None,
                display,
            }
            | ClaudeThinking::Adaptive { display } => {
                args.push("--thinking=adaptive".to_owned());
                display
            }
            ClaudeThinking::Disabled => {
                args.push("--thinking=disabled".to_owned());
                &None
            }
        };
        if let Some(display) = truthy(display.as_ref()) {
            args.push(flag("--thinking-display", display));
        }
    }
    if let Some(effort) = truthy(options.effort.as_ref()) {
        args.push(flag("--effort", effort));
    }
    if let Some(model) = truthy(options.model.as_ref()) {
        args.push(flag("--model", model));
    }
    if options.can_use_tool {
        args.push("--permission-prompt-tool=stdio".to_owned());
    }
    if let Some(resume) = truthy(options.resume.as_ref()) {
        args.push(flag("--resume", resume));
    }
    if !options.allowed_tools.is_empty() {
        args.push(flag("--allowedTools", &options.allowed_tools.join(",")));
    }
    if !options.disallowed_tools.is_empty() {
        args.push(flag(
            "--disallowedTools",
            &options.disallowed_tools.join(","),
        ));
    }
    match &options.tools {
        Some(ClaudeTools::Names(names)) => args.push(flag("--tools", &names.join(","))),
        Some(ClaudeTools::Preset(_)) => args.push("--tools=default".to_owned()),
        None => {}
    }
    if let Some(mode) = truthy(options.permission_mode.as_ref()) {
        args.push(flag("--permission-mode", mode));
    }
    if options.allow_dangerously_skip_permissions {
        args.push("--allow-dangerously-skip-permissions".to_owned());
    }
    if options.include_partial_messages {
        args.push("--include-partial-messages".to_owned());
    }
    for directory in &options.additional_directories {
        args.push(flag("--add-dir", directory));
    }
    for plugin in &options.plugins {
        if plugin.kind != "local" {
            return Err(ClaudeLaunchError::UnsupportedPluginType(
                plugin.kind.clone(),
            ));
        }
        let name = if plugin.skip_mcp_discovery {
            "--plugin-dir-no-mcp"
        } else {
            "--plugin-dir"
        };
        args.push(flag(name, &plugin.path));
    }
    if let Some(at) = truthy(options.resume_session_at.as_ref()) {
        args.push(flag("--resume-session-at", at));
    }
    if let Some(session_id) = truthy(options.session_id.as_ref()) {
        args.push(flag("--session-id", session_id));
    }

    let mut extra: Vec<(String, Option<String>)> = options.extra_args.clone();
    let settings = match &options.settings {
        Some(ClaudeSettingsOption::Path(path)) => Some(path.clone()),
        Some(ClaudeSettingsOption::Inline(settings)) => Some(js_stringify(settings)?),
        None => None,
    };
    if let Some(settings) = settings.filter(|text| !text.is_empty()) {
        match extra.iter_mut().find(|(name, _)| name == "settings") {
            Some(entry) => entry.1 = Some(settings),
            None => extra.push(("settings".to_owned(), Some(settings))),
        }
    }
    for (name, value) in js_property_order(extra) {
        match value {
            None => args.push(format!("--{name}")),
            Some(value) => push_flag_value(&mut args, &name, &value),
        }
    }
    Ok(args)
}

/// `Object.entries` order: array-index keys first, ascending, then the rest as inserted.
fn js_property_order<V>(entries: Vec<(String, V)>) -> Vec<(String, V)> {
    let (mut indices, rest): (Vec<_>, Vec<_>) = entries
        .into_iter()
        .partition(|(name, _)| array_index(name).is_some());
    indices.sort_by_key(|(name, _)| array_index(name));
    indices.extend(rest);
    indices
}

fn array_index(name: &str) -> Option<u32> {
    let index: u32 = name.parse().ok()?;
    (index != u32::MAX && index.to_string() == name).then_some(index)
}

/// `JSON.stringify` of inline settings; numbers serde_json would write differently are refused.
fn js_stringify(settings: &Map<String, Value>) -> Result<String, ClaudeLaunchError> {
    let value = js_numbers(Value::Object(settings.clone()))?;
    serde_json::to_string(&value).map_err(|_| ClaudeLaunchError::UnsupportedSettingsNumber)
}

fn js_numbers(value: Value) -> Result<Value, ClaudeLaunchError> {
    Ok(match value {
        Value::Number(number) if number.is_f64() => {
            let float = number
                .as_f64()
                .ok_or(ClaudeLaunchError::UnsupportedSettingsNumber)?;
            if float.fract() == 0.0 && float.abs() < 9_007_199_254_740_992.0 {
                // `float` is integral and inside the safe range, so the cast is exact.
                #[allow(clippy::cast_possible_truncation)]
                Value::Number(Number::from(float as i64))
            } else if number.to_string().contains(['e', 'E']) {
                // ryu writes `1e-7` and `1.5e20`; JSON.stringify switches to exponents at other
                // magnitudes.
                return Err(ClaudeLaunchError::UnsupportedSettingsNumber);
            } else {
                Value::Number(number)
            }
        }
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(js_numbers)
                .collect::<Result<_, _>>()?,
        ),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(key, item)| js_numbers(item).map(|item| (key, item)))
                .collect::<Result<_, _>>()?,
        ),
        other => other,
    })
}

/// `Query.buildInitializeRequest` with the `initConfig` `query()` builds, minus `subtype`.
fn initialize_fields(
    options: &ClaudeQueryOptions,
) -> (Map<String, Value>, Vec<ClaudeHookCallback>) {
    let mut fields = Map::new();
    let mut callbacks = Vec::new();
    if let Some(hooks) = &options.hooks {
        let mut payload = Map::new();
        for (event, matchers) in hooks {
            if matchers.is_empty() {
                continue;
            }
            let mut groups = Vec::new();
            for (matcher_index, matcher) in matchers.iter().enumerate() {
                let mut ids = Vec::new();
                for hook_index in 0..matcher.hook_count {
                    let id = format!("hook_{}", callbacks.len());
                    ids.push(Value::String(id.clone()));
                    callbacks.push(ClaudeHookCallback {
                        id,
                        event: event.clone(),
                        matcher_index,
                        hook_index,
                    });
                }
                let mut group = Map::new();
                if let Some(text) = &matcher.matcher {
                    group.insert("matcher".to_owned(), Value::String(text.clone()));
                }
                group.insert("hookCallbackIds".to_owned(), Value::Array(ids));
                if let Some(timeout) = &matcher.timeout {
                    group.insert("timeout".to_owned(), Value::Number(timeout.clone()));
                }
                if let Some(on_failure) = &matcher.on_failure {
                    group.insert("onFailure".to_owned(), Value::String(on_failure.clone()));
                }
                groups.push(Value::Object(group));
            }
            payload.insert(event.clone(), Value::Array(groups));
        }
        fields.insert("hooks".to_owned(), Value::Object(payload));
    }

    let (system_prompt, append, exclude_dynamic_sections) = match &options.system_prompt {
        None => (Some(Value::String(String::new())), None, None),
        Some(ClaudeSystemPrompt::Text(text)) => (Some(Value::String(text.clone())), None, None),
        Some(ClaudeSystemPrompt::Parts(parts)) => (
            Some(Value::Array(
                parts.iter().cloned().map(Value::String).collect(),
            )),
            None,
            None,
        ),
        Some(ClaudeSystemPrompt::Config(ClaudeSystemPromptConfig::Custom { prompt })) => {
            (Some(prompt.clone()), None, None)
        }
        Some(ClaudeSystemPrompt::Config(ClaudeSystemPromptConfig::Preset {
            append,
            exclude_dynamic_sections,
        })) => (None, append.clone(), *exclude_dynamic_sections),
    };
    match system_prompt {
        Some(Value::String(text)) => {
            fields.insert(
                "systemPrompt".to_owned(),
                Value::Array(vec![Value::String(text)]),
            );
        }
        // `JSON.stringify` drops `undefined`; a custom prompt of `null` stays.
        Some(other) => {
            fields.insert("systemPrompt".to_owned(), other);
        }
        None => {}
    }
    if let Some(append) = append {
        fields.insert("appendSystemPrompt".to_owned(), Value::String(append));
    }
    if let Some(exclude) = exclude_dynamic_sections {
        fields.insert("excludeDynamicSections".to_owned(), Value::Bool(exclude));
    }
    if let Some(title) = &options.title {
        fields.insert("title".to_owned(), Value::String(title.clone()));
    }
    if let Some(suggestions) = options.prompt_suggestions {
        fields.insert("promptSuggestions".to_owned(), Value::Bool(suggestions));
    }
    if let Some(kinds) = &options.supported_dialog_kinds {
        fields.insert(
            "supportedDialogKinds".to_owned(),
            Value::Array(kinds.iter().cloned().map(Value::String).collect()),
        );
    }
    (fields, callbacks)
}

fn string_entries<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<(String, String)>, D::Error> {
    let map = Map::<String, Value>::deserialize(deserializer)?;
    map.into_iter()
        .map(|(key, value)| match value {
            Value::String(text) => Ok((key, text)),
            _ => Err(serde::de::Error::custom(format!(
                "environment value {key} is not a string"
            ))),
        })
        .collect()
}

fn nullable_string_entries<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<(String, Option<String>)>, D::Error> {
    let map = Map::<String, Value>::deserialize(deserializer)?;
    map.into_iter()
        .map(|(key, value)| match value {
            Value::String(text) => Ok((key, Some(text))),
            Value::Null => Ok((key, None)),
            _ => Err(serde::de::Error::custom(format!(
                "extra argument {key} is not a string or null"
            ))),
        })
        .collect()
}

#[allow(clippy::type_complexity)]
fn hook_entries<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<(String, Vec<ClaudeHookMatcher>)>>, D::Error> {
    let map = Option::<Map<String, Value>>::deserialize(deserializer)?;
    map.map(|map| {
        map.into_iter()
            .map(|(event, matchers)| {
                Vec::<ClaudeHookMatcher>::deserialize(matchers)
                    .map(|matchers| (event, matchers))
                    .map_err(serde::de::Error::custom)
            })
            .collect()
    })
    .transpose()
}

#[cfg(test)]
#[path = "claude_launch_tests.rs"]
mod tests;
