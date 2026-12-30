#![allow(dead_code)]
//! MCP tool catalog and `tool_search` exposure, ported from
//! `apps/server/src/mcp/McpToolExposure.ts`. The catalog is embedded from
//! `rust/schema/mcp-tools.json` (S39 #1143).

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::LazyLock;

use serde::Deserialize;
use serde_json::{Map, Value};

pub const TOOL_SEARCH: &str = "tool_search";
/// `DIRECT_TOOLS`: what a deferring client lists before it searches.
pub const DIRECT_TOOLS: [&str; 4] = [
    "orchestrator_capabilities",
    "delegate_task",
    "task_status",
    TOOL_SEARCH,
];
pub const MAX_RESULTS: usize = 10;
// Sessions that ended are never reported here, so keep only the newest.
pub const MAX_SESSIONS: usize = 256;

const CATALOG_JSON: &str = include_str!("../../../schema/mcp-tools.json");

static CATALOG: LazyLock<Option<Value>> =
    LazyLock::new(|| serde_json::from_str::<Value>(CATALOG_JSON).ok());

/// Apart from `CATALOG`, which would keep the schemas of all tools in memory.
static INSTRUCTIONS: LazyLock<Option<HashMap<String, String>>> = LazyLock::new(|| {
    #[derive(Deserialize)]
    struct Instructions {
        instructions: HashMap<String, String>,
    }
    let catalog: Instructions = serde_json::from_str(CATALOG_JSON).ok()?;
    Some(catalog.instructions)
});

/// The parsed `rust/schema/mcp-tools.json`, embedded with
/// `include_str!("../../../schema/mcp-tools.json")` and parsed once (`std::sync::LazyLock`).
/// `None` if it does not parse.
pub fn catalog() -> Option<&'static Value> {
    CATALOG.as_ref()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedTool {
    pub name: String,
    pub description: String,
}

/// The catalog's tools, parsed anew: `catalog()` would keep all their schemas in memory.
pub fn catalog_tools() -> Option<Vec<Map<String, Value>>> {
    #[derive(Deserialize)]
    struct Tools {
        tools: Vec<Map<String, Value>>,
    }
    let catalog: Tools = serde_json::from_str(CATALOG_JSON).ok()?;
    Some(catalog.tools)
}

/// Every catalog tool as a `ListedTool`, in file order. Empty when `catalog()` is `None`.
pub fn listed_tools() -> Vec<ListedTool> {
    let Some(catalog) = catalog() else {
        return Vec::new();
    };
    catalog
        .get("tools")
        .and_then(Value::as_array)
        .map(|tools| {
            tools
                .iter()
                .filter_map(|tool| {
                    let name = tool.get("name")?.as_str()?;
                    let description = tool
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    Some(ListedTool {
                        name: name.to_string(),
                        description: description.to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// `t3McpServerInstructions({ hasPreview, hasDeviceTools })`, read from the catalog.
pub fn server_instructions(has_preview: bool, has_device_tools: bool) -> Option<&'static str> {
    let key = match (has_preview, has_device_tools) {
        (false, false) => "base",
        (true, false) => "preview",
        (false, true) => "device",
        (true, true) => "previewAndDevice",
    };
    INSTRUCTIONS.as_ref()?.get(key).map(String::as_str)
}

/// `McpToolExposure.make`'s state: which tools each provider session loaded.
#[derive(Debug, Default)]
pub struct ToolExposure {
    /// Session ids, oldest first.
    order: VecDeque<String>,
    loaded: HashMap<String, HashSet<String>>,
}

impl ToolExposure {
    fn load(&mut self, provider_session_id: &str, names: &[String]) {
        let mut listed = self.loaded.remove(provider_session_id).unwrap_or_default();
        if let Some(position) = self
            .order
            .iter()
            .position(|session| session == provider_session_id)
        {
            self.order.remove(position);
        }
        for name in names {
            listed.insert(name.clone());
        }
        self.loaded.insert(provider_session_id.to_string(), listed);
        self.order.push_back(provider_session_id.to_string());
        while self.order.len() > MAX_SESSIONS {
            if let Some(oldest) = self.order.pop_front() {
                self.loaded.remove(&oldest);
            }
        }
    }

    /// `search`. `tools` is what the caller could list, in the server's order.
    /// Returns the found tools; when it is non-empty the caller must send
    /// `notifications/tools/list_changed` (Node's `announceListChanged`).
    pub fn search(
        &mut self,
        provider_session_id: &str,
        query: &str,
        tools: &[ListedTool],
    ) -> Vec<ListedTool> {
        let terms = search_terms(query);
        let mut matches: Vec<(&ListedTool, i64)> = tools
            .iter()
            .filter(|tool| tool.name != TOOL_SEARCH)
            .map(|tool| (tool, score(tool, &terms)))
            .filter(|(_, score)| *score > 0)
            .collect();
        matches.sort_by_key(|entry| std::cmp::Reverse(entry.1));
        let found: Vec<ListedTool> = matches
            .into_iter()
            .take(MAX_RESULTS)
            .map(|(tool, _)| tool.clone())
            .collect();
        if !found.is_empty() {
            let names: Vec<String> = found.iter().map(|tool| tool.name.clone()).collect();
            self.load(provider_session_id, &names);
        }
        found
    }

    /// `isListed`.
    pub fn is_listed(&self, provider_session_id: &str, tool: &str) -> bool {
        DIRECT_TOOLS.contains(&tool)
            || self
                .loaded
                .get(provider_session_id)
                .is_some_and(|listed| listed.contains(tool))
    }
}

fn search_terms(query: &str) -> Vec<String> {
    query
        .to_lowercase()
        .split(|ch: char| !(ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_'))
        .filter(|term| !term.is_empty())
        .map(str::to_string)
        .collect()
}

fn score(tool: &ListedTool, terms: &[String]) -> i64 {
    let name = tool.name.to_lowercase();
    let description = tool.description.to_lowercase();
    let mut total = 0i64;
    for term in terms {
        if *term == name {
            total += 100;
        } else if name.contains(term.as_str()) {
            total += 3;
        } else if description.contains(term.as_str()) {
            total += 1;
        }
    }
    total
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::{
        DIRECT_TOOLS, ListedTool, MAX_RESULTS, MAX_SESSIONS, TOOL_SEARCH, ToolExposure, catalog,
        listed_tools, server_instructions,
    };

    fn tool(name: &str, description: &str) -> ListedTool {
        ListedTool {
            name: name.to_string(),
            description: description.to_string(),
        }
    }

    fn fixture() -> Vec<ListedTool> {
        vec![
            tool("delegate_task", "Start a task in a new thread."),
            tool("task_status", "Read a task's status."),
            tool("t3_thread_list", "List threads in the project."),
            tool("t3_thread_read", "Read one thread's messages."),
            tool("preview_open", "Open a preview tab."),
            tool("tool_search", "Find tools."),
            tool("list_issues", "List issues for a thread or project."),
        ]
    }

    fn names(tools: &[ListedTool]) -> Vec<&str> {
        tools.iter().map(|tool| tool.name.as_str()).collect()
    }

    #[test]
    fn search_scores_and_remembers_loaded_tools_per_session() {
        let tools = fixture();
        let mut exposure = ToolExposure::default();

        assert_eq!(
            names(&exposure.search("s1", "thread", &tools)),
            [
                "t3_thread_list",
                "t3_thread_read",
                "delegate_task",
                "list_issues"
            ]
        );
        assert_eq!(
            names(&exposure.search("s1", "Read THREAD", &tools)),
            [
                "t3_thread_list",
                "t3_thread_read",
                "delegate_task",
                "list_issues",
                "task_status"
            ]
        );
        assert_eq!(
            names(&exposure.search("s1", "task_status", &tools)),
            ["task_status"]
        );
        assert_eq!(exposure.search("s1", "zzz", &tools), Vec::new());
        assert_eq!(exposure.search("s1", "", &tools), Vec::new());
        assert_eq!(exposure.search("s1", "tool_search", &tools), Vec::new());
        assert_eq!(
            names(&exposure.search("s2", "preview-open tab", &tools)),
            ["preview_open"]
        );
        assert_eq!(
            names(&exposure.search("s2", "list", &tools)),
            ["t3_thread_list", "list_issues"]
        );

        assert!(exposure.is_listed("s1", "t3_thread_list"));
        assert!(!exposure.is_listed("s1", "preview_open"));
        assert!(exposure.is_listed("s2", "preview_open"));
        assert!(exposure.is_listed("s3", "delegate_task"));
        assert!(exposure.is_listed("s3", "tool_search"));
        assert!(!exposure.is_listed("s3", "list_issues"));
        assert!(exposure.is_listed("s1", "list_issues"));
    }

    #[test]
    fn evicts_the_oldest_session_past_the_limit() {
        let tools = fixture();
        let mut exposure = ToolExposure::default();
        for index in 0..=MAX_SESSIONS {
            exposure.search(&format!("p{index}"), "preview", &tools);
        }
        assert!(!exposure.is_listed("p0", "preview_open"));
        assert!(exposure.is_listed("p1", "preview_open"));
        assert!(exposure.is_listed(&format!("p{MAX_SESSIONS}"), "preview_open"));

        exposure.search("p1", "issues", &tools);
        exposure.search("p257", "preview", &tools);
        assert!(exposure.is_listed("p1", "preview_open"));
        assert!(exposure.is_listed("p1", "list_issues"));
        assert!(!exposure.is_listed("p2", "preview_open"));
    }

    #[test]
    fn returns_at_most_ten_results_in_server_order() {
        assert_eq!(MAX_RESULTS, 10);
        assert_eq!(TOOL_SEARCH, "tool_search");
        assert_eq!(DIRECT_TOOLS.len(), 4);
        let tools: Vec<ListedTool> = (0..12)
            .map(|index| tool(&format!("tool_{index}"), "x"))
            .collect();
        let mut exposure = ToolExposure::default();
        let found = exposure.search("s", "tool", &tools);
        assert_eq!(found.len(), 10);
        assert_eq!(
            names(&found),
            (0..10)
                .map(|index| format!("tool_{index}"))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn catalog_is_embedded_with_tools_and_instructions() {
        let catalog = catalog().expect("mcp-tools.json parses");
        let tools = catalog
            .get("tools")
            .and_then(serde_json::Value::as_array)
            .expect("tools array");
        let listed = listed_tools();
        assert_eq!(listed.len(), tools.len());
        assert_eq!(listed.len(), 118);
        let theme = listed
            .iter()
            .find(|tool| tool.name == "t3_theme_read")
            .expect("t3_theme_read");
        assert_eq!(
            theme.description,
            "Read Ortres's own themes and the guide to restyle it: color roles and CSS selectors. Call before `t3_theme_set`."
        );
        assert!(
            server_instructions(false, false)
                .expect("base instructions")
                .starts_with("## Ortres orchestration\n\n")
        );
        assert!(
            server_instructions(true, true)
                .expect("previewAndDevice instructions")
                .starts_with("## Ortres browser\n\n")
        );
        assert!(server_instructions(true, false).is_some());
        assert!(server_instructions(false, true).is_some());
    }
}
