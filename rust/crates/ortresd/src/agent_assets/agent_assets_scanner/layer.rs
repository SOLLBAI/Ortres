#![allow(dead_code)]
//! Port of `apps/server/src/agentAssets/AgentAssetsScanner.ts` lines 639–779.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use ortres_shared::host_process;
use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};

use super::is_offered_skill_directory::{AgentAssetsScanner, ProjectStoreShells};
use super::marketplace_mcp_scope::{
    MarketplaceMcpSessionScope, marketplace_installation_applies_to_session,
    read_marketplace_mcp_installations,
};
use super::{
    AgentAssetOrigin, AgentAssetSkill, js_string, read_file_or_null, scan_skill_directory,
};

/// `LIBRARY_SOURCE`
const LIBRARY_SOURCE: &str = "Ortres library";
/// `MCP_FILE_NAME`
const MCP_FILE_NAME: &str = "mcp.json";

/// `layer`: the scanner over the user's own folders and the environment's projects.
pub async fn layer(database_path: String) -> AgentAssetsScanner {
    AgentAssetsScanner::make(None, None, Arc::new(ProjectStoreShells { database_path })).await
}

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

/// `readLibraryMcpServerSelection`: the shared library's enabled MCP servers, filtered to what the
/// Marketplace allows this session. A server scoped to another project or agent is left out, and
/// its turned-off tools are named so the harness can block them.
pub async fn read_library_mcp_server_selection(
    library_directory: &Path,
    session_scope: Option<&MarketplaceMcpSessionScope>,
) -> LibraryMcpServerSelection {
    read_selection_on(host_process::platform(), library_directory, session_scope).await
}

async fn read_selection_on(
    platform: &str,
    library_directory: &Path,
    session_scope: Option<&MarketplaceMcpSessionScope>,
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
    let installations =
        read_marketplace_mcp_installations(&library_directory.to_string_lossy()).await;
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
            if let Some(installation) = installations.get(name) {
                if !marketplace_installation_applies_to_session(installation, session_scope) {
                    continue;
                }
                for tool in &installation.disabled_tools {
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
                .map(js_trim)
                .unwrap_or("");
            let command = entry.get("command").and_then(Value::as_str);
            if let Some(command) = command.filter(|command| !js_trim(command).is_empty()) {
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
    async fn reads_every_group_and_skips_disabled_servers() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(
            directory.path().join(MCP_FILE_NAME),
            r#"{"mcpServers":{
                "local":{"command":"npx","args":["s.js", 1],"env":{"K":"v"}},
                "off":{"command":"node","disabled":true},
                "web":{"url":" https://example.com/mcp ","headers":{"H":"x"}},
                "other":{"url":"https://other.example/sse","transport":"sse"}
            },"servers":{"local":{"url":"https://ignored"}}}"#,
        )
        .unwrap();
        let selection = read_selection_on("win32", directory.path(), None).await;
        assert_eq!(
            selection.servers,
            vec![
                (
                    "local".to_string(),
                    LibraryMcpServerConfig::Stdio {
                        command: "cmd.exe".to_string(),
                        args: ["/c", "npx", "s.js", "1"].map(str::to_string).to_vec(),
                        env: Some(vec![("K".to_string(), "v".to_string())]),
                    }
                ),
                (
                    "web".to_string(),
                    LibraryMcpServerConfig::Remote {
                        kind: "http",
                        url: "https://example.com/mcp".to_string(),
                        headers: Some(vec![("H".to_string(), "x".to_string())]),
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

    /// `libraryWith` and `mcpInstallation`: one Marketplace record for `github`.
    fn library_with(overrides: Value) -> tempfile::TempDir {
        let library = tempfile::tempdir().unwrap();
        let mut installation = json!({
            "itemId": "mcp:github",
            "enabled": true,
            "scope": "global",
            "projectIds": [],
            "agentIds": [],
            "tools": [],
        });
        installation
            .as_object_mut()
            .unwrap()
            .extend(overrides.as_object().unwrap().clone());
        std::fs::write(
            library.path().join(MCP_FILE_NAME),
            json!({
                "mcpServers": {
                    "github": { "command": "node", "args": ["github.js"] },
                    "handmade": { "url": "https://handmade.example/mcp" },
                },
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            library.path().join("marketplace-state.json"),
            json!({ "version": 1, "installations": { "mcp:github": installation } }).to_string(),
        )
        .unwrap();
        library
    }

    fn project(id: &str) -> MarketplaceMcpSessionScope {
        MarketplaceMcpSessionScope {
            project_id: Some(id.to_string()),
            ..Default::default()
        }
    }

    async fn select(
        library: &tempfile::TempDir,
        scope: MarketplaceMcpSessionScope,
    ) -> (Vec<String>, Vec<String>) {
        let selection = read_library_mcp_server_selection(library.path(), Some(&scope)).await;
        (
            selection
                .servers
                .into_iter()
                .map(|(name, _)| name)
                .collect(),
            selection.disallowed_tools,
        )
    }

    #[tokio::test]
    async fn names_the_tools_the_marketplace_turned_off() {
        let library = library_with(json!({
            "tools": [
                { "name": "create_issue", "enabled": false },
                { "name": "list_issues", "enabled": true },
            ],
        }));
        let (servers, disallowed_tools) = select(&library, project("project-b")).await;
        assert_eq!(servers, vec!["github", "handmade"]);
        assert_eq!(disallowed_tools, vec!["mcp__github__create_issue"]);
    }

    #[tokio::test]
    async fn leaves_out_a_server_scoped_to_another_project() {
        let library = library_with(json!({ "scope": "project", "projectIds": ["project-a"] }));
        let (in_scope, _) = select(&library, project("project-a")).await;
        let (out_of_scope, disallowed_tools) = select(&library, project("project-b")).await;
        assert_eq!(in_scope, vec!["github", "handmade"]);
        assert_eq!(out_of_scope, vec!["handmade"]);
        assert!(disallowed_tools.is_empty());
    }

    #[tokio::test]
    async fn leaves_out_a_server_scoped_to_another_agent() {
        let library = library_with(json!({ "scope": "agent", "agentIds": ["provider-a"] }));
        let provider = |id: &str| MarketplaceMcpSessionScope {
            provider_instance_id: Some(id.to_string()),
            ..Default::default()
        };
        let profile = MarketplaceMcpSessionScope {
            agent_profile_id: Some("provider-a".to_string()),
            ..Default::default()
        };
        let (matching, _) = select(&library, provider("provider-a")).await;
        let (other, _) = select(&library, provider("provider-b")).await;
        let (by_profile, _) = select(&library, profile).await;
        assert_eq!(matching, vec!["github", "handmade"]);
        assert_eq!(other, vec!["handmade"]);
        assert_eq!(by_profile, vec!["github", "handmade"]);
    }

    #[tokio::test]
    async fn leaves_out_a_disabled_installation_and_keeps_servers_with_no_record() {
        let library = library_with(json!({ "enabled": false }));
        let (servers, _) = select(&library, project("project-a")).await;
        assert_eq!(servers, vec!["handmade"]);
    }

    #[tokio::test]
    async fn a_missing_or_invalid_file_gives_an_empty_selection() {
        let directory = tempfile::tempdir().unwrap();
        let empty = read_library_mcp_server_selection(directory.path(), None).await;
        assert_eq!(empty, LibraryMcpServerSelection::default());
        std::fs::write(directory.path().join(MCP_FILE_NAME), "not json").unwrap();
        let invalid = read_library_mcp_server_selection(directory.path(), None).await;
        assert_eq!(invalid, LibraryMcpServerSelection::default());
    }

    #[tokio::test]
    async fn offers_the_library_as_a_claude_plugin_that_names_its_skills() {
        let library = tempfile::tempdir().unwrap();
        for (folder, name) in [("alpha", "Alpha"), ("beta", "Beta")] {
            let skill = library.path().join("skills").join(folder);
            std::fs::create_dir_all(&skill).unwrap();
            std::fs::write(
                skill.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: {name} skill\n---\n"),
            )
            .unwrap();
        }
        let plugin = ensure_library_claude_plugin(library.path()).await.unwrap();
        assert_eq!(plugin.directory, library.path().to_string_lossy());
        let skills: Vec<_> = plugin
            .skills
            .iter()
            .map(|skill| {
                (
                    skill.slug.as_str(),
                    skill.name.as_str(),
                    skill.description.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            skills,
            vec![
                ("alpha", "Alpha", Some("Alpha skill")),
                ("beta", "Beta", Some("Beta skill"))
            ]
        );
        assert_eq!(
            std::fs::read_to_string(library.path().join(".claude-plugin").join("plugin.json"))
                .unwrap(),
            "{\n  \"name\": \"shared-library\",\n  \"description\": \"Skills shared with every harness from the app library.\",\n  \"version\": \"1.0.0\"\n}\n"
        );
    }

    #[tokio::test]
    async fn no_plugin_without_skills() {
        let directory = tempfile::tempdir().unwrap();
        assert_eq!(ensure_library_claude_plugin(directory.path()).await, None);
    }
}
