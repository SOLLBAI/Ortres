use pretty_assertions::{assert_eq, assert_ne};
use serde_json::{Value, json};

use super::super::mcp::{
    CLAUDE_READ_ONLY_T3_MCP_ALLOWED_TOOLS, ClaudeMcpQueryOverrides,
    claude_effective_query_policy_key, claude_mcp_query_overrides,
};
use super::*;
use ortres_provider::claude_query_options::{
    ClaudeBypassAvailability, claude_runtime_query_policy_for_runtime_policy,
};
use ortres_provider::server_mcp_session::McpProviderSessionConfig;

fn pairs(entries: &[(&str, &str)]) -> Vec<(String, String)> {
    entries
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

// 461 "gives delegated children Claude's subagent prompt cache TTL"
#[test]
fn delegated_children_get_the_subagent_prompt_cache_ttl() {
    let thread =
        |relationship: Value| json!({ "lineage": { "relationshipToParent": relationship } });
    let ttl = |environment: &[(&str, &str)], relationship: Value| {
        let environment = claude_query_environment(
            &pairs(environment),
            &thread(relationship),
            Some("5m"),
            false,
        );
        environment_value(&environment, "CLAUDE_CODE_PROMPT_CACHE_TTL").map(str::to_owned)
    };
    let path = ("PATH", "/bin");
    assert_eq!(ttl(&[path], json!("subagent")).as_deref(), Some("5m"));
    assert_eq!(ttl(&[path], Value::Null), None);
    assert_eq!(ttl(&[path], json!("fork")), None);
    let own = ("CLAUDE_CODE_PROMPT_CACHE_TTL", "1h");
    assert_eq!(ttl(&[path, own], json!("subagent")).as_deref(), Some("1h"));
    assert_eq!(
        claude_query_environment(&pairs(&[path]), &thread(json!("subagent")), None, false),
        pairs(&[path])
    );
}

// 483 "makes a resumed Claude session wait for its MCP servers before the first request"
#[test]
fn a_resumed_session_waits_for_its_mcp_servers() {
    let nonblocking = |environment: &[(&str, &str)], resume: bool| {
        let environment = claude_query_environment(&pairs(environment), &json!({}), None, resume);
        environment_value(&environment, "MCP_CONNECTION_NONBLOCKING").map(str::to_owned)
    };
    assert_eq!(nonblocking(&[], true).as_deref(), Some("0"));
    assert_eq!(nonblocking(&[], false), None);
    let own = ("MCP_CONNECTION_NONBLOCKING", "1");
    assert_eq!(nonblocking(&[own], true).as_deref(), Some("1"));
}

// 499 "pins Claude's auto tool search on through flag settings"
#[test]
fn pins_auto_tool_search_on() {
    for value in ["auto", "auto:10", "auto:99.5", "auto:x", "auto:Infinity"] {
        assert_eq!(
            claude_tool_search_override(Some(value)),
            Some("true"),
            "{value}"
        );
    }
    assert_eq!(claude_tool_search_override(None), None);
    for value in [
        "true",
        "false",
        "auto:0",
        "auto:-5",
        "auto:100",
        "auto:1e2",
        "auto:1_000",
        "auto:1,000",
        "AUTO",
    ] {
        assert_eq!(claude_tool_search_override(Some(value)), None, "{value}");
    }
}

fn session(authorization: &str) -> McpProviderSessionConfig {
    McpProviderSessionConfig {
        environment_id: "environment".to_owned(),
        thread_id: "thread".to_owned(),
        provider_session_id: "mcp-session".to_owned(),
        provider_instance_id: "claudeAgent".to_owned(),
        project_id: None,
        agent_profile_id: None,
        endpoint: "http://127.0.0.1:43123/mcp".to_owned(),
        authorization_header: authorization.to_owned(),
        browser_tools_available: true,
        capabilities: None,
        agent_device_environment: None,
        inference_gateway: None,
        has_pending_wake: None,
    }
}

// 747 "pre-approves only read-only t3-code tools in a read-only sandbox"
#[test]
fn a_read_only_sandbox_pre_approves_only_read_only_tools() {
    let config = session("Bearer test-claude-token");
    let overrides =
        claude_mcp_query_overrides(Some(&config), true, Some(&["Read", "Glob", "Grep"]));
    let mut expected = vec!["Read", "Glob", "Grep"];
    expected.extend(CLAUDE_READ_ONLY_T3_MCP_ALLOWED_TOOLS);
    assert_eq!(overrides.allowed_tools.unwrap(), expected);
    assert_eq!(
        Value::Object(overrides.mcp_servers.unwrap()),
        json!({ "t3-code": {
            "type": "http",
            "url": "http://127.0.0.1:43123/mcp",
            "headers": { "Authorization": "Bearer test-claude-token" },
            "timeout": 3_900_000,
        } })
    );
}

// 766 "invalidates live-query reuse when MCP credentials rotate or tracked folders change"
#[test]
fn the_policy_key_follows_credentials_folders_and_the_library() {
    let policy = claude_runtime_query_policy_for_runtime_policy(
        &json!({
            "runtimeMode": "approval-required",
            "interactionMode": "default",
            "cwd": "/workspace",
        }),
        ClaudeBypassAvailability {
            bypass_disabled: false,
            auto_disabled: false,
        },
    )
    .unwrap();
    let overrides = |authorization: &str| {
        claude_mcp_query_overrides(Some(&session(authorization)), false, None)
    };
    let ours = overrides("Bearer test-claude-token");
    let key = |overrides: &ClaudeMcpQueryOverrides, path: Option<&str>, skills: Option<&Value>| {
        let workspace = path.map(|path| {
            json!({
                "folders": [{ "name": "api", "path": path, "isGitRepository": true }],
                "extraRoots": [path],
            })
        });
        claude_effective_query_policy_key(&policy, overrides, workspace.as_ref(), skills)
    };
    let initial = key(&ours, None, None);
    assert_ne!(key(&overrides("Bearer rotated"), None, None), initial);
    let api = key(&ours, Some("/repos/api"), None);
    assert_ne!(api, initial);
    assert_ne!(api, key(&ours, Some("/repos/api-moved"), None));
    assert_eq!(api, key(&ours, Some("/repos/api"), None));

    let mut library = ours.clone();
    library.mcp_servers.get_or_insert_default().insert(
        "memory".to_owned(),
        json!({ "type": "stdio", "command": "npx" }),
    );
    assert_ne!(key(&library, None, None), initial);
    let skills = json!([{ "slug": "review" }]);
    assert_ne!(key(&ours, None, Some(&skills)), initial);
    assert_eq!(
        key(&library, None, Some(&skills)),
        key(&library, None, Some(&skills))
    );
}
