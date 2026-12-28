//! MCP servers that need a sign-in: the notice after a turn (`announceMcpSignIns`) and the
//! sign-in itself (`mcpSignIn` in `ClaudeAdapterV2.ts`).

use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2McpSignIn, ProviderAdapterV2McpSignInCompleteInput,
    ProviderAdapterV2McpSignInError, ProviderAdapterV2McpSignInStartInput,
    ProviderAdapterV2McpSignInStartResult, ProviderMcpSignInError,
};
use ortres_shared::oauth_callback::pasted_url;
use serde_json::Value;

use super::history::native_id;
use super::lock;
use super::query::{LiveQuery, driver};
use super::session::SessionInner;

const STATUS_TIMEOUT: Duration = Duration::from_secs(2);

type SignInResult<T> = Result<T, ProviderAdapterV2McpSignInError>;

fn failed(server: &str, detail: impl Into<String>) -> ProviderAdapterV2McpSignInError {
    ProviderMcpSignInError {
        server: server.to_owned(),
        detail: detail.into(),
    }
    .into()
}

impl SessionInner {
    pub(super) fn forget_mcp_sign_ins(&self, live: &LiveQuery, servers: Vec<String>) {
        let mut announced = lock(&self.state.announced_mcp_sign_ins);
        for server in servers {
            announced.remove(&(live.native_thread_id.clone(), server));
        }
    }

    /// Claude reports a server that needs a sign-in only in its status, which settles after the
    /// start, so a turn's result looks it up.
    pub(super) async fn look_up_mcp_sign_ins(&self, live: &LiveQuery, message: &Value) {
        if message["type"] == "system" && message["subtype"] == "init" {
            let servers = || message["mcp_servers"].as_array().into_iter().flatten();
            let connected = servers()
                .filter(|server| server["status"] == "connected")
                .filter_map(|server| server["name"].as_str().map(str::to_owned))
                .collect();
            self.forget_mcp_sign_ins(live, connected);
            live.check_mcp_sign_ins(servers().any(|server| {
                (server["status"] == "pending" || server["status"] == "needs-auth")
                    // claude.ai connectors the user never connected need a sign-in too.
                    && !server["name"].as_str().unwrap_or_default().starts_with("claude.ai ")
            }));
            return;
        }
        if message["type"] != "result" || !live.checks_mcp_sign_ins() {
            return;
        }
        let statuses = tokio::time::timeout(STATUS_TIMEOUT, live.query.mcp_server_status())
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        live.check_mcp_sign_ins(statuses.iter().any(|status| status["status"] == "pending"));
        let mut needed = Vec::new();
        {
            let mut announced = lock(&self.state.announced_mcp_sign_ins);
            for status in &statuses {
                let server = status["name"].as_str().unwrap_or_default().to_owned();
                let key = (live.native_thread_id.clone(), server.clone());
                if status["status"] == "connected" {
                    announced.remove(&key);
                }
                // Every claude.ai connector the user never connected reports this too.
                if status["status"] == "needs-auth"
                    && status["scope"] != "claudeai"
                    && announced.insert(key)
                {
                    needed.push(server);
                }
            }
        }
        if !needed.is_empty() {
            self.with_runtime(|runtime| runtime.announce_mcp_sign_ins(needed));
        }
    }

    /// After `/clear` the thread carries the new session id; the live query keeps the old one.
    fn live_or_cleared_for(
        &self,
        provider_thread: &Value,
    ) -> Result<Arc<LiveQuery>, ProviderAdapterV2Error> {
        self.live_for(provider_thread)
            .or_else(|| {
                let native_thread_id = native_id(provider_thread)?;
                self.live().filter(|live| {
                    self.with_runtime(|runtime| {
                        !runtime.is_query_stopping()
                            && runtime.cleared_native_session(&live.native_thread_id)
                                == Some(native_thread_id)
                    })
                })
            })
            .ok_or_else(|| ProviderAdapterV2Error::SessionStopped { driver: driver() })
    }

    async fn complete_mcp_sign_in(
        &self,
        input: &ProviderAdapterV2McpSignInCompleteInput,
    ) -> SignInResult<()> {
        let server = input.server.as_str();
        let live = self.live_or_cleared_for(&input.provider_thread)?;
        let statuses = live.query.mcp_server_status().await.map_err(|_| {
            failed(
                server,
                format!("Claude couldn't finish the sign-in to {server}."),
            )
        })?;
        // A browser on this machine may already have finished it on Claude's own page.
        if statuses
            .iter()
            .find(|status| status["name"] == server)
            .is_some_and(|status| status["status"] == "connected")
        {
            return Ok(());
        }
        let pasted = pasted_url(&input.callback_url, None).map_err(|_| {
            failed(
                server,
                "That isn't an address. Paste the whole address from your browser.",
            )
        })?;
        live.query
            .mcp_submit_oauth_callback_url(server, pasted.as_str())
            .await
            .map_err(|_| {
                failed(
                    server,
                    "Claude didn't accept that address. Paste the address your browser went to after you approved, or start again.",
                )
            })?;
        // The CLI reconnects after its own callback page, but not after a pasted address.
        live.query.reconnect_mcp_server(server).await.map_err(|_| {
            failed(
                server,
                format!(
                    "Signed in, but {server} didn't reconnect. Restart the agent session to use it."
                ),
            )
        })
    }
}

/// `mcpSignIn` of a session.
pub(super) struct McpSignIn(pub Arc<SessionInner>);

impl ProviderAdapterV2McpSignIn for McpSignIn {
    fn start(
        &self,
        input: ProviderAdapterV2McpSignInStartInput,
    ) -> BoxFuture<'static, SignInResult<ProviderAdapterV2McpSignInStartResult>> {
        let session = Arc::clone(&self.0);
        async move {
            let server = input.server.as_str();
            let live = session.live_or_cleared_for(&input.provider_thread)?;
            let authorization_url = live.query.mcp_authenticate(server).await.map_err(|_| {
                failed(
                    server,
                    format!("Claude couldn't start the sign-in to {server}."),
                )
            })?;
            Ok(ProviderAdapterV2McpSignInStartResult { authorization_url })
        }
        .boxed()
    }

    fn complete(
        &self,
        input: ProviderAdapterV2McpSignInCompleteInput,
    ) -> BoxFuture<'static, SignInResult<()>> {
        let session = Arc::clone(&self.0);
        async move { session.complete_mcp_sign_in(&input).await }.boxed()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
#[path = "mcp_sign_in_tests.rs"]
mod tests;
