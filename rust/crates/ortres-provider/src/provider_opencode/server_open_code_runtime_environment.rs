#![allow(dead_code)]

//! Port of the `OpenCodeRuntime.ts` environment/spawn-planning group
//! (lines 511–520 runtime services + `resolveCommand`, 522–572
//! `runOpenCodeCommand` planning, 574–586 SDK client headers, 588–629
//! `startServerAttempt` launch planning). Slice 20 of #1432 (C8).
//! Process spawn, port allocation, scope finalizers, ledger tracking, and
//! readiness probing remain injected execution slices (later sub-slices);
//! this group ports the pure environment/argument decisions.

use std::collections::HashMap;

use crate::provider_opencode::server_open_code_runtime::{
    DEFAULT_HOSTNAME, DEFAULT_OPENCODE_SERVER_TIMEOUT_MS, OpenCodeRuntimeError,
    resolve_open_code_config_content, resolve_open_code_server_password,
};

/// Environment map shape (`NodeJS.ProcessEnv`): `None` = unset/deleted.
pub type ProcessEnv = HashMap<String, Option<String>>;

/// `resolveProviderProbeTimeoutMs` (`snapshotProbe` lines 48–59): overrides
/// only extend, capped at signed 32-bit.
pub fn resolve_provider_probe_timeout_ms(
    provider: &str,
    default_timeout_ms: u64,
    environment: Option<&HashMap<String, Option<String>>>,
) -> u64 {
    let key = format!("ORTRES_{}_PROBE_TIMEOUT_MS", provider.to_uppercase());
    let parsed = environment
        .and_then(|env| env.get(&key))
        .and_then(|value| value.as_ref())
        .and_then(|value| value.parse::<i64>().ok());
    match parsed {
        Some(timeout_ms)
            if timeout_ms > default_timeout_ms as i64 && timeout_ms <= 2_147_483_647 =>
        {
            timeout_ms as u64
        }
        _ => default_timeout_ms,
    }
}

/// `resolveCommand` options (`OpenCodeRuntime.ts` lines 518–520): npm's
/// Windows shim lets the child escape libuv kill-on-close, so its executable
/// runs directly (`bypassNpmShim: true`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolveCommandOptions {
    pub bypass_npm_shim: bool,
}

/// `runOpenCodeCommand` spawn plan (lines 522–572): detached off-win32,
/// shell from resolution, env as given (extendEnv only when unset).
#[derive(Debug, Clone, PartialEq)]
pub struct RunCommandPlan {
    pub command: String,
    pub args: Vec<String>,
    pub shell: Option<String>,
    pub detached: bool,
    pub cwd: Option<String>,
    pub env: Option<ProcessEnv>,
    pub extend_env: bool,
}

/// Plan a one-shot command run (lines 526–533).
pub fn plan_run_command(
    platform: &str,
    resolved_command: &str,
    resolved_args: &[String],
    resolved_shell: Option<String>,
    cwd: Option<&str>,
    environment: Option<&ProcessEnv>,
) -> RunCommandPlan {
    RunCommandPlan {
        command: resolved_command.to_string(),
        args: resolved_args.to_vec(),
        shell: resolved_shell,
        detached: platform != "win32",
        cwd: cwd.map(str::to_string),
        env: environment.cloned(),
        extend_env: environment.is_none(),
    }
}

/// `isWindowsCommandNotFound` in provider-core's `snapshotProbe.ts`. A `.` in its patterns is any
/// one character.
pub fn is_windows_command_not_found(platform: &str, code: i64, stderr: &str) -> bool {
    const PATTERNS: [&str; 6] = [
        "is not recognized as an internal or external command",
        "n.o . reconhecido como um comando interno",
        "non . riconosciuto come comando interno o esterno",
        "n.est pas reconnu en tant que commande interne",
        "no se reconoce como un comando interno o externo",
        "wird nicht als interner oder externer befehl",
    ];
    if platform != "win32" {
        return false;
    }
    if code == 9009 {
        return true;
    }
    let text: Vec<char> = stderr.chars().map(|c| c.to_ascii_lowercase()).collect();
    PATTERNS.iter().any(|pattern| {
        let pattern: Vec<char> = pattern.chars().collect();
        text.windows(pattern.len()).any(|window| {
            window.iter().zip(&pattern).all(|(actual, expected)| {
                actual == expected || (*expected == '.' && !matches!(actual, '\n' | '\r'))
            })
        })
    })
}

/// `runOpenCodeCommand` not-found error (lines 549–554).
pub fn command_not_found_error(binary_path: &str) -> OpenCodeRuntimeError {
    OpenCodeRuntimeError::new("runOpenCodeCommand", format!("spawn {binary_path} ENOENT"))
}

/// `runOpenCodeCommand` failure wrapper (lines 561–571).
pub fn command_failure_error(
    binary_path: &str,
    args: &[String],
    detail: &str,
) -> OpenCodeRuntimeError {
    OpenCodeRuntimeError::new(
        "runOpenCodeCommand",
        format!(
            "Failed to execute '{} {}': {detail}",
            binary_path,
            args.join(" ")
        ),
    )
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut result = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        result.push(TABLE[(triple >> 18) as usize & 63] as char);
        result.push(TABLE[(triple >> 12) as usize & 63] as char);
        result.push(if chunk.len() > 1 {
            TABLE[(triple >> 6) as usize & 63] as char
        } else {
            '='
        });
        result.push(if chunk.len() > 2 {
            TABLE[triple as usize & 63] as char
        } else {
            '='
        });
    }
    result
}

/// `createOpenCodeSdkClient` headers (lines 574–586): Basic auth only when a
/// password is set; `throwOnError: true` always.
pub fn sdk_client_headers(server_password: Option<&str>) -> Vec<(String, String)> {
    match server_password {
        Some(password) => vec![(
            "Authorization".to_string(),
            format!(
                "Basic {}",
                base64_encode(format!("opencode:{password}").as_bytes())
            ),
        )],
        None => Vec::new(),
    }
}

/// `startServerAttempt` planning (lines 593–629): hostname/port/timeout
/// resolution, serve args, launch env, and generated-password fallback.
/// `generated_password` is the `SecureRandom`+`Base64Url` slice output.
#[derive(Debug, Clone, PartialEq)]
pub struct ServerStartPlan {
    pub hostname: String,
    pub port: i64,
    pub timeout_ms: u64,
    pub args: Vec<String>,
    pub server_password: String,
    pub env: ProcessEnv,
    pub extend_env: bool,
    pub detached: bool,
}

/// Plan a server start (lines 593–650). `inherited_environment` stands in for
/// `process.env` in the config/password resolvers.
#[allow(clippy::too_many_arguments)]
pub fn plan_server_start(
    platform: &str,
    hostname: Option<&str>,
    port: Option<i64>,
    allocated_port: i64,
    timeout_ms: Option<u64>,
    environment: Option<&ProcessEnv>,
    inherited_environment: &ProcessEnv,
    server_password: Option<&str>,
    generated_password: &str,
) -> ServerStartPlan {
    let hostname = hostname.unwrap_or(DEFAULT_HOSTNAME).to_string();
    let port = port.unwrap_or(allocated_port);
    let timeout_ms = timeout_ms.unwrap_or_else(|| {
        resolve_provider_probe_timeout_ms(
            "opencode",
            DEFAULT_OPENCODE_SERVER_TIMEOUT_MS,
            environment,
        )
    });
    let args = vec![
        "serve".to_string(),
        format!("--hostname={hostname}"),
        format!("--port={port}"),
    ];
    // A server T3 starts always has a password; without a configured one it is generated.
    let resolved_password = resolve_open_code_server_password(
        false,
        server_password,
        environment,
        inherited_environment,
    );
    let server_password = match resolved_password {
        Some(password) if !password.is_empty() => password,
        _ => generated_password.to_string(),
    };
    let mut env: ProcessEnv = environment.cloned().unwrap_or_default();
    env.insert(
        "OPENCODE_SERVER_PASSWORD".to_string(),
        Some(server_password.clone()),
    );
    // Kilo CLI reads its own names; the client always signs in as `opencode`.
    env.insert(
        "KILO_SERVER_PASSWORD".to_string(),
        Some(server_password.clone()),
    );
    env.insert(
        "KILO_SERVER_USERNAME".to_string(),
        Some("opencode".to_string()),
    );
    // Set explicitly: extendEnv is false whenever input.environment is provided.
    let config_content = resolve_open_code_config_content(environment, inherited_environment);
    env.insert("OPENCODE_CONFIG_CONTENT".to_string(), Some(config_content));
    ServerStartPlan {
        hostname,
        port,
        timeout_ms,
        args,
        server_password,
        env,
        extend_env: environment.is_none(),
        detached: platform != "win32",
    }
}

/// `connectToOpenCodeServer` planning constants (lines 340–349): external
/// servers never get a generated password and keep their own env.
pub fn external_server_password(
    server_password: Option<&str>,
    environment: Option<&ProcessEnv>,
    inherited_environment: &ProcessEnv,
) -> Option<String> {
    resolve_open_code_server_password(true, server_password, environment, inherited_environment)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    // TS: resolveProviderProbeTimeoutMs (snapshotProbe lines 48-59).
    #[test]
    fn probe_timeout_only_extends() {
        let env: ProcessEnv = HashMap::from([(
            "ORTRES_OPENCODE_PROBE_TIMEOUT_MS".to_string(),
            Some("20000".to_string()),
        )]);
        assert_eq!(
            resolve_provider_probe_timeout_ms("opencode", 30_000, Some(&env)),
            30_000
        );
        assert_eq!(
            resolve_provider_probe_timeout_ms("opencode", 10_000, Some(&env)),
            20_000
        );
        assert_eq!(
            resolve_provider_probe_timeout_ms("opencode", 10_000, None),
            10_000
        );
        let huge: ProcessEnv = HashMap::from([(
            "ORTRES_OPENCODE_PROBE_TIMEOUT_MS".to_string(),
            Some("9999999999".to_string()),
        )]);
        assert_eq!(
            resolve_provider_probe_timeout_ms("opencode", 10_000, Some(&huge)),
            10_000
        );
    }

    // TS: plan_run_command detached/env decisions (lines 526-533).
    #[test]
    fn run_command_planning() {
        let linux = plan_run_command(
            "linux",
            "opencode",
            &["--version".to_string()],
            None,
            None,
            None,
        );
        assert!(linux.detached);
        assert!(linux.extend_env);
        assert_eq!(linux.env, None);
        let win_env: ProcessEnv = HashMap::from([("A".to_string(), Some("1".to_string()))]);
        let win = plan_run_command(
            "win32",
            "opencode.exe",
            &["--version".to_string()],
            Some("cmd".to_string()),
            Some("/work"),
            Some(&win_env),
        );
        assert!(!win.detached);
        assert!(!win.extend_env);
        assert_eq!(win.cwd.as_deref(), Some("/work"));
        assert_eq!(win.shell.as_deref(), Some("cmd"));
    }

    // TS: isWindowsCommandNotFound + not-found error (lines 549-554).
    #[test]
    fn windows_not_found_classification() {
        assert!(is_windows_command_not_found("win32", 9009, ""));
        assert!(is_windows_command_not_found(
            "win32",
            1,
            "'opencode' Is Not Recognized as an internal or external command"
        ));
        assert!(!is_windows_command_not_found(
            "win32",
            127,
            "spawn opencode ENOENT"
        ));
        assert!(!is_windows_command_not_found("linux", 9009, ""));
        let error = command_not_found_error("opencode");
        assert_eq!(error.operation, "runOpenCodeCommand");
        assert_eq!(error.detail, "spawn opencode ENOENT");
        let failed = command_failure_error("opencode", &["serve".to_string()], "boom");
        assert_eq!(failed.detail, "Failed to execute 'opencode serve': boom");
    }

    // TS: SDK client basic-auth header (lines 574-586).
    #[test]
    fn sdk_client_headers_basic_auth() {
        assert!(sdk_client_headers(None).is_empty());
        let headers = sdk_client_headers(Some("secret"));
        assert_eq!(headers.len(), 1);
        assert_eq!(headers[0].0, "Authorization");
        // base64("opencode:secret") with padding, UTF-8.
        assert_eq!(headers[0].1, "Basic b3BlbmNvZGU6c2VjcmV0");
        // Non-ASCII passwords encode as UTF-8 bytes.
        let unicode = sdk_client_headers(Some("päss"));
        assert!(!unicode[0].1.contains("päss"));
    }

    // TS: startServerAttempt planning (lines 593-650).
    #[test]
    fn server_start_planning() {
        let inherited: ProcessEnv = HashMap::new();
        let plan = plan_server_start(
            "linux",
            None,
            None,
            4097,
            None,
            None,
            &inherited,
            None,
            "generated-pw",
        );
        assert_eq!(plan.hostname, DEFAULT_HOSTNAME);
        assert_eq!(plan.port, 4097);
        assert_eq!(plan.timeout_ms, DEFAULT_OPENCODE_SERVER_TIMEOUT_MS);
        assert_eq!(plan.args, ["serve", "--hostname=127.0.0.1", "--port=4097"]);
        assert_eq!(plan.server_password, "generated-pw");
        assert_eq!(
            plan.env
                .get("OPENCODE_SERVER_PASSWORD")
                .and_then(|v| v.as_deref()),
            Some("generated-pw")
        );
        assert_eq!(
            plan.env
                .get("KILO_SERVER_PASSWORD")
                .and_then(|v| v.as_deref()),
            Some("generated-pw")
        );
        assert_eq!(
            plan.env
                .get("KILO_SERVER_USERNAME")
                .and_then(|v| v.as_deref()),
            Some("opencode")
        );
        assert_eq!(
            plan.env
                .get("OPENCODE_CONFIG_CONTENT")
                .and_then(|v| v.as_deref()),
            Some("{}"),
            "empty config default"
        );
        assert!(plan.extend_env);
        assert!(plan.detached);

        // Explicit password/port/hostname/timeout win; env passthrough preserved.
        let env_in: ProcessEnv = HashMap::from([
            ("FOO".to_string(), Some("bar".to_string())),
            (
                "OPENCODE_CONFIG_CONTENT".to_string(),
                Some("{\"theme\":\"dark\"}".to_string()),
            ),
        ]);
        let explicit = plan_server_start(
            "win32",
            Some("0.0.0.0"),
            Some(8080),
            4097,
            Some(5_000),
            Some(&env_in),
            &inherited,
            Some("mine"),
            "unused",
        );
        assert_eq!(explicit.port, 8080);
        assert_eq!(explicit.timeout_ms, 5_000);
        assert!(!explicit.detached);
        assert!(!explicit.extend_env);
        assert_eq!(explicit.server_password, "mine");
        assert_eq!(
            explicit.env.get("FOO").and_then(|v| v.as_deref()),
            Some("bar")
        );
        assert_eq!(
            explicit
                .env
                .get("OPENCODE_CONFIG_CONTENT")
                .and_then(|v| v.as_deref()),
            Some("{\"theme\":\"dark\"}")
        );

        // External servers: configured password wins, env password otherwise, never generated.
        assert_eq!(
            external_server_password(Some("given"), None, &inherited).as_deref(),
            Some("given")
        );
        assert_eq!(
            external_server_password(None, Some(&env_in), &inherited),
            None
        );
    }
}
