//! The MCP servers of a thread: their apps, and signing in to them.

use std::sync::{Arc, Weak};
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2McpApps, ProviderAdapterV2McpCallToolInput,
    ProviderAdapterV2McpCallToolResult, ProviderAdapterV2McpListToolsInput,
    ProviderAdapterV2McpReadResourceInput, ProviderAdapterV2McpResourceContents,
    ProviderAdapterV2McpSignIn, ProviderAdapterV2McpSignInCompleteInput,
    ProviderAdapterV2McpSignInError, ProviderAdapterV2McpSignInStartInput,
    ProviderAdapterV2McpSignInStartResult, ProviderAdapterV2McpTool, ProviderMcpSignInError,
};
use ortres_shared::oauth_callback::oauth_callback_url;
use reqwest::redirect::Policy;
use serde_json::{Map, Value, json};
use tokio::sync::watch;
use tokio::time::timeout;

use super::super::state::{McpAppCapture, McpSignIn};
use super::super::{CODEX_PROVIDER, CodexFailure};
use super::{CodexSession, has_code, protocol_error, request_error, require_native_thread_id};
use crate::assets::attachment_upload::resolve_attachment_path_by_id;
use crate::mcp_apps::mcp_app_snapshot::snapshot_mcp_app;

/// `MCP_APP_CAPTURE_TIMEOUT`.
const APP_CAPTURE_TIMEOUT: Duration = Duration::from_secs(20);
const CALLBACK_TIMEOUT: Duration = Duration::from_secs(10);
/// `LOOPBACK_HOSTNAMES`.
const LOOPBACK_HOSTNAMES: [&str; 3] = ["127.0.0.1", "localhost", "[::1]"];

/// `isCodexThreadNotFoundError`.
fn is_thread_not_found(failure: &CodexFailure) -> bool {
    request_error(failure).is_some_and(|error| {
        has_code(error, -32600) && error.error_message.starts_with("thread not found:")
    })
}

/// `mcpAppsError`.
fn failed(detail: &str, failure: CodexFailure) -> ProviderAdapterV2Error {
    ProviderAdapterV2Error::Protocol {
        driver: CODEX_PROVIDER.to_owned(),
        detail: detail.to_owned(),
        reason: None,
        payload: Some(failure.into_cause()),
        cause: None,
    }
}

fn unreadable(method: &str) -> CodexFailure {
    protocol_error(format!(
        "Codex answered {method} with something unexpected."
    ))
    .into()
}

fn list_field(answer: &Value, field: &str, method: &str) -> Result<Vec<Value>, CodexFailure> {
    answer[field]
        .as_array()
        .cloned()
        .ok_or_else(|| unreadable(method))
}

/// The `mcpApps` and `mcpSignIn` of a session.
pub struct CodexMcp(Arc<CodexSession>);

impl CodexSession {
    pub fn mcp(self: &Arc<Self>) -> Arc<CodexMcp> {
        Arc::new(CodexMcp(Arc::clone(self)))
    }

    /// `withLoadedThread`. Codex unloads idle threads; MCP requests against one fail until it is
    /// resumed. The model and the cwd are left out, so that Codex resumes with the thread's own
    /// and loads that workspace's MCP servers.
    async fn request_of_thread(
        &self,
        provider_thread: &Value,
        method: &str,
        mut params: Map<String, Value>,
    ) -> Result<Value, CodexFailure> {
        let native_thread_id = require_native_thread_id(provider_thread)?;
        params.insert("threadId".to_owned(), json!(native_thread_id));
        let params = Value::Object(params);
        self.ensure_initialized().await?;
        match self.request(method, &params).await {
            Err(failure) if is_thread_not_found(&failure) => {}
            answered => return answered,
        }
        let mut resume = Map::new();
        resume.insert("threadId".to_owned(), json!(native_thread_id));
        resume.insert("excludeTurns".to_owned(), json!(true));
        resume.extend(
            self.thread_runtime_params(provider_thread["appThreadId"].as_str(), None, None)
                .await?,
        );
        self.resume_native_thread(native_thread_id, &Value::Object(resume))
            .await?;
        self.request(method, &params).await
    }

    /// `mcpServerStatus/list` for one server.
    async fn mcp_server_status(
        &self,
        provider_thread: &Value,
        server: &str,
    ) -> Result<Vec<Value>, CodexFailure> {
        let mut params = Map::new();
        params.insert("serverName".to_owned(), json!(server));
        params.insert("detail".to_owned(), json!("toolsAndAuthOnly"));
        let method = "mcpServerStatus/list";
        let answer = self
            .request_of_thread(provider_thread, method, params)
            .await?;
        list_field(&answer, "data", method)
    }

    async fn list_mcp_tools(
        &self,
        input: &ProviderAdapterV2McpListToolsInput,
    ) -> Result<Vec<ProviderAdapterV2McpTool>, CodexFailure> {
        let servers = self
            .mcp_server_status(&input.provider_thread, &input.server)
            .await?;
        servers
            .iter()
            .find(|server| server["name"] == input.server)
            .and_then(|server| server["tools"].as_object())
            .into_iter()
            .flat_map(Map::values)
            .map(|tool| {
                serde_json::from_value(tool.clone()).map_err(|_| unreadable("mcpServerStatus/list"))
            })
            .collect()
    }

    async fn call_mcp_tool(
        &self,
        input: &ProviderAdapterV2McpCallToolInput,
    ) -> Result<ProviderAdapterV2McpCallToolResult, CodexFailure> {
        let mut params = Map::new();
        params.insert("server".to_owned(), json!(input.server));
        params.insert("tool".to_owned(), json!(input.tool));
        params.insert("arguments".to_owned(), input.arguments.clone());
        let method = "mcpServer/tool/call";
        let answer = self
            .request_of_thread(&input.provider_thread, method, params)
            .await?;
        Ok(ProviderAdapterV2McpCallToolResult {
            content: list_field(&answer, "content", method)?,
            structured_content: answer.get("structuredContent").cloned(),
            is_error: (answer["isError"] == true).then_some(true),
            _meta: answer.get("_meta").cloned(),
        })
    }

    async fn read_mcp_resource(
        &self,
        input: &ProviderAdapterV2McpReadResourceInput,
    ) -> Result<ProviderAdapterV2McpResourceContents, CodexFailure> {
        let mut params = Map::new();
        params.insert("server".to_owned(), json!(input.server));
        params.insert("uri".to_owned(), json!(input.uri));
        let method = "mcpServer/resource/read";
        let answer = self
            .request_of_thread(&input.provider_thread, method, params)
            .await?;
        Ok(ProviderAdapterV2McpResourceContents {
            contents: list_field(&answer, "contents", method)?,
        })
    }

    /// `item/completed`. A slow MCP server must not stall other events, so its app is read by a
    /// task of its own.
    pub(super) fn item_completed(self: &Arc<Self>, payload: &Value) {
        let mut state = self.state();
        if let Some(capture) = state.item_completed(payload) {
            let native_turn_id = capture.native_turn_id.clone();
            let item = capture.item.clone();
            // The task needs this lock to finish, so it finds itself registered.
            let task = tokio::spawn(capture_mcp_app(Arc::downgrade(self), capture));
            state.set_mcp_app_capture(&native_turn_id, item, task.abort_handle());
        }
    }

    /// The stored app of a finished tool call.
    async fn read_mcp_app(&self, capture: &McpAppCapture) -> Result<Option<Value>, CodexFailure> {
        let item = &capture.item;
        if item["result"].is_null() || !item["error"].is_null() {
            return Ok(None);
        }
        let native_thread_id = capture.native_thread_id.as_deref().ok_or_else(|| {
            protocol_error("The provider thread is missing a native Codex thread id.".to_owned())
        })?;
        let server = item["server"].as_str().unwrap_or_default();
        let method = "mcpServer/resource/read";
        let params = json!({
            "threadId": native_thread_id,
            "server": server,
            "uri": capture.resource_uri,
        });
        let answer = timeout(APP_CAPTURE_TIMEOUT, self.request(method, &params))
            .await
            .map_err(|_| protocol_error("The MCP server took too long.".to_owned()))??;
        snapshot_mcp_app(
            &self.options.attachments_dir,
            &capture.thread_id,
            server,
            item["tool"].as_str().unwrap_or_default(),
            &capture.resource_uri,
            &list_field(&answer, "contents", method)?,
        )
        .await
        .map_err(|error| protocol_error(error.to_string()).into())
    }

    async fn start_mcp_sign_in(
        &self,
        input: &ProviderAdapterV2McpSignInStartInput,
    ) -> Result<ProviderAdapterV2McpSignInStartResult, ProviderAdapterV2McpSignInError> {
        let server = &input.server;
        let start_failed = |failure| failed("Failed to start a Codex MCP sign-in.", failure);
        require_native_thread_id(&input.provider_thread)
            .map_err(|error| start_failed(error.into()))?;
        // A notice can outlive its problem, as when another client signed the server in.
        let servers = self
            .mcp_server_status(&input.provider_thread, server)
            .await
            .unwrap_or_default();
        if servers
            .iter()
            .any(|server| server["runtimeStatus"] == "connected")
        {
            return Ok(ProviderAdapterV2McpSignInStartResult {
                authorization_url: None,
            });
        }
        // With the thread, Codex reconnects the server there once the sign-in succeeds.
        let mut params = Map::new();
        params.insert("name".to_owned(), json!(server));
        let method = "mcpServer/oauth/login";
        let answer = self
            .request_of_thread(&input.provider_thread, method, params)
            .await
            .map_err(start_failed)?;
        let authorization_url = answer["authorizationUrl"]
            .as_str()
            .ok_or_else(|| start_failed(unreadable(method)))?;
        let page = reqwest::Url::parse(authorization_url).map_err(|_| ProviderMcpSignInError {
            server: server.clone(),
            detail: format!("Codex returned a sign-in page for {server} that Ortres can't open."),
        })?;
        let param = |name: &str| {
            page.query_pairs()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.into_owned())
        };
        if let (Some(redirect_uri), Some(state)) = (param("redirect_uri"), param("state")) {
            self.state().set_mcp_sign_in(
                server,
                McpSignIn {
                    redirect_uri,
                    state,
                    succeeded: watch::Sender::new(None),
                },
            );
        }
        Ok(ProviderAdapterV2McpSignInStartResult {
            authorization_url: Some(authorization_url.to_owned()),
        })
    }

    async fn complete_mcp_sign_in(
        &self,
        server: &str,
        callback_url: &str,
    ) -> Result<(), ProviderMcpSignInError> {
        let fail = |detail: String| ProviderMcpSignInError {
            server: server.to_owned(),
            detail,
        };
        let sign_in = self
            .state()
            .mcp_sign_in(server)
            .ok_or_else(|| fail(format!("Start the sign-in to {server} again.")))?;
        let mut succeeded = sign_in.succeeded.subscribe();
        // A browser on this machine may already have opened Codex's callback page.
        let already_done = succeeded.borrow().is_some();
        let delivered = already_done
            || {
                let callback = oauth_callback_url(callback_url, &sign_in.redirect_uri, &sign_in.state)
                .map_err(|_| {
                    fail("That address isn't from this sign-in. Paste the address your browser went to after you approved.".to_owned())
                })?;
                let host = callback.host_str().unwrap_or_default();
                if !LOOPBACK_HOSTNAMES.contains(&host) {
                    let address = callback
                        .port()
                        .map_or_else(|| host.to_owned(), |port| format!("{host}:{port}"));
                    return Err(fail(format!(
                        "Codex takes this sign-in at {address}. Finish it in a browser that can reach that address."
                    )));
                }
                open_callback(callback.as_str()).await
            };
        let wait = Duration::from_secs(if delivered { 30 } else { 2 });
        let outcome = match timeout(wait, succeeded.wait_for(Option::is_some)).await {
            Ok(Ok(outcome)) => *outcome,
            _ => None,
        };
        let Some(succeeded) = outcome else {
            return Err(fail(if delivered {
                format!("Codex didn't finish the sign-in to {server}. Start again.")
            } else {
                format!("Codex didn't take the sign-in to {server}. Start again.")
            }));
        };
        self.state().forget_mcp_sign_in(server, &sign_in);
        if succeeded {
            Ok(())
        } else {
            Err(fail(format!(
                "{server} didn't accept the sign-in. Start again."
            )))
        }
    }
}

/// Codex listens on the machine it runs on, which may not be the browser's. Its listener closes
/// once a browser reached it, so a refused request can still win.
async fn open_callback(url: &str) -> bool {
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(CALLBACK_TIMEOUT)
        .build();
    match client {
        Ok(client) => client.get(url).send().await.is_ok(),
        Err(_) => false,
    }
}

/// `captureMcpAppItem`. Failures leave a plain tool row; only an abort ends this early.
async fn capture_mcp_app(session: Weak<CodexSession>, capture: McpAppCapture) {
    let Some(session) = session.upgrade() else {
        return;
    };
    let reference = session
        .read_mcp_app(&capture)
        .await
        .unwrap_or_else(|failure| {
            tracing::warn!(
                cause = %failure.into_cause(),
                resource_uri = capture.resource_uri,
                "Failed to capture an MCP app; showing a plain tool row."
            );
            None
        });
    let shown = session.state().mcp_app_captured(
        &capture.native_turn_id,
        &capture.item,
        reference.as_ref(),
    );
    if shown {
        return;
    }
    // The call was settled meanwhile, which also aborts this task, so the removal is not its work.
    let attachments_dir = session.options.attachments_dir.clone();
    tokio::task::spawn_blocking(move || {
        let path = reference
            .as_ref()
            .and_then(|reference| reference["attachmentId"].as_str())
            .and_then(|id| resolve_attachment_path_by_id(&attachments_dir, id));
        if let Some(path) = path {
            let _ = std::fs::remove_file(path);
        }
    });
}

impl ProviderAdapterV2McpApps for CodexMcp {
    fn list_tools(
        &self,
        input: ProviderAdapterV2McpListToolsInput,
    ) -> BoxFuture<'static, Result<Vec<ProviderAdapterV2McpTool>, ProviderAdapterV2Error>> {
        let session = Arc::clone(&self.0);
        async move {
            let listed = session.list_mcp_tools(&input).await;
            listed.map_err(|failure| failed("Failed to list Codex MCP tools.", failure))
        }
        .boxed()
    }

    fn call_tool(
        &self,
        input: ProviderAdapterV2McpCallToolInput,
    ) -> BoxFuture<'static, Result<ProviderAdapterV2McpCallToolResult, ProviderAdapterV2Error>>
    {
        let session = Arc::clone(&self.0);
        async move {
            let called = session.call_mcp_tool(&input).await;
            called.map_err(|failure| failed("Codex MCP tool call failed.", failure))
        }
        .boxed()
    }

    fn read_resource(
        &self,
        input: ProviderAdapterV2McpReadResourceInput,
    ) -> BoxFuture<'static, Result<ProviderAdapterV2McpResourceContents, ProviderAdapterV2Error>>
    {
        let session = Arc::clone(&self.0);
        async move {
            let read = session.read_mcp_resource(&input).await;
            read.map_err(|failure| failed("Codex MCP resource read failed.", failure))
        }
        .boxed()
    }
}

impl ProviderAdapterV2McpSignIn for CodexMcp {
    fn start(
        &self,
        input: ProviderAdapterV2McpSignInStartInput,
    ) -> BoxFuture<
        'static,
        Result<ProviderAdapterV2McpSignInStartResult, ProviderAdapterV2McpSignInError>,
    > {
        let session = Arc::clone(&self.0);
        async move { session.start_mcp_sign_in(&input).await }.boxed()
    }

    fn complete(
        &self,
        input: ProviderAdapterV2McpSignInCompleteInput,
    ) -> BoxFuture<'static, Result<(), ProviderAdapterV2McpSignInError>> {
        let session = Arc::clone(&self.0);
        async move {
            session
                .complete_mcp_sign_in(&input.server, &input.callback_url)
                .await?;
            Ok(())
        }
        .boxed()
    }
}
