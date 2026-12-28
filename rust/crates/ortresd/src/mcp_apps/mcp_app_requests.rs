#![allow(dead_code)]

//! Port of `apps/server/src/mcpApps/McpAppRequests.ts`.

use std::collections::HashSet;
use std::error::Error;
use std::fmt;
use std::sync::Arc;

use futures::future::BoxFuture;
use ortres_provider::provider_acp::server_adapter::compact_tool_output::compact_dynamic_tool_output;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2McpApps, ProviderAdapterV2McpCallToolInput,
    ProviderAdapterV2McpCallToolResult, ProviderAdapterV2McpListToolsInput,
    ProviderAdapterV2McpReadResourceInput, ProviderAdapterV2McpResourceContents,
    ProviderAdapterV2McpTool,
};
use ortres_shared::js_json;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use ortres_store::tool_output_attachments::{MCP_APP_OUTPUT_KEY, claude_mcp_tool_name};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::mcp_apps::mcp_app_model_context::{
    MCP_APP_MODEL_CONTEXT_MAX_BYTES, McpAppModelContextError, McpAppModelContextInput,
};
use crate::provider::model_manifest::optional;
use crate::thread_management_input::{LiveProviderSessions, ThreadManagement, ThreadTurnItems};

/// `McpAppModelContext.set`.
pub trait AppModelContext: Send + Sync {
    /// Empty text removes the app's context.
    fn set<'a>(
        &'a self,
        input: McpAppModelContextInput<'a>,
    ) -> BoxFuture<'a, Result<(), McpAppModelContextError>>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpAppRequestErrorReason {
    NotAnApp,
    ProviderUnsupported,
    SessionStopped,
    ToolNotCallable,
    UnsupportedContent,
    RequestFailed,
}

impl McpAppRequestErrorReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotAnApp => "not-an-app",
            Self::ProviderUnsupported => "provider-unsupported",
            Self::SessionStopped => "session-stopped",
            Self::ToolNotCallable => "tool-not-callable",
            Self::UnsupportedContent => "unsupported-content",
            Self::RequestFailed => "request-failed",
        }
    }
}

#[derive(Debug, Clone)]
pub struct McpAppRequestError {
    pub thread_id: String,
    pub reason: McpAppRequestErrorReason,
    pub cause: Option<Arc<dyn Error + Send + Sync>>,
}

impl McpAppRequestError {
    fn new(thread_id: &str, reason: McpAppRequestErrorReason) -> Self {
        Self {
            thread_id: thread_id.to_owned(),
            reason,
            cause: None,
        }
    }

    fn caused(
        thread_id: &str,
        reason: McpAppRequestErrorReason,
        cause: impl Into<Box<dyn Error + Send + Sync>>,
    ) -> Self {
        Self {
            cause: Some(Arc::from(cause.into())),
            ..Self::new(thread_id, reason)
        }
    }

    fn request_failed(thread_id: &str, cause: impl Into<Box<dyn Error + Send + Sync>>) -> Self {
        Self::caused(thread_id, McpAppRequestErrorReason::RequestFailed, cause)
    }

    fn adapter_failure(thread_id: &str, cause: ProviderAdapterV2Error) -> Self {
        let reason = if matches!(cause, ProviderAdapterV2Error::SessionStopped { .. }) {
            McpAppRequestErrorReason::SessionStopped
        } else {
            McpAppRequestErrorReason::RequestFailed
        };
        Self::caused(thread_id, reason, cause)
    }
}

impl fmt::Display for McpAppRequestError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self.reason {
            McpAppRequestErrorReason::NotAnApp => "This tool call has no MCP app.",
            McpAppRequestErrorReason::ProviderUnsupported => {
                "This thread's provider cannot run MCP app requests."
            }
            McpAppRequestErrorReason::SessionStopped => {
                "The app's thread is not running. Send a message in the thread that created it to use the app again."
            }
            McpAppRequestErrorReason::ToolNotCallable => "This app cannot call that tool.",
            McpAppRequestErrorReason::UnsupportedContent => {
                "Only text and structured content are supported."
            }
            McpAppRequestErrorReason::RequestFailed => "The app's MCP server request failed.",
        })
    }
}

impl Error for McpAppRequestError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.cause
            .as_deref()
            .map(|cause| cause as &(dyn Error + 'static))
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpAppCallToolInput {
    pub thread_id: String,
    pub item_id: String,
    pub name: String,
    pub arguments: Map<String, Value>,
}

pub type McpAppCallToolResult = ProviderAdapterV2McpCallToolResult;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpAppToolInfoInput {
    pub thread_id: String,
    pub item_id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpAppToolInfo {
    pub callable: bool,
    pub read_only: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpAppReadResourceInput {
    pub thread_id: String,
    pub item_id: String,
    pub uri: String,
}

pub type McpAppReadResourceResult = ProviderAdapterV2McpResourceContents;

/// Replaces prior context; no content clears it.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpAppUpdateModelContextInput {
    pub thread_id: String,
    pub item_id: String,
    pub conversation_thread_id: String,
    #[serde(default, deserialize_with = "optional")]
    pub content: Option<Vec<Value>>,
    #[serde(default, deserialize_with = "optional")]
    pub structured_content: Option<Map<String, Value>>,
}

/// The fields of `McpAppReference` these requests use.
struct McpAppReference {
    server: String,
    tool: String,
}

fn mcp_app_from_tool_item(item: &Value) -> Option<McpAppReference> {
    let compact = compact_dynamic_tool_output(item.get("output"))?;
    let app = compact.get(MCP_APP_OUTPUT_KEY)?;
    let server = app.get("server")?.as_str()?;
    let tool = app.get("tool")?.as_str()?;
    let tool_name = item.get("toolName")?.as_str()?;
    (tool_name == format!("{server}.{tool}") || tool_name == claude_mcp_tool_name(server, tool))
        .then(|| McpAppReference {
            server: server.to_owned(),
            tool: tool.to_owned(),
        })
}

/// `mcpAppToolCallableByApp`.
fn mcp_app_tool_callable_by_app(meta: Option<&Value>) -> bool {
    meta.and_then(|meta| meta.get("ui"))
        .and_then(|ui| ui.get("visibility"))
        .and_then(Value::as_array)
        .is_none_or(|visibility| visibility.iter().any(|entry| entry.as_str() == Some("app")))
}

fn read_only_hint(tool: &ProviderAdapterV2McpTool) -> bool {
    let hint = tool
        .annotations
        .as_ref()
        .and_then(|a| a.get("readOnlyHint"));
    hint == Some(&Value::Bool(true))
}

fn tool_title(tool: &ProviderAdapterV2McpTool) -> Option<String> {
    let title = tool.annotations.as_ref()?.get("title")?.as_str()?;
    Some(title.to_owned())
}

struct ResolvedApp {
    app: McpAppReference,
    provider_thread_id: String,
}

struct Resolved {
    app: McpAppReference,
    provider_thread: Value,
    mcp_apps: Arc<dyn ProviderAdapterV2McpApps>,
}

/// Reports stopped sessions without starting them; app views must not spend provider turns.
pub struct McpAppRequests {
    pub orchestrator: Arc<dyn ThreadTurnItems>,
    pub thread_management: Arc<dyn ThreadManagement>,
    pub provider_sessions: Arc<dyn LiveProviderSessions>,
    pub model_context: Arc<dyn AppModelContext>,
}

impl McpAppRequests {
    async fn resolve_app(
        &self,
        thread_id: &str,
        item_id: &str,
    ) -> Result<ResolvedApp, McpAppRequestError> {
        let item = self
            .orchestrator
            .get_turn_item(thread_id, item_id)
            .await
            .map_err(|cause| McpAppRequestError::request_failed(thread_id, cause))?;
        item.as_ref()
            .filter(|item| item.get("type").and_then(Value::as_str) == Some("dynamic_tool"))
            .and_then(|item| {
                Some(ResolvedApp {
                    app: mcp_app_from_tool_item(item)?,
                    provider_thread_id: item.get("providerThreadId")?.as_str()?.to_owned(),
                })
            })
            .ok_or_else(|| McpAppRequestError::new(thread_id, McpAppRequestErrorReason::NotAnApp))
    }

    async fn resolve(
        &self,
        thread_id: &str,
        item_id: &str,
    ) -> Result<Resolved, McpAppRequestError> {
        let ResolvedApp {
            app,
            provider_thread_id,
        } = self.resolve_app(thread_id, item_id).await?;
        let projection = self
            .thread_management
            .get_thread_records(
                thread_id,
                &[ProjectionRecordField::ProviderThreads],
                ProjectionRecordFilter::default(),
            )
            .await
            .map_err(|cause| McpAppRequestError::request_failed(thread_id, cause))?;
        let stopped =
            || McpAppRequestError::new(thread_id, McpAppRequestErrorReason::SessionStopped);
        let provider_thread = projection
            .provider_threads
            .into_iter()
            .find(|candidate| {
                candidate.get("id").and_then(Value::as_str) == Some(provider_thread_id.as_str())
            })
            .ok_or_else(stopped)?;
        let provider_session_id = provider_thread
            .get("providerSessionId")
            .and_then(Value::as_str)
            .ok_or_else(stopped)?;
        let runtime = self
            .provider_sessions
            .get(provider_session_id)
            .await
            .map_err(|cause| McpAppRequestError::request_failed(thread_id, cause))?
            .ok_or_else(stopped)?;
        let mcp_apps = runtime.mcp_apps().ok_or_else(|| {
            McpAppRequestError::new(thread_id, McpAppRequestErrorReason::ProviderUnsupported)
        })?;
        Ok(Resolved {
            app,
            provider_thread,
            mcp_apps,
        })
    }

    async fn find_tool(
        &self,
        thread_id: &str,
        resolved: &Resolved,
        name: &str,
    ) -> Result<Option<ProviderAdapterV2McpTool>, McpAppRequestError> {
        let tools = resolved
            .mcp_apps
            .list_tools(ProviderAdapterV2McpListToolsInput {
                provider_thread: resolved.provider_thread.clone(),
                server: resolved.app.server.clone(),
            })
            .await
            .map_err(|cause| McpAppRequestError::adapter_failure(thread_id, cause))?;
        Ok(tools.into_iter().find(|tool| tool.name == name))
    }

    pub async fn tool_info(
        &self,
        input: McpAppToolInfoInput,
    ) -> Result<McpAppToolInfo, McpAppRequestError> {
        let resolved = self.resolve(&input.thread_id, &input.item_id).await?;
        let tool = self
            .find_tool(&input.thread_id, &resolved, &input.name)
            .await?;
        Ok(McpAppToolInfo {
            callable: tool
                .as_ref()
                .is_some_and(|tool| mcp_app_tool_callable_by_app(tool._meta.as_ref())),
            read_only: tool.as_ref().is_some_and(read_only_hint),
            title: tool.as_ref().and_then(tool_title),
            tool: tool
                .map(serde_json::to_value)
                .transpose()
                .map_err(|cause| McpAppRequestError::request_failed(&input.thread_id, cause))?,
        })
    }

    pub async fn call_tool(
        &self,
        input: McpAppCallToolInput,
    ) -> Result<McpAppCallToolResult, McpAppRequestError> {
        let resolved = self.resolve(&input.thread_id, &input.item_id).await?;
        // Enforce hidden-tool restrictions server-side; client checks cannot enforce the spec.
        let tool = self
            .find_tool(&input.thread_id, &resolved, &input.name)
            .await?;
        if !tool.is_some_and(|tool| mcp_app_tool_callable_by_app(tool._meta.as_ref())) {
            return Err(McpAppRequestError::new(
                &input.thread_id,
                McpAppRequestErrorReason::ToolNotCallable,
            ));
        }
        resolved
            .mcp_apps
            .call_tool(ProviderAdapterV2McpCallToolInput {
                provider_thread: resolved.provider_thread,
                server: resolved.app.server,
                tool: input.name,
                arguments: Value::Object(input.arguments),
            })
            .await
            .map_err(|cause| McpAppRequestError::adapter_failure(&input.thread_id, cause))
    }

    pub async fn read_resource(
        &self,
        input: McpAppReadResourceInput,
    ) -> Result<McpAppReadResourceResult, McpAppRequestError> {
        let resolved = self.resolve(&input.thread_id, &input.item_id).await?;
        resolved
            .mcp_apps
            .read_resource(ProviderAdapterV2McpReadResourceInput {
                provider_thread: resolved.provider_thread,
                server: resolved.app.server,
                uri: input.uri,
            })
            .await
            .map_err(|cause| McpAppRequestError::adapter_failure(&input.thread_id, cause))
    }

    async fn descends_from(
        &self,
        thread_id: &str,
        ancestor_id: &str,
    ) -> Result<bool, McpAppRequestError> {
        let mut seen = HashSet::new();
        let mut current = Some(thread_id.to_owned());
        while let Some(id) = current {
            if id == ancestor_id {
                return Ok(true);
            }
            if !seen.insert(id.clone()) {
                break;
            }
            let records = self
                .thread_management
                .get_thread_records(&id, &[], ProjectionRecordFilter::default())
                .await
                .map_err(|cause| McpAppRequestError::request_failed(thread_id, cause))?;
            let lineage = &records.thread["lineage"];
            current = (lineage["relationshipToParent"] == "fork")
                .then(|| lineage["parentThreadId"].as_str().map(str::to_owned))
                .flatten();
        }
        Ok(false)
    }

    pub async fn update_model_context(
        &self,
        input: McpAppUpdateModelContextInput,
    ) -> Result<(), McpAppRequestError> {
        let ResolvedApp { app, .. } = self.resolve_app(&input.thread_id, &input.item_id).await?;
        // Context belongs only to the app's thread or its descendants.
        if !self
            .descends_from(&input.conversation_thread_id, &input.thread_id)
            .await?
        {
            return Err(McpAppRequestError::new(
                &input.thread_id,
                McpAppRequestErrorReason::NotAnApp,
            ));
        }
        let mut texts = Vec::new();
        for block in input.content.unwrap_or_default() {
            let text = (block.get("type").and_then(Value::as_str) == Some("text"))
                .then(|| block.get("text").and_then(Value::as_str))
                .flatten();
            let Some(text) = text else {
                return Err(McpAppRequestError::new(
                    &input.thread_id,
                    McpAppRequestErrorReason::UnsupportedContent,
                ));
            };
            texts.push(text.to_owned());
        }
        if let Some(structured_content) = input.structured_content {
            let encoded = js_json::stringify(&Value::Object(structured_content))
                .map_err(|cause| McpAppRequestError::request_failed(&input.thread_id, cause))?;
            texts.push(encoded);
        }
        let text = texts.join("\n");
        if text.len() > MCP_APP_MODEL_CONTEXT_MAX_BYTES {
            return Err(McpAppRequestError::request_failed(
                &input.thread_id,
                "Model context is too large.",
            ));
        }
        self.model_context
            .set(McpAppModelContextInput {
                thread_id: &input.conversation_thread_id,
                item_id: &input.item_id,
                server: &app.server,
                tool: &app.tool,
                text: &text,
            })
            .await
            .map_err(|cause| McpAppRequestError::request_failed(&input.thread_id, cause))
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(crate) mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use futures::FutureExt;
    use ortres_orchestration::orchestrator::{OrchestratorError, OrchestratorV2DispatchResult};
    use ortres_orchestration::thread_management_service::ThreadManagementFailure;
    use ortres_provider::provider_adapter_input::{
        ProviderAdapterV2EnsureThreadInput, ProviderAdapterV2InterruptInput,
        ProviderAdapterV2RuntimeRequestResponseInput, ProviderAdapterV2SteerInput,
        ProviderAdapterV2TurnInput,
    };
    use ortres_provider::provider_core::server_provider_adapter::{
        ProviderAdapterV2EventStream, ProviderAdapterV2ForkThreadInput, ProviderAdapterV2McpSignIn,
        ProviderAdapterV2ReadThreadSnapshotInput, ProviderAdapterV2ResumeThreadInput,
        ProviderAdapterV2RollbackThreadInput, ProviderAdapterV2SessionRuntime,
        ProviderAdapterV2ThreadSnapshot,
    };
    use ortres_store::thread_records::records::ThreadRecords;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;
    use crate::thread_management_input::LiveProviderSession;

    type Answer<T> = BoxFuture<'static, Result<T, ProviderAdapterV2Error>>;

    /// A session that only answers for its MCP members.
    #[derive(Default)]
    pub(crate) struct Runtime {
        pub(crate) mcp_apps: Option<Arc<dyn ProviderAdapterV2McpApps>>,
        pub(crate) mcp_sign_in: Option<Arc<dyn ProviderAdapterV2McpSignIn>>,
    }

    impl ProviderAdapterV2SessionRuntime for Runtime {
        fn instance_id(&self) -> &str {
            "claudeAgent"
        }

        fn driver(&self) -> &str {
            "claudeAgent"
        }

        fn provider_session_id(&self) -> &str {
            "provider-session-app"
        }

        fn provider_session(&self) -> Value {
            Value::Null
        }

        fn events(&self) -> ProviderAdapterV2EventStream {
            Box::pin(futures::stream::empty())
        }

        fn ensure_thread(&self, _: ProviderAdapterV2EnsureThreadInput) -> Answer<Value> {
            panic!("unused ensureThread")
        }

        fn resume_thread(&self, _: ProviderAdapterV2ResumeThreadInput) -> Answer<Value> {
            panic!("unused resumeThread")
        }

        fn start_turn(&self, _: ProviderAdapterV2TurnInput) -> Answer<()> {
            panic!("unused startTurn")
        }

        fn steer_turn(&self, _: ProviderAdapterV2SteerInput) -> Answer<()> {
            panic!("unused steerTurn")
        }

        fn interrupt_turn(&self, _: ProviderAdapterV2InterruptInput) -> Answer<()> {
            panic!("unused interruptTurn")
        }

        fn respond_to_runtime_request(
            &self,
            _: ProviderAdapterV2RuntimeRequestResponseInput,
        ) -> Answer<()> {
            panic!("unused respondToRuntimeRequest")
        }

        fn read_thread_snapshot(
            &self,
            _: ProviderAdapterV2ReadThreadSnapshotInput,
        ) -> Answer<ProviderAdapterV2ThreadSnapshot> {
            panic!("unused readThreadSnapshot")
        }

        fn mcp_apps(&self) -> Option<Arc<dyn ProviderAdapterV2McpApps>> {
            self.mcp_apps.clone()
        }

        fn mcp_sign_in(&self) -> Option<Arc<dyn ProviderAdapterV2McpSignIn>> {
            self.mcp_sign_in.clone()
        }

        fn rollback_thread(
            &self,
            _: ProviderAdapterV2RollbackThreadInput,
        ) -> Answer<ProviderAdapterV2ThreadSnapshot> {
            panic!("unused rollbackThread")
        }

        fn fork_thread(&self, _: ProviderAdapterV2ForkThreadInput) -> Answer<Value> {
            panic!("unused forkThread")
        }
    }

    pub(crate) struct Sessions(pub(crate) LiveProviderSession);

    impl LiveProviderSessions for Sessions {
        fn get(&self, _: &str) -> BoxFuture<'static, LiveProviderSession> {
            futures::future::ready(self.0.clone()).boxed()
        }
    }

    const THREAD_ID: &str = "thread-app";
    const ITEM_ID: &str = "item-app";
    const FORK_ID: &str = "thread-fork";
    const UNRELATED_ID: &str = "thread-unrelated";

    fn deep_fork_id(depth: u32) -> String {
        format!("thread-deep-{depth}")
    }

    fn parent_of(id: &str) -> Option<String> {
        match id {
            FORK_ID => Some(THREAD_ID.to_owned()),
            "thread-cycle-a" => Some("thread-cycle-b".to_owned()),
            "thread-cycle-b" => Some("thread-cycle-a".to_owned()),
            _ => {
                let depth: u32 = id.strip_prefix("thread-deep-")?.parse().ok()?;
                Some(if depth == 1 {
                    THREAD_ID.to_owned()
                } else {
                    deep_fork_id(depth - 1)
                })
            }
        }
    }

    struct Threads {
        provider_thread: Value,
    }

    impl ThreadManagement for Threads {
        fn get_thread_records<'a>(
            &'a self,
            thread_id: &'a str,
            _: &'a [ProjectionRecordField],
            _: ProjectionRecordFilter,
        ) -> BoxFuture<'a, Result<ThreadRecords, OrchestratorError>> {
            let answer = if thread_id == "thread-broken" {
                Err(OrchestratorError::Projection {
                    thread_id: thread_id.to_owned(),
                    cause: None,
                })
            } else {
                let parent = parent_of(thread_id);
                let relationship = parent.as_ref().map(|_| "fork");
                Ok(ThreadRecords {
                    thread: json!({"lineage": {
                        "parentThreadId": parent,
                        "relationshipToParent": relationship,
                    }}),
                    provider_threads: vec![self.provider_thread.clone()],
                    ..ThreadRecords::default()
                })
            };
            futures::future::ready(answer).boxed()
        }

        fn dispatch<'a>(
            &'a self,
            _: &'a Value,
        ) -> BoxFuture<'a, Result<OrchestratorV2DispatchResult, ThreadManagementFailure>> {
            panic!("unused dispatch")
        }
    }

    struct Items(Option<Value>, bool);

    impl ThreadTurnItems for Items {
        fn get_turn_item<'a>(
            &'a self,
            thread_id: &'a str,
            _: &'a str,
        ) -> BoxFuture<'a, Result<Option<Value>, OrchestratorError>> {
            let answer = if self.1 {
                Err(OrchestratorError::Projection {
                    thread_id: thread_id.to_owned(),
                    cause: None,
                })
            } else {
                Ok(self.0.clone())
            };
            futures::future::ready(answer).boxed()
        }
    }

    #[derive(Default)]
    struct Stored(Mutex<HashMap<String, String>>);

    impl Stored {
        fn get(&self, thread_id: &str) -> Option<String> {
            let stored = self.0.lock().unwrap();
            stored.get(&format!("{thread_id}/{ITEM_ID}")).cloned()
        }
    }

    impl AppModelContext for Stored {
        fn set<'a>(
            &'a self,
            entry: McpAppModelContextInput<'a>,
        ) -> BoxFuture<'a, Result<(), McpAppModelContextError>> {
            let key = format!("{}/{}", entry.thread_id, entry.item_id);
            let mut stored = self.0.lock().unwrap();
            if entry.text.trim().is_empty() {
                stored.remove(&key);
            } else {
                stored.insert(key, entry.text.to_owned());
            }
            futures::future::ready(Ok(())).boxed()
        }
    }

    #[derive(Default)]
    struct Apps {
        calls: Mutex<Vec<(String, String)>>,
        stopped: bool,
    }

    impl ProviderAdapterV2McpApps for Apps {
        fn list_tools(
            &self,
            _: ProviderAdapterV2McpListToolsInput,
        ) -> Answer<Vec<ProviderAdapterV2McpTool>> {
            let tool = |name: &str, meta: Option<Value>, annotations: Option<Value>| {
                ProviderAdapterV2McpTool {
                    name: name.to_owned(),
                    input_schema: json!({"type": "object"}),
                    _meta: meta,
                    annotations,
                    rest: Map::from_iter([("description".to_owned(), json!("Does it."))]),
                }
            };
            let tools = vec![
                tool("refresh", None, Some(json!({"readOnlyHint": true}))),
                tool(
                    "model_only",
                    Some(json!({"ui": {"visibility": ["model"]}})),
                    None,
                ),
            ];
            futures::future::ready(Ok(tools)).boxed()
        }

        fn call_tool(
            &self,
            input: ProviderAdapterV2McpCallToolInput,
        ) -> Answer<ProviderAdapterV2McpCallToolResult> {
            self.calls.lock().unwrap().push((input.server, input.tool));
            futures::future::ready(Ok(ProviderAdapterV2McpCallToolResult {
                content: vec![json!({"type": "text", "text": "ok"})],
                structured_content: None,
                is_error: None,
                _meta: None,
            }))
            .boxed()
        }

        fn read_resource(
            &self,
            _: ProviderAdapterV2McpReadResourceInput,
        ) -> Answer<ProviderAdapterV2McpResourceContents> {
            let answer = if self.stopped {
                Err(ProviderAdapterV2Error::SessionStopped {
                    driver: "claudeAgent".to_owned(),
                })
            } else {
                Ok(ProviderAdapterV2McpResourceContents {
                    contents: Vec::new(),
                })
            };
            futures::future::ready(answer).boxed()
        }
    }

    fn app_item() -> Value {
        json!({
            "id": ITEM_ID,
            "threadId": THREAD_ID,
            "providerThreadId": "provider-thread-app",
            "type": "dynamic_tool",
            "toolName": "weather.get_weather",
            "input": {},
            "output": {"t3McpApp": {
                "attachmentId": "thread-app-00000000-0000-0000-0000-000000000000-html",
                "server": "weather",
                "tool": "get_weather",
                "resourceUri": "ui://weather/dashboard",
            }},
        })
    }

    fn provider_thread() -> Value {
        json!({"id": "provider-thread-app", "providerSessionId": "provider-session-app"})
    }

    struct World {
        requests: McpAppRequests,
        stored: Arc<Stored>,
    }

    fn world_with(items: Items, provider_thread: Value, sessions: LiveProviderSession) -> World {
        let stored = Arc::new(Stored::default());
        World {
            requests: McpAppRequests {
                orchestrator: Arc::new(items),
                thread_management: Arc::new(Threads { provider_thread }),
                provider_sessions: Arc::new(Sessions(sessions)),
                model_context: stored.clone(),
            },
            stored,
        }
    }

    fn live(mcp_apps: Option<Arc<dyn ProviderAdapterV2McpApps>>) -> LiveProviderSession {
        Ok(Some(Arc::new(Runtime {
            mcp_apps,
            ..Runtime::default()
        })))
    }

    fn world(sessions: LiveProviderSession) -> World {
        world_with(Items(Some(app_item()), false), provider_thread(), sessions)
    }

    fn call(name: &str) -> McpAppCallToolInput {
        McpAppCallToolInput {
            thread_id: THREAD_ID.to_owned(),
            item_id: ITEM_ID.to_owned(),
            name: name.to_owned(),
            arguments: Map::new(),
        }
    }

    fn read() -> McpAppReadResourceInput {
        McpAppReadResourceInput {
            thread_id: THREAD_ID.to_owned(),
            item_id: ITEM_ID.to_owned(),
            uri: "ui://weather/app.html".to_owned(),
        }
    }

    fn update(conversation_thread_id: &str, content: Value) -> McpAppUpdateModelContextInput {
        McpAppUpdateModelContextInput {
            thread_id: THREAD_ID.to_owned(),
            item_id: ITEM_ID.to_owned(),
            conversation_thread_id: conversation_thread_id.to_owned(),
            content: content.as_array().cloned(),
            structured_content: None,
        }
    }

    async fn reason<T: fmt::Debug>(
        request: impl Future<Output = Result<T, McpAppRequestError>>,
    ) -> &'static str {
        request.await.unwrap_err().reason.as_str()
    }

    #[tokio::test]
    async fn calls_tools_on_the_apps_own_server_and_reports_their_read_only_hint() {
        let apps = Arc::new(Apps::default());
        let world = world(live(Some(apps.clone())));
        let result = world.requests.call_tool(call("refresh")).await.unwrap();
        assert_eq!(
            serde_json::to_value(result).unwrap(),
            json!({"content": [{"type": "text", "text": "ok"}]})
        );
        assert_eq!(
            apps.calls.lock().unwrap().last().cloned(),
            Some(("weather".to_owned(), "refresh".to_owned()))
        );
        let info = world
            .requests
            .tool_info(McpAppToolInfoInput {
                thread_id: THREAD_ID.to_owned(),
                item_id: ITEM_ID.to_owned(),
                name: "refresh".to_owned(),
            })
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(info).unwrap(),
            json!({
                "callable": true,
                "readOnly": true,
                "tool": {
                    "name": "refresh",
                    "inputSchema": {"type": "object"},
                    "annotations": {"readOnlyHint": true},
                    "description": "Does it.",
                },
            })
        );
    }

    #[test]
    fn a_model_context_that_is_null_is_refused_and_does_not_clear_the_context() {
        let decode = |field: &str, value: Value| {
            let mut input = json!({
                "threadId": THREAD_ID, "itemId": ITEM_ID, "conversationThreadId": THREAD_ID,
            });
            input[field] = value;
            serde_json::from_value::<McpAppUpdateModelContextInput>(input).is_ok()
        };
        assert!(decode("content", json!([])));
        assert!(decode("structuredContent", json!({})));
        assert!(!decode("content", Value::Null));
        assert!(!decode("structuredContent", Value::Null));
    }

    #[tokio::test]
    async fn refuses_tools_hidden_from_apps_or_missing_from_the_server() {
        let apps = Arc::new(Apps::default());
        let world = world(live(Some(apps.clone())));
        for name in ["model_only", "unknown"] {
            assert_eq!(
                reason(world.requests.call_tool(call(name))).await,
                "tool-not-callable"
            );
        }
        assert_eq!(apps.calls.lock().unwrap().len(), 0);
    }

    #[tokio::test]
    async fn reports_a_provider_whose_process_has_stopped_as_a_stopped_session() {
        let world = world(live(Some(Arc::new(Apps {
            stopped: true,
            ..Apps::default()
        }))));
        assert_eq!(
            reason(world.requests.read_resource(read())).await,
            "session-stopped"
        );
    }

    #[tokio::test]
    async fn keeps_each_apps_latest_model_context_without_a_live_session() {
        let world = world(Ok(None));
        let own = |content| update(THREAD_ID, content);
        world
            .requests
            .update_model_context(own(json!([{"type": "text", "text": "  indented value  "}])))
            .await
            .unwrap();
        assert_eq!(
            world.stored.get(THREAD_ID).as_deref(),
            Some("  indented value  ")
        );
        let mut filtered = own(json!([{"type": "text", "text": "Filtered to overdue"}]));
        filtered.structured_content = json!({"filter": "overdue"}).as_object().cloned();
        world.requests.update_model_context(filtered).await.unwrap();
        assert_eq!(
            world.stored.get(THREAD_ID).as_deref(),
            Some("Filtered to overdue\n{\"filter\":\"overdue\"}")
        );
        let image = own(json!([{"type": "image", "data": "x"}]));
        assert_eq!(
            reason(world.requests.update_model_context(image)).await,
            "unsupported-content"
        );
        let large = own(json!([{"type": "text", "text": "表".repeat(6000)}]));
        assert_eq!(
            reason(world.requests.update_model_context(large)).await,
            "request-failed"
        );
        world
            .requests
            .update_model_context(own(Value::Null))
            .await
            .unwrap();
        assert_eq!(world.stored.get(THREAD_ID), None);
    }

    #[tokio::test]
    async fn stores_a_forks_model_context_under_the_fork_and_refuses_unrelated_threads() {
        let world = world(Ok(None));
        let content = json!([{"type": "text", "text": "Seen from the fork"}]);
        world
            .requests
            .update_model_context(update(FORK_ID, content.clone()))
            .await
            .unwrap();
        assert_eq!(
            world.stored.get(FORK_ID).as_deref(),
            Some("Seen from the fork")
        );
        assert_eq!(world.stored.get(THREAD_ID), None);
        let unrelated = update(UNRELATED_ID, content.clone());
        assert_eq!(
            reason(world.requests.update_model_context(unrelated)).await,
            "not-an-app"
        );
        world
            .requests
            .update_model_context(update(&deep_fork_id(70), content))
            .await
            .unwrap();
        assert!(world.stored.get(&deep_fork_id(70)).is_some());
    }

    #[tokio::test]
    async fn a_cycle_in_the_fork_lineage_ends() {
        let world = world(Ok(None));
        let input = update("thread-cycle-a", json!([]));
        assert_eq!(
            reason(world.requests.update_model_context(input)).await,
            "not-an-app"
        );
    }

    #[tokio::test]
    async fn a_failed_lineage_read_names_the_conversation_thread() {
        let world = world(Ok(None));
        let input = update("thread-broken", json!([]));
        let error = world
            .requests
            .update_model_context(input)
            .await
            .unwrap_err();
        assert_eq!(error.reason.as_str(), "request-failed");
        assert_eq!(error.thread_id, "thread-broken");
    }

    #[tokio::test]
    async fn an_item_without_an_app_or_a_provider_thread_is_not_an_app() {
        let mut command = app_item();
        command["type"] = json!("command_execution");
        let mut no_thread = app_item();
        no_thread["providerThreadId"] = Value::Null;
        let mut other_tool = app_item();
        other_tool["toolName"] = json!("other.get_weather");
        for item in [None, Some(command), Some(no_thread), Some(other_tool)] {
            let world = world_with(Items(item, false), provider_thread(), live(None));
            assert_eq!(
                reason(world.requests.read_resource(read())).await,
                "not-an-app"
            );
        }
    }

    #[tokio::test]
    async fn a_provider_thread_without_a_session_id_is_a_stopped_session() {
        for thread in [
            json!({"id": "provider-thread-app"}),
            json!({"id": "provider-thread-app", "providerSessionId": null}),
            json!({"id": "another", "providerSessionId": "provider-session-app"}),
        ] {
            let world = world_with(Items(Some(app_item()), false), thread, live(None));
            assert_eq!(
                reason(world.requests.read_resource(read())).await,
                "session-stopped"
            );
        }
    }

    #[tokio::test]
    async fn a_provider_without_mcp_apps_is_unsupported() {
        let world = world(live(None));
        assert_eq!(
            reason(world.requests.read_resource(read())).await,
            "provider-unsupported"
        );
    }

    #[tokio::test]
    async fn a_failed_turn_item_read_fails_the_request_with_its_cause() {
        let world = world_with(Items(None, true), provider_thread(), live(None));
        let error = world.requests.read_resource(read()).await.unwrap_err();
        assert_eq!(error.to_string(), "The app's MCP server request failed.");
        assert_eq!(error.thread_id, THREAD_ID);
        assert!(error.source().is_some());
    }
}
