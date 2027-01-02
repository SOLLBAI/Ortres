#![allow(dead_code)]
//! Port of `apps/server/src/provider/Drivers/ClaudeSkills.ts` lines 644–903 (part 3).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use ortres_shared::cli_args::tokenize_cli_args;
use ortres_shared::js_text::{is_js_space, js_trim, locale_compare};
use serde::Serialize;
use serde_json::{Map, Value};

use super::installed_plugins::{
    discover_inline_plugin_skill_roots, discover_plugin_skill_roots, path_string, read_directory,
    resolve, resolve_synced_plugin_bucket,
};
use super::{
    ClaudeSkillRoot, ClaudeSkillScope, SkillFrontmatter, claude_managed_directory,
    claude_settings_paths, parse_skill_frontmatter, read_skill_settings, resolve_path,
};
use crate::lenient_json::parse_lenient_json;
use crate::workspace_paths::expand_home_path;

/// The `HostProcess.HomeDirectory` and `HostProcess.Platform` references.
#[derive(Debug, Clone)]
pub struct SkillHost {
    pub home: String,
    pub platform: String,
}

pub fn resolve_claude_config_dir_path(
    home_path: &str,
    environment: &HashMap<String, String>,
    cwd: Option<&str>,
    home: &str,
) -> String {
    let home_path = js_trim(home_path);
    if !home_path.is_empty() {
        return path_string(&resolve_path(Path::new(&expand_home_path(home_path, home))));
    }
    // Match the spawned CLI: preserve a literal ~ and resolve relative config against workspace cwd.
    let environment_config_dir = environment
        .get("CLAUDE_CONFIG_DIR")
        .map_or("", |dir| js_trim(dir));
    if !environment_config_dir.is_empty() {
        let resolved = match cwd.filter(|cwd| !cwd.is_empty()) {
            Some(cwd) => resolve(cwd, environment_config_dir),
            None => resolve_path(Path::new(environment_config_dir)),
        };
        return path_string(&resolved);
    }
    path_string(&Path::new(home).join(".claude"))
}

/// `SettingsEnv`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SettingsEnv {
    pub anthropic_base_url: Option<String>,
    pub claude_code_entrypoint: Option<String>,
    pub claude_code_plugin_dirs: Option<String>,
    // Unquoted JSON values must not fail the decode and drop ANTHROPIC_BASE_URL with them.
    pub claude_code_enable_gateway_model_discovery: Option<Value>,
    pub claude_code_gateway_model_discovery_timeout_ms: Option<Value>,
}

/// Merges one file's `env` over `settings_env`; `None` when the file does not decode.
fn decode_settings_env(contents: &str, settings_env: &mut SettingsEnv) -> Option<()> {
    let value = parse_lenient_json(contents)?;
    let Some(env) = value.as_object()?.get("env") else {
        return Some(());
    };
    let env = env.as_object()?;
    let text = |name: &str| -> Option<Option<String>> {
        match env.get(name) {
            None => Some(None),
            Some(Value::String(text)) => Some(Some(text.clone())),
            Some(_) => None,
        }
    };
    let base_url = text("ANTHROPIC_BASE_URL")?;
    let entrypoint = text("CLAUDE_CODE_ENTRYPOINT")?;
    let plugin_dirs = text("CLAUDE_CODE_PLUGIN_DIRS")?;
    let merge = |target: &mut Option<String>, value: Option<String>| {
        if value.is_some() {
            *target = value;
        }
    };
    merge(&mut settings_env.anthropic_base_url, base_url);
    merge(&mut settings_env.claude_code_entrypoint, entrypoint);
    merge(&mut settings_env.claude_code_plugin_dirs, plugin_dirs);
    if let Some(value) = env.get("CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY") {
        settings_env.claude_code_enable_gateway_model_discovery = Some(value.clone());
    }
    if let Some(value) = env.get("CLAUDE_CODE_GATEWAY_MODEL_DISCOVERY_TIMEOUT_MS") {
        settings_env.claude_code_gateway_model_discovery_timeout_ms = Some(value.clone());
    }
    Some(())
}

/// The `env` values Ortres reads from Claude's user and managed settings; later files win.
pub fn read_claude_settings_env(
    home_path: &str,
    cwd: Option<&str>,
    environment: &HashMap<String, String>,
    host: &SkillHost,
) -> SettingsEnv {
    let config_dir_path = resolve_claude_config_dir_path(home_path, environment, cwd, &host.home);
    let mut settings_env = SettingsEnv::default();
    for settings_path in
        claude_settings_paths(&config_dir_path, None, &host.platform, environment, None)
    {
        if let Ok(contents) = std::fs::read_to_string(settings_path) {
            decode_settings_env(&contents, &mut settings_env);
        }
    }
    settings_env
}

/// Claude's user settings file as written; undefined when it is missing or not a JSON object.
pub fn read_claude_user_settings(
    home_path: &str,
    cwd: Option<&str>,
    environment: &HashMap<String, String>,
    home: &str,
) -> Option<Map<String, Value>> {
    let config_dir_path = resolve_claude_config_dir_path(home_path, environment, cwd, home);
    let contents =
        std::fs::read_to_string(Path::new(&config_dir_path).join("settings.json")).ok()?;
    match parse_lenient_json(&contents)? {
        Value::Object(settings) => Some(settings),
        _ => None,
    }
}

/// The host of an `ANTHROPIC_BASE_URL` that is not Anthropic's own API.
pub fn custom_claude_api_endpoint_host(base_url: Option<&str>) -> Option<String> {
    let endpoint = reqwest::Url::parse(js_trim(base_url.unwrap_or_default())).ok()?;
    if !matches!(endpoint.scheme(), "http" | "https") {
        return None;
    }
    endpoint
        .host_str()
        .filter(|host| !host.is_empty() && *host != "api.anthropic.com")
        .map(str::to_string)
}

// Claude's --add-dir is repeatable and variadic; parseCliArgs keeps only one value.
pub fn claude_launch_arg_directories(launch_args: Option<&str>) -> Vec<String> {
    let mut directories = Vec::new();
    let mut collecting = false;
    for token in tokenize_cli_args(launch_args) {
        if token == "--" {
            break;
        }
        if token == "--add-dir" {
            collecting = true;
        } else if let Some(directory) = token.strip_prefix("--add-dir=") {
            directories.push(directory.to_string());
            collecting = false;
        } else if token.starts_with('-') {
            collecting = false;
        } else if collecting {
            directories.push(token);
        }
    }
    directories
}

// The Claude CLI takes the next token as this flag's value even when it starts with `--`.
pub const CLAUDE_LAUNCH_ARG_VALUE_FLAGS: [&str; 1] = ["append-system-prompt"];

// Claude's --plugin-dir is repeatable; parseCliArgs keeps only the last one.
pub fn claude_launch_arg_plugin_directories(launch_args: Option<&str>) -> Vec<String> {
    let tokens = tokenize_cli_args(launch_args);
    let mut directories = Vec::new();
    let mut index = 0;
    while index < tokens.len() && tokens[index] != "--" {
        let token = &tokens[index];
        index += 1;
        let Some(flag) = token.strip_prefix("--").filter(|_| !token.contains('=')) else {
            if let Some(directory) = token.strip_prefix("--plugin-dir=") {
                directories.push(directory.to_string());
            }
            continue;
        };
        let Some(next) = tokens.get(index).filter(|next| {
            !next.starts_with("--") || CLAUDE_LAUNCH_ARG_VALUE_FLAGS.contains(&flag)
        }) else {
            continue;
        };
        if token == "--plugin-dir" {
            directories.push(next.clone());
        }
        index += 1;
    }
    directories
}

/// `ServerProviderSkill`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ServerProviderSkill {
    pub name: String,
    pub path: String,
    pub enabled: bool,
    pub scope: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(rename = "userInvocationOnly", skip_serializing_if = "Option::is_none")]
    pub user_invocation_only: Option<bool>,
    #[serde(rename = "userInvocable", skip_serializing_if = "Option::is_none")]
    pub user_invocable: Option<bool>,
}

/// Whether `$name` is a whole mention under `SKILL_MENTION_PATTERN`.
fn is_skill_mention_name(name: &str) -> bool {
    let allowed = name
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b':' | b'_' | b'-'));
    if !allowed
        || !name.starts_with(|c: char| c.is_ascii_alphanumeric())
        || !name.bytes().any(|byte| byte.is_ascii_alphabetic())
    {
        return false;
    }
    // Amounts such as `$5k` or `$1e6` are not mentions.
    if !name.starts_with(|c: char| c.is_ascii_digit()) || name.contains(is_js_space) {
        return true;
    }
    let digits = |text: &str| {
        text.starts_with(|c: char| c.is_ascii_digit())
            && text
                .bytes()
                .all(|byte| byte.is_ascii_digit() || byte == b'_')
    };
    let magnitude = name
        .strip_suffix(['k', 'K', 'm', 'M', 'b', 'B', 't', 'T'])
        .is_some_and(digits);
    let exponent = name
        .split_once(['e', 'E'])
        .is_some_and(|(mantissa, power)| {
            digits(mantissa) && !power.is_empty() && power.bytes().all(|byte| byte.is_ascii_digit())
        });
    !(digits(name) || magnitude || exponent)
}

pub struct ClaudeSkillsConfig<'a> {
    pub home_path: &'a str,
    pub launch_args: Option<&'a str>,
}

/// First name wins: managed skills, then user skills, then project skills.
pub fn discover_claude_skills(
    config: &ClaudeSkillsConfig<'_>,
    cwd: Option<&str>,
    env: &HashMap<String, String>,
    host: &SkillHost,
) -> Vec<ServerProviderSkill> {
    let cwd = cwd.filter(|cwd| !cwd.is_empty());
    let config_dir_path = resolve_claude_config_dir_path(config.home_path, env, cwd, &host.home);
    let settings = read_skill_settings(
        &config_dir_path,
        cwd,
        &host.platform,
        env,
        config.launch_args,
        &host.home,
    );
    let managed_directory = claude_managed_directory(&host.platform, env);
    // Most installs have no synced folder; skip reading `.claude.json` for them.
    let has_synced_plugins = !settings.synced_plugins_hidden
        && Path::new(&config_dir_path)
            .join("plugins")
            .join("synced")
            .exists();
    let synced_bucket = has_synced_plugins
        .then(|| resolve_synced_plugin_bucket(config.home_path, &config_dir_path, env))
        .flatten();
    // Claude applies its settings `env` over the inherited environment.
    let inline_plugin_directories = read_claude_settings_env(config.home_path, cwd, env, host)
        .claude_code_plugin_dirs
        .or_else(|| env.get("CLAUDE_CODE_PLUGIN_DIRS").cloned());
    let inline_plugins = discover_inline_plugin_skill_roots(
        &claude_launch_arg_plugin_directories(config.launch_args),
        inline_plugin_directories.as_deref(),
        cwd,
        &settings.enabled_plugins,
        &settings.managed_plugin_names,
        &host.home,
        &host.platform,
    );

    let skills_root = |base: PathBuf, scope| ClaudeSkillRoot {
        directory: path_string(&base.join(".claude").join("skills")),
        scope,
        prefix: None,
    };
    let mut roots = Vec::new();
    if let Some(managed_directory) = managed_directory {
        roots.push(skills_root(
            PathBuf::from(managed_directory),
            ClaudeSkillScope::User,
        ));
    }
    roots.push(ClaudeSkillRoot {
        directory: path_string(&Path::new(&config_dir_path).join("skills")),
        scope: ClaudeSkillScope::User,
        prefix: None,
    });
    if let Some(cwd) = cwd {
        roots.push(skills_root(PathBuf::from(cwd), ClaudeSkillScope::Project));
    }
    roots.extend(
        claude_launch_arg_directories(config.launch_args)
            .iter()
            .filter(|directory| {
                !directory.is_empty() && (cwd.is_some() || Path::new(directory).is_absolute())
            })
            .map(|directory| {
                skills_root(
                    resolve(cwd.unwrap_or("."), directory),
                    ClaudeSkillScope::Project,
                )
            }),
    );
    roots.extend(inline_plugins.roots);
    roots.extend(discover_plugin_skill_roots(
        &config_dir_path,
        cwd,
        &settings.enabled_plugins,
        &inline_plugins.names,
        synced_bucket.as_deref(),
        env,
        &host.home,
    ));

    let mut skills = Vec::new();
    let mut seen_names = HashSet::new();
    for root in &roots {
        let directory = Path::new(&root.directory);
        let single_skill = root.prefix.is_some() && directory.join("SKILL.md").exists();
        let entries = if single_skill {
            vec![
                directory
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            ]
        } else {
            read_directory(directory)
        };

        for entry in entries {
            let skill_path = if single_skill {
                directory.join("SKILL.md")
            } else {
                directory.join(&entry).join("SKILL.md")
            };
            let Ok(contents) = std::fs::read(&skill_path) else {
                continue;
            };
            let (declared_name, description, invocation_only, invocable) =
                match parse_skill_frontmatter(&String::from_utf8_lossy(&contents)) {
                    SkillFrontmatter::Malformed => continue,
                    SkillFrontmatter::Missing => (None, None, false, None),
                    SkillFrontmatter::Parsed {
                        name,
                        description,
                        user_invocation_only,
                        user_invocable,
                    } => (name, description, user_invocation_only, user_invocable),
                };

            let directory_name = js_trim(&entry);
            if directory_name.is_empty() {
                continue;
            }
            let mut name = directory_name.to_string();
            if let Some(prefix) = root.prefix.as_deref().filter(|prefix| !prefix.is_empty()) {
                // Native folder skills use their folder; only a single SKILL.md uses its name field.
                let declared_name = if single_skill {
                    declared_name.as_deref().unwrap_or_default()
                } else {
                    ""
                };
                let unprefixed_name = declared_name
                    .strip_prefix(prefix)
                    .and_then(|rest| rest.strip_prefix(':'))
                    .unwrap_or(declared_name);
                let chosen = if unprefixed_name.is_empty() {
                    entry.as_str()
                } else {
                    unprefixed_name
                };
                let mut sanitized = String::new();
                for c in chosen.chars() {
                    if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                        sanitized.push(c);
                    } else {
                        sanitized.extend(std::iter::repeat_n('-', c.len_utf16()));
                    }
                }
                name = format!("{prefix}:{sanitized}");
                // Advertise only exact native names the shared composer grammar can invoke.
                if !is_skill_mention_name(&name) {
                    continue;
                }
            }

            if !seen_names.insert(name.clone()) {
                continue;
            }

            let skill_override = match &root.prefix {
                Some(prefix) if !prefix.is_empty() => None,
                _ => settings.skill_overrides.get(&name),
            };
            let user_invocation_only =
                invocation_only || skill_override.is_some_and(|value| value.user_invocation_only);
            skills.push(ServerProviderSkill {
                path: path_string(&skill_path),
                enabled: skill_override.is_none_or(|value| value.enabled),
                scope: match root.scope {
                    ClaudeSkillScope::User => "user",
                    ClaudeSkillScope::Project => "project",
                },
                description: description.filter(|description| !description.is_empty()),
                user_invocation_only: user_invocation_only.then_some(true),
                user_invocable: (invocable == Some(false)).then_some(false),
                name,
            });
        }
    }

    skills.sort_by(|left, right| locale_compare(&left.name, &right.name));
    skills
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn write_skill(directory: &Path, name: &str, contents: &str) {
        let skill = directory.join(name);
        std::fs::create_dir_all(&skill).expect("mkdir");
        std::fs::write(skill.join("SKILL.md"), contents).expect("write");
    }

    #[test]
    fn parses_launch_arguments_and_endpoints() {
        assert_eq!(
            claude_launch_arg_directories(Some("--add-dir a b --add-dir=c --x y -- --add-dir d")),
            ["a", "b", "c"]
        );
        assert_eq!(
            claude_launch_arg_plugin_directories(Some(
                "--plugin-dir a --plugin-dir=b --append-system-prompt --plugin-dir -- --plugin-dir c"
            )),
            ["a", "b"]
        );
        assert_eq!(
            custom_claude_api_endpoint_host(Some(" https://proxy.example.com/v1 ")).as_deref(),
            Some("proxy.example.com")
        );
        assert_eq!(
            custom_claude_api_endpoint_host(Some("https://api.anthropic.com")),
            None
        );
        assert_eq!(custom_claude_api_endpoint_host(None), None);
        assert!(is_skill_mention_name("tool:review"));
        assert!(!is_skill_mention_name("5k"));
    }

    #[test]
    fn discovers_user_and_project_skills_with_frontmatter_metadata() {
        let temp = tempfile::tempdir().expect("tempdir");
        let home = temp.path().join("home");
        let cwd = temp.path().join("workspace");
        write_skill(
            &home.join(".claude").join("skills"),
            "review",
            "---\nname: review\ndescription: Review code\n---\n",
        );
        write_skill(
            &cwd.join(".claude").join("skills"),
            "deploy",
            "---\nname: deploy\ndisable-model-invocation: true\n---\n",
        );
        let host = SkillHost {
            home: path_string(&home),
            platform: ortres_shared::host_process::platform().to_string(),
        };
        let skills = discover_claude_skills(
            &ClaudeSkillsConfig {
                home_path: "",
                launch_args: None,
            },
            Some(&path_string(&cwd)),
            &HashMap::new(),
            &host,
        );
        let names: Vec<&str> = skills.iter().map(|skill| skill.name.as_str()).collect();
        assert_eq!(names, ["deploy", "review"]);
        assert_eq!(skills[0].scope, "project");
        assert_eq!(skills[0].user_invocation_only, Some(true));
        assert_eq!(skills[1].scope, "user");
        assert_eq!(skills[1].description.as_deref(), Some("Review code"));
    }
}
