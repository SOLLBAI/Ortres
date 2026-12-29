//! The tools as `tools/list` writes them, from the catalog Node exports.

use std::sync::LazyLock;

use ortres_shared::js_json::stringify;
use serde_json::{Map, Value};

use super::mcp_invocation_context::{
    McpInvocationContext, McpInvocationScope, hidden_from_outside_clients, hidden_from_subagents,
    hidden_from_team_members, hidden_from_threads, hidden_outside_teams,
    hidden_outside_threads_and_from_team_members, hidden_while_links_off,
    hidden_without_background_wait, hidden_without_forge,
};
use crate::mcp_tools::{ListedTool, catalog_tools};

type EnabledWhen = fn(McpInvocationContext<'_>) -> bool;

pub struct AdvertisedTool {
    pub listed: ListedTool,
    /// The tool's entry in the answer.
    pub entry: String,
    enabled_when: Option<EnabledWhen>,
}

impl AdvertisedTool {
    /// A tool hidden from a caller is not listed to it, and calling it finds nothing.
    pub fn is_visible(&self, scope: &McpInvocationScope) -> bool {
        self.enabled_when
            .is_none_or(|enabled_when| enabled_when(Some(scope)))
    }
}

static ADVERTISED: LazyLock<Option<Vec<AdvertisedTool>>> =
    LazyLock::new(|| catalog_tools()?.into_iter().map(advertise).collect());

/// In the order Node lists them. `None` leaves the listing to Node.
pub async fn advertised() -> Option<&'static [AdvertisedTool]> {
    // The first read parses the whole catalog.
    let read = tokio::task::spawn_blocking(|| ADVERTISED.as_deref()).await;
    read.ok().flatten()
}

fn advertise(mut tool: Map<String, Value>) -> Option<AdvertisedTool> {
    let enabled_when = match tool.shift_remove("enabledWhen") {
        None => None,
        Some(name) => Some(rule(name.as_str()?)?),
    };
    let text = |key: &str| Some(tool.get(key)?.as_str()?.to_owned());
    let listed = ListedTool {
        name: text("name")?,
        description: text("description")?,
    };
    if let Some(title) = tool.get("annotations")?.get("title").cloned() {
        tool.shift_insert(1, "title".to_owned(), title);
    }
    Some(AdvertisedTool {
        listed,
        entry: stringify(&Value::Object(tool)).ok()?,
        enabled_when,
    })
}

/// The exports of `McpInvocationContext.ts` that the catalog names, and its own `never`.
fn rule(name: &str) -> Option<EnabledWhen> {
    Some(match name {
        "hiddenFromOutsideClients" => hidden_from_outside_clients,
        "hiddenFromSubagents" => hidden_from_subagents,
        "hiddenFromTeamMembers" => hidden_from_team_members,
        "hiddenFromThreads" => hidden_from_threads,
        "hiddenOutsideTeams" => hidden_outside_teams,
        "hiddenOutsideThreadsAndFromTeamMembers" => hidden_outside_threads_and_from_team_members,
        "hiddenWhileLinksOff" => hidden_while_links_off,
        "hiddenWithoutBackgroundWait" => hidden_without_background_wait,
        "hiddenWithoutForge" => hidden_without_forge,
        "never" => |_| false,
        _ => return None,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::mcp::tool_table;

    #[tokio::test]
    async fn knows_every_rule_that_hides_a_tool() {
        let advertised = advertised().await.unwrap();
        assert_eq!(advertised.len(), catalog_tools().unwrap().len());
        assert!(
            advertised
                .iter()
                .all(|tool| !tool.entry.contains("enabledWhen"))
        );
        for tool in ["t3_theme_read", "tool_search"] {
            assert!(advertised.iter().any(|known| known.listed.name == tool));
            assert!(tool_table::handler(tool).is_some());
        }
    }
}
