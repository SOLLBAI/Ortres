#![allow(dead_code)]
//! Port of `packages/provider-fx/src/server/acpSupport.ts`.
//!
//! `AcpSessionRuntime` is reduced to the config-option methods used by
//! `applyFxModelSelection` and `applyFxEffortDefault`. The full runtime
//! service (`withFxSessionMode`) and `makeFxAcpRuntime` wait on the ACP session
//! runtime/process ports; they are listed in NOT DONE.

use std::sync::LazyLock;

use serde_json::{Value, json};

use crate::acp_session_config::collect_session_config_option_values;
use crate::provider_options::{
    ModelSelection, ProviderOptionChoice, ProviderOptionDescriptor, SelectProviderOptionDescriptor,
    SelectType, get_model_selection_string_option_value,
};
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
pub const FX_ACP_CANCEL_BEHAVIOR: &str = "wait-for-prompt";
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

/// The `getConfigOptions`/`setConfigOption` methods of `AcpSessionRuntime["Service"]`.
#[allow(async_fn_in_trait)]
pub trait AcpSessionRuntime {
    fn get_config_options(&mut self) -> Result<Vec<Value>, AcpRequestError>;
    fn set_config_option(
        &mut self,
        config_id: &str,
        value: Value,
        allow_unlisted_value: bool,
    ) -> Result<Value, AcpRequestError>;
}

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

fn select_option(options: &[Value], id: &str) -> Option<Value> {
    options
        .iter()
        .find(|entry| entry.get("id").and_then(Value::as_str) == Some(id))
        .filter(|entry| entry.get("type").and_then(Value::as_str) == Some("select"))
        .cloned()
}

fn option_current_value(option: &Value) -> Option<String> {
    option
        .get("currentValue")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// `applyFxModelSelection`.
pub async fn apply_fx_model_selection<R: AcpSessionRuntime>(
    runtime: &mut R,
    model_selection: &ModelSelection,
    default_choice: Option<FxModelChoice>,
) -> Result<Option<String>, AcpRequestError> {
    let original_options = runtime.get_config_options()?;
    let backend_option = select_option(&original_options, FX_PROVIDER_CONFIG_ID);
    let original_backend = backend_option.as_ref().and_then(option_current_value);
    let original_model = select_option(&original_options, FX_MODEL_CONFIG_ID)
        .as_ref()
        .and_then(option_current_value);
    let requested = model_selection.model.trim();
    let is_default = requested.is_empty() || requested == FX_DEFAULT_MODEL_SLUG;
    let target = if is_default {
        default_choice
    } else {
        let backends = backend_option
            .as_ref()
            .map(collect_session_config_option_values)
            .unwrap_or_default();
        Some(parse_fx_model_slug(requested, &backends))
    };
    let can_select_backend = target
        .as_ref()
        .is_none_or(|target| target.backend.is_none())
        || backend_option.as_ref().is_some_and(|backend_option| {
            let current = option_current_value(backend_option);
            let values = collect_session_config_option_values(backend_option);
            let target_backend = target
                .as_ref()
                .and_then(|target| target.backend.as_deref())
                .unwrap_or("");
            current.as_deref() == Some(target_backend)
                || values.iter().any(|value| value == target_backend)
        });
    let changing_backend = target
        .as_ref()
        .and_then(|target| target.backend.as_deref())
        .is_some()
        && backend_option.is_some()
        && can_select_backend
        && target.as_ref().and_then(|target| target.backend.as_deref())
            != backend_option
                .as_ref()
                .and_then(option_current_value)
                .as_deref();

    let result = async {
        if changing_backend
            && let Some(backend) = target.as_ref().and_then(|target| target.backend.as_deref())
        {
            runtime.set_config_option(
                FX_PROVIDER_CONFIG_ID,
                Value::String(backend.to_string()),
                false,
            )?;
        }
        let model_option = select_option(&runtime.get_config_options()?, FX_MODEL_CONFIG_ID);
        let current = model_option.as_ref().and_then(option_current_value);
        let Some(target) = target.as_ref() else {
            return Ok(current);
        };
        if Some(target.model.as_str()) == current.as_deref() {
            return Ok(current);
        }
        if is_default && !can_select_backend {
            return Ok(current);
        }
        if is_default
            && model_option.as_ref().is_none_or(|model_option| {
                !collect_session_config_option_values(model_option).contains(&target.model)
            })
        {
            return Err(AcpRequestError {
                code: -32602,
                error_message: "The default fx model is unavailable on its configured backend."
                    .to_string(),
                data: Some(json!({ "configId": FX_MODEL_CONFIG_ID })),
            });
        }
        runtime.set_config_option(
            FX_MODEL_CONFIG_ID,
            Value::String(target.model.clone()),
            true,
        )?;
        Ok(Some(target.model.clone()))
    }
    .await;

    if result.is_err()
        && changing_backend
        && let Some(original_backend) = original_backend
    {
        let restore = async {
            runtime.set_config_option(
                FX_PROVIDER_CONFIG_ID,
                Value::String(original_backend),
                false,
            )?;
            if let Some(original_model) = original_model {
                let restored = select_option(&runtime.get_config_options()?, FX_MODEL_CONFIG_ID);
                if restored.as_ref().and_then(option_current_value).as_deref()
                    != Some(original_model.as_str())
                {
                    runtime.set_config_option(
                        FX_MODEL_CONFIG_ID,
                        Value::String(original_model),
                        true,
                    )?;
                }
            }
            Ok::<(), AcpRequestError>(())
        }
        .await;
        let _ = restore;
    }
    result
}

/// `applyFxEffortDefault`.
pub async fn apply_fx_effort_default<R: AcpSessionRuntime>(
    runtime: &mut R,
    model_selection: &ModelSelection,
) -> Result<(), AcpRequestError> {
    if get_model_selection_string_option_value(Some(model_selection), FX_EFFORT_CONFIG_ID).is_some()
    {
        return Ok(());
    }
    let option = runtime.get_config_options()?.into_iter().find(|entry| {
        entry.get("id").and_then(Value::as_str) == Some(FX_EFFORT_CONFIG_ID)
            && entry.get("type").and_then(Value::as_str) == Some("select")
    });
    if let Some(option) = option
        && collect_session_config_option_values(&option).contains(&FX_DEFAULT_EFFORT.to_string())
    {
        runtime.set_config_option(
            FX_EFFORT_CONFIG_ID,
            Value::String(FX_DEFAULT_EFFORT.to_string()),
            false,
        )?;
    }
    Ok(())
}

// NOT DONE: `withFxSessionMode` wraps the full `AcpSessionRuntime["Service"]`
// (`start`/`loadSession`/`resumeSession`/`forkSession`/`setMode`/`request`), which is not ported
// yet. `makeFxAcpRuntime` builds `AcpSessionRuntime.layer` with a child-process spawner; the
// runtime and spawner are not ported. Both are listed in the report.

#[cfg(test)]
#[allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    clippy::type_complexity
)]
mod tests {
    use super::*;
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

    struct FakeRuntime {
        backend: String,
        model: String,
        reject_gateway_default: bool,
    }

    impl AcpSessionRuntime for FakeRuntime {
        fn get_config_options(&mut self) -> Result<Vec<Value>, AcpRequestError> {
            let backend = self.backend.clone();
            let model = self.model.clone();
            let model_options = if backend == "codex" {
                vec!["codex-default", "codex-custom"]
            } else {
                let mut options = vec!["gateway-fallback"];
                if self.reject_gateway_default {
                    options.push("gateway-default");
                }
                options
            };
            let backends: Vec<Value> = ["codex", "gateway"]
                .iter()
                .map(|value| json!({ "value": value, "name": value }))
                .collect();
            let model_choices: Vec<Value> = model_options
                .iter()
                .map(|value| json!({ "value": value, "name": value }))
                .collect();
            Ok(vec![
                json!({
                    "id": "provider",
                    "name": "provider",
                    "type": "select",
                    "currentValue": backend,
                    "options": backends,
                }),
                json!({
                    "id": "model",
                    "name": "model",
                    "type": "select",
                    "currentValue": model,
                    "options": model_choices,
                }),
            ])
        }

        fn set_config_option(
            &mut self,
            id: &str,
            value: Value,
            _allow_unlisted_value: bool,
        ) -> Result<Value, AcpRequestError> {
            let value = match value {
                Value::String(text) => text,
                Value::Bool(boolean) => boolean.to_string(),
                _ => String::new(),
            };
            if id == "provider" {
                self.backend = value;
                self.model = if self.backend == "codex" {
                    "codex-default".to_string()
                } else {
                    "gateway-fallback".to_string()
                };
            } else if id == "model" {
                if value == "gateway-default" {
                    return Err(AcpRequestError {
                        code: -32602,
                        error_message: "Model rejected".to_string(),
                        data: None,
                    });
                }
                self.model = value;
            }
            Ok(json!({ "configOptions": self.get_config_options()? }))
        }
    }

    #[tokio::test]
    async fn restores_the_original_backend_and_model_when_default_is_unavailable() {
        extend_restore_case(false).await;
    }

    #[tokio::test]
    async fn restores_the_original_backend_and_model_when_default_is_rejected() {
        extend_restore_case(true).await;
    }

    async fn extend_restore_case(rejected: bool) {
        let failure = if rejected { "rejected" } else { "unavailable" };
        let mut runtime = FakeRuntime {
            backend: "codex".to_string(),
            model: "codex-custom".to_string(),
            reject_gateway_default: failure == "rejected",
        };
        let selection = ModelSelection {
            instance_id: "fx".to_string(),
            model: "default".to_string(),
            options: None,
        };
        let result = apply_fx_model_selection(
            &mut runtime,
            &selection,
            Some(FxModelChoice {
                backend: Some("gateway".to_string()),
                model: "gateway-default".to_string(),
            }),
        )
        .await;
        let error = result.expect_err("must fail");
        assert!(error.error_message.contains(if failure == "unavailable" {
            "The default fx model is unavailable on its configured backend."
        } else {
            "Model rejected"
        }));
        assert_eq!(runtime.backend, "codex");
        assert_eq!(runtime.model, "codex-custom");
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
