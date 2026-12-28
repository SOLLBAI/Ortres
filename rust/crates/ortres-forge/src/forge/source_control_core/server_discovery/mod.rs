//! Port of `packages/source-control-core/src/server/discovery.ts` lines 1-343 (part 1 of 2):
//! the discovery specs, the auth probe helpers and `probeSourceControlProvider`.
//!
//! `SourceControlProviderAuth` and `SourceControlProviderDiscoveryItem` of
//! `packages/contracts/src/sourceControl.ts` are not in `ortres-types`, so they are defined here.
#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use futures::future::BoxFuture;
use ortres_shared::js_text::js_trim;
use regex::Regex;
use serde::{Serialize, Serializer};
use serde_json::Value;

use crate::server_source_control_host::{SourceControlProcessInput, SourceControlProcessOutput};
use crate::server_source_control_provider::{
    SourceControlProviderContext, SourceControlProviderInfo,
};
use crate::vcs_process;

pub mod is_vcs_process_spawn_error;

use is_vcs_process_spawn_error::{HostServices, failed_probe_hint};

/// `SourceControlHost.process.run`.
pub type ProcessRun = Arc<
    dyn Fn(
            SourceControlProcessInput,
        ) -> BoxFuture<'static, Result<SourceControlProcessOutput, Value>>
        + Send
        + Sync,
>;

/// `Schema.Option` on the wire.
fn effect_option<S: Serializer>(value: &Option<String>, serializer: S) -> Result<S::Ok, S::Error> {
    match value {
        Some(value) => serde_json::json!({ "_tag": "Some", "value": value }),
        None => serde_json::json!({ "_tag": "None" }),
    }
    .serialize(serializer)
}

/// `SourceControlProviderAuthStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceControlProviderAuthStatus {
    Authenticated,
    Unauthenticated,
    Unknown,
}

/// One login of `SourceControlProviderAuth.accounts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceControlProviderAccount {
    pub host: String,
    pub account: String,
    pub active: bool,
    pub authenticated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub environment_variable: Option<String>,
}

/// `SourceControlProviderAuth`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceControlProviderAuth {
    pub status: SourceControlProviderAuthStatus,
    #[serde(serialize_with = "effect_option")]
    pub account: Option<String>,
    #[serde(serialize_with = "effect_option")]
    pub host: Option<String>,
    #[serde(serialize_with = "effect_option")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accounts: Option<Vec<SourceControlProviderAccount>>,
}

/// `SourceControlProviderDiscoveryItem`. `status` is `"available"` or `"missing"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceControlProviderDiscoveryItem {
    pub kind: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub executable: Option<String>,
    pub status: &'static str,
    #[serde(serialize_with = "effect_option")]
    pub version: Option<String>,
    pub install_hint: String,
    #[serde(serialize_with = "effect_option")]
    pub detail: Option<String>,
    pub auth: SourceControlProviderAuth,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_sign_in: Option<bool>,
}

/// `SourceControlAuthProbeInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct SourceControlAuthProbeInput {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: Value,
}

impl From<SourceControlProcessOutput> for SourceControlAuthProbeInput {
    fn from(output: SourceControlProcessOutput) -> Self {
        Self {
            stdout: output.stdout,
            stderr: output.stderr,
            exit_code: output.exit_code,
        }
    }
}

/// `SourceControlUnknownRemoteRefinementInput`.
pub struct SourceControlUnknownRemoteRefinementInput<'a> {
    pub cwd: &'a str,
    pub context: &'a SourceControlProviderContext,
    pub auth: SourceControlAuthProbeInput,
}

pub type ParseAuth =
    Arc<dyn Fn(&SourceControlAuthProbeInput) -> SourceControlProviderAuth + Send + Sync>;
pub type AuthRetryArgs = Arc<dyn Fn(&HashMap<String, String>) -> Vec<Vec<String>> + Send + Sync>;
pub type ProbeEnv =
    Arc<dyn Fn(&[String], &HashMap<String, String>) -> HashMap<String, String> + Send + Sync>;
pub type RemoteRefinementArgs =
    Arc<dyn Fn(&SourceControlProviderContext) -> Vec<String> + Send + Sync>;
/// `Some(None)` when the CLI holds nothing for the remote; `None` when its output cannot say.
pub type RefineUnknownRemote = Arc<
    dyn for<'a> Fn(
            SourceControlUnknownRemoteRefinementInput<'a>,
        ) -> Option<Option<SourceControlProviderInfo>>
        + Send
        + Sync,
>;

/// `SourceControlCliDiscoverySpec`.
#[derive(Clone)]
pub struct SourceControlCliDiscoverySpec {
    pub kind: String,
    pub label: String,
    pub install_hint: String,
    pub executable: String,
    pub version_args: Vec<String>,
    pub auth_args: Vec<String>,
    /// Asked in order while the answer is signed out; one counts only when it finds a sign-in.
    pub auth_retry_args: Option<AuthRetryArgs>,
    /// Environment overrides for one auth or remote probe.
    pub probe_env: Option<ProbeEnv>,
    pub remote_refinement_args: Option<RemoteRefinementArgs>,
    pub probe_timeout_ms: Option<u64>,
    pub parse_auth: ParseAuth,
    pub refine_unknown_remote: Option<RefineUnknownRemote>,
}

/// `SourceControlApiDiscoverySpec`.
#[derive(Clone)]
pub struct SourceControlApiDiscoverySpec {
    pub kind: String,
    pub label: String,
    pub install_hint: String,
    pub probe_auth: Arc<dyn Fn() -> BoxFuture<'static, SourceControlProviderAuth> + Send + Sync>,
}

pub type ManagedProbe =
    Arc<dyn Fn(String) -> BoxFuture<'static, SourceControlProviderDiscoveryItem> + Send + Sync>;
/// `Ok(None)` includes missing CLIs. An error means unknown and must not be cached.
pub type ManagedRefine = Arc<
    dyn Fn(
            String,
            SourceControlProviderContext,
        ) -> BoxFuture<'static, Result<Option<SourceControlProviderInfo>, Value>>
        + Send
        + Sync,
>;

/// `SourceControlManagedCliDiscoverySpec`.
#[derive(Clone)]
pub struct SourceControlManagedCliDiscoverySpec {
    pub kind: String,
    pub label: String,
    pub install_hint: String,
    pub probe: ManagedProbe,
    pub refine_unknown_remote: ManagedRefine,
}

/// `SourceControlProviderDiscoverySpec`.
#[derive(Clone)]
pub enum SourceControlProviderDiscoverySpec {
    Cli(SourceControlCliDiscoverySpec),
    ManagedCli(SourceControlManagedCliDiscoverySpec),
    Api(SourceControlApiDiscoverySpec),
}

pub const DEFAULT_PROBE_TIMEOUT_MS: u64 = 5_000;
/// An API host that stalls must not hold the whole discovery answer behind it.
pub const API_PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const PROBE_MAX_OUTPUT_BYTES: usize = 8_000;

pub fn probe_timeout_ms(spec: &SourceControlCliDiscoverySpec) -> u64 {
    spec.probe_timeout_ms.unwrap_or(DEFAULT_PROBE_TIMEOUT_MS)
}

/// `/\r?\n/`.
fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
}

/// The pattern of Node's `util.stripVTControlCharacters`.
static VT_SEQUENCE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"[\x1b\x{9b}][\[\]()#;?]*(?:(?:(?:(?:;[-a-zA-Z0-9/#&.:=?%@~_]+)*|[a-zA-Z0-9]+(?:;[-a-zA-Z0-9/#&.:=?%@~_]*)*)?\x07)|(?:(?:[0-9]{1,4}(?:;[0-9]{0,4})*)?[0-9A-PR-TZcf-ntqry=><~]))")
        .ok()
});

pub fn first_non_empty_line(text: &str) -> Option<String> {
    let stripped = match VT_SEQUENCE.as_ref() {
        Some(sequence) => sequence.replace_all(text, ""),
        None => text.into(),
    };
    lines(&stripped)
        .map(js_trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
}

pub fn detail_from_cause(cause: &Value) -> Option<String> {
    // A process error on the wire leaves out the message its class makes.
    let made = cause
        .get("_tag")
        .and_then(Value::as_str)
        .and_then(|tag| vcs_process::error_message(tag, cause));
    let message = cause.get("message").and_then(Value::as_str);
    non_empty(message.or(made.as_deref()))
}

fn non_empty(value: Option<&str>) -> Option<String> {
    let trimmed = js_trim(value?);
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// The input of `providerAuth`.
#[derive(Debug, Clone, Copy)]
pub struct ProviderAuthInput<'a> {
    pub status: SourceControlProviderAuthStatus,
    pub account: Option<&'a str>,
    pub host: Option<&'a str>,
    pub detail: Option<&'a str>,
    pub avatar_url: Option<&'a str>,
}

impl ProviderAuthInput<'_> {
    pub fn new(status: SourceControlProviderAuthStatus) -> Self {
        Self {
            status,
            account: None,
            host: None,
            detail: None,
            avatar_url: None,
        }
    }
}

pub fn provider_auth(input: ProviderAuthInput<'_>) -> SourceControlProviderAuth {
    SourceControlProviderAuth {
        status: input.status,
        account: non_empty(input.account),
        host: non_empty(input.host),
        detail: non_empty(input.detail),
        avatar_url: non_empty(input.avatar_url),
        accounts: None,
    }
}

fn unknown_auth(detail: Option<&str>) -> SourceControlProviderAuth {
    provider_auth(ProviderAuthInput {
        detail,
        ..ProviderAuthInput::new(SourceControlProviderAuthStatus::Unknown)
    })
}

pub fn combined_auth_output(input: &SourceControlAuthProbeInput) -> String {
    [&input.stdout, &input.stderr]
        .into_iter()
        .filter(|entry| !js_trim(entry).is_empty())
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join("\n")
}

static TOKEN_LINE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)^[-\s]*token(?:\s+scopes?)?:").ok());
static HOST_PREFIX: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"(?i)^[^a-z0-9]+").ok());
static HOST_LINE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)^[a-z0-9][a-z0-9.-]*(?::[0-9]+)?$").ok());

fn sanitized_auth_lines(text: &str) -> impl Iterator<Item = &str> {
    lines(text).map(js_trim).filter(|line| {
        !line.is_empty() && !TOKEN_LINE.as_ref().is_none_or(|token| token.is_match(line))
    })
}

pub fn first_safe_auth_line(text: &str) -> Option<String> {
    sanitized_auth_lines(text).next().map(str::to_owned)
}

pub fn parse_cli_host(text: &str) -> Option<String> {
    let (prefix, host) = (HOST_PREFIX.as_ref()?, HOST_LINE.as_ref()?);
    sanitized_auth_lines(text)
        .map(|line| prefix.replace(line, ""))
        .find(|line| host.is_match(line))
        .map(|line| line.into_owned())
}

pub fn match_first(text: &str, patterns: &[&Regex]) -> Option<String> {
    patterns.iter().find_map(|pattern| {
        let captures = pattern.captures(text)?;
        non_empty(captures.get(1).map(|group| group.as_str()))
    })
}

pub fn is_cli_remote_refinement_spec(spec: &SourceControlProviderDiscoverySpec) -> bool {
    matches!(
        spec,
        SourceControlProviderDiscoverySpec::Cli(spec) if spec.refine_unknown_remote.is_some()
    )
}

/// Checked before a probe spawns, so a CLI that is not installed records no failed process span.
pub fn is_executable_on_path(host: &HostServices, executable: &str) -> bool {
    (host.resolve_executable)(executable, &host.platform, &host.environment).is_some()
}

/// One run of a CLI spec's executable.
pub fn spec_process_input(
    operation: &str,
    spec: &SourceControlCliDiscoverySpec,
    args: &[String],
    cwd: &str,
) -> SourceControlProcessInput {
    SourceControlProcessInput {
        operation: operation.to_owned(),
        command: spec.executable.clone(),
        args: args.to_vec(),
        cwd: cwd.to_owned(),
        spawn_cwd: None,
        stdin: None,
        on_stdout_chunk: None,
        env: None,
        allow_non_zero_exit: None,
        timeout_ms: Some(probe_timeout_ms(spec)),
        max_output_bytes: Some(PROBE_MAX_OUTPUT_BYTES),
        output_mode: None,
        append_truncation_marker: Some(true),
        classify_failure: None,
        concurrency: None,
        not_found_detail: None,
    }
}

/// The auth and remote probes: any exit code, with the spec's environment overrides.
pub fn auth_process_input(
    operation: &str,
    spec: &SourceControlCliDiscoverySpec,
    args: &[String],
    cwd: &str,
    environment: &HashMap<String, String>,
) -> SourceControlProcessInput {
    SourceControlProcessInput {
        env: spec.probe_env.as_ref().map(|probe_env| {
            probe_env(args, environment)
                .into_iter()
                .map(|(name, value)| (name, Some(value)))
                .collect()
        }),
        allow_non_zero_exit: Some(true),
        ..spec_process_input(operation, spec, args, cwd)
    }
}

async fn run_auth(
    spec: &SourceControlCliDiscoverySpec,
    process: &ProcessRun,
    host: &HostServices,
    cwd: &str,
    args: &[String],
) -> SourceControlProviderAuth {
    let input = auth_process_input(
        "source-control.discovery.auth",
        spec,
        args,
        cwd,
        &host.environment,
    );
    match process(input).await {
        Ok(output) => (spec.parse_auth)(&output.into()),
        Err(cause) => unknown_auth(detail_from_cause(&cause).as_deref()),
    }
}

async fn probe_auth(
    spec: &SourceControlCliDiscoverySpec,
    process: &ProcessRun,
    host: &HostServices,
    cwd: &str,
) -> SourceControlProviderAuth {
    let first = run_auth(spec, process, host, cwd, &spec.auth_args).await;
    if first.status != SourceControlProviderAuthStatus::Unauthenticated {
        return first;
    }
    let retries = spec
        .auth_retry_args
        .as_ref()
        .map(|retry| retry(&host.environment))
        .unwrap_or_default();
    for args in retries {
        let retry = run_auth(spec, process, host, cwd, &args).await;
        if retry.status == SourceControlProviderAuthStatus::Authenticated {
            return retry;
        }
    }
    first
}

async fn probe_cli_spec(
    spec: &SourceControlCliDiscoverySpec,
    process: &ProcessRun,
    host: &HostServices,
    cwd: &str,
) -> SourceControlProviderDiscoveryItem {
    let item = |status, version, install_hint, detail, auth| SourceControlProviderDiscoveryItem {
        kind: spec.kind.clone(),
        label: spec.label.clone(),
        executable: Some(spec.executable.clone()),
        status,
        version,
        install_hint,
        detail,
        auth,
        app_sign_in: None,
    };
    // A CLI that is not installed is never spawned, and auth waits until the version probe answers.
    if !is_executable_on_path(host, &spec.executable) {
        let hint = spec.install_hint.clone();
        let auth = unknown_auth(Some(&hint));
        return item("missing", None, hint, None, auth);
    }
    let input = spec_process_input(
        "source-control.discovery.probe",
        spec,
        &spec.version_args,
        cwd,
    );
    match process(input).await {
        Ok(output) => {
            let version = first_non_empty_line(&output.stdout)
                .or_else(|| first_non_empty_line(&output.stderr));
            let auth = probe_auth(spec, process, host, cwd).await;
            item("available", version, spec.install_hint.clone(), None, auth)
        }
        Err(cause) => {
            let hint = failed_probe_hint(
                host,
                &spec.executable,
                &spec.version_args,
                &spec.install_hint,
                &cause,
            )
            .await;
            let auth = unknown_auth(Some(&hint));
            item("missing", None, hint, detail_from_cause(&cause), auth)
        }
    }
}

pub async fn probe_source_control_provider(
    spec: &SourceControlProviderDiscoverySpec,
    process: &ProcessRun,
    host: &HostServices,
    cwd: &str,
) -> SourceControlProviderDiscoveryItem {
    match spec {
        SourceControlProviderDiscoverySpec::ManagedCli(spec) => (spec.probe)(cwd.to_owned()).await,
        SourceControlProviderDiscoverySpec::Api(spec) => {
            let auth = tokio::time::timeout(API_PROBE_TIMEOUT, (spec.probe_auth)())
                .await
                .unwrap_or_else(|_| {
                    unknown_auth(Some(
                        "The hosting service did not answer in time. Refresh to try again.",
                    ))
                });
            SourceControlProviderDiscoveryItem {
                kind: spec.kind.clone(),
                label: spec.label.clone(),
                executable: None,
                status: "available",
                version: None,
                install_hint: spec.install_hint.clone(),
                detail: None,
                auth,
                app_sign_in: None,
            }
        }
        SourceControlProviderDiscoverySpec::Cli(spec) => {
            probe_cli_spec(spec, process, host, cwd).await
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn spec() -> SourceControlCliDiscoverySpec {
        SourceControlCliDiscoverySpec {
            kind: "github".to_owned(),
            label: "GitHub".to_owned(),
            install_hint: "Install gh.".to_owned(),
            executable: "gh".to_owned(),
            version_args: vec!["--version".to_owned()],
            auth_args: vec!["auth".to_owned()],
            auth_retry_args: Some(Arc::new(|_| vec![vec!["retry".to_owned()]])),
            probe_env: None,
            remote_refinement_args: None,
            probe_timeout_ms: None,
            parse_auth: Arc::new(|input| {
                provider_auth(ProviderAuthInput {
                    account: Some(&input.stdout),
                    ..ProviderAuthInput::new(if input.stdout.is_empty() {
                        SourceControlProviderAuthStatus::Unauthenticated
                    } else {
                        SourceControlProviderAuthStatus::Authenticated
                    })
                })
            }),
            refine_unknown_remote: None,
        }
    }

    fn host(installed: bool) -> HostServices {
        HostServices {
            platform: "linux".to_owned(),
            architecture: "x64".to_owned(),
            environment: HashMap::new(),
            resolve_executable: Arc::new(move |command, _, _| {
                installed.then(|| command.to_owned())
            }),
        }
    }

    fn process() -> ProcessRun {
        Arc::new(|input| {
            let stdout = match input.args[0].as_str() {
                "--version" => "\u{1b}[1mgh 2.0\u{1b}[0m\nmore",
                "retry" => "octocat",
                _ => "",
            };
            Box::pin(async move {
                Ok(SourceControlProcessOutput {
                    exit_code: json!(0),
                    stdout: stdout.to_owned(),
                    stderr: String::new(),
                    stdout_truncated: false,
                    stderr_truncated: false,
                    stdout_invalid_utf8: None,
                    stderr_invalid_utf8: None,
                })
            })
        })
    }

    #[tokio::test]
    async fn probes_the_version_then_retries_a_signed_out_answer() {
        let spec = SourceControlProviderDiscoverySpec::Cli(spec());
        let item = probe_source_control_provider(&spec, &process(), &host(true), "/w").await;
        assert_eq!(item.status, "available");
        assert_eq!(item.version.as_deref(), Some("gh 2.0"));
        assert_eq!(item.auth.account.as_deref(), Some("octocat"));
    }

    #[tokio::test]
    async fn never_spawns_a_cli_that_is_not_installed() {
        let spec = SourceControlProviderDiscoverySpec::Cli(spec());
        let process: ProcessRun = Arc::new(|_| panic!("must not spawn"));
        let item = probe_source_control_provider(&spec, &process, &host(false), "/w").await;
        assert_eq!(item.status, "missing");
        assert_eq!(item.auth.detail.as_deref(), Some("Install gh."));
    }

    #[test]
    fn reads_auth_output_without_token_lines() {
        let text = "  - Token: abc\n✓ github.com\nrest";
        assert_eq!(first_safe_auth_line(text).as_deref(), Some("✓ github.com"));
        assert_eq!(parse_cli_host(text).as_deref(), Some("github.com"));
        let pattern = Regex::new("as (\\S+)").unwrap();
        assert_eq!(
            match_first("Logged in as me", &[&pattern]).as_deref(),
            Some("me")
        );
        assert_eq!(
            serde_json::to_value(unknown_auth(Some("  x "))).unwrap(),
            json!({
                "status": "unknown", "account": { "_tag": "None" }, "host": { "_tag": "None" },
                "detail": { "_tag": "Some", "value": "x" },
            })
        );
    }
}
