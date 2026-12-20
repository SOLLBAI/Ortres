#![allow(dead_code)]

//! Port of `packages/provider-core/src/server/libraryAssets.ts`.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::server_mcp_scope::{
    MarketplaceMcpSessionScope, marketplace_installation_applies_to_session,
    read_marketplace_mcp_installations,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryMcpServer {
    pub name: String,
    pub transport: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    pub args: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<BTreeMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headers: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryMcpSelection {
    pub servers: Vec<LibraryMcpServer>,
    pub disabled_tools: BTreeMap<String, Vec<String>>,
}

pub const LIBRARY_MCP_FILE_NAME: &str = "mcp.json";

pub fn is_record(value: &Value) -> bool {
    matches!(value, Value::Object(_))
}

pub fn string_record(value: &Value) -> Option<BTreeMap<String, String>> {
    let Value::Object(object) = value else {
        return None;
    };
    let entries: BTreeMap<String, String> = object
        .iter()
        .filter_map(|(key, value)| value.as_str().map(|text| (key.clone(), text.to_owned())))
        .collect();
    (!entries.is_empty()).then_some(entries)
}

pub fn library_directory_of(base_dir: &str) -> String {
    Path::new(base_dir)
        .join("library")
        .to_string_lossy()
        .into_owned()
}

fn js_string(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Bool(true) => "true".to_owned(),
        Value::Bool(false) => "false".to_owned(),
        Value::Null => "null".to_owned(),
        Value::Array(values) => values
            .iter()
            .map(|value| match value {
                Value::Null => String::new(),
                other => js_string(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_owned(),
    }
}

fn empty_selection() -> LibraryMcpSelection {
    LibraryMcpSelection {
        servers: Vec::new(),
        disabled_tools: BTreeMap::new(),
    }
}

pub async fn read_library_mcp_selection(
    base_dir: &str,
    scope: Option<&MarketplaceMcpSessionScope>,
) -> LibraryMcpSelection {
    let library_directory = library_directory_of(base_dir);
    let contents =
        match tokio::fs::read_to_string(Path::new(&library_directory).join(LIBRARY_MCP_FILE_NAME))
            .await
        {
            Ok(contents) => contents,
            Err(_) => return empty_selection(),
        };
    let parsed: Value = match serde_json::from_str(&contents) {
        Ok(parsed) => parsed,
        Err(_) => return empty_selection(),
    };
    let Value::Object(parsed_object) = parsed else {
        return empty_selection();
    };
    let installations = read_marketplace_mcp_installations(&library_directory).await;
    let mut servers = Vec::new();
    let mut disabled_tools: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut seen = HashSet::new();

    for group_key in ["mcpServers", "mcp", "servers"] {
        let Some(Value::Object(group)) = parsed_object.get(group_key) else {
            continue;
        };
        for (raw_name, raw) in group {
            let name = raw_name.trim().to_owned();
            if name.is_empty() || seen.contains(&name) || !is_record(raw) {
                continue;
            }
            seen.insert(name.clone());
            let Value::Object(raw) = raw else {
                continue;
            };
            if matches!(raw.get("disabled"), Some(Value::Bool(true))) {
                continue;
            }
            if let Some(installation) = installations.get(&name) {
                if !marketplace_installation_applies_to_session(installation, scope) {
                    continue;
                }
                if !installation.disabled_tools.is_empty() {
                    disabled_tools.insert(name.clone(), installation.disabled_tools.clone());
                }
            }
            let env = string_record(raw.get("env").unwrap_or(&Value::Null));
            let headers = string_record(raw.get("headers").unwrap_or(&Value::Null));
            let url = raw
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let command = raw
                .get("command")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if !command.is_empty() {
                let args: Vec<String> = raw
                    .get("args")
                    .and_then(Value::as_array)
                    .map(|values| values.iter().map(js_string).collect())
                    .unwrap_or_default();
                servers.push(LibraryMcpServer {
                    name,
                    transport: "stdio".to_owned(),
                    command: Some(command.to_owned()),
                    args,
                    env,
                    url: None,
                    headers: None,
                });
            } else if !url.is_empty() {
                let is_sse = matches!(raw.get("type"), Some(Value::String(value)) if value == "sse")
                    || matches!(raw.get("transport"), Some(Value::String(value)) if value == "sse");
                servers.push(LibraryMcpServer {
                    name,
                    transport: if is_sse { "sse" } else { "http" }.to_owned(),
                    command: None,
                    args: Vec::new(),
                    env: None,
                    url: Some(url.to_owned()),
                    headers,
                });
            }
        }
    }

    LibraryMcpSelection {
        servers,
        disabled_tools,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::fs;

    fn library_with(contents: Value, marketplace: Option<Value>) -> tempfile::TempDir {
        let root = tempfile::Builder::new()
            .prefix("t3-library-assets-")
            .tempdir()
            .expect("tempdir");
        let library = root.path().join("library");
        fs::create_dir_all(&library).expect("mkdir library");
        fs::write(library.join("mcp.json"), contents.to_string()).expect("write mcp");
        if let Some(marketplace) = marketplace {
            fs::write(
                library.join("marketplace-state.json"),
                marketplace.to_string(),
            )
            .expect("write marketplace");
        }
        root
    }

    #[tokio::test]
    async fn reads_stdio_and_remote_servers_from_every_group() {
        let root = library_with(
            serde_json::json!({
                "mcpServers": {
                    "memory": { "command": "npx", "args": ["-y", "memory"], "env": { "TOKEN": "x" } },
                    "search": { "type": "sse", "url": "https://search.example/mcp", "headers": { "X": "y" } }
                },
                "mcp": { "disabled": { "command": "node", "disabled": true } }
            }),
            None,
        );
        let selection = read_library_mcp_selection(&root.path().to_string_lossy(), None).await;
        assert_eq!(
            selection,
            LibraryMcpSelection {
                servers: vec![
                    LibraryMcpServer {
                        name: "memory".to_owned(),
                        transport: "stdio".to_owned(),
                        command: Some("npx".to_owned()),
                        args: vec!["-y".to_owned(), "memory".to_owned()],
                        env: Some(BTreeMap::from([("TOKEN".to_owned(), "x".to_owned())])),
                        url: None,
                        headers: None,
                    },
                    LibraryMcpServer {
                        name: "search".to_owned(),
                        transport: "sse".to_owned(),
                        command: None,
                        args: Vec::new(),
                        env: None,
                        url: Some("https://search.example/mcp".to_owned()),
                        headers: Some(BTreeMap::from([("X".to_owned(), "y".to_owned())])),
                    }
                ],
                disabled_tools: BTreeMap::new(),
            }
        );
    }

    #[tokio::test]
    async fn returns_nothing_for_a_missing_or_malformed_library() {
        let missing = std::env::temp_dir().join("no-such-t3");
        assert_eq!(
            read_library_mcp_selection(&missing.to_string_lossy(), None).await,
            empty_selection()
        );
        let root = library_with(serde_json::json!([]), None);
        assert_eq!(
            read_library_mcp_selection(&root.path().to_string_lossy(), None).await,
            empty_selection()
        );
    }

    #[tokio::test]
    async fn keeps_only_the_servers_whose_marketplace_scope_matches_the_session() {
        let root = library_with(
            serde_json::json!({
                "mcpServers": {
                    "memory": { "command": "npx", "args": ["-y", "memory"] },
                    "search": { "command": "npx", "args": ["-y", "search"] }
                }
            }),
            Some(serde_json::json!({
                "installations": {
                    "mcp:memory": { "itemId": "mcp:memory", "enabled": true, "scope": "project", "projectIds": ["project-a"] },
                    "mcp:search": { "itemId": "mcp:search", "enabled": true, "scope": "project", "projectIds": ["project-b"] }
                }
            })),
        );
        let scope = MarketplaceMcpSessionScope {
            project_id: Some("project-a".to_owned()),
            provider_instance_id: None,
            agent_profile_id: None,
        };
        let selection =
            read_library_mcp_selection(&root.path().to_string_lossy(), Some(&scope)).await;
        assert_eq!(
            selection
                .servers
                .iter()
                .map(|server| server.name.as_str())
                .collect::<Vec<_>>(),
            vec!["memory"]
        );
        assert!(selection.disabled_tools.is_empty());
    }

    #[tokio::test]
    async fn reports_the_tools_marketplace_turned_off_for_the_server() {
        let root = library_with(
            serde_json::json!({
                "mcpServers": { "memory": { "command": "npx", "args": ["-y", "memory"] } }
            }),
            Some(serde_json::json!({
                "installations": {
                    "mcp:memory": {
                        "itemId": "mcp:memory",
                        "enabled": true,
                        "scope": "global",
                        "tools": [
                            { "name": "create_entities", "enabled": false },
                            { "name": "read_graph", "enabled": true }
                        ]
                    }
                }
            })),
        );
        let selection = read_library_mcp_selection(&root.path().to_string_lossy(), None).await;
        assert_eq!(
            selection
                .servers
                .iter()
                .map(|server| server.name.as_str())
                .collect::<Vec<_>>(),
            vec!["memory"]
        );
        assert_eq!(
            selection.disabled_tools,
            BTreeMap::from([("memory".to_owned(), vec!["create_entities".to_owned()])])
        );
    }
}
