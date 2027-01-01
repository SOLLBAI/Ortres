//! The marketplace as the server sends it (`MarketplaceSnapshot`) and takes it.

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use super::*;

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

fn optional(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

fn list(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn texts(value: &Value) -> Vec<String> {
    list(value).iter().map(text).collect()
}

fn scope(value: &Value) -> InstallScope {
    match value.as_str() {
        Some("project") => InstallScope::Project,
        Some("agent") => InstallScope::Agent,
        _ => InstallScope::Global,
    }
}

fn health(value: &Value) -> Health {
    match value.as_str() {
        Some("connected") => Health::Connected,
        Some("needs-setup") => Health::NeedsSetup,
        Some("error") => Health::Error,
        Some("disabled") => Health::Disabled,
        Some("ready") => Health::Ready,
        _ => Health::Unknown,
    }
}

fn field(value: &Value) -> CredentialField {
    CredentialField {
        key: text(&value["key"]),
        label: text(&value["label"]),
        description: optional(&value["description"]),
        required: value["required"] == true,
    }
}

fn installed_tools(value: &Value) -> Vec<InstalledTool> {
    list(value)
        .iter()
        .map(|tool| InstalledTool {
            name: text(&tool["name"]),
            description: optional(&tool["description"]),
            enabled: tool["enabled"] == true,
        })
        .collect()
}

fn installation(value: &Value) -> Option<Installation> {
    value.is_object().then(|| Installation {
        enabled: value["enabled"] == true,
        health: health(&value["health"]),
        scope: scope(&value["scope"]),
        project_ids: texts(&value["projectIds"]),
        agent_ids: texts(&value["agentIds"]),
        configured_credential_keys: texts(&value["configuredCredentialKeys"]),
        update_available: value["updateAvailable"] == true,
        installed_at: text(&value["installedAt"]),
        updated_at: text(&value["updatedAt"]),
        version: optional(&value["version"]),
        account_label: optional(&value["accountLabel"]),
        health_message: optional(&value["healthMessage"]),
        tools: installed_tools(&value["tools"]),
    })
}

fn item(value: &Value) -> Option<MarketplaceItem> {
    let category = Category::from_value(value["category"].as_str()?)?;
    let integration = &value["integration"];
    let mcp = &value["mcp"];
    let skill = &value["skill"];
    let template = &value["agentTemplate"];
    let credential_fields = match category {
        Category::Integration => &integration["credentials"],
        Category::Mcp => &mcp["requiredEnv"],
        Category::Skill | Category::AgentTemplate => &Value::Null,
    };
    Some(MarketplaceItem {
        id: value["id"].as_str()?.to_owned(),
        name: text(&value["name"]),
        summary: text(&value["summary"]),
        description: text(&value["description"]),
        publisher: text(&value["publisher"]),
        version: optional(&value["version"]),
        updated_at: optional(&value["updatedAt"]),
        icon: text(&value["icon"]),
        accent: text(&value["accent"]),
        category,
        tags: texts(&value["tags"]),
        capabilities: texts(&value["capabilities"]),
        compatibility: Compatibility {
            platforms: texts(&value["compatibility"]["platforms"]),
            harnesses: texts(&value["compatibility"]["harnesses"]),
            notes: optional(&value["compatibility"]["notes"]),
        },
        permissions: list(&value["permissions"])
            .iter()
            .map(|permission| Permission {
                label: text(&permission["label"]),
                sensitive: permission["sensitive"] == true,
                description: text(&permission["description"]),
            })
            .collect(),
        source_url: optional(&value["sourceUrl"]),
        repository_url: optional(&value["repositoryUrl"]),
        integration: integration.is_object().then(|| IntegrationInfo {
            auth_methods: texts(&integration["authMethods"]),
            capabilities: texts(&integration["capabilities"]),
            docs_url: optional(&integration["docsUrl"]),
        }),
        mcp: mcp.is_object().then(|| McpInfo {
            transport: text(&mcp["transport"]),
            command: optional(&mcp["command"]),
            args: texts(&mcp["args"]),
            required_env: list(&mcp["requiredEnv"]).iter().map(field).collect(),
            tools: list(&mcp["tools"])
                .iter()
                .map(|tool| McpTool {
                    name: text(&tool["name"]),
                    description: optional(&tool["description"]),
                })
                .collect(),
            install_instructions: optional(&mcp["installInstructions"]),
        }),
        skill: skill.is_object().then(|| SkillInfo {
            format: text(&skill["format"]),
            environments: texts(&skill["environments"]),
            dependencies: texts(&skill["dependencies"]),
            files: list(&skill["files"])
                .iter()
                .map(|file| SkillFile {
                    path: text(&file["path"]),
                    contents: text(&file["contents"]),
                })
                .collect(),
        }),
        agent_template: template.is_object().then(|| AgentTemplateInfo {
            role: text(&template["role"]),
            recommended_tools: texts(&template["recommendedTools"]),
            recommended_model: optional(&template["recommendedModel"]),
            recommended_harness: optional(&template["recommendedHarness"]),
            execution_behavior: text(&template["executionBehavior"]),
            recommended_skill_ids: texts(&template["recommendedSkillIds"]),
            suggested_mcp_server_ids: texts(&template["suggestedMcpServerIds"]),
            instructions: text(&template["instructions"]),
        }),
        installation: installation(&value["installation"]),
        credential_fields: list(credential_fields).iter().map(field).collect(),
        stats: value["stats"].is_object().then(|| ItemStats {
            stars: value["stats"]["stars"].as_u64(),
            new_stars: value["stats"]["newStars"].as_u64(),
            added_at: optional(&value["stats"]["addedAt"]),
        }),
    })
}

/// The items of a `MarketplaceSnapshot`.
pub fn items(snapshot: &Value) -> Vec<MarketplaceItem> {
    list(&snapshot["items"]).iter().filter_map(item).collect()
}

/// Whether a credential is secret, and what its empty field says.
pub fn field_entry(snapshot: &Value, item_id: &str, key: &str) -> (bool, Option<String>) {
    let item = list(&snapshot["items"])
        .iter()
        .find(|item| item["id"] == item_id);
    let found = item.and_then(|item| {
        list(&item["integration"]["credentials"])
            .iter()
            .chain(list(&item["mcp"]["requiredEnv"]))
            .find(|field| field["key"] == key)
    });
    found.map_or((true, None), |field| {
        (field["secret"] != false, optional(&field["placeholder"]))
    })
}

/// Writes a `MarketplaceTestResult` into the tested item, as the web page does.
pub fn apply_test(snapshot: &mut Value, item_id: &str, tested: &Value) {
    let found = snapshot["items"].as_array_mut().and_then(|items| {
        items
            .iter_mut()
            .find(|item| item["id"] == item_id && item["installation"].is_object())
    });
    let Some(item) = found else {
        return;
    };
    for (to, from) in [
        ("health", "health"),
        ("healthMessage", "message"),
        ("accountLabel", "accountLabel"),
        ("tools", "tools"),
        ("lastCheckedAt", "checkedAt"),
    ] {
        item["installation"][to] = tested[from].clone();
    }
}

/// The non-empty credentials typed, then the saved ones to clear.
pub fn credential_entries(
    credentials: &HashMap<String, String>,
    cleared: &HashSet<String>,
) -> Vec<Value> {
    let typed = credentials
        .iter()
        .filter(|(_, value)| !value.trim().is_empty())
        .map(|(key, value)| json!({ "key": key, "value": value.trim() }));
    let cleared = cleared.iter().map(|key| json!({ "key": key, "value": "" }));
    typed.chain(cleared).collect()
}

/// `MarketplaceInstallInput`, and without the credentials `MarketplaceAssignmentInput`.
pub fn assignment(
    item_id: &str,
    scope: InstallScope,
    project_ids: &[String],
    agent_ids: &[String],
) -> Value {
    json!({
        "itemId": item_id,
        "scope": scope.value(),
        "projectIds": if scope == InstallScope::Project { project_ids } else { &[] },
        "agentIds": if scope == InstallScope::Agent { agent_ids } else { &[] },
    })
}

pub fn install_input(
    item_id: &str,
    scope: InstallScope,
    project_ids: &[String],
    agent_ids: &[String],
    credentials: &HashMap<String, String>,
) -> Value {
    let mut input = assignment(item_id, scope, project_ids, agent_ids);
    input["configuration"] = json!([]);
    input["credentials"] = json!(credential_entries(credentials, &HashSet::new()));
    input
}
