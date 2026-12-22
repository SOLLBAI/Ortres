#![allow(dead_code)]

//! Port of `packages/provider-muse/src/server/sdk.ts` (260 lines).
//!
//! Declarations: `MuseSdkError`, `MuseSdkHost`, `MuseLaunch`,
//! `MuseSdkHostOptions`, `makeMuseEnvironment`, `museVerbatimPath`,
//! `museCanonicalPath`, `museWorkspaceRoot`, `windowsEnvironmentValue`,
//! `museLaunch`, `museApprovalMode`, `musePermissionProfile`, `museServeArgs`,
//! `museInitializeParams`, `createMuseSdkHost`, `createMuseSdkHostEffect`.
//! Depends on the `HostProcess` (#1944), `shell` (#2120–#2191), and
//! `envTrampoline` (#2113) ports. The `@muse-code/sdk` connection is modelled
//! over injected traits; Effects become futures.

use std::collections::HashMap;
use std::future::Future;

use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `MuseSdkError` (`Schema.TaggedError`): `operation` + defect `cause`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MuseSdkError {
    pub operation: String,
    pub cause: String,
}

impl MuseSdkError {
    pub fn new(operation: &str, cause: impl Into<String>) -> Self {
        Self {
            operation: operation.to_string(),
            cause: cause.into(),
        }
    }

    pub fn message(&self) -> String {
        format!("Muse SDK {} failed.", self.operation)
    }
}

impl std::fmt::Display for MuseSdkError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for MuseSdkError {}

/// `MuseLaunch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MuseLaunch {
    pub command: String,
    pub args: Vec<String>,
}

/// `MuseSdkHostOptions` (fields this part reads).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MuseSdkHostOptions {
    pub binary_path: String,
    pub launch_args: Option<Vec<String>>,
    pub launch: Option<MuseLaunch>,
    pub cwd: Option<String>,
    pub environment: Option<HashMap<String, String>>,
    pub runtime_mode: Option<String>,
    pub read_only: Option<bool>,
    /// Read-only generation needs session logging for turn/item notifications.
    pub session_logging: Option<bool>,
    pub startup_timeout_ms: Option<u64>,
}

/// `MuseSdkHost` (connection surface as an injected trait object).
pub struct MuseSdkHost {
    pub granted_capabilities: Vec<String>,
    pub muse_home: Option<String>,
    pub stderr_tail: Arc<dyn Fn() -> Vec<String> + Send + Sync>,
    pub close: Arc<dyn Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>,
}

impl std::fmt::Debug for MuseSdkHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MuseSdkHost")
            .field("granted_capabilities", &self.granted_capabilities)
            .field("muse_home", &self.muse_home)
            .field("stderr_tail", &"<fn>")
            .field("close", &"<fn>")
            .finish()
    }
}

pub fn make_muse_environment(environment: &HashMap<String, String>) -> HashMap<String, String> {
    let mut next: HashMap<String, String> = environment
        .iter()
        .filter(|(key, _)| key.to_uppercase() != "META_API_KEY")
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    next.insert("MUSE_NO_AUTO_UPDATE".to_string(), "1".to_string());
    next
}

pub fn muse_verbatim_path(path: &str) -> String {
    if path.starts_with(r"\\?\") {
        path.to_string()
    } else if let Some(rest) = path.strip_prefix("\\\\") {
        format!(r"\\?\UNC\{rest}")
    } else {
        format!(r"\\?\{path}")
    }
}

/// Native realpath corrects filesystem case as well as resolving symlinks.
pub fn muse_canonical_path(path: &str) -> String {
    match std::fs::canonicalize(path) {
        Ok(real) => real.to_string_lossy().into_owned(),
        Err(_) => path.to_string(),
    }
}

/// Windows turn roots need verbatim form; launch cmd.exe with the plain canonical path.
pub fn muse_workspace_root(path: &str, platform: &str) -> String {
    if platform != "win32" {
        return muse_canonical_path(path);
    }
    let canonical = match std::fs::canonicalize(path) {
        Ok(real) => real.to_string_lossy().into_owned(),
        // A verbatim path takes `/` literally, so an unresolved root needs Windows separators.
        Err(_) => path.replace('/', "\\"),
    };
    muse_verbatim_path(&canonical)
}

pub fn windows_environment_value(
    environment: &HashMap<String, String>,
    name: &str,
) -> Option<String> {
    environment
        .iter()
        .find(|(candidate, _)| candidate.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.clone())
}

/// Executable-resolution slice for `muse_launch`.
pub type ResolveExecutableFn =
    dyn Fn(&str, &str, &HashMap<String, String>) -> Option<String> + Sync;

/// Resolve Windows launchers with PATHEXT and run .cmd/.bat under cmd.exe; SDK spawn has no shell.
pub fn muse_launch(
    binary_path: &str,
    platform: &str,
    environment: &HashMap<String, String>,
    resolve_executable: &ResolveExecutableFn,
) -> MuseLaunch {
    if platform != "win32" {
        return MuseLaunch {
            command: binary_path.to_string(),
            args: Vec::new(),
        };
    }
    let resolved = resolve_executable(binary_path, "win32", environment)
        .unwrap_or_else(|| binary_path.to_string());
    if !is_cmd_or_bat(&resolved) {
        return MuseLaunch {
            command: resolved,
            args: Vec::new(),
        };
    }
    let system_root = windows_environment_value(environment, "SystemRoot");
    let command = windows_environment_value(environment, "ComSpec").unwrap_or_else(|| {
        system_root
            .map(|root| format!("{root}\\System32\\cmd.exe"))
            .unwrap_or_else(|| "cmd.exe".to_string())
    });
    // /d prevents AutoRun stdout; bare @ preserves quoted paths that cmd /c would unquote.
    let args = if resolved.contains(' ') || resolved.contains('\t') {
        vec![
            "/d".to_string(),
            "/c".to_string(),
            "@".to_string(),
            resolved,
        ]
    } else {
        vec![
            "/d".to_string(),
            "/c".to_string(),
            escape_cmd_metacharacters(&resolved),
        ]
    };
    MuseLaunch { command, args }
}

fn is_cmd_or_bat(path: &str) -> bool {
    let lowered = path.to_lowercase();
    lowered.ends_with(".cmd") || lowered.ends_with(".bat")
}

fn escape_cmd_metacharacters(path: &str) -> String {
    let mut out = String::new();
    for character in path.chars() {
        if matches!(character, '(' | ')' | '&' | '<' | '>' | '@' | '^' | '|') {
            out.push('^');
        }
        out.push(character);
    }
    out
}

pub fn muse_approval_mode(runtime_mode: &str) -> &'static str {
    if runtime_mode == "full-access" {
        "allowAll"
    } else {
        "promptUnmatched"
    }
}

// Select explicitly; Muse defaults may let an AI reviewer decide approvals.
pub fn muse_permission_profile(runtime_mode: &str) -> &'static str {
    if runtime_mode == "full-access" {
        ":unrestricted"
    } else {
        ":ask-me"
    }
}

pub fn muse_serve_args(
    read_only: Option<bool>,
    session_logging: Option<bool>,
    runtime_mode: Option<&str>,
) -> Vec<String> {
    let mut args = vec!["serve".to_string()];
    if read_only == Some(true) {
        args.push("--disable-shell".to_string());
        args.push("--disable-write".to_string());
        if session_logging != Some(true) {
            args.push("--no-session-log".to_string());
        }
    } else {
        args.push("--trust-workspace".to_string());
        if runtime_mode == Some("full-access") {
            args.push("--disable-sandbox".to_string());
        }
    }
    args
}

pub fn muse_initialize_params(read_only: bool) -> Value {
    serde_json::json!({
        "clientInfo": { "name": "t3_code", "title": "Ortres", "version": "1" },
        "capabilities": {
            "requestedCapabilities": if read_only { Vec::<String>::new() } else { vec!["sessionMcp".to_string()] },
        },
    })
}

/// The spawned connection (`spawnMspConnection` result surface this part uses).
pub struct SpawnedMuseConnection {
    pub initialize: Pin<Box<dyn Future<Output = Result<InitializeResult, String>> + Send>>,
    pub close: Arc<dyn Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>,
    pub stderr_tail: Arc<dyn Fn() -> Vec<String> + Send + Sync>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InitializeResult {
    #[serde(rename = "grantedCapabilities", default)]
    pub granted_capabilities: Vec<String>,
    #[serde(rename = "schema", default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<InitializeSchema>,
    #[serde(rename = "museHome", default, skip_serializing_if = "Option::is_none")]
    pub muse_home: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InitializeSchema {
    pub version: i64,
}

/// `spawnMspConnection` equivalent injected into `createMuseSdkHost`.
pub type SpawnMuseFn = Arc<dyn Fn(MuseSpawnInput) -> SpawnedMuseConnection + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MuseSpawnInput {
    pub command: String,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub env: HashMap<String, String>,
    pub shutdown_timeout_ms: u64,
}

/// Owns cleanup before the handshake, even if initialize never replies.
pub async fn create_muse_sdk_host(
    options: MuseSdkHostOptions,
    spawn: SpawnMuseFn,
    initialize_params: Value,
    startup_timeout_ms: Option<u64>,
) -> Result<MuseSdkHost, MuseSdkError> {
    let _ = initialize_params;
    let startup_timeout = Duration::from_millis(
        startup_timeout_ms
            .or(options.startup_timeout_ms)
            .unwrap_or(20_000),
    );
    let launch = options.launch.clone().unwrap_or(MuseLaunch {
        command: options.binary_path.clone(),
        args: Vec::new(),
    });
    let mut args = launch.args.clone();
    if let Some(extra) = &options.launch_args {
        args.extend(extra.iter().cloned());
    }
    args.extend(muse_serve_args(
        options.read_only,
        options.session_logging,
        options.runtime_mode.as_deref(),
    ));
    let spawned = spawn(MuseSpawnInput {
        command: launch.command,
        args,
        cwd: options.cwd.clone(),
        env: options
            .environment
            .clone()
            .unwrap_or_else(|| make_muse_environment(&current_environment())),
        shutdown_timeout_ms: 10_000,
    });
    let close = Arc::clone(&spawned.close);
    let result = tokio::time::timeout(startup_timeout, spawned.initialize)
        .await
        .unwrap_or_else(|_| Err("Muse SDK initialization timed out.".to_string()));
    match result {
        Ok(initialized) => {
            if initialized
                .schema
                .as_ref()
                .is_none_or(|schema| schema.version != 1)
            {
                close().await;
                return Err(MuseSdkError::new(
                    "start",
                    "Muse SDK returned an unsupported protocol envelope version.",
                ));
            }
            Ok(MuseSdkHost {
                granted_capabilities: initialized.granted_capabilities,
                muse_home: initialized.muse_home,
                stderr_tail: spawned.stderr_tail,
                close: spawned.close,
            })
        }
        Err(cause) => {
            close().await;
            Err(MuseSdkError::new("start", cause))
        }
    }
}

fn current_environment() -> HashMap<String, String> {
    std::env::vars().collect()
}

/// Env-trampoline launch slice.
pub type EnvTrampolineFn = dyn Fn(&str, &[String], Option<&str>) -> Option<MuseLaunch> + Sync;

/// `createMuseSdkHostEffect` (lines 227–260): resolves the launch, routes cwd through env on Linux.
pub async fn create_muse_sdk_host_effect(
    options: MuseSdkHostOptions,
    platform: &str,
    supports_env_chdir: bool,
    env_trampoline: &EnvTrampolineFn,
    spawn: SpawnMuseFn,
    initialize_params: Value,
    resolve_executable: &ResolveExecutableFn,
) -> Result<MuseSdkHost, MuseSdkError> {
    let native = match &options.launch {
        Some(launch) => launch.clone(),
        None => muse_launch(
            &options.binary_path,
            platform,
            options
                .environment
                .as_ref()
                .unwrap_or(&current_environment()),
            resolve_executable,
        ),
    };
    // The Muse SDK hands libuv the cwd and the PATH search, which freeze the server while a
    // mount under either hangs; `env` does both in the child.
    let through_env = if platform == "linux" && supports_env_chdir {
        env_trampoline(&native.command, &native.args, options.cwd.as_deref())
    } else {
        None
    };
    let mut host_options = options.clone();
    if let Some(through_env) = through_env {
        host_options.cwd = None;
        host_options.launch = Some(through_env);
    } else {
        host_options.launch = Some(native);
    }
    create_muse_sdk_host(host_options, spawn, initialize_params, None).await
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    // TS: "selects full access explicitly and keeps other runtime modes sandboxed"
    #[test]
    fn approval_modes_and_permission_profiles() {
        assert_eq!(muse_approval_mode("full-access"), "allowAll");
        assert_eq!(muse_approval_mode("approval-required"), "promptUnmatched");
        assert_eq!(muse_approval_mode("auto"), "promptUnmatched");
        assert_eq!(muse_permission_profile("full-access"), ":unrestricted");
        assert_eq!(muse_permission_profile("auto-accept-edits"), ":ask-me");
    }

    #[test]
    fn serve_args_and_initialize_params() {
        assert_eq!(
            muse_serve_args(Some(true), None, None),
            [
                "serve",
                "--disable-shell",
                "--disable-write",
                "--no-session-log"
            ]
        );
        assert_eq!(
            muse_serve_args(Some(true), Some(true), None),
            ["serve", "--disable-shell", "--disable-write"]
        );
        assert_eq!(
            muse_serve_args(Some(false), None, Some("full-access")),
            ["serve", "--trust-workspace", "--disable-sandbox"]
        );
        assert_eq!(
            muse_serve_args(None, None, Some("approval-required")),
            ["serve", "--trust-workspace"]
        );
        let params = muse_initialize_params(false);
        assert_eq!(params["clientInfo"]["name"], serde_json::json!("t3_code"));
        assert_eq!(params["clientInfo"]["version"], serde_json::json!("1"));
        assert_eq!(
            params["capabilities"]["requestedCapabilities"],
            serde_json::json!(["sessionMcp"])
        );
        assert_eq!(
            muse_initialize_params(true)["capabilities"]["requestedCapabilities"],
            serde_json::json!([])
        );
    }

    #[test]
    fn environment_strips_meta_api_key_and_disables_updates() {
        let env: HashMap<String, String> = HashMap::from([
            ("META_API_KEY".to_string(), "secret".to_string()),
            ("meta_api_key".to_string(), "secret2".to_string()),
            ("PATH".to_string(), "/usr/bin".to_string()),
        ]);
        let made = make_muse_environment(&env);
        assert!(!made.contains_key("META_API_KEY"));
        assert!(!made.contains_key("meta_api_key"));
        assert_eq!(
            made.get("MUSE_NO_AUTO_UPDATE").map(String::as_str),
            Some("1")
        );
        assert_eq!(made.get("PATH").map(String::as_str), Some("/usr/bin"));
    }

    #[test]
    fn verbatim_paths_and_windows_env_lookup() {
        assert_eq!(muse_verbatim_path(r"\\?\C:\ws"), r"\\?\C:\ws");
        assert_eq!(
            muse_verbatim_path(r"\\server\share\ws"),
            r"\\?\UNC\server\share\ws"
        );
        assert_eq!(muse_verbatim_path("C:\\ws"), r"\\?\C:\ws");
        let env: HashMap<String, String> =
            HashMap::from([("systemroot".to_string(), "C:\\Windows".to_string())]);
        assert_eq!(
            windows_environment_value(&env, "SystemRoot").as_deref(),
            Some("C:\\Windows")
        );
        assert_eq!(windows_environment_value(&env, "ComSpec"), None);
    }

    // TS: "writes Windows paths in their verbatim form" + museLaunch branches
    #[test]
    fn muse_launch_passthrough_and_cmd_shims() {
        let never = |_: &str, _: &str, _: &HashMap<String, String>| None;
        let plain = muse_launch("muse", "darwin", &HashMap::new(), &never);
        assert_eq!(plain.command, "muse");
        assert!(plain.args.is_empty());

        let env: HashMap<String, String> =
            HashMap::from([("SystemRoot".to_string(), "C:\\Windows".to_string())]);
        let resolve =
            |_: &str, _: &str, _: &HashMap<String, String>| Some("C:\\tools\\muse.cmd".to_string());
        let shim = muse_launch("muse", "win32", &env, &resolve);
        assert_eq!(shim.command, r"C:\Windows\System32\cmd.exe");
        assert_eq!(shim.args, ["/d", "/c", r"C:\tools\muse.cmd"]);

        let spaced = muse_launch(
            "muse",
            "win32",
            &env,
            &|_: &str, _: &str, _: &HashMap<String, String>| {
                Some("C:\\My Tools\\muse.cmd".to_string())
            },
        );
        assert_eq!(spaced.args, ["/d", "/c", "@", r"C:\My Tools\muse.cmd"]);

        let metachars = muse_launch(
            "muse",
            "win32",
            &env,
            &|_: &str, _: &str, _: &HashMap<String, String>| {
                Some("C:\\tools\\muse&x.cmd".to_string())
            },
        );
        assert_eq!(metachars.args[2], r"C:\tools\muse^&x.cmd");
    }

    #[tokio::test]
    async fn create_host_rejects_unsupported_envelope_and_closes() {
        let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let closed_clone = Arc::clone(&closed);
        let spawn: SpawnMuseFn = Arc::new(move |input| {
            assert_eq!(input.shutdown_timeout_ms, 10_000);
            assert!(input.args.contains(&"serve".to_string()));
            let closed_inner = Arc::clone(&closed_clone);
            SpawnedMuseConnection {
                initialize: Box::pin(async {
                    Ok(InitializeResult {
                        granted_capabilities: vec!["sessionMcp".to_string()],
                        schema: Some(InitializeSchema { version: 2 }),
                        muse_home: None,
                    })
                }),
                close: Arc::new(move || {
                    let closed_inner = Arc::clone(&closed_inner);
                    Box::pin(async move {
                        closed_inner.store(true, std::sync::atomic::Ordering::SeqCst);
                    })
                }),
                stderr_tail: Arc::new(Vec::new),
            }
        });
        let error = create_muse_sdk_host(
            MuseSdkHostOptions {
                binary_path: "muse".to_string(),
                ..Default::default()
            },
            spawn,
            muse_initialize_params(false),
            None::<u64>,
        )
        .await
        .expect_err("unsupported envelope");
        assert_eq!(error.operation, "start");
        assert_eq!(
            error.cause,
            "Muse SDK returned an unsupported protocol envelope version."
        );
        assert!(closed.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(error.message(), "Muse SDK start failed.");
    }
}
