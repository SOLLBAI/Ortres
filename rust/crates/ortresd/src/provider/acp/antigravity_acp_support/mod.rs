#![allow(dead_code)]

//! Port of `apps/server/src/provider/acp/AntigravityAcpSupport.ts` lines 1–334 (part 1): release
//! gates, session modes, permission answers, model selection and the ACP runtime options for
//! Antigravity. ACP values stay decoded JSON.

use std::future::Future;
use std::sync::Arc;

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use ortres_provider::antigravity_session_repairs::normalize_antigravity_session_update;
use ortres_provider::server_client_policy::{acp_permission_disposition, unknown_record};
use ortres_shared::server_settings::ANTIGRAVITY_DEFAULT_MODEL;
use ortres_store::thread_wait::T3_MCP_TOOL_NAMES;
use serde::Serialize;
use serde_json::{Map, Value, json};
use tokio::sync::Mutex;

use crate::antigravity_auth_support::rule_copies_json::{
    OnAuthorizationUrlFn, make_antigravity_stderr_handler, make_antigravity_stdout_transform,
};
use crate::antigravity_auth_support::{AcpErrorSurface, AcpRequestError, AntigravityAuthMethod};
use crate::list_folders::is_js_space;

pub mod image_mime_types;

pub use ortres_provider::server_client_policy::{AcpPermissionDisposition, AcpRuntimePolicy};

fn js_trim(value: &str) -> &str {
    value.trim_matches(is_js_space)
}

/// `parseAntigravityVersion`: `/^(\d+)\.(\d+)\.(\d+)/`.
fn parse_antigravity_version(version: Option<&str>) -> Option<[f64; 3]> {
    let mut rest = js_trim(version?);
    let mut parsed = [0.0; 3];
    for (index, part) in parsed.iter_mut().enumerate() {
        if index > 0 {
            rest = rest.strip_prefix('.')?;
        }
        let end = rest
            .find(|character: char| !character.is_ascii_digit())
            .unwrap_or(rest.len());
        let (digits, tail) = rest.split_at(end);
        *part = digits.parse().ok()?;
        rest = tail;
    }
    Some(parsed)
}

/// `compareVersions(parsed, release) >= 0`; an unknown version is older than every release.
fn is_at_least(version: Option<&str>, release: [f64; 3]) -> bool {
    parse_antigravity_version(version).is_some_and(|parsed| parsed >= release)
}

/// `agy acp` 1.5.1 offers every model to every ACP client; older runtimes allowlist editors.
const OPEN_MODEL_ACCESS_RELEASE: [f64; 3] = [1.0, 5.0, 1.0];
/// `agy acp` 1.5.0 steers a running turn with the next prompt; the 1.4 harness queues it.
const PROMPT_STEERING_RELEASE: [f64; 3] = [1.0, 5.0, 0.0];

/// `antigravitySteersWithPrompt`.
pub fn antigravity_steers_with_prompt(initialize_result: &Value) -> bool {
    let version = initialize_result
        .pointer("/agentInfo/version")
        .and_then(Value::as_str);
    is_at_least(version, PROMPT_STEERING_RELEASE)
}

/// `antigravityAppendsSystemPrompt`.
pub fn antigravity_appends_system_prompt(initialize_result: &Value) -> bool {
    initialize_result.pointer("/agentCapabilities/_meta/antigravity/systemPrompt/append")
        == Some(&Value::Bool(true))
}

/// `antigravitySessionMeta`.
pub fn antigravity_session_meta(
    initialize_result: &Value,
    system_prompt_append: Option<&str>,
) -> Option<Value> {
    system_prompt_append
        .filter(|_| antigravity_appends_system_prompt(initialize_result))
        .map(|append| json!({ "antigravity": { "systemPrompt": { "append": append } } }))
}

/// `AcpSessionRuntimeOptions["clientInfo"]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AcpClientInfo {
    pub name: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<&'static str>,
    pub version: String,
}

/// `antigravityClientInfo`. Older releases offer non-Gemini models only to allowlisted clients such
/// as Zed. `package_version` is the version in `apps/server/package.json`.
pub fn antigravity_client_info(version: Option<&str>, package_version: &str) -> AcpClientInfo {
    if is_at_least(version, OPEN_MODEL_ACCESS_RELEASE) {
        AcpClientInfo {
            name: "t3-code",
            title: Some("Ortres"),
            version: package_version.to_owned(),
        }
    } else {
        AcpClientInfo {
            name: "zed",
            title: None,
            version: "0.0.0".to_owned(),
        }
    }
}

/// `AntigravityAcpRuntimeInput`. `Base` is every other `AcpSessionRuntimeOptions` field, which
/// passes through unread.
pub struct AntigravityAcpRuntimeInput<Base> {
    pub base: Base,
    pub on_authorization_url: Option<OnAuthorizationUrlFn>,
    /// Serve `fs/read_text_file` from T3 instead of the agent's native reader.
    pub client_file_reads: bool,
    pub client_capabilities: Map<String, Value>,
    /// The installed version, known before `initialize`; it picks the client name.
    pub runtime_version: Option<String>,
    /// Conversational sessions only; helpers and probes leave the system prompt untouched.
    pub session_system_prompt_append: Option<String>,
    pub auth_method: Option<AntigravityAuthMethod>,
    pub package_version: String,
}

/// The agent's stdout.
pub type AcpStdout = BoxStream<'static, Result<Vec<u8>, AcpErrorSurface>>;
/// `AcpSessionRuntimeOptions["transformSessionUpdate"]`.
pub type TransformSessionUpdateFn = Arc<dyn Fn(Value) -> Value + Send + Sync>;

/// `AcpSessionRuntimeOptions["sessionMeta"]`: takes the `InitializeResponse`.
pub type SessionMetaFn = Arc<dyn Fn(&Value) -> Option<Value> + Send + Sync>;

/// The `AcpSessionRuntimeOptions` Antigravity decides, beside the caller's `base`.
pub struct AntigravityAcpSessionOptions<Base> {
    pub base: Base,
    pub auth_method_id: &'static str,
    pub authenticate_eagerly: bool,
    pub resume_method: &'static str,
    pub cancel_behavior: &'static str,
    pub client_info: AcpClientInfo,
    pub session_meta: SessionMetaFn,
    pub client_capabilities: Value,
    pub transform_stdout: Box<dyn Fn(AcpStdout) -> AcpStdout + Send + Sync>,
    pub on_stderr:
        Arc<dyn Fn(String) -> BoxFuture<'static, Result<(), AcpErrorSurface>> + Send + Sync>,
    pub transform_session_update: TransformSessionUpdateFn,
}

/// `makeAntigravityAcpRuntime`. `make_runtime` is `AcpSessionRuntime.layer`.
pub async fn make_antigravity_acp_runtime<Base, Runtime, Error, Made>(
    input: AntigravityAcpRuntimeInput<Base>,
    make_runtime: impl FnOnce(AntigravityAcpSessionOptions<Base>) -> Made,
) -> Result<Runtime, Error>
where
    Made: Future<Output = Result<Runtime, Error>>,
{
    let mut client_capabilities = input.client_capabilities;
    // Advertising writes swaps the agent's diff edits for whole-file client_edit_file.
    client_capabilities.insert(
        "fs".to_owned(),
        json!({ "readTextFile": input.client_file_reads, "writeTextFile": false }),
    );
    client_capabilities.insert("terminal".to_owned(), Value::Bool(false));
    let system_prompt_append = input.session_system_prompt_append;
    let stderr = Arc::new(Mutex::new(make_antigravity_stderr_handler(
        input.on_authorization_url.clone(),
    )));
    make_runtime(AntigravityAcpSessionOptions {
        base: input.base,
        auth_method_id: input
            .auth_method
            .map_or("oauth-personal", AntigravityAuthMethod::as_str),
        authenticate_eagerly: true,
        resume_method: "resume",
        cancel_behavior: "wait-for-prompt",
        client_info: antigravity_client_info(
            input.runtime_version.as_deref(),
            &input.package_version,
        ),
        session_meta: Arc::new(move |initialize_result| {
            antigravity_session_meta(initialize_result, system_prompt_append.as_deref())
        }),
        client_capabilities: Value::Object(client_capabilities),
        transform_stdout: Box::new(make_antigravity_stdout_transform(
            input.on_authorization_url,
        )),
        on_stderr: Arc::new(move |text| {
            let stderr = Arc::clone(&stderr);
            Box::pin(async move { stderr.lock().await.handle(&text).await })
        }),
        transform_session_update: Arc::new(|notification| {
            normalize_antigravity_session_update(&notification)
        }),
    })
    .await
}

/// `antigravityPermissionMode`. `None` for a string that is no `RuntimeMode`.
pub fn antigravity_permission_mode(runtime_mode: &str) -> Option<&'static str> {
    match runtime_mode {
        "full-access" => Some("yolo"),
        "auto-accept-edits" => Some("auto_edit"),
        "auto" => Some("auto"),
        "approval-required" => Some("default"),
        _ => None,
    }
}

/// `antigravitySessionMode`. The agy CLI rejects `yolo` and `auto_edit`, and sessions without
/// native Auto reject `auto`. Those stay in `default`, where it asks before acting and T3 answers
/// from the live runtime policy, so permission changes apply on the next turn without a restart.
/// `mode_state` is the `AcpSessionModeState`.
pub fn antigravity_session_mode<'a>(mode_id: &'a str, mode_state: Option<&Value>) -> &'a str {
    let offers_auto = || {
        mode_state
            .and_then(|state| state.get("availableModes"))
            .and_then(Value::as_array)
            .is_some_and(|modes| {
                modes
                    .iter()
                    .any(|mode| mode.get("id").and_then(Value::as_str) == Some("auto"))
            })
    };
    match mode_id {
        "yolo" | "auto_edit" => "default",
        "auto" if !offers_auto() => "default",
        _ => mode_id,
    }
}

/// `ANTIGRAVITY_T3_MCP_TITLE`: `/^Run mcp_t3-code_(?<tool>[A-Za-z0-9_]+)\??$/`. Only calls that
/// name T3's server: before agy 1.5.8 "Running <tool>" names no server, so another MCP server's
/// tool of the same name would pass.
const ANTIGRAVITY_T3_MCP_TITLE: &str = "Run mcp_t3-code_";

/// `ANTIGRAVITY_PROXIED_MCP_TITLE`: `/^MCP Tool (?<tool>[A-Za-z0-9_]+)\??$/`. call_mcp_tool is the
/// one call whose rawInput names a server and tool; in every other call rawInput is the tool's own
/// arguments.
const ANTIGRAVITY_PROXIED_MCP_TITLE: &str = "MCP Tool ";

fn titled_tool<'a>(title: &'a str, prefix: &str) -> Option<&'a str> {
    let tool = title.strip_prefix(prefix)?;
    let tool = tool.strip_suffix('?').unwrap_or(tool);
    (!tool.is_empty()
        && tool
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_'))
    .then_some(tool)
}

/// `isAntigravityT3McpRequest`.
fn is_antigravity_t3_mcp_request(request: &Value) -> bool {
    let title = request
        .pointer("/toolCall/title")
        .and_then(Value::as_str)
        .map(js_trim)
        .unwrap_or_default();
    let raw_input = request
        .pointer("/toolCall/rawInput")
        .and_then(unknown_record);
    let input = |key: &str| {
        raw_input
            .and_then(|input| input.get(key))
            .and_then(Value::as_str)
    };
    if let Some(tool) = titled_tool(title, ANTIGRAVITY_PROXIED_MCP_TITLE) {
        return input("ServerName") == Some("t3-code")
            && input("ToolName") == Some(tool)
            && T3_MCP_TOOL_NAMES.contains(&tool);
    }
    input("CommandLine").is_none()
        && titled_tool(title, ANTIGRAVITY_T3_MCP_TITLE)
            .is_some_and(|tool| T3_MCP_TOOL_NAMES.contains(&tool))
}

/// `antigravityPermissionDisposition`.
pub fn antigravity_permission_disposition(
    policy: &AcpRuntimePolicy,
    request: &Value,
) -> AcpPermissionDisposition {
    let disposition = acp_permission_disposition(policy, request);
    if disposition == AcpPermissionDisposition::Deny {
        return disposition;
    }
    let never_asks = policy
        .approval_policy
        .as_ref()
        .is_none_or(|approval| approval == "never");
    // T3 authorizes its own MCP server, so Auto and Auto-accept edits run it unasked, as Claude does.
    if matches!(policy.runtime_mode.as_str(), "auto" | "auto-accept-edits")
        && never_asks
        && is_antigravity_t3_mcp_request(request)
    {
        return AcpPermissionDisposition::Allow;
    }
    // agy's Auto has already reviewed what it sends; the user decides unless the sandbox forbids it.
    if policy.runtime_mode == "auto" {
        AcpPermissionDisposition::Ask
    } else {
        disposition
    }
}

/// `antigravityRuntimeModeForSessionMode`: the runtime mode an Antigravity session mode grants; the
/// inverse of `antigravity_permission_mode`.
pub fn antigravity_runtime_mode_for_session_mode(mode_id: &str) -> Option<&'static str> {
    match mode_id {
        "yolo" => Some("full-access"),
        "auto_edit" => Some("auto-accept-edits"),
        "auto" => Some("auto"),
        "default" => Some("approval-required"),
        _ => None,
    }
}

/// `antigravityModelOptions`: the choices of the `model` select, out of their groups.
pub fn antigravity_model_options(config_options: &[Value]) -> Vec<&Value> {
    let Some(model) = config_options
        .iter()
        .find(|option| option.get("id").and_then(Value::as_str) == Some("model"))
        .filter(|model| model.get("type").and_then(Value::as_str) == Some("select"))
    else {
        return Vec::new();
    };
    options_of(model)
        .iter()
        .flat_map(|entry| {
            if entry.get("value").is_some() {
                std::slice::from_ref(entry)
            } else {
                options_of(entry)
            }
        })
        .collect()
}

fn options_of(value: &Value) -> &[Value] {
    value
        .get("options")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

/// `antigravityThinkingConfig`: runtime 1.4 reports thinking as its own option; 1.3 encoded it in
/// the model ID.
pub fn antigravity_thinking_config(config_options: Option<&[Value]>) -> Option<&Value> {
    config_options?
        .iter()
        .find(|option| option.get("category").and_then(Value::as_str) == Some("thought_level"))
        .filter(|option| option.get("type").and_then(Value::as_str) == Some("select"))
}

fn offers_model(config_options: &[Value], model: &str) -> bool {
    antigravity_model_options(config_options)
        .iter()
        .any(|option| option.get("value").and_then(Value::as_str) == Some(model))
}

/// `legacyAntigravityFamily`. Runtime 1.4 lists `gemini-3.8-flash` where 1.3 listed
/// `gemini-3.8-flash-high`. The agent still accepts the old IDs, so pass them through; the current
/// model may have no thinking option.
fn legacy_antigravity_family<'a>(config_options: &'a [Value], model: &str) -> Option<&'a str> {
    // Every match is a prefix of `model`, so equal lengths are equal families.
    antigravity_model_options(config_options)
        .into_iter()
        .filter_map(|option| option.get("value")?.as_str())
        .filter(|family| {
            model
                .strip_prefix(family)
                .is_some_and(|rest| rest.starts_with('-'))
        })
        .max_by_key(|family| family.len())
}

fn current_model(config_options: &[Value]) -> Option<&str> {
    config_options
        .iter()
        .find(|option| option.get("id").and_then(Value::as_str) == Some("model"))
        .filter(|model| model.get("type").and_then(Value::as_str) == Some("select"))?
        .get("currentValue")?
        .as_str()
}

/// `input.model && input.model !== ANTIGRAVITY_DEFAULT_MODEL`.
fn explicit_model(model: Option<&str>) -> Option<&str> {
    model.filter(|model| !model.is_empty() && *model != ANTIGRAVITY_DEFAULT_MODEL)
}

/// `resolveAntigravityModel`.
fn resolve_antigravity_model<'a>(
    config_options: &'a [Value],
    model: Option<&'a str>,
    default_model: Option<&'a str>,
) -> Option<&'a str> {
    explicit_model(model)
        .or_else(|| {
            default_model.filter(|default_model| {
                !default_model.is_empty()
                    && (offers_model(config_options, default_model)
                        || legacy_antigravity_family(config_options, default_model).is_some())
            })
        })
        .or_else(|| current_model(config_options))
}

/// The `AcpSessionRuntime` methods a model selection uses.
pub trait AntigravityModelRuntime: Send + Sync {
    fn get_config_options(&self) -> BoxFuture<'_, Vec<Value>>;
    fn set_model<'a>(&'a self, model: &'a str) -> BoxFuture<'a, Result<(), AcpErrorSurface>>;
    fn set_config_option<'a>(
        &'a self,
        config_id: &'a str,
        value: &'a str,
        allow_unlisted_value: bool,
    ) -> BoxFuture<'a, Result<(), AcpErrorSurface>>;
}

/// `applyAntigravityAcpModelSelection`. Never replaces a saved selection with the default returned
/// by a cold resume.
pub async fn apply_antigravity_acp_model_selection<E>(
    runtime: &impl AntigravityModelRuntime,
    model: Option<&str>,
    default_model: Option<&str>,
    map_error: impl Fn(AcpErrorSurface) -> E,
) -> Result<Option<String>, E> {
    let config_options = runtime.get_config_options().await;
    let current = current_model(&config_options);
    let resolved = match resolve_antigravity_model(&config_options, model, default_model) {
        Some(resolved) if explicit_model(model).is_some() || Some(resolved) != current => resolved,
        _ => return Ok(current.map(str::to_owned)),
    };
    if !offers_model(&config_options, resolved) {
        let Some(family) = legacy_antigravity_family(&config_options, resolved) else {
            return Err(map_error(invalid_params(format!(
                "Antigravity model '{resolved}' is unavailable for this Google account. Select an available model."
            ))));
        };
        runtime
            .set_config_option("model", resolved, true)
            .await
            .map_err(map_error)?;
        return Ok(Some(family.to_owned()));
    }
    runtime.set_model(resolved).await.map_err(map_error)?;
    Ok(Some(resolved.to_owned()))
}

/// `AcpRequestError.invalidParams`.
fn invalid_params(error_message: String) -> AcpErrorSurface {
    AcpErrorSurface::Request(AcpRequestError {
        code: -32602,
        error_message,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex as StdMutex;

    use futures::StreamExt;
    use pretty_assertions::assert_eq;

    use super::*;

    const AUTHORIZATION_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth?response_type=code&redirect_uri=http%3A%2F%2F127.0.0.1%3A51234%2F&state=test-state";

    #[test]
    fn gates_the_system_append_and_the_client_name_by_release() {
        for (version, own_name, advertised_append) in [
            (Some("1.5.0"), false, false),
            (Some("1.5.1"), true, false),
            (Some("1.5.7"), true, true),
            (None, false, false),
            (Some("unknown"), false, false),
        ] {
            let mut initialize = json!({ "protocolVersion": 1 });
            if advertised_append {
                initialize["agentCapabilities"] =
                    json!({ "_meta": { "antigravity": { "systemPrompt": { "append": true } } } });
            }
            if let Some(version) = version {
                initialize["agentInfo"] =
                    json!({ "name": "Antigravity ACP Server", "version": version });
            }
            // Helpers send no append.
            assert_eq!(antigravity_session_meta(&initialize, None), None);
            assert_eq!(
                antigravity_session_meta(&initialize, Some("<pull_request_linking/>")),
                advertised_append.then(|| json!({
                    "antigravity": { "systemPrompt": { "append": "<pull_request_linking/>" } },
                }))
            );
            assert_eq!(
                antigravity_client_info(version, "1.1.0").name,
                if own_name { "t3-code" } else { "zed" }
            );
        }
    }

    #[test]
    fn steers_with_the_next_prompt_from_release_1_5_0() {
        for (version, steers) in [
            (json!("1.4.9"), false),
            (json!(" 1.5.0-rc.1 "), true),
            (json!("1.10.0"), true),
            (json!("2.0"), false),
            (Value::Null, false),
        ] {
            let initialize = json!({ "agentInfo": { "version": version } });
            assert_eq!(antigravity_steers_with_prompt(&initialize), steers);
        }
    }

    #[test]
    fn runs_auto_only_when_the_session_offers_it() {
        for (offered, expected) in [
            (vec!["default", "accept-edits", "auto", "plan"], "auto"),
            (vec!["default", "accept-edits", "plan"], "default"),
        ] {
            let modes: Vec<Value> = offered
                .iter()
                .map(|id| json!({ "id": id, "name": id }))
                .collect();
            let state = json!({ "currentModeId": "default", "availableModes": modes });
            assert_eq!(antigravity_session_mode("auto", Some(&state)), expected);
        }
        assert_eq!(antigravity_session_mode("auto", None), "default");
        assert_eq!(antigravity_session_mode("yolo", None), "default");
        assert_eq!(antigravity_session_mode("auto_edit", None), "default");
        assert_eq!(antigravity_session_mode("plan", None), "plan");
    }

    fn policy(value: Value) -> AcpRuntimePolicy {
        serde_json::from_value(value).unwrap()
    }

    fn allow_once() -> Value {
        json!([{ "optionId": "allow", "name": "Allow", "kind": "allow_once" }])
    }

    #[test]
    fn asks_about_the_requests_agys_auto_sends() {
        for kind in ["execute", "read"] {
            let request = json!({
                "sessionId": "session-1",
                "toolCall": { "toolCallId": "call-1", "title": "Tool call", "kind": kind },
                "options": allow_once(),
            });
            let policy = policy(json!({ "runtimeMode": "auto", "cwd": null }));
            assert_eq!(
                antigravity_permission_disposition(&policy, &request),
                AcpPermissionDisposition::Ask
            );
        }
    }

    #[test]
    fn keeps_the_sandboxs_denials_in_auto() {
        for sandbox in [
            json!({ "type": "readOnly" }),
            json!({ "type": "workspaceWrite", "writableRoots": [] }),
        ] {
            let request = json!({
                "sessionId": "session-1",
                "toolCall": {
                    "toolCallId": "call-1",
                    "title": "Edit",
                    "kind": "edit",
                    "locations": [{ "path": "/outside-workspace/file.txt" }],
                },
                "options": allow_once(),
            });
            let policy = policy(json!({
                "runtimeMode": "auto",
                "cwd": "/workspace",
                "sandboxPolicy": sandbox,
            }));
            assert_eq!(
                antigravity_permission_disposition(&policy, &request),
                AcpPermissionDisposition::Deny
            );
        }
    }

    #[test]
    fn runs_only_server_qualified_t3_mcp_calls_unasked() {
        let request = |title: &str, raw_input: Value| {
            json!({
                "sessionId": "session-1",
                "toolCall": {
                    "toolCallId": "call-1",
                    "title": title,
                    "kind": "execute",
                    "rawInput": raw_input,
                },
                "options": allow_once(),
            })
        };
        let named = |server: &str, tool: &str| json!({ "ServerName": server, "ToolName": tool });
        for runtime_mode in ["auto", "auto-accept-edits"] {
            let base = json!({ "runtimeMode": runtime_mode, "cwd": "/workspace" });
            let with = |key: &str, value: Value| {
                let mut changed = base.clone();
                changed[key] = value;
                policy(changed)
            };
            for t3_call in [
                request("Run mcp_t3-code_t3_thread_list?", Value::Null),
                request("MCP Tool delegate_task", named("t3-code", "delegate_task")),
            ] {
                assert_eq!(
                    antigravity_permission_disposition(&policy(base.clone()), &t3_call),
                    AcpPermissionDisposition::Allow
                );
                assert_eq!(
                    antigravity_permission_disposition(
                        &with("approvalPolicy", json!("on-request")),
                        &t3_call
                    ),
                    AcpPermissionDisposition::Ask
                );
                assert_eq!(
                    antigravity_permission_disposition(
                        &with("sandboxPolicy", json!({ "type": "readOnly" })),
                        &t3_call
                    ),
                    AcpPermissionDisposition::Deny
                );
            }
            for other_call in [
                // Names no server, so another MCP server's tool of the same name looks identical.
                request("Running preview_status", Value::Null),
                request("Run mcp_github_create_issue", Value::Null),
                request("MCP Tool preview_status", named("other", "preview_status")),
                request(
                    "Run mcp_t3-code_preview_status",
                    json!({ "CommandLine": "Run mcp_t3-code_preview_status" }),
                ),
                // A directly called tool's rawInput is its own arguments, whatever their names.
                request(
                    "Run mcp_github_create_issue",
                    named("t3-code", "delegate_task"),
                ),
                request("Running create_issue", named("t3-code", "delegate_task")),
                // call_mcp_tool is titled for the tool it calls.
                request("MCP Tool create_issue", named("t3-code", "delegate_task")),
            ] {
                assert_eq!(
                    antigravity_permission_disposition(&policy(base.clone()), &other_call),
                    AcpPermissionDisposition::Ask,
                    "{other_call}"
                );
            }
        }
    }

    #[test]
    fn maps_runtime_modes_to_session_modes_and_back() {
        for (runtime_mode, mode_id) in [
            ("full-access", "yolo"),
            ("auto-accept-edits", "auto_edit"),
            ("auto", "auto"),
            ("approval-required", "default"),
        ] {
            assert_eq!(antigravity_permission_mode(runtime_mode), Some(mode_id));
            assert_eq!(
                antigravity_runtime_mode_for_session_mode(mode_id),
                Some(runtime_mode)
            );
        }
        assert_eq!(antigravity_runtime_mode_for_session_mode("plan"), None);
    }

    #[test]
    fn lists_model_choices_out_of_their_groups() {
        let option = |value: &str| json!({ "value": value, "name": value });
        let options = [
            json!({ "id": "mode", "type": "select", "options": [option("x")] }),
            json!({
                "id": "model",
                "type": "select",
                "options": [
                    option("a"),
                    { "groupId": "g", "name": "G", "options": [option("b"), option("c")] },
                ],
            }),
        ];
        let values: Vec<_> = antigravity_model_options(&options)
            .into_iter()
            .map(|choice| choice["value"].clone())
            .collect();
        assert_eq!(values, ["a", "b", "c"]);
        assert!(antigravity_model_options(&options[..1]).is_empty());
        let boolean = [json!({ "id": "model", "type": "boolean" })];
        assert!(antigravity_model_options(&boolean).is_empty());
    }

    struct ModelRuntime {
        config_options: Vec<Value>,
        selections: StdMutex<Vec<String>>,
    }

    impl AntigravityModelRuntime for ModelRuntime {
        fn get_config_options(&self) -> BoxFuture<'_, Vec<Value>> {
            Box::pin(async { self.config_options.clone() })
        }
        fn set_model<'a>(&'a self, model: &'a str) -> BoxFuture<'a, Result<(), AcpErrorSurface>> {
            self.selections.lock().unwrap().push(model.to_owned());
            Box::pin(async { Ok(()) })
        }
        fn set_config_option<'a>(
            &'a self,
            config_id: &'a str,
            value: &'a str,
            allow_unlisted_value: bool,
        ) -> BoxFuture<'a, Result<(), AcpErrorSurface>> {
            let suffix = if allow_unlisted_value {
                " (unlisted)"
            } else {
                ""
            };
            let selection = format!("{config_id}={value}{suffix}");
            self.selections.lock().unwrap().push(selection);
            Box::pin(async { Ok(()) })
        }
    }

    fn model_config() -> Value {
        json!({
            "id": "model",
            "name": "Model",
            "type": "select",
            "currentValue": "gemini-default",
            "options": [
                { "value": "gemini-default", "name": "Gemini default" },
                { "value": "gemini-saved", "name": "Gemini saved" },
            ],
        })
    }

    async fn select_model(
        config: Value,
        model: Option<&str>,
        default_model: Option<&str>,
    ) -> (Result<Option<String>, AcpErrorSurface>, Vec<String>) {
        let runtime = ModelRuntime {
            config_options: vec![config],
            selections: StdMutex::default(),
        };
        let selected =
            apply_antigravity_acp_model_selection(&runtime, model, default_model, |cause| cause)
                .await;
        (selected, runtime.selections.into_inner().unwrap())
    }

    fn selected(
        model: &str,
        selections: &[&str],
    ) -> (Result<Option<String>, AcpErrorSurface>, Vec<String>) {
        (
            Ok(Some(model.to_owned())),
            selections.iter().map(|&entry| entry.to_owned()).collect(),
        )
    }

    #[tokio::test]
    async fn restores_the_saved_model_instead_of_the_cold_resume_default() {
        assert_eq!(
            select_model(model_config(), Some("gemini-saved"), None).await,
            selected("gemini-saved", &["gemini-saved"])
        );
    }

    #[tokio::test]
    async fn uses_the_native_default_without_sending_an_internal_model_id() {
        // `undefined` and `null` are both `None`.
        for model in [None, Some(ANTIGRAVITY_DEFAULT_MODEL), Some("")] {
            assert_eq!(
                select_model(model_config(), model, None).await,
                selected("gemini-default", &[])
            );
        }
    }

    #[tokio::test]
    async fn selects_the_manifest_default_for_the_alias_when_the_account_offers_it() {
        let alias = Some(ANTIGRAVITY_DEFAULT_MODEL);
        assert_eq!(
            select_model(model_config(), alias, Some("gemini-saved")).await,
            selected("gemini-saved", &["gemini-saved"])
        );
        assert_eq!(
            select_model(model_config(), alias, Some("gemini-not-offered")).await,
            selected("gemini-default", &[])
        );
    }

    #[tokio::test]
    async fn rejects_unavailable_or_non_native_model_ids_without_a_fallback() {
        for model in [
            "gemini-removed",
            "Gemini saved",
            "gemini-saved[reasoning=high]",
        ] {
            let (result, selections) = select_model(model_config(), Some(model), None).await;
            let Err(AcpErrorSurface::Request(error)) = result else {
                panic!("expected a request error");
            };
            assert_eq!(error.code, -32602);
            assert!(
                error
                    .error_message
                    .contains(&format!("'{model}' is unavailable"))
            );
            assert!(selections.is_empty());
        }
    }

    #[tokio::test]
    async fn accepts_exact_model_ids_from_grouped_native_options() {
        let mut config = model_config();
        config["options"] =
            json!([{ "groupId": "gemini", "name": "Gemini", "options": config["options"] }]);
        assert_eq!(
            select_model(config, Some("gemini-saved"), None).await,
            selected("gemini-saved", &["gemini-saved"])
        );
    }

    #[tokio::test]
    async fn passes_a_model_id_saved_on_runtime_1_3_to_the_agent_as_its_1_4_family() {
        // The cold-resume model has no thinking option, so the level is unknown locally.
        let mut config = model_config();
        config["currentValue"] = json!("gpt-oss-120b-medium");
        config["options"] = json!([
            { "value": "gemini-3.8-flash", "name": "Gemini 3.8 Flash" },
            { "value": "gpt-oss-120b-medium", "name": "GPT-OSS 120B (Medium)" },
        ]);
        assert_eq!(
            select_model(config, Some("gemini-3.8-flash-low"), None).await,
            selected(
                "gemini-3.8-flash",
                &["model=gemini-3.8-flash-low (unlisted)"]
            )
        );
    }

    #[test]
    fn finds_the_thinking_option() {
        let thinking = json!({ "id": "t", "category": "thought_level", "type": "select" });
        let options = [model_config(), thinking.clone()];
        assert_eq!(antigravity_thinking_config(Some(&options)), Some(&thinking));
        assert_eq!(antigravity_thinking_config(Some(&options[..1])), None);
        assert_eq!(antigravity_thinking_config(None), None);
        let boolean = [json!({ "category": "thought_level", "type": "boolean" })];
        assert_eq!(antigravity_thinking_config(Some(&boolean)), None);
    }

    fn runtime_input(
        on_authorization_url: Option<OnAuthorizationUrlFn>,
    ) -> AntigravityAcpRuntimeInput<&'static str> {
        AntigravityAcpRuntimeInput {
            base: "base",
            on_authorization_url,
            client_file_reads: true,
            client_capabilities: json!({ "elicitation": { "form": {} }, "terminal": true })
                .as_object()
                .unwrap()
                .clone(),
            runtime_version: Some("1.5.1".to_owned()),
            session_system_prompt_append: Some("append".to_owned()),
            auth_method: None,
            package_version: "1.1.0".to_owned(),
        }
    }

    #[tokio::test]
    async fn builds_the_runtime_options() {
        let urls = Arc::new(StdMutex::new(Vec::new()));
        let on_authorization_url: OnAuthorizationUrlFn = {
            let urls = Arc::clone(&urls);
            Arc::new(move |url| {
                urls.lock().unwrap().push(url);
                Box::pin(async { Ok(()) })
            })
        };
        let options = make_antigravity_acp_runtime(
            runtime_input(Some(on_authorization_url)),
            |options| async { Ok::<_, AcpErrorSurface>(options) },
        )
        .await
        .unwrap();
        assert_eq!(options.base, "base");
        assert_eq!(options.auth_method_id, "oauth-personal");
        assert!(options.authenticate_eagerly);
        assert_eq!(options.resume_method, "resume");
        assert_eq!(options.cancel_behavior, "wait-for-prompt");
        assert_eq!(
            serde_json::to_value(&options.client_info).unwrap(),
            json!({ "name": "t3-code", "title": "Ortres", "version": "1.1.0" })
        );
        assert_eq!(
            options.client_capabilities,
            json!({
                "elicitation": { "form": {} },
                "terminal": false,
                "fs": { "readTextFile": true, "writeTextFile": false },
            })
        );
        let initialized = json!({
            "agentCapabilities": { "_meta": { "antigravity": { "systemPrompt": { "append": true } } } },
        });
        assert_eq!(
            (options.session_meta)(&initialized),
            Some(json!({ "antigravity": { "systemPrompt": { "append": "append" } } }))
        );
        assert_eq!(
            (options.transform_session_update)(json!({
                "sessionId": "session-1",
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "call_t3_send",
                    "title": "Run mcp_t3-code_send_to_user",
                    "rawInput": { "message": "Hello", "toolSummary": "Send greeting" },
                },
            })),
            json!({
                "sessionId": "session-1",
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "call_t3_send",
                    "title": "Run mcp_t3-code_send_to_user",
                    "rawInput": { "message": "Hello" },
                },
            })
        );

        let prefix = crate::antigravity_auth_support::ANTIGRAVITY_AUTH_STDOUT_PREFIX;
        let chunk = format!("{prefix}{AUTHORIZATION_URL}\n{{}}\n").into_bytes();
        let stdout = futures::stream::iter([Ok(chunk)]).boxed();
        let lines: Vec<_> = (options.transform_stdout)(stdout).collect().await;
        assert_eq!(lines, [Ok(b"{}\n".to_vec())]);
        // One link split over two chunks reaches the same handler.
        let (first, second) = AUTHORIZATION_URL.split_at(20);
        (options.on_stderr)(format!("{prefix}{first}"))
            .await
            .unwrap();
        (options.on_stderr)(format!("{second}\n")).await.unwrap();
        assert_eq!(
            *urls.lock().unwrap(),
            [AUTHORIZATION_URL, AUTHORIZATION_URL]
        );
    }
}
