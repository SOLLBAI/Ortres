#![allow(dead_code)]

//! Port of `packages/source-control-core/src/server/discovery.ts` lines 344–476 (part 2 of 2).
//!
//! Declarations: `isVcsProcessSpawnError`, `isMissingExecutable`,
//! `BAD_CPU_TYPE_ERRNO`, `unavailableInstallHint`, `probeFailureHint`,
//! `failedProbeHint`, `UnknownRemoteUnanswered`, `UnknownRemoteVerdict`,
//! `refineWithSpec`, `refineUnknownRemoteProvider`.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::Value;

use super::{ProcessRun, SourceControlProviderDiscoverySpec, auth_process_input};
use crate::server_source_control_provider::{
    SourceControlProviderContext, SourceControlProviderInfo,
};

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

impl HostServices {
    /// The server process's own platform, environment and `SpawnExecutableResolution`.
    pub fn process() -> Self {
        Self {
            platform: ortres_shared::host_process::platform().to_owned(),
            architecture: ortres_shared::host_process::architecture().to_owned(),
            environment: ortres_shared::host_process::environment()
                .into_iter()
                .filter_map(|(name, value)| value.map(|value| (name, value)))
                .collect(),
            // Some callers keep this for good, and Node can repair `PATH` at any time.
            resolve_executable: Arc::new(|command, platform, environment| {
                let environment =
                    ortres_shared::host_process::repaired_environment().merged(environment.clone());
                ortres_shared::shell::resolve_spawn_executable_with_node(
                    command,
                    platform,
                    &environment,
                )
            }),
        }
    }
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

/// `UnknownRemoteVerdict` (lines 416–419).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownRemoteVerdict {
    pub provider: Option<SourceControlProviderInfo>,
    pub settled: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum RefineError {
    Unanswered(UnknownRemoteUnanswered),
    Cause(Value),
}

impl std::fmt::Display for RefineError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unanswered(error) => error.fmt(formatter),
            Self::Cause(cause) => formatter.write_str(&cause.to_string()),
        }
    }
}

impl std::error::Error for RefineError {}

/// `refineWithSpec` (lines 421–456).
pub async fn refine_with_spec(
    spec: &SourceControlProviderDiscoverySpec,
    process: &ProcessRun,
    environment: &HashMap<String, String>,
    cwd: &str,
    context: &SourceControlProviderContext,
) -> Result<Option<SourceControlProviderInfo>, RefineError> {
    let spec = match spec {
        SourceControlProviderDiscoverySpec::ManagedCli(spec) => {
            return (spec.refine_unknown_remote)(cwd.to_owned(), context.clone())
                .await
                .map_err(RefineError::Cause);
        }
        SourceControlProviderDiscoverySpec::Cli(spec) => spec,
        SourceControlProviderDiscoverySpec::Api(_) => return Ok(None),
    };
    let Some(refine) = spec.refine_unknown_remote.as_ref() else {
        return Ok(None);
    };
    let args = spec
        .remote_refinement_args
        .as_ref()
        .map_or_else(|| spec.auth_args.clone(), |make| make(context));
    let input = auth_process_input(
        "source-control.discovery.refine-unknown-remote",
        spec,
        &args,
        cwd,
        environment,
    );
    let auth = match process(input).await {
        Ok(output) => output.into(),
        Err(cause) if is_missing_executable(&cause) => return Ok(None),
        Err(cause) => return Err(RefineError::Cause(cause)),
    };
    refine(super::SourceControlUnknownRemoteRefinementInput { cwd, context, auth })
        .ok_or(RefineError::Unanswered(UnknownRemoteUnanswered))
}

/// `refineUnknownRemoteProvider` (lines 458–476).
pub async fn refine_unknown_remote_provider(
    specs: &[SourceControlProviderDiscoverySpec],
    process: &ProcessRun,
    environment: &HashMap<String, String>,
    cwd: &str,
    context: &SourceControlProviderContext,
) -> UnknownRemoteVerdict {
    let mut results = Vec::with_capacity(specs.len());
    for spec in specs {
        results.push(refine_with_spec(spec, process, environment, cwd, context).await);
    }
    verdict(results)
}

/// An earlier integration that could not answer might have claimed this host.
fn verdict(
    results: Vec<Result<Option<SourceControlProviderInfo>, RefineError>>,
) -> UnknownRemoteVerdict {
    let mut settled = true;
    for result in results {
        match result {
            Err(_) => settled = false,
            Ok(Some(provider)) => {
                return UnknownRemoteVerdict {
                    provider: Some(provider),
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

    #[test]
    fn a_verdict_is_unsettled_after_a_failed_integration() {
        let claimed = SourceControlProviderInfo {
            kind: "github".to_string(),
            name: "GitHub".to_string(),
            base_url: "https://github.com".to_string(),
        };
        let failed = Err(RefineError::Unanswered(UnknownRemoteUnanswered));
        let result = verdict(vec![failed, Ok(Some(claimed.clone()))]);
        assert_eq!(result.provider, Some(claimed));
        assert!(!result.settled);
        let none = verdict(vec![Ok(None)]);
        assert_eq!(none.provider, None);
        assert!(none.settled);
        assert_eq!(UnknownRemoteUnanswered.tag(), "UnknownRemoteUnanswered");
    }
}
