//! The services around the manager.

use std::collections::HashSet;
use std::io;
use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use ortres_provider::server_mcp_session::{InferenceGatewayCredential, McpProviderSessionConfig};
use ortres_shared::server_settings::ServerSettings;
use serde_json::{Value, json};

use super::super::{
    InferenceCaller, IssueMcpCredentialInput, OpenedSession, ProviderSessionFileSystem,
    ProviderSessionHostResources, ProviderSessionInstallationGate, ProviderSessionMcpRegistry,
    ProviderSessionProjects, ResolvedMcpCredential,
};
use super::{Latch, Pause};
use crate::provider_commit_batch::BoxError;
use crate::run_execution_service::RunExecutionServerSettings;
use crate::session_admission::HostMemory;

/// Stats in place, so that opening a session needs no other thread.
pub(super) struct InlineFileSystem;

impl ProviderSessionFileSystem for InlineFileSystem {
    fn is_directory(&self, path: &str) -> BoxFuture<'static, io::Result<bool>> {
        let stat = std::fs::metadata(path);
        Box::pin(async move { Ok(stat?.is_dir()) })
    }
}

/// `ProviderInstallationGate.layer` with no installation running.
pub(super) struct OpenGate;

impl ProviderSessionInstallationGate for OpenGate {
    fn execute(
        &self,
        _instance_id: &str,
        effect: BoxFuture<'static, OpenedSession>,
    ) -> BoxFuture<'static, OpenedSession> {
        effect
    }
}

/// `ServerSettings.layerTest`: holds only the settings the case gives.
pub(in super::super) struct FakeServerSettings(Mutex<ServerSettings>);

impl FakeServerSettings {
    pub(in super::super) fn new(settings: &Value) -> Arc<Self> {
        Arc::new(Self(Mutex::new(settings.as_object().unwrap().clone())))
    }

    /// `updateSettings`
    pub(in super::super) fn update(&self, patch: &Value) {
        let patch = patch.as_object().unwrap().clone();
        self.0.lock().unwrap().extend(patch);
    }
}

impl RunExecutionServerSettings for FakeServerSettings {
    fn get_settings(&self) -> BoxFuture<'_, Result<ServerSettings, BoxError>> {
        let settings = self.0.lock().unwrap().clone();
        Box::pin(async move { Ok(settings) })
    }
}

/// `ProjectService` that finds every project, or none.
pub(in super::super) struct FakeProjects {
    pub(in super::super) project_exists: bool,
}

impl ProviderSessionProjects for FakeProjects {
    /// `makeBrowserAccessProject`
    fn get_by_id<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, BoxError>> {
        let project = json!({
            "id": project_id,
            "title": "Browser access project",
            "workspaceRoot": super::cwd(),
            "repositoryIdentity": null,
            "faviconPath": null,
            "projectIcon": null,
            "defaultModelSelection": null,
            "defaultThreadEnvMode": null,
            "autoPull": false,
            "scripts": [],
            "createdAt": "2026-01-01T00:00:00.000Z",
            "updatedAt": "2026-01-01T00:00:00.000Z",
            "deletedAt": null,
        });
        Box::pin(async move { Ok(self.project_exists.then_some(project)) })
    }
}

/// `HostResources` with the memory the case sets.
pub(in super::super) struct FakeHostResources {
    memory: Mutex<HostMemory>,
    /// `(started, finish)` of the next reading.
    held_read: Mutex<Option<(Latch, Latch)>>,
}

impl FakeHostResources {
    pub(in super::super) fn new(memory: HostMemory) -> Arc<Self> {
        Arc::new(Self {
            memory: Mutex::new(memory),
            held_read: Mutex::default(),
        })
    }

    pub(in super::super) fn set(&self, memory: HostMemory) {
        *self.memory.lock().unwrap() = memory;
    }

    /// Makes the next reading wait: `(started, finish)`.
    pub(in super::super) fn hold_next_read(&self) -> (Latch, Latch) {
        let held = (Latch::default(), Latch::default());
        *self.held_read.lock().unwrap() = Some(held.clone());
        held
    }
}

impl ProviderSessionHostResources for FakeHostResources {
    fn read(&self) -> BoxFuture<'_, Result<HostMemory, BoxError>> {
        let held = self.held_read.lock().unwrap().take();
        Box::pin(async move {
            if let Some((started, finish)) = held {
                started.open();
                finish.wait().await;
            }
            Ok(*self.memory.lock().unwrap())
        })
    }
}

const ENVIRONMENT: &str = "environment-provider-session-manager";
const ORIGIN: &str = "http://127.0.0.1:43123";

struct Issued {
    token: String,
    provider_session_id: String,
    resolved: ResolvedMcpCredential,
    inference: Option<(String, InferenceCaller)>,
}

/// `McpSessionRegistry.__testing.make()`, whose credentials never expire here.
pub(in super::super) struct FakeMcpSessionRegistry {
    issued: Mutex<Vec<Issued>>,
    count: Mutex<usize>,
    pause_resolve: Option<Arc<Pause>>,
}

impl FakeMcpSessionRegistry {
    pub(super) fn new(pause_resolve: Option<Arc<Pause>>) -> Self {
        Self {
            issued: Mutex::default(),
            count: Mutex::default(),
            pause_resolve,
        }
    }

    fn revoke(&self, revoked: impl Fn(&Issued) -> bool) {
        self.issued
            .lock()
            .unwrap()
            .retain(|issued| !revoked(issued));
    }
}

impl ProviderSessionMcpRegistry for FakeMcpSessionRegistry {
    fn issue(&self, input: IssueMcpCredentialInput) -> BoxFuture<'_, McpProviderSessionConfig> {
        let number = {
            let mut count = self.count.lock().unwrap();
            *count += 1;
            *count
        };
        let token = format!("token-{number}");
        let provider_session_id = format!("mcp-credential-{number}");
        let mut capabilities: HashSet<String> =
            ["orchestration", "worktree", "pull-requests", "issues"]
                .map(str::to_owned)
                .into();
        capabilities.extend(input.capabilities);
        let inference = input.inference_server.map(|server| {
            let caller = InferenceCaller {
                server_id: server.id,
                pinned: server.config,
            };
            (format!("inference-{token}"), caller)
        });
        let inference_gateway = inference.as_ref().map(|(token, caller)| {
            let server_id = caller.server_id.clone();
            InferenceGatewayCredential {
                base_url: format!("{ORIGIN}/inference/{server_id}/v1"),
                server_id,
                token: token.clone(),
            }
        });
        let config = McpProviderSessionConfig {
            environment_id: ENVIRONMENT.to_owned(),
            thread_id: input.thread_id.clone(),
            provider_session_id: provider_session_id.clone(),
            provider_instance_id: input.provider_instance_id.clone(),
            project_id: None,
            agent_profile_id: None,
            endpoint: format!("{ORIGIN}/mcp"),
            authorization_header: format!("Bearer {token}"),
            browser_tools_available: capabilities.contains("preview"),
            capabilities: Some(capabilities.clone()),
            agent_device_environment: None,
            inference_gateway,
            has_pending_wake: None,
        };
        self.issued.lock().unwrap().push(Issued {
            token,
            provider_session_id,
            resolved: ResolvedMcpCredential {
                thread_id: input.thread_id,
                provider_instance_id: input.provider_instance_id,
                subagent: input.subagent,
                capabilities,
            },
            inference,
        });
        Box::pin(async move { config })
    }

    fn resolve<'a>(&'a self, raw_token: &'a str) -> BoxFuture<'a, Option<ResolvedMcpCredential>> {
        Box::pin(async move {
            if let Some(pause) = &self.pause_resolve {
                pause.hold_if_armed().await;
            }
            let issued = self.issued.lock().unwrap();
            let found = issued.iter().find(|issued| issued.token == raw_token);
            found.map(|issued| issued.resolved.clone())
        })
    }

    fn resolve_inference<'a>(
        &'a self,
        raw_token: &'a str,
    ) -> BoxFuture<'a, Option<InferenceCaller>> {
        let issued = self.issued.lock().unwrap();
        let mut callers = issued.iter().filter_map(|issued| issued.inference.as_ref());
        let caller = callers.find(|(token, _)| token == raw_token);
        let caller = caller.map(|(_, caller)| caller.clone());
        Box::pin(async move { caller })
    }

    fn revoke_provider_session<'a>(&'a self, provider_session_id: &'a str) -> BoxFuture<'a, ()> {
        self.revoke(|issued| issued.provider_session_id == provider_session_id);
        Box::pin(async {})
    }

    fn revoke_thread<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, ()> {
        self.revoke(|issued| issued.resolved.thread_id == thread_id);
        Box::pin(async {})
    }
}
