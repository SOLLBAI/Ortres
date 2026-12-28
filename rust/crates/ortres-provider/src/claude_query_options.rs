//! `makeClaudeQueryOptions` (apps/server/src/orchestration-v2/Adapters/ClaudeAdapterV2.ts): the
//! `@anthropic-ai/claude-agent-sdk` `query()` options the Claude adapter starts a session with.
//!
//! The result is the options object in the SDK's key order, written as
//! `rust/fixtures/claude_launch/scenarios.json` writes options: a callback is `true` and a hook
//! group's `hooks` is its `hookCount`. It deserializes into
//! [`crate::claude_launch::ClaudeQueryOptions`] for [`crate::claude_launch::build_claude_launch`]
//! (which ignores `mcpServers` and `onElicitation`; the adapter registers MCP servers after
//! `initialize`).
//!
//! The model selection comes in compiled (`compileClaudeModelSelection`, ported in
//! `ortresd::claude_model_options`), and the two launch-argument files the adapter reads first
//! (`readClaudeAppendSystemPromptFile`, `readClaudeLaunchArgSettings`) come in read.
//!
//! `None` means Node must build the options: a launch-argument flag or settings key that
//! JavaScript would order or store differently (`__proto__`, an array-index key) and an
//! `autoCompactWindow` that is not plain digits.

use crate::runtime_instructions::{
    RuntimeInstructionsInput, RuntimePolicyFolders, RuntimeWorkspace, build_runtime_instructions,
    t3_code_device_tool_instructions_with_tool_search, t3_code_orchestration_instructions,
};
use ortres_shared::cli_args::{ParseCliArgsOptions, parse_cli_args_str, tokenize_cli_args};
use serde::Deserialize;
use serde_json::{Map, Value, json};

/// `CLAUDE_BACKGROUND_WAIT_INSTRUCTIONS` (ClaudeAdapterV2.ts).
const CLAUDE_BACKGROUND_WAIT_INSTRUCTIONS: &str = r####"

### Background work you wait on

To wait for a background command or Monitor you started (tests, a build), call `t3_background_wait` with its task ID before you end your turn. Do not mark work you leave running, or PRs. T3 MCP tools are deferred: load one with ToolSearch before you call it.
"####;

/// `CLAUDE_SEND_TO_USER_INSTRUCTIONS` (ClaudeAdapterV2.ts).
const CLAUDE_SEND_TO_USER_INSTRUCTIONS: &str = r####"
### Text the user must read mid-turn

Text you write before a tool call may reach the user only as a one-line summary. When the user must read something in full before your turn ends, such as a draft, a code block, or what a question you're about to ask refers to, send it with `send_to_user`. Put everything else in your final reply.
"####;

/// The `CompiledClaudeModelSelection` fields the options use.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CompiledClaudeSelection {
    pub api_model_id: String,
    pub effort: Option<String>,
    /// `alwaysThinkingEnabled`, `fastMode`, `ultracode`, in Node's key order.
    pub settings: Map<String, Value>,
    pub pinned_alias: Option<String>,
}

/// The `ClaudeSettings` fields the options use.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ClaudeInstanceSettings {
    pub binary_path: String,
    pub launch_args: String,
    pub auto_compact_window: String,
}

/// `makeClaudeQueryOptions`' input, camelCase as in TypeScript. A callback is `true` when the
/// adapter installs one.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ClaudeQueryOptionsInput {
    pub native_thread_id: String,
    pub title: Option<String>,
    pub resume: bool,
    pub resume_session_at: Option<String>,
    pub cwd: Option<String>,
    pub workspace: Option<RuntimeWorkspace>,
    pub attachments_dir: Option<String>,
    pub settings: Option<ClaudeInstanceSettings>,
    pub prompt_suggestions: bool,
    /// A settings file path, or settings read from `--settings`.
    pub sdk_settings: Option<Value>,
    pub environment: Option<Value>,
    pub mcp_servers: Option<Map<String, Value>>,
    pub library_plugin_directory: Option<String>,
    pub device_tools_available: bool,
    /// A list of tool names, or the `claude_code` preset; the preset when omitted.
    pub tools: Option<Value>,
    pub allowed_tools: Option<Vec<String>>,
    pub disallowed_tools: Option<Vec<String>>,
    pub permission_mode: Option<String>,
    pub can_use_tool: bool,
    pub on_user_dialog: bool,
    pub on_elicitation: bool,
    pub on_stop: bool,
    pub supported_dialog_kinds: Option<Vec<String>>,
    pub allow_dangerously_skip_permissions: bool,
    pub append_system_prompt_file_text: Option<String>,
    pub tool_search_override: Option<String>,
}

/// `claudeLaunchArgParseOptions`: the CLI takes the next token as this flag's value even when it
/// starts with `--`.
pub(crate) fn launch_arg_parse_options() -> ParseCliArgsOptions {
    ParseCliArgsOptions {
        boolean_flags: Vec::new(),
        value_flags: vec!["append-system-prompt".to_owned()],
    }
}

/// `claudeLaunchArgDirectories`: every `--add-dir` value (repeatable and variadic).
pub fn claude_launch_arg_directories(launch_args: Option<&str>) -> Vec<String> {
    let mut directories = Vec::new();
    let mut collecting = false;
    for token in tokenize_cli_args(launch_args) {
        if token == "--" {
            break;
        }
        if token == "--add-dir" {
            collecting = true;
        } else if let Some(directory) = token.strip_prefix("--add-dir=") {
            directories.push(directory.to_owned());
            collecting = false;
        } else if token.starts_with('-') {
            collecting = false;
        } else if collecting {
            directories.push(token);
        }
    }
    directories
}

/// `claudeLaunchArgPluginDirectories`: every `--plugin-dir` value (repeatable).
pub fn claude_launch_arg_plugin_directories(launch_args: Option<&str>) -> Vec<String> {
    let tokens = tokenize_cli_args(launch_args);
    let value_flags = launch_arg_parse_options().value_flags;
    let mut directories = Vec::new();
    let mut index = 0;
    while index < tokens.len() && tokens[index] != "--" {
        let token = &tokens[index];
        if !token.starts_with("--") || token.contains('=') {
            if let Some(directory) = token.strip_prefix("--plugin-dir=") {
                directories.push(directory.to_owned());
            }
            index += 1;
            continue;
        }
        let takes_next = tokens.get(index + 1).filter(|next| {
            !next.starts_with("--") || value_flags.iter().any(|flag| *flag == token[2..])
        });
        if let Some(next) = takes_next {
            if token == "--plugin-dir" {
                directories.push(next.clone());
            }
            index += 1;
        }
        index += 1;
    }
    directories
}

/// A canonical array index (`"0"`, `"12"`; not `"01"`), which JavaScript orders first.
fn is_array_index(key: &str) -> bool {
    !key.is_empty()
        && key.bytes().all(|byte| byte.is_ascii_digit())
        && (key == "0" || !key.starts_with('0'))
        && key
            .parse::<u64>()
            .is_ok_and(|index| index < u64::from(u32::MAX))
}

/// A JavaScript object built by assigning `entries` in order: array-index keys first in
/// ascending order, then the others in insertion order. `None` for `__proto__`.
pub(crate) fn js_object(entries: Vec<(String, Value)>) -> Option<Map<String, Value>> {
    let mut indexed: Vec<(u64, String, Value)> = Vec::new();
    let mut named = Map::new();
    for (key, value) in entries {
        if key == "__proto__" {
            return None;
        }
        if is_array_index(&key) {
            let index = key.parse::<u64>().ok()?;
            match indexed.iter_mut().find(|(at, _, _)| *at == index) {
                Some(slot) => slot.2 = value,
                None => indexed.push((index, key, value)),
            }
        } else {
            named.insert(key, value);
        }
    }
    indexed.sort_by_key(|(index, _, _)| *index);
    let mut out = Map::new();
    for (_, key, value) in indexed {
        out.insert(key, value);
    }
    out.extend(named);
    Some(out)
}

/// `{ ...a, ...b }` for plain objects already in JavaScript order.
fn spread(a: &Map<String, Value>, b: &Map<String, Value>) -> Option<Map<String, Value>> {
    js_object(
        a.iter()
            .chain(b.iter())
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
    )
}

/// An object read from JSON (`JSON.parse` already put array-index keys first): `None` when Rust
/// holds it in another order or it has a `__proto__` key.
fn checked_object(value: &Map<String, Value>) -> Option<Map<String, Value>> {
    let ordered = js_object(
        value
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
    )?;
    ordered.keys().eq(value.keys()).then_some(ordered)
}

/// `makeClaudeQueryOptions`. See the module docs.
pub fn make_claude_query_options(
    input: &ClaudeQueryOptionsInput,
    compiled: &CompiledClaudeSelection,
) -> Option<Value> {
    const FOLDED_FLAGS: [&str; 7] = [
        "add-dir",
        "plugin-dir",
        "permission-mode",
        "dangerously-skip-permissions",
        "append-system-prompt",
        "append-system-prompt-file",
        "settings",
    ];
    let launch_args = input
        .settings
        .as_ref()
        .map(|settings| settings.launch_args.as_str());
    let flags = match launch_args {
        None => Vec::new(),
        Some(args) => parse_cli_args_str(args, &launch_arg_parse_options()).flags,
    };
    // `parseCliArgs` assigns into a plain object: array-index names first, `__proto__` lost.
    let flags = js_object(
        flags
            .into_iter()
            .map(|(name, value)| (name, value.map_or(Value::Null, Value::String)))
            .collect(),
    )?;
    let flag = |name: &str| flags.get(name);
    let mut extra_args = Map::new();
    for (name, value) in &flags {
        if !FOLDED_FLAGS.contains(&name.as_str()) {
            extra_args.insert(name.clone(), value.clone());
        }
    }

    // Claude Code overwrites its CLI append text with the SDK's initialize appendSystemPrompt,
    // so launch-argument text travels in that value: file text first, one trailing newline cut.
    let file_text = input.append_system_prompt_file_text.as_deref().map(|text| {
        text.strip_suffix("\r\n")
            .or_else(|| text.strip_suffix('\n'))
            .unwrap_or(text)
    });
    let launch_append: Vec<&str> = [
        file_text,
        flag("append-system-prompt").and_then(Value::as_str),
    ]
    .into_iter()
    .flatten()
    .filter(|text| !text.is_empty())
    .collect();

    let request_thinking_summaries = compiled.settings.get("alwaysThinkingEnabled")
        != Some(&Value::Bool(false))
        && extra_args.get("thinking-display") != Some(&Value::from("omitted"));
    if request_thinking_summaries && !extra_args.contains_key("thinking-display") {
        extra_args.insert("thinking-display".to_owned(), Value::from("summarized"));
    }
    let mut plugin_directories = claude_launch_arg_plugin_directories(launch_args);
    plugin_directories.extend(input.library_plugin_directory.clone());
    // A bare --plugin-dir still reaches Claude, which reports the missing path.
    if flag("plugin-dir") == Some(&Value::Null) {
        extra_args.insert("plugin-dir".to_owned(), Value::Null);
    }

    let selection_settings = (!compiled.settings.is_empty()).then(|| compiled.settings.clone());
    let sdk_settings = match &input.sdk_settings {
        Some(Value::Object(settings)) => Some(Value::Object(checked_object(settings)?)),
        other => other.clone(),
    };
    let query_settings: Option<Value> = match (selection_settings, sdk_settings) {
        (None, sdk) => sdk,
        (Some(selection), Some(Value::Object(sdk))) => {
            Some(Value::Object(spread(&sdk, &selection)?))
        }
        (Some(selection), _) => Some(Value::Object(selection)),
    };
    let auto_compact_window = input
        .settings
        .as_ref()
        .map(|settings| settings.auto_compact_window.as_str())
        .filter(|window| !window.is_empty());
    let compact_query_settings = match auto_compact_window {
        None => query_settings,
        Some(window) => {
            if !window.bytes().all(|byte| byte.is_ascii_digit()) || window.len() > 15 {
                return None;
            }
            let base = match &query_settings {
                Some(Value::Object(settings)) => settings.clone(),
                _ => Map::new(),
            };
            let mut extra = Map::new();
            extra.insert(
                "autoCompactWindow".to_owned(),
                Value::from(window.parse::<u64>().ok()?),
            );
            Some(Value::Object(spread(&base, &extra)?))
        }
    };
    // Claude Code expands a bare alias to its own model, so a custom model with an alias's
    // name pins the alias to itself.
    let alias_override = compiled.pinned_alias.as_ref().map(|alias| {
        (
            format!("ANTHROPIC_DEFAULT_{}_MODEL", alias.to_uppercase()),
            Value::from(alias.clone()),
        )
    });
    let effective_query_settings = match &compact_query_settings {
        Some(Value::String(_)) => compact_query_settings.clone(),
        _ if input.tool_search_override.is_none()
            && alias_override.is_none()
            && auto_compact_window.is_none() =>
        {
            compact_query_settings.clone()
        }
        _ => {
            let base = match &compact_query_settings {
                Some(Value::Object(settings)) => settings.clone(),
                _ => Map::new(),
            };
            let mut env: Vec<(String, Value)> = match base.get("env") {
                Some(Value::Object(env)) => checked_object(env)?.into_iter().collect(),
                // A spread of a string or array copies its indexes; leave that to Node.
                Some(Value::String(_) | Value::Array(_)) => return None,
                _ => Vec::new(),
            };
            env.extend(alias_override.clone());
            if let Some(window) = auto_compact_window {
                env.push((
                    "CLAUDE_CODE_AUTO_COMPACT_WINDOW".to_owned(),
                    Value::from(window),
                ));
            }
            if let Some(value) = &input.tool_search_override {
                env.push(("ENABLE_TOOL_SEARCH".to_owned(), Value::from(value.clone())));
            }
            let mut with_env = Map::new();
            with_env.insert("env".to_owned(), Value::Object(js_object(env)?));
            Some(Value::Object(spread(&base, &with_env)?))
        }
    };

    // `mcpServers?.["t3-code"] !== undefined`: a `null` entry counts.
    let has_t3_mcp_server = input
        .mcp_servers
        .as_ref()
        .is_some_and(|servers| servers.contains_key("t3-code"));
    let device_instructions = has_t3_mcp_server && input.device_tools_available;

    let mut options = Map::new();
    options.insert("model".into(), Value::from(compiled.api_model_id.clone()));
    if let Some(title) = &input.title {
        options.insert("title".into(), Value::from(title.clone()));
    }
    let tools = match &input.tools {
        None => json!({ "type": "preset", "preset": "claude_code" }),
        Some(Value::Array(names)) => Value::Array(names.clone()),
        Some(preset) => json!({ "type": preset.get("type")?, "preset": preset.get("preset")? }),
    };
    options.insert("tools".into(), tools);
    let skip_permissions = flag("dangerously-skip-permissions");
    let permission_mode = match flag("permission-mode") {
        Some(Value::String(mode)) => mode.clone(),
        _ if skip_permissions == Some(&Value::Null)
            || skip_permissions == Some(&Value::from("true")) =>
        {
            "bypassPermissions".to_owned()
        }
        _ => input
            .permission_mode
            .clone()
            .unwrap_or_else(|| "default".to_owned()),
    };
    options.insert("permissionMode".into(), Value::from(permission_mode));
    options.insert("includePartialMessages".into(), Value::Bool(true));
    options.insert(
        "promptSuggestions".into(),
        Value::Bool(input.prompt_suggestions),
    );
    if let Some(effort) = &compiled.effort {
        options.insert("effort".into(), Value::from(effort.clone()));
    }
    let identity = if input.resume { "resume" } else { "sessionId" };
    options.insert(identity.into(), Value::from(input.native_thread_id.clone()));
    if let Some(at) = &input.resume_session_at {
        options.insert("resumeSessionAt".into(), Value::from(at.clone()));
    }
    if let Some(tools) = &input.allowed_tools {
        options.insert("allowedTools".into(), json!(tools));
    }
    if let Some(tools) = &input.disallowed_tools {
        options.insert("disallowedTools".into(), json!(tools));
    }
    if input.can_use_tool {
        options.insert("canUseTool".into(), Value::Bool(true));
    }
    if input.allow_dangerously_skip_permissions {
        options.insert("allowDangerouslySkipPermissions".into(), Value::Bool(true));
    }
    if request_thinking_summaries {
        options.insert(
            "thinking".into(),
            json!({ "type": "adaptive", "display": "summarized" }),
        );
        let settings = match effective_query_settings {
            Some(Value::String(path)) => Value::String(path),
            other => {
                let base = match other {
                    Some(Value::Object(settings)) => settings,
                    _ => Map::new(),
                };
                let mut summaries = Map::new();
                summaries.insert("showThinkingSummaries".to_owned(), Value::Bool(true));
                Value::Object(spread(&base, &summaries)?)
            }
        };
        options.insert("settings".into(), settings);
    } else if let Some(settings) = effective_query_settings {
        options.insert("settings".into(), settings);
    }
    if input.on_user_dialog {
        options.insert("onUserDialog".into(), Value::Bool(true));
    }
    if input.on_elicitation {
        options.insert("onElicitation".into(), Value::Bool(true));
    }
    if let Some(kinds) = &input.supported_dialog_kinds {
        options.insert("supportedDialogKinds".into(), json!(kinds));
    }
    if let Some(settings) = input
        .settings
        .as_ref()
        .filter(|settings| !settings.binary_path.is_empty())
    {
        options.insert(
            "pathToClaudeCodeExecutable".into(),
            Value::from(settings.binary_path.clone()),
        );
    }
    if let Some(environment) = &input.environment {
        options.insert("env".into(), environment.clone());
    }
    if let Some(servers) = &input.mcp_servers {
        options.insert("mcpServers".into(), Value::Object(servers.clone()));
    }

    let mut append = build_runtime_instructions(&RuntimeInstructionsInput {
        harness: "Claude Code",
        runtime_policy: Some(RuntimePolicyFolders {
            cwd: input.cwd.as_deref(),
            workspace: input.workspace.as_ref(),
        }),
        ..RuntimeInstructionsInput::default()
    });
    if has_t3_mcp_server {
        append.push_str(&t3_code_orchestration_instructions());
        append.push_str(CLAUDE_BACKGROUND_WAIT_INSTRUCTIONS);
        append.push_str(CLAUDE_SEND_TO_USER_INSTRUCTIONS);
        if device_instructions {
            append.push('\n');
            append.push_str(&t3_code_device_tool_instructions_with_tool_search());
            append.push('\n');
        }
    }
    let append = std::iter::once(append.as_str())
        .chain(launch_append)
        .collect::<Vec<_>>()
        .join("\n\n");
    options.insert(
        "systemPrompt".into(),
        json!({ "type": "preset", "preset": "claude_code", "append": append }),
    );

    if device_instructions || input.on_stop {
        let mut hooks = Map::new();
        if device_instructions {
            hooks.insert("SubagentStart".into(), json!([{ "hookCount": 1 }]));
        }
        if input.on_stop {
            hooks.insert("Stop".into(), json!([{ "hookCount": 1 }]));
        }
        options.insert("hooks".into(), Value::Object(hooks));
    }
    if !plugin_directories.is_empty() {
        options.insert(
            "plugins".into(),
            Value::Array(
                plugin_directories
                    .into_iter()
                    .map(|path| json!({ "type": "local", "path": path }))
                    .collect(),
            ),
        );
    }
    if !extra_args.is_empty() {
        options.insert(
            "extraArgs".into(),
            Value::Object(js_object(extra_args.into_iter().collect())?),
        );
    }

    let mut directories: Vec<String> = Vec::new();
    directories.extend(input.cwd.clone());
    if let Some(workspace) = &input.workspace {
        directories.extend(workspace.extra_roots.iter().cloned());
    }
    directories.extend(input.attachments_dir.clone());
    directories.extend(claude_launch_arg_directories(launch_args));
    if !directories.is_empty() {
        options.insert("additionalDirectories".into(), json!(directories));
    }
    if let Some(cwd) = &input.cwd {
        options.insert("cwd".into(), Value::from(cwd.clone()));
    }
    Some(Value::Object(options))
}

/// `CLAUDE_READ_ONLY_ALLOWED_TOOLS`.
pub const CLAUDE_READ_ONLY_ALLOWED_TOOLS: [&str; 3] = ["Read", "Glob", "Grep"];

/// `ClaudeBypassAvailability`: whether managed or project settings disable bypass or auto mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClaudeBypassAvailability {
    pub bypass_disabled: bool,
    pub auto_disabled: bool,
}

/// `ClaudeRuntimeQueryPolicy`: the permission part of a turn's query options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeRuntimeQueryPolicy {
    pub permission_mode: &'static str,
    /// `tools`: only the read-only tools for a read-only sandbox.
    pub tools: Option<[&'static str; 3]>,
    /// `allowedTools`: the read-only tools, pre-approved when reads may go anywhere.
    pub allowed_tools: Option<[&'static str; 3]>,
    pub allow_dangerously_skip_permissions: bool,
    pub install_permission_callback: bool,
}

impl ClaudeRuntimeQueryPolicy {
    /// The policy as the TS object, in its key order.
    pub fn to_json(&self) -> Value {
        let mut object = Map::new();
        object.insert("permissionMode".to_owned(), json!(self.permission_mode));
        if let Some(tools) = self.tools {
            object.insert("tools".to_owned(), json!(tools));
        }
        if let Some(tools) = self.allowed_tools {
            object.insert("allowedTools".to_owned(), json!(tools));
        }
        if self.allow_dangerously_skip_permissions {
            object.insert("allowDangerouslySkipPermissions".to_owned(), json!(true));
        }
        object.insert(
            "installPermissionCallback".to_owned(),
            json!(self.install_permission_callback),
        );
        Value::Object(object)
    }
}

/// `sandboxPolicyKindForClaudeRuntimePolicy`.
pub fn sandbox_policy_kind(runtime_policy: &Value) -> Option<&str> {
    let kind = runtime_policy
        .get("sandboxPolicy")
        .and_then(|policy| policy.get("type"))
        .and_then(Value::as_str)?;
    matches!(
        kind,
        "dangerFullAccess" | "externalSandbox" | "readOnly" | "workspaceWrite"
    )
    .then_some(kind)
}

/// `readOnlyPolicyAllowsGlobalReads`.
fn read_only_policy_allows_global_reads(runtime_policy: &Value) -> bool {
    let Some(policy) = runtime_policy.get("sandboxPolicy") else {
        return false;
    };
    policy.get("type").and_then(Value::as_str) == Some("readOnly")
        && policy
            .get("access")
            .and_then(|access| access.get("type"))
            .and_then(Value::as_str)
            == Some("fullAccess")
}

/// `permissionModeForClaudeRuntimePolicy`. `None` for a `runtimeMode` outside the four the
/// contract allows (TS would return `undefined`).
pub fn permission_mode_for_claude_runtime_policy(runtime_policy: &Value) -> Option<&'static str> {
    let field = |key: &str| runtime_policy.get(key).and_then(Value::as_str);
    if field("interactionMode") == Some("plan") {
        return Some("plan");
    }
    let runtime_mode = field("runtimeMode");
    let approval_policy = runtime_policy.get("approvalPolicy");
    if field("approvalPolicy") == Some("never") {
        return Some(match sandbox_policy_kind(runtime_policy) {
            Some("readOnly") => "dontAsk",
            Some("dangerFullAccess" | "externalSandbox") => "bypassPermissions",
            _ => match runtime_mode {
                Some("approval-required") => "dontAsk",
                Some("auto-accept-edits") => "acceptEdits",
                _ => "bypassPermissions",
            },
        });
    }
    if approval_policy.is_some() {
        return Some("default");
    }
    match sandbox_policy_kind(runtime_policy) {
        Some("readOnly") => return Some("dontAsk"),
        Some("dangerFullAccess") => {
            return Some(if runtime_mode == Some("approval-required") {
                "default"
            } else {
                "bypassPermissions"
            });
        }
        _ => {}
    }
    match runtime_mode {
        Some("approval-required") => Some("default"),
        Some("auto-accept-edits") => Some("acceptEdits"),
        Some("auto") => Some("auto"),
        Some("full-access") => Some("bypassPermissions"),
        _ => None,
    }
}

/// `claudeRuntimeQueryPolicyForRuntimePolicy`. `availability` defaults to
/// `CLAUDE_BYPASS_FULLY_AVAILABLE` (both `false`) in TS.
pub fn claude_runtime_query_policy_for_runtime_policy(
    runtime_policy: &Value,
    availability: ClaudeBypassAvailability,
) -> Option<ClaudeRuntimeQueryPolicy> {
    let requested_mode = permission_mode_for_claude_runtime_policy(runtime_policy)?;
    let downgraded = requested_mode == "bypassPermissions" && availability.bypass_disabled;
    let permission_mode = if downgraded {
        if availability.auto_disabled {
            "default"
        } else {
            "auto"
        }
    } else {
        requested_mode
    };
    let read_only_tools = (sandbox_policy_kind(runtime_policy) == Some("readOnly"))
        .then_some(CLAUDE_READ_ONLY_ALLOWED_TOOLS);
    let allowed_tools =
        read_only_tools.filter(|_| read_only_policy_allows_global_reads(runtime_policy));
    // acceptEdits approves edits before the callback; the callback must ask for everything else.
    let install_permission_callback = downgraded
        || match runtime_policy.get("approvalPolicy") {
            None => matches!(
                runtime_policy.get("runtimeMode").and_then(Value::as_str),
                Some("approval-required" | "auto-accept-edits")
            ),
            Some(approval) => approval.as_str() != Some("never"),
        };
    Some(ClaudeRuntimeQueryPolicy {
        permission_mode,
        tools: read_only_tools,
        allowed_tools,
        allow_dangerously_skip_permissions: permission_mode == "bypassPermissions",
        // Claude routes Plan-mode writes to the callback even in Auto or Full access.
        install_permission_callback: permission_mode == "plan" || install_permission_callback,
    })
}

#[cfg(test)]
#[path = "claude_query_options_tests.rs"]
mod tests;
