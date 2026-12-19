#![allow(dead_code)]
//! Ported from `packages/provider-core/src/server/libraryAssets.ts`.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::Path;

use super::server_mcp_scope::{
    marketplace_installation_applies_to_session, read_marketplace_mcp_installations,
    MarketplaceMcpSessionScope,
};

/// `LibraryMcpServer`: A server from the app's shared library, in a transport-neutral shape every adapter can map.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryMcpServer {
    pub name: String,
    pub transport: Transport,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    pub args: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<HashMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headers: Option<HashMap<String, String>>,
}

/// `Transport`: The transport type for MCP servers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Transport {
    Stdio,
    Http,
    Sse,
}

impl std::fmt::Display for Transport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Transport::Stdio => write!(f, "stdio"),
            Transport::Http => write!(f, "http"),
            Transport::Sse => write!(f, "sse"),
        }
    }
}

/// `LibraryMcpSelection`: The shared library's servers a session may use, and the Marketplace tools it turned off.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryMcpSelection {
    pub servers: Vec<LibraryMcpServer>,
    /// Marketplace tool ids keyed by server name, for harnesses with a per-tool deny option.
    pub disabled_tools: HashMap<String, Vec<String>>,
}

/// `LIBRARY_MCP_FILE_NAME`: The shared library's MCP configuration file name.
const LIBRARY_MCP_FILE_NAME: &str = "mcp.json";

/// `isRecord`: Check if a value is a record (non-null, non-array object).
fn is_record(value: &Value) -> bool {
    value.is_object() && !value.is_array()
}

/// `stringRecord`: Filter for string records, returning undefined if empty or not a record.
fn string_record(value: &Value) -> Option<HashMap<String, String>> {
    if !is_record(value) {
        return None;
    }

    let mut result = HashMap::new();
    if let Some(obj) = value.as_object() {
        for (key, val) in obj {
            if let Some(s) = val.as_str() {
                result.insert(key.clone(), s.to_string());
            }
        }
    }

    if result.is_empty() {
        None
    } else {
        Some(result)
    }
}

/// `libraryDirectoryOf`: The app library lives beside the server's state directory, sharing it with every harness.
fn library_directory_of(base_dir: &str) -> String {
    format!("{}/library", base_dir)
}

/// `readLibraryMcpSelection`: The shared library's enabled MCP servers, filtered to the session's Marketplace scope and tool availability.
///
/// A hand-written `mcp.json` and the Marketplace write the same `mcpServers`/`mcp`/`servers` groups,
/// so each is read the same way.
pub fn read_library_mcp_selection(
    base_dir: &str,
    scope: Option<&MarketplaceMcpSessionScope>,
) -> Result<LibraryMcpSelection, Box<dyn std::error::Error>> {
    let library_dir = library_directory_of(base_dir);
    let mcp_file_path = Path::new(&library_dir).join(LIBRARY_MCP_FILE_NAME);

    // Read file, return empty on error
    let contents = match fs::read_to_string(&mcp_file_path) {
        Ok(contents) => contents,
        Err(_) => {
            return Ok(LibraryMcpSelection {
                servers: vec![],
                disabled_tools: HashMap::new(),
            });
        }
    };

    // Parse JSON, return empty on error
    let parsed: Value = match serde_json::from_str(&contents) {
        Ok(parsed) => parsed,
        Err(_) => {
            return Ok(LibraryMcpSelection {
                servers: vec![],
                disabled_tools: HashMap::new(),
            });
        }
    };

    // Check if parsed is a record
    if !is_record(&parsed) {
        return Ok(LibraryMcpSelection {
            servers: vec![],
            disabled_tools: HashMap::new(),
        });
    }

    // Read marketplace installations
    let installations = read_marketplace_mcp_installations(&library_dir)?;

    let mut servers: Vec<LibraryMcpServer> = Vec::new();
    let mut disabled_tools: HashMap<String, Vec<String>> = HashMap::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();

    // Process groups: mcpServers, mcp, servers
    for group_key in &["mcpServers", "mcp", "servers"] {
        let group = match parsed.get(group_key) {
            Some(g) if is_record(g) => g,
            _ => continue,
        };

        if let Some(group_obj) = group.as_object() {
            for (raw_name, raw) in group_obj {
                let name = raw_name.trim().to_string();
                if name.is_empty() || seen.contains(&name) || !is_record(raw) {
                    continue;
                }
                seen.insert(name.clone());

                // Skip if disabled
                if raw.get("disabled").and_then(|v| v.as_bool()) == Some(true) {
                    continue;
                }

                // Check marketplace installation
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
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let command = raw
                    .get("command")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();

                if !command.is_empty() {
                    let args = raw
                        .get("args")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|v| v.as_str())
                                .map(|s| s.to_string())
                                .collect()
                        })
                        .unwrap_or_default();

                    servers.push(LibraryMcpServer {
                        name,
                        transport: Transport::Stdio,
                        command: Some(command),
                        args,
                        env,
                        url: None,
                        headers: None,
                    });
                } else if !url.is_empty() {
                    let transport = if raw.get("type").and_then(|v| v.as_str()) == Some("sse")
                        || raw.get("transport").and_then(|v| v.as_str()) == Some("sse")
                    {
                        Transport::Sse
                    } else {
                        Transport::Http
                    };

                    servers.push(LibraryMcpServer {
                        name,
                        transport,
                        command: None,
                        args: vec![],
                        env: None,
                        url: Some(url),
                        headers,
                    });
                }
            }
        }
    }

    Ok(LibraryMcpSelection {
        servers,
        disabled_tools,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_record() {
        assert!(is_record(&serde_json::json!({"key": "value"})));
        assert!(!is_record(&serde_json::json!([])));
        assert!(!is_record(&serde_json::json!(null)));
        assert!(!is_record(&serde_json::json!("string")));
    }

    #[test]
    fn test_string_record() {
        let value = serde_json::json!({"key1": "value1", "key2": "value2"});
        let result = string_record(&value);
        assert!(result.is_some());
        let map = result.unwrap();
        assert_eq!(map.get("key1"), Some(&"value1".to_string()));
        assert_eq!(map.get("key2"), Some(&"value2".to_string()));

        let empty = serde_json::json!({});
        assert!(string_record(&empty).is_none());

        let mixed = serde_json::json!({"key1": "value1", "key2": 123});
        let result = string_record(&mixed);
        assert!(result.is_some());
        let map = result.unwrap();
        assert_eq!(map.len(), 1);
    }

    #[test]
    fn test_library_directory_of() {
        assert_eq!(library_directory_of("/base/dir"), "/base/dir/library");
        assert_eq!(library_directory_of("relative"), "relative/library");
    }

    #[test]
    fn test_transport_display() {
        assert_eq!(Transport::Stdio.to_string(), "stdio");
        assert_eq!(Transport::Http.to_string(), "http");
        assert_eq!(Transport::Sse.to_string(), "sse");
    }

    #[test]
    fn test_library_mcp_file_name() {
        assert_eq!(LIBRARY_MCP_FILE_NAME, "mcp.json");
    }
}