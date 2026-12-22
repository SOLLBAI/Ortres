#![allow(dead_code)]

//! Port of `packages/provider-opencode/src/server/OpenCodeRuntime.ts` lines 758–918 (part 3 of 3):
//! the start retry, `connectToOpenCodeServer`, skills, inventory and `layer`. What follows
//! readiness in `startServerAttempt` (`squashed`, `readyOption`, `url`, `version`) stays with the
//! rest of that function in part 2.

use std::sync::Arc;

use ortres_shared::agent_scope::AgentScopeShape;
use ortres_shared::js_text::js_trim;
use ortres_shared::net;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::resolve_open_code_variant::{
    ChildProcessSpawner, CreateOpenCodeSdkClientInput, CreateOpencodeClientFn,
    HostChildProcessSpawner, OpenCodeRuntime, OpenCodeServerProcess, ResolveSpawnCommandFn,
    StartOpenCodeServerProcessInput, host_resolve_spawn_command,
};
use super::{OpenCodeRuntimeError, resolve_open_code_server_password};
use crate::provider_opencode::server_open_code_runtime_environment::ProcessEnv;
use crate::provider_opencode::server_open_code_runtime_execution::{
    STARTUP_RETRY_DELAY, STARTUP_RETRY_TIMES, load_open_code_inventory_with_degradation,
    should_retry_startup,
};
use crate::provider_opencode::server_open_code_runtime_inventory::{
    OpenCodeInventory, SdkCallFn, load_open_code_skills,
};
use crate::provider_opencode::server_open_code_sdk_client::create_opencode_client;
use crate::provider_opencode::server_open_code_server_ledger::OpenCodeServerLedger;

/// The input of `connectToOpenCodeServer`.
#[derive(Debug, Clone, Default)]
pub struct ConnectToOpenCodeServerInput {
    pub binary_path: String,
    pub directory: String,
    pub server_url: Option<String>,
    pub server_password: Option<String>,
    pub environment: Option<ProcessEnv>,
    pub port: Option<u16>,
    pub hostname: Option<String>,
    pub timeout_ms: Option<u64>,
}

/// `OpenCodeServerConnection` with its live `exitCode`.
pub struct OpenCodeServerConnection {
    pub url: String,
    pub server_password: Option<String>,
    pub version: String,
    /// The server this connection started and owns. `None` (TS `exitCode: null`) when external.
    pub server: Option<OpenCodeServerProcess>,
    pub external: bool,
}

impl OpenCodeRuntime {
    /// `startOpenCodeServerProcess`. Closing or dropping the result stops the child.
    pub async fn start_open_code_server_process(
        &self,
        input: &StartOpenCodeServerProcessInput,
    ) -> Result<OpenCodeServerProcess, OpenCodeRuntimeError> {
        let mut retries = 0;
        loop {
            match self.start_server_attempt(input).await {
                // Shared opencode.db locks are transient; retry those, not configuration or
                // executable errors.
                Err(error) if retries < STARTUP_RETRY_TIMES && should_retry_startup(&error) => {
                    retries += 1;
                    tokio::time::sleep(STARTUP_RETRY_DELAY).await;
                }
                result => return result,
            }
        }
    }

    /// `connectToOpenCodeServer`.
    pub async fn connect_to_open_code_server(
        &self,
        input: &ConnectToOpenCodeServerInput,
    ) -> Result<OpenCodeServerConnection, OpenCodeRuntimeError> {
        let server_url = input.server_url.as_deref().map(js_trim).unwrap_or_default();
        if !server_url.is_empty() {
            let server_password = resolve_open_code_server_password(
                true,
                input.server_password.as_deref(),
                None,
                &self.inherited_environment,
            );
            let client = self.create_open_code_sdk_client(&CreateOpenCodeSdkClientInput {
                base_url: server_url.to_owned(),
                directory: input.directory.clone(),
                server_password: server_password.clone(),
            });
            let version = self
                .verify_server_version(client, input.environment.as_ref())
                .await?;
            return Ok(OpenCodeServerConnection {
                url: server_url.to_owned(),
                server_password,
                version,
                server: None,
                external: true,
            });
        }

        let server = self
            .start_open_code_server_process(&StartOpenCodeServerProcessInput {
                binary_path: input.binary_path.clone(),
                directory: input.directory.clone(),
                server_password: input.server_password.clone(),
                environment: input.environment.clone(),
                port: input.port,
                hostname: input.hostname.clone(),
                timeout_ms: input.timeout_ms,
                verify: None,
            })
            .await?;
        Ok(OpenCodeServerConnection {
            url: server.url.clone(),
            server_password: server.server_password.clone(),
            version: server.version.clone(),
            server: Some(server),
            external: false,
        })
    }

    /// `loadOpenCodeSkills`.
    pub async fn load_open_code_skills(
        &self,
        client: &SdkCallFn,
    ) -> Result<Vec<Value>, OpenCodeRuntimeError> {
        load_open_code_skills(client).await
    }

    /// `loadOpenCodeInventory`: only the providers are required; `commands` degrades to `[]`.
    pub async fn load_open_code_inventory(
        &self,
        client: &SdkCallFn,
    ) -> Result<OpenCodeInventory, OpenCodeRuntimeError> {
        let mut inventory =
            load_open_code_inventory_with_degradation(client, client, client, Some(client)).await?;
        inventory.commands.get_or_insert_with(Vec::new);
        Ok(inventory)
    }
}

/// `SecureRandom.layerWebCrypto`: OS randomness through v4 UUIDs. Each block hashes 488 random bits.
fn random_bytes(length: usize) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(length);
    while bytes.len() < length {
        let mut hasher = Sha256::new();
        for _ in 0..4 {
            hasher.update(uuid::Uuid::new_v4().as_bytes());
        }
        bytes.extend_from_slice(&hasher.finalize());
    }
    bytes.truncate(length);
    bytes
}

/// `layer`: provides `NetService` and `SecureRandom`; the rest stays a requirement.
pub fn layer(
    spawner: Arc<dyn ChildProcessSpawner>,
    server_ledger: OpenCodeServerLedger,
    agent_scope: Arc<dyn AgentScopeShape>,
    resolve_command: ResolveSpawnCommandFn,
    create_opencode_client: CreateOpencodeClientFn,
) -> OpenCodeRuntime {
    OpenCodeRuntime {
        spawner,
        net_service: net::layer(),
        host_platform: ortres_shared::host_process::platform().to_owned(),
        server_ledger,
        agent_scope,
        random_bytes: Arc::new(random_bytes),
        resolve_command,
        create_opencode_client,
        inherited_environment: ortres_shared::host_process::environment()
            .into_iter()
            .collect(),
    }
}

/// `layer` over this host's processes, with the real SDK client.
pub fn layer_live(
    server_ledger: OpenCodeServerLedger,
    agent_scope: Arc<dyn AgentScopeShape>,
) -> OpenCodeRuntime {
    layer(
        Arc::new(HostChildProcessSpawner),
        server_ledger,
        agent_scope,
        host_resolve_spawn_command(),
        Arc::new(|config| create_opencode_client(&config)),
    )
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use ortres_shared::agent_scope::AgentScope;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::super::resolve_open_code_variant::tests::{
        Script, ready_script, runtime, start_input,
    };
    use super::super::resolve_open_code_variant::{RunOpenCodeCommandInput, lock};
    use super::*;
    use crate::provider_opencode::server_open_code_sdk_client::tests::SdkServer;
    use crate::provider_opencode::server_open_code_server_ledger::layer_test;

    fn exits(stderr: &str) -> Script {
        Script {
            stderr: vec![stderr.into()],
            exit: Some(1),
            ..Script::default()
        }
    }

    #[tokio::test]
    async fn database_locks_are_retried_three_times() {
        let locked = exits("SQLITE_BUSY");
        let (recovers, spawner, _) = runtime("linux", vec![locked.clone(), ready_script()]);
        let input = start_input();
        let started = recovers.start_open_code_server_process(&input).await;
        assert_eq!(started.unwrap().url, "http://127.0.0.1:4096");
        assert_eq!(lock(&spawner.spawned).len(), 2);

        let (stuck, spawner, _) = runtime("linux", vec![locked]);
        let started = stuck.start_open_code_server_process(&start_input()).await;
        assert_eq!(
            started.err().unwrap().reason.as_deref(),
            Some("databaseLocked")
        );
        assert_eq!(lock(&spawner.spawned).len(), 4);

        let (broken, spawner, _) = runtime("linux", vec![exits("bad config")]);
        let started = broken.start_open_code_server_process(&start_input()).await;
        assert!(started.is_err());
        assert_eq!(lock(&spawner.spawned).len(), 1);
    }

    #[tokio::test]
    async fn an_external_server_is_only_verified() {
        let (runtime, spawner, clients) = runtime("linux", vec![ready_script()]);
        let connection = runtime
            .connect_to_open_code_server(&ConnectToOpenCodeServerInput {
                directory: "/work".to_owned(),
                server_url: Some(" http://host:1 ".to_owned()),
                ..ConnectToOpenCodeServerInput::default()
            })
            .await
            .unwrap();
        assert_eq!(connection.url, "http://host:1");
        assert_eq!(connection.version, "1.2.3");
        assert_eq!(connection.server_password, None);
        assert!(connection.external && connection.server.is_none());
        assert!(lock(&spawner.spawned).is_empty());
        // No password, no Authorization header.
        assert_eq!(lock(&clients)[0].headers.len(), 1);
    }

    #[tokio::test]
    async fn a_blank_url_starts_a_server() {
        let (runtime, spawner, _) = runtime("linux", vec![ready_script()]);
        let connection = runtime
            .connect_to_open_code_server(&ConnectToOpenCodeServerInput {
                binary_path: "opencode".to_owned(),
                directory: "/work".to_owned(),
                server_url: Some("  ".to_owned()),
                server_password: Some("configured".to_owned()),
                port: Some(4096),
                ..ConnectToOpenCodeServerInput::default()
            })
            .await
            .unwrap();
        assert_eq!(connection.server_password.as_deref(), Some("configured"));
        assert!(!connection.external);
        connection.server.unwrap().close().await;
        assert_eq!(lock(&spawner.kills).len(), 1);
    }

    #[tokio::test]
    async fn inventory_requires_only_the_providers() {
        let (runtime, _, _) = runtime("linux", vec![ready_script()]);
        let client: SdkCallFn = Arc::new(|operation, _| {
            Box::pin(async move {
                match operation {
                    "provider.list" => Ok(json!({ "data": { "all": [] } })),
                    _ => Err(OpenCodeRuntimeError::new(operation, "down")),
                }
            })
        });
        let inventory = runtime.load_open_code_inventory(&client).await.unwrap();
        assert_eq!(inventory.provider_list, json!({ "all": [] }));
        assert!(inventory.agents.is_empty() && inventory.skills.is_empty());
        assert_eq!(inventory.commands, Some(Vec::new()));
        assert!(runtime.load_open_code_skills(&client).await.is_err());

        let empty: SdkCallFn = Arc::new(|_, _| Box::pin(async { Ok(json!({})) }));
        let error = runtime.load_open_code_inventory(&empty).await.unwrap_err();
        assert_eq!(error.detail, "OpenCode provider list was empty.");
    }

    fn live() -> OpenCodeRuntime {
        layer_live(layer_test(), Arc::new(AgentScope))
    }

    #[tokio::test]
    async fn drops_pending_sdk_requests_when_inventory_loading_is_interrupted() {
        let runtime = live();
        let mut server = SdkServer::start(|_| None).await;
        let client = server.client("/workspace/project");
        let inventory =
            tokio::spawn(async move { runtime.load_open_code_inventory(&client).await.is_ok() });
        let mut started = Vec::new();
        for _ in 0..4 {
            started.push(server.started.recv().await.unwrap().path);
        }
        inventory.abort();
        let mut dropped = Vec::new();
        for _ in 0..4 {
            dropped.push(server.dropped.recv().await.unwrap());
        }
        started.sort();
        dropped.sort();
        assert_eq!(dropped, ["/agent", "/command", "/provider", "/skill"]);
        assert_eq!(started, dropped);
    }

    #[tokio::test]
    async fn discovers_directory_scoped_commands_without_retaining_prompt_templates() {
        let mut server = SdkServer::start(|request| {
            Some(match request.path.as_str() {
                "/provider" => json!({ "connected": ["openai"], "all": [], "default": {} }),
                "/command" => json!([{
                    "name": "review",
                    "description": "Review changes",
                    "source": "command",
                    "hints": ["$ARGUMENTS"],
                    "template": "private native template",
                }]),
                _ => json!([]),
            })
        })
        .await;
        let client = server.client("/workspace/project");
        let inventory = live().load_open_code_inventory(&client).await.unwrap();
        let commands = inventory.commands.unwrap();
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].name, "review");
        assert_eq!(commands[0].description.as_deref(), Some("Review changes"));
        assert_eq!(commands[0].source.as_deref(), Some("command"));
        assert_eq!(commands[0].hints, ["$ARGUMENTS"]);
        assert!(!format!("{commands:?}").contains("private native template"));
        loop {
            let request = server.started.recv().await.unwrap();
            if request.path == "/command" {
                assert_eq!(request.query, "directory=%2Fworkspace%2Fproject");
                break;
            }
        }
    }

    #[tokio::test]
    async fn keeps_provider_inventory_when_agent_discovery_fails() {
        let client: SdkCallFn = Arc::new(|operation, _| {
            Box::pin(async move {
                match operation {
                    "provider.list" => Ok(json!({
                        "data": { "connected": ["openai"], "all": [], "default": {} }
                    })),
                    "app.agents" => Err(OpenCodeRuntimeError::new(
                        operation,
                        "agents endpoint unavailable",
                    )),
                    _ => Ok(json!({ "data": [] })),
                }
            })
        });
        let inventory = live().load_open_code_inventory(&client).await.unwrap();
        assert_eq!(inventory.provider_list["connected"], json!(["openai"]));
        assert!(inventory.agents.is_empty() && inventory.skills.is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn gives_a_server_started_without_a_configured_password_a_generated_one() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("opencode");
        let received = dir.path().join("received");
        let script = format!(
            "#!/bin/sh\nprintf %s \"$OPENCODE_SERVER_PASSWORD\" > \"{}\"\necho \"opencode server listening on http://127.0.0.1:4096\"\n",
            received.display()
        );
        std::fs::write(&binary, script).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        let server = live()
            .start_open_code_server_process(&StartOpenCodeServerProcessInput {
                binary_path: binary.to_str().unwrap().to_owned(),
                directory: dir.path().to_str().unwrap().to_owned(),
                port: Some(4096),
                environment: Some(
                    [
                        ("PATH".to_owned(), std::env::var("PATH").ok()),
                        ("OPENCODE_SERVER_PASSWORD".to_owned(), Some(String::new())),
                    ]
                    .into_iter()
                    .collect(),
                ),
                verify: Some(Arc::new(|_| Box::pin(async { Ok("1.0.0".to_owned()) }))),
                ..StartOpenCodeServerProcessInput::default()
            })
            .await
            .unwrap();
        let password = server.server_password.clone().unwrap();
        assert_eq!(password.len(), 43);
        assert!(
            password
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        );
        assert_eq!(std::fs::read_to_string(received).unwrap(), password);
        server.close().await;
    }

    #[tokio::test]
    async fn runs_a_real_command_and_reports_a_missing_one() {
        let (binary_path, args) = if cfg!(windows) {
            (
                "cmd.exe",
                vec!["/d", "/c", "echo out& echo err 1>&2& exit 4"],
            )
        } else {
            ("/bin/sh", vec!["-c", "echo out; echo err >&2; exit 4"])
        };
        let input = RunOpenCodeCommandInput {
            binary_path: binary_path.to_owned(),
            args: args.into_iter().map(str::to_owned).collect(),
            ..RunOpenCodeCommandInput::default()
        };
        let result = live().run_open_code_command(&input).await.unwrap();
        assert_eq!(result.stdout.trim(), "out");
        assert_eq!(result.stderr.trim(), "err");
        assert_eq!(result.code, 4);
        let missing = RunOpenCodeCommandInput {
            binary_path: "ortres-no-such-command".to_owned(),
            ..RunOpenCodeCommandInput::default()
        };
        let error = live().run_open_code_command(&missing).await.unwrap_err();
        assert!(
            error
                .detail
                .ends_with("spawn ortres-no-such-command ENOENT"),
            "{}",
            error.detail
        );
    }

    #[test]
    fn random_bytes_have_the_asked_length_and_differ() {
        assert_eq!(random_bytes(32).len(), 32);
        assert_ne!(random_bytes(32), random_bytes(32));
    }
}
