//! Ported from `packages/provider-core/src/server/mcpScope.ts`.

use std::collections::HashMap;
use std::path::Path;

use serde_json::Value;

const MARKETPLACE_STATE_FILE_NAME: &str = "marketplace-state.json";

/// What a session is, for deciding whether a Marketplace MCP install applies to it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MarketplaceMcpSessionScope {
    pub project_id: Option<String>,
    pub provider_instance_id: Option<String>,
    pub agent_profile_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarketplaceMcpInstallation {
    pub server_name: String,
    pub enabled: bool,
    pub scope: String,
    pub project_ids: Vec<String>,
    pub agent_ids: Vec<String>,
    pub disabled_tools: Vec<String>,
}

fn is_record(value: &Value) -> bool {
    value.is_object()
}

fn string_array(value: &Value) -> Vec<String> {
    match value {
        Value::Array(entries) => entries
            .iter()
            .filter_map(|entry| entry.as_str().map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    }
}

fn marketplace_server_name(item_id: &str) -> String {
    let after_prefix = item_id
        .find(':')
        .map_or(item_id, |index| &item_id[index + 1..]);
    let mut server_name = String::with_capacity(after_prefix.len());
    let mut in_invalid_run = false;
    for character in after_prefix.chars() {
        if character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-') {
            server_name.push(character);
            in_invalid_run = false;
        } else if !in_invalid_run {
            server_name.push('-');
            in_invalid_run = true;
        }
    }
    server_name
}

pub async fn read_marketplace_mcp_installations(
    library_directory: &str,
) -> HashMap<String, MarketplaceMcpInstallation> {
    let mut installations = HashMap::new();
    let state_path = Path::new(library_directory).join(MARKETPLACE_STATE_FILE_NAME);
    let Ok(bytes) = tokio::fs::read(&state_path).await else {
        return installations;
    };
    let raw = String::from_utf8_lossy(&bytes);
    let Ok(parsed) = serde_json::from_str::<Value>(&raw) else {
        return installations;
    };
    if !is_record(&parsed) {
        return installations;
    }
    let Some(parsed_object) = parsed.as_object() else {
        return installations;
    };
    if !parsed_object.get("installations").is_some_and(is_record) {
        return installations;
    }
    let Some(stored_installations) = parsed_object
        .get("installations")
        .and_then(Value::as_object)
    else {
        return installations;
    };

    for (key, stored) in stored_installations {
        if !is_record(stored) {
            continue;
        }
        let Some(stored_object) = stored.as_object() else {
            continue;
        };
        let item_id = stored_object
            .get("itemId")
            .and_then(Value::as_str)
            .unwrap_or(key.as_str());
        if !item_id.starts_with("mcp:") {
            continue;
        }
        let server_name = marketplace_server_name(item_id);
        let enabled = stored_object.get("enabled") != Some(&Value::Bool(false));
        let scope = match stored_object.get("scope").and_then(Value::as_str) {
            Some("project") => "project",
            Some("agent") => "agent",
            _ => "global",
        }
        .to_owned();
        let project_ids = stored_object
            .get("projectIds")
            .map(string_array)
            .unwrap_or_default();
        let agent_ids = stored_object
            .get("agentIds")
            .map(string_array)
            .unwrap_or_default();
        let disabled_tools = stored_object
            .get("tools")
            .and_then(Value::as_array)
            .map(|tools| {
                tools
                    .iter()
                    .filter_map(|tool| {
                        if !is_record(tool) {
                            return None;
                        }
                        let tool = tool.as_object()?;
                        if tool.get("enabled") != Some(&Value::Bool(false)) {
                            return None;
                        }
                        tool.get("name").and_then(Value::as_str).map(str::to_owned)
                    })
                    .collect()
            })
            .unwrap_or_default();
        installations.insert(
            server_name.clone(),
            MarketplaceMcpInstallation {
                server_name,
                enabled,
                scope,
                project_ids,
                agent_ids,
                disabled_tools,
            },
        );
    }
    installations
}

async fn forget_marketplace_installation(library_directory: &str, prefix: &str, slug: &str) {
    let state_path = Path::new(library_directory).join(MARKETPLACE_STATE_FILE_NAME);
    let Ok(bytes) = tokio::fs::read(&state_path).await else {
        return;
    };
    let raw = String::from_utf8_lossy(&bytes);
    let Ok(parsed) = serde_json::from_str::<Value>(&raw) else {
        return;
    };
    if !is_record(&parsed) {
        return;
    }
    let Some(parsed_object) = parsed.as_object() else {
        return;
    };
    if !parsed_object.get("installations").is_some_and(is_record) {
        return;
    }
    let Some(stored_installations) = parsed_object
        .get("installations")
        .and_then(Value::as_object)
    else {
        return;
    };
    let mut installations = stored_installations.clone();
    let mut changed = false;
    for (key, stored) in stored_installations {
        if !is_record(stored) {
            continue;
        }
        let Some(stored_object) = stored.as_object() else {
            continue;
        };
        let item_id = stored_object
            .get("itemId")
            .and_then(Value::as_str)
            .unwrap_or(key.as_str());
        if !item_id.starts_with(prefix) {
            continue;
        }
        if marketplace_server_name(item_id) != slug {
            continue;
        }
        installations.remove(key);
        changed = true;
    }
    if !changed {
        return;
    }
    let mut parsed_object = parsed_object.clone();
    parsed_object.insert("installations".to_owned(), Value::Object(installations));
    let serialized = Value::Object(parsed_object).to_string();
    let _ = tokio::fs::write(&state_path, serialized.as_bytes()).await;
}

pub async fn forget_marketplace_skill_installation(library_directory: &str, slug: &str) {
    forget_marketplace_installation(library_directory, "skill:", slug).await;
}

pub async fn forget_marketplace_mcp_installation(library_directory: &str, server_name: &str) {
    forget_marketplace_installation(library_directory, "mcp:", server_name).await;
}

pub fn marketplace_installation_applies_to_session(
    installation: &MarketplaceMcpInstallation,
    scope: Option<&MarketplaceMcpSessionScope>,
) -> bool {
    if !installation.enabled {
        return false;
    }
    let Some(scope) = scope else {
        return true;
    };
    if installation.scope == "global" {
        return true;
    }
    if installation.scope == "project" {
        return installation.project_ids.is_empty()
            || scope
                .project_id
                .as_ref()
                .is_some_and(|project_id| installation.project_ids.contains(project_id));
    }
    installation.agent_ids.is_empty()
        || scope
            .provider_instance_id
            .as_ref()
            .is_some_and(|provider_instance_id| {
                installation.agent_ids.contains(provider_instance_id)
            })
        || scope
            .agent_profile_id
            .as_ref()
            .is_some_and(|agent_profile_id| installation.agent_ids.contains(agent_profile_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;

    fn state(installations: Value) -> Value {
        json!({ "version": 1, "installations": installations })
    }

    fn read_json(path: &Path) -> Result<Value, Box<dyn std::error::Error>> {
        let text = std::fs::read_to_string(path)?;
        Ok(serde_json::from_str(&text)?)
    }

    fn github_installation() -> MarketplaceMcpInstallation {
        MarketplaceMcpInstallation {
            server_name: "github".to_owned(),
            enabled: true,
            scope: "global".to_owned(),
            project_ids: Vec::new(),
            agent_ids: Vec::new(),
            disabled_tools: Vec::new(),
        }
    }

    #[test]
    fn is_record_accepts_only_json_objects() {
        assert!(is_record(&json!({})));
        assert!(!is_record(&json!(null)));
        assert!(!is_record(&json!([])));
        assert!(!is_record(&json!(true)));
        assert!(!is_record(&json!("record")));
        assert!(!is_record(&json!(1)));
    }

    #[test]
    fn string_array_keeps_only_strings_and_defaults_to_empty() {
        assert!(string_array(&json!("project-a")).is_empty());
        assert!(string_array(&json!(null)).is_empty());
        assert_eq!(
            string_array(&json!(["project-a", 1, null, true, "project-b"])),
            vec!["project-a".to_owned(), "project-b".to_owned()]
        );
    }

    #[test]
    fn marketplace_server_name_strips_category_prefix_and_normalizes_invalid_runs() {
        assert_eq!(marketplace_server_name("mcp:github"), "github");
        assert_eq!(
            marketplace_server_name("mcp:sequential-thinking"),
            "sequential-thinking"
        );
        assert_eq!(marketplace_server_name("skill:code-review"), "code-review");
        assert_eq!(marketplace_server_name("github"), "github");
        assert_eq!(marketplace_server_name("mcp:github/tools"), "github-tools");
        assert_eq!(marketplace_server_name("mcp:github  tools"), "github-tools");
        assert_eq!(marketplace_server_name("mcp:github:tests"), "github-tests");
        assert_eq!(marketplace_server_name("mcp::github"), "-github");
        assert_eq!(marketplace_server_name("mcp:github!"), "github-");
    }

    #[tokio::test]
    async fn read_installations_returns_empty_when_state_file_is_missing() {
        let directory = tempdir();
        let Ok(directory) = directory else {
            return;
        };
        let installations =
            read_marketplace_mcp_installations(&directory.path().to_string_lossy()).await;
        assert!(installations.is_empty());
    }

    #[tokio::test]
    async fn read_installations_returns_empty_for_invalid_json()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempdir()?;
        std::fs::write(
            directory.path().join(MARKETPLACE_STATE_FILE_NAME),
            "{not json",
        )?;
        let installations =
            read_marketplace_mcp_installations(&directory.path().to_string_lossy()).await;
        assert!(installations.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn read_installations_returns_empty_when_root_or_installations_is_not_a_record()
    -> Result<(), Box<dyn std::error::Error>> {
        let root_directory = tempdir()?;
        std::fs::write(
            root_directory.path().join(MARKETPLACE_STATE_FILE_NAME),
            json!(["not", "a", "record"]).to_string(),
        )?;
        let root_installations =
            read_marketplace_mcp_installations(&root_directory.path().to_string_lossy()).await;
        assert!(root_installations.is_empty());

        let installations_directory = tempdir()?;
        std::fs::write(
            installations_directory
                .path()
                .join(MARKETPLACE_STATE_FILE_NAME),
            json!({ "version": 1, "installations": [] }).to_string(),
        )?;
        let installations =
            read_marketplace_mcp_installations(&installations_directory.path().to_string_lossy())
                .await;
        assert!(installations.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn read_installations_maps_github_and_disabled_tools()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempdir()?;
        let value = state(json!({
            "mcp:github": {
                "itemId": "mcp:github",
                "enabled": true,
                "scope": "global",
                "projectIds": [],
                "agentIds": [],
                "tools": [
                    "legacy-tool",
                    { "enabled": false },
                    { "name": "create_issue", "enabled": false },
                    { "name": "list_issues", "enabled": true }
                ]
            }
        }));
        std::fs::write(
            directory.path().join(MARKETPLACE_STATE_FILE_NAME),
            value.to_string(),
        )?;
        let installations =
            read_marketplace_mcp_installations(&directory.path().to_string_lossy()).await;
        assert_eq!(installations.len(), 1);
        let installation = &installations["github"];
        assert_eq!(
            installation,
            &MarketplaceMcpInstallation {
                server_name: "github".to_owned(),
                enabled: true,
                scope: "global".to_owned(),
                project_ids: Vec::new(),
                agent_ids: Vec::new(),
                disabled_tools: vec!["create_issue".to_owned()],
            }
        );
        Ok(())
    }

    #[tokio::test]
    async fn read_installations_defaults_enabled_to_true_unless_exactly_false()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempdir()?;
        let value = state(json!({
            "mcp:github": {
                "itemId": "mcp:github",
                "enabled": false
            },
            "mcp:memory": {
                "itemId": "mcp:memory",
                "enabled": 0
            },
            "mcp:sequential-thinking": {
                "itemId": "mcp:sequential-thinking"
            }
        }));
        std::fs::write(
            directory.path().join(MARKETPLACE_STATE_FILE_NAME),
            value.to_string(),
        )?;
        let installations =
            read_marketplace_mcp_installations(&directory.path().to_string_lossy()).await;
        assert!(!installations["github"].enabled);
        assert!(installations["memory"].enabled);
        assert!(installations["sequential-thinking"].enabled);
        Ok(())
    }

    #[tokio::test]
    async fn read_installations_maps_scope_values_and_falls_back_to_global()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempdir()?;
        let value = state(json!({
            "mcp:github": {
                "itemId": "mcp:github",
                "scope": "project",
                "projectIds": ["project-a", 1, null],
                "agentIds": "provider-a"
            },
            "mcp:memory": {
                "itemId": "mcp:memory",
                "scope": "agent",
                "agentIds": ["provider-a"]
            },
            "mcp:sequential-thinking": {
                "itemId": "mcp:sequential-thinking",
                "scope": "workspace"
            }
        }));
        std::fs::write(
            directory.path().join(MARKETPLACE_STATE_FILE_NAME),
            value.to_string(),
        )?;
        let installations =
            read_marketplace_mcp_installations(&directory.path().to_string_lossy()).await;
        assert_eq!(installations["github"].scope, "project");
        assert_eq!(installations["github"].project_ids, vec!["project-a"]);
        assert!(installations["github"].agent_ids.is_empty());
        assert_eq!(installations["memory"].scope, "agent");
        assert_eq!(installations["memory"].agent_ids, vec!["provider-a"]);
        assert_eq!(installations["sequential-thinking"].scope, "global");
        assert!(
            installations["sequential-thinking"]
                .disabled_tools
                .is_empty()
        );
        Ok(())
    }

    #[tokio::test]
    async fn read_installations_skips_non_records_non_mcp_items_and_uses_item_id_or_key()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempdir()?;
        let value = state(json!({
            "mcp:broken": null,
            "skill:code-review": { "itemId": "skill:code-review" },
            "alias": { "itemId": "mcp:github", "enabled": true },
            "mcp:memory": { "enabled": true },
            "mcp:sequential-thinking": { "itemId": 42, "enabled": true }
        }));
        std::fs::write(
            directory.path().join(MARKETPLACE_STATE_FILE_NAME),
            value.to_string(),
        )?;
        let installations =
            read_marketplace_mcp_installations(&directory.path().to_string_lossy()).await;
        assert_eq!(installations.len(), 3);
        assert!(installations.contains_key("github"));
        assert!(installations.contains_key("memory"));
        assert!(installations.contains_key("sequential-thinking"));
        assert!(!installations.contains_key("broken"));
        assert!(!installations.contains_key("alias"));
        assert!(!installations.contains_key("code-review"));
        Ok(())
    }

    #[tokio::test]
    async fn read_installations_later_mcp_entry_overwrites_the_same_server_name()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempdir()?;
        let value = state(json!({
            "mcp:github": { "itemId": "mcp:github", "enabled": true },
            "mcp:github:duplicate": { "itemId": "mcp:github", "enabled": false }
        }));
        std::fs::write(
            directory.path().join(MARKETPLACE_STATE_FILE_NAME),
            value.to_string(),
        )?;
        let installations =
            read_marketplace_mcp_installations(&directory.path().to_string_lossy()).await;
        assert_eq!(installations.len(), 1);
        assert!(!installations["github"].enabled);
        Ok(())
    }

    #[tokio::test]
    async fn forget_skill_installation_removes_only_the_matching_skill_record()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempdir()?;
        let state_path = directory.path().join(MARKETPLACE_STATE_FILE_NAME);
        std::fs::write(
            &state_path,
            state(json!({
                "skill:code-review": {
                    "itemId": "skill:code-review",
                    "version": "1.0.0"
                },
                "mcp:github": { "itemId": "mcp:github", "version": "1.0.0" }
            }))
            .to_string(),
        )?;
        forget_marketplace_skill_installation(&directory.path().to_string_lossy(), "code-review")
            .await;
        let text = std::fs::read_to_string(&state_path)?;
        assert_eq!(
            text,
            json!({
                "version": 1,
                "installations": {
                    "mcp:github": { "itemId": "mcp:github", "version": "1.0.0" }
                }
            })
            .to_string()
        );
        Ok(())
    }

    #[tokio::test]
    async fn forget_mcp_installation_removes_matching_mcp_records_and_uses_item_id_or_key()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempdir()?;
        let state_path = directory.path().join(MARKETPLACE_STATE_FILE_NAME);
        std::fs::write(
            &state_path,
            state(json!({
                "mcp:sequential-thinking": {
                    "itemId": "mcp:sequential-thinking",
                    "version": "1.0.0"
                },
                "legacy": { "itemId": "mcp:github", "version": "1.0.0" },
                "mcp:memory": { "version": "1.0.0" },
                "skill:code-review": { "itemId": "skill:code-review", "version": "1.0.0" }
            }))
            .to_string(),
        )?;
        let library = directory.path().to_string_lossy().to_string();
        forget_marketplace_mcp_installation(&library, "sequential-thinking").await;
        forget_marketplace_mcp_installation(&library, "github").await;
        forget_marketplace_mcp_installation(&library, "memory").await;
        let parsed = read_json(&state_path)?;
        let installations = parsed["installations"]
            .as_object()
            .map(|object| object.keys().cloned().collect::<Vec<_>>());
        assert_eq!(installations, Some(vec!["skill:code-review".to_owned()]));
        Ok(())
    }

    #[tokio::test]
    async fn forget_installations_return_early_for_missing_invalid_or_non_record_state()
    -> Result<(), Box<dyn std::error::Error>> {
        let missing_directory = tempdir()?;
        let missing_library = missing_directory.path().to_string_lossy().to_string();
        forget_marketplace_mcp_installation(&missing_library, "github").await;
        assert!(
            !missing_directory
                .path()
                .join(MARKETPLACE_STATE_FILE_NAME)
                .exists()
        );

        let invalid_directory = tempdir()?;
        let invalid_path = invalid_directory.path().join(MARKETPLACE_STATE_FILE_NAME);
        std::fs::write(&invalid_path, "{not json")?;
        forget_marketplace_mcp_installation(&invalid_directory.path().to_string_lossy(), "github")
            .await;
        assert_eq!(std::fs::read_to_string(&invalid_path)?, "{not json");

        let non_record_directory = tempdir()?;
        let non_record_path = non_record_directory
            .path()
            .join(MARKETPLACE_STATE_FILE_NAME);
        let original = json!({ "version": 1, "installations": [] }).to_string();
        std::fs::write(&non_record_path, &original)?;
        forget_marketplace_mcp_installation(
            &non_record_directory.path().to_string_lossy(),
            "github",
        )
        .await;
        assert_eq!(std::fs::read_to_string(&non_record_path)?, original);
        Ok(())
    }

    #[tokio::test]
    async fn forget_installations_leave_the_file_untouched_when_nothing_matches()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempdir()?;
        let state_path = directory.path().join(MARKETPLACE_STATE_FILE_NAME);
        let original = "{\n  \"version\": 1,\n  \"installations\": {\n    \"mcp:github\": { \"itemId\": 42, \"version\": \"1.0.0\" },\n    \"skill:code-review\": null,\n    \"broken\": { \"itemId\": \"mcp:github\" }\n  }\n}\n";
        std::fs::write(&state_path, original)?;
        let library = directory.path().to_string_lossy().to_string();
        forget_marketplace_mcp_installation(&library, "memory").await;
        forget_marketplace_skill_installation(&library, "code-review").await;
        assert_eq!(std::fs::read_to_string(&state_path)?, original);
        Ok(())
    }

    #[tokio::test]
    async fn forget_installations_keep_other_top_level_fields_and_remove_by_fallback_key()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempdir()?;
        let state_path = directory.path().join(MARKETPLACE_STATE_FILE_NAME);
        std::fs::write(
            &state_path,
            json!({
                "version": 1,
                "updatedAt": "2026-01-01T00:00:00.000Z",
                "installations": {
                    "mcp:github": { "itemId": 42, "version": "1.0.0" },
                    "mcp:memory": { "itemId": "mcp:memory", "version": "1.0.0" }
                }
            })
            .to_string(),
        )?;
        forget_marketplace_mcp_installation(&directory.path().to_string_lossy(), "github").await;
        let parsed = read_json(&state_path)?;
        assert_eq!(parsed["version"], json!(1));
        assert_eq!(parsed["updatedAt"], json!("2026-01-01T00:00:00.000Z"));
        assert!(parsed["installations"].get("mcp:github").is_none());
        assert!(parsed["installations"].get("mcp:memory").is_some());
        Ok(())
    }

    #[test]
    fn installation_does_not_apply_when_disabled() {
        let mut installation = github_installation();
        installation.enabled = false;
        assert!(!marketplace_installation_applies_to_session(
            &installation,
            None
        ));
        assert!(!marketplace_installation_applies_to_session(
            &installation,
            Some(&MarketplaceMcpSessionScope::default())
        ));
    }

    #[test]
    fn installation_without_a_session_scope_applies_when_enabled() {
        let mut installation = github_installation();
        installation.scope = "project".to_owned();
        installation.project_ids = vec!["project-a".to_owned()];
        assert!(marketplace_installation_applies_to_session(
            &installation,
            None
        ));
        installation.scope = "agent".to_owned();
        installation.agent_ids = vec!["provider-a".to_owned()];
        assert!(marketplace_installation_applies_to_session(
            &installation,
            None
        ));
    }

    #[test]
    fn global_installation_applies_to_any_scope() {
        let installation = github_installation();
        let scope = MarketplaceMcpSessionScope {
            project_id: Some("project-b".to_owned()),
            provider_instance_id: Some("provider-b".to_owned()),
            agent_profile_id: Some("provider-b".to_owned()),
        };
        assert!(marketplace_installation_applies_to_session(
            &installation,
            Some(&scope)
        ));
    }

    #[test]
    fn project_installation_applies_on_empty_target_or_matching_project_id() {
        let mut installation = github_installation();
        installation.scope = "project".to_owned();
        let project_a = MarketplaceMcpSessionScope {
            project_id: Some("project-a".to_owned()),
            ..MarketplaceMcpSessionScope::default()
        };
        assert!(marketplace_installation_applies_to_session(
            &installation,
            Some(&project_a)
        ));
        installation.project_ids = vec!["project-a".to_owned()];
        assert!(marketplace_installation_applies_to_session(
            &installation,
            Some(&project_a)
        ));
        let project_b = MarketplaceMcpSessionScope {
            project_id: Some("project-b".to_owned()),
            ..MarketplaceMcpSessionScope::default()
        };
        assert!(!marketplace_installation_applies_to_session(
            &installation,
            Some(&project_b)
        ));
        assert!(!marketplace_installation_applies_to_session(
            &installation,
            Some(&MarketplaceMcpSessionScope::default())
        ));
    }

    #[test]
    fn agent_installation_applies_on_empty_target_or_matching_provider_or_profile() {
        let mut installation = github_installation();
        installation.scope = "agent".to_owned();
        let provider_a = MarketplaceMcpSessionScope {
            provider_instance_id: Some("provider-a".to_owned()),
            ..MarketplaceMcpSessionScope::default()
        };
        assert!(marketplace_installation_applies_to_session(
            &installation,
            Some(&provider_a)
        ));
        installation.agent_ids = vec!["provider-a".to_owned()];
        assert!(marketplace_installation_applies_to_session(
            &installation,
            Some(&provider_a)
        ));
        let by_profile = MarketplaceMcpSessionScope {
            agent_profile_id: Some("provider-a".to_owned()),
            ..MarketplaceMcpSessionScope::default()
        };
        assert!(marketplace_installation_applies_to_session(
            &installation,
            Some(&by_profile)
        ));
        let provider_b = MarketplaceMcpSessionScope {
            provider_instance_id: Some("provider-b".to_owned()),
            ..MarketplaceMcpSessionScope::default()
        };
        assert!(!marketplace_installation_applies_to_session(
            &installation,
            Some(&provider_b)
        ));
        assert!(!marketplace_installation_applies_to_session(
            &installation,
            Some(&MarketplaceMcpSessionScope::default())
        ));
    }
}
