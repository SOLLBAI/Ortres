#![allow(dead_code, clippy::result_large_err)]

//! Ported from `packages/tailscale/src/tailscale.ts` lines 1-306.

use std::fmt;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use futures::stream::{BoxStream, StreamExt};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::timeout;

use crate::process_runner::ChildProcessSpawner;

pub const DEFAULT_TAILSCALE_SERVE_PORT: u16 = 443;
pub const TAILSCALE_STATUS_TIMEOUT: Duration = Duration::from_millis(3_500);
pub const TAILSCALE_KILL_GRACE: Duration = Duration::from_millis(500);
pub const TAILSCALE_SERVE_TIMEOUT: Duration = Duration::from_secs(10);
pub const TAILSCALE_PROBE_TIMEOUT: Duration = Duration::from_millis(2_500);

pub fn tailscale_command_for_platform(platform: &str) -> &'static str {
    if platform == "win32" {
        "tailscale.exe"
    } else {
        "tailscale"
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TailscaleSubcommand {
    Status,
    Serve,
    Debug,
}

impl TailscaleSubcommand {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Serve => "serve",
            Self::Debug => "debug",
        }
    }
}

impl fmt::Display for TailscaleSubcommand {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TailscaleStderrDiagnostic {
    NoExistingHandler,
    NotLoggedIn,
    NotRunning,
    PermissionDenied,
    UnsupportedTarget,
    Unknown,
}

impl TailscaleStderrDiagnostic {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoExistingHandler => "no-existing-handler",
            Self::NotLoggedIn => "not-logged-in",
            Self::NotRunning => "not-running",
            Self::PermissionDenied => "permission-denied",
            Self::UnsupportedTarget => "unsupported-target",
            Self::Unknown => "unknown",
        }
    }
}

impl fmt::Display for TailscaleStderrDiagnostic {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

static STDERR_DIAGNOSTIC_PATTERNS: LazyLock<Vec<(Regex, TailscaleStderrDiagnostic)>> =
    LazyLock::new(|| {
        [
            (r"(?i)handler does not exist", TailscaleStderrDiagnostic::NoExistingHandler),
            (r"(?i)not logged in|logged out|needs? login", TailscaleStderrDiagnostic::NotLoggedIn),
            (
                r"(?i)doesn't appear to be running|tailscaled\.service not running|tailscale is stopped|tailscaled: the system cannot find the file specified|failed to connect to local tailscale[\s\S]*(connection refused|no such file or directory|cannot find the file)",
                TailscaleStderrDiagnostic::NotRunning,
            ),
            (
                r"(?i)permission denied|access denied|must be root|operation not permitted",
                TailscaleStderrDiagnostic::PermissionDenied,
            ),
            (
                r"(?i)doesn't support connecting to remote destinations",
                TailscaleStderrDiagnostic::UnsupportedTarget,
            ),
        ]
        .into_iter()
        .filter_map(|(pattern, diagnostic)| {
            Regex::new(pattern)
                .ok()
                .map(|regex| (regex, diagnostic))
        })
        .collect()
    });

pub fn stderr_diagnostic_of(stderr: &str) -> Option<TailscaleStderrDiagnostic> {
    if stderr.trim_matches(is_js_whitespace).is_empty() {
        return None;
    }
    Some(
        STDERR_DIAGNOSTIC_PATTERNS
            .iter()
            .find(|(pattern, _)| pattern.is_match(stderr))
            .map(|(_, diagnostic)| *diagnostic)
            .unwrap_or(TailscaleStderrDiagnostic::Unknown),
    )
}

fn spawn_error_tag() -> &'static str {
    "TailscaleCommandSpawnError"
}

fn output_error_tag() -> &'static str {
    "TailscaleCommandOutputError"
}

fn exit_error_tag() -> &'static str {
    "TailscaleCommandExitError"
}

fn timeout_error_tag() -> &'static str {
    "TailscaleCommandTimeoutError"
}

fn status_parse_error_tag() -> &'static str {
    "TailscaleStatusParseError"
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TailscaleCommandSpawnError {
    #[serde(rename = "_tag", skip_deserializing, default = "spawn_error_tag")]
    pub tag: &'static str,
    pub executable: String,
    pub subcommand: String,
    pub argument_count: usize,
    pub cause: Value,
}

impl TailscaleCommandSpawnError {
    pub fn message(&self) -> String {
        format!("Failed to spawn tailscale {}.", self.subcommand)
    }
}

impl fmt::Display for TailscaleCommandSpawnError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for TailscaleCommandSpawnError {}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TailscaleCommandOutputError {
    #[serde(rename = "_tag", skip_deserializing, default = "output_error_tag")]
    pub tag: &'static str,
    pub executable: String,
    pub subcommand: String,
    pub argument_count: usize,
    pub cause: Value,
}

impl TailscaleCommandOutputError {
    pub fn message(&self) -> String {
        format!("Failed to read output from tailscale {}.", self.subcommand)
    }
}

impl fmt::Display for TailscaleCommandOutputError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for TailscaleCommandOutputError {}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TailscaleCommandExitError {
    #[serde(rename = "_tag", skip_deserializing, default = "exit_error_tag")]
    pub tag: &'static str,
    pub executable: String,
    pub subcommand: String,
    pub argument_count: usize,
    pub exit_code: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout_length: Option<usize>,
    pub stderr_length: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr_diagnostic: Option<TailscaleStderrDiagnostic>,
}

impl TailscaleCommandExitError {
    pub fn message(&self) -> String {
        format!(
            "tailscale {} exited with code {}.",
            self.subcommand, self.exit_code
        )
    }
}

impl fmt::Display for TailscaleCommandExitError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for TailscaleCommandExitError {}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TailscaleCommandTimeoutError {
    #[serde(rename = "_tag", skip_deserializing, default = "timeout_error_tag")]
    pub tag: &'static str,
    pub executable: String,
    pub subcommand: String,
    pub argument_count: usize,
    pub timeout_ms: u64,
    pub cause: Value,
}

impl TailscaleCommandTimeoutError {
    pub fn message(&self) -> String {
        format!(
            "tailscale {} timed out after {}ms.",
            self.subcommand, self.timeout_ms
        )
    }
}

impl fmt::Display for TailscaleCommandTimeoutError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for TailscaleCommandTimeoutError {}

#[derive(Debug, Clone, PartialEq)]
pub enum TailscaleCommandError {
    Spawn(Box<TailscaleCommandSpawnError>),
    Output(Box<TailscaleCommandOutputError>),
    Exit(Box<TailscaleCommandExitError>),
    Timeout(Box<TailscaleCommandTimeoutError>),
}

impl fmt::Display for TailscaleCommandError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Spawn(error) => error.fmt(formatter),
            Self::Output(error) => error.fmt(formatter),
            Self::Exit(error) => error.fmt(formatter),
            Self::Timeout(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for TailscaleCommandError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Spawn(error) => Some(error),
            Self::Output(error) => Some(error),
            Self::Exit(error) => Some(error),
            Self::Timeout(error) => Some(error),
        }
    }
}

impl From<TailscaleCommandSpawnError> for TailscaleCommandError {
    fn from(error: TailscaleCommandSpawnError) -> Self {
        Self::Spawn(Box::new(error))
    }
}

impl From<TailscaleCommandOutputError> for TailscaleCommandError {
    fn from(error: TailscaleCommandOutputError) -> Self {
        Self::Output(Box::new(error))
    }
}

impl From<TailscaleCommandExitError> for TailscaleCommandError {
    fn from(error: TailscaleCommandExitError) -> Self {
        Self::Exit(Box::new(error))
    }
}

impl From<TailscaleCommandTimeoutError> for TailscaleCommandError {
    fn from(error: TailscaleCommandTimeoutError) -> Self {
        Self::Timeout(Box::new(error))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TailscaleStatusParseError {
    #[serde(
        rename = "_tag",
        skip_deserializing,
        default = "status_parse_error_tag"
    )]
    pub tag: &'static str,
    pub cause: Value,
}

impl TailscaleStatusParseError {
    pub fn message(&self) -> String {
        "Failed to decode tailscale status JSON.".to_string()
    }
}

impl fmt::Display for TailscaleStatusParseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for TailscaleStatusParseError {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TailscaleStatus {
    pub running: Option<bool>,
    /// Narrower than `running == Some(false)`: `tailscale serve` still works while starting.
    pub stopped: bool,
    pub magic_dns_name: Option<String>,
    pub tailnet_ipv4_addresses: Vec<String>,
    pub https_serve_enabled: Option<bool>,
}

fn is_js_whitespace(value: char) -> bool {
    matches!(
        value,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

fn js_parse_int_radix_10(value: &str) -> Option<i64> {
    let value = value.trim_start_matches(is_js_whitespace);
    let (negative, value) = match value.as_bytes().first() {
        Some(b'-') => (true, &value[1..]),
        Some(b'+') => (false, &value[1..]),
        _ => (false, value),
    };
    let digits: String = value
        .chars()
        .take_while(|character| character.is_ascii_digit())
        .collect();
    if digits.is_empty() {
        return None;
    }
    match digits.parse::<i64>() {
        Ok(parsed) => Some(if negative { -parsed } else { parsed }),
        Err(_) if negative => Some(-1_000),
        Err(_) => Some(1_000),
    }
}

pub fn is_tailscale_ipv4_address(address: &str) -> bool {
    let parts: Vec<&str> = address.split('.').collect();
    if parts.len() != 4 {
        return false;
    }
    let mut octets = [0_i64; 4];
    for (index, part) in parts.into_iter().enumerate() {
        let Some(parsed) = js_parse_int_radix_10(part) else {
            return false;
        };
        if !(0..=255).contains(&parsed) {
            return false;
        }
        octets[index] = parsed;
    }
    octets[0] == 100 && (64..=127).contains(&octets[1])
}

fn normalize_magic_dns_name(dns_name: Option<&str>) -> Option<String> {
    let dns_name = dns_name?;
    let trimmed = dns_name.trim_matches(is_js_whitespace);
    let normalized = trimmed.strip_suffix('.').unwrap_or(trimmed);
    if normalized.is_empty() {
        None
    } else {
        Some(normalized.to_string())
    }
}

fn status_parse_error(message: impl Into<String>) -> TailscaleStatusParseError {
    TailscaleStatusParseError {
        tag: "TailscaleStatusParseError",
        cause: json!({ "message": message.into() }),
    }
}

pub fn parse_tailscale_status(
    raw_status_json: &str,
) -> Result<TailscaleStatus, TailscaleStatusParseError> {
    let value: Value = serde_json::from_str(raw_status_json).map_err(|error| {
        status_parse_error(format!("Failed to parse tailscale status JSON: {error}"))
    })?;
    let Value::Object(root) = value else {
        return Err(status_parse_error(
            "Tailscale status JSON must be an object.",
        ));
    };
    let self_object = match root.get("Self") {
        None => None,
        Some(Value::Object(self_object)) => Some(self_object),
        Some(_) => {
            return Err(status_parse_error(
                "Tailscale status Self must be an object.",
            ));
        }
    };

    let tailnet_ipv4_addresses = self_object
        .and_then(|self_object| self_object.get("TailscaleIPs"))
        .and_then(Value::as_array)
        .map(|addresses| {
            addresses
                .iter()
                .filter_map(Value::as_str)
                .filter(|address| is_tailscale_ipv4_address(address))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    let https_serve_enabled = match self_object.and_then(|self_object| self_object.get("CapMap")) {
        None => None,
        Some(Value::Object(capabilities)) => Some(capabilities.contains_key("https")),
        Some(_) => None,
    };

    let running = root
        .get("BackendState")
        .map(|backend_state| backend_state.as_str() == Some("Running"));
    let stopped = root.get("BackendState").and_then(Value::as_str) == Some("Stopped");

    let magic_dns_name = normalize_magic_dns_name(
        self_object
            .and_then(|self_object| self_object.get("DNSName"))
            .and_then(Value::as_str),
    );

    Ok(TailscaleStatus {
        running,
        stopped,
        magic_dns_name,
        tailnet_ipv4_addresses,
        https_serve_enabled,
    })
}

async fn collect_stream(
    stream: BoxStream<'static, Result<Vec<u8>, Value>>,
) -> Result<String, Value> {
    let mut stream = stream;
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        bytes.extend_from_slice(&chunk?);
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn js_string_length(value: &str) -> usize {
    value.encode_utf16().count()
}

pub async fn read_tailscale_output(
    spawner: Arc<dyn ChildProcessSpawner>,
    platform: &str,
    subcommand: TailscaleSubcommand,
    args: &[String],
) -> Result<String, TailscaleCommandError> {
    read_tailscale_output_with_timeout(
        spawner,
        platform,
        subcommand,
        args,
        TAILSCALE_STATUS_TIMEOUT,
    )
    .await
}

async fn read_tailscale_output_with_timeout(
    spawner: Arc<dyn ChildProcessSpawner>,
    platform: &str,
    subcommand: TailscaleSubcommand,
    args: &[String],
    command_timeout: Duration,
) -> Result<String, TailscaleCommandError> {
    let executable = tailscale_command_for_platform(platform).to_string();
    let argument_count = args.len();
    let command_context = || (executable.clone(), subcommand.to_string(), argument_count);

    let run = async {
        let child = spawner
            .spawn(
                executable.clone(),
                args.to_vec(),
                None,
                None,
                false,
                false,
                TAILSCALE_KILL_GRACE.as_millis() as u64,
            )
            .await
            .map_err(|cause| {
                let (executable, subcommand, argument_count) = command_context();
                TailscaleCommandError::Spawn(Box::new(TailscaleCommandSpawnError {
                    tag: "TailscaleCommandSpawnError",
                    executable,
                    subcommand,
                    argument_count,
                    cause,
                }))
            })?;

        let (stdout, stderr, exit_code) = tokio::try_join!(
            collect_stream(child.stdout()),
            collect_stream(child.stderr()),
            async { child.exit_code().await }
        )
        .map_err(|cause| {
            let (executable, subcommand, argument_count) = command_context();
            TailscaleCommandError::Output(Box::new(TailscaleCommandOutputError {
                tag: "TailscaleCommandOutputError",
                executable,
                subcommand,
                argument_count,
                cause,
            }))
        })?;

        if exit_code != 0 {
            let (executable, subcommand, argument_count) = command_context();
            return Err(TailscaleCommandError::Exit(Box::new(
                TailscaleCommandExitError {
                    tag: "TailscaleCommandExitError",
                    executable,
                    subcommand,
                    argument_count,
                    exit_code,
                    stdout_length: Some(js_string_length(&stdout)),
                    stderr_length: js_string_length(&stderr),
                    stderr_diagnostic: stderr_diagnostic_of(&stderr),
                },
            )));
        }

        Ok(stdout)
    };

    match timeout(command_timeout, run).await {
        Ok(result) => result,
        Err(_) => {
            let (executable, subcommand, argument_count) = command_context();
            Err(TailscaleCommandTimeoutError {
                tag: "TailscaleCommandTimeoutError",
                executable,
                subcommand,
                argument_count,
                timeout_ms: command_timeout.as_millis() as u64,
                cause: json!({ "name": "TimeoutError" }),
            }
            .into())
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use futures::future::BoxFuture;
    use futures::stream;
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::process_runner::ChildProcessHandle;

    #[derive(Debug, Clone)]
    struct SpawnCall {
        command: String,
        args: Vec<String>,
        cwd: Option<String>,
        env: Option<HashMap<String, String>>,
        extend_env: bool,
        shell: bool,
        force_kill_after_ms: u64,
    }

    struct FakeHandle {
        stdout: Vec<Result<Vec<u8>, Value>>,
        stderr: Vec<Result<Vec<u8>, Value>>,
        exit_code: Result<i32, Value>,
        pending_stdout: bool,
        pending_exit: bool,
    }

    impl ChildProcessHandle for FakeHandle {
        fn stdout(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
            if self.pending_stdout {
                stream::pending().boxed()
            } else {
                stream::iter(self.stdout.clone()).boxed()
            }
        }

        fn stderr(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
            stream::iter(self.stderr.clone()).boxed()
        }

        fn write_stdin(&self, _input: Vec<u8>) -> BoxFuture<'static, Result<(), Value>> {
            Box::pin(async { Ok(()) })
        }

        fn exit_code(&self) -> BoxFuture<'static, Result<i32, Value>> {
            let exit_code = self.exit_code.clone();
            let pending = self.pending_exit;
            Box::pin(async move {
                if pending {
                    std::future::pending::<()>().await;
                }
                exit_code
            })
        }
    }

    struct FakeSpawner {
        calls: Arc<Mutex<Vec<SpawnCall>>>,
        handle: Arc<FakeHandle>,
        spawn_error: Option<Value>,
    }

    impl ChildProcessSpawner for FakeSpawner {
        fn spawn(
            &self,
            command: String,
            args: Vec<String>,
            cwd: Option<String>,
            env: Option<HashMap<String, String>>,
            extend_env: bool,
            shell: bool,
            force_kill_after_ms: u64,
        ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, Value>> {
            self.calls.lock().unwrap().push(SpawnCall {
                command,
                args,
                cwd,
                env,
                extend_env,
                shell,
                force_kill_after_ms,
            });
            let handle = Arc::clone(&self.handle);
            let spawn_error = self.spawn_error.clone();
            Box::pin(async move {
                if let Some(error) = spawn_error {
                    Err(error)
                } else {
                    Ok(handle as Arc<dyn ChildProcessHandle>)
                }
            })
        }
    }

    fn handle_with(stdout: &str, stderr: &str, exit_code: i32) -> Arc<FakeHandle> {
        Arc::new(FakeHandle {
            stdout: vec![Ok(stdout.as_bytes().to_vec())],
            stderr: vec![Ok(stderr.as_bytes().to_vec())],
            exit_code: Ok(exit_code),
            pending_stdout: false,
            pending_exit: false,
        })
    }

    fn spawner(handle: Arc<FakeHandle>) -> (Arc<FakeSpawner>, Arc<Mutex<Vec<SpawnCall>>>) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let spawner = Arc::new(FakeSpawner {
            calls: Arc::clone(&calls),
            handle,
            spawn_error: None,
        });
        (spawner, calls)
    }

    #[tokio::test]
    async fn parses_status_facts() {
        let status = parse_tailscale_status(
            r#"{"Self":{"DNSName":"desktop.tail.ts.net.","TailscaleIPs":["100.100.100.100","fd7a:115c:a1e0::1","192.168.1.20"]}}"#,
        )
        .expect("status parses");
        assert_eq!(
            status,
            TailscaleStatus {
                running: None,
                stopped: false,
                magic_dns_name: Some("desktop.tail.ts.net".to_string()),
                tailnet_ipv4_addresses: vec!["100.100.100.100".to_string()],
                https_serve_enabled: None,
            }
        );
    }

    #[test]
    fn reads_running_state_and_capability_map() {
        let enabled = parse_tailscale_status(
            r#"{"BackendState":"Running","Self":{"CapMap":{"https":null,"funnel":null}}}"#,
        )
        .expect("status parses");
        assert_eq!(enabled.running, Some(true));
        assert_eq!(enabled.https_serve_enabled, Some(true));

        let disabled = parse_tailscale_status(
            r#"{"BackendState":"Stopped","Self":{"CapMap":{"funnel":null}}}"#,
        )
        .expect("status parses");
        assert_eq!(disabled.running, Some(false));
        assert!(disabled.stopped);
        assert!(!enabled.stopped);
        assert_eq!(disabled.https_serve_enabled, Some(false));

        let old_cli = parse_tailscale_status(r#"{"Self":{"CapMap":[]}}"#).expect("status parses");
        assert_eq!(old_cli.https_serve_enabled, None);
    }

    #[test]
    fn normalizes_magic_dns_name() {
        assert_eq!(
            parse_tailscale_status(r#"{"Self":{"DNSName":"  box.tail.ts.net.  "}}"#)
                .expect("status parses")
                .magic_dns_name,
            Some("box.tail.ts.net".to_string())
        );
        assert_eq!(
            parse_tailscale_status(r#"{"Self":{"DNSName":"."}}"#)
                .expect("status parses")
                .magic_dns_name,
            None
        );
        assert_eq!(
            parse_tailscale_status(r#"{"Self":{"DNSName":3}}"#)
                .expect("status parses")
                .magic_dns_name,
            None
        );
    }

    #[test]
    fn recognizes_tailscale_ipv4_addresses() {
        assert!(is_tailscale_ipv4_address("100.64.0.1"));
        assert!(is_tailscale_ipv4_address("100.127.255.255"));
        assert!(!is_tailscale_ipv4_address("100.63.255.255"));
        assert!(!is_tailscale_ipv4_address("100.128.0.0"));
        assert!(!is_tailscale_ipv4_address("101.64.0.1"));
        assert!(!is_tailscale_ipv4_address("100.64.0"));
        assert!(!is_tailscale_ipv4_address("100.64.0.256"));
        assert!(!is_tailscale_ipv4_address("100.64.0.-1"));
        assert!(!is_tailscale_ipv4_address("100.64.0.1.2"));
        assert!(is_tailscale_ipv4_address("100.64.0.1junk"));
        assert!(is_tailscale_ipv4_address(" 100. 64.0.1"));
    }

    #[test]
    fn rejects_invalid_status_json() {
        let parse_error = parse_tailscale_status("{not-json").expect_err("invalid JSON fails");
        assert_eq!(
            parse_error.message(),
            "Failed to decode tailscale status JSON."
        );
        assert!(parse_tailscale_status("null").is_err());
        assert!(parse_tailscale_status(r#"{"Self":null}"#).is_err());
    }

    #[test]
    fn diagnoses_stderr_without_quoting_it() {
        assert_eq!(stderr_diagnostic_of(" \n"), None);
        assert_eq!(
            stderr_diagnostic_of("handler does not exist"),
            Some(TailscaleStderrDiagnostic::NoExistingHandler)
        );
        assert_eq!(
            stderr_diagnostic_of("not logged in tskey-auth-secret-token-value"),
            Some(TailscaleStderrDiagnostic::NotLoggedIn)
        );
        assert_eq!(
            stderr_diagnostic_of("failed to connect to local tailscale:\nconnection refused"),
            Some(TailscaleStderrDiagnostic::NotRunning)
        );
        assert_eq!(
            stderr_diagnostic_of("permission denied"),
            Some(TailscaleStderrDiagnostic::PermissionDenied)
        );
        assert_eq!(
            stderr_diagnostic_of("doesn't support connecting to remote destinations"),
            Some(TailscaleStderrDiagnostic::UnsupportedTarget)
        );
        assert_eq!(
            stderr_diagnostic_of("surprise"),
            Some(TailscaleStderrDiagnostic::Unknown)
        );
    }

    #[tokio::test]
    async fn spawns_platform_command_with_kill_grace() {
        let (fake, calls) = spawner(handle_with("ok", "", 0));
        let args = vec!["status".to_string(), "--json".to_string()];
        let output = read_tailscale_output(fake, "win32", TailscaleSubcommand::Status, &args)
            .await
            .expect("output reads");
        assert_eq!(output, "ok");

        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        let call = &calls[0];
        assert_eq!(call.command, "tailscale.exe");
        assert_eq!(call.args, args);
        assert_eq!(call.cwd, None);
        assert_eq!(call.env, None);
        assert!(!call.extend_env);
        assert!(!call.shell);
        assert_eq!(call.force_kill_after_ms, 500);
    }

    #[tokio::test]
    async fn keeps_nonzero_exit_diagnostics_structured() {
        let secret = "tskey-auth-secret-token-value";
        let stderr = format!("not logged in {secret}");
        let (fake, _) = spawner(handle_with("", &stderr, 7));
        let args = vec!["status".to_string(), "--json".to_string()];
        let error = read_tailscale_output(fake, "linux", TailscaleSubcommand::Status, &args)
            .await
            .expect_err("nonzero exit fails");

        let TailscaleCommandError::Exit(error) = error else {
            panic!("expected exit error");
        };
        assert_eq!(error.executable, "tailscale");
        assert_eq!(error.subcommand, "status");
        assert_eq!(error.argument_count, 2);
        assert_eq!(error.exit_code, 7);
        assert_eq!(error.stdout_length, Some(0));
        assert_eq!(error.stderr_length, stderr.len());
        assert_eq!(error.message(), "tailscale status exited with code 7.");
        assert_eq!(
            error.stderr_diagnostic,
            Some(TailscaleStderrDiagnostic::NotLoggedIn)
        );
        let serialized = serde_json::to_value(&error).expect("serializes");
        assert_eq!(serialized["_tag"], "TailscaleCommandExitError");
        assert!(serialized.get("command").is_none());
        assert!(serialized.get("stderr").is_none());
        assert!(!serialized.to_string().contains(secret));
    }

    #[tokio::test]
    async fn maps_spawn_failure_to_typed_error() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let fake = Arc::new(FakeSpawner {
            calls,
            handle: handle_with("", "", 0),
            spawn_error: Some(json!({"code": "ENOTDIR"})),
        });
        let error = read_tailscale_output(
            fake,
            "linux",
            TailscaleSubcommand::Serve,
            &["serve".to_string()],
        )
        .await
        .expect_err("spawn error fails");

        let TailscaleCommandError::Spawn(error) = error else {
            panic!("expected spawn error");
        };
        assert_eq!(error.executable, "tailscale");
        assert_eq!(error.subcommand, "serve");
        assert_eq!(error.argument_count, 1);
        assert_eq!(error.cause, json!({"code": "ENOTDIR"}));
        assert_eq!(error.message(), "Failed to spawn tailscale serve.");
    }

    #[tokio::test]
    async fn maps_stream_failure_to_output_error() {
        let handle = Arc::new(FakeHandle {
            stdout: vec![Err(json!({"name": "ReadError"}))],
            stderr: Vec::new(),
            exit_code: Ok(0),
            pending_stdout: false,
            pending_exit: false,
        });
        let (fake, _) = spawner(handle);
        let error = read_tailscale_output(
            fake,
            "linux",
            TailscaleSubcommand::Debug,
            &["debug".to_string()],
        )
        .await
        .expect_err("stream error fails");

        let TailscaleCommandError::Output(error) = error else {
            panic!("expected output error");
        };
        assert_eq!(error.cause, json!({"name": "ReadError"}));
        assert_eq!(
            error.message(),
            "Failed to read output from tailscale debug."
        );
    }

    #[tokio::test]
    async fn times_out_with_command_context() {
        let handle = Arc::new(FakeHandle {
            stdout: Vec::new(),
            stderr: Vec::new(),
            exit_code: Ok(0),
            pending_stdout: true,
            pending_exit: false,
        });
        let (fake, _) = spawner(handle);
        let error = read_tailscale_output_with_timeout(
            fake,
            "linux",
            TailscaleSubcommand::Status,
            &["status".to_string(), "--json".to_string()],
            Duration::from_millis(20),
        )
        .await
        .expect_err("timeout fails");

        let TailscaleCommandError::Timeout(error) = error else {
            panic!("expected timeout error");
        };
        assert_eq!(error.executable, "tailscale");
        assert_eq!(error.subcommand, "status");
        assert_eq!(error.argument_count, 2);
        assert_eq!(error.timeout_ms, 20);
        assert_eq!(error.message(), "tailscale status timed out after 20ms.");
    }
}
