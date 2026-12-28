#![allow(dead_code, clippy::result_large_err)]
//! Port of `packages/provider-fx/src/server/acpSupport.ts`.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use futures::FutureExt;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};

use super::settings::FxSettings;
use crate::acp_session_config::{AcpSessionModeState, collect_session_config_option_values};
use crate::provider_acp::server_adapter::AcpAdapterV2RuntimeInput;
use crate::provider_acp::server_adapter::acp_runtime::{
    AcpPromptOptions, AcpRuntime, AcpRuntimeRef, AcpSessionActivationOptions,
    AcpSessionRuntimeEvent, AcpSetConfigOptionOptions, AcpSharedProcessPoolRef,
    forward_acp_handlers,
};
use crate::provider_acp::server_adapter::acp_session_runtime_options::{
    AcpCancelBehavior, AcpSessionRuntimeLayer, AcpSessionRuntimeOptions,
};
use crate::provider_acp::server_adapter::acp_session_scope::lock;
use crate::provider_acp_registry::server_acp_registry_support::with_cline_thinking::AcpSpawnInput;
use crate::provider_acp_registry::server_probe::acp_registry_probe_result::AcpSessionRuntimeStartResult;
use crate::provider_options::{
    ModelSelection, OptionValue, ProviderOptionChoice, ProviderOptionDescriptor,
    SelectProviderOptionDescriptor, SelectType, get_model_selection_string_option_value,
};
use crate::server_acp_session_router::AcpError;
use crate::server_acp_session_runtime::AcpProcessGroupTerminationError;
use crate::server_client_policy::{
    AcpPermissionDisposition, AcpRuntimePolicy, acp_permission_disposition,
};

pub const FX_DRIVER_KIND: &str = "fx";
/// T3's slug for "Default": the model `fx status` reports, never an fx model id.
pub const FX_DEFAULT_MODEL_SLUG: &str = "default";
pub const FX_PROVIDER_CONFIG_ID: &str = "provider";
pub const FX_MODEL_CONFIG_ID: &str = "model";
pub const FX_MODE_CONFIG_ID: &str = "mode";
pub const FX_EFFORT_CONFIG_ID: &str = "effort";
pub const FX_DEFAULT_EFFORT: &str = "medium";

pub const FX_EFFORT_LABELS: [(&str, &str); 6] = [
    ("auto", "Auto"),
    ("low", "Low"),
    ("medium", "Medium"),
    ("high", "High"),
    ("xhigh", "Extra High"),
    ("max", "Max"),
];

pub static FX_EFFORT_OPTION_DESCRIPTOR: LazyLock<ProviderOptionDescriptor> = LazyLock::new(|| {
    ProviderOptionDescriptor::Select(SelectProviderOptionDescriptor {
        id: FX_EFFORT_CONFIG_ID.to_string(),
        label: "Effort".to_string(),
        description: None,
        kind: SelectType::Select,
        options: FX_EFFORT_LABELS
            .iter()
            .map(|(id, label)| ProviderOptionChoice {
                id: (*id).to_string(),
                label: (*label).to_string(),
                description: None,
                is_default: (*id == FX_DEFAULT_EFFORT).then_some(true),
            })
            .collect(),
        current_value: None,
        prompt_injected_values: None,
        role: None,
    })
});

/// Every fx offers these; the provider snapshot adds Full access where `fx status` lists `full-access`.
pub const FX_SUPPORTED_RUNTIME_MODES: [&str; 2] = ["approval-required", "auto"];
/// fx 0.0.14+; fx 0.0.13 has no such mode.
pub const FX_FULL_ACCESS_MODE_ID: &str = "full-access";
/// fx 0.0.13 answers a cancelled prompt with `stopReason: cancelled`.
pub const FX_ACP_CANCEL_BEHAVIOR: AcpCancelBehavior = AcpCancelBehavior::WaitForPrompt;
/// fx inherits the user's `~/.fx/mcp.json` servers only when session setup asks for them.
pub static FX_SESSION_META: LazyLock<Value> =
    LazyLock::new(|| json!({ "fx": { "profileMcpServers": true } }));

/// `AcpError.AcpRequestError` from `effect-acp/errors`.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct AcpRequestError {
    pub code: i64,
    #[serde(rename = "errorMessage")]
    pub error_message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl std::fmt::Display for AcpRequestError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.error_message)
    }
}

impl std::error::Error for AcpRequestError {}

/// `isCancelledFxCommand`.
pub fn is_cancelled_fx_command(payload: &Value) -> bool {
    let Some(command_result) = payload
        .get("update")
        .and_then(|update| update.get("command_result"))
        .and_then(Value::as_object)
    else {
        return false;
    };
    command_result.get("exit_code") == Some(&Value::Null)
        && command_result.get("signal") == Some(&Value::Null)
        && command_result.get("timed_out") == Some(&Value::Bool(false))
        && command_result.get("termination_indeterminate") == Some(&Value::Bool(true))
}

/// `decodeFxToolUpdate`.
pub fn decode_fx_tool_update(payload: &Value) -> Option<Vec<Value>> {
    payload.get("update")?.get("content")?.as_array().cloned()
}

/// `decodeFxContentText`.
pub fn decode_fx_content_text(item: &Value) -> Option<String> {
    item.get("content")?
        .get("text")?
        .as_str()
        .map(str::to_string)
}

/// `decodeFxCancelledError`.
pub fn decode_fx_cancelled_error(text: &str) -> Option<Value> {
    let parsed: Value = serde_json::from_str(text).ok()?;
    let error = parsed.get("error")?.as_object()?;
    let details_cancelled = error
        .get("details")
        .and_then(Value::as_object)
        .and_then(|details| details.get("error"))
        == Some(&Value::String("Cancelled".to_string()));
    let code_cancelled = error.get("code") == Some(&Value::String("Cancelled".to_string()));
    (details_cancelled || code_cancelled).then_some(parsed)
}

fn is_cancelled_text(text: &str) -> bool {
    text == "Cancelled" || text == "Cancelled."
}

fn looks_like_error_json(text: &str) -> bool {
    let trimmed = text.trim_start();
    let Some(rest) = trimmed.strip_prefix('{') else {
        return false;
    };
    let rest = rest.trim_start();
    let Some(rest) = rest.strip_prefix('"') else {
        return false;
    };
    let Some(rest) = rest.strip_prefix("error") else {
        return false;
    };
    let Some(rest) = rest.strip_prefix('"') else {
        return false;
    };
    rest.trim_start().starts_with(':')
}

/// `fxToolCallWasCancelled`.
pub fn fx_tool_call_was_cancelled(payload: &Value) -> bool {
    let texts: Vec<Option<String>> = match decode_fx_tool_update(payload) {
        Some(content) => content.iter().map(decode_fx_content_text).collect(),
        None => Vec::new(),
    };
    let first_text = texts.first().and_then(|text| text.as_deref());
    if let Some(first_text) = first_text
        && (is_cancelled_text(first_text) || decode_fx_cancelled_error(first_text).is_some())
    {
        return true;
    }
    // fx also uses indeterminate status for real failures, whose error JSON can be clipped.
    is_cancelled_fx_command(payload)
        && texts.iter().all(|text| {
            text.as_deref()
                .is_none_or(|text| !looks_like_error_json(text))
        })
}

/// Supervised runs fx's `ask` mode, Auto its automatic review and Full access its `full-access`.
pub fn fx_session_mode_for_policy(policy: &AcpRuntimePolicy) -> String {
    if policy.approval_policy.is_some() || policy.sandbox_policy.is_some() {
        return "ask".to_string();
    }
    match policy.runtime_mode.as_str() {
        "auto" => "auto".to_string(),
        "full-access" => FX_FULL_ACCESS_MODE_ID.to_string(),
        _ => "ask".to_string(),
    }
}

/// `fxPermissionDisposition`.
pub fn fx_permission_disposition(
    policy: &AcpRuntimePolicy,
    request: &Value,
) -> AcpPermissionDisposition {
    match fx_session_mode_for_policy(policy).as_str() {
        "auto" => AcpPermissionDisposition::Ask,
        mode if mode == FX_FULL_ACCESS_MODE_ID => acp_permission_disposition(policy, request),
        _ => {
            let mut next = policy.clone();
            next.runtime_mode = "approval-required".to_string();
            acp_permission_disposition(&next, request)
        }
    }
}

/// fx's id for a requested mode, first advertised match wins.
pub fn fx_mode_id(requested: &str, advertised: &[String]) -> Option<String> {
    let candidates: &[&str] = match requested {
        "ask" | "full-access" => &[requested],
        "auto" | "code" => &["auto", "code"],
        _ => &[],
    };
    candidates
        .iter()
        .map(|candidate| candidate.to_string())
        .find(|candidate| advertised.contains(candidate))
}

/// `withFxSessionMode`.
///
/// fx 0.0.13 reports `ask` on a new or loaded session but enforces its saved default until a client
/// writes the mode, and the runtime skips writes that match the reported mode. So the first write
/// after start or load always goes out. A mode fx does not advertise fails before anything is sent.
pub fn with_fx_session_mode(runtime: AcpRuntimeRef) -> AcpRuntimeRef {
    Arc::new(FxSessionModeRuntime {
        runtime,
        pending_session_id: Arc::default(),
    })
}

type PendingSessionId = Arc<std::sync::Mutex<Option<String>>>;

struct FxSessionModeRuntime {
    runtime: AcpRuntimeRef,
    pending_session_id: PendingSessionId,
}

type Started = Result<AcpSessionRuntimeStartResult, AcpError>;

impl FxSessionModeRuntime {
    fn activated(&self, start: BoxFuture<'static, Started>) -> BoxFuture<'static, Started> {
        let pending = Arc::clone(&self.pending_session_id);
        async move {
            let result = start.await?;
            *lock(&pending) = Some(result.session_id.clone());
            Ok(result)
        }
        .boxed()
    }
}

async fn set_fx_mode(
    runtime: AcpRuntimeRef,
    pending: PendingSessionId,
    requested: String,
) -> Result<Value, AcpError> {
    let state = runtime.get_mode_state().await;
    let advertised: Vec<String> = state
        .iter()
        .flat_map(|state| &state.available_modes)
        .map(|mode| mode.id.clone())
        .collect();
    let Some(target) = fx_mode_id(&requested, &advertised) else {
        let listed = if advertised.is_empty() {
            "no modes".to_owned()
        } else {
            advertised.join(", ")
        };
        return Err(AcpError {
            data: Some(json!({
                "configId": FX_MODE_CONFIG_ID,
                "allowedValues": advertised,
                "receivedValue": requested,
            })),
            ..AcpError::invalid_params(format!(
                "fx cannot run in mode \"{requested}\"; it advertises {listed}."
            ))
        });
    };
    let session_id = lock(&pending).clone();
    let response = match session_id {
        Some(session_id) if state.is_some_and(|state| state.current_mode_id == target) => {
            let params = json!({
                "sessionId": session_id,
                "configId": FX_MODE_CONFIG_ID,
                "value": target,
            });
            runtime.request("session/set_config_option", params).await?;
            json!({})
        }
        _ => runtime.set_mode(&target).await?,
    };
    // Only a write fx took counts, so a retried setup sends it again.
    *lock(&pending) = None;
    Ok(response)
}

impl AcpRuntime for FxSessionModeRuntime {
    forward_acp_handlers!(runtime);

    fn initialize(&self) -> BoxFuture<'static, Result<Value, AcpError>> {
        self.runtime.initialize()
    }
    fn start(&self) -> BoxFuture<'static, Started> {
        self.activated(self.runtime.start())
    }
    fn shared_process_key(&self) -> Option<String> {
        self.runtime.shared_process_key()
    }
    fn get_events(&self) -> BoxStream<'static, AcpSessionRuntimeEvent> {
        self.runtime.get_events()
    }
    fn drain_events(&self) -> BoxFuture<'static, ()> {
        self.runtime.drain_events()
    }
    fn get_mode_state(&self) -> BoxFuture<'static, Option<AcpSessionModeState>> {
        self.runtime.get_mode_state()
    }
    fn get_config_options(&self) -> BoxFuture<'static, Vec<Value>> {
        self.runtime.get_config_options()
    }
    fn config_option_changes(&self) -> BoxStream<'static, Vec<Value>> {
        self.runtime.config_option_changes()
    }
    fn request(&self, method: &str, params: Value) -> BoxFuture<'static, Result<Value, AcpError>> {
        self.runtime.request(method, params)
    }
    fn load_session(
        &self,
        session_id: &str,
        options: AcpSessionActivationOptions,
    ) -> BoxFuture<'static, Started> {
        self.activated(self.runtime.load_session(session_id, options))
    }
    fn resume_session(
        &self,
        session_id: &str,
        options: AcpSessionActivationOptions,
    ) -> BoxFuture<'static, Started> {
        self.activated(self.runtime.resume_session(session_id, options))
    }
    /// The TypeScript wrapper takes no fork `_meta`, so it drops one.
    fn fork_session(
        &self,
        session_id: &str,
        options: AcpSessionActivationOptions,
        _meta: Option<Value>,
    ) -> BoxFuture<'static, Started> {
        self.activated(self.runtime.fork_session(session_id, options, None))
    }
    fn close_session(&self) -> BoxFuture<'static, Result<Value, AcpError>> {
        self.runtime.close_session()
    }
    fn prompt(
        &self,
        payload: Value,
        options: AcpPromptOptions,
    ) -> BoxFuture<'static, Result<Value, AcpError>> {
        self.runtime.prompt(payload, options)
    }
    fn cancel(&self) -> BoxFuture<'static, Result<(), AcpError>> {
        self.runtime.cancel()
    }
    fn terminate_process_group(
        &self,
    ) -> Option<BoxFuture<'static, Result<(), AcpProcessGroupTerminationError>>> {
        self.runtime.terminate_process_group()
    }
    fn set_mode(&self, mode_id: &str) -> BoxFuture<'static, Result<Value, AcpError>> {
        set_fx_mode(
            Arc::clone(&self.runtime),
            Arc::clone(&self.pending_session_id),
            mode_id.to_owned(),
        )
        .boxed()
    }
    fn set_session_model(
        &self,
        model_id: &str,
        meta: Option<Value>,
    ) -> BoxFuture<'static, Result<Value, AcpError>> {
        self.runtime.set_session_model(model_id, meta)
    }
    fn set_model(&self, model: &str) -> BoxFuture<'static, Result<(), AcpError>> {
        self.runtime.set_model(model)
    }
    fn set_config_option(
        &self,
        config_id: &str,
        value: OptionValue,
        options: AcpSetConfigOptionOptions,
    ) -> BoxFuture<'static, Result<Value, AcpError>> {
        self.runtime.set_config_option(config_id, value, options)
    }
    fn dispose(&self) -> BoxFuture<'static, ()> {
        self.runtime.dispose()
    }
}

/// `FxModelChoice`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FxModelChoice {
    pub backend: Option<String>,
    pub model: String,
}

/// `fxModelSlug`.
pub fn fx_model_slug(backend: &str, model: &str) -> String {
    format!("{backend}:{model}")
}

/// `parseFxModelSlug`.
pub fn parse_fx_model_slug(slug: &str, backends: &[String]) -> FxModelChoice {
    let separator = slug.find(':');
    let backend = separator
        .filter(|index| *index > 0)
        .map(|index| slug[..index].to_string());
    match backend {
        Some(backend) if backends.contains(&backend) => FxModelChoice {
            model: slug[separator.map_or(0, |index| index + 1)..].to_string(),
            backend: Some(backend),
        },
        _ => FxModelChoice {
            backend: None,
            model: slug.to_string(),
        },
    }
}

fn select_option<'a>(options: &'a [Value], id: &str) -> Option<&'a Value> {
    options
        .iter()
        .find(|entry| entry["id"] == id)
        .filter(|entry| entry["type"] == "select")
}

fn current_value(option: Option<&Value>) -> Option<String> {
    option?["currentValue"].as_str().map(str::to_owned)
}

async fn write_config_option(
    runtime: &AcpRuntimeRef,
    config_id: &str,
    value: &str,
    allow_unlisted_value: bool,
) -> Result<(), AcpError> {
    let options = AcpSetConfigOptionOptions {
        allow_unlisted_value,
        ..AcpSetConfigOptionOptions::default()
    };
    runtime
        .set_config_option(config_id, OptionValue::String(value.to_owned()), options)
        .await
        .map(|_| ())
}

/// `applyFxModelSelection`: fx's model catalog changes with its backend, so it must be read after
/// the provider write. `default_choice` runs only for "Default"; `log_ignored` receives what
/// stopped the way back to the session's own backend after a failure.
pub async fn apply_fx_model_selection(
    runtime: &AcpRuntimeRef,
    model_selection: &ModelSelection,
    default_choice: Option<BoxFuture<'static, Option<FxModelChoice>>>,
    log_ignored: impl Fn(&AcpError),
) -> Result<Option<String>, AcpError> {
    let original_options = runtime.get_config_options().await;
    let backend_option = select_option(&original_options, FX_PROVIDER_CONFIG_ID);
    let original_backend = current_value(backend_option);
    let original_model = current_value(select_option(&original_options, FX_MODEL_CONFIG_ID));
    let backends = backend_option
        .map(collect_session_config_option_values)
        .unwrap_or_default();
    let requested = js_trim(&model_selection.model);
    let is_default = requested.is_empty() || requested == FX_DEFAULT_MODEL_SLUG;
    let target = if is_default {
        match default_choice {
            Some(default_choice) => default_choice.await,
            None => None,
        }
    } else {
        Some(parse_fx_model_slug(requested, &backends))
    };
    let target_backend = target.as_ref().and_then(|target| target.backend.clone());
    let can_select_backend = target_backend.as_ref().is_none_or(|backend| {
        backend_option.is_some()
            && (Some(backend) == original_backend.as_ref() || backends.contains(backend))
    });
    let new_backend = target_backend.filter(|backend| {
        backend_option.is_some() && can_select_backend && Some(backend) != original_backend.as_ref()
    });

    let selected = async {
        if let Some(backend) = &new_backend {
            write_config_option(runtime, FX_PROVIDER_CONFIG_ID, backend, false).await?;
        }
        let options = runtime.get_config_options().await;
        let model_option = select_option(&options, FX_MODEL_CONFIG_ID);
        let current = current_value(model_option);
        let Some(target) = target.filter(|target| Some(&target.model) != current.as_ref()) else {
            return Ok(current);
        };
        if is_default && !can_select_backend {
            return Ok(current);
        }
        let listed = model_option.is_some_and(|option| {
            collect_session_config_option_values(option).contains(&target.model)
        });
        if is_default && !listed {
            return Err(AcpError {
                data: Some(json!({ "configId": FX_MODEL_CONFIG_ID })),
                ..AcpError::invalid_params(
                    "The default fx model is unavailable on its configured backend.",
                )
            });
        }
        write_config_option(runtime, FX_MODEL_CONFIG_ID, &target.model, true).await?;
        Ok(Some(target.model))
    }
    .await;

    if selected.is_err()
        && new_backend.is_some()
        && let Some(original_backend) = original_backend
        && let Err(error) = restore_fx_backend(runtime, &original_backend, original_model).await
    {
        log_ignored(&error);
    }
    selected
}

async fn restore_fx_backend(
    runtime: &AcpRuntimeRef,
    original_backend: &str,
    original_model: Option<String>,
) -> Result<(), AcpError> {
    write_config_option(runtime, FX_PROVIDER_CONFIG_ID, original_backend, false).await?;
    let options = runtime.get_config_options().await;
    let restored_model = current_value(select_option(&options, FX_MODEL_CONFIG_ID));
    match original_model {
        Some(model) if restored_model.as_ref() != Some(&model) => {
            write_config_option(runtime, FX_MODEL_CONFIG_ID, &model, true).await
        }
        _ => Ok(()),
    }
}

/// `applyFxEffortDefault`: the shared option loop writes a stored effort; a thread without one
/// starts at medium.
pub async fn apply_fx_effort_default(
    runtime: &AcpRuntimeRef,
    model_selection: &ModelSelection,
) -> Result<(), AcpError> {
    let stored =
        get_model_selection_string_option_value(Some(model_selection), FX_EFFORT_CONFIG_ID);
    if stored.is_some_and(|effort| !effort.is_empty()) {
        return Ok(());
    }
    let options = runtime.get_config_options().await;
    let offers_default = options.iter().any(|entry| {
        entry["id"] == FX_EFFORT_CONFIG_ID
            && collect_session_config_option_values(entry)
                .iter()
                .any(|value| value == FX_DEFAULT_EFFORT)
    });
    if offers_default {
        write_config_option(runtime, FX_EFFORT_CONFIG_ID, FX_DEFAULT_EFFORT, false).await?;
    }
    Ok(())
}

/// `makeFxAcpRuntime`. `environment` is the whole environment of `fx acp`.
pub fn make_fx_acp_runtime(
    layer: &AcpSessionRuntimeLayer,
    fx_settings: &FxSettings,
    environment: HashMap<String, String>,
    input: AcpAdapterV2RuntimeInput<AcpSharedProcessPoolRef>,
) -> BoxFuture<'static, Result<AcpRuntimeRef, AcpError>> {
    let command = if fx_settings.binary_path.is_empty() {
        "fx".to_owned()
    } else {
        fx_settings.binary_path.clone()
    };
    let spawn = AcpSpawnInput {
        command,
        args: vec!["acp".to_owned()],
        cwd: input.cwd.clone(),
        env: Some(environment),
        extend_env: None,
        shell: None,
    };
    layer(AcpSessionRuntimeOptions {
        cancel_behavior: Some(FX_ACP_CANCEL_BEHAVIOR),
        ..AcpSessionRuntimeOptions::from_adapter_input(input, spawn)
    })
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    clippy::type_complexity
)]
mod tests {
    use super::*;
    use crate::provider_acp::server_adapter::acp_wire_test_support::{
        WORKSPACE, WireScript, answer, outbound, selection, wire_input,
    };
    use pretty_assertions::assert_eq;

    fn policy(runtime_mode: &str, extra: Value) -> AcpRuntimePolicy {
        let mut object = extra.as_object().cloned().unwrap_or_default();
        object.insert(
            "runtimeMode".to_string(),
            Value::String(runtime_mode.to_string()),
        );
        serde_json::from_value(Value::Object(object)).expect("policy")
    }

    fn edit_request() -> Value {
        json!({
            "sessionId": "fx-session-01",
            "toolCall": { "toolCallId": "tool-1", "kind": "edit", "title": "Write notes.md" },
            "options": [
                { "optionId": "allow", "name": "Allow", "kind": "allow_once" },
                { "optionId": "reject", "name": "Reject", "kind": "reject_once" }
            ]
        })
    }

    #[test]
    fn sends_every_auto_prompt_to_the_user() {
        let current = policy(
            "auto",
            json!({ "interactionMode": "default", "cwd": "/work" }),
        );
        assert_eq!(
            fx_permission_disposition(&current, &edit_request()),
            AcpPermissionDisposition::Ask
        );
    }

    #[test]
    fn answers_full_access_prompts_itself_unless_an_explicit_policy_confines_them() {
        let full = policy(
            "full-access",
            json!({ "interactionMode": "default", "cwd": "/work" }),
        );
        assert_eq!(
            fx_permission_disposition(&full, &edit_request()),
            AcpPermissionDisposition::Allow
        );
        let on_request = policy(
            "full-access",
            json!({ "interactionMode": "default", "cwd": "/work", "approvalPolicy": "on-request" }),
        );
        assert_eq!(
            fx_permission_disposition(&on_request, &edit_request()),
            AcpPermissionDisposition::Ask
        );
        for confined in [
            json!({ "approvalPolicy": "on-request" }),
            json!({ "sandboxPolicy": { "type": "readOnly" } }),
            json!({ "sandboxPolicy": null }),
        ] {
            let mut value = json!({ "runtimeMode": "full-access", "interactionMode": "default", "cwd": "/work" });
            if let Some(object) = confined.as_object() {
                for (key, entry) in object {
                    value[key] = entry.clone();
                }
            }
            let confined_policy: AcpRuntimePolicy = serde_json::from_value(value).unwrap();
            assert_eq!(fx_session_mode_for_policy(&confined_policy), "ask");
        }
    }

    fn select(id: &str, current: &str, values: &[&str]) -> Value {
        let options: Vec<Value> = values
            .iter()
            .map(|value| json!({ "value": value, "name": value }))
            .collect();
        json!({ "id": id, "name": id, "type": "select", "currentValue": current, "options": options })
    }

    fn write(config_id: &str, value: &str) -> Value {
        let params = json!({ "sessionId": "fx-session-01", "configId": config_id, "value": value });
        outbound("session/set_config_option", params)
    }

    fn written(options: &[Value]) -> Value {
        answer(
            "session/set_config_option",
            json!({ "configOptions": options }),
        )
    }

    fn opened(setup: Value) -> Vec<Value> {
        vec![
            outbound("initialize", json!("<any>")),
            answer("initialize", json!({ "protocolVersion": 1 })),
            outbound("session/new", json!("<any>")),
            answer("session/new", setup),
        ]
    }

    async fn started(script: &WireScript) -> AcpRuntimeRef {
        let runtime = with_fx_session_mode(script.runtime(wire_input()));
        runtime.start().await.unwrap();
        runtime
    }

    fn default_model() -> ModelSelection {
        selection("default", &[])
    }

    // acpSupport.test.ts, "restores the original backend and model when Default is %s"
    #[tokio::test]
    async fn restores_the_original_backend_and_model_when_default_is_unavailable_or_rejected() {
        let codex = |model: &str| {
            [
                select("provider", "codex", &["codex", "gateway"]),
                select("model", model, &["codex-default", "codex-custom"]),
            ]
        };
        for rejected in [false, true] {
            let mut models = vec!["gateway-fallback"];
            if rejected {
                models.push("gateway-default");
            }
            let mut frames = opened(json!({
                "sessionId": "fx-session-01", "configOptions": codex("codex-custom"),
            }));
            frames.extend([
                write("provider", "gateway"),
                written(&[
                    select("provider", "gateway", &["codex", "gateway"]),
                    select("model", "gateway-fallback", &models),
                ]),
            ]);
            if rejected {
                let mut refusal = answer("session/set_config_option", Value::Null);
                refusal["frame"]["error"] = json!({ "code": -32602, "message": "Model rejected" });
                frames.extend([write("model", "gateway-default"), refusal]);
            }
            frames.extend([
                write("provider", "codex"),
                written(&codex("codex-default")),
                write("model", "codex-custom"),
                written(&codex("codex-custom")),
            ]);
            let script = WireScript::new(frames);
            let runtime = started(&script).await;
            let choice = FxModelChoice {
                backend: Some("gateway".to_owned()),
                model: "gateway-default".to_owned(),
            };
            let error = apply_fx_model_selection(
                &runtime,
                &default_model(),
                Some(async { Some(choice) }.boxed()),
                |error| panic!("the way back failed: {error}"),
            )
            .await
            .unwrap_err();
            let message = if rejected {
                "Model rejected"
            } else {
                "The default fx model is unavailable on its configured backend."
            };
            assert_eq!(error.error_message, message);
            assert_eq!(
                runtime.get_config_options().await,
                codex("codex-custom").to_vec()
            );
            script.assert_complete().await;
        }
    }

    #[tokio::test]
    async fn starts_a_thread_without_an_effort_at_medium() {
        let efforts = ["auto", "medium", "xhigh"];
        for (selection, writes) in [
            (selection("m", &[]), true),
            (selection("m", &[("effort", "")]), true),
            (selection("m", &[("effort", "xhigh")]), false),
        ] {
            let mut frames = opened(json!({
                "sessionId": "fx-session-01",
                "configOptions": [select("effort", "xhigh", &efforts)],
            }));
            if writes {
                frames.extend([
                    write("effort", "medium"),
                    written(&[select("effort", "medium", &efforts)]),
                ]);
            }
            let script = WireScript::new(frames);
            let runtime = started(&script).await;
            apply_fx_effort_default(&runtime, &selection).await.unwrap();
            script.assert_complete().await;
        }
    }

    fn with_modes(current: &str) -> Value {
        let modes: Vec<Value> = ["code", "ask"]
            .iter()
            .map(|id| json!({ "id": id, "name": id }))
            .collect();
        let mut mode = select("mode", current, &["code", "ask"]);
        mode["category"] = json!("mode");
        json!({
            "sessionId": "fx-session-01",
            "configOptions": [mode],
            "modes": { "currentModeId": current, "availableModes": modes },
        })
    }

    #[tokio::test]
    async fn writes_the_mode_once_after_each_start_even_when_fx_reports_it() {
        let mut frames = opened(with_modes("ask"));
        let options = with_modes("ask")["configOptions"]
            .as_array()
            .unwrap()
            .clone();
        // A refused write does not count: the next one goes out too.
        let mut refusal = answer("session/set_config_option", Value::Null);
        refusal["frame"]["error"] = json!({ "code": -32603, "message": "busy" });
        frames.extend([write("mode", "ask"), refusal]);
        frames.extend([write("mode", "ask"), written(&options)]);
        let script = WireScript::new(frames);
        let runtime = started(&script).await;
        assert_eq!(
            runtime.set_mode("ask").await.unwrap_err().error_message,
            "busy"
        );
        runtime.set_mode("ask").await.unwrap();
        runtime.set_mode("ask").await.unwrap();
        script.assert_complete().await;
    }

    #[tokio::test]
    async fn refuses_a_mode_fx_does_not_advertise() {
        let script = WireScript::new(opened(with_modes("ask")));
        let runtime = started(&script).await;
        let error = runtime.set_mode("full-access").await.unwrap_err();
        assert_eq!(error.code, -32602);
        assert_eq!(
            error.error_message,
            "fx cannot run in mode \"full-access\"; it advertises code, ask."
        );
        assert_eq!(
            error.data,
            Some(json!({
                "configId": "mode",
                "allowedValues": ["code", "ask"],
                "receivedValue": "full-access",
            }))
        );
        script.assert_complete().await;
        let script = WireScript::new(opened(json!({ "sessionId": "fx-session-01" })));
        let runtime = started(&script).await;
        assert_eq!(
            runtime.set_mode("plan").await.unwrap_err().error_message,
            "fx cannot run in mode \"plan\"; it advertises no modes."
        );
    }

    #[tokio::test]
    async fn launches_fx_acp_and_waits_for_a_cancelled_prompt() {
        for (configured, command) in [("/opt/fx", "/opt/fx"), ("", "fx")] {
            let seen = Arc::new(std::sync::Mutex::new(None));
            let sink = Arc::clone(&seen);
            let layer: AcpSessionRuntimeLayer = Arc::new(move |options| {
                *lock(&sink) = Some(options);
                async { Err(AcpError::invalid_params("not started")) }.boxed()
            });
            let settings = FxSettings {
                binary_path: configured.to_owned(),
                ..FxSettings::default()
            };
            let environment = HashMap::from([("FX_PROVIDER".to_owned(), "codex".to_owned())]);
            let started =
                make_fx_acp_runtime(&layer, &settings, environment.clone(), wire_input()).await;
            assert!(started.is_err());
            let options = lock(&seen).take().unwrap();
            assert_eq!(
                options.spawn,
                AcpSpawnInput {
                    command: command.to_owned(),
                    args: vec!["acp".to_owned()],
                    cwd: WORKSPACE.to_owned(),
                    env: Some(environment),
                    extend_env: None,
                    shell: None,
                }
            );
            assert_eq!(options.cwd, WORKSPACE);
            assert_eq!(
                options.cancel_behavior,
                Some(AcpCancelBehavior::WaitForPrompt)
            );
        }
    }

    fn fx_update(content: Vec<Value>, extra: Value) -> Value {
        let mut update = json!({ "content": content });
        if let Some(object) = extra.as_object() {
            for (key, value) in object {
                update[key] = value.clone();
            }
        }
        json!({ "update": update })
    }

    fn text_item(text: &str) -> Value {
        json!({ "content": { "text": text } })
    }

    #[test]
    fn recognizes_cancellation_content_cases() {
        let diff =
            json!({ "type": "diff", "path": "notes.txt", "oldText": "old", "newText": "new" });
        let cases: Vec<(&[&str], Vec<Value>, Vec<Value>, bool)> = vec![
            (&["Cancelled"], vec![], vec![], true),
            (&["Cancelled."], vec![], vec![], true),
            (
                &[r#"{"error":{"details":{"error":"Cancelled"}}}"#],
                vec![],
                vec![],
                true,
            ),
            (
                &[r#"{"error":{"tool":"shell","code":"Cancelled","retryable":false}}"#],
                vec![],
                vec![],
                true,
            ),
            (
                &[r#"{"error":{"tool":"shell","code":"PermissionDenied","retryable":false}}"#],
                vec![],
                vec![],
                false,
            ),
            (
                &[r#"{"error":{"details":{"error":"Permission denied"}}}"#],
                vec![],
                vec![],
                false,
            ),
            (&["Command failed"], vec![], vec![], false),
            (&[""], vec![], vec![], false),
            (&["Cancelled"], vec![], vec![diff.clone()], true),
            (&["Cancelled"], vec![diff.clone()], vec![], false),
            (
                &[
                    r#"{"error":{"details":{"error":"Permission denied"}}}"#,
                    "Cancelled",
                ],
                vec![],
                vec![],
                false,
            ),
            (
                &[
                    "Command failed",
                    r#"{"error":{"details":{"error":"Cancelled"}}}"#,
                ],
                vec![],
                vec![],
                false,
            ),
            (
                &[
                    "Cancelled",
                    r#"{"error":{"details":{"error":"Permission denied"}}}"#,
                ],
                vec![],
                vec![],
                true,
            ),
        ];
        for (content, preceding, following, cancelled) in cases {
            let mut items = preceding;
            items.extend(content.iter().map(|text| text_item(text)));
            items.extend(following);
            assert_eq!(
                fx_tool_call_was_cancelled(&fx_update(items, json!({}))),
                cancelled,
                "content {content:?}"
            );
        }
    }

    #[test]
    fn recognizes_command_result_cases() {
        let diff =
            json!({ "type": "diff", "path": "notes.txt", "oldText": "old", "newText": "new" });
        let terminal = json!({ "type": "terminal", "terminalId": "fx-terminal" });
        struct Case {
            command_result: Value,
            content: &'static str,
            following_content: Vec<&'static str>,
            following_items: Vec<Value>,
            cancelled: bool,
        }
        let cases = vec![
            Case {
                command_result: json!({"exit_code": null, "signal": null, "timed_out": false, "termination_indeterminate": true}),
                content: "",
                following_content: vec![],
                following_items: vec![],
                cancelled: true,
            },
            Case {
                command_result: json!({"exit_code": null, "signal": null, "timed_out": false, "termination_indeterminate": true}),
                content: r#"{"error":{"type":"tool_execution_failed","message":"Command started, but its final process status could not be confirmed","#,
                following_content: vec!["Cancelled"],
                following_items: vec![],
                cancelled: false,
            },
            Case {
                command_result: json!({"exit_code": null, "signal": null, "timed_out": false, "termination_indeterminate": true}),
                content: r#"{"error":{"message":"Permission denied","details":{"error":"Permission denied"}}}"#,
                following_content: vec![],
                following_items: vec![terminal],
                cancelled: false,
            },
            Case {
                command_result: json!({"exit_code": null, "signal": null, "timed_out": false, "termination_indeterminate": true}),
                content: r#"{"error":{"type":"tool_execution_failed","message":"clipped","#,
                following_content: vec![],
                following_items: vec![diff.clone()],
                cancelled: false,
            },
            Case {
                command_result: json!({"exit_code": null, "signal": null, "timed_out": false, "termination_indeterminate": true}),
                content: "Still processing",
                following_content: vec![r#"{"error":{"message":"Permission denied"}}"#],
                following_items: vec![diff.clone()],
                cancelled: false,
            },
            Case {
                command_result: json!({"exit_code": 1, "signal": null, "timed_out": false, "termination_indeterminate": false}),
                content: "",
                following_content: vec![],
                following_items: vec![],
                cancelled: false,
            },
            Case {
                command_result: json!({"exit_code": null, "signal": null, "timed_out": true, "termination_indeterminate": true}),
                content: "",
                following_content: vec![],
                following_items: vec![],
                cancelled: false,
            },
        ];
        for case in cases {
            let mut items = vec![text_item(case.content)];
            items.extend(case.following_content.iter().map(|text| text_item(text)));
            items.extend(case.following_items);
            let payload = fx_update(items, json!({ "command_result": case.command_result }));
            assert_eq!(
                fx_tool_call_was_cancelled(&payload),
                case.cancelled,
                "content {}",
                case.content
            );
        }
    }
}
