#![allow(dead_code)]
//! Port of `packages/provider-grok/src/server/acpSupport.ts`.

use std::collections::HashMap;
use std::sync::LazyLock;

use futures::FutureExt;
use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::server_xai_acp_extension::make_xai_prompt_completion_runtime;
use crate::acp_session_config::js_trim;
use crate::provider_acp::server_adapter::acp_runtime::AcpRuntimeRef;
use crate::provider_acp::server_adapter::acp_session_runtime_options::{
    AcpSessionRuntimeLayer, AcpSessionRuntimeOptions,
};
use crate::provider_acp_registry::server_acp_registry_support::with_cline_thinking::AcpSpawnInput;
use crate::server_acp_session_router::AcpError;

pub const GROK_API_KEY_ENV: &str = "XAI_API_KEY";
pub const GROK_OAUTH2_REFERRER_ENV: &str = "GROK_OAUTH2_REFERRER";
pub const T3_CODE_OAUTH_REFERRER: &str = "t3code";
pub const GROK_AUTH_METHOD_API_KEY: &str = "xai.api_key";
pub const GROK_AUTH_METHOD_CACHED_TOKEN: &str = "cached_token";
pub const GROK_DRIVER_KIND: &str = "grok";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrokAcpRuntimeGrokSettings {
    pub binary_path: String,
}

// grok agent treats settings-only acceptEdits as ask; it has no Auto-accept edits launch mode.
pub const GROK_SUPPORTED_RUNTIME_MODES: [&str; 3] = ["approval-required", "auto", "full-access"];

// argv overrides Grok config so Supervised cannot inherit always-approve.
pub fn grok_acp_spawn_args(runtime_mode: Option<&str>) -> &'static [&'static str] {
    match runtime_mode {
        None => &["agent", "stdio"],
        Some("auto") => &["--permission-mode", "auto", "agent", "stdio"],
        Some("full-access") => &["agent", "--always-approve", "stdio"],
        Some(_) => &["--permission-mode", "default", "agent", "stdio"],
    }
}

/// `buildGrokAcpSpawnInput`.
fn build_grok_acp_spawn_input(
    binary_path: &str,
    cwd: &str,
    mut environment: HashMap<String, String>,
    runtime_mode: Option<&str>,
) -> AcpSpawnInput {
    environment.insert(
        GROK_OAUTH2_REFERRER_ENV.to_owned(),
        T3_CODE_OAUTH_REFERRER.to_owned(),
    );
    AcpSpawnInput {
        command: if binary_path.is_empty() {
            "grok".to_owned()
        } else {
            binary_path.to_owned()
        },
        args: grok_acp_spawn_args(runtime_mode)
            .iter()
            .map(|arg| (*arg).to_owned())
            .collect(),
        cwd: cwd.to_owned(),
        env: Some(environment),
        extend_env: None,
        shell: None,
    }
}

pub fn resolve_grok_auth_method_id(environment: Option<&HashMap<String, String>>) -> &'static str {
    if environment
        .and_then(|environment| environment.get(GROK_API_KEY_ENV))
        .is_some_and(|value| !js_trim(value).is_empty())
    {
        GROK_AUTH_METHOD_API_KEY
    } else {
        GROK_AUTH_METHOD_CACHED_TOKEN
    }
}

// Grok Ctrl+C blocks stale background wakes until the next genuine user turn.
pub static GROK_ACP_CANCEL_META: LazyLock<Value> =
    LazyLock::new(|| json!({ "cancelTrigger": "ctrl_c" }));

// generic silently denies Auto refusals; extension prompts without persistent command grants.
pub static GROK_ACP_INITIALIZE_META: LazyLock<Value> =
    LazyLock::new(|| json!({ "clientType": "extension" }));

// Only allow-edits-session is session-scoped; other allow-always choices persist project grants.
pub const GROK_ALLOW_EDITS_SESSION_OPTION_ID: &str = "allow-edits-session";

fn has_grok_permission_option(options: &[Value], kind: &str, option_id: Option<&str>) -> bool {
    options.iter().any(|option| {
        option.get("kind").and_then(Value::as_str) == Some(kind)
            && option_id.is_none_or(|expected| {
                option
                    .get("optionId")
                    .and_then(Value::as_str)
                    .is_some_and(|id| js_trim(id) == expected)
            })
    })
}

pub fn grok_approval_options(request: &Value) -> Vec<Value> {
    let options = request
        .get("options")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let mut result = vec![json!({ "decision": "cancel", "label": "Cancel" })];
    if has_grok_permission_option(options, "reject_once", None) {
        result.push(json!({ "decision": "decline", "label": "Decline" }));
    }
    if has_grok_permission_option(
        options,
        "allow_always",
        Some(GROK_ALLOW_EDITS_SESSION_OPTION_ID),
    ) {
        result.push(json!({
            "decision": "acceptForSession",
            "label": "Allow all edits this session",
        }));
    }
    if has_grok_permission_option(options, "allow_once", None) {
        result.push(json!({ "decision": "accept", "label": "Approve" }));
    }
    result
}

/// What `makeGrokAcpRuntime` takes besides the shared runtime options.
pub struct GrokAcpLaunch<'a> {
    pub binary_path: &'a str,
    pub environment: HashMap<String, String>,
    pub cwd: &'a str,
    pub runtime_mode: Option<&'a str>,
    /// `process.platform`.
    pub platform: &'a str,
}

/// `makeGrokAcpRuntime`; `make_options` gets the launch.
pub fn make_grok_acp_runtime(
    layer: &AcpSessionRuntimeLayer,
    launch: GrokAcpLaunch<'_>,
    make_options: impl FnOnce(AcpSpawnInput) -> AcpSessionRuntimeOptions,
) -> BoxFuture<'static, Result<AcpRuntimeRef, AcpError>> {
    let auth_method_id = resolve_grok_auth_method_id(Some(&launch.environment));
    let spawn = build_grok_acp_spawn_input(
        launch.binary_path,
        launch.cwd,
        launch.environment,
        launch.runtime_mode,
    );
    let options = make_options(spawn);
    let mut cancel_meta = options.cancel_meta.clone().unwrap_or_else(|| json!({}));
    cancel_meta["cancelTrigger"] = GROK_ACP_CANCEL_META["cancelTrigger"].clone();
    let runtime = layer(AcpSessionRuntimeOptions {
        auth_method_id: Some(auth_method_id.to_owned()),
        cancel_meta: Some(cancel_meta),
        initialize_meta: Some(GROK_ACP_INITIALIZE_META.clone()),
        // Grok's session/load can stay unanswered after replay finishes.
        session_load_replay_idle_readiness: Some(true),
        // Grok detaches nested tool groups; both Linux and macOS can collect and stop them.
        own_descendant_process_groups: Some(matches!(launch.platform, "linux" | "darwin")),
        own_detached_process_group: Some(true),
        process_group_platform: Some(launch.platform.to_owned()),
        ..options
    });
    async move { Ok(make_xai_prompt_completion_runtime(runtime.await?).await) }.boxed()
}

// This product name is not an ACP model ID; it selects the current session model.
pub const GROK_DEFAULT_MODEL_SLUG: &str = "grok-build";

pub const GROK_REASONING_EFFORT_TOKEN: &str = "^[a-z0-9][a-z0-9._-]{0,31}$";

pub fn is_valid_grok_reasoning_effort_token(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.is_empty() || bytes.len() > 32 || !bytes[0].is_ascii_alphanumeric() {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn normalize_grok_reasoning_effort(value: Option<&str>) -> Option<String> {
    let effort = js_trim(value?);
    (!effort.is_empty() && is_valid_grok_reasoning_effort_token(effort)).then(|| effort.to_owned())
}

pub fn current_grok_model_id_from_session_setup(session_setup_result: &Value) -> Option<String> {
    let current_model_id = session_setup_result
        .get("models")?
        .get("currentModelId")?
        .as_str()?;
    let trimmed = js_trim(current_model_id);
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

pub fn current_grok_reasoning_effort_from_session_setup(
    session_setup_result: &Value,
) -> Option<String> {
    let model_state = session_setup_result.get("models")?;
    let current_model_id = js_trim(model_state.get("currentModelId")?.as_str()?);
    if current_model_id.is_empty() {
        return None;
    }
    let current_model = model_state
        .get("availableModels")?
        .as_array()?
        .iter()
        .find(|model| {
            model
                .get("modelId")
                .and_then(Value::as_str)
                .is_some_and(|model_id| js_trim(model_id) == current_model_id)
        })?;
    let reasoning_effort = current_model
        .get("_meta")?
        .get("reasoningEffort")?
        .as_str()?;
    normalize_grok_reasoning_effort(Some(reasoning_effort))
}

/// The `setSessionModel` method of `AcpSessionRuntime["Service"]`.
pub trait AcpSessionRuntime {
    type Error;

    fn set_session_model(
        &mut self,
        model_id: &str,
        meta: Option<Value>,
    ) -> Result<Value, Self::Error>;
}

pub fn apply_grok_acp_model_selection<R, E, F>(
    runtime: &mut R,
    current_model_id: Option<&str>,
    current_reasoning_effort: Option<&str>,
    requested_model_id: Option<&str>,
    requested_reasoning_effort: Option<&str>,
    map_error: F,
) -> Result<Option<String>, E>
where
    R: AcpSessionRuntime,
    F: FnOnce(R::Error) -> E,
{
    let requested_model_id = requested_model_id.filter(|id| *id != GROK_DEFAULT_MODEL_SLUG);
    let model_changed =
        requested_model_id.is_some_and(|requested| Some(requested) != current_model_id);
    let reasoning_provided = requested_reasoning_effort.is_some();
    let reasoning_effort = if reasoning_provided {
        normalize_grok_reasoning_effort(requested_reasoning_effort)
    } else {
        None
    };
    let reasoning_effort_changed =
        reasoning_provided && reasoning_effort.as_deref() != current_reasoning_effort;
    let target_model_id = requested_model_id.or(current_model_id);
    if (!model_changed && !reasoning_effort_changed) || target_model_id.is_none() {
        return Ok(current_model_id.map(str::to_owned));
    }
    let Some(target_model_id) = target_model_id else {
        return Ok(current_model_id.map(str::to_owned));
    };
    let reasoning_meta = if reasoning_provided {
        reasoning_effort
            .as_ref()
            .map(|effort| json!({ "reasoningEffort": effort }))
    } else {
        None
    };
    runtime
        .set_session_model(target_model_id, reasoning_meta)
        .map_err(map_error)?;
    Ok(Some(target_model_id.to_owned()))
}

/// `applyGrokAcpModelSelection` for a `setSessionModel` that is a future.
pub async fn select_grok_acp_model<F, Sent, E>(
    set_session_model: F,
    current_model_id: Option<&str>,
    requested_model_id: Option<&str>,
    requested_reasoning_effort: Option<&str>,
) -> Result<Option<String>, E>
where
    F: FnOnce(String, Option<Value>) -> Sent,
    Sent: Future<Output = Result<(), E>>,
{
    #[derive(Default)]
    struct Write(Option<(String, Option<Value>)>);

    impl AcpSessionRuntime for Write {
        type Error = std::convert::Infallible;

        fn set_session_model(
            &mut self,
            model_id: &str,
            meta: Option<Value>,
        ) -> Result<Value, Self::Error> {
            self.0 = Some((model_id.to_owned(), meta));
            Ok(json!({}))
        }
    }

    let mut write = Write::default();
    let Ok(applied) = apply_grok_acp_model_selection(
        &mut write,
        current_model_id,
        None,
        requested_model_id,
        requested_reasoning_effort,
        |cause| cause,
    );
    if let Some((model_id, meta)) = write.0 {
        set_session_model(model_id, meta).await?;
    }
    Ok(applied)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::provider_acp::server_adapter::acp_session_test_support::RecordingRuntime as RecordingAcpRuntime;
    use crate::provider_acp::server_adapter::acp_wire_test_support::wire_input;

    #[tokio::test]
    async fn launches_grok_with_its_sign_in_and_process_ownership() {
        for (binary_path, command, key, method, platform, descendants) in [
            ("", "grok", " ", "cached_token", "darwin", true),
            (
                "/opt/grok",
                "/opt/grok",
                "key",
                "xai.api_key",
                "linux",
                true,
            ),
        ] {
            let launched = Arc::new(Mutex::new(None));
            let seen = Arc::clone(&launched);
            let layer: AcpSessionRuntimeLayer = Arc::new(move |options| {
                *seen.lock().unwrap() = Some(options);
                let runtime: AcpRuntimeRef = Arc::new(RecordingAcpRuntime::default());
                std::future::ready(Ok(runtime)).boxed()
            });
            let launch = GrokAcpLaunch {
                binary_path,
                environment: HashMap::from([(GROK_API_KEY_ENV.to_owned(), key.to_owned())]),
                cwd: "/work",
                runtime_mode: Some("auto"),
                platform,
            };
            make_grok_acp_runtime(&layer, launch, |spawn| AcpSessionRuntimeOptions {
                cancel_meta: Some(json!({ "kept": true })),
                ..AcpSessionRuntimeOptions::from_adapter_input(wire_input(), spawn)
            })
            .await
            .unwrap();
            let options = launched.lock().unwrap().take().unwrap();
            assert_eq!(options.spawn.command, command);
            assert_eq!(
                options.spawn.args,
                ["--permission-mode", "auto", "agent", "stdio"]
            );
            assert_eq!(options.spawn.env.unwrap()["GROK_OAUTH2_REFERRER"], "t3code");
            assert_eq!(options.auth_method_id.as_deref(), Some(method));
            assert_eq!(
                options.cancel_meta,
                Some(json!({ "kept": true, "cancelTrigger": "ctrl_c" }))
            );
            assert_eq!(
                options.initialize_meta,
                Some(json!({ "clientType": "extension" }))
            );
            assert_eq!(options.session_load_replay_idle_readiness, Some(true));
            assert_eq!(options.own_detached_process_group, Some(true));
            assert_eq!(options.own_descendant_process_groups, Some(descendants));
            assert_eq!(options.process_group_platform.as_deref(), Some(platform));
        }
    }

    struct RecordingRuntime {
        calls: Vec<(String, Option<Value>)>,
        failure: Option<String>,
    }

    impl RecordingRuntime {
        fn new() -> Self {
            Self {
                calls: Vec::new(),
                failure: None,
            }
        }

        fn failing(message: &str) -> Self {
            Self {
                calls: Vec::new(),
                failure: Some(message.to_owned()),
            }
        }
    }

    impl AcpSessionRuntime for RecordingRuntime {
        type Error = String;

        fn set_session_model(
            &mut self,
            model_id: &str,
            meta: Option<Value>,
        ) -> Result<Value, Self::Error> {
            self.calls.push((model_id.to_owned(), meta));
            match &self.failure {
                Some(message) => Err(message.clone()),
                None => Ok(json!({})),
            }
        }
    }

    #[test]
    fn inherits_the_grok_cli_config_when_no_runtime_mode_is_set() {
        assert_eq!(grok_acp_spawn_args(None), ["agent", "stdio"].as_slice());
    }

    #[test]
    fn forces_grok_to_ask_when_supervised() {
        assert_eq!(
            grok_acp_spawn_args(Some("approval-required")),
            ["--permission-mode", "default", "agent", "stdio"].as_slice()
        );
        assert_eq!(
            grok_acp_spawn_args(Some("auto")),
            ["--permission-mode", "auto", "agent", "stdio"].as_slice()
        );
        assert_eq!(
            grok_acp_spawn_args(Some("full-access")),
            ["agent", "--always-approve", "stdio"].as_slice()
        );
    }

    #[test]
    fn calls_set_model_when_requested_model_differs_from_current() {
        let mut runtime = RecordingRuntime::new();
        let result = apply_grok_acp_model_selection(
            &mut runtime,
            Some("grok-build"),
            None,
            Some("grok-mock-alt"),
            None,
            |cause| cause,
        )
        .unwrap();
        assert_eq!(runtime.calls, vec![("grok-mock-alt".to_owned(), None)]);
        assert_eq!(result.as_deref(), Some("grok-mock-alt"));
    }

    #[test]
    fn applies_reasoning_effort_through_set_model_metadata() {
        let mut runtime = RecordingRuntime::new();
        let result = apply_grok_acp_model_selection(
            &mut runtime,
            Some("grok-4.6"),
            Some("high"),
            Some("grok-4.6"),
            Some("xhigh"),
            |cause| cause,
        )
        .unwrap();
        assert_eq!(
            runtime.calls,
            vec![(
                "grok-4.6".to_owned(),
                Some(json!({ "reasoningEffort": "xhigh" }))
            )]
        );
        assert_eq!(result.as_deref(), Some("grok-4.6"));
    }

    #[test]
    fn drops_malformed_effort_metadata_instead_of_sending_it() {
        let mut runtime = RecordingRuntime::new();
        apply_grok_acp_model_selection(
            &mut runtime,
            Some("grok-4.6"),
            Some("high"),
            Some("grok-4.6"),
            Some("not a token"),
            |cause| cause,
        )
        .unwrap();
        assert_eq!(runtime.calls, vec![("grok-4.6".to_owned(), None)]);
    }

    #[test]
    fn skips_set_model_when_requested_matches_current() {
        let mut runtime = RecordingRuntime::new();
        let result = apply_grok_acp_model_selection(
            &mut runtime,
            Some("grok-build"),
            None,
            Some("grok-build"),
            None,
            |cause| cause,
        )
        .unwrap();
        assert!(runtime.calls.is_empty());
        assert_eq!(result.as_deref(), Some("grok-build"));
    }

    #[test]
    fn keeps_the_session_current_model_when_the_product_slug_is_requested() {
        let mut runtime = RecordingRuntime::new();
        let result = apply_grok_acp_model_selection(
            &mut runtime,
            Some("grok-4.6"),
            None,
            Some("grok-build"),
            None,
            |cause| cause,
        )
        .unwrap();
        assert!(runtime.calls.is_empty());
        assert_eq!(result.as_deref(), Some("grok-4.6"));
    }

    #[test]
    fn applies_reasoning_to_the_current_model_when_the_product_slug_is_requested() {
        let mut runtime = RecordingRuntime::new();
        let result = apply_grok_acp_model_selection(
            &mut runtime,
            Some("grok-4.6"),
            Some("high"),
            Some("grok-build"),
            Some("xhigh"),
            |cause| cause,
        )
        .unwrap();
        assert_eq!(
            runtime.calls,
            vec![(
                "grok-4.6".to_owned(),
                Some(json!({ "reasoningEffort": "xhigh" }))
            )]
        );
        assert_eq!(result.as_deref(), Some("grok-4.6"));
    }

    #[test]
    fn maps_session_errors_through_the_supplied_mapper() {
        let mut runtime = RecordingRuntime::failing("session/set_model failed");
        let error = apply_grok_acp_model_selection(
            &mut runtime,
            Some("grok-4.6"),
            None,
            Some("grok-mock-alt"),
            None,
            |cause| format!("mapped: {cause}"),
        )
        .unwrap_err();
        assert_eq!(error, "mapped: session/set_model failed");
    }
}
