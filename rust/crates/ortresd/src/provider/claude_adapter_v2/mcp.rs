//! The MCP servers and tool approvals a query starts with, and the key that says whether a live
//! query can serve a turn.

use std::path::Path;

use ortres_provider::claude_query_options::ClaudeRuntimeQueryPolicy;
use ortres_provider::provider_core::server_mcp_scope::MarketplaceMcpSessionScope;
use ortres_provider::server_mcp_session::McpProviderSessionConfig;
use serde_json::{Map, Value, json};

use super::selection::to_json;
use crate::agent_assets::agent_assets_scanner::layer::{
    LibraryClaudePlugin, LibraryMcpServerConfig, LibraryMcpServerSelection, StringRecord,
    ensure_library_claude_plugin, read_library_mcp_server_selection,
};

pub const CLAUDE_T3_MCP_TOOL_WILDCARD: &str = "mcp__t3-code__*";

/// Keep in sync with the toolkit's read-only annotations, as `ClaudeAdapterV2.ts` does.
pub const CLAUDE_READ_ONLY_T3_MCP_ALLOWED_TOOLS: [&str; 18] = [
    "mcp__t3-code__orchestrator_capabilities",
    "mcp__t3-code__list_scheduled_tasks",
    "mcp__t3-code__t3_background_wait",
    "mcp__t3-code__t3_thread_list",
    "mcp__t3-code__t3_thread_wait",
    "mcp__t3-code__t3_worktree_status",
    "mcp__t3-code__t3_worktree_list",
    "mcp__t3-code__t3_project_list",
    "mcp__t3-code__t3_project_read",
    "mcp__t3-code__t3_thread_search",
    "mcp__t3-code__t3_preview_list",
    "mcp__t3-code__t3_environment_read",
    "mcp__t3-code__t3_environment_links",
    "mcp__t3-code__t3_theme_read",
    "mcp__t3-code__html_preview",
    "mcp__t3-code__html_render",
    "mcp__t3-code__send_to_user",
    "mcp__t3-code__t3_submit_output",
];

/// `request_secret` can wait an hour; exceed Claude's default 60 s timeout.
pub const CLAUDE_T3_MCP_TOOL_TIMEOUT_MS: u64 = 65 * 60 * 1_000;

/// `claudeMcpQueryOverrides`' result, joined with the shared library's servers.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ClaudeMcpQueryOverrides {
    pub allowed_tools: Option<Vec<String>>,
    pub disallowed_tools: Option<Vec<String>>,
    pub mcp_servers: Option<Map<String, Value>>,
}

/// `claudeMcpQueryOverrides`: `allowedTools` pre-approves calls, for headless modes; a read-only
/// sandbox pre-approves only tools annotated read-only.
pub fn claude_mcp_query_overrides(
    mcp_session: Option<&McpProviderSessionConfig>,
    read_only_sandbox: bool,
    allowed_tools: Option<&[&str]>,
) -> ClaudeMcpQueryOverrides {
    let mut allowed: Option<Vec<String>> =
        allowed_tools.map(|tools| tools.iter().map(|tool| (*tool).to_owned()).collect());
    let Some(session) = mcp_session else {
        return ClaudeMcpQueryOverrides {
            allowed_tools: allowed,
            ..ClaudeMcpQueryOverrides::default()
        };
    };
    let ours: &[&str] = if read_only_sandbox {
        &CLAUDE_READ_ONLY_T3_MCP_ALLOWED_TOOLS
    } else {
        &[CLAUDE_T3_MCP_TOOL_WILDCARD]
    };
    let list = allowed.get_or_insert_default();
    for tool in ours {
        if !list.iter().any(|known| known == tool) {
            list.push((*tool).to_owned());
        }
    }
    let mut servers = Map::new();
    servers.insert(
        "t3-code".to_owned(),
        json!({
            "type": "http",
            "url": session.endpoint,
            "headers": { "Authorization": session.authorization_header },
            "timeout": CLAUDE_T3_MCP_TOOL_TIMEOUT_MS,
        }),
    );
    ClaudeMcpQueryOverrides {
        allowed_tools: allowed,
        disallowed_tools: None,
        mcp_servers: Some(servers),
    }
}

/// `claudeEffectiveQueryPolicyKey`. Live-query reuse must include MCP pre-approvals, which can
/// differ for the same policy. Folders and library skills are read when a query starts, so a
/// changed list needs a new one.
pub fn claude_effective_query_policy_key(
    query_policy: &ClaudeRuntimeQueryPolicy,
    overrides: &ClaudeMcpQueryOverrides,
    workspace: Option<&Value>,
    library_skills: Option<&Value>,
) -> String {
    let mut policy = Map::new();
    policy.insert(
        "permissionMode".to_owned(),
        json!(query_policy.permission_mode),
    );
    if let Some(tools) = query_policy.tools {
        policy.insert("tools".to_owned(), json!(tools));
    }
    let allowed_tools = match &overrides.allowed_tools {
        Some(tools) => Some(json!(tools)),
        None => query_policy.allowed_tools.map(|tools| json!(tools)),
    };
    if let Some(tools) = allowed_tools {
        policy.insert("allowedTools".to_owned(), tools);
    }
    if query_policy.allow_dangerously_skip_permissions {
        policy.insert("allowDangerouslySkipPermissions".to_owned(), json!(true));
    }
    policy.insert(
        "installPermissionCallback".to_owned(),
        json!(query_policy.install_permission_callback),
    );
    let mut key = Map::new();
    if let Some(workspace) = workspace {
        key.insert("workspace".to_owned(), workspace.clone());
    }
    if let Some(skills) = library_skills {
        key.insert("librarySkills".to_owned(), skills.clone());
    }
    key.insert(
        "runtimePolicy".to_owned(),
        json!(Value::Object(policy).to_string()),
    );
    if let Some(tools) = &overrides.disallowed_tools {
        key.insert("disallowedTools".to_owned(), json!(tools));
    }
    if let Some(servers) = &overrides.mcp_servers {
        key.insert("mcpServers".to_owned(), Value::Object(servers.clone()));
    }
    Value::Object(key).to_string()
}

fn record(entries: &StringRecord) -> Value {
    Value::Object(
        entries
            .iter()
            .map(|(name, value)| (name.clone(), json!(value)))
            .collect(),
    )
}

fn library_server(config: &LibraryMcpServerConfig) -> Value {
    let (mut server, name, variables) = match config {
        LibraryMcpServerConfig::Stdio { command, args, env } => (
            json!({ "type": "stdio", "command": command, "args": args }),
            "env",
            env,
        ),
        LibraryMcpServerConfig::Remote { kind, url, headers } => {
            (json!({ "type": kind, "url": url }), "headers", headers)
        }
    };
    if let Some(variables) = variables {
        server[name] = record(variables);
    }
    server
}

/// Skills and MCP servers installed once in the shared library, which apply to every session.
#[derive(Default)]
pub(super) struct SharedLibrary {
    selection: LibraryMcpServerSelection,
    plugin: Option<LibraryClaudePlugin>,
}

impl SharedLibrary {
    /// The library's servers, filtered to the thread's project and agent and to the tools
    /// Marketplace left on.
    pub(super) async fn read(directory: Option<&str>, app_thread: &Value) -> Self {
        let Some(directory) = directory else {
            return Self::default();
        };
        let text = |key: &str| app_thread[key].as_str().map(str::to_owned);
        let scope = MarketplaceMcpSessionScope {
            project_id: text("projectId"),
            provider_instance_id: text("providerInstanceId"),
            agent_profile_id: text("agentProfileId"),
        };
        let directory = Path::new(directory);
        let (selection, plugin) = futures::join!(
            read_library_mcp_server_selection(directory, Some(&scope)),
            ensure_library_claude_plugin(directory),
        );
        Self { selection, plugin }
    }

    pub(super) fn plugin_directory(&self) -> Option<String> {
        self.plugin.as_ref().map(|plugin| plugin.directory.clone())
    }

    pub(super) fn skills(&self) -> Option<Value> {
        self.plugin.as_ref().map(|plugin| to_json(&plugin.skills))
    }

    /// Adds the library's servers and turned-off tools. The app's own server wins a name clash.
    pub(super) fn join(&self, mut overrides: ClaudeMcpQueryOverrides) -> ClaudeMcpQueryOverrides {
        if !self.selection.servers.is_empty() {
            let mut servers: Map<String, Value> = self
                .selection
                .servers
                .iter()
                .map(|(name, config)| (name.clone(), library_server(config)))
                .collect();
            servers.extend(overrides.mcp_servers.take().unwrap_or_default());
            overrides.mcp_servers = Some(servers);
        }
        if !self.selection.disallowed_tools.is_empty() {
            overrides.disallowed_tools = Some(self.selection.disallowed_tools.clone());
        }
        overrides
    }
}
