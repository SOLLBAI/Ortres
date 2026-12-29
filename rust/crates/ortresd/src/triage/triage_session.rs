#![allow(dead_code)]

//! Port of `apps/server/src/triage/triageSession.ts`.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use ortres_shared::host_process;

use crate::cloud::boot_service::BOOT_SERVICE_LOG_FILE;
use crate::cloud::managed_endpoint_runtime::RELAY_CLIENT_LOG_FILE;
use crate::iso;
use crate::server_runtime_state::{is_process_alive, read_persisted_server_runtime_state};
use crate::triage_prompt::{
    TriageContextInput, TriageEntry, TriagePaths, TriageSourceClone, build_triage_context,
    build_triage_seed_prompt,
};

/// `TRIAGE_PROMPT_FILE_NAME` of `@ortres/contracts` (`packages/contracts/src/server.ts`).
const TRIAGE_PROMPT_FILE_NAME: &str = "triage-playbook.md";

/// `ServerConfig.ServerDerivedPaths`: the fields `writeTriageSession` reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerDerivedPaths {
    pub state_dir: String,
    pub db_path: String,
    pub settings_path: String,
    pub logs_dir: String,
    /// Not of Node: the log of a server without it.
    pub server_log_path: Option<String>,
    pub provider_event_log_path: String,
    pub terminal_logs_dir: String,
    pub provider_status_cache_dir: String,
    pub secrets_dir: String,
}

/// The inline input of `writeTriageSession`.
///
/// `node_version` is `nodeVersion: process.version` in the TS body; ortresd is not Node, so the
/// caller supplies the version to record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteTriageSessionInput {
    pub base_dir: String,
    pub paths: ServerDerivedPaths,
    pub entry: TriageEntry,
    pub server: String,
    pub source_clone: Option<TriageSourceClone>,
    pub node_version: String,
}

/// The return value of `writeTriageSession`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteTriageSessionResult {
    pub session_dir: String,
    pub context_file_path: String,
    pub prompt_file_path: String,
}

fn join(base: &str, segment: &str) -> String {
    Path::new(base).join(segment).to_string_lossy().into_owned()
}

/// `describeServerProcess`.
pub fn describe_server_process(server_runtime_state_path: &Path) -> String {
    let Some(state) = read_persisted_server_runtime_state(server_runtime_state_path) else {
        return "not running (no server-runtime.json; the server may never have started here)"
            .to_owned();
    };
    let version = match state.server_version.as_deref() {
        None => "version not recorded".to_owned(),
        Some(version) => format!("version {version}"),
    };
    let pid = state.pid;
    let origin = state.origin;
    if !is_process_alive(pid) {
        return format!(
            "not running (state file is stale: pid {pid} is dead; last origin {origin}, {version})"
        );
    }
    format!("running (pid {pid}, {origin}, {version})")
}

/// The source cache the playbook clones into, one subdirectory per commit.
pub fn triage_source_cache_dir(base_dir: &str) -> String {
    join(base_dir, "source")
}

fn naming(path: &str) -> impl FnOnce(std::io::Error) -> std::io::Error {
    move |error| std::io::Error::new(error.kind(), format!("{path}: {error}"))
}

/// Writes `context.md` and the playbook prompt into a fresh `<stateDir>/triage/<time>`
/// folder. Both `t3 triage` and the in-app entry point start from these files.
pub fn write_triage_session(
    input: &WriteTriageSessionInput,
) -> std::io::Result<WriteTriageSessionResult> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_millis() as f64);
    let generated_at = iso::format(now).unwrap_or_default();
    let session_name = generated_at.replace([':', '.'], "-");
    let session_dir = Path::new(&input.paths.state_dir)
        .join("triage")
        .join(&session_name)
        .to_string_lossy()
        .into_owned();
    std::fs::create_dir_all(&session_dir).map_err(naming(&session_dir))?;

    let context_file_path = join(&session_dir, "context.md");
    let context = build_triage_context(&TriageContextInput {
        generated_at: generated_at.clone(),
        entry: input.entry.clone(),
        os: format!(
            "{} {} ({})",
            host_process::platform(),
            host_process::architecture(),
            host_process::kernel_release()
        ),
        node_version: input.node_version.clone(),
        server: input.server.clone(),
        source_clone: input.source_clone.clone(),
        paths: TriagePaths {
            state_dir: input.paths.state_dir.clone(),
            db_path: input.paths.db_path.clone(),
            settings_path: input.paths.settings_path.clone(),
            logs_dir: input.paths.logs_dir.clone(),
            server_log_path: input.paths.server_log_path.clone(),
            service_log_path: join(&input.paths.logs_dir, BOOT_SERVICE_LOG_FILE),
            desktop_backend_log_glob: join(&input.paths.logs_dir, "server-child*.log*"),
            relay_client_log_path: join(&input.paths.logs_dir, RELAY_CLIENT_LOG_FILE),
            provider_event_log_path: input.paths.provider_event_log_path.clone(),
            terminal_logs_dir: input.paths.terminal_logs_dir.clone(),
            provider_status_cache_dir: input.paths.provider_status_cache_dir.clone(),
            secrets_dir: input.paths.secrets_dir.clone(),
            source_cache_dir: triage_source_cache_dir(&input.base_dir),
        },
    });
    std::fs::write(&context_file_path, context).map_err(naming(&context_file_path))?;

    let prompt_file_path = join(&session_dir, TRIAGE_PROMPT_FILE_NAME);
    std::fs::write(
        &prompt_file_path,
        build_triage_seed_prompt(&context_file_path, &input.entry),
    )
    .map_err(naming(&prompt_file_path))?;

    Ok(WriteTriageSessionResult {
        session_dir,
        context_file_path,
        prompt_file_path,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::server_runtime_state::{
        MakePersistedServerRuntimeStateInput, RuntimeStateConfig,
        make_persisted_server_runtime_state, persist_server_runtime_state,
    };

    #[test]
    fn reports_the_version_the_running_server_recorded_not_the_clis() {
        let root = tempfile::tempdir().unwrap();
        let state_path = root.path().join("server-runtime.json");
        let state = make_persisted_server_runtime_state(MakePersistedServerRuntimeStateInput {
            config: &RuntimeStateConfig::default(),
            port: 3773,
            server_version: "1.1.0".to_owned(),
            service_managed: false,
            managed_policy: None,
        });
        persist_server_runtime_state(&state_path, &state).unwrap();

        assert_eq!(
            describe_server_process(&state_path),
            format!(
                "running (pid {}, http://127.0.0.1:3773, version 1.1.0)",
                std::process::id()
            )
        );
    }
}
