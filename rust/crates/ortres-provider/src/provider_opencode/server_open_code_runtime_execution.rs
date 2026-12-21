#![allow(dead_code)]

//! Port of the `OpenCodeRuntime.ts` execution group (lines 650–918:
//! `startServerAttempt` readiness/exit handling, `startOpenCodeServerProcess`
//! database-locked retry, `connectToOpenCodeServer`, inventory/skills
//! assembly, and the service `layer`). Slice 23 of #1432 (C8). Process
//! spawn, scope finalizers, ledger tracking, and readiness probing run over
//! injected slices; planning/decisions from slices 19–21 are reused.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use crate::provider_opencode::server_open_code_runtime::{
    OPENCODE_RUNTIME_ERROR_TAG, OpenCodeRuntimeError, classify_startup_exit,
    open_code_runtime_error_detail, parse_server_url_from_output,
};
use crate::provider_opencode::server_open_code_runtime_environment::{ProcessEnv, ServerStartPlan};
use crate::provider_opencode::server_open_code_runtime_inventory::{
    OpenCodeInventory, SdkCallFn, load_open_code_agents, load_open_code_commands,
    load_open_code_providers, load_open_code_skills,
};

/// `OPENCODE_SERVER_STARTUP_MAX_OUTPUT_CHARS` (line 91, from part 1).
pub const OPENCODE_SERVER_STARTUP_MAX_OUTPUT_CHARS: usize = 64 * 1024;
/// `OPENCODE_SERVER_EXIT_DRAIN_TIMEOUT` = 500 ms (line 92).
pub const OPENCODE_SERVER_EXIT_DRAIN_TIMEOUT: Duration = Duration::from_millis(500);
/// `OPENCODE_SERVER_TERMINATE_GRACE` = 1 s (line 93).
pub const OPENCODE_SERVER_TERMINATE_GRACE: Duration = Duration::from_secs(1);
/// `startOpenCodeServerProcess` retry (lines 817–824): 3 retries, 250 ms apart.
pub const STARTUP_RETRY_TIMES: u32 = 3;
pub const STARTUP_RETRY_DELAY: Duration = Duration::from_millis(250);

/// Spawned server child slice (`spawner.spawn` result).
#[derive(Debug, Clone, PartialEq)]
pub struct SpawnedServerChild {
    pub pid: i64,
    pub exit_code: i64,
}

/// Child-spawn slice (`ChildProcessSpawner.spawn`).
pub type SpawnChildFn = Arc<
    dyn Fn(
            String,
            Vec<String>,
            ProcessEnv,
            bool,
            Option<String>,
        ) -> Pin<Box<dyn Future<Output = Result<SpawnedServerChild, String>> + Send>>
        + Send
        + Sync,
>;

/// Port allocator slice (`netService.findAvailablePort(0)`).
pub type FindPortFn =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Result<i64, String>> + Send>> + Send + Sync>;

/// Secure-random password slice (`SecureRandom.randomBytes(32)` + Base64Url).
pub type GeneratePasswordFn = Arc<dyn Fn() -> String + Send + Sync>;

/// Ledger track slice (`serverLedger.track`): returns the forget finalizer.
pub type TrackServerFn = Arc<
    dyn Fn(i64, i64, &[String]) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>>
        + Send
        + Sync,
>;

/// Terminate slice (child kill with SIGTERM + grace force-kill).
pub type TerminateChildFn =
    Arc<dyn Fn(&SpawnedServerChild) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// Finalizer registration slice (`Scope.addFinalizer`): scopes close in
/// reverse order; the caller owns scope lifetime.
pub type AddFinalizerFn =
    Arc<dyn Fn(String) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

fn runtime_error(operation: &str, detail: String) -> OpenCodeRuntimeError {
    OpenCodeRuntimeError::new(operation, detail)
}

/// `setReadyFromStdoutChunk` accumulation (lines 679–693): appends, caps at
/// the startup max, and returns the parsed URL once ready.
#[derive(Debug, Clone, Default)]
pub struct StartupOutputAccumulator {
    pub stdout: String,
    pub stderr: String,
    pub drained: bool,
}

impl StartupOutputAccumulator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the ready URL when this chunk completes it.
    pub fn push_stdout_chunk(&mut self, chunk: &str) -> Option<String> {
        if self.drained {
            return None;
        }
        self.stdout.push_str(chunk);
        let parsed = parse_server_url_from_output(&self.stdout);
        let tail_start = self
            .stdout
            .len()
            .saturating_sub(OPENCODE_SERVER_STARTUP_MAX_OUTPUT_CHARS);
        // slice(-N) counts UTF-16 units; chars() is the closest Rust port.
        self.stdout = self.stdout[tail_start..].to_string();
        parsed
    }

    pub fn push_stderr_chunk(&mut self, chunk: &str) {
        if self.drained {
            return;
        }
        self.stderr.push_str(chunk);
        let tail_start = self
            .stderr
            .len()
            .saturating_sub(OPENCODE_SERVER_STARTUP_MAX_OUTPUT_CHARS);
        self.stderr = self.stderr[tail_start..].to_string();
    }

    /// Post-ready drain-stop (lines 774–778): later output is discarded.
    pub fn stop_draining(&mut self) {
        self.drained = true;
        self.stdout.clear();
        self.stderr.clear();
    }
}

/// Startup-exit error construction (lines 728–741).
pub fn startup_exit_error(exit_code: i64, stdout: &str, stderr: &str) -> OpenCodeRuntimeError {
    let reason = classify_startup_exit(stderr);
    let mut parts: Vec<String> = vec![format!(
        "OpenCode server exited before startup completed (code: {exit_code})."
    )];
    if !stdout.trim().is_empty() {
        parts.push(format!("stdout:\n{}", stdout.trim()));
    }
    if !stderr.trim().is_empty() {
        parts.push(format!("stderr:\n{}", stderr.trim()));
    }
    let detail = parts.join("\n\n");
    let mut error = runtime_error("startOpenCodeServerProcess", detail);
    error.reason = reason.map(|reason| reason.to_string());
    error.cause = Some(
        serde_json::to_string(&json!({
            "exitCode": exit_code,
            "stdout": stdout,
            "stderr": stderr,
        }))
        .unwrap_or_default(),
    );
    error
}

/// `ensureRuntimeError` (lines 501–509): runtime errors pass through.
pub fn ensure_runtime_error(
    operation: &str,
    detail: String,
    cause: &OpenCodeRuntimeError,
) -> OpenCodeRuntimeError {
    if cause.tag == OPENCODE_RUNTIME_ERROR_TAG {
        cause.clone()
    } else {
        OpenCodeRuntimeError::with_cause(operation, detail, cause.to_string())
    }
}

/// `startOpenCodeServerProcess` retry predicate (lines 817–824): only
/// database-locked starts retry.
pub fn should_retry_startup(error: &OpenCodeRuntimeError) -> bool {
    error.reason.as_deref() == Some("databaseLocked")
}

/// Retry loop for a start attempt (lines 817–824): up to 3 retries spaced
/// 250 ms apart while the failure reason is `databaseLocked`.
pub async fn with_startup_retry<F, Fut>(attempt: F) -> Result<Value, OpenCodeRuntimeError>
where
    F: Fn() -> Fut,
    Fut: Future<Output = Result<Value, OpenCodeRuntimeError>>,
{
    let mut remaining = STARTUP_RETRY_TIMES;
    loop {
        match attempt().await {
            Ok(value) => return Ok(value),
            Err(error) => {
                if remaining == 0 || !should_retry_startup(&error) {
                    return Err(error);
                }
                remaining -= 1;
                tokio::time::sleep(STARTUP_RETRY_DELAY).await;
            }
        }
    }
}

/// `startServerAttempt` spawn-failure wrapper (lines 654–661).
pub fn spawn_failure_error(detail: &str) -> OpenCodeRuntimeError {
    runtime_error(
        "startOpenCodeServerProcess",
        format!("Failed to spawn OpenCode server process: {detail}"),
    )
}

/// `startServerAttempt` port-failure wrapper (lines 596–605).
pub fn port_failure_error(detail: &str) -> OpenCodeRuntimeError {
    runtime_error(
        "startOpenCodeServerProcess",
        format!("Failed to find available port: {detail}"),
    )
}

/// Startup-wait failure wrapper (lines 757–763).
pub fn startup_wait_error(cause: &OpenCodeRuntimeError) -> OpenCodeRuntimeError {
    runtime_error(
        "startOpenCodeServerProcess",
        format!(
            "Failed while waiting for OpenCode server startup: {}",
            open_code_runtime_error_detail(&json!(cause.detail))
        ),
    )
}

/// Startup timeout error (lines 767–771).
pub fn startup_timeout_error(timeout_ms: u64) -> OpenCodeRuntimeError {
    runtime_error(
        "startOpenCodeServerProcess",
        format!("Timed out waiting for OpenCode server start after {timeout_ms}ms."),
    )
}

/// `connectToOpenCodeServer` external/server shapes (lines 827–871).
#[derive(Debug, Clone, PartialEq)]
pub struct OpenCodeServerConnectionResult {
    pub url: String,
    pub server_password: Option<String>,
    pub version: String,
    pub external: bool,
}

/// `connectToOpenCodeServer` plan (lines 827–871): trimmed non-blank URL →
/// external verify; otherwise start a managed server.
#[derive(Debug, Clone, PartialEq)]
pub enum ConnectPlan {
    External {
        url: String,
        server_password: Option<String>,
    },
    Managed,
}

pub fn plan_connect(server_url: Option<&str>, server_password: Option<&str>) -> ConnectPlan {
    let trimmed = server_url.map(str::trim).filter(|url| !url.is_empty());
    match trimmed {
        Some(url) => ConnectPlan::External {
            url: url.to_string(),
            server_password: server_password
                .filter(|password| !password.is_empty())
                .map(str::to_string),
        },
        None => ConnectPlan::Managed,
    }
}

/// `loadOpenCodeInventory` degradation (lines 883–904): agents/skills/commands
/// fall back to empty; providers are required.
pub async fn load_open_code_inventory_with_degradation(
    providers_call: &SdkCallFn,
    agents_call: &SdkCallFn,
    skills_call: &SdkCallFn,
    commands_call: Option<&SdkCallFn>,
) -> Result<OpenCodeInventory, OpenCodeRuntimeError> {
    let (providers, agents, skills, commands) = tokio::join!(
        load_open_code_providers_safe(providers_call),
        load_open_code_agents(agents_call),
        load_open_code_skills(skills_call),
        async {
            match commands_call {
                Some(call) => load_open_code_commands(call).await.ok(),
                None => None,
            }
        },
    );
    Ok(OpenCodeInventory {
        provider_list: providers?,
        agents: agents.unwrap_or_default(),
        skills: skills.unwrap_or_default(),
        commands,
    })
}

async fn load_open_code_providers_safe(call: &SdkCallFn) -> Result<Value, OpenCodeRuntimeError> {
    load_open_code_providers(call).await
}

/// `loadOpenCodeSkills` degradation wrapper (lines 883–884).
pub async fn load_open_code_skills_or_empty(call: &SdkCallFn) -> Vec<Value> {
    load_open_code_skills(call).await.unwrap_or_default()
}

/// Start-server slice (`startOpenCodeServerProcess`).
pub type StartServerFn = Arc<
    dyn Fn(
            ServerStartPlan,
            Option<String>,
        ) -> Pin<Box<dyn Future<Output = Result<Value, OpenCodeRuntimeError>> + Send>>
        + Send
        + Sync,
>;

/// Connect slice (`connectToOpenCodeServer`).
pub type ConnectServerFn = Arc<
    dyn Fn(
            ConnectPlan,
            Option<String>,
        ) -> Pin<
            Box<
                dyn Future<Output = Result<OpenCodeServerConnectionResult, OpenCodeRuntimeError>>
                    + Send,
            >,
        > + Send
        + Sync,
>;

/// Run-command slice (`runOpenCodeCommand`).
pub type RunCommandServiceFn = Arc<
    dyn Fn(&str, &[String], Option<&ProcessEnv>, Option<&str>) -> Pin<Box<dyn Future<Output = Result<crate::provider_opencode::server_open_code_runtime_inventory::OpenCodeCommandResult, OpenCodeRuntimeError>> + Send>>
        + Send
        + Sync,
>;

/// Inventory-load slice (`loadOpenCodeInventory`).
pub type LoadInventoryFn = Arc<
    dyn Fn(
            &SdkCallFn,
        )
            -> Pin<Box<dyn Future<Output = Result<OpenCodeInventory, OpenCodeRuntimeError>> + Send>>
        + Send
        + Sync,
>;

/// Skills-load slice (`loadOpenCodeSkills`).
pub type LoadSkillsFn = Arc<
    dyn Fn(
            &SdkCallFn,
        )
            -> Pin<Box<dyn Future<Output = Result<Vec<Value>, OpenCodeRuntimeError>> + Send>>
        + Send
        + Sync,
>;

/// Service assembly (lines 906–918): the six `OpenCodeRuntime` methods over
/// the injected execution slices, as named fields.
pub struct OpenCodeRuntimeService {
    pub start_server_process: StartServerFn,
    pub connect_to_server: ConnectServerFn,
    pub run_command: RunCommandServiceFn,
    pub load_inventory: LoadInventoryFn,
    pub load_skills: LoadSkillsFn,
}

/// `layer` defaults (lines 916–918): Net + SecureRandom(webcrypto) provided;
/// the concrete layer lands with the registry wiring slice.
pub const RUNTIME_LAYER_PROVIDERS: &[&str] = &["NetService", "SecureRandom(webcrypto)"];

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    // TS: setReadyFromStdoutChunk accumulation + cap (lines 679-693).
    #[test]
    fn stdout_accumulation_and_cap() {
        let mut acc = StartupOutputAccumulator::new();
        assert_eq!(
            acc.push_stdout_chunk("boot\nserver listening on http://127.0.0.1:4"),
            None
        );
        assert_eq!(
            acc.push_stdout_chunk("096\nnext").as_deref(),
            Some("http://127.0.0.1:4096")
        );
        acc.stop_draining();
        assert_eq!(acc.push_stdout_chunk("more"), None);
        assert!(acc.stdout.is_empty());

        let mut big = StartupOutputAccumulator::new();
        big.push_stdout_chunk(&"x".repeat(70_000));
        assert!(big.stdout.len() <= OPENCODE_SERVER_STARTUP_MAX_OUTPUT_CHARS);
        big.push_stderr_chunk("err");
        assert!(big.stderr.contains("err"));
        big.stop_draining();
        big.push_stderr_chunk("late");
        assert!(big.stderr.is_empty(), "drained stderr discarded");
    }

    // TS: startup-exit error construction (lines 728-741).
    #[test]
    fn startup_exit_error_shape() {
        let error = startup_exit_error(1, " out ", " SQLITE_BUSY: database is locked ");
        assert_eq!(error.operation, "startOpenCodeServerProcess");
        assert_eq!(error.reason.as_deref(), Some("databaseLocked"));
        assert!(error.detail.contains("code: 1"));
        assert!(error.detail.contains("stdout:\nout"));
        assert!(error.detail.contains("stderr:\nSQLITE_BUSY"));
        let clean = startup_exit_error(0, "", "");
        assert_eq!(clean.reason, None);
        assert_eq!(
            clean.detail,
            "OpenCode server exited before startup completed (code: 0)."
        );
    }

    // TS: startup retry predicate + wrappers (lines 588-605, 654-661, 757-771).
    #[test]
    fn startup_error_wrappers_and_retry_predicate() {
        assert!(should_retry_startup(&startup_exit_error(
            1,
            "",
            "database is locked"
        )));
        assert!(!should_retry_startup(&startup_exit_error(1, "", "other")));
        assert_eq!(
            spawn_failure_error("boom").detail,
            "Failed to spawn OpenCode server process: boom"
        );
        assert_eq!(
            port_failure_error("no ports").detail,
            "Failed to find available port: no ports"
        );
        assert_eq!(
            startup_timeout_error(30_000).detail,
            "Timed out waiting for OpenCode server start after 30000ms."
        );
        let timed_out_detail = startup_wait_error(&startup_timeout_error(1_000));
        assert!(
            timed_out_detail
                .detail
                .starts_with("Failed while waiting for OpenCode server startup:")
        );
    }

    // TS: startup retry loop (lines 817-824).
    #[tokio::test]
    async fn startup_retry_only_on_database_locked() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let attempts = Arc::new(AtomicUsize::new(0));
        let captured = Arc::clone(&attempts);
        let result = with_startup_retry(|| {
            let captured = Arc::clone(&captured);
            async move {
                let attempt = captured.fetch_add(1, Ordering::SeqCst);
                if attempt < 2 {
                    Err(startup_exit_error(1, "", "SQLITE_BUSY"))
                } else {
                    Ok(json!({"ok": true}))
                }
            }
        })
        .await;
        assert!(result.is_ok());
        assert_eq!(attempts.load(Ordering::SeqCst), 3);

        let attempts2 = Arc::new(AtomicUsize::new(0));
        let captured2 = Arc::clone(&attempts2);
        let failed = with_startup_retry(|| {
            let captured = Arc::clone(&captured2);
            Box::pin(async move {
                captured.fetch_add(1, Ordering::SeqCst);
                Err::<Value, OpenCodeRuntimeError>(startup_exit_error(1, "", "other failure"))
            })
        })
        .await;
        assert!(failed.is_err());
        assert_eq!(
            attempts2.load(Ordering::SeqCst),
            1,
            "non-locked failure does not retry"
        );
    }

    // TS: connectToOpenCodeServer planning (lines 827-871).
    #[test]
    fn connect_planning() {
        assert_eq!(
            plan_connect(Some(" http://127.0.0.1:4096 "), Some("pw")),
            ConnectPlan::External {
                url: "http://127.0.0.1:4096".to_string(),
                server_password: Some("pw".to_string()),
            }
        );
        assert_eq!(plan_connect(Some("  "), None), ConnectPlan::Managed);
        assert_eq!(plan_connect(None, None), ConnectPlan::Managed);
        assert_eq!(
            plan_connect(Some("http://x"), Some("")),
            ConnectPlan::External {
                url: "http://x".to_string(),
                server_password: None
            }
        );
    }

    // TS: inventory degradation (lines 883-904).
    #[tokio::test]
    async fn inventory_degradation() {
        let providers: SdkCallFn =
            Arc::new(|_op, _arg| Box::pin(async { Ok(json!({"data": {"all": []}})) }));
        let agents: SdkCallFn = Arc::new(|op, _arg| {
            Box::pin(async move { Err(OpenCodeRuntimeError::new(op, "down".to_string())) })
        });
        let skills: SdkCallFn = Arc::new(|_op, _arg| Box::pin(async { Ok(json!({"data": []})) }));
        let inventory =
            load_open_code_inventory_with_degradation(&providers, &agents, &skills, None)
                .await
                .expect("providers required, rest degrade");
        assert!(inventory.agents.is_empty());
        assert!(inventory.commands.is_none());
        let _ = load_open_code_skills_or_empty(&skills).await;
        let _ = RUNTIME_LAYER_PROVIDERS;
    }
}
