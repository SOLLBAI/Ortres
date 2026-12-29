//! What a tool that runs here is given, and what it answers.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use futures::future::BoxFuture;
use serde_json::{Map, Value};

use super::mcp_invocation_context::{McpInvocationScope, OrchestratorMcpFailure};
use super::tool_listing::AdvertisedTool;
use crate::db::Store;
use crate::html_render::HtmlRender;
use crate::mcp_tools::{ListedTool, ToolExposure};
use crate::node_calls::NodeCalls;
use crate::orchestrator_runtime::run::{self, RunningThreads};
use crate::owned_tables::OwnedTables;
use crate::pull_request::pull_request_service::live::PullRequestLive;
use crate::source_control::source_control_services::SourceControlServices;

/// The services of this process that tools use. A tool without its service is Node's.
#[derive(Default)]
pub struct McpServices {
    pub tables: Option<Arc<OwnedTables>>,
    pub store: Option<Arc<Store>>,
    pub source_control: Option<Arc<SourceControlServices>>,
    pub secrets_dir: Option<PathBuf>,
    pub pull_requests: Option<Arc<PullRequestLive>>,
    pub html: Option<Arc<HtmlRender>>,
}

/// How many calls to Node all requests to `/mcp` share. A client decides how many it sends, and
/// the threads need Node meanwhile, also to revoke a credential.
const MAX_NODE_CALLS: usize = 16;

/// What the tools of one server share.
pub struct McpHost {
    pub services: McpServices,
    pub node: Arc<NodeCalls>,
    pub state_dir: String,
    exposure: Mutex<ToolExposure>,
    list_changes: AtomicU64,
}

impl McpHost {
    pub fn new(node: &NodeCalls, state_dir: String) -> Self {
        Self {
            services: McpServices::default(),
            node: node.limited(MAX_NODE_CALLS),
            state_dir,
            exposure: Mutex::default(),
            list_changes: AtomicU64::new(0),
        }
    }

    #[must_use]
    pub fn with_services(mut self, services: McpServices) -> Self {
        self.services = services;
        self
    }

    /// The threads this process runs. `/mcp` is answered here only while it does.
    pub fn threads(&self) -> Option<Arc<RunningThreads>> {
        run::running().ok()
    }

    /// `McpToolExposure.search` over what the caller could list. Each request that is answered here
    /// meanwhile tells its client that the list changed.
    pub fn search_tools(
        &self,
        tools: &[AdvertisedTool],
        scope: &McpInvocationScope,
        provider_session_id: &str,
        query: &str,
    ) -> Vec<ListedTool> {
        let visible: Vec<ListedTool> = tools
            .iter()
            .filter(|tool| tool.is_visible(scope))
            .map(|tool| tool.listed.clone())
            .collect();
        let mut exposure = self.exposure.lock().unwrap_or_else(PoisonError::into_inner);
        let found = exposure.search(provider_session_id, query, &visible);
        if !found.is_empty() {
            self.list_changes.fetch_add(1, Ordering::SeqCst);
        }
        found
    }

    pub fn is_listed(&self, provider_session_id: &str, tool: &str) -> bool {
        let exposure = self.exposure.lock().unwrap_or_else(PoisonError::into_inner);
        exposure.is_listed(provider_session_id, tool)
    }

    /// How often the list of a deferring client changed.
    pub fn list_changes(&self) -> u64 {
        self.list_changes.load(Ordering::SeqCst)
    }
}

pub struct ToolCall {
    pub scope: Arc<McpInvocationScope>,
    /// As the client sent them: a handler decodes its own.
    pub arguments: Map<String, Value>,
    pub host: Arc<McpHost>,
}

impl ToolCall {
    /// Whether every argument is one the tool declares. Node words the refusal of another.
    pub fn takes_only(&self, declared: &[&str]) -> bool {
        self.arguments
            .keys()
            .all(|name| declared.contains(&name.as_str()))
    }
}

pub enum ToolOutcome {
    /// The tool's result, sent as structured content and as its JSON text.
    Success(Value),
    /// A result that writes its own content, such as an image.
    #[allow(dead_code)]
    Content { content: Value, structured: Value },
    /// A failure that writes its own content.
    ContentError { content: Value, structured: Value },
    /// A failure the tool declares, such as an [`OrchestratorMcpFailure`].
    Failure(Value),
    /// A declared failure of a tool that does not return its failures: Node sends the message alone.
    ErrorText(String),
    /// A failure it does not declare. Log it first: the client is told nothing of it.
    #[allow(dead_code)]
    Defect,
    /// Node answers this call. Only before the tool's first write.
    ToNode,
}

impl From<OrchestratorMcpFailure> for ToolOutcome {
    fn from(failure: OrchestratorMcpFailure) -> Self {
        serde_json::to_value(failure).map_or(Self::Defect, Self::Failure)
    }
}

/// The future is dropped when the client goes, cancels the call or ends its session.
pub type ToolHandler = fn(ToolCall) -> BoxFuture<'static, ToolOutcome>;
