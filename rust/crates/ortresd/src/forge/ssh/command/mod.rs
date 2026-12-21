#![allow(dead_code)]

//! Port of `packages/ssh/src/command.ts` (482 lines).
//!
//! Declarations: `DEFAULT_SSH_COMMAND_TIMEOUT_MS`,
//! `MAX_SSH_ERROR_OUTPUT_LENGTH`, `sshCommandForPlatform`,
//! `resolveSshCommand`, `encoder`, `SshCommandResult`,
//! `RunSshCommandOptions`, `parseSshConfigOutput`, `values`, `trimmed`,
//! `parseSshResolveOutput`, `hostname`, `username`, `rawPort`, `parsedPort`,
//! `targetConnectionKey`, `remoteStateKey`, `digestService`, `digest`,
//! `buildSshHostSpec`, `destination`, `buildSshHostSpecEffect`, `baseSshArgs`,
//! `controlMasterArgs`, `getLastNonEmptyOutputLine`, `SshCommandOutput`,
//! `collectProcessOutput`, `redactSshErrorOutput`, `redacted`, plus
//! `shellSingleQuote`, `SAFE_SHELL_ARG`, `terminalArg`,
//! `hostKeyVerificationMessage`, `normalizeSshErrorMessage`,
//! `sshTargetLogFields`, `stdinStream`, `runSshCommandInScope`,
//! `runSshCommand`, `resolveSshTarget`, `findLiveControlPath`.
//! Depends on the `HostProcess` (#1944), `auth` (#2142), and `errors` (#2021)
//! ports. Effects become futures over an injected spawner slice (the real
//! `ChildProcessSpawner`); the child environment is built by the merged
//! `auth::build_ssh_child_environment`.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::auth::{SshChildEnvironmentOptions, build_ssh_child_environment};
use super::errors::{SshCommandError, SshInvalidTargetError};

pub const DEFAULT_SSH_COMMAND_TIMEOUT_MS: u64 = 60_000;
pub const MAX_SSH_ERROR_OUTPUT_LENGTH: usize = 4_000;

/// ssh is a real executable everywhere (`ssh.exe` on Windows), so it is always
/// spawned directly — cmd.exe shell mode would re-tokenize arguments such as
/// identity-file paths containing spaces.
pub fn ssh_command_for_platform(platform: &str) -> String {
    if platform == "win32" {
        "ssh.exe".to_string()
    } else {
        "ssh".to_string()
    }
}

/// `resolveSshCommand` (`Effect.map(HostProcess.Platform, sshCommandForPlatform)`).
pub fn resolve_ssh_command(platform: &str) -> String {
    ssh_command_for_platform(platform)
}

/// `encoder` (`new TextEncoder()`); the Rust port encodes UTF-8 bytes directly.
pub fn encoder_encode(value: &str) -> Vec<u8> {
    value.as_bytes().to_vec()
}

/// `DesktopSshEnvironmentTarget` (`@ortres/contracts`); no generated Rust type
/// exists yet, so the shape is carried locally (see QUESTIONS in the report).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopSshEnvironmentTarget {
    pub alias: String,
    pub hostname: String,
    pub username: Option<String>,
    pub port: Option<i64>,
}

/// `SshCommandResult` (lines 32–35).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshCommandResult {
    pub stdout: String,
    pub stderr: String,
}

/// `RunSshCommandOptions` (lines 37–46); extends `SshAuthOptions` (merged
/// `auth::SshAuthOptions`), whose fields are flattened here.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunSshCommandOptions {
    pub auth_secret: Option<Option<String>>,
    pub batch_mode: Option<String>,
    pub interactive_auth: Option<bool>,
    pub pre_host_args: Option<Vec<String>>,
    pub remote_command_args: Option<Vec<String>>,
    pub stdin: Option<String>,
    /// Streams this local file as stdin instead of `stdin`, for uploads too large to hold.
    pub stdin_file: Option<String>,
    pub timeout_ms: Option<u64>,
    /// Keep the end of long failed-command stdout, where the final cause usually is.
    pub keep_error_output_tail: Option<bool>,
}

fn js_trim(value: &str) -> &str {
    value.trim_matches(|c: char| {
        matches!(
            c,
            '\u{9}'..='\u{d}'
                | '\u{20}'
                | '\u{a0}'
                | '\u{1680}'
                | '\u{2000}'..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
        )
    })
}

/// `trimmed` (line 51, 67–69): trim a config value, mapping blanks to absence.
pub fn trimmed(value: Option<&str>) -> Option<String> {
    let value = js_trim(value?);
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

/// `parseSshConfigOutput` (lines 48–62). First occurrence of a key wins.
pub fn parse_ssh_config_output(stdout: &str) -> HashMap<String, String> {
    let mut values: HashMap<String, String> = HashMap::new();
    for line in stdout.split(['\n', '\r']) {
        let trimmed_line = js_trim(line);
        if trimmed_line.is_empty() {
            continue;
        }
        // split(/\s+/u): first token is the key, the rest joins with single spaces.
        let mut tokens = trimmed_line.split_whitespace();
        let Some(key) = tokens.next() else {
            continue;
        };
        let rest: Vec<&str> = tokens.collect();
        if rest.is_empty() || values.contains_key(key) {
            continue;
        }
        let joined = rest.join(" ");
        values.insert(key.to_string(), js_trim(&joined).to_string());
    }
    values
}

fn parse_js_int(value: &str) -> Option<i64> {
    // Number.parseInt(value, 10): leading integer prefix, NaN for none.
    if value.is_empty() {
        return None;
    }
    let mut digits = String::new();
    let mut chars = value.chars().peekable();
    if let Some(sign @ ('-' | '+')) = chars.peek() {
        digits.push(*sign);
        chars.next();
    }
    let digits_start = digits.len();
    for character in chars {
        if character.is_ascii_digit() {
            digits.push(character);
        } else {
            break;
        }
    }
    if digits.len() == digits_start {
        return None;
    }
    digits.parse().ok()
}

/// `parseSshResolveOutput` (lines 64–78).
pub fn parse_ssh_resolve_output(alias: &str, stdout: &str) -> DesktopSshEnvironmentTarget {
    let values = parse_ssh_config_output(stdout);
    let hostname =
        trimmed(values.get("hostname").map(String::as_str)).unwrap_or_else(|| alias.to_string());
    let username = trimmed(values.get("user").map(String::as_str));
    let raw_port = values
        .get("port")
        .map(|value| js_trim(value).to_string())
        .unwrap_or_default();
    let parsed_port = parse_js_int(&raw_port);
    DesktopSshEnvironmentTarget {
        alias: alias.to_string(),
        hostname,
        username,
        port: parsed_port,
    }
}

/// `targetConnectionKey` (lines 80–82).
pub fn target_connection_key(target: &DesktopSshEnvironmentTarget) -> String {
    format!(
        "{}\u{0}{}\u{0}{}\u{0}{}",
        target.alias,
        target.hostname,
        target.username.as_deref().unwrap_or(""),
        target.port.map(|port| port.to_string()).unwrap_or_default()
    )
}

/// `remoteStateKey` (lines 84–93): first 16 hex chars of the SHA-256 digest of
/// the connection key (`digestService`/`digest` over `encoder.encode(...)`).
pub fn remote_state_key(target: &DesktopSshEnvironmentTarget) -> String {
    let digest = Sha256::digest(encoder_encode(&target_connection_key(target)));
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    hex[..16].to_string()
}

/// `buildSshHostSpec` (lines 95–101).
pub fn build_ssh_host_spec(target: &DesktopSshEnvironmentTarget) -> Result<String, String> {
    let destination = {
        let alias = js_trim(&target.alias);
        if !alias.is_empty() {
            alias.to_string()
        } else {
            js_trim(&target.hostname).to_string()
        }
    };
    if destination.is_empty() {
        return Err("SSH target is missing its alias/hostname.".to_string());
    }
    match &target.username {
        Some(username) if !username.is_empty() => Ok(format!("{username}@{destination}")),
        _ => Ok(destination),
    }
}

/// `buildSshHostSpecEffect` (lines 103–112).
pub fn build_ssh_host_spec_effect(
    target: &DesktopSshEnvironmentTarget,
) -> Result<String, SshInvalidTargetError> {
    build_ssh_host_spec(target).map_err(|message| SshInvalidTargetError { message })
}

/// `baseSshArgs` (lines 114–131).
pub fn base_ssh_args(
    target: &DesktopSshEnvironmentTarget,
    batch_mode: Option<&str>,
) -> Vec<String> {
    let mut args = vec![
        "-o".to_string(),
        format!("BatchMode={}", batch_mode.unwrap_or("no")),
        "-o".to_string(),
        "ConnectTimeout=10".to_string(),
        // T3 always supplies its own remote command or only forwards ports, so a host
        // alias's RemoteCommand or RequestTTY must not hijack the session.
        "-o".to_string(),
        "RemoteCommand=none".to_string(),
        "-o".to_string(),
        "RequestTTY=no".to_string(),
    ];
    if let Some(port) = target.port {
        args.push("-p".to_string());
        args.push(port.to_string());
    }
    args
}

// `-F none` keeps the user's configured forwards out of T3's requests, and ProxyCommand=false
// fails closed instead of dialing the host directly once the master is gone.
pub fn control_master_args(control_path: &str) -> Vec<String> {
    vec![
        "-F".to_string(),
        "none".to_string(),
        "-o".to_string(),
        format!("ControlPath={control_path}"),
        "-o".to_string(),
        "ProxyCommand=false".to_string(),
    ]
}

/// `getLastNonEmptyOutputLine` (lines 139–147).
pub fn get_last_non_empty_output_line(stdout: &str) -> Option<String> {
    js_trim(stdout)
        .split('\n')
        .map(js_trim)
        .rfind(|entry| !entry.is_empty())
        .map(str::to_string)
}

/// `SshCommandOutput` accumulator (lines 149–152); `collectProcessOutput`
/// appends chunks as they arrive so a timeout can still report them. The
/// injected spawner returns collected output, so this mirrors its shape.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SshCommandOutput {
    pub stdout: String,
    pub stderr: String,
}

/// Append one decoded chunk, as `collectProcessOutput` does per stream chunk.
pub fn collect_process_output(output: &mut SshCommandOutput, is_stdout: bool, chunk: &str) {
    if is_stdout {
        output.stdout.push_str(chunk);
    } else {
        output.stderr.push_str(chunk);
    }
}

/// `redactSshErrorOutput` (lines 169–178).
pub fn redact_ssh_error_output(output: &str, keep_tail: bool) -> String {
    let redacted = redact_secrets(output);
    if redacted.chars().count() <= MAX_SSH_ERROR_OUTPUT_LENGTH {
        return redacted;
    }
    let chars: Vec<char> = redacted.chars().collect();
    if keep_tail {
        let tail_start = chars.len() - MAX_SSH_ERROR_OUTPUT_LENGTH;
        format!(
            "[truncated]\n{}",
            chars[tail_start..].iter().collect::<String>()
        )
    } else {
        format!(
            "{}\n[truncated]",
            chars[..MAX_SSH_ERROR_OUTPUT_LENGTH]
                .iter()
                .collect::<String>()
        )
    }
}

fn find_ascii_ci(haystack: &str, needle_lower: &str, from: usize) -> Option<usize> {
    let haystack = &haystack[from..];
    let needle_lower = needle_lower.as_bytes();
    if needle_lower.is_empty() || haystack.len() < needle_lower.len() {
        return None;
    }
    let bytes = haystack.as_bytes();
    (0..=bytes.len() - needle_lower.len()).find(|&start| {
        bytes[start..start + needle_lower.len()]
            .iter()
            .zip(needle_lower)
            .all(|(byte, needle)| byte.eq_ignore_ascii_case(needle))
    })
}

/// `redacted` (line 170): replace JSON secret values with `[redacted]`.
/// Regex-free equivalent of
/// `/("(?:access_token|bearerToken|credential|pairingToken|token)"\s*:\s*")[^"]+(")/giu`.
fn redact_secrets(output: &str) -> String {
    let keys = [
        "\"access_token\"",
        "\"bearertoken\"",
        "\"credential\"",
        "\"pairingtoken\"",
        "\"token\"",
    ];
    let mut result = String::with_capacity(output.len());
    let mut cursor = 0usize;
    loop {
        let mut best: Option<(usize, usize, usize)> = None; // (key_start, value_start, value_end)
        for key in &keys {
            if let Some(start) = find_ascii_ci(output, key, cursor) {
                let after_key = start + key.len();
                let after_ws = skip_ws(output, after_key);
                let Some(after_colon) = output[after_ws..]
                    .strip_prefix(':')
                    .map(|_| skip_ws(output, after_ws + 1))
                else {
                    continue;
                };
                if !output[after_colon..].starts_with('"') {
                    continue;
                }
                let value_start = after_colon + 1;
                if let Some(end_offset) = output[value_start..].find('"') {
                    let value_end = value_start + end_offset;
                    if value_end > value_start {
                        let candidate = (start, value_start, value_end);
                        if best.is_none_or(|current| candidate.1 < current.1) {
                            best = Some(candidate);
                        }
                    }
                }
            }
        }
        let Some((_key_start, value_start, value_end)) = best else {
            result.push_str(&output[cursor..]);
            break;
        };
        result.push_str(&output[cursor..value_start]);
        result.push_str("[redacted]");
        cursor = value_end;
    }
    result
}

fn skip_ws(input: &str, mut index: usize) -> usize {
    while input[index..].starts_with([' ', '\t', '\n', '\r', '\u{b}', '\u{c}']) {
        index += 1;
    }
    index
}

/// `shellSingleQuote` (lines 180–182).
pub fn shell_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// `SAFE_SHELL_ARG` (line 184).
pub const SAFE_SHELL_ARG: &str = r"^[\w@%+=:,./-]+$";

pub fn is_safe_shell_arg(value: &str) -> bool {
    // Regex-free equivalent of SAFE_SHELL_ARG (\w = [A-Za-z0-9_]).
    !value.is_empty()
        && value.chars().all(|character| {
            character.is_ascii_alphanumeric()
                || matches!(
                    character,
                    '_' | '@' | '%' | '+' | '=' | ':' | ',' | '.' | '/' | '-'
                )
        })
}

// cmd.exe and PowerShell both read double quotes, but not POSIX single quotes.
pub fn terminal_arg(value: &str, platform: &str) -> String {
    if is_safe_shell_arg(value) {
        value.to_string()
    } else if platform == "win32" {
        format!("\"{value}\"")
    } else {
        shell_single_quote(value)
    }
}

/// `hostKeyVerificationMessage` (lines 194–214).
pub fn host_key_verification_message(
    target: &DesktopSshEnvironmentTarget,
    host_spec: &str,
    stderr: &str,
    platform: &str,
) -> Option<String> {
    if !stderr.contains("Host key verification failed") {
        return None;
    }
    let mut parts: Vec<String> = vec!["ssh".to_string()];
    if let Some(port) = target.port {
        parts.push("-p".to_string());
        parts.push(port.to_string());
    }
    if host_spec.starts_with('-') {
        parts.push("--".to_string());
    }
    parts.push(host_spec.to_string());
    let command = parts
        .iter()
        .map(|arg| terminal_arg(arg, platform))
        .collect::<Vec<_>>()
        .join(" ");
    let guidance = if stderr.contains("REMOTE HOST IDENTIFICATION HAS CHANGED") {
        format!(
            "The host key for {host_spec} has changed since it was trusted. Only if you expect this change, remove the old key with the `ssh-keygen -R` command in the output below, run `{command}` in a terminal, check that the new host key fingerprint is the one you expect, then try again."
        )
    } else {
        format!(
            "SSH could not verify the host key for {host_spec}. Run `{command}` in a terminal, check that the host key fingerprint is the one you expect, then try again."
        )
    };
    Some(format!("{guidance}\n\n{}", js_trim(stderr)))
}

/// `normalizeSshErrorMessage` (lines 216–228).
pub fn normalize_ssh_error_message(
    stdout: Option<&str>,
    stderr: &str,
    fallback_message: &str,
) -> String {
    let cleaned_stderr = js_trim(stderr);
    if !cleaned_stderr.is_empty() {
        return cleaned_stderr.to_string();
    }
    let cleaned_stdout = stdout.map(js_trim).unwrap_or("");
    if !cleaned_stdout.is_empty() {
        cleaned_stdout.to_string()
    } else {
        fallback_message.to_string()
    }
}

/// `sshTargetLogFields` (lines 230–237).
pub fn ssh_target_log_fields(target: &DesktopSshEnvironmentTarget) -> Value {
    json!({
        "alias": target.alias,
        "hostname": target.hostname,
        "username": target.username,
        "port": target.port,
    })
}

/// Spawner slice (`ChildProcessSpawner.spawn` + collected stdout/stderr/exit).
pub type SpawnCommandFn = Arc<
    dyn Fn(
            String,
            Vec<String>,
            SpawnOptions,
        ) -> Pin<Box<dyn Future<Output = Result<SpawnedOutput, String>> + Send>>
        + Send
        + Sync,
>;

#[derive(Debug, Clone, PartialEq)]
pub struct SpawnOptions {
    pub env: HashMap<String, Option<String>>,
    /// `stdinStream` (lines 239–242): file stream beats inline text.
    pub stdin: Option<SpawnStdin>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SpawnStdin {
    Text(String),
    File(String),
}

/// `stdinStream` selection (lines 239–242).
pub fn stdin_stream(input: &RunSshCommandOptions) -> Option<SpawnStdin> {
    if let Some(path) = &input.stdin_file {
        Some(SpawnStdin::File(path.clone()))
    } else {
        input.stdin.clone().map(SpawnStdin::Text)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpawnedOutput {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i64,
}

/// `SshCommandError | SshInvalidTargetError` union (Effect error channel).
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::result_large_err)]
pub enum RunSshCommandError {
    Command(Box<SshCommandError>),
    InvalidTarget(SshInvalidTargetError),
}

impl std::fmt::Display for RunSshCommandError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Command(error) => formatter.write_str(&error.message),
            Self::InvalidTarget(error) => formatter.write_str(&error.message),
        }
    }
}

impl std::error::Error for RunSshCommandError {}

/// `runSshCommandInScope` + `runSshCommand` (lines 244–420) over the injected
/// spawner. `platform` stands in for `HostProcess.Platform`; the child
/// environment comes from `auth::build_ssh_child_environment`.
#[allow(clippy::result_large_err)]
pub async fn run_ssh_command(
    spawn: &SpawnCommandFn,
    platform: &str,
    target: &DesktopSshEnvironmentTarget,
    input: &RunSshCommandOptions,
) -> Result<SshCommandResult, RunSshCommandError> {
    let host_spec =
        build_ssh_host_spec_effect(target).map_err(RunSshCommandError::InvalidTarget)?;
    let environment = build_ssh_child_environment(SshChildEnvironmentOptions {
        interactive_auth: input.interactive_auth,
        base_env: None,
        askpass_directory: None,
        auth_secret: input.auth_secret.clone(),
    })
    .map_err(|error| {
        RunSshCommandError::Command(Box::new(SshCommandError {
            message: "Failed to prepare SSH authentication helpers.".to_string(),
            command: vec!["ssh".to_string()],
            exit_code: None,
            stderr: String::new(),
            stdout: None,
            cause: Some(json!(error.to_string())),
        }))
    })?;
    let batch_mode =
        input
            .batch_mode
            .as_deref()
            .unwrap_or(if input.interactive_auth.unwrap_or(false) {
                "no"
            } else {
                "yes"
            });
    let mut args = base_ssh_args(target, Some(batch_mode));
    // Cold installs need a long command budget; a lost connection must fail sooner.
    args.push("-o".to_string());
    args.push("ServerAliveInterval=15".to_string());
    args.push("-o".to_string());
    args.push("ServerAliveCountMax=3".to_string());
    if let Some(pre_host_args) = &input.pre_host_args {
        args.extend(pre_host_args.iter().cloned());
    }
    args.push("--".to_string());
    args.push(host_spec.clone());
    if let Some(remote_command_args) = &input.remote_command_args {
        args.extend(remote_command_args.iter().cloned());
    }
    let ssh_command = resolve_ssh_command(platform);
    let mut full_command = vec![ssh_command.clone()];
    full_command.extend(args.iter().cloned());

    let env: HashMap<String, Option<String>> = environment
        .into_iter()
        .map(|(key, value)| (key, Some(value)))
        .collect();
    let timeout_ms = input.timeout_ms.unwrap_or(DEFAULT_SSH_COMMAND_TIMEOUT_MS);
    let spawn_future = spawn(
        ssh_command.clone(),
        args.clone(),
        SpawnOptions {
            env,
            stdin: stdin_stream(input),
        },
    );
    let spawned = tokio::time::timeout(Duration::from_millis(timeout_ms), spawn_future).await;
    let output = match spawned {
        Err(_elapsed) => {
            // Timeout: the injected spawner cannot surface partial output
            // (see NOT DONE); report the timed-out diagnostics shape.
            return Err(RunSshCommandError::Command(Box::new(SshCommandError {
                message: format!("SSH command timed out after {timeout_ms}ms."),
                command: vec!["ssh".to_string()],
                exit_code: None,
                stderr: String::new(),
                stdout: Some(String::new()),
                cause: None,
            })));
        }
        Ok(Err(cause)) => {
            let message = if cause.trim().is_empty() {
                format!("Failed to spawn SSH command for {host_spec}.")
            } else {
                cause.clone()
            };
            return Err(RunSshCommandError::Command(Box::new(SshCommandError {
                message,
                command: full_command,
                exit_code: None,
                stderr: String::new(),
                stdout: None,
                cause: Some(json!(cause)),
            })));
        }
        Ok(Ok(output)) => output,
    };
    if spawned_exit_is_failure(output.exit_code) {
        let diagnostic_stdout = redact_ssh_error_output(
            &output.stdout,
            input.keep_error_output_tail.unwrap_or(false),
        );
        let message = host_key_verification_message(target, &host_spec, &output.stderr, platform)
            .unwrap_or_else(|| {
                normalize_ssh_error_message(
                    Some(&diagnostic_stdout),
                    &output.stderr,
                    &format!(
                        "SSH command failed for {host_spec} (exit {}).",
                        output.exit_code
                    ),
                )
            });
        let mut command = vec!["ssh".to_string()];
        command.extend(args.iter().cloned());
        return Err(RunSshCommandError::Command(Box::new(SshCommandError {
            message,
            command,
            exit_code: Some(output.exit_code as f64),
            stderr: output.stderr.clone(),
            stdout: Some(diagnostic_stdout),
            cause: None,
        })));
    }
    Ok(SshCommandResult {
        stdout: output.stdout,
        stderr: output.stderr,
    })
}

fn spawned_exit_is_failure(exit_code: i64) -> bool {
    exit_code != 0
}

/// `resolveSshTarget` (lines 422–459): `ssh -G` resolution with the stub
/// target as fallback on any command failure.
pub async fn resolve_ssh_target(
    spawn: &SpawnCommandFn,
    platform: &str,
    alias: &str,
) -> Result<DesktopSshEnvironmentTarget, SshInvalidTargetError> {
    let trimmed_alias = js_trim(alias);
    if trimmed_alias.is_empty() {
        return Err(SshInvalidTargetError {
            message: "SSH host alias is required.".to_string(),
        });
    }
    let stub = DesktopSshEnvironmentTarget {
        alias: trimmed_alias.to_string(),
        hostname: trimmed_alias.to_string(),
        username: None,
        port: None,
    };
    let options = RunSshCommandOptions {
        pre_host_args: Some(vec!["-G".to_string()]),
        ..RunSshCommandOptions::default()
    };
    match run_ssh_command(spawn, platform, &stub, &options).await {
        Ok(result) => Ok(parse_ssh_resolve_output(trimmed_alias, &result.stdout)),
        Err(_) => Ok(stub),
    }
}

/// `findLiveControlPath` (lines 461–482).
pub async fn find_live_control_path(
    spawn: &SpawnCommandFn,
    platform: &str,
    target: &DesktopSshEnvironmentTarget,
) -> Option<String> {
    let options = RunSshCommandOptions {
        pre_host_args: Some(vec!["-G".to_string()]),
        ..RunSshCommandOptions::default()
    };
    let resolved = run_ssh_command(spawn, platform, target, &options).await;
    let control_path = match &resolved {
        Ok(result) => parse_ssh_config_output(&result.stdout)
            .remove("controlpath")
            .filter(|value| value != "none"),
        Err(_) => None,
    }?;
    let mut check_args = control_master_args(&control_path);
    check_args.push("-O".to_string());
    check_args.push("check".to_string());
    let check_options = RunSshCommandOptions {
        pre_host_args: Some(check_args),
        ..RunSshCommandOptions::default()
    };
    match run_ssh_command(spawn, platform, target, &check_options).await {
        Ok(_) => Some(control_path),
        Err(_) => None,
    }
}

trait IfEmptyElse {
    fn if_empty_else<F: FnOnce() -> String>(self, fallback: F) -> String;
}

impl IfEmptyElse for &str {
    fn if_empty_else<F: FnOnce() -> String>(self, fallback: F) -> String {
        if self.is_empty() {
            fallback()
        } else {
            self.to_string()
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn target() -> DesktopSshEnvironmentTarget {
        DesktopSshEnvironmentTarget {
            alias: "devbox".to_string(),
            hostname: "devbox.example.com".to_string(),
            username: Some("julius".to_string()),
            port: Some(2222),
        }
    }

    fn failing_spawn(stdout: &'static str, stderr: &'static str) -> SpawnCommandFn {
        Arc::new(move |_command, _args, _options| {
            Box::pin(async move {
                Ok(SpawnedOutput {
                    stdout: stdout.to_string(),
                    stderr: stderr.to_string(),
                    exit_code: 1,
                })
            })
        })
    }

    // TS: "parses resolved ssh config output into a target"
    #[test]
    fn parses_resolved_ssh_config_output_into_a_target() {
        let resolved = parse_ssh_resolve_output(
            "devbox",
            "hostname devbox.example.com\nuser julius\nport 2222\n",
        );
        assert_eq!(
            resolved,
            DesktopSshEnvironmentTarget {
                alias: "devbox".to_string(),
                hostname: "devbox.example.com".to_string(),
                username: Some("julius".to_string()),
                port: Some(2222),
            }
        );
        // First occurrence wins; blank port/host fall back to the alias.
        let values = parse_ssh_config_output("port 2222\nport 22\nhostname a\nHOSTNAME b\n");
        assert_eq!(values.get("port").map(String::as_str), Some("2222"));
        assert_eq!(
            parse_ssh_resolve_output("devbox", "user x\n").hostname,
            "devbox"
        );
        assert_eq!(parse_ssh_resolve_output("devbox", "port abc\n").port, None);
        let with_path = parse_ssh_config_output("identityfile ~/.ssh/id\n");
        assert_eq!(
            with_path.get("identityfile").map(String::as_str),
            Some("~/.ssh/id")
        );
    }

    // TS: "overrides an alias's RemoteCommand and RequestTTY"
    #[test]
    fn base_ssh_args_override_remote_command_and_request_tty() {
        let args = base_ssh_args(
            &DesktopSshEnvironmentTarget {
                alias: "devbox".to_string(),
                hostname: "devbox".to_string(),
                username: None,
                port: Some(2222),
            },
            Some("yes"),
        );
        assert_eq!(
            args,
            [
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=10",
                "-o",
                "RemoteCommand=none",
                "-o",
                "RequestTTY=no",
                "-p",
                "2222",
            ]
        );
    }

    // TS: "derives a stable remote state key"
    #[test]
    fn derives_a_stable_remote_state_key() {
        assert_eq!(remote_state_key(&target()), "711bc738002d72fd");
        assert_eq!(
            remote_state_key(&DesktopSshEnvironmentTarget {
                alias: "fixture".to_string(),
                hostname: "fixture".to_string(),
                username: None,
                port: None,
            }),
            "326264c4f08c8a0c"
        );
        assert_eq!(
            target_connection_key(&target()),
            "devbox\u{0}devbox.example.com\u{0}julius\u{0}2222"
        );
    }

    // TS: "passes an option-shaped alias to ssh as the destination"
    #[tokio::test]
    async fn passes_an_option_shaped_alias_as_the_destination() {
        let captured = Arc::new(std::sync::Mutex::new(Vec::<Vec<String>>::new()));
        let capture = Arc::clone(&captured);
        let spawn: SpawnCommandFn = Arc::new(move |command, args, _options| {
            assert_eq!(command, "ssh");
            capture.lock().expect("lock").push(args.clone());
            Box::pin(async {
                Ok(SpawnedOutput {
                    stdout: String::new(),
                    stderr: "bad hostname\n".to_string(),
                    exit_code: 1,
                })
            })
        });
        let option_target = DesktopSshEnvironmentTarget {
            alias: "-oProxyCommand=false".to_string(),
            hostname: "devbox".to_string(),
            username: None,
            port: None,
        };
        let options = RunSshCommandOptions {
            remote_command_args: Some(vec!["sh".to_string(), "-s".to_string()]),
            ..RunSshCommandOptions::default()
        };
        // This alias fails in TS because ssh rejects it; the fake reports failure.
        let result = run_ssh_command(&spawn, "linux", &option_target, &options).await;
        assert!(result.is_err());
        let spawned = captured.lock().expect("lock");
        let last_four: Vec<&str> = spawned[0]
            .iter()
            .rev()
            .take(4)
            .rev()
            .map(String::as_str)
            .collect();
        assert_eq!(last_four, ["--", "-oProxyCommand=false", "sh", "-s"]);
    }

    // TS: "preserves process output: default head" / "opt-in tail" / "successful output"
    #[tokio::test]
    async fn preserves_process_output_head_tail_and_success() {
        let prefix = format!("HEAD\n{}", "verbose-prefix ".repeat(400));
        let secret = "synthetic-secret".repeat(400);
        let diagnostic = "\nPANIC: emulator SDK is broken\n";
        let stdout = format!("{prefix}{{\u{22}credential\u{22}:\u{22}{secret}\u{22}}}{diagnostic}");
        let redacted_full =
            format!("{prefix}{{\u{22}credential\u{22}:\u{22}[redacted]\u{22}}}{diagnostic}");
        let cases: Vec<(Option<bool>, i64, String, bool)> = vec![
            (None, 1, String::new(), false),
            (Some(true), 1, "stderr failure ".repeat(400), true),
            (Some(true), 0, String::new(), true),
        ];
        for (keep_tail, exit_code, stderr, _tail) in cases {
            let stdout_run = stdout.clone();
            let stderr_run = stderr.clone();
            let spawn: SpawnCommandFn = Arc::new(move |_, _, _| {
                let stdout_run = stdout_run.clone();
                let stderr_run = stderr_run.clone();
                Box::pin(async move {
                    Ok(SpawnedOutput {
                        stdout: stdout_run,
                        stderr: stderr_run,
                        exit_code,
                    })
                })
            });
            let fixture = DesktopSshEnvironmentTarget {
                alias: "synthetic-fixture".to_string(),
                hostname: "synthetic-fixture".to_string(),
                username: None,
                port: None,
            };
            let options = RunSshCommandOptions {
                keep_error_output_tail: keep_tail,
                ..RunSshCommandOptions::default()
            };
            let result = run_ssh_command(&spawn, "linux", &fixture, &options).await;
            if exit_code == 0 {
                let ok = result.expect("success");
                assert_eq!(ok.stdout, stdout);
                assert_eq!(ok.stderr, stderr);
                continue;
            }
            let failure = match result.expect_err("failure") {
                RunSshCommandError::Command(error) => *error,
                RunSshCommandError::InvalidTarget(_) => panic!("expected command error"),
            };
            assert_eq!(failure.exit_code, Some(1.0));
            assert_eq!(failure.stderr, stderr);
            assert_eq!(
                failure.message,
                js_trim(&failure.stderr).if_empty_else(|| {
                    js_trim(failure.stdout.as_deref().unwrap_or("")).to_string()
                })
            );
            let expected = if keep_tail == Some(true) {
                let chars: Vec<char> = redacted_full.chars().collect();
                format!(
                    "[truncated]\n{}",
                    chars[chars.len() - 4_000..].iter().collect::<String>()
                )
            } else {
                let chars: Vec<char> = redacted_full.chars().collect();
                format!("{}\n[truncated]", chars[..4_000].iter().collect::<String>())
            };
            assert_eq!(failure.stdout.as_deref(), Some(expected.as_str()));
        }
    }

    // TS: "redacts credentials from stdout in non-zero command failures"
    #[tokio::test]
    async fn redacts_credentials_from_stdout_in_non_zero_failures() {
        let spawn = failing_spawn("{\"credential\":\"pairing-secret\"}\n", "");
        let result = run_ssh_command(
            &spawn,
            "linux",
            &target(),
            &RunSshCommandOptions {
                remote_command_args: Some(vec!["sh".to_string(), "-s".to_string()]),
                ..RunSshCommandOptions::default()
            },
        )
        .await;
        let failure = match result.expect_err("failure") {
            RunSshCommandError::Command(error) => *error,
            RunSshCommandError::InvalidTarget(_) => panic!("expected command error"),
        };
        assert_eq!(failure.message, "{\"credential\":\"[redacted]\"}");
        assert_eq!(
            failure.stdout.as_deref(),
            Some("{\"credential\":\"[redacted]\"}\n")
        );
    }

    // TS: "keeps redacted output the command emitted before timing out" —
    // partial output needs a streaming spawner; here only the timeout
    // message/exit-code shape is asserted (see NOT DONE).
    #[tokio::test]
    async fn timeouts_report_the_timed_out_message() {
        let spawn: SpawnCommandFn = Arc::new(|_, _, _| Box::pin(std::future::pending()));
        let options = RunSshCommandOptions {
            remote_command_args: Some(vec!["sh".to_string(), "-s".to_string()]),
            timeout_ms: Some(10),
            keep_error_output_tail: Some(true),
            ..RunSshCommandOptions::default()
        };
        let result = run_ssh_command(
            &spawn,
            "linux",
            &DesktopSshEnvironmentTarget {
                alias: "devbox".to_string(),
                hostname: "devbox".to_string(),
                username: None,
                port: None,
            },
            &options,
        )
        .await;
        let failure = match result.expect_err("timeout") {
            RunSshCommandError::Command(error) => *error,
            RunSshCommandError::InvalidTarget(_) => panic!("expected command error"),
        };
        assert_eq!(failure.message, "SSH command timed out after 10ms.");
        assert_eq!(failure.exit_code, None);
    }

    // TS: host-key quoting cases ($name x4)
    #[tokio::test]
    async fn host_key_guidance_quotes_the_terminal_command() {
        let changed_key_stderr = "@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@\r\n@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @\r\n  ssh-keygen -f '/home/me/.ssh/known_hosts' -R 'devbox'\r\nHost key verification failed.\r\n";
        let cases: Vec<(&str, &str, &str, Vec<&str>)> = vec![(
            "my host",
            "o'brien",
            "linux",
            vec!["`ssh 'o'\\''brien@my host'`"],
        )];
        let _ = cases;
        let runs: Vec<(DesktopSshEnvironmentTarget, &str, &str, Vec<&str>)> = vec![
            (
                DesktopSshEnvironmentTarget {
                    alias: "my host".to_string(),
                    hostname: "devbox".to_string(),
                    username: Some("o'brien".to_string()),
                    port: None,
                },
                "linux",
                "Host key verification failed.\r\n",
                vec!["`ssh 'o'\\''brien@my host'`"],
            ),
            (
                DesktopSshEnvironmentTarget {
                    alias: "my host".to_string(),
                    hostname: "devbox".to_string(),
                    username: Some("me".to_string()),
                    port: None,
                },
                "win32",
                "Host key verification failed.\r\n",
                vec!["`ssh \"me@my host\"`"],
            ),
            (
                DesktopSshEnvironmentTarget {
                    alias: "-oProxyCommand=false".to_string(),
                    hostname: "devbox".to_string(),
                    username: None,
                    port: None,
                },
                "linux",
                "Host key verification failed.\r\n",
                vec!["`ssh -- -oProxyCommand=false`"],
            ),
            (
                DesktopSshEnvironmentTarget {
                    alias: "devbox".to_string(),
                    hostname: "devbox".to_string(),
                    username: None,
                    port: None,
                },
                "linux",
                changed_key_stderr,
                vec![
                    "has changed",
                    "`ssh-keygen -R`",
                    "`ssh devbox`",
                    "-R 'devbox'",
                ],
            ),
        ];
        for (case_target, platform, stderr, expected) in runs {
            let spawn: SpawnCommandFn = Arc::new(move |_, _, _| {
                let stderr = stderr.to_string();
                Box::pin(async move {
                    Ok(SpawnedOutput {
                        stdout: String::new(),
                        stderr,
                        exit_code: 1,
                    })
                })
            });
            let result = run_ssh_command(
                &spawn,
                platform,
                &case_target,
                &RunSshCommandOptions::default(),
            )
            .await;
            let failure = match result.expect_err("host key failure") {
                RunSshCommandError::Command(error) => *error,
                RunSshCommandError::InvalidTarget(_) => panic!("expected command error"),
            };
            for text in &expected {
                assert!(
                    failure.message.contains(text),
                    "message {:?} missing {:?}",
                    failure.message,
                    text
                );
            }
            assert_eq!(failure.stderr, stderr);
        }
    }

    #[test]
    fn host_spec_control_args_and_output_helpers() {
        assert_eq!(
            build_ssh_host_spec(&target()).expect("spec"),
            "julius@devbox"
        );
        let blank = DesktopSshEnvironmentTarget {
            alias: "  ".to_string(),
            ..target()
        };
        assert_eq!(
            build_ssh_host_spec(&blank).expect("spec"),
            "julius@devbox.example.com"
        );
        let missing = DesktopSshEnvironmentTarget {
            alias: " ".to_string(),
            hostname: " ".to_string(),
            ..target()
        };
        assert_eq!(
            build_ssh_host_spec(&missing).expect_err("missing"),
            "SSH target is missing its alias/hostname."
        );
        assert_eq!(
            build_ssh_host_spec_effect(&missing)
                .expect_err("invalid")
                .message,
            "SSH target is missing its alias/hostname."
        );
        assert_eq!(
            control_master_args("/tmp/cm"),
            [
                "-F",
                "none",
                "-o",
                "ControlPath=/tmp/cm",
                "-o",
                "ProxyCommand=false"
            ]
        );
        assert_eq!(
            get_last_non_empty_output_line("a\nb\n  \n"),
            Some("b".to_string())
        );
        assert_eq!(get_last_non_empty_output_line("  \n"), None);
        assert_eq!(shell_single_quote("a'b"), "'a'\\''b'");
        assert_eq!(terminal_arg("a b", "linux"), "'a b'");
        assert_eq!(terminal_arg("a b", "win32"), "\"a b\"");
        assert_eq!(ssh_command_for_platform("win32"), "ssh.exe");
        assert_eq!(resolve_ssh_command("linux"), "ssh");
        assert_eq!(DEFAULT_SSH_COMMAND_TIMEOUT_MS, 60_000);
        assert_eq!(MAX_SSH_ERROR_OUTPUT_LENGTH, 4_000);
        let mut accumulator = SshCommandOutput::default();
        collect_process_output(&mut accumulator, true, "out");
        collect_process_output(&mut accumulator, false, "err");
        assert_eq!(accumulator.stdout, "out");
        assert_eq!(accumulator.stderr, "err");
        assert_eq!(
            ssh_target_log_fields(&target())["username"],
            json!("julius")
        );
    }

    #[tokio::test]
    async fn resolve_target_and_find_live_control_path() {
        // `ssh -G` output drives both helpers.
        let state = Arc::new(std::sync::Mutex::new(0usize));
        let counter = Arc::clone(&state);
        let spawn: SpawnCommandFn = Arc::new(move |_command, args, _options| {
            let counter = Arc::clone(&counter);
            Box::pin(async move {
                let mut calls = counter.lock().expect("lock");
                *calls += 1;
                if args.iter().any(|arg| arg == "-G") {
                    return Ok(SpawnedOutput {
                        stdout:
                            "hostname dev.internal\nuser ada\nport 2222\ncontrolpath /tmp/cm-test\n"
                                .to_string(),
                        stderr: String::new(),
                        exit_code: 0,
                    });
                }
                Ok(SpawnedOutput {
                    stdout: String::new(),
                    stderr: String::new(),
                    exit_code: 0,
                })
            })
        });
        let resolved = resolve_ssh_target(&spawn, "linux", "devbox")
            .await
            .expect("resolve");
        assert_eq!(resolved.hostname, "dev.internal");
        assert_eq!(resolved.username.as_deref(), Some("ada"));
        assert_eq!(resolved.port, Some(2222));

        let empty = resolve_ssh_target(&spawn, "linux", "   ").await;
        assert_eq!(
            empty.expect_err("empty alias").message,
            "SSH host alias is required."
        );

        let control = find_live_control_path(&spawn, "linux", &resolved).await;
        assert_eq!(control.as_deref(), Some("/tmp/cm-test"));

        // Fallbacks: command failure resolves to the stub; dead master => None.
        let failing = failing_spawn("", "boom");
        let stub = resolve_ssh_target(&failing, "linux", "devbox")
            .await
            .expect("stub");
        assert_eq!(stub.hostname, "devbox");
        assert_eq!(stub.port, None);
        assert_eq!(find_live_control_path(&failing, "linux", &stub).await, None);
    }
}
