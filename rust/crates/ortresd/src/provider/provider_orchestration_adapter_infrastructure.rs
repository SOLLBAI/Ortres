#![allow(dead_code)]

//! Port of `apps/server/src/provider/ProviderOrchestrationAdapterInfrastructure.ts`: the services
//! every provider adapter shares.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use futures::FutureExt;
use ortres_provider::provider_core::server_id_allocator::{
    IdAllocatorV2, layer_with_legacy_subagent_threads,
};
use ortres_provider::provider_core::server_provider_continuation_requests::ProviderContinuationRequests;
use ortres_provider::provider_cursor::server_cursor_agent_sdk::cursor_agent_sdk_protocol_logger::EventNdjsonWriteFn;
use ortres_provider::provider_cursor::server_cursor_agent_sdk_process_runner::write_frame::layer as cursor_agent_sdk_process_runner_layer;
use ortres_provider::provider_cursor::server_cursor_agent_sdk_process_runner::{
    CursorAgentSdkProcessRunner, CursorSdkWorkerLaunch, RegisterProcess,
};
use ortres_shared::agent_scope::AgentScopeShape;
use rusqlite::Connection;

/// `ProviderOrchestrationAdapterInfrastructure`. The type parameters are `ClaudeAgentSdkQueryRunner`
/// and `CodexAppServerClientFactory`, which a replay replaces, and `CursorSdk`, whose layer
/// configures the JavaScript SDK inside the Cursor worker and so has no Rust layer.
pub struct ProviderOrchestrationAdapterInfrastructure<Claude, Codex, Cursor> {
    pub claude_agent_sdk_query_runner: Claude,
    pub codex_app_server_client_factory: Codex,
    pub cursor_agent_sdk_runner: Arc<CursorAgentSdkProcessRunner>,
    pub cursor_sdk: Cursor,
    pub id_allocator: IdAllocatorV2,
    pub provider_continuation_requests: ProviderContinuationRequests,
}

pub(crate) fn legacy_subagent_thread_ids(
    connection: &Connection,
) -> rusqlite::Result<HashSet<String>> {
    connection
        .prepare(
            "SELECT thread_id AS \"threadId\" FROM orchestration_v2_projection_threads
             WHERE thread_id LIKE 'thread:provider:%'",
        )?
        .query_map([], |row| row.get(0))?
        .collect()
}

/// `layerIdAllocator`. Subagent threads created before short ids keep their stored id when an
/// adapter resumes them.
pub fn layer_id_allocator(connection: &Connection) -> IdAllocatorV2 {
    let legacy_thread_ids = legacy_subagent_thread_ids(connection).unwrap_or_else(|cause| {
        tracing::warn!(%cause, "orchestration-v2.legacy-subagent-thread-ids-unavailable");
        HashSet::new()
    });
    layer_with_legacy_subagent_threads(legacy_thread_ids)
}

/// How to start Ortres's Node server, whose `__cursor-sdk-worker` command runs the Cursor SDK.
#[derive(Clone)]
pub struct CursorWorkerHost {
    /// `HostProcess.ExecutablePath`.
    pub executable_path: String,
    /// `HostProcess.IsExecutable`: the server is one executable, without an entry script.
    pub is_executable: bool,
    /// The path of `bin.ts` or, in a bundle, `bin.mjs`.
    pub entry: String,
    /// `ProviderProcesses.register`.
    pub register: Option<RegisterProcess>,
}

fn resolve_cursor_worker_launch(host: &CursorWorkerHost) -> CursorSdkWorkerLaunch {
    let entry = (!host.is_executable).then(|| host.entry.clone());
    CursorSdkWorkerLaunch {
        command: host.executable_path.clone(),
        args: entry
            .into_iter()
            .chain(["__cursor-sdk-worker".to_owned()])
            .collect(),
        env: None,
        register_process: host.register.clone(),
    }
}

/// What `layer` reads or, for a service behind a type parameter, merges as given.
pub struct ProviderOrchestrationAdapterInfrastructureInput<Claude, Codex, Cursor> {
    /// `ClaudeAdapterV2.layerQueryRunner`: `claude_query_runner_layer::layer_query_runner`.
    pub claude_agent_sdk_query_runner: Claude,
    /// `CodexAdapterV2.layerAppServerClientFactory`: `LayerAppServerClientFactory`.
    pub codex_app_server_client_factory: Codex,
    /// `CursorSdk.layer`.
    pub cursor_sdk: Cursor,
    pub cursor_worker: CursorWorkerHost,
    /// `ProviderEventLoggers.native`.
    pub native_event_logger: Option<EventNdjsonWriteFn>,
    pub agent_scope: Arc<dyn AgentScopeShape>,
    /// `HostProcess.Environment`.
    pub host_environment: HashMap<String, String>,
    /// The queue the continuation worker takes from, so that adapters and worker share one.
    pub provider_continuation_requests: ProviderContinuationRequests,
}

/// `layer`.
pub fn layer<Claude, Codex, Cursor>(
    input: ProviderOrchestrationAdapterInfrastructureInput<Claude, Codex, Cursor>,
    connection: &Connection,
) -> ProviderOrchestrationAdapterInfrastructure<Claude, Codex, Cursor> {
    let cursor_worker = input.cursor_worker;
    ProviderOrchestrationAdapterInfrastructure {
        claude_agent_sdk_query_runner: input.claude_agent_sdk_query_runner,
        codex_app_server_client_factory: input.codex_app_server_client_factory,
        cursor_agent_sdk_runner: cursor_agent_sdk_process_runner_layer(
            Arc::new(move || {
                std::future::ready(Ok(resolve_cursor_worker_launch(&cursor_worker))).boxed()
            }),
            input.native_event_logger,
            input.agent_scope,
            input.host_environment,
        ),
        cursor_sdk: input.cursor_sdk,
        id_allocator: layer_id_allocator(connection),
        provider_continuation_requests: input.provider_continuation_requests,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::process::Stdio;
    use std::time::Duration;

    use ortres_provider::provider_core::server_id_allocator::derive::thread_from_provider_thread;
    use ortres_provider::provider_core::server_provider_continuation_requests;
    use ortres_shared::agent_scope::AgentScope;
    use tokio::io::AsyncWriteExt as _;

    use super::*;

    const LEGACY_ID: &str = "thread:provider:claudeAgent:native-thread:parent%3Atask-1";

    fn stored_threads() -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch(
                "CREATE TABLE orchestration_v2_projection_threads (thread_id TEXT PRIMARY KEY);
                 INSERT INTO orchestration_v2_projection_threads
                 VALUES ('thread-1'), ('thread:subagent:0123456789abcdef');",
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO orchestration_v2_projection_threads VALUES (?1)",
                [LEGACY_ID],
            )
            .unwrap();
        connection
    }

    fn subagent_thread(ids: &IdAllocatorV2, native_thread_id: &str) -> String {
        ids.subagent_thread("claudeAgent", None, native_thread_id)
    }

    fn assert_short(thread_id: &str) {
        let digest = thread_id.strip_prefix("thread:subagent:").unwrap();
        assert_eq!(digest.len(), 16);
        assert!(
            digest
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        );
    }

    // ProviderOrchestrationAdapterInfrastructure.test.ts:21 "subagent threads stored under a
    // legacy id keep it when re-derived"
    #[test]
    fn subagent_threads_stored_under_a_legacy_id_keep_it() {
        let legacy_id = thread_from_provider_thread("claudeAgent", None, "parent:task-1");
        assert_eq!(legacy_id, LEGACY_ID);
        let ids = layer_id_allocator(&stored_threads());
        assert_eq!(subagent_thread(&ids, "parent:task-1"), legacy_id);
        assert_short(&subagent_thread(&ids, "parent:task-2"));
    }

    #[test]
    fn starts_without_legacy_ids_when_they_cannot_be_read() {
        let ids = layer_id_allocator(&Connection::open_in_memory().unwrap());
        assert_short(&subagent_thread(&ids, "parent:task-1"));
    }

    fn worker(is_executable: bool, register: Option<RegisterProcess>) -> CursorWorkerHost {
        CursorWorkerHost {
            executable_path: "/usr/bin/node".to_owned(),
            is_executable,
            entry: "/srv/ortres/bin.mjs".to_owned(),
            register,
        }
    }

    #[test]
    fn launches_the_cursor_worker_command() {
        let launch = resolve_cursor_worker_launch(&worker(false, None));
        assert_eq!(launch.command, "/usr/bin/node");
        assert_eq!(launch.args, ["/srv/ortres/bin.mjs", "__cursor-sdk-worker"]);
        assert!(launch.register_process.is_none());

        let register: RegisterProcess = Arc::new(|_| Ok(Box::new(|| ())));
        let launch = resolve_cursor_worker_launch(&worker(true, Some(register)));
        assert_eq!(launch.args, ["__cursor-sdk-worker"]);
        assert!(launch.register_process.is_some());
    }

    /// A checkout with `node_modules`, whose server this case starts with `node`.
    const NODE_CHECKOUT_ENV: &str = "ORTRES_NODE_CHECKOUT";

    // ProviderOrchestrationAdapterInfrastructure.test.ts:49 "spawns the __cursor-sdk-worker CLI
    // fast path and shuts down cleanly on close"
    #[tokio::test]
    async fn spawns_the_cursor_worker_and_shuts_down_cleanly_on_close() {
        let Ok(checkout) = std::env::var(NODE_CHECKOUT_ENV) else {
            eprintln!(
                "SKIPPED: set {NODE_CHECKOUT_ENV} to a checkout with node_modules to run this"
            );
            return;
        };
        let launch = resolve_cursor_worker_launch(&CursorWorkerHost {
            executable_path: "node".to_owned(),
            is_executable: false,
            entry: format!("{checkout}/apps/server/src/bin.ts"),
            register: None,
        });
        let mut child = tokio::process::Command::new(&launch.command)
            .args(&launch.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        // Held open: the worker ends because of the frame, not because its input ended.
        let mut stdin = child.stdin.take().unwrap();
        stdin
            .write_all(b"{\"id\":1,\"type\":\"close\"}\n")
            .await
            .unwrap();
        let output = tokio::time::timeout(Duration::from_secs(60), child.wait_with_output())
            .await
            .expect("the worker exits")
            .unwrap();
        drop(stdin);
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap(),
            serde_json::json!({ "type": "response", "id": 1, "ok": true, "result": null })
        );
    }

    #[tokio::test]
    async fn merges_the_services() {
        let input = ProviderOrchestrationAdapterInfrastructureInput {
            claude_agent_sdk_query_runner: "claude",
            codex_app_server_client_factory: "codex",
            cursor_sdk: "cursor",
            cursor_worker: worker(false, None),
            native_event_logger: None,
            agent_scope: Arc::new(AgentScope),
            host_environment: HashMap::new(),
            provider_continuation_requests: server_provider_continuation_requests::layer(),
        };
        let services = layer(input, &stored_threads());
        assert_eq!(services.claude_agent_sdk_query_runner, "claude");
        assert_eq!(services.codex_app_server_client_factory, "codex");
        assert_eq!(services.cursor_sdk, "cursor");
        assert_eq!(
            subagent_thread(&services.id_allocator, "parent:task-1"),
            LEGACY_ID
        );
        let launch = (services.cursor_agent_sdk_runner.options.resolve_launch)().await;
        assert_eq!(launch.unwrap().command, "/usr/bin/node");
    }
}
