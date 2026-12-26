//! The MCP credential of a thread: what it may use, whether the one it holds still fits, and who
//! may revoke it.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use ortres_provider::server_mcp_session::McpProviderSessionConfig;
use ortres_shared::keyed_lock::{self, KeyedLock};

use super::live_sessions::lock;
use super::manager::Manager;
use super::{Cause, PinnedInferenceServer};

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

impl Manager {
    /// `teamMembership`: whether the thread is a member of one of its project's agent teams;
    /// `None` when unreadable.
    async fn team_membership(&self, thread_id: &str) -> Option<bool> {
        let _ = thread_id;
        todo!("X198: team_membership")
    }

    /// `agentAccessSettings`: unreadable settings must preserve explicit opt-outs.
    async fn agent_access_settings(&self, thread_id: &str) -> AgentAccess {
        let _ = thread_id;
        todo!("X198: agent_access_settings")
    }

    /// `linkedInferenceServer`: the enabled inference server this instance is linked to; its
    /// sessions get a gateway credential.
    async fn linked_inference_server(
        &self,
        provider_instance_id: &str,
    ) -> Option<PinnedInferenceServer> {
        let _ = provider_instance_id;
        todo!("X198: linked_inference_server")
    }

    /// `routesToLink`: a thread keeps its credential only while that still routes where its link
    /// does now.
    async fn routes_to_link(
        &self,
        existing: &McpProviderSessionConfig,
        link: Option<&PinnedInferenceServer>,
    ) -> bool {
        let _ = (existing, link);
        todo!("X198: routes_to_link")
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
        let _ = provider_instance_id;
        todo!("X198: prepare_mcp_session")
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

    /// The cause of a read that `agentAccessSettings` logs.
    pub(super) fn log_agent_access_failure(thread_id: &str, cause: &Cause) {
        tracing::warn!(
            thread_id,
            ?cause,
            "Could not resolve agent access; withholding browser and device tools."
        );
    }
}
