#![allow(dead_code)]
//! Port of `packages/provider-core/src/server/mcpToolProfile.ts`.

use std::collections::HashSet;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// `MCP_TOOL_PROFILES`: `"full"` or `"lean"`.
pub const MCP_TOOL_PROFILES: [&str; 2] = ["full", "lean"];

/// `McpToolProfile`: which of T3's MCP tools a session advertises. Tool text is the same in every
/// profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum McpToolProfile {
    Full,
    Lean,
}

impl McpToolProfile {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Lean => "lean",
        }
    }
}

/// `LEAN_MCP_TOOL_NAMES`: tools a lean session advertises — orchestration, threads, projects,
/// worktrees, secrets and scheduling, which the always-on instructions name. Device, preview,
/// HTML, pull request, attachment, environment-preference, queue and Claude-only tools are left
/// out, not deferred. An allowlist, so a new tool stays out of lean until someone weighs its
/// schema cost here.
pub const LEAN_MCP_TOOL_NAMES: [&str; 33] = [
    "orchestrator_capabilities",
    "delegate_task",
    "task_status",
    "task_cancel",
    "request_secret",
    "schedule_task",
    "list_scheduled_tasks",
    "delete_scheduled_task",
    "create_threads",
    "t3_thread_launch",
    "t3_agent_profiles",
    "t3_thread_list",
    "t3_thread_read",
    "t3_thread_update",
    "t3_thread_send",
    "t3_thread_wait",
    "t3_thread_interrupt",
    "t3_thread_search",
    "t3_thread_configure",
    "t3_thread_organize",
    "t3_pending_request",
    "t3_environment_links",
    "t3_environment_link",
    "t3_environment_unlink",
    "t3_project_list",
    "t3_project_read",
    "t3_project_create",
    "t3_project_update",
    "t3_project_delete",
    "t3_project_clone",
    "t3_worktree_handoff",
    "t3_worktree_status",
    "t3_worktree_list",
];

/// `LEAN` (`new Set(LEAN_MCP_TOOL_NAMES)`).
static LEAN: OnceLock<HashSet<&'static str>> = OnceLock::new();

fn lean_tools() -> &'static HashSet<&'static str> {
    LEAN.get_or_init(|| LEAN_MCP_TOOL_NAMES.into_iter().collect())
}

/// `isMcpToolInProfile`.
pub fn is_mcp_tool_in_profile(name: &str, profile: McpToolProfile) -> bool {
    profile == McpToolProfile::Full || lean_tools().contains(name)
}

/// `toolsForMcpProfile`: the profile's tools, in their original order. Tools are JSON objects
/// with a string `name` (the MCP tool definition shape); the TS generic over `{ name }` becomes
/// `serde_json::Value` so extra protocol metadata is accepted and preserved by reference.
pub fn tools_for_mcp_profile(tools: &[Value], profile: McpToolProfile) -> Vec<&Value> {
    tools
        .iter()
        .filter(|tool| {
            let name = tool.get("name").and_then(Value::as_str).unwrap_or("");
            is_mcp_tool_in_profile(name, profile)
        })
        .collect()
}

/// `mcpToolListJsonBytes`: UTF-8 bytes of the fields a model sees for a profile's tools; protocol
/// metadata is excluded. Mirrors `JSON.stringify` of objects `{ name, description, inputSchema }`:
/// keys in that order, absent optional keys omitted like `undefined` values.
pub fn mcp_tool_list_json_bytes(tools: &[Value], profile: McpToolProfile) -> usize {
    let advertised: Vec<Value> = tools_for_mcp_profile(tools, profile)
        .into_iter()
        .map(|tool| {
            let mut entry = Map::new();
            entry.insert(
                "name".to_string(),
                tool.get("name").cloned().unwrap_or(Value::Null),
            );
            if let Some(description) = tool.get("description") {
                entry.insert("description".to_string(), description.clone());
            }
            if let Some(input_schema) = tool.get("inputSchema") {
                entry.insert("inputSchema".to_string(), input_schema.clone());
            }
            Value::Object(entry)
        })
        .collect();
    serde_json::to_string(&Value::Array(advertised))
        .map(|json| json.len())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn tool(name: &str) -> Value {
        json!({
            "name": name,
            "description": format!("{name} description"),
            "inputSchema": {
                "type": "object",
                "properties": { "id": { "type": "string" } }
            }
        })
    }

    fn advertised() -> Vec<Value> {
        [
            "orchestrator_capabilities",
            "delegate_task",
            "task_status",
            "task_cancel",
            "request_secret",
            "t3_thread_launch",
            "t3_thread_read",
            "t3_thread_send",
            "t3_project_update",
            "t3_worktree_status",
            "device_list",
            "device_open",
            "preview_open",
            "t3_preview_list",
            "html_preview",
            "html_render",
            "link_pull_request",
            "watch_pull_request",
            "t3_workflow_stop",
            "t3_attachment_prepare_upload",
        ]
        .into_iter()
        .map(tool)
        .collect()
    }

    fn encoded(tools: &[Value], profile: McpToolProfile) -> String {
        let entries: Vec<Value> = tools_for_mcp_profile(tools, profile)
            .into_iter()
            .map(|entry| {
                let mut object = Map::new();
                object.insert("name".to_string(), entry["name"].clone());
                object.insert("description".to_string(), entry["description"].clone());
                object.insert("inputSchema".to_string(), entry["inputSchema"].clone());
                Value::Object(object)
            })
            .collect();
        serde_json::to_string(&Value::Array(entries)).unwrap()
    }

    // ---- ported TS cases ----

    #[test]
    fn full_advertises_every_tool() {
        let advertised = advertised();
        assert_eq!(
            tools_for_mcp_profile(&advertised, McpToolProfile::Full),
            advertised.iter().collect::<Vec<_>>()
        );
    }

    #[test]
    fn lean_keeps_orchestration_thread_project_worktree_and_secret_tools() {
        let advertised = advertised();
        let names: Vec<&str> = tools_for_mcp_profile(&advertised, McpToolProfile::Lean)
            .into_iter()
            .filter_map(|entry| entry.get("name").and_then(Value::as_str))
            .collect();
        assert_eq!(
            names,
            vec![
                "orchestrator_capabilities",
                "delegate_task",
                "task_status",
                "task_cancel",
                "request_secret",
                "t3_thread_launch",
                "t3_thread_read",
                "t3_thread_send",
                "t3_project_update",
                "t3_worktree_status",
            ]
        );
    }

    #[test]
    fn lean_leaves_out_device_preview_html_pull_request_and_claude_only_tools() {
        for name in [
            "device_list",
            "device_open",
            "preview_open",
            "t3_preview_list",
            "html_preview",
            "html_render",
            "link_pull_request",
            "watch_pull_request",
            "t3_workflow_stop",
            "t3_background_wait",
            "t3_attachment_prepare_upload",
        ] {
            assert!(
                !is_mcp_tool_in_profile(name, McpToolProfile::Lean),
                "{name}"
            );
            assert!(is_mcp_tool_in_profile(name, McpToolProfile::Full), "{name}");
        }
    }

    #[test]
    fn a_tool_added_later_stays_out_of_lean_until_it_is_listed() {
        assert!(!is_mcp_tool_in_profile(
            "t3_future_tool",
            McpToolProfile::Lean
        ));
        assert!(is_mcp_tool_in_profile(
            "t3_future_tool",
            McpToolProfile::Full
        ));
    }

    #[test]
    fn lists_each_lean_tool_once() {
        let unique: HashSet<&str> = LEAN_MCP_TOOL_NAMES.into_iter().collect();
        assert_eq!(unique.len(), LEAN_MCP_TOOL_NAMES.len());
    }

    #[test]
    fn measures_the_advertised_name_description_and_input_schema_of_the_profiles_tools() {
        let advertised = advertised();
        let with_metadata: Vec<Value> = advertised
            .iter()
            .map(|entry| {
                let mut object = entry.as_object().cloned().unwrap_or_default();
                object.insert("outputSchema".to_string(), json!({ "type": "object" }));
                object.insert("annotations".to_string(), json!({ "readOnlyHint": true }));
                Value::Object(object)
            })
            .collect();
        let expected = |profile: McpToolProfile| encoded(&advertised, profile).len();
        assert_eq!(
            mcp_tool_list_json_bytes(&with_metadata, McpToolProfile::Full),
            expected(McpToolProfile::Full)
        );
        assert_eq!(
            mcp_tool_list_json_bytes(&with_metadata, McpToolProfile::Lean),
            expected(McpToolProfile::Lean)
        );
        assert!(expected(McpToolProfile::Lean) < expected(McpToolProfile::Full));
    }

    // ---- branch tests ----

    #[test]
    fn profile_literals_match_the_ts() {
        assert_eq!(MCP_TOOL_PROFILES, ["full", "lean"]);
        assert_eq!(McpToolProfile::Full.as_str(), "full");
        assert_eq!(McpToolProfile::Lean.as_str(), "lean");
        assert_eq!(
            serde_json::to_string(&McpToolProfile::Lean).unwrap(),
            "\"lean\""
        );
        assert_eq!(
            serde_json::from_str::<McpToolProfile>("\"full\"").unwrap(),
            McpToolProfile::Full
        );
    }

    #[test]
    fn lean_allowlist_lists_all_33_tools_in_order() {
        assert_eq!(
            LEAN_MCP_TOOL_NAMES,
            [
                "orchestrator_capabilities",
                "delegate_task",
                "task_status",
                "task_cancel",
                "request_secret",
                "schedule_task",
                "list_scheduled_tasks",
                "delete_scheduled_task",
                "create_threads",
                "t3_thread_launch",
                "t3_agent_profiles",
                "t3_thread_list",
                "t3_thread_read",
                "t3_thread_update",
                "t3_thread_send",
                "t3_thread_wait",
                "t3_thread_interrupt",
                "t3_thread_search",
                "t3_thread_configure",
                "t3_thread_organize",
                "t3_pending_request",
                "t3_environment_links",
                "t3_environment_link",
                "t3_environment_unlink",
                "t3_project_list",
                "t3_project_read",
                "t3_project_create",
                "t3_project_update",
                "t3_project_delete",
                "t3_project_clone",
                "t3_worktree_handoff",
                "t3_worktree_status",
                "t3_worktree_list",
            ]
        );
        assert_eq!(LEAN_MCP_TOOL_NAMES.len(), 33);
    }

    #[test]
    fn json_bytes_omits_absent_optional_fields_and_extra_metadata() {
        let minimal = vec![json!({ "name": "delegate_task" })];
        assert_eq!(
            mcp_tool_list_json_bytes(&minimal, McpToolProfile::Lean),
            "[{\"name\":\"delegate_task\"}]".len()
        );
        let with_metadata = vec![json!({
            "name": "delegate_task",
            "description": "d",
            "inputSchema": { "type": "object" },
            "outputSchema": { "type": "object" },
            "annotations": { "readOnlyHint": true }
        })];
        assert_eq!(
            mcp_tool_list_json_bytes(&with_metadata, McpToolProfile::Lean),
            "[{\"name\":\"delegate_task\",\"description\":\"d\",\"inputSchema\":{\"type\":\"object\"}}]"
                .len()
        );
        assert_eq!(
            mcp_tool_list_json_bytes(&[], McpToolProfile::Full),
            "[]".len()
        );
    }

    #[test]
    fn json_bytes_counts_utf8_bytes_not_characters() {
        let tools = vec![json!({
            "name": "delegate_task",
            "description": "Kết quả 🚀",
            "inputSchema": { "type": "object" }
        })];
        let expected = "[{\"name\":\"delegate_task\",\"description\":\"Kết quả 🚀\",\"inputSchema\":{\"type\":\"object\"}}]";
        assert_eq!(
            mcp_tool_list_json_bytes(&tools, McpToolProfile::Full),
            expected.len()
        );
        assert!(expected.len() > expected.chars().count());
    }

    #[test]
    fn full_keeps_tools_with_any_name_while_lean_only_keeps_listed_names() {
        let tools = vec![json!({ "name": "unknown_tool" }), json!({ "name": 7 })];
        assert_eq!(tools_for_mcp_profile(&tools, McpToolProfile::Full).len(), 2);
        assert!(tools_for_mcp_profile(&tools, McpToolProfile::Lean).is_empty());
    }
}
