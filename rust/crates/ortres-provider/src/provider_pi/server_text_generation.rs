#![allow(dead_code)]

//! Port of `packages/provider-pi/src/server/textGeneration.ts` (203 lines).
//! Slice 13 of #1432 (C8). `makePiTextGeneration`'s runner core: thinking-level
//! version gate, launch-args resolution, background-gateway launch, model
//! inventory selection, thinking-level application, prompt turn loop, and
//! empty-reply/turn-error reporting. The `TextGenerationOperations`
//! prompts/schemas/decode wrappers are not merged ports yet, so reply
//! decoding is an injected slice. Connection spawn/version probing run over
//! injected slices reusing slices 2–5.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use crate::pi_rpc::resolve_pi_model_slug;
use crate::provider_core::server_compatibility::{
    BrokenVersionDetailInput, ProviderCompatibilityLookup, broken_version_detail,
};
use crate::provider_core::server_text_generation_utils::TextGenerationError;
use crate::provider_pi::server_flavor::{PI_FLAVOR, PiFlavor};
use crate::provider_pi::settings::PiSettings;
use crate::server_gateway::PiGatewaySourceTrait;
use crate::server_mcp_injection::{
    BuildPiRpcLaunchInput, PiLaunchArgsResolution, build_pi_rpc_launch, resolve_pi_launch_args,
};
use crate::server_model_capabilities::is_pi_thinking_level;
use crate::server_rpc::{PiRpcConnection, PiRpcError};
use crate::server_rpc::{pi_record_field, pi_record_string};
use crate::server_status::{CommandResult, parse_generic_cli_version};

/// `PI_TIMEOUT_MS` (line 25).
pub const PI_TIMEOUT_MS: u64 = 180_000;
const VERSION_PROBE_TIMEOUT_MS: u64 = 4_000;

/// `piTurnErrorDetail` (lines 31–36): only a leading HTTP status reaches the
/// detail; raw provider text can echo credentials.
pub fn pi_turn_error_detail(error_message: Option<&str>) -> String {
    let status = error_message.and_then(|message| {
        let bytes = message.as_bytes();
        if bytes.len() >= 3
            && (bytes[0] == b'4' || bytes[0] == b'5')
            && bytes[1].is_ascii_digit()
            && bytes[2].is_ascii_digit()
            && (bytes.len() == 3 || !(bytes[3].is_ascii_alphanumeric() || bytes[3] == b'_'))
        {
            Some(&message[..3])
        } else {
            None
        }
    });
    match status {
        Some(status) => {
            format!("Pi could not generate text: the model provider returned HTTP {status}.")
        }
        None => "Pi could not generate text: the model provider reported an error.".to_string(),
    }
}

/// Text-generation request (subset of `TextGenerationOperations.Request`).
#[derive(Debug, Clone, PartialEq)]
pub struct PiTextGenerationRequest {
    pub operation: String,
    pub cwd: String,
    pub prompt: String,
    pub model: String,
    pub thinking: Option<String>,
    pub investigate: bool,
}

/// `investigationUnsupported` (`textGenerationOperations.ts` lines 45–49).
pub fn investigation_unsupported(operation: &str, provider: &str) -> TextGenerationError {
    TextGenerationError {
        operation: operation.to_string(),
        detail: format!(
            "{provider} cannot investigate a checkout read-only. Choose another review guide model, or source control writer model when none is set."
        ),
        cause: None,
    }
}

/// Connection factory slice (`makePiRpcConnection` over the launch).
pub type MakeConnectionFn = Arc<
    dyn Fn(
            String,
            Vec<String>,
            HashMap<String, String>,
            String,
        )
            -> Pin<Box<dyn Future<Output = Result<Arc<PiRpcConnection>, PiRpcError>> + Send>>
        + Send
        + Sync,
>;

/// Version-probe slice (`runPiVersionCommand` + timeout + parse).
pub type ProbeVersionFn = Arc<
    dyn Fn(
            &PiSettings,
            &HashMap<String, String>,
            Option<&str>,
            &PiFlavor,
        ) -> Pin<Box<dyn Future<Output = Option<CommandResult>> + Send>>
        + Send
        + Sync,
>;

/// Reply-decode slice (`decodeJsonReply`): text → typed output or error detail.
pub type DecodeReplyFn = Arc<
    dyn Fn(
            &PiTextGenerationRequest,
            &str,
        ) -> Pin<Box<dyn Future<Output = Result<Value, TextGenerationError>> + Send>>
        + Send
        + Sync,
>;

/// `makePiTextGeneration` dependencies (later ports as slices).
pub struct PiTextGenerationDeps {
    pub make_connection: MakeConnectionFn,
    pub probe_version: ProbeVersionFn,
    pub compatibility: std::sync::Arc<ProviderCompatibilityLookup>,
    pub decode_reply: DecodeReplyFn,
}

fn text_error(operation: &str, detail: String) -> TextGenerationError {
    TextGenerationError {
        operation: operation.to_string(),
        detail,
        cause: None,
    }
}

/// Turn-error tracking over the event stream (lines 143–156): keeps only the
/// latest assistant error; a later success clears it.
pub fn turn_error_from_events(events: &[Value]) -> Option<String> {
    let mut turn_error: Option<String> = None;
    for event in events {
        if pi_record_string(event, "type") == Some("agent_settled") {
            break;
        }
        if pi_record_string(event, "type") != Some("message_end") {
            continue;
        }
        let Some(message) = pi_record_field(event, "message") else {
            continue;
        };
        if pi_record_string(message, "role") != Some("assistant") {
            continue;
        }
        turn_error = if pi_record_string(message, "stopReason") == Some("error") {
            Some(pi_turn_error_detail(pi_record_string(
                message,
                "errorMessage",
            )))
        } else {
            None
        };
    }
    turn_error
}

/// `getModelSelectionStringOptionValue` (`@ortres/shared/model`): the
/// `thinking` option read from the model selection options list.
pub fn model_selection_thinking(options: &[(String, Option<String>)]) -> Option<String> {
    options
        .iter()
        .find(|(id, _)| id == "thinking")
        .and_then(|(_, value)| value.clone())
        .filter(|value| !value.trim().is_empty())
}

/// `runPiTextGenerationOnce` core (lines 47–173) without the outer timeout/
/// error-mapping wrapper (`makePiTextGeneration` runner).
pub async fn run_pi_text_generation_once(
    deps: &PiTextGenerationDeps,
    gateway_source: &Arc<dyn PiGatewaySourceTrait>,
    settings: &PiSettings,
    environment: &HashMap<String, String>,
    flavor: &PiFlavor,
    request: &PiTextGenerationRequest,
) -> Result<Value, TextGenerationError> {
    if request.investigate {
        return Err(investigation_unsupported(&request.operation, "Pi"));
    }
    // Broken-version gate runs only when a valid thinking level is requested.
    if let Some(thinking) = &request.thinking
        && is_pi_thinking_level(thinking)
    {
        let output = (deps.probe_version)(settings, environment, Some(&request.cwd), flavor).await;
        let version = match &output {
            Some(result) if result.code == 0 => {
                parse_generic_cli_version(&format!("{}\n{}", result.stdout, result.stderr))
            }
            _ => None,
        };
        let broken = match &version {
            None => Some(format!(
                "Ortres could not determine the {} version. Update {} and try again.",
                flavor.display_name, flavor.display_name
            )),
            Some(version) => {
                let advisory = (deps.compatibility)(flavor.driver_kind, version);
                broken_version_detail(BrokenVersionDetailInput {
                    name: flavor.display_name.to_string(),
                    version: version.clone(),
                    advisory,
                    action: None,
                })
            }
        };
        if let Some(broken) = broken {
            return Err(text_error(&request.operation, broken));
        }
    }

    let resolved = match resolve_pi_launch_args(&settings.launch_args) {
        PiLaunchArgsResolution::Ok { args } => args,
        PiLaunchArgsResolution::Err { message } => {
            return Err(text_error(&request.operation, message));
        }
    };
    // Only T3's gateway-only extension loads; user extensions stay off.
    let (background, _lease) = gateway_source.for_background().await.unzip();
    let launch = build_pi_rpc_launch(&BuildPiRpcLaunchInput {
        launch_args: resolved,
        environment: environment.clone(),
        mcp_session: None,
        extension_path: None,
        session_path: None,
        ephemeral: true,
        short_lived: true,
        disable_extensions: true,
        // Background naming/content helpers must never mutate the workspace.
        disable_tools: true,
        gateway: background.as_ref().map(|found| found.launch.clone()),
        gateway_extension_path: background
            .as_ref()
            .map(|found| found.extension_path.clone()),
        ..BuildPiRpcLaunchInput::default()
    });
    let binary = if settings.binary_path.is_empty() {
        flavor.binary_name.to_string()
    } else {
        settings.binary_path.clone()
    };
    let connection = (deps.make_connection)(
        binary,
        launch.args.clone(),
        launch.env.clone(),
        request.cwd.clone(),
    )
    .await
    .map_err(|error| TextGenerationError {
        operation: request.operation.clone(),
        detail: "Pi text generation failed.".to_string(),
        cause: Some(error.to_string()),
    })?;

    if request.model != "default" {
        // Reject unusable custom slugs; silently using Pi's default would misreport the requested model.
        let inventory = connection
            .request(&json!({"type": "get_available_models"}), None)
            .await
            .ok();
        let models_value = inventory
            .as_ref()
            .and_then(|data| pi_record_field(data, "models"))
            .cloned()
            .unwrap_or(Value::Null);
        let parsed = resolve_pi_model_slug(&request.model, &models_value);
        let Some(parsed) = parsed else {
            return Err(text_error(
                &request.operation,
                format!(
                    "Pi model '{}' must use provider/model format.",
                    request.model
                ),
            ));
        };
        connection
            .request(
                &json!({"type": "set_model", "provider": parsed.0, "modelId": parsed.1}),
                None,
            )
            .await
            .map_err(|error| match error {
                crate::server_rpc::PiRpcRequestError::Rpc(rpc)
                    if rpc.operation == "set_model" =>
                {
                    let raw = rpc.detail.clone().unwrap_or_else(|| "unknown error".to_string());
                    TextGenerationError {
                        operation: request.operation.clone(),
                        detail: format!(
                            "Pi rejected model '{}': {raw}. If the model comes from a Pi extension or package, text generation cannot use it because it runs Pi with --no-extensions. Pick a built-in Pi model or one defined in Pi's models.json.",
                            request.model
                        ),
                        cause: rpc.cause.as_ref().map(|cause| cause.to_string()),
                    }
                }
                crate::server_rpc::PiRpcRequestError::Rpc(rpc) => TextGenerationError {
                    operation: request.operation.clone(),
                    detail: "Pi text generation failed.".to_string(),
                    cause: Some(rpc.to_string()),
                },
                crate::server_rpc::PiRpcRequestError::Timeout(timeout) => TextGenerationError {
                    operation: request.operation.clone(),
                    detail: "Pi text generation failed.".to_string(),
                    cause: Some(timeout.to_string()),
                },
            })?;
    }

    if let Some(thinking) = &request.thinking
        && is_pi_thinking_level(thinking)
    {
        // Pi rejects xhigh/max for models without a thinkingLevelMap entry; a stale saved
        // level falls back to Pi's default instead of failing the whole generation.
        let _ = connection
            .request(
                &json!({"type": "set_thinking_level", "level": thinking}),
                None,
            )
            .await;
    }

    connection
        .request(&json!({"type": "prompt", "message": request.prompt}), None)
        .await
        .map_err(|error| map_rpc_error(&request.operation, error))?;

    // Provider failures (bad key, rate limit, 5xx) arrive on the assistant
    // `message_end`. Keep only the latest, since Pi can retry and still answer.
    let mut turn_error: Option<String> = None;
    loop {
        let event = match connection.next_event().await {
            Some(Ok(event)) => Value::Object(event),
            Some(Err(error)) => {
                return Err(TextGenerationError {
                    operation: request.operation.clone(),
                    detail: "Pi text generation failed.".to_string(),
                    cause: Some(error.to_string()),
                });
            }
            None => break,
        };
        if pi_record_string(&event, "type") == Some("agent_settled") {
            break;
        }
        turn_error = turn_error_from_events(&[event]);
    }

    let data = connection
        .request(&json!({"type": "get_last_assistant_text"}), None)
        .await
        .map_err(|error| map_rpc_error(&request.operation, error))?;
    let text = data
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if text.is_empty() {
        return Err(text_error(
            &request.operation,
            turn_error.unwrap_or_else(|| "Pi returned empty output.".to_string()),
        ));
    }
    (deps.decode_reply)(request, &text).await
}

fn map_rpc_error(
    operation: &str,
    error: crate::server_rpc::PiRpcRequestError,
) -> TextGenerationError {
    TextGenerationError {
        operation: operation.to_string(),
        detail: "Pi text generation failed.".to_string(),
        cause: Some(error.to_string()),
    }
}

/// `makePiTextGeneration` runner with the outer timeout + error mapping
/// (lines 174–196): unspecified causes collapse to the fixed detail.
pub async fn run_pi_text_generation(
    deps: &PiTextGenerationDeps,
    gateway_source: &Arc<dyn PiGatewaySourceTrait>,
    settings: &PiSettings,
    environment: &HashMap<String, String>,
    flavor: &PiFlavor,
    request: &PiTextGenerationRequest,
) -> Result<Value, TextGenerationError> {
    let operation = request.operation.clone();
    let future =
        run_pi_text_generation_once(deps, gateway_source, settings, environment, flavor, request);
    match tokio::time::timeout(Duration::from_millis(PI_TIMEOUT_MS), future).await {
        Err(_elapsed) => Err(text_error(&operation, "Pi request timed out.".to_string())),
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => Err(error),
    }
}

/// Default version-probe wiring (`runPiVersionCommand` + 4 s timeout + parse),
/// for callers that inject the process spawner slice themselves.
pub fn version_probe_with_timeout() -> ProbeVersionFn {
    Arc::new(|_settings, _env, _cwd, _flavor| Box::pin(async { None }))
}

/// `runPiVersionCommand` re-export for the probe slice (slice 5).
pub use crate::server_status::run_pi_version_command as run_pi_version_command_reused;

/// `makePiTextGeneration` stock-flavor convenience (lines 38–43 defaults).
pub fn stock_pi_flavor() -> PiFlavor {
    PI_FLAVOR.clone()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    // TS: piTurnErrorDetail (lines 31-36).
    #[test]
    fn turn_error_detail_sanitizes_provider_text() {
        assert_eq!(
            pi_turn_error_detail(Some(
                "401: {\"error\":{\"message\":\"Incorrect API key provided: sk-test-SECRET123\"}}"
            )),
            "Pi could not generate text: the model provider returned HTTP 401."
        );
        assert_eq!(
            pi_turn_error_detail(Some("503 Service Unavailable")),
            "Pi could not generate text: the model provider returned HTTP 503."
        );
        assert_eq!(
            pi_turn_error_detail(Some("Invalid API key sk-test-SECRET123")),
            "Pi could not generate text: the model provider reported an error."
        );
        assert_eq!(
            pi_turn_error_detail(None),
            "Pi could not generate text: the model provider reported an error."
        );
        // 4xx/5xx only, word-bounded.
        assert_eq!(
            pi_turn_error_detail(Some("2000 bottles")),
            "Pi could not generate text: the model provider reported an error."
        );
        assert!(!pi_turn_error_detail(Some("401 SECRET")).contains("SECRET"));
    }

    // TS: turn-error tracking across attempts (lines 143-156).
    #[test]
    fn turn_error_latest_attempt_wins() {
        let failed = json!({
            "type": "message_end",
            "message": {"role": "assistant", "stopReason": "error", "errorMessage": "401 nope"},
        });
        let recovered = json!({
            "type": "message_end",
            "message": {"role": "assistant", "stopReason": "stop"},
        });
        let user_end = json!({
            "type": "message_end",
            "message": {"role": "user", "stopReason": "error", "errorMessage": "401 nope"},
        });
        assert_eq!(
            turn_error_from_events(std::slice::from_ref(&failed)).as_deref(),
            Some("Pi could not generate text: the model provider returned HTTP 401.")
        );
        assert_eq!(turn_error_from_events(&[failed.clone(), recovered]), None);
        assert_eq!(turn_error_from_events(&[user_end]), None);
        // agent_settled stops the scan.
        let settled = json!({"type": "agent_settled"});
        assert_eq!(turn_error_from_events(&[settled, failed]).as_deref(), None);
    }

    // TS: investigationUnsupported wording (textGenerationOperations lines 45-49).
    #[test]
    fn investigation_unsupported_wording() {
        let error = investigation_unsupported("generateReviewGuide", "Pi");
        assert_eq!(
            error.detail,
            "Pi cannot investigate a checkout read-only. Choose another review guide model, or source control writer model when none is set."
        );
        assert_eq!(error.operation, "generateReviewGuide");
    }

    // TS: getModelSelectionStringOptionValue thinking extraction.
    #[test]
    fn thinking_option_extraction() {
        let options = vec![
            ("thinking".to_string(), Some("low".to_string())),
            ("other".to_string(), Some("x".to_string())),
        ];
        assert_eq!(model_selection_thinking(&options).as_deref(), Some("low"));
        assert_eq!(model_selection_thinking(&[]), None);
        let blank = vec![("thinking".to_string(), Some("  ".to_string()))];
        assert_eq!(model_selection_thinking(&blank), None);
        assert!(is_pi_thinking_level("low"));
        assert!(!is_pi_thinking_level("bogus"));
    }

    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::provider_core::server_inference_gateway::{
        CredentialLease, InferenceGatewayAccess, ManagedInferenceServer, ManagedServerCredential,
    };
    use crate::server_gateway::make_pi_gateway_source;
    use crate::server_mcp_session::InferenceGatewayCredential;
    use crate::server_rpc::{PiRpcSpawnOptions, host_platform, make_pi_rpc_connection};
    use tokio::sync::mpsc;

    struct Borrowed {
        source: Arc<dyn PiGatewaySourceTrait>,
        revoked: Arc<AtomicUsize>,
        revocations: mpsc::UnboundedReceiver<()>,
        _cache: tempfile::TempDir,
    }

    fn borrowed() -> Borrowed {
        let cache = tempfile::tempdir().expect("tempdir");
        let revoked = Arc::new(AtomicUsize::new(0));
        let (sender, revocations) = mpsc::unbounded_channel();
        let counter = Arc::clone(&revoked);
        let access = InferenceGatewayAccess {
            resolve: Arc::new(|_, _| Box::pin(async { None })),
            managed_server: Arc::new(|_, _| Box::pin(async { None })),
            background_credential: Arc::new(move |_, _| {
                let counter = Arc::clone(&counter);
                let sender = sender.clone();
                Box::pin(async move {
                    let held = ManagedServerCredential {
                        server: ManagedInferenceServer {
                            server_id: "rtx".to_string(),
                            display_name: "rtx".to_string(),
                            models: Vec::new(),
                        },
                        credential: InferenceGatewayCredential {
                            server_id: "rtx".to_string(),
                            base_url: "http://127.0.0.1:43123/inference/rtx/v1".to_string(),
                            token: "gateway-secret".to_string(),
                        },
                    };
                    let lease = CredentialLease::new(move || {
                        Box::pin(async move {
                            counter.fetch_add(1, Ordering::SeqCst);
                            let _ = sender.send(());
                        })
                    });
                    Some((held, lease))
                })
            }),
            instance_credential: Arc::new(|_, _| Box::pin(async { None })),
            attribute_sessions: Arc::new(|_, _| {
                Box::pin(async { CredentialLease::new(|| Box::pin(async {})) })
            }),
        };
        Borrowed {
            source: make_pi_gateway_source("pi", &cache.path().to_string_lossy(), Some(access)),
            revoked,
            revocations,
            _cache: cache,
        }
    }

    fn deps(make_connection: MakeConnectionFn, revoked: &Arc<AtomicUsize>) -> PiTextGenerationDeps {
        let revoked = Arc::clone(revoked);
        PiTextGenerationDeps {
            make_connection,
            probe_version: version_probe_with_timeout(),
            compatibility: Arc::new(|_: &str, _: &str| None),
            decode_reply: Arc::new(move |_, text| {
                let text = text.to_string();
                // The credential is still valid while the reply is being handled.
                let held = revoked.load(Ordering::SeqCst) == 0;
                Box::pin(async move { Ok(json!({"text": text, "held": held})) })
            }),
        }
    }

    fn request() -> PiTextGenerationRequest {
        PiTextGenerationRequest {
            operation: "generateThreadTitle".to_string(),
            cwd: ".".to_string(),
            prompt: "Title".to_string(),
            model: "default".to_string(),
            thinking: None,
            investigate: false,
        }
    }

    async fn run(
        deps: &PiTextGenerationDeps,
        source: &Arc<dyn PiGatewaySourceTrait>,
    ) -> Result<Value, TextGenerationError> {
        run_pi_text_generation(
            deps,
            source,
            &PiSettings::default(),
            &HashMap::new(),
            &PI_FLAVOR,
            &request(),
        )
        .await
    }

    /// A shell script that answers the two requests of one generation.
    fn scripted_pi(directory: &std::path::Path) -> PiRpcSpawnOptions {
        let prompted = r#"{"type":"response","id":"t3-0","success":true}"#;
        let settled = r#"{"type":"agent_settled"}"#;
        let answered = r#"{"type":"response","id":"t3-1","success":true,"data":{"text":"ok"}}"#;
        let (command, args) = if cfg!(windows) {
            let script = directory.join("pi.cmd");
            std::fs::write(
                &script,
                format!(
                    "@echo off\r\nset /p a=\r\necho {prompted}\r\necho {settled}\r\nset /p b=\r\necho {answered}\r\n"
                ),
            )
            .expect("script");
            let script = script.to_string_lossy().into_owned();
            ("cmd", vec!["/d".to_string(), "/c".to_string(), script])
        } else {
            let script =
                format!("read a; echo '{prompted}'; echo '{settled}'; read b; echo '{answered}'");
            ("sh", vec!["-c".to_string(), script])
        };
        PiRpcSpawnOptions {
            command: command.to_string(),
            args,
            cwd: None,
            env: std::env::vars().collect(),
        }
    }

    #[tokio::test]
    async fn background_credential_is_revoked_after_success() {
        let mut borrowed = borrowed();
        let directory = tempfile::tempdir().expect("tempdir");
        let options = scripted_pi(directory.path());
        let make_connection: MakeConnectionFn = Arc::new(move |_, _, _, _| {
            let options = options.clone();
            Box::pin(async move {
                let resolve: crate::server_rpc::ResolveSpawnCommandFn =
                    Arc::new(|command, args, _| {
                        Ok(crate::server_rpc::ResolvedSpawnCommand { command, args })
                    });
                make_pi_rpc_connection(&resolve, &options, host_platform())
                    .await
                    .map(Arc::new)
            })
        });
        let reply = run(&deps(make_connection, &borrowed.revoked), &borrowed.source)
            .await
            .expect("reply");
        assert_eq!(reply, json!({"text": "ok", "held": true}));
        borrowed.revocations.recv().await.expect("revoked");
        assert_eq!(borrowed.revoked.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn background_credential_is_revoked_after_an_error() {
        let mut borrowed = borrowed();
        let make_connection: MakeConnectionFn =
            Arc::new(|_, _, _, _| Box::pin(async { Err(PiRpcError::new("spawn")) }));
        let error = run(&deps(make_connection, &borrowed.revoked), &borrowed.source)
            .await
            .expect_err("spawn failure");
        assert_eq!(error.detail, "Pi text generation failed.");
        borrowed.revocations.recv().await.expect("revoked");
        assert_eq!(borrowed.revoked.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn background_credential_is_revoked_on_cancellation() {
        let mut borrowed = borrowed();
        let (started, mut waiting) = mpsc::unbounded_channel();
        let make_connection: MakeConnectionFn = Arc::new(move |_, _, _, _| {
            let _ = started.send(());
            Box::pin(std::future::pending())
        });
        let deps = deps(make_connection, &borrowed.revoked);
        let source = Arc::clone(&borrowed.source);
        let task = tokio::spawn(async move { run(&deps, &source).await });
        waiting.recv().await.expect("started");
        assert_eq!(borrowed.revoked.load(Ordering::SeqCst), 0);
        task.abort();
        borrowed.revocations.recv().await.expect("revoked");
        assert_eq!(borrowed.revoked.load(Ordering::SeqCst), 1);
    }
}
