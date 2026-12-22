#![allow(dead_code)]
//! Port of `apps/server/src/agentAssets/AgentAssetsScanner.ts` lines 639–779.
//!
//! NOT PORTED: `layer` (`makeLayer()`, an Effect layer). Marketplace installs
//! (`readMarketplaceMcpInstallations`, `marketplaceInstallationAppliesToSession`) are not in Rust yet,
//! so `read_library_mcp_server_selection` takes the already-resolved installation per server name.
//! `platform` replaces `HostProcess.Platform.defaultValue()`.

use std::collections::HashSet;
use std::path::Path;

use serde_json::{Value, json};

use super::{
    AgentAssetOrigin, AgentAssetSkill, js_string, read_file_or_null, scan_skill_directory,
};

/// `LIBRARY_SOURCE`
const LIBRARY_SOURCE: &str = "Ortres library";
/// `MCP_FILE_NAME`
const MCP_FILE_NAME: &str = "mcp.json";

/// A `Record<string, string>` (`stringRecord`), kept in the file's key order.
pub type StringRecord = Vec<(String, String)>;

/// `LibraryMcpServerConfig`: an enabled MCP server from the shared library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LibraryMcpServerConfig {
    Stdio {
        command: String,
        args: Vec<String>,
        env: Option<StringRecord>,
    },
    /// `type: "http" | "sse"`
    Remote {
        kind: &'static str,
        url: String,
        headers: Option<StringRecord>,
    },
}

/// The `type: "stdio"` arm of `LibraryMcpServerConfig`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StdioServer {
    pub command: String,
    pub args: Vec<String>,
    pub env: Option<StringRecord>,
}

/// `windowsStdioServerConfig`: Claude Code on native Windows runs `npx`/`npm` as `cmd.exe /c`.
pub fn windows_stdio_server_config(platform: &str, server: StdioServer) -> StdioServer {
    if platform != "win32" || (server.command != "npx" && server.command != "npm") {
        return server;
    }
    let mut args = vec!["/c".to_string(), server.command];
    args.extend(server.args);
    StdioServer {
        command: "cmd.exe".to_string(),
        args,
        env: server.env,
    }
}

/// `stringRecord`: the string-valued entries, or `None` when there are none.
fn string_record(value: Option<&Value>) -> Option<StringRecord> {
    let object = value?.as_object()?;
    let entries: StringRecord = object
        .iter()
        .filter_map(|(key, value)| value.as_str().map(|text| (key.clone(), text.to_string())))
        .collect();
    (!entries.is_empty()).then_some(entries)
}

/// `LibraryMcpServerSelection`
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LibraryMcpServerSelection {
    /// Keyed by server name, in discovery order.
    pub servers: Vec<(String, LibraryMcpServerConfig)>,
    /// `mcp__<server>__<tool>` names Marketplace has turned off for the session's scope.
    pub disallowed_tools: Vec<String>,
}

/// A Marketplace installation as `readLibraryMcpServerSelection` reads it: whether it applies to
/// the session's scope, and the tools it turns off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarketplaceInstallationForSession {
    pub applies_to_session: bool,
    pub disabled_tools: Vec<String>,
}

/// `readLibraryMcpServerSelection`. `installation_for` yields the Marketplace installation of a
/// server name, if it has one.
pub async fn read_library_mcp_server_selection(
    library_directory: &Path,
    platform: &str,
    installation_for: impl Fn(&str) -> Option<MarketplaceInstallationForSession>,
) -> LibraryMcpServerSelection {
    let empty = LibraryMcpServerSelection::default();
    let Some(contents) = read_file_or_null(&library_directory.join(MCP_FILE_NAME)).await else {
        return empty;
    };
    let Ok(parsed) = serde_json::from_str::<Value>(&contents) else {
        return empty;
    };
    let Some(record) = parsed.as_object() else {
        return empty;
    };
    let mut selection = LibraryMcpServerSelection::default();
    let mut names: HashSet<String> = HashSet::new();
    for group in [
        record.get("mcpServers"),
        record.get("mcp"),
        record.get("servers"),
    ] {
        let Some(group) = group.and_then(Value::as_object) else {
            continue;
        };
        for (name, raw) in group {
            if names.contains(name) {
                continue;
            }
            let Some(entry) = raw.as_object() else {
                continue;
            };
            if entry.get("disabled").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            if let Some(installation) = installation_for(name) {
                if !installation.applies_to_session {
                    continue;
                }
                for tool in installation.disabled_tools {
                    selection
                        .disallowed_tools
                        .push(format!("mcp__{name}__{tool}"));
                }
            }
            let headers = string_record(entry.get("headers"));
            let env = string_record(entry.get("env"));
            let url = entry
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let command = entry.get("command").and_then(Value::as_str);
            if let Some(command) = command.filter(|command| !command.trim().is_empty()) {
                let args = match entry.get("args").and_then(Value::as_array) {
                    Some(items) => items.iter().map(js_string).collect(),
                    None => Vec::new(),
                };
                let server = windows_stdio_server_config(
                    platform,
                    StdioServer {
                        command: command.to_string(),
                        args,
                        env,
                    },
                );
                names.insert(name.clone());
                selection.servers.push((
                    name.clone(),
                    LibraryMcpServerConfig::Stdio {
                        command: server.command,
                        args: server.args,
                        env: server.env,
                    },
                ));
            } else if !url.is_empty() {
                let is_sse = entry.get("type").and_then(Value::as_str) == Some("sse")
                    || entry.get("transport").and_then(Value::as_str) == Some("sse");
                names.insert(name.clone());
                selection.servers.push((
                    name.clone(),
                    LibraryMcpServerConfig::Remote {
                        kind: if is_sse { "sse" } else { "http" },
                        url: url.to_string(),
                        headers,
                    },
                ));
            }
        }
    }
    selection
}

/// `ensureLibraryClaudePlugin`'s result: the plugin directory and the skills it lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryClaudePlugin {
    pub directory: String,
    pub skills: Vec<AgentAssetSkill>,
}

/// `ensureLibraryClaudePlugin`: writes `.claude-plugin/plugin.json` when it differs. Returns
/// `None` when the library has no skills or the manifest cannot be written.
pub async fn ensure_library_claude_plugin(library_directory: &Path) -> Option<LibraryClaudePlugin> {
    let skills = scan_skill_directory(
        &library_directory.join("skills"),
        LIBRARY_SOURCE,
        AgentAssetOrigin::Library,
    )
    .await;
    if skills.is_empty() {
        return None;
    }
    let manifest_directory = library_directory.join(".claude-plugin");
    let manifest_path = manifest_directory.join("plugin.json");
    let manifest = format!(
        "{}\n",
        serde_json::to_string_pretty(&json!({
            "name": "shared-library",
            "description": "Skills shared with every harness from the app library.",
            "version": "1.0.0",
        }))
        .ok()?
    );
    if read_file_or_null(&manifest_path).await.as_deref() != Some(manifest.as_str()) {
        tokio::fs::create_dir_all(&manifest_directory).await.ok()?;
        tokio::fs::write(&manifest_path, manifest.as_bytes())
            .await
            .ok()?;
    }
    Some(LibraryClaudePlugin {
        directory: library_directory.to_string_lossy().into_owned(),
        skills,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn windows_wraps_npx_and_npm_in_cmd() {
        let server = StdioServer {
            command: "npx".to_string(),
            args: vec!["-y".to_string(), "pkg".to_string()],
            env: None,
        };
        assert_eq!(
            windows_stdio_server_config("win32", server.clone()),
            StdioServer {
                command: "cmd.exe".to_string(),
                args: vec![
                    "/c".to_string(),
                    "npx".to_string(),
                    "-y".to_string(),
                    "pkg".to_string()
                ],
                env: None,
            }
        );
        assert_eq!(windows_stdio_server_config("linux", server.clone()), server);
        let node = StdioServer {
            command: "node".to_string(),
            args: vec![],
            env: None,
        };
        assert_eq!(windows_stdio_server_config("win32", node.clone()), node);
    }

    #[test]
    fn string_record_keeps_only_string_values() {
        let value = json!({ "A": "1", "B": 2, "C": "3" });
        assert_eq!(
            string_record(Some(&value)),
            Some(vec![
                ("A".to_string(), "1".to_string()),
                ("C".to_string(), "3".to_string())
            ])
        );
        assert_eq!(string_record(Some(&json!({ "B": 2 }))), None);
        assert_eq!(string_record(Some(&json!(["x"]))), None);
    }

    #[tokio::test]
    async fn reads_enabled_servers_and_skips_disabled_and_out_of_scope_ones() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(
            directory.path().join(MCP_FILE_NAME),
            r#"{"mcpServers":{
                "local":{"command":"node","args":["s.js"],"env":{"K":"v"}},
                "off":{"command":"node","disabled":true},
                "scoped":{"url":" https://example.com/mcp ","headers":{"H":"x"}},
                "other":{"url":"https://other.example/sse","transport":"sse"}
            },"servers":{"local":{"url":"https://ignored"}}}"#,
        )
        .unwrap();
        let selection = read_library_mcp_server_selection(directory.path(), "linux", |name| {
            (name == "scoped").then(|| MarketplaceInstallationForSession {
                applies_to_session: false,
                disabled_tools: vec![],
            })
        })
        .await;
        assert_eq!(
            selection.servers,
            vec![
                (
                    "local".to_string(),
                    LibraryMcpServerConfig::Stdio {
                        command: "node".to_string(),
                        args: vec!["s.js".to_string()],
                        env: Some(vec![("K".to_string(), "v".to_string())]),
                    }
                ),
                (
                    "other".to_string(),
                    LibraryMcpServerConfig::Remote {
                        kind: "sse",
                        url: "https://other.example/sse".to_string(),
                        headers: None,
                    }
                ),
            ]
        );
        assert!(selection.disallowed_tools.is_empty());
    }

    #[tokio::test]
    async fn disabled_tools_of_an_applying_installation_are_named() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(
            directory.path().join(MCP_FILE_NAME),
            r#"{"mcpServers":{"web":{"url":"https://example.com"}}}"#,
        )
        .unwrap();
        let selection = read_library_mcp_server_selection(directory.path(), "linux", |_| {
            Some(MarketplaceInstallationForSession {
                applies_to_session: true,
                disabled_tools: vec!["search".to_string()],
            })
        })
        .await;
        assert_eq!(
            selection.disallowed_tools,
            vec!["mcp__web__search".to_string()]
        );
    }

    #[tokio::test]
    async fn a_missing_or_invalid_file_gives_an_empty_selection() {
        let directory = tempfile::tempdir().unwrap();
        let empty = read_library_mcp_server_selection(directory.path(), "linux", |_| None).await;
        assert_eq!(empty, LibraryMcpServerSelection::default());
        std::fs::write(directory.path().join(MCP_FILE_NAME), "not json").unwrap();
        let invalid = read_library_mcp_server_selection(directory.path(), "linux", |_| None).await;
        assert_eq!(invalid, LibraryMcpServerSelection::default());
    }

    #[tokio::test]
    async fn no_plugin_without_skills() {
        let directory = tempfile::tempdir().unwrap();
        assert_eq!(ensure_library_claude_plugin(directory.path()).await, None);
    }
}
