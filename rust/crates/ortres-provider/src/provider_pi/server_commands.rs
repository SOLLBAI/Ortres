#![allow(dead_code)]

//! Ported from `packages/provider-pi/src/server/commands.ts`.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerProviderSlashCommandInput {
    pub hint: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerProviderSlashCommand {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<ServerProviderSlashCommandInput>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerProviderSkill {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    pub enabled: bool,
    #[serde(rename = "displayName")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(rename = "shortDescription")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub short_description: Option<String>,
    #[serde(rename = "userInvocationOnly")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_invocation_only: Option<bool>,
    #[serde(rename = "userInvocable")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_invocable: Option<bool>,
}

// Pi RPC get_commands omits TUI builtins. Advertise /compact so T3 can map it to RPC compact.
pub fn pi_compact_slash_command() -> ServerProviderSlashCommand {
    ServerProviderSlashCommand {
        name: "compact".to_string(),
        description: Some("Summarize the conversation and reduce context usage".to_string()),
        input: Some(ServerProviderSlashCommandInput {
            hint: "Optional instructions".to_string(),
        }),
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PiCompactCommand {
    pub custom_instructions: Option<String>,
}

pub fn parse_pi_compact_command(text: &str) -> Option<PiCompactCommand> {
    let trimmed = text.trim();
    if trimmed == "/compact" {
        return Some(PiCompactCommand::default());
    }
    if !trimmed.starts_with("/compact") {
        return None;
    }
    let rest = &trimmed["/compact".len()..];
    if rest.is_empty() {
        return Some(PiCompactCommand::default());
    }
    if !rest.chars().next().is_some_and(|c| c.is_whitespace()) {
        return None;
    }
    let custom_instructions = rest.trim();
    if custom_instructions.is_empty() {
        Some(PiCompactCommand::default())
    } else {
        Some(PiCompactCommand {
            custom_instructions: Some(custom_instructions.to_string()),
        })
    }
}

pub fn with_pi_builtin_slash_commands(
    commands: Vec<ServerProviderSlashCommand>,
) -> Vec<ServerProviderSlashCommand> {
    let mut out = Vec::with_capacity(commands.len() + 1);
    out.push(pi_compact_slash_command());
    out.extend(
        commands
            .into_iter()
            .filter(|command| command.name != "compact"),
    );
    out
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PiDiscoveredCommands {
    pub slash_commands: Vec<ServerProviderSlashCommand>,
    pub skills: Vec<ServerProviderSkill>,
}

fn normalize_pi_skill_scope(scope: Option<&str>) -> Option<String> {
    let scope = scope?;
    let normalized = scope.trim().to_lowercase();
    if normalized == "global" || normalized == "personal" {
        return Some("user".to_string());
    }
    if normalized == "workspace" || normalized == "local" {
        return Some("project".to_string());
    }
    Some(scope.to_string())
}

pub fn parse_pi_discovered_commands(data: &Value) -> PiDiscoveredCommands {
    let commands = record_field(Some(data), "commands");
    let Some(Value::Array(commands)) = commands else {
        return PiDiscoveredCommands::default();
    };

    let mut slash_commands = Vec::new();
    let mut skills = Vec::new();
    for command in commands {
        let Some(command_name) =
            record_string(Some(command), "name").filter(|name| !name.is_empty())
        else {
            continue;
        };
        let description = record_string(Some(command), "description");
        if record_string(Some(command), "source").as_deref() == Some("skill") {
            let name = command_name
                .strip_prefix("skill:")
                .unwrap_or(&command_name)
                .to_string();
            if name.is_empty() {
                continue;
            }
            let source_info = record_field(Some(command), "sourceInfo").cloned();
            let command_interface = record_field(Some(command), "interface").cloned();
            let path = record_string(source_info.as_ref(), "path")
                .or_else(|| record_string(Some(command), "path"))
                .unwrap_or_else(|| format!("pi:skill:{}", name));
            let scope = normalize_pi_skill_scope(
                record_string(source_info.as_ref(), "scope")
                    .or_else(|| record_string(Some(command), "location"))
                    .as_deref(),
            );
            let display_name = record_string(Some(command), "displayName")
                .or_else(|| record_string(source_info.as_ref(), "displayName"))
                .or_else(|| record_string(command_interface.as_ref(), "displayName"));
            let short_description = record_string(Some(command), "shortDescription")
                .or_else(|| record_string(source_info.as_ref(), "shortDescription"))
                .or_else(|| record_string(command_interface.as_ref(), "shortDescription"));
            skills.push(ServerProviderSkill {
                name,
                description,
                path,
                scope,
                enabled: true,
                display_name,
                short_description,
                user_invocation_only: None,
                user_invocable: None,
            });
            continue;
        }
        slash_commands.push(ServerProviderSlashCommand {
            name: command_name,
            description,
            input: None,
        });
    }
    PiDiscoveredCommands {
        slash_commands,
        skills,
    }
}

fn record_field<'a>(input: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    let object = input?.as_object()?;
    object.get(key)
}

trait AsMap {
    fn get_field(&self, key: &str) -> Option<&Value>;
}

impl AsMap for Map<String, Value> {
    fn get_field(&self, key: &str) -> Option<&Value> {
        self.get(key)
    }
}

fn record_string(input: Option<&Value>, key: &str) -> Option<String> {
    let value = record_field(input, key)?;
    let text = value.as_str()?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    #[test]
    fn parse_pi_compact_command_variants() {
        assert_eq!(
            parse_pi_compact_command("/compact"),
            Some(PiCompactCommand::default())
        );
        assert_eq!(
            parse_pi_compact_command("  /compact  keep tests  "),
            Some(PiCompactCommand {
                custom_instructions: Some("keep tests".to_string()),
            })
        );
        assert_eq!(parse_pi_compact_command("/compactfoo"), None);
        assert_eq!(parse_pi_compact_command("compact"), None);
        assert_eq!(parse_pi_compact_command(""), None);
        assert_eq!(
            parse_pi_compact_command("/compact   "),
            Some(PiCompactCommand::default())
        );
        assert_eq!(pi_compact_slash_command().name, "compact");
        assert_eq!(
            pi_compact_slash_command().description.as_deref(),
            Some("Summarize the conversation and reduce context usage")
        );
        assert_eq!(
            pi_compact_slash_command()
                .input
                .as_ref()
                .map(|i| i.hint.as_str()),
            Some("Optional instructions")
        );
    }

    #[test]
    fn with_pi_builtin_slash_commands_prepends_and_dedupes_compact() {
        let existing = vec![
            ServerProviderSlashCommand {
                name: "compact".to_string(),
                description: Some("old".to_string()),
                input: None,
            },
            ServerProviderSlashCommand {
                name: "hello".to_string(),
                description: Some("Say hello.".to_string()),
                input: None,
            },
        ];
        let out = with_pi_builtin_slash_commands(existing);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0], pi_compact_slash_command());
        assert_eq!(out[1].name, "hello");
    }

    #[test]
    fn maps_current_pi_skill_metadata_to_user_and_project_scopes() {
        let parsed = parse_pi_discovered_commands(&json!({
            "commands": [
                {
                    "name": "skill:global-review",
                    "description": "Review changes.",
                    "source": "skill",
                    "sourceInfo": {
                        "path": "/home/test/.agents/skills/global-review/SKILL.md",
                        "scope": "user"
                    }
                },
                {
                    "name": "skill:project-deploy",
                    "description": "Deploy this project.",
                    "source": "skill",
                    "sourceInfo": {
                        "path": "/workspace/.agents/skills/project-deploy/SKILL.md",
                        "scope": "project"
                    }
                },
                { "name": "hello", "description": "Say hello.", "source": "extension" }
            ]
        }));
        assert_eq!(
            parsed.skills,
            vec![
                ServerProviderSkill {
                    name: "global-review".to_string(),
                    description: Some("Review changes.".to_string()),
                    path: "/home/test/.agents/skills/global-review/SKILL.md".to_string(),
                    scope: Some("user".to_string()),
                    enabled: true,
                    display_name: None,
                    short_description: None,
                    user_invocation_only: None,
                    user_invocable: None,
                },
                ServerProviderSkill {
                    name: "project-deploy".to_string(),
                    description: Some("Deploy this project.".to_string()),
                    path: "/workspace/.agents/skills/project-deploy/SKILL.md".to_string(),
                    scope: Some("project".to_string()),
                    enabled: true,
                    display_name: None,
                    short_description: None,
                    user_invocation_only: None,
                    user_invocable: None,
                },
            ]
        );
        assert_eq!(
            parsed.slash_commands,
            vec![ServerProviderSlashCommand {
                name: "hello".to_string(),
                description: Some("Say hello.".to_string()),
                input: None,
            }]
        );
    }

    #[test]
    fn parse_discovered_skips_invalid_and_normalizes_scopes() {
        let parsed = parse_pi_discovered_commands(&json!({
            "commands": [
                { "name": "  ", "source": "skill" },
                { "name": "skill:", "source": "skill" },
                { "name": " plain ", "description": "  spaced desc  ", "source": "skill", "location": " Workspace " },
                { "name": "skill:legacy", "source": "skill", "location": "global" },
                { "name": "skill:other", "source": "skill", "location": " Custom " },
                { "nope": true }
            ]
        }));
        assert_eq!(parsed.slash_commands.len(), 0);
        assert_eq!(parsed.skills.len(), 3);
        assert_eq!(parsed.skills[0].name, "plain");
        assert_eq!(parsed.skills[0].description.as_deref(), Some("spaced desc"));
        assert_eq!(parsed.skills[0].scope.as_deref(), Some("project"));
        assert_eq!(parsed.skills[0].path, "pi:skill:plain");
        assert_eq!(parsed.skills[1].scope.as_deref(), Some("user"));
        // Unknown scopes are returned verbatim (recordString already trimmed).
        assert_eq!(parsed.skills[2].scope.as_deref(), Some("Custom"));
    }

    #[test]
    fn parse_discovered_empty_and_non_array() {
        assert_eq!(
            parse_pi_discovered_commands(&json!({})),
            PiDiscoveredCommands::default()
        );
        assert_eq!(
            parse_pi_discovered_commands(&json!({ "commands": {} })),
            PiDiscoveredCommands::default()
        );
        assert_eq!(
            parse_pi_discovered_commands(&Value::Null),
            PiDiscoveredCommands::default()
        );
    }

    #[test]
    fn parse_discovered_skill_display_fallbacks() {
        let parsed = parse_pi_discovered_commands(&json!({
            "commands": [
                {
                    "name": "skill:demo",
                    "source": "skill",
                    "sourceInfo": { "scope": "local", "displayName": "From SourceInfo", "shortDescription": "Short SI" },
                    "interface": { "displayName": "From Interface", "shortDescription": "Short IF" },
                    "path": "/fallback/path.md"
                }
            ]
        }));
        assert_eq!(parsed.skills[0].path, "/fallback/path.md");
        assert_eq!(parsed.skills[0].scope.as_deref(), Some("project"));
        assert_eq!(
            parsed.skills[0].display_name.as_deref(),
            Some("From SourceInfo")
        );
        assert_eq!(
            parsed.skills[0].short_description.as_deref(),
            Some("Short SI")
        );
    }
}
