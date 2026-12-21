#![allow(dead_code)]

//! Port of `packages/source-control-core/src/server/discovery.ts` lines 344–476 (part 2 of 2).
//!
//! Declarations: `isVcsProcessSpawnError`, `isMissingExecutable`,
//! `BAD_CPU_TYPE_ERRNO`, `unavailableInstallHint`, `probeFailureHint`,
//! `failedProbeHint`, `UnknownRemoteUnanswered`, `UnknownRemoteVerdict`,
//! `refineWithSpec`, `refineUnknownRemoteProvider`. Part 1 (`mod.rs`, #2286)
//! is not merged on `origin/main` yet, so the spec/process/context types this
//! slice reads are modelled locally below with exact field names. Effects
//! become futures over injected host/process slices.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `VcsProcessSpawnError` shape (`Schema.is` checks `_tag`).
#[derive(Debug, Clone, PartialEq)]
pub struct VcsProcessSpawnError {
    pub cause_message: String,
    pub cause_errno: Option<i64>,
    pub reason_tag: String,
    pub reason_module: String,
}

pub fn is_vcs_process_spawn_error(error: &Value) -> bool {
    // Schema.is(VcsProcessSpawnError): _tag + required fields.
    error.get("_tag").and_then(Value::as_str) == Some("VcsProcessSpawnError")
        && error.get("cause").is_some()
}

pub fn is_missing_executable(error: &Value) -> bool {
    // The spawner checks cwd first, so ChildProcess NotFound identifies the executable.
    is_vcs_process_spawn_error(error)
        && error
            .get("cause")
            .and_then(|cause| cause.get("reason"))
            .and_then(|reason| reason.get("_tag"))
            .and_then(Value::as_str)
            == Some("NotFound")
        && error
            .get("cause")
            .and_then(|cause| cause.get("reason"))
            .and_then(|reason| reason.get("module"))
            .and_then(Value::as_str)
            == Some("ChildProcess")
}

// macOS's EBADARCH, which Node has no name for: the binary is built for another CPU.
pub const BAD_CPU_TYPE_ERRNO: i64 = -86;

type ResolveExecutableFn =
    Arc<dyn Fn(&str, &str, &HashMap<String, String>) -> Option<String> + Send + Sync>;

/// Host slices this file reads (`HostProcess` + `SpawnExecutableResolution`).
pub struct HostServices {
    pub platform: String,
    pub architecture: String,
    pub environment: HashMap<String, String>,
    pub resolve_executable: ResolveExecutableFn,
}

/// `unavailableInstallHint` (lines 360–380).
pub async fn unavailable_install_hint(
    host: &HostServices,
    executable: &str,
    install_hint: &str,
    cause: &Value,
) -> String {
    if host.platform != "darwin" || !is_vcs_process_spawn_error(cause) {
        return install_hint.to_string();
    }
    let errno = cause
        .get("cause")
        .and_then(|inner| inner.get("errno"))
        .and_then(Value::as_i64);
    if errno != Some(BAD_CPU_TYPE_ERRNO) {
        return install_hint.to_string();
    }
    let resolved = (host.resolve_executable)(executable, &host.platform, &host.environment);
    format!(
        "`{}` is built for another CPU architecture, so this {} machine cannot run it. Remove or replace it. {}",
        resolved.as_deref().unwrap_or(executable),
        host.architecture,
        install_hint
    )
}

/// `probeFailureHint` (lines 383–394).
pub fn probe_failure_hint(executable: &str, version_args: &[String], cause: &Value) -> String {
    let command = format!(
        "`{}`",
        std::iter::once(executable.to_string())
            .chain(version_args.iter().cloned())
            .collect::<Vec<_>>()
            .join(" ")
    );
    let outcome = if is_vcs_process_timeout_error(cause) {
        format!(
            "timed out after {}ms",
            cause.get("timeoutMs").and_then(Value::as_i64).unwrap_or(0)
        )
    } else if is_vcs_process_exit_error(cause) {
        format!(
            "exited with status {}",
            cause.get("exitCode").and_then(Value::as_i64).unwrap_or(0)
        )
    } else {
        "failed".to_string()
    };
    format!("{command} {outcome}. Check the `{executable}` that the server's PATH resolves.")
}

pub fn is_vcs_process_timeout_error(value: &Value) -> bool {
    value.get("_tag").and_then(Value::as_str) == Some("VcsProcessTimeoutError")
}

pub fn is_vcs_process_exit_error(value: &Value) -> bool {
    value.get("_tag").and_then(Value::as_str) == Some("VcsProcessExitError")
}

/// `failedProbeHint` (lines 396–409).
pub async fn failed_probe_hint(
    host: &HostServices,
    executable: &str,
    version_args: &[String],
    install_hint: &str,
    cause: &Value,
) -> String {
    let hint = unavailable_install_hint(host, executable, install_hint, cause).await;
    // A wrong-CPU hint or an absent executable keeps its advice; other failures need repair.
    if hint != install_hint || is_missing_executable(cause) {
        hint
    } else {
        probe_failure_hint(executable, version_args, cause)
    }
}

/// `UnknownRemoteUnanswered` (`Schema.TaggedError`, lines 411–414).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownRemoteUnanswered;

impl UnknownRemoteUnanswered {
    pub fn tag(&self) -> &'static str {
        "UnknownRemoteUnanswered"
    }
}

impl std::fmt::Display for UnknownRemoteUnanswered {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("UnknownRemoteUnanswered")
    }
}

impl std::error::Error for UnknownRemoteUnanswered {}

/// `SourceControlProviderInfo` (fields refinement returns).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceControlProviderInfo {
    pub kind: String,
    pub id: String,
}

/// `UnknownRemoteVerdict` (lines 416–419).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownRemoteVerdict {
    pub provider: Option<SourceControlProviderInfo>,
    pub settled: bool,
}

/// `SourceControlAuthProbeInput` (part 1, lines 23–27).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceControlAuthProbeInput {
    pub stdout: String,
    pub stderr: String,
    #[serde(rename = "exitCode")]
    pub exit_code: i64,
}

/// `SourceControlUnknownRemoteRefinementInput` (part 1, lines 29–33).
pub struct UnknownRemoteRefinementInput<'a> {
    pub cwd: &'a str,
    pub context: &'a DiscoveryContext,
    pub auth: Option<SourceControlAuthProbeInput>,
}

/// Refinement context (opaque to discovery).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiscoveryContext {
    // Provider-specific refinement inputs live in the caller's closures.
    pub repository_name_with_owner: String,
}

type RemoteRefinementArgsFn = Arc<dyn Fn(&DiscoveryContext) -> Vec<String> + Send + Sync>;
type ProbeEnvFn =
    Arc<dyn Fn(&[String], &HashMap<String, String>) -> HashMap<String, String> + Send + Sync>;
type RefineUnknownRemoteFn = Arc<
    dyn for<'a> Fn(UnknownRemoteRefinementInput<'a>) -> Option<Option<SourceControlProviderInfo>>
        + Send
        + Sync,
>;

/// A CLI discovery spec's refinement surface (subset of part 1's spec union).
pub struct CliRefinementSpec {
    pub kind: String,
    pub executable: String,
    pub auth_args: Vec<String>,
    pub remote_refinement_args: Option<RemoteRefinementArgsFn>,
    pub probe_env: Option<ProbeEnvFn>,
    pub probe_timeout_ms: Option<u64>,
    pub refine_unknown_remote: Option<RefineUnknownRemoteFn>,
}

pub fn is_cli_remote_refinement_spec(spec_has_refine: bool, spec_type: &str) -> bool {
    spec_type == "cli" && spec_has_refine
}

/// Process-run outcome (`SourceControlProcessOutput` subset).
#[derive(Debug, Clone, PartialEq)]
pub struct ProcessRunOutput {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i64,
}

pub type ProcessRunFn = Arc<
    dyn Fn(
            String,
            Vec<String>,
            String,
            Option<HashMap<String, String>>,
            bool,
            u64,
            usize,
        ) -> Pin<Box<dyn Future<Output = Result<ProcessRunOutput, Value>> + Send>>
        + Send
        + Sync,
>;

pub const DEFAULT_PROBE_TIMEOUT_MS: u64 = 5_000;
pub const REMOTE_REFINEMENT_MAX_BYTES: usize = 8_000;

pub fn probe_timeout_ms(spec_timeout_ms: Option<u64>) -> u64 {
    spec_timeout_ms.unwrap_or(DEFAULT_PROBE_TIMEOUT_MS)
}

/// `refineWithSpec` (lines 421–456) for CLI specs; managed-cli specs delegate directly.
pub async fn refine_with_spec_cli(
    spec: &CliRefinementSpec,
    process_run: &ProcessRunFn,
    cwd: &str,
    context: &DiscoveryContext,
    environment: &HashMap<String, String>,
) -> Result<Option<SourceControlProviderInfo>, RefineError> {
    let Some(refine) = spec.refine_unknown_remote.as_ref() else {
        return Ok(None);
    };
    let args = spec
        .remote_refinement_args
        .as_ref()
        .map(|make_args| make_args(context))
        .unwrap_or_else(|| spec.auth_args.clone());
    let probe_env = spec
        .probe_env
        .as_ref()
        .map(|make_env| make_env(&args, environment));
    let auth_result = process_run(
        "source-control.discovery.refine-unknown-remote".to_string(),
        args,
        cwd.to_string(),
        probe_env,
        true,
        probe_timeout_ms(spec.probe_timeout_ms),
        REMOTE_REFINEMENT_MAX_BYTES,
    )
    .await;
    let auth = match auth_result {
        Err(cause) if is_missing_executable(&cause) => None,
        Err(cause) => return Err(RefineError::Cause(cause)),
        Ok(output) => Some(SourceControlAuthProbeInput {
            stdout: output.stdout,
            stderr: output.stderr,
            exit_code: output.exit_code,
        }),
    };
    match refine(UnknownRemoteRefinementInput { cwd, context, auth }) {
        None => Err(RefineError::Unanswered(UnknownRemoteUnanswered)),
        Some(provider) => Ok(provider),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum RefineError {
    Unanswered(UnknownRemoteUnanswered),
    Cause(Value),
}

impl std::fmt::Display for RefineError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unanswered(_) => formatter.write_str("UnknownRemoteUnanswered"),
            Self::Cause(cause) => formatter.write_str(&cause.to_string()),
        }
    }
}

impl std::error::Error for RefineError {}

/// `refineUnknownRemoteProvider` (lines 458–476): first claimed provider wins; settled=false when any spec failed.
pub async fn refine_unknown_remote_provider<F, Fut>(
    specs: &[CliRefinementSpec],
    mut refine_one: F,
) -> UnknownRemoteVerdict
where
    F: FnMut(&CliRefinementSpec) -> Fut,
    Fut: Future<Output = Result<Option<SourceControlProviderInfo>, RefineError>>,
{
    let mut results: Vec<Result<Option<SourceControlProviderInfo>, RefineError>> = Vec::new();
    for spec in specs {
        results.push(refine_one(spec).await);
    }
    // An earlier integration that could not answer might have claimed this host.
    let mut settled = true;
    for result in &results {
        match result {
            Err(_) => settled = false,
            Ok(Some(provider)) => {
                return UnknownRemoteVerdict {
                    provider: Some(provider.clone()),
                    settled,
                };
            }
            Ok(None) => {}
        }
    }
    UnknownRemoteVerdict {
        provider: None,
        settled,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn spawn_error(errno: i64) -> Value {
        serde_json::json!({
            "_tag": "VcsProcessSpawnError",
            "cause": {
                "errno": errno,
                "reason": { "_tag": "NotFound", "module": "ChildProcess" },
            },
        })
    }

    fn host(platform: &str, architecture: &str) -> HostServices {
        HostServices {
            platform: platform.to_string(),
            architecture: architecture.to_string(),
            environment: HashMap::new(),
            resolve_executable: Arc::new(|command, _, _| Some(format!("/resolved/{command}"))),
        }
    }

    // TS branches (no TS test exists): missing-executable, wrong-CPU hints, probe failures
    #[test]
    fn missing_executable_detection_matches_spawn_shape() {
        assert!(is_missing_executable(&spawn_error(-2)));
        assert!(is_vcs_process_spawn_error(&spawn_error(-2)));
        let other_module = serde_json::json!({
            "_tag": "VcsProcessSpawnError",
            "cause": { "reason": { "_tag": "NotFound", "module": "FileSystem" } },
        });
        assert!(!is_missing_executable(&other_module));
        let timeout = serde_json::json!({ "_tag": "VcsProcessTimeoutError", "timeoutMs": 5000 });
        assert!(is_vcs_process_timeout_error(&timeout));
        assert!(!is_missing_executable(&timeout));
        let exit = serde_json::json!({ "_tag": "VcsProcessExitError", "exitCode": 1 });
        assert!(is_vcs_process_exit_error(&exit));
    }

    #[tokio::test]
    async fn unavailable_hint_rewrites_wrong_cpu_on_darwin() {
        let wrong_cpu = spawn_error(BAD_CPU_TYPE_ERRNO);
        let hint =
            unavailable_install_hint(&host("darwin", "arm64"), "gh", "Install gh.", &wrong_cpu)
                .await;
        assert_eq!(
            hint,
            "`/resolved/gh` is built for another CPU architecture, so this arm64 machine cannot run it. Remove or replace it. Install gh."
        );
        // Non-darwin or non-EBADARCH keeps the install hint.
        assert_eq!(
            unavailable_install_hint(&host("linux", "x64"), "gh", "Install gh.", &wrong_cpu).await,
            "Install gh."
        );
        assert_eq!(
            unavailable_install_hint(
                &host("darwin", "arm64"),
                "gh",
                "Install gh.",
                &spawn_error(-2)
            )
            .await,
            "Install gh."
        );
        assert_eq!(BAD_CPU_TYPE_ERRNO, -86);
    }

    #[tokio::test]
    async fn failed_probe_hint_prefers_repair_advice_unless_missing() {
        let h = host("linux", "x64");
        let timeout = serde_json::json!({ "_tag": "VcsProcessTimeoutError", "timeoutMs": 5000 });
        assert_eq!(
            failed_probe_hint(
                &h,
                "gh",
                &["--version".to_string()],
                "Install gh.",
                &timeout
            )
            .await,
            "`gh --version` timed out after 5000ms. Check the `gh` that the server's PATH resolves."
        );
        let exit = serde_json::json!({ "_tag": "VcsProcessExitError", "exitCode": 2 });
        assert_eq!(
            failed_probe_hint(&h, "gh", &["--version".to_string()], "Install gh.", &exit).await,
            "`gh --version` exited with status 2. Check the `gh` that the server's PATH resolves."
        );
        // Missing executable keeps the install hint.
        assert_eq!(
            failed_probe_hint(
                &h,
                "gh",
                &["--version".to_string()],
                "Install gh.",
                &spawn_error(-2)
            )
            .await,
            "Install gh."
        );
        assert_eq!(
            probe_failure_hint("gh", &["--version".to_string()], &serde_json::json!({})),
            "`gh --version` failed. Check the `gh` that the server's PATH resolves."
        );
    }

    #[tokio::test]
    async fn refine_with_spec_maps_unanswered_and_missing_executable() {
        let spec = CliRefinementSpec {
            kind: "github".to_string(),
            executable: "gh".to_string(),
            auth_args: vec!["auth".to_string(), "status".to_string()],
            remote_refinement_args: None,
            probe_env: None,
            probe_timeout_ms: None,
            refine_unknown_remote: Some(Arc::new(|input| {
                if input.auth.is_some() {
                    // Auth ran: the CLI could not answer for this remote.
                    None
                } else {
                    // Missing executable: swallowed to Ok(None) by the caller path below.
                    Some(None)
                }
            })),
        };
        let context = DiscoveryContext::default();
        let env: HashMap<String, String> = HashMap::new();

        // Auth runs and cannot answer -> Unanswered.
        let process: ProcessRunFn = Arc::new(
            |operation, args, cwd, env, allow_non_zero, timeout_ms, max_bytes| {
                assert_eq!(operation, "source-control.discovery.refine-unknown-remote");
                assert_eq!(args, ["auth", "status"]);
                assert_eq!(cwd, "/ws");
                assert_eq!(env, None);
                assert!(allow_non_zero);
                assert_eq!(timeout_ms, DEFAULT_PROBE_TIMEOUT_MS);
                assert_eq!(max_bytes, REMOTE_REFINEMENT_MAX_BYTES);
                Box::pin(async {
                    Ok(ProcessRunOutput {
                        stdout: "signed in".to_string(),
                        stderr: String::new(),
                        exit_code: 0,
                    })
                })
            },
        );
        let error = refine_with_spec_cli(&spec, &process, "/ws", &context, &env)
            .await
            .expect_err("unanswered");
        assert!(matches!(error, RefineError::Unanswered(_)));

        // Missing executable is swallowed (auth = None) and the refinement decides.
        let missing_process: ProcessRunFn =
            Arc::new(|_, _, _, _, _, _, _| Box::pin(async move { Err(spawn_error(-2)) }));
        let refined = refine_with_spec_cli(&spec, &missing_process, "/ws", &context, &env)
            .await
            .expect("swallowed");
        assert_eq!(refined, None);
    }

    #[tokio::test]
    async fn refine_unknown_remote_provider_settled_semantics() {
        let claimed = SourceControlProviderInfo {
            kind: "github".to_string(),
            id: "github-1".to_string(),
        };
        let specs = vec![
            CliRefinementSpec {
                kind: "a".to_string(),
                executable: "a".to_string(),
                auth_args: Vec::new(),
                remote_refinement_args: None,
                probe_env: None,
                probe_timeout_ms: None,
                refine_unknown_remote: None,
            },
            CliRefinementSpec {
                kind: "b".to_string(),
                executable: "b".to_string(),
                auth_args: Vec::new(),
                remote_refinement_args: None,
                probe_env: None,
                probe_timeout_ms: None,
                refine_unknown_remote: None,
            },
        ];
        // First fails (unsettled), second claims -> settled stays false.
        let verdict = refine_unknown_remote_provider(&specs, |spec| {
            let claimed = claimed.clone();
            let kind = spec.kind.clone();
            async move {
                if kind == "a" {
                    Err(RefineError::Unanswered(UnknownRemoteUnanswered))
                } else {
                    Ok(Some(claimed))
                }
            }
        })
        .await;
        assert_eq!(
            verdict
                .provider
                .as_ref()
                .map(|provider| provider.id.as_str()),
            Some("github-1")
        );
        assert!(!verdict.settled);

        // All answer null -> settled null verdict.
        let verdict = refine_unknown_remote_provider(&specs, |_| async { Ok(None) }).await;
        assert_eq!(verdict.provider, None);
        assert!(verdict.settled);
        assert_eq!(UnknownRemoteUnanswered.tag(), "UnknownRemoteUnanswered");
        assert!(is_cli_remote_refinement_spec(true, "cli"));
        assert!(!is_cli_remote_refinement_spec(false, "cli"));
        assert!(!is_cli_remote_refinement_spec(true, "api"));
    }
}
