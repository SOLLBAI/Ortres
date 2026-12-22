#![allow(dead_code)]
//! Port of `packages/provider-grok/src/server/skills.ts`.

use std::collections::HashMap;
use std::time::Duration;

use ortres_shared::js_text::{is_js_space, js_trim, locale_compare};
use serde_json::Value;

use crate::provider_cursor::server_skills::skill_mentions;
use crate::provider_grok::server_probe_environment::grok_probe_environment;
use crate::server_commands::ServerProviderSkill;
use crate::server_status::{SpawnAndCollectFn, resolve_provider_probe_timeout_ms};

pub const GROK_SKILLS_PROBE_TIMEOUT_MS: u64 = 4_000;

/// The mention `leadingGrokSkillMention` found, and the text after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeadingGrokSkillMention {
    pub name: String,
    pub rest: String,
}

/// A message opening with a mention, such as `deploy` and ` ship it` for `$deploy ship it`.
/// The composer's chip rule, anchored to the message start, so `$25` never names a skill.
pub fn leading_grok_skill_mention(text: &str) -> Option<LeadingGrokSkillMention> {
    let start = text.find(|character| !is_js_space(character))?;
    let (_, end, name) = skill_mentions(text)
        .into_iter()
        .next()
        .filter(|(sign, _, _)| *sign == start)?;
    Some(LeadingGrokSkillMention {
        name,
        rest: text.get(end..)?.to_owned(),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrokSkillsProbeStage {
    Spawn,
    Timeout,
    Exit,
    Decode,
}

impl GrokSkillsProbeStage {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Spawn => "spawn",
            Self::Timeout => "timeout",
            Self::Exit => "exit",
            Self::Decode => "decode",
        }
    }
}

/// `GrokSkillsProbeError`.
#[derive(Debug, Clone, PartialEq)]
pub struct GrokSkillsProbeError {
    pub stage: GrokSkillsProbeStage,
    pub cwd: Option<String>,
    pub exit_code: Option<i64>,
    pub cause: Option<String>,
}

impl std::fmt::Display for GrokSkillsProbeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "`grok inspect --json` failed during {}",
            self.stage.as_str()
        )?;
        if let Some(cwd) = &self.cwd {
            write!(formatter, " for '{cwd}'")?;
        }
        if let Some(exit_code) = self.exit_code {
            write!(formatter, " with exit code {exit_code}")?;
        }
        formatter.write_str(".")
    }
}

impl std::error::Error for GrokSkillsProbeError {}

fn trimmed(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_str)
        .map(js_trim)
        .unwrap_or("")
        .to_owned()
}

fn decode_grok_inspect_skills(stdout: &str) -> Option<Vec<ServerProviderSkill>> {
    let parsed: Value = serde_json::from_str(stdout).ok()?;
    let entries = parsed.get("skills")?.as_array()?;
    let mut skills: Vec<ServerProviderSkill> = Vec::new();
    for entry in entries {
        let name = trimmed(entry.get("name"));
        let source = entry.get("source");
        let path = trimmed(source.and_then(|source| source.get("path")));
        if name.is_empty() || path.is_empty() {
            continue;
        }
        let optional = |text: String| (!text.is_empty()).then_some(text);
        let skill = ServerProviderSkill {
            name,
            path,
            enabled: entry.get("userInvocable") != Some(&Value::Bool(false)),
            scope: optional(trimmed(source.and_then(|source| source.get("type")))),
            description: optional(trimmed(entry.get("description"))),
            display_name: None,
            short_description: None,
            user_invocation_only: None,
            user_invocable: None,
        };
        match skills.iter_mut().find(|known| known.name == skill.name) {
            Some(known) => *known = skill,
            None => skills.push(skill),
        }
    }
    skills.sort_by(|left, right| locale_compare(&left.name, &right.name));
    Some(skills)
}

/// `discoverGrokSkills`; `spawn_and_collect` resolves the command for the platform and runs it.
pub async fn discover_grok_skills(
    spawn_and_collect: &SpawnAndCollectFn,
    binary_path: &str,
    environment: &HashMap<String, String>,
    cwd: Option<&str>,
) -> Result<Vec<ServerProviderSkill>, GrokSkillsProbeError> {
    let command = if binary_path.is_empty() {
        "grok"
    } else {
        binary_path
    };
    let cwd = cwd.filter(|cwd| !cwd.is_empty()).map(str::to_owned);
    let error = |stage, exit_code, cause| GrokSkillsProbeError {
        stage,
        cwd: cwd.clone(),
        exit_code,
        cause,
    };
    let timeout_ms =
        resolve_provider_probe_timeout_ms("grok", GROK_SKILLS_PROBE_TIMEOUT_MS, environment);
    let output = tokio::time::timeout(
        Duration::from_millis(timeout_ms),
        spawn_and_collect(
            command.to_owned(),
            vec!["inspect".to_owned(), "--json".to_owned()],
            grok_probe_environment(environment),
            cwd.clone(),
        ),
    )
    .await
    .map_err(|_| error(GrokSkillsProbeStage::Timeout, None, None))?
    .map_err(|cause| error(GrokSkillsProbeStage::Spawn, None, Some(cause)))?;
    if output.code != 0 {
        return Err(error(GrokSkillsProbeStage::Exit, Some(output.code), None));
    }
    decode_grok_inspect_skills(&output.stdout)
        .ok_or_else(|| error(GrokSkillsProbeStage::Decode, None, None))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::server_status::CommandResult;
    use pretty_assertions::assert_eq;
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    type Spawns = Arc<Mutex<Vec<(String, Vec<String>, HashMap<String, String>, Option<String>)>>>;

    fn make_inspect_spawner(stdout: &str, code: i64) -> (SpawnAndCollectFn, Spawns) {
        let spawns: Spawns = Arc::default();
        let recorded = Arc::clone(&spawns);
        let stdout = stdout.to_owned();
        let spawner: SpawnAndCollectFn = Arc::new(move |command, args, env, cwd| {
            recorded.lock().unwrap().push((command, args, env, cwd));
            let result = CommandResult {
                stdout: stdout.clone(),
                stderr: String::new(),
                code,
            };
            Box::pin(async move { Ok(result) })
        });
        (spawner, spawns)
    }

    fn payload(skills: Value) -> String {
        json!({ "skills": skills }).to_string()
    }

    async fn discover(
        stdout: &str,
        code: i64,
    ) -> Result<Vec<ServerProviderSkill>, GrokSkillsProbeError> {
        let (spawner, _) = make_inspect_spawner(stdout, code);
        discover_grok_skills(&spawner, "grok", &HashMap::new(), None).await
    }

    #[tokio::test]
    async fn maps_inspect_entries_onto_provider_skills_sorted_by_name() {
        let deploy = "/home/dev/.grok/installed-plugins/pkg/plug/skills/deploy/SKILL.md";
        let docs = "/home/dev/.grok/skills/writing-docs/SKILL.md";
        let skills = discover(
            &payload(json!([
                {
                    "name": "writing-docs",
                    "description": "Write user docs.",
                    "source": { "type": "user", "path": docs },
                    "userInvocable": true,
                },
                {
                    "name": "deploy",
                    "description": "Deploy the app.",
                    "source": { "type": "plugin", "path": deploy },
                    "userInvocable": true,
                },
            ])),
            0,
        )
        .await
        .unwrap();
        assert_eq!(
            serde_json::to_value(skills).unwrap(),
            json!([
                { "name": "deploy", "description": "Deploy the app.", "path": deploy, "scope": "plugin", "enabled": true },
                { "name": "writing-docs", "description": "Write user docs.", "path": docs, "scope": "user", "enabled": true },
            ])
        );
    }

    #[tokio::test]
    async fn disables_skills_the_cli_marks_as_not_user_invocable() {
        let path = "/opt/grok/bundled/skills/internal-helper/SKILL.md";
        let skills = discover(
            &payload(json!([{
                "name": "internal-helper",
                "source": { "type": "bundled", "path": path },
                "userInvocable": false,
            }])),
            0,
        )
        .await
        .unwrap();
        assert_eq!(
            serde_json::to_value(skills).unwrap(),
            json!([{ "name": "internal-helper", "path": path, "scope": "bundled", "enabled": false }])
        );
    }

    #[tokio::test]
    async fn skips_entries_without_a_name_or_a_filesystem_path() {
        let skills = discover(
            &payload(json!([
                { "name": "  ", "source": { "type": "user", "path": "/tmp/skills/a/SKILL.md" } },
                { "name": "no-path", "source": { "type": "user" } },
                { "name": "no-source" },
                "not-an-object",
                { "name": "kept", "source": { "type": "project", "path": "/repo/.grok/skills/kept/SKILL.md" } },
            ])),
            0,
        )
        .await
        .unwrap();
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].name, "kept");
    }

    #[tokio::test]
    async fn rejects_malformed_or_unexpected_output_as_a_decode_failure() {
        for stdout in ["not json", "null", r#"{"skills":"nope"}"#, "{}"] {
            let error = discover(stdout, 0).await.unwrap_err();
            assert_eq!(error.stage, GrokSkillsProbeStage::Decode);
            assert_eq!(
                error.to_string(),
                "`grok inspect --json` failed during decode."
            );
        }
    }

    #[tokio::test]
    async fn spawns_in_the_configured_cwd_and_rejects_a_failed_probe() {
        let stdout = payload(json!([{
            "name": "kept",
            "source": { "type": "project", "path": "/workspaces/demo/.grok/skills/kept/SKILL.md" },
        }]));
        let (spawner, spawns) = make_inspect_spawner(&stdout, 0);
        let skills =
            discover_grok_skills(&spawner, "grok", &HashMap::new(), Some("/workspaces/demo"))
                .await
                .unwrap();
        assert_eq!(skills[0].name, "kept");
        let recorded = spawns.lock().unwrap().clone();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].1, ["inspect", "--json"]);
        assert_eq!(recorded[0].3.as_deref(), Some("/workspaces/demo"));

        let (spawner, _) = make_inspect_spawner(&stdout, 1);
        let failed = discover_grok_skills(&spawner, "", &HashMap::new(), Some("/workspaces/demo"))
            .await
            .unwrap_err();
        assert_eq!(
            failed.to_string(),
            "`grok inspect --json` failed during exit for '/workspaces/demo' with exit code 1."
        );
    }

    #[tokio::test]
    async fn disables_groks_updater_for_the_probe_without_touching_the_callers_env() {
        let environment = HashMap::from([
            ("GROK_DISABLE_AUTOUPDATER".to_owned(), "0".to_owned()),
            ("GROK_HOME".to_owned(), "/home/dev/.grok".to_owned()),
        ]);
        let (spawner, spawns) = make_inspect_spawner(&payload(json!([])), 0);
        discover_grok_skills(&spawner, "grok", &environment, Some("/workspaces/demo"))
            .await
            .unwrap();
        assert_eq!(
            spawns.lock().unwrap()[0].2,
            HashMap::from([
                ("GROK_DISABLE_AUTOUPDATER".to_owned(), "1".to_owned()),
                ("GROK_HOME".to_owned(), "/home/dev/.grok".to_owned()),
                ("MISE_OFFLINE".to_owned(), "1".to_owned()),
            ])
        );
        assert_eq!(environment["GROK_DISABLE_AUTOUPDATER"], "0");
    }

    #[test]
    fn reads_leading_skill_mentions() {
        let mention = |name: &str, rest: &str| {
            Some(LeadingGrokSkillMention {
                name: name.to_owned(),
                rest: rest.to_owned(),
            })
        };
        assert_eq!(
            leading_grok_skill_mention("  €deploy\nship it"),
            mention("deploy", "\nship it")
        );
        assert_eq!(leading_grok_skill_mention("$deploy"), mention("deploy", ""));
        assert_eq!(leading_grok_skill_mention("$25 off"), None);
        assert_eq!(leading_grok_skill_mention("$deploy, then ship"), None);
        assert_eq!(leading_grok_skill_mention("run $deploy"), None);
    }
}
