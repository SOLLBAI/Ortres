#![allow(dead_code, clippy::type_complexity)]

//! Port of `packages/provider-fx/src/server/adapter.ts`: fx's flavor of the ACP adapter.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

use futures::FutureExt;
use ortres_shared::node_runtime::SelfInvocation;
use serde_json::{Value, json};

pub use super::server_acp_support::FX_DRIVER_KIND;
use super::server_acp_support::{
    FX_MODE_CONFIG_ID, FX_SESSION_META, FxModelChoice, apply_fx_effort_default,
    apply_fx_model_selection, fx_permission_disposition, fx_session_mode_for_policy,
    fx_tool_call_was_cancelled, make_fx_acp_runtime, with_fx_session_mode,
};
use super::settings::FxSettings;
use crate::acp_tool_call::{AcpToolCallState, AcpToolCallStatus};
use crate::provider_acp::server_adapter::acp_driver_services::AcpDriverServices;
use crate::provider_acp::server_adapter::acp_model_selection_error::{
    AcpApplyModelSelectionInput, AcpEffect, AcpTask,
};
use crate::provider_acp::server_adapter::acp_negotiated_flag::{
    AcpAdapterV2SubagentUpdate, AcpAdapterV2TestHooks, AcpSubagentUpdateStatus,
    acp_provider_capabilities_v2,
};
use crate::provider_acp::server_adapter::acp_runtime::{
    AcpRuntime, AcpRuntimeRef, AcpSharedProcessPoolRef,
};
use crate::provider_acp::server_adapter::acp_session::{AcpSessionFlavor, AcpSessionOptions};
use crate::provider_acp::server_adapter::acp_session_runtime_options::AcpSessionRuntimeLayer;
use crate::provider_acp::server_adapter::acp_session_scope::lock;
use crate::provider_acp::server_adapter::make_acp_adapter_v2::{
    AcpAdapterV2, AcpAdapterV2Services, make_acp_adapter_v2,
};
use crate::provider_acp::server_adapter::update_carryover_subagent_status::acp_runtime_policy;
use crate::provider_acp::server_adapter::{AcpAdapterV2NativeLogging, AcpAdapterV2RuntimeInput};
use crate::provider_core::server_driver::ProviderDriverCreateInput;
use crate::server_acp_session_router::AcpError;

/// `FxProviderCapabilitiesV2`.
pub fn fx_provider_capabilities_v2() -> Value {
    let mut capabilities = acp_provider_capabilities_v2();
    for (group, name) in [
        ("sessions", "supportsModelSwitchInSession"),
        ("threads", "canReadThreadSnapshot"),
        ("tools", "supportsMcpTools"),
        ("checkpointing", "providerCanReadConversationSnapshot"),
        ("subagents", "supportsSubagents"),
        ("subagents", "emitsSubagentLifecycle"),
    ] {
        capabilities[group][name] = json!(true);
    }
    capabilities
}

/// `FxSubagentRequest`: `message` is the task of `run`, and `agent` is set for `message`.
struct FxSubagentRequest {
    agent: Option<String>,
    message: String,
    model: Option<String>,
}

/// `Schema.optionalKey(Schema.String)`: the outer `None` is a value of another type.
fn optional_text(holder: &Value, key: &str) -> Option<Option<String>> {
    match holder.get(key) {
        None => Some(None),
        Some(value) => value.as_str().map(|text| Some(text.to_owned())),
    }
}

fn decode_fx_subagent_request(value: &Value) -> Option<FxSubagentRequest> {
    let text = |key: &str| value.get(key)?.as_str().map(str::to_owned);
    let (agent, message) = match text("action")?.as_str() {
        "run" => (None, text("task")?),
        "message" => (Some(text("agent")?), text("message")?),
        _ => return None,
    };
    Some(FxSubagentRequest {
        agent,
        message,
        model: optional_text(value, "model")?,
    })
}

/// `decodeFxSubagentInput`: fx 0.0.14 wraps the arguments in `request`; later fx sends them flat
/// (vercel-labs/fx@df0878eb).
fn decode_fx_subagent_input(value: &Value) -> Option<FxSubagentRequest> {
    decode_fx_subagent_request(value).or_else(|| decode_fx_subagent_request(value.get("request")?))
}

/// The text of the first item, when every item of `content` has one.
fn first_fx_tool_text(content: Option<&Value>) -> Option<String> {
    let texts: Option<Vec<&str>> = content?
        .as_array()?
        .iter()
        .map(|item| item["content"]["text"].as_str())
        .collect();
    texts?.first().map(|text| (*text).to_owned())
}

#[derive(Default)]
struct FxToolError {
    message: Option<String>,
    code: Option<String>,
    details_error: Option<String>,
}

/// `decodeFxToolError`.
fn decode_fx_tool_error(text: &str) -> Option<FxToolError> {
    let parsed: Value = serde_json::from_str(text).ok()?;
    let error = parsed.get("error").filter(|error| error.is_object())?;
    Some(FxToolError {
        message: optional_text(error, "message")?,
        code: optional_text(error, "code")?,
        details_error: match error.get("details") {
            None => None,
            Some(details) => optional_text(details.is_object().then_some(details)?, "error")?,
        },
    })
}

/// What `fxSubagentOutcome` returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FxSubagentOutcome {
    pub ok: bool,
    pub result: Option<String>,
}

/// `decodeFxSubagentResult`.
fn decode_fx_subagent_result(text: &str) -> Option<FxSubagentOutcome> {
    let parsed: Value = serde_json::from_str(text).ok()?;
    Some(FxSubagentOutcome {
        ok: parsed.get("ok")?.as_bool()?,
        result: match parsed.get("result")? {
            Value::Null => None,
            result => Some(result.as_str()?.to_owned()),
        },
    })
}

/// The length of `(?:[^"\\]|\\.)*` at the start of `text`.
fn json_fragment_length(text: &str) -> usize {
    let mut chars = text.char_indices();
    while let Some((index, char)) = chars.next() {
        let ends = match char {
            '"' => true,
            '\\' => !matches!(
                chars.next(),
                Some((_, next)) if !matches!(next, '\n' | '\r' | '\u{2028}' | '\u{2029}')
            ),
            _ => false,
        };
        if ends {
            return index;
        }
    }
    text.len()
}

/// `text` without a trailing `\u` and at most `digits` hexadecimal digits.
fn without_unicode_escape(text: &str, digits: usize) -> Option<&str> {
    let rest = text.trim_end_matches(|char: char| char.is_ascii_hexdigit());
    (text.len() - rest.len() <= digits)
        .then(|| rest.strip_suffix("\\u"))
        .flatten()
}

/// `decodeJsonString` of a quoted `fragment`. JavaScript keeps the first half of a cut surrogate
/// pair, which reads as U+FFFD once encoded; Rust strings cannot hold it.
fn decode_json_fragment(fragment: &str) -> Option<String> {
    let decode = |fragment: &str| serde_json::from_str::<String>(&format!("\"{fragment}\"")).ok();
    decode(fragment).or_else(|| {
        let whole = without_unicode_escape(fragment, 4)?;
        let unit = u32::from_str_radix(&fragment[whole.len() + 2..], 16).ok()?;
        let cut_pair = fragment.len() - whole.len() == 6 && (0xD800..0xE000).contains(&unit);
        decode(whole)
            .filter(|_| cut_pair)
            .map(|text| text + "\u{fffd}")
    })
}

/// `fxSubagentOutcome`: fx clips every tool result to 199 bytes, so a long sub-agent reply arrives
/// as cut-off `{"ok":…,"result":"…` JSON. Keeps the readable prefix and marks the cut.
pub fn fx_subagent_outcome(text: &str) -> Option<FxSubagentOutcome> {
    if let Some(whole) = decode_fx_subagent_result(text) {
        return Some(whole);
    }
    let rest = text.strip_prefix("{\"ok\":")?;
    let (ok, rest) = match rest.strip_prefix("true") {
        Some(rest) => (true, rest),
        None => (false, rest.strip_prefix("false")?),
    };
    let rest = rest.strip_prefix(",\"result\":\"")?;
    let (fragment, after) = rest.split_at(json_fragment_length(rest));
    let prefix = decode_json_fragment(fragment)
        .or_else(|| decode_json_fragment(without_unicode_escape(fragment, 3)?));
    let cut = if after.starts_with('"') { "" } else { "…" };
    Some(FxSubagentOutcome {
        ok,
        result: prefix.map(|prefix| prefix + cut),
    })
}

/// `extractFxSubagentUpdate`: fx streams no child frames over ACP, so each `subagent` call becomes
/// a child thread holding its task and reply.
fn extract_fx_subagent_update(tool: &AcpToolCallState) -> Option<AcpAdapterV2SubagentUpdate> {
    if tool.data.get("name")? != "subagent" {
        return None;
    }
    let request = decode_fx_subagent_input(tool.data.get("rawInput")?)?;
    let text = first_fx_tool_text(tool.data.get("content"));
    let outcome = text.as_deref().and_then(fx_subagent_outcome);
    // A failed call carries fx's error envelope, e.g. `Cancelled` after Stop.
    let failure = text
        .as_deref()
        .and_then(decode_fx_tool_error)
        .unwrap_or_default();
    let status = match tool.status {
        Some(AcpToolCallStatus::Completed) if outcome.as_ref().is_some_and(|it| !it.ok) => {
            AcpSubagentUpdateStatus::Failed
        }
        Some(AcpToolCallStatus::Completed) => AcpSubagentUpdateStatus::Completed,
        Some(AcpToolCallStatus::Failed) => AcpSubagentUpdateStatus::Failed,
        _ => AcpSubagentUpdateStatus::Running,
    };
    let result = outcome
        .and_then(|outcome| outcome.result)
        .or(failure.details_error)
        .or(failure.message)
        .or(failure.code)
        .or(text)
        .filter(|_| status != AcpSubagentUpdateStatus::Running);
    Some(AcpAdapterV2SubagentUpdate {
        native_task_id: tool.tool_call_id.clone(),
        prompt: request.message,
        title: request.agent,
        model: request.model,
        status,
        child_session_id: None,
        result,
        suppress_normal_tool: false,
    })
}

/// `defaultChoice`: the backend and model "Default" runs in a folder, which `fx status` reports
/// there.
pub type FxDefaultChoice = AcpTask<String, Option<FxModelChoice>>;

type RuntimeInput = AcpAdapterV2RuntimeInput<AcpSharedProcessPoolRef>;

/// `FxAdapterV2Options`.
pub struct FxAdapterV2Options {
    pub instance_id: String,
    pub settings: FxSettings,
    pub environment: HashMap<String, String>,
    pub self_invocation: SelfInvocation,
    pub default_choice: Option<FxDefaultChoice>,
    pub native_logging: Option<Arc<dyn Fn(&str) -> AcpAdapterV2NativeLogging + Send + Sync>>,
    pub test_hooks: Option<AcpAdapterV2TestHooks>,
    /// Replaces the `fx acp` launch (replay tests). fx's session setup still applies.
    pub make_runtime: Option<AcpTask<RuntimeInput, Result<AcpRuntimeRef, AcpError>>>,
    pub assert_complete: Option<AcpEffect<Result<(), AcpError>>>,
}

/// A runtime serves one folder; "Default" resolves there.
#[derive(Clone, Default)]
struct RuntimeCwds(Arc<Mutex<Vec<(Weak<dyn AcpRuntime>, String)>>>);

impl RuntimeCwds {
    fn set(&self, runtime: &AcpRuntimeRef, cwd: String) {
        let mut entries = lock(&self.0);
        entries.retain(|(runtime, _)| runtime.strong_count() > 0);
        entries.push((Arc::downgrade(runtime), cwd));
    }

    fn get(&self, runtime: &AcpRuntimeRef) -> Option<String> {
        let address = Arc::as_ptr(runtime).cast::<()>();
        lock(&self.0)
            .iter()
            .find(|(entry, _)| entry.as_ptr().cast::<()>() == address)
            .map(|(_, cwd)| cwd.clone())
    }
}

/// `makeFxAcpAdapterFlavor`.
fn make_fx_acp_adapter_flavor(
    options: &FxAdapterV2Options,
    services: &AcpAdapterV2Services,
    session_runtime: AcpSessionRuntimeLayer,
) -> AcpSessionFlavor {
    let make_runtime = options.make_runtime.clone().unwrap_or_else(|| {
        let (settings, environment) = (options.settings.clone(), options.environment.clone());
        Arc::new(move |input: RuntimeInput| {
            let mut environment = environment.clone();
            environment.extend(input.process_environment.clone().unwrap_or_default());
            make_fx_acp_runtime(&session_runtime, &settings, environment, input)
        })
    });
    let runtime_cwds = RuntimeCwds::default();
    let cwds = runtime_cwds.clone();
    let mut flavor = AcpSessionFlavor::new(
        FX_DRIVER_KIND.to_owned(),
        fx_provider_capabilities_v2(),
        Arc::new(move |mut input: RuntimeInput| {
            input.session_meta = Some(Arc::new(|_| FX_SESSION_META.as_object().cloned()));
            let cwd = input.cwd.clone();
            let (runtime, runtime_cwds) = (make_runtime(input), cwds.clone());
            async move {
                let runtime = with_fx_session_mode(runtime.await?);
                runtime_cwds.set(&runtime, cwd);
                Ok(runtime)
            }
            .boxed()
        }),
    );
    let default_choice = options.default_choice.clone();
    let host = Arc::clone(&services.host);
    flavor.runtime_harness = Some("fx".to_owned());
    flavor.apply_model_selection = Some(Arc::new(
        move |input: AcpApplyModelSelectionInput<AcpRuntimeRef>| {
            let AcpApplyModelSelectionInput {
                runtime,
                model_selection,
                ..
            } = input;
            let default_choice = default_choice.clone().zip(runtime_cwds.get(&runtime));
            let host = Arc::clone(&host);
            async move {
                let applied = apply_fx_model_selection(
                    &runtime,
                    &model_selection,
                    default_choice.map(|(choice, cwd)| async move { choice(cwd).await }.boxed()),
                    |error| host.log_info(&error.error_message, json!({})),
                )
                .await?;
                apply_fx_effort_default(&runtime, &model_selection).await?;
                Ok(applied)
            }
            .boxed()
        },
    ));
    flavor.owned_model_option_ids = Some(vec![FX_MODE_CONFIG_ID.to_owned()]);
    flavor.lock_session_mode_to_policy = true;
    flavor.session_mode_for_policy = Some(Arc::new(|policy| {
        Some(fx_session_mode_for_policy(&acp_runtime_policy(policy)))
    }));
    flavor.permission_disposition = Some(Arc::new(|policy, request| {
        fx_permission_disposition(&acp_runtime_policy(policy), request)
    }));
    flavor.extract_subagent_update = Some(Arc::new(extract_fx_subagent_update));
    flavor.is_cancelled_tool_call = Some(Arc::new(fx_tool_call_was_cancelled));
    flavor.assert_complete = options.assert_complete.clone();
    flavor
}

/// `makeFxAdapterV2`.
pub async fn make_fx_adapter_v2(
    options: FxAdapterV2Options,
    services: AcpAdapterV2Services,
    session_runtime: AcpSessionRuntimeLayer,
) -> AcpAdapterV2 {
    let flavor = make_fx_acp_adapter_flavor(&options, &services, session_runtime);
    make_acp_adapter_v2(
        AcpSessionOptions {
            instance_id: options.instance_id,
            flavor: Arc::new(flavor),
            self_invocation: options.self_invocation,
            client_terminals: None,
            native_logging: options.native_logging,
            continuation_requests: None,
            test_hooks: options.test_hooks,
        },
        services,
    )
    .await
}

/// `create` of `makeFxAdapterV2Driver(defaultChoice)`. Nothing in it can fail here, so it has no
/// `ProviderAdapterDriverCreateError`.
pub async fn create_fx_adapter_v2(
    input: &ProviderDriverCreateInput<FxSettings>,
    default_choice: FxDefaultChoice,
    services: &AcpDriverServices,
) -> AcpAdapterV2 {
    make_fx_adapter_v2(
        FxAdapterV2Options {
            instance_id: input.instance_id.clone(),
            settings: FxSettings {
                enabled: input.enabled,
                ..input.config.clone()
            },
            environment: services.merge_environment(&input.environment),
            self_invocation: services.self_invocation.clone(),
            default_choice: Some(default_choice),
            native_logging: Some(services.native_logging(FX_DRIVER_KIND)),
            test_hooks: None,
            make_runtime: None,
            assert_complete: None,
        },
        services.adapter.clone(),
        Arc::clone(&services.session_runtime),
    )
    .await
}

#[cfg(test)]
#[path = "server_adapter_tests.rs"]
mod tests;
