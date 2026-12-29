//! The MCP credential of a thread: what it may use, whether the one it holds still fits, and who
//! may revoke it.

use std::collections::{HashMap, HashSet};
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use ortres_provider::server_mcp_session::McpProviderSessionConfig;
use ortres_shared::js_text::{is_js_space, js_trim_start};
use ortres_shared::keyed_lock::{self, KeyedLock};
use ortres_shared::project_settings::resolve_project_settings;
use ortres_shared::server_settings::ServerSettings;
use ortres_store::control_reads::ProjectionStoreV2Error;
use ortres_store::control_reads::single_records::get_thread;
use ortres_store::thread_records::records::get_thread_records;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::Value;

use super::live_sessions::lock;
use super::manager::Manager;
use super::{
    Cause, IssueMcpCredentialInput, PinnedInferenceServer, ResolvedMcpCredential,
    delegated_task_will_wake,
};

const BASE_CAPABILITIES: [&str; 4] = ["orchestration", "worktree", "pull-requests", "issues"];

type HasPendingWake = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>;
type Reservations = Arc<Mutex<HashMap<(String, String), usize>>>;

/// The credential state the closure keeps.
pub(super) struct McpCredentials {
    /// `mcpCredentialReservations`, by thread and credential.
    reservations: Reservations,
    /// `teamMemberThreads`: threads last seen as members of an agent team.
    team_member_threads: Mutex<HashSet<String>>,
    /// `mcpPrepareLock`, by thread: concurrent rotations must not revoke each other's credentials.
    pub(super) prepare: KeyedLock<String>,
}

impl McpCredentials {
    pub(super) fn new() -> Self {
        Self {
            reservations: Reservations::default(),
            team_member_threads: Mutex::default(),
            prepare: keyed_lock::make(),
        }
    }

    /// `reserveMcpCredential`. ACP and `OpenCode` consume credentials during `openSession`; this
    /// keeps them from revocation until the session is published.
    pub(super) fn reserve(
        &self,
        thread_id: &str,
        mcp_credential_id: &str,
    ) -> McpCredentialReservation {
        let key = (thread_id.to_owned(), mcp_credential_id.to_owned());
        *lock(&self.reservations).entry(key.clone()).or_default() += 1;
        McpCredentialReservation {
            reservations: Arc::clone(&self.reservations),
            key,
        }
    }

    /// `isMcpCredentialReserved`
    pub(super) fn is_reserved(&self, thread_id: &str, mcp_credential_id: &str) -> bool {
        let key = (thread_id.to_owned(), mcp_credential_id.to_owned());
        lock(&self.reservations).contains_key(&key)
    }

    pub(super) fn is_team_member(&self, thread_id: &str) -> bool {
        lock(&self.team_member_threads).contains(thread_id)
    }

    pub(super) fn set_team_member(&self, thread_id: &str, member: bool) {
        let mut threads = lock(&self.team_member_threads);
        if member {
            threads.insert(thread_id.to_owned());
        } else {
            threads.remove(thread_id);
        }
    }
}

/// `dropMcpCredentialReservation` happens when this is dropped.
pub(super) struct McpCredentialReservation {
    reservations: Reservations,
    key: (String, String),
}

impl Drop for McpCredentialReservation {
    fn drop(&mut self) {
        let mut reservations = lock(&self.reservations);
        if let Some(count) = reservations.get_mut(&self.key) {
            *count -= 1;
            if *count == 0 {
                reservations.remove(&self.key);
            }
        }
    }
}

/// `PreparedMcpCredential`
pub(super) struct PreparedMcpCredential {
    /// `None` when MCP is not configured.
    pub(super) reservation: Option<McpCredentialReservation>,
    pub(super) issued: bool,
}

impl PreparedMcpCredential {
    /// `mcpCredentialId`
    pub(super) fn mcp_credential_id(&self) -> Option<&str> {
        let reservation = self.reservation.as_ref()?;
        Some(&reservation.key.1)
    }

    /// Drops the reservation and answers `(mcpCredentialId, issued)`.
    pub(super) fn give_up(self) -> (Option<String>, bool) {
        (self.mcp_credential_id().map(str::to_owned), self.issued)
    }
}

/// What `agentAccessSettings` answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct AgentAccess {
    pub(super) browser: bool,
    pub(super) device: bool,
}

/// What decides whether a thread's credential still fits.
struct CredentialNeeds {
    /// Each capability a setting, the provider or the team decides. `None` is one that could not
    /// be read: it is not granted, but it cannot tell that the live credential is wrong.
    capabilities: [(&'static str, Option<bool>); 5],
    /// `None` when the thread could not be read.
    app_thread: Option<AppThread>,
}

struct AppThread {
    project_id: Option<String>,
    agent_profile_id: Option<String>,
    subagent: bool,
}

impl CredentialNeeds {
    fn subagent(&self) -> bool {
        (self.app_thread.as_ref()).is_some_and(|thread| thread.subagent)
    }

    fn granted(&self) -> HashSet<String> {
        let decided = self.capabilities.iter();
        let decided = decided.filter_map(|(name, needed)| (*needed == Some(true)).then_some(*name));
        (BASE_CAPABILITIES.into_iter().chain(decided))
            .map(str::to_owned)
            .collect()
    }

    fn are_met_by(&self, resolved: &ResolvedMcpCredential) -> bool {
        resolved.subagent == self.subagent()
            && self.capabilities.iter().all(|(name, needed)| {
                needed.is_none_or(|needed| resolved.capabilities.contains(*name) == needed)
            })
    }

    /// Marketplace scope is read per thread, so a changed project or agent reissues. A credential
    /// issued while the thread could not be read has no scope, so it never fits.
    fn have_scope_of(&self, existing: &McpProviderSessionConfig) -> bool {
        self.app_thread.as_ref().is_some_and(|thread| {
            existing.project_id.is_some()
                && existing.project_id == thread.project_id
                && existing.agent_profile_id == thread.agent_profile_id
        })
    }
}

/// `authorizationHeader.replace(/^Bearer\s+/, "")`
fn raw_token(authorization_header: &str) -> &str {
    match authorization_header.strip_prefix("Bearer") {
        Some(token) if token.starts_with(is_js_space) => js_trim_start(token),
        _ => authorization_header,
    }
}

fn is_on(settings: &ServerSettings, key: &str) -> bool {
    settings.get(key) == Some(&Value::Bool(true))
}

impl Manager {
    /// `projectionStore.getThread`
    async fn get_thread(&self, thread_id: &str) -> Result<Value, Cause> {
        let read = |connection: &_| get_thread(connection, thread_id);
        let thread = self.services.projection_store.read(read).await;
        thread.map_err(|error| ProjectionStoreV2Error::from(error).into())
    }

    /// `teamMembership`: whether the thread is a member of one of its project's agent teams;
    /// `None` when unreadable.
    async fn team_membership(&self, thread_id: &str) -> Option<bool> {
        let Some(team_workspaces) = &self.services.team_workspaces else {
            return Some(false);
        };
        let thread = self.get_thread(thread_id).await.ok()?;
        let project_id = thread["projectId"].as_str()?;
        team_workspaces.is_member(project_id, thread_id).await.ok()
    }

    /// `agentAccessSettings`: unreadable settings must preserve explicit opt-outs.
    async fn agent_access_settings(&self, thread_id: &str) -> AgentAccess {
        let Some(server_settings) = &self.services.server_settings else {
            return AgentAccess {
                browser: true,
                device: false,
            };
        };
        let access = async {
            let settings = server_settings.get_settings().await?;
            let thread = self.get_thread(thread_id).await?;
            let project_id = thread["projectId"].as_str().unwrap_or_default();
            self.project_agent_access(&settings, project_id).await
        };
        access.await.unwrap_or_else(|cause| {
            Self::log_agent_access_failure(thread_id, &cause);
            AgentAccess {
                browser: false,
                device: false,
            }
        })
    }

    async fn project_agent_access(
        &self,
        settings: &ServerSettings,
        project_id: &str,
    ) -> Result<AgentAccess, Cause> {
        let overrides = settings
            .get("projectSettingsOverrides")
            .and_then(Value::as_object);
        let is_overridden = |key: &str| {
            let mut entries = overrides.into_iter().flat_map(|entries| entries.values());
            entries.any(|entry| entry.get(key).is_some())
        };
        let browser_overridden = is_overridden("enableAgentBrowserAccess");
        let device_overridden = is_overridden("enableAgentDeviceAccess");
        let device_support = is_on(settings, "enableDeviceSupport");
        if browser_overridden || device_overridden {
            let project = match &self.services.project_service {
                Some(project_service) => project_service.get_by_id(project_id).await?,
                None => None,
            };
            if project.is_none() {
                return Ok(AgentAccess {
                    browser: !browser_overridden && is_on(settings, "enableAgentBrowserAccess"),
                    device: device_support
                        && !device_overridden
                        && is_on(settings, "enableAgentDeviceAccess"),
                });
            }
        }
        let effective = resolve_project_settings(settings, Some(project_id), None, None).settings;
        Ok(AgentAccess {
            browser: is_on(&effective, "enableAgentBrowserAccess"),
            device: device_support && is_on(&effective, "enableAgentDeviceAccess"),
        })
    }

    /// `linkedInferenceServer`: the enabled inference server this instance is linked to; its
    /// sessions get a gateway credential.
    async fn linked_inference_server(
        &self,
        provider_instance_id: &str,
    ) -> Option<PinnedInferenceServer> {
        let server_settings = self.services.server_settings.as_ref()?;
        let settings = server_settings.get_settings().await.ok()?;
        let instance = settings
            .get("providerInstances")?
            .get(provider_instance_id)?;
        let id = instance.get("inferenceServerId")?.as_str()?;
        let config = settings.get("inferenceServers")?.get(id)?;
        (config["enabled"] == true).then(|| PinnedInferenceServer {
            id: id.to_owned(),
            config: config.clone(),
        })
    }

    /// `routesToLink`: a thread keeps its credential only while that still routes where its link
    /// does now.
    async fn routes_to_link(
        &self,
        existing: &McpProviderSessionConfig,
        link: Option<&PinnedInferenceServer>,
    ) -> bool {
        let (held, link) = match (&existing.inference_gateway, link) {
            (None, None) => return true,
            (Some(held), Some(link)) => (held, link),
            _ => return false,
        };
        let registry = &self.services.mcp_session_registry;
        let caller = registry.resolve_inference(&held.token).await;
        caller.is_some_and(|caller| {
            caller.server_id == link.id
                && (self.services.routes_alike)(&caller.pinned, &link.config)
        })
    }

    async fn credential_needs(
        &self,
        thread_id: &str,
        provider_instance_id: &str,
    ) -> CredentialNeeds {
        // Live providers build MCP clients once; reuse credentials across workspace handoffs.
        let access = self.agent_access_settings(thread_id).await;
        let tools = async {
            let adapter = self.services.registry.get(provider_instance_id).await;
            let capabilities = adapter.ok()?.get_capabilities().await;
            Some(capabilities.ok()?["tools"].clone())
        };
        let tools = tools.await;
        let has_tool = |name: &str| tools.as_ref().map(|tools| tools[name] == true);
        let team_member = self.team_membership(thread_id).await;
        if let Some(team_member) = team_member {
            self.mcp.set_team_member(thread_id, team_member);
        }
        let app_thread = self.get_thread(thread_id).await.ok();
        CredentialNeeds {
            capabilities: [
                ("preview", Some(access.browser && !self.without_browser)),
                ("device", Some(access.device)),
                ("background-wait", has_tool("supportsBackgroundWait")),
                (
                    "server-instructions",
                    has_tool("readsMcpServerInstructions"),
                ),
                ("team-member", team_member),
            ],
            app_thread: app_thread.map(|thread| AppThread {
                project_id: thread["projectId"].as_str().map(str::to_owned),
                agent_profile_id: thread["agentProfileId"].as_str().map(str::to_owned),
                subagent: thread["lineage"]["relationshipToParent"] == "subagent",
            }),
        }
    }

    /// `prepareMcpSession`. Callers may drop it at any `await`: the reservation it holds goes with
    /// it. It takes `mcp.prepare`.
    pub(super) async fn prepare_mcp_session(
        &self,
        thread_id: &str,
        provider_instance_id: &str,
    ) -> PreparedMcpCredential {
        if !self.configure_mcp {
            self.services.mcp_sessions.clear(thread_id);
            return PreparedMcpCredential {
                reservation: None,
                issued: false,
            };
        }
        // Boxed: `open` nests this future many levels deep, and debug builds copy it at each one,
        // which overflows a 2 MB stack.
        let prepare = Box::pin(self.reuse_or_issue(thread_id, provider_instance_id));
        let locked = self.mcp.prepare.with_lock(thread_id.to_owned(), prepare);
        locked.await
    }

    async fn reuse_or_issue(
        &self,
        thread_id: &str,
        provider_instance_id: &str,
    ) -> PreparedMcpCredential {
        let registry = &self.services.mcp_session_registry;
        let sessions = &self.services.mcp_sessions;
        let needs = self.credential_needs(thread_id, provider_instance_id).await;
        let inference_server = self.linked_inference_server(provider_instance_id).await;
        if let Some(existing) = sessions.read(thread_id) {
            let keeps_route = (self.routes_to_link(&existing, inference_server.as_ref())).await;
            // Reserve before async validation so release cannot revoke between validation and
            // reservation.
            let reservation = self.mcp.reserve(thread_id, &existing.provider_session_id);
            let token = raw_token(&existing.authorization_header);
            let resolved = registry.resolve(token).await;
            let fits = resolved.is_some_and(|resolved| {
                resolved.thread_id == thread_id
                    && resolved.provider_instance_id == provider_instance_id
                    && needs.are_met_by(&resolved)
            });
            if fits && needs.have_scope_of(&existing) && keeps_route {
                return PreparedMcpCredential {
                    reservation: Some(reservation),
                    issued: false,
                };
            }
        }
        registry.revoke_thread(thread_id).await;
        let capabilities = needs.granted();
        let mut config = registry
            .issue(IssueMcpCredentialInput {
                thread_id: thread_id.to_owned(),
                provider_instance_id: provider_instance_id.to_owned(),
                browser_tools_available: capabilities.contains("preview"),
                capabilities,
                subagent: needs.subagent(),
                inference_server,
            })
            .await;
        // Nothing waits from here on: a caller that stops now would leave a credential that nobody
        // knows of.
        if let Some(app_thread) = &needs.app_thread {
            config.project_id.clone_from(&app_thread.project_id);
            config
                .agent_profile_id
                .clone_from(&app_thread.agent_profile_id);
        }
        config.has_pending_wake = Some(self.has_pending_wake(thread_id));
        let reservation = self.mcp.reserve(thread_id, &config.provider_session_id);
        sessions.set(config);
        PreparedMcpCredential {
            reservation: Some(reservation),
            issued: true,
        }
    }

    /// `hasPendingWake`. A provider keeps it for as long as it runs, so it holds only the store.
    fn has_pending_wake(&self, thread_id: &str) -> HasPendingWake {
        let projection_store = self.services.projection_store.clone();
        let thread_id: Arc<str> = Arc::from(thread_id);
        Arc::new(move || {
            let (projection_store, thread_id) = (projection_store.clone(), Arc::clone(&thread_id));
            Box::pin(async move {
                let fields = [
                    ProjectionRecordField::Runs,
                    ProjectionRecordField::Subagents,
                ];
                let everything = ProjectionRecordFilter::default();
                let read = |connection: &_| {
                    get_thread_records(connection, &thread_id, &fields, &everything)
                };
                let records = projection_store.read(read).await;
                records.is_ok_and(|records| {
                    delegated_task_will_wake(&records.thread, &records.runs, &records.subagents)
                })
            })
        })
    }

    /// `clearMcpSession`: revokes one credential, or without an id whatever the thread holds.
    pub(super) async fn clear_mcp_session(&self, thread_id: &str, mcp_credential_id: Option<&str>) {
        let registry = &self.services.mcp_session_registry;
        let sessions = &self.services.mcp_sessions;
        let Some(mcp_credential_id) = mcp_credential_id else {
            registry.revoke_thread(thread_id).await;
            sessions.clear(thread_id);
            return;
        };
        registry.revoke_provider_session(mcp_credential_id).await;
        let current = sessions.read(thread_id);
        if current.is_some_and(|config| config.provider_session_id == mcp_credential_id) {
            sessions.clear(thread_id);
        }
    }

    /// Revokes a credential whose taker gave up, unless another open or a live session uses it.
    pub(super) async fn revoke_unless_used(&self, thread_id: &str, mcp_credential_id: &str) {
        let used = self.mcp.is_reserved(thread_id, mcp_credential_id)
            || self.sessions.values().iter().any(|entry| {
                let held = entry.mcp_credential_id_by_thread.get(thread_id);
                held.is_some_and(|held| held == mcp_credential_id)
            });
        if !used {
            self.clear_mcp_session(thread_id, Some(mcp_credential_id))
                .await;
        }
    }

    /// The cause of a read that `agentAccessSettings` logs.
    pub(super) fn log_agent_access_failure(thread_id: &str, cause: &Cause) {
        tracing::warn!(
            thread_id,
            ?cause,
            "Could not resolve agent access; withholding browser and device tools."
        );
    }
}
