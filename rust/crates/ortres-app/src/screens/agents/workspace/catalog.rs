//! What an agent can be equipped with: the installed Marketplace items that apply to it
//! (`installedMarketplaceItems`, `capabilitySelection.ts`).

use std::collections::BTreeSet;
use std::sync::Arc;

use gpui_kit::SharedString;
use serde_json::Value;

use super::document::{flag, list, text, texts};

/// The Marketplace items, read when a form first needs them.
#[derive(Default)]
pub struct Catalog {
    items: Arc<Vec<Value>>,
    error: Option<SharedString>,
    loading: bool,
    asked: bool,
}

impl Catalog {
    pub fn recorded(items: &[Value]) -> Self {
        Self {
            items: Arc::new(items.to_vec()),
            asked: true,
            ..Self::default()
        }
    }

    pub fn items(&self) -> Arc<Vec<Value>> {
        Arc::clone(&self.items)
    }

    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    pub fn is_loading(&self) -> bool {
        self.loading
    }

    pub fn was_asked(&self) -> bool {
        self.asked
    }

    pub fn start(&mut self) {
        self.asked = true;
        self.loading = true;
        self.error = None;
    }

    pub fn finish(&mut self, answer: Result<Value, SharedString>) {
        self.loading = false;
        match answer {
            Ok(answer) => self.items = Arc::new(list(&answer, "items").to_vec()),
            Err(error) => self.error = Some(error),
        }
    }
}

/// Enabled items of one category that apply to the project or the agent.
pub fn installed<'a>(
    items: &'a [Value],
    category: &str,
    project_id: &str,
    agent_id: Option<&str>,
) -> Vec<&'a Value> {
    items
        .iter()
        .filter(|item| {
            let installation = &item["installation"];
            text(item, "category") == category
                && flag(installation, "enabled")
                && match text(installation, "scope") {
                    "global" => true,
                    "project" => texts(installation, "projectIds")
                        .iter()
                        .any(|id| id == project_id),
                    "agent" => agent_id.is_some_and(|agent| {
                        texts(installation, "agentIds").iter().any(|id| id == agent)
                    }),
                    _ => false,
                }
        })
        .collect()
}

/// The enabled tools of an MCP server, as the `server/tool` keys an agent keeps.
pub fn tool_keys(item: &Value) -> Vec<(String, String)> {
    list(&item["installation"], "tools")
        .iter()
        .filter(|tool| flag(tool, "enabled"))
        .map(|tool| {
            let name = text(tool, "name");
            (format!("{}/{name}", text(item, "id")), name.to_owned())
        })
        .collect()
}

/// The server and the name of a tool key.
pub fn parse_tool_key(key: &str) -> Option<(&str, &str)> {
    key.split_once('/')
        .filter(|(server, tool)| !server.is_empty() && !tool.is_empty())
}

pub fn is_tool_of(key: &str, server_id: &str) -> bool {
    key.strip_prefix(server_id)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// One row of a picker. An assignment whose item is gone stays in the list, to be removed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Capability {
    pub id: String,
    pub label: String,
    pub checked: bool,
    pub unavailable: bool,
}

pub fn capabilities(available: &[(String, String)], assigned: &[String]) -> Vec<Capability> {
    let gone: BTreeSet<&String> = assigned
        .iter()
        .filter(|id| !available.iter().any(|(known, _)| known == *id))
        .collect();
    available
        .iter()
        .map(|(id, label)| Capability {
            id: id.clone(),
            label: label.clone(),
            checked: assigned.contains(id),
            unavailable: false,
        })
        .chain(gone.into_iter().map(|id| Capability {
            id: id.clone(),
            label: id.clone(),
            checked: true,
            unavailable: true,
        }))
        .collect()
}
