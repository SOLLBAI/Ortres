#![allow(dead_code)]
//! Port of apps/server/src/agentAssets/AgentAssetsScanner.ts scan declarations:
//! AgentAssetsScanInput, AgentAssetsProjectRoot, AgentAssetOrigin, AgentAssetSkill,
//! AgentAssetMcpServer, AgentAssetsResult, dataDirectoryOf, scanAgentAssets.

pub mod harness_config;
pub mod is_offered_skill_directory;
pub mod layer;
pub use ortres_provider::provider_core::server_mcp_scope as marketplace_mcp_scope;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use ortres_paths::normalize_project_path_for_comparison;
use ortres_shared::host_process;
use ortres_shared::js_text::{js_trim, locale_compare};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::skill_library::{
    SKILL_FILE_NAME, is_path_inside, library_skills_directory, parse_skill_frontmatter,
};

const MAX_NAME_LENGTH: usize = 200;
const LIBRARY_SOURCE: &str = "Ortres library";
const MCP_FILE_NAME: &str = "mcp.json";
const MCP_GROUPS: [&str; 3] = ["mcpServers", "mcp", "servers"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentAssetsProjectRoot {
    pub path: String,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AgentAssetOrigin {
    Library,
    Project,
    Harness,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentAssetSkill {
    pub name: String,
    pub slug: String,
    pub description: Option<String>,
    pub directory: String,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<AgentAssetOrigin>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentAssetMcpServer {
    pub name: String,
    pub source: String,
    pub path: String,
    pub transport: Option<String>,
    pub command: Option<String>,
    pub url: Option<String>,
    pub disabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<AgentAssetOrigin>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentAssetsScanInput {
    pub home_directory: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_roots: Option<Vec<AgentAssetsProjectRoot>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_directory: Option<String>,
    pub now: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentAssetsResult {
    pub skills: Vec<AgentAssetSkill>,
    pub mcp_servers: Vec<AgentAssetMcpServer>,
    pub library_path: String,
    pub scanned_at: String,
    pub scanned_paths: Vec<String>,
}

fn path_to_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn bounded(value: &str) -> String {
    let trimmed = js_trim(value);
    let units: Vec<u16> = trimmed.encode_utf16().take(MAX_NAME_LENGTH).collect();
    String::from_utf16_lossy(&units)
}

pub fn data_directory_of(input: &AgentAssetsScanInput) -> String {
    let environment = host_process::environment();
    data_directory_of_with_env(input, &environment)
}

fn data_directory_of_with_env(
    input: &AgentAssetsScanInput,
    environment: &[(String, Option<String>)],
) -> String {
    if let Some(configured) = input
        .data_directory
        .as_deref()
        .map(js_trim)
        .filter(|value| !value.is_empty())
    {
        return configured.to_string();
    }
    if let Some(from_env) = environment_value(environment, "ORTRES_HOME")
        .map(js_trim)
        .filter(|value| !value.is_empty())
    {
        return from_env.to_string();
    }
    if let Some(legacy_home) = environment_value(environment, "ORTRES_LEGACY_HOME")
        .map(js_trim)
        .filter(|value| !value.is_empty())
    {
        return legacy_home.to_string();
    }
    path_to_string(&Path::new(&input.home_directory).join(".ortres"))
}

fn environment_value<'a>(
    environment: &'a [(String, Option<String>)],
    key: &str,
) -> Option<&'a str> {
    environment
        .iter()
        .find(|(name, _)| {
            if cfg!(windows) {
                name.eq_ignore_ascii_case(key)
            } else {
                name == key
            }
        })
        .and_then(|(_, value)| value.as_deref())
}

async fn read_file_or_null(path: &Path) -> Option<String> {
    let bytes = tokio::fs::read(path).await.ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

async fn exists(path: &Path) -> bool {
    tokio::fs::metadata(path).await.is_ok()
}

/// JSON with the comments and trailing commas JSONC and harness configs allow.
fn parse_json_or_jsonc(contents: &str) -> Option<Value> {
    static STRIPPERS: LazyLock<Option<(Regex, Regex, Regex)>> = LazyLock::new(|| {
        let block = Regex::new(r"(?s)/\*.*?\*/").ok()?;
        let line = Regex::new(r"(?m)(^|[^:])//.*$").ok()?;
        let trailing = Regex::new(r",\s*([}\]])").ok()?;
        Some((block, line, trailing))
    });
    let (block, line, trailing) = STRIPPERS.as_ref()?;
    let stripped = block.replace_all(contents, "");
    let stripped = line.replace_all(&stripped, "$1");
    let stripped = trailing.replace_all(&stripped, "$1");
    let parsed: Value = serde_json::from_str(&stripped).ok()?;
    (!parsed.is_null()).then_some(parsed)
}

/// Skills a harness keeps for itself. The library links into the global folders.
fn harness_skill_directories(home_directory: &str) -> Vec<(&'static str, PathBuf)> {
    let home = Path::new(home_directory);
    vec![
        (
            "Kilo Code",
            home.join(".config").join("kilo").join("skills"),
        ),
        ("Agent skills", home.join(".agents").join("skills")),
        ("Claude Code", home.join(".claude").join("skills")),
        (
            "OpenCode",
            home.join(".config").join("opencode").join("skills"),
        ),
    ]
}

/// MCP servers declared directly in a harness's own configuration file.
fn harness_mcp_files(home_directory: &str) -> Vec<(&'static str, PathBuf)> {
    let home = Path::new(home_directory);
    vec![
        (
            "Kilo Code",
            home.join(".config").join("kilo").join("kilo.jsonc"),
        ),
        ("Claude Code", home.join(".claude.json")),
        (
            "OpenCode",
            home.join(".config").join("opencode").join("opencode.json"),
        ),
        ("Codex", home.join(".codex").join("config.toml")),
        ("Cursor", home.join(".cursor").join("mcp.json")),
    ]
}

async fn scan_skill_directory(
    root: &Path,
    source: &str,
    origin: AgentAssetOrigin,
) -> Vec<AgentAssetSkill> {
    let Ok(mut entries) = tokio::fs::read_dir(root).await else {
        return Vec::new();
    };
    let mut skills = Vec::new();
    while let Ok(Some(entry)) = entries.next_entry().await {
        // The CLI links skill folders into harnesses, so a library folder may be a junction.
        let Ok(file_type) = entry.file_type().await else {
            continue;
        };
        if !file_type.is_dir() && !file_type.is_symlink() {
            continue;
        }
        let directory = root.join(entry.file_name());
        let Some(contents) = read_file_or_null(&directory.join(SKILL_FILE_NAME)).await else {
            continue;
        };
        let frontmatter = parse_skill_frontmatter(&contents);
        let folder_name = entry.file_name().to_string_lossy().into_owned();
        let raw_name = frontmatter.name.as_deref().unwrap_or(&folder_name);
        let bounded_name = bounded(raw_name);
        let name = if bounded_name.is_empty() {
            folder_name.clone()
        } else {
            bounded_name
        };
        let bounded_slug = bounded(&folder_name);
        let slug = if bounded_slug.is_empty() {
            folder_name
        } else {
            bounded_slug
        };
        let description = frontmatter
            .description
            .as_deref()
            .filter(|description| !js_trim(description).is_empty())
            .map(bounded);
        skills.push(AgentAssetSkill {
            name,
            slug,
            description,
            directory: path_to_string(&directory),
            source: source.to_string(),
            origin: Some(origin.clone()),
        });
    }
    skills.sort_by(|left, right| locale_compare(&left.name, &right.name));
    skills
}

fn string_value(value: &Value) -> Option<String> {
    match value {
        Value::String(text) if !js_trim(text).is_empty() => Some(bounded(text)),
        _ => None,
    }
}

fn non_empty_string_field(entry: Option<&Map<String, Value>>, key: &str) -> Option<String> {
    entry
        .and_then(|record| record.get(key))
        .and_then(string_value)
}

fn js_number_string(number: &serde_json::Number) -> String {
    if let Some(value) = number.as_i64() {
        return value.to_string();
    }
    if let Some(value) = number.as_u64() {
        return value.to_string();
    }
    if let Some(value) = number.as_f64() {
        if value == 0.0 {
            return "0".to_string();
        }
        if value.fract() == 0.0 && value.abs() < 1e21 {
            return format!("{value:.0}");
        }
    }
    number.to_string()
}

fn js_string(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(true) => "true".to_string(),
        Value::Bool(false) => "false".to_string(),
        Value::Number(number) => js_number_string(number),
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| {
                if item.is_null() {
                    String::new()
                } else {
                    js_string(item)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

fn join_command_array(items: &[Value]) -> String {
    items.iter().map(js_string).collect::<Vec<_>>().join(" ")
}

fn read_mcp_entries(value: &Value, seen: &mut HashSet<String>) -> Vec<AgentAssetMcpServer> {
    let Some(entries) = value.as_object() else {
        return Vec::new();
    };
    let mut servers = Vec::new();
    for (raw_name, raw_entry) in entries {
        let name = bounded(raw_name);
        if name.is_empty() {
            continue;
        }
        let key = name.to_lowercase();
        if seen.contains(&key) {
            continue;
        }
        let entry = raw_entry.as_object();
        seen.insert(key);
        let command_value = entry.and_then(|record| record.get("command"));
        let command = match command_value {
            Some(Value::Array(items)) => Some(join_command_array(items)),
            Some(value) => string_value(value),
            None => None,
        };
        servers.push(AgentAssetMcpServer {
            name,
            command,
            url: non_empty_string_field(entry, "url")
                .or_else(|| non_empty_string_field(entry, "serverUrl"))
                .or_else(|| non_empty_string_field(entry, "endpoint")),
            transport: non_empty_string_field(entry, "type")
                .or_else(|| non_empty_string_field(entry, "transport")),
            disabled: entry
                .and_then(|record| record.get("disabled"))
                .and_then(Value::as_bool)
                .unwrap_or(false),
            source: LIBRARY_SOURCE.to_string(),
            origin: Some(AgentAssetOrigin::Library),
            path: String::new(),
        });
    }
    servers
}

fn read_mcp_servers_from_value(parsed: &Value) -> Vec<AgentAssetMcpServer> {
    let Some(record) = parsed.as_object() else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut servers = Vec::new();
    for group in MCP_GROUPS {
        if let Some(value) = record.get(group) {
            servers.extend(read_mcp_entries(value, &mut seen));
        }
    }
    servers.sort_by(|left, right| locale_compare(&left.name, &right.name));
    servers
}

fn read_library_mcp_servers(contents: &str) -> Vec<AgentAssetMcpServer> {
    let Ok(parsed) = serde_json::from_str::<Value>(contents) else {
        return Vec::new();
    };
    read_mcp_servers_from_value(&parsed)
}

/// Where a project keeps skills. What is listed from here can also be added to the library.
fn project_skill_directories(root: &str) -> [PathBuf; 2] {
    [".agents", ".claude"].map(|folder| Path::new(root).join(folder).join("skills"))
}

/// Project skills live in `<project>/.agents/skills` and `<project>/.claude/skills`; MCP servers in `<project>/.mcp.json`.
async fn scan_project_assets(
    root: &AgentAssetsProjectRoot,
    scanned_paths: &mut Vec<String>,
) -> (Vec<AgentAssetSkill>, Vec<AgentAssetMcpServer>) {
    let title = &root.title;
    let bounded_source = bounded(&format!("Project · {title}"));
    let source = if bounded_source.is_empty() {
        "Project".to_string()
    } else {
        bounded_source
    };
    let mut skills = Vec::new();
    let mut seen = HashSet::new();
    for skills_directory in project_skill_directories(&root.path) {
        let found =
            scan_skill_directory(&skills_directory, &source, AgentAssetOrigin::Project).await;
        let found_any = !found.is_empty();
        for skill in found {
            let (slug, name) = (&skill.slug, &skill.name);
            let key = format!("{slug}:{name}").to_lowercase();
            if seen.contains(&key) {
                continue;
            }
            seen.insert(key);
            skills.push(skill);
        }
        if found_any {
            scanned_paths.push(path_to_string(&skills_directory));
        }
    }
    let mcp_path = Path::new(&root.path).join(".mcp.json");
    let mcp_servers = match read_file_or_null(&mcp_path).await {
        None => Vec::new(),
        Some(contents) => {
            let mcp_path_string = path_to_string(&mcp_path);
            read_library_mcp_servers(&contents)
                .into_iter()
                .map(|mut server| {
                    server.source = source.clone();
                    server.origin = Some(AgentAssetOrigin::Project);
                    server.path = mcp_path_string.clone();
                    server
                })
                .collect()
        }
    };
    if !mcp_servers.is_empty() {
        scanned_paths.push(path_to_string(&mcp_path));
    }
    (skills, mcp_servers)
}

fn resolve_for_comparison(value: &str) -> String {
    let resolved = std::path::absolute(value).unwrap_or_else(|_| PathBuf::from(value));
    normalize_project_path_for_comparison(&path_to_string(&resolved)).to_lowercase()
}

pub async fn scan_agent_assets(input: AgentAssetsScanInput) -> AgentAssetsResult {
    let data_directory = data_directory_of(&input);
    let skills_directory_path = library_skills_directory(&data_directory);
    let skills_directory = path_to_string(&skills_directory_path);
    let mut scanned_paths = Vec::new();
    let mut skills = scan_skill_directory(
        &skills_directory_path,
        LIBRARY_SOURCE,
        AgentAssetOrigin::Library,
    )
    .await;
    if !skills.is_empty() {
        scanned_paths.push(skills_directory);
    }

    let mcp_path = Path::new(&data_directory)
        .join("library")
        .join(MCP_FILE_NAME);
    let mut mcp_servers = Vec::new();
    if let Some(contents) = read_file_or_null(&mcp_path).await {
        let mcp_path_string = path_to_string(&mcp_path);
        let servers: Vec<_> = read_library_mcp_servers(&contents)
            .into_iter()
            .map(|mut server| {
                server.path = mcp_path_string.clone();
                server
            })
            .collect();
        if !servers.is_empty() {
            mcp_servers.extend(servers);
            scanned_paths.push(mcp_path_string);
        }
    }

    let mut seen_projects = HashSet::new();
    for root in input.project_roots.as_deref().unwrap_or_default() {
        let key = resolve_for_comparison(&root.path);
        if seen_projects.contains(&key) {
            continue;
        }
        seen_projects.insert(key);
        let (project_skills, project_mcp_servers) =
            scan_project_assets(root, &mut scanned_paths).await;
        skills.extend(project_skills);
        mcp_servers.extend(project_mcp_servers);
    }

    // Assets configured directly in a harness are shown too, marked by harness, so they can be
    // moved into the shared library. Links the library owns are skipped here.
    let library_real = tokio::fs::canonicalize(&skills_directory_path).await.ok();
    for (name, directory) in harness_skill_directories(&input.home_directory) {
        for skill in scan_skill_directory(&directory, name, AgentAssetOrigin::Harness).await {
            let real = tokio::fs::canonicalize(&skill.directory).await.ok();
            let owned_by_library = match (&library_real, real) {
                (Some(library), Some(real)) => {
                    let library_string = path_to_string(library);
                    let real_string = path_to_string(&real);
                    real.as_path() == library.as_path()
                        || is_path_inside(&library_string, &real_string)
                }
                _ => false,
            };
            if owned_by_library {
                continue;
            }
            skills.push(skill);
        }
        if exists(&directory).await {
            scanned_paths.push(path_to_string(&directory));
        }
    }
    for (name, path) in harness_mcp_files(&input.home_directory) {
        let Some(contents) = read_file_or_null(&path).await else {
            continue;
        };
        let parsed = if name == "Codex" {
            harness_config::codex_servers(&contents)
        } else if let Some(parsed) = parse_json_or_jsonc(&contents) {
            parsed
        } else {
            continue;
        };
        let is_off = |server: &str| {
            MCP_GROUPS
                .iter()
                .filter_map(|group| parsed[*group].as_object())
                .flatten()
                .find(|(key, _)| bounded(key) == server)
                .is_some_and(|(_, entry)| entry["enabled"] == false)
        };
        let path_string = path_to_string(&path);
        let servers: Vec<_> = read_mcp_servers_from_value(&parsed)
            .into_iter()
            .map(|mut server| {
                server.disabled |= is_off(&server.name);
                server.source = name.to_string();
                server.origin = Some(AgentAssetOrigin::Harness);
                server.path = path_string.clone();
                server
            })
            .collect();
        if !servers.is_empty() {
            mcp_servers.extend(servers);
            scanned_paths.push(path_string);
        }
    }

    AgentAssetsResult {
        skills,
        mcp_servers,
        library_path: path_to_string(&Path::new(&data_directory).join("library")),
        scanned_at: input.now,
        scanned_paths,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::fs;

    use pretty_assertions::assert_eq;

    use super::*;

    fn write_file(path: &Path, contents: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
    }

    fn write_skill(library: &Path, folder: &str, name: &str, description: Option<&str>) {
        let skill_directory = library.join("skills").join(folder);
        let mut contents = format!("---\nname: {name}");
        if let Some(description) = description {
            contents.push_str(&format!("\ndescription: {description}"));
        }
        contents.push_str("\n---\n");
        write_file(&skill_directory.join("SKILL.md"), &contents);
    }

    fn input(home: &Path, data_directory: Option<&Path>) -> AgentAssetsScanInput {
        AgentAssetsScanInput {
            home_directory: path_to_string(home),
            project_roots: None,
            data_directory: data_directory.map(path_to_string),
            now: "2026-01-01T00:00:00.000Z".to_string(),
        }
    }

    #[tokio::test]
    async fn lists_the_app_library_and_skills_configured_in_a_harness() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let data_directory = home.join(".t3");
        let library = data_directory.join("library");
        write_skill(&library, "alpha", "Alpha", Some("First skill"));
        write_skill(&library, "beta", "Beta", None);
        // Skills installed in a harness are listed too, marked by that harness.
        write_skill(&home.join(".claude"), "other", "Other", None);

        let result = scan_agent_assets(input(home, Some(&data_directory))).await;

        let listed: Vec<_> = result
            .skills
            .iter()
            .map(|skill| (skill.slug.clone(), skill.name.clone(), skill.origin.clone()))
            .collect();
        assert_eq!(
            listed,
            vec![
                (
                    "alpha".to_string(),
                    "Alpha".to_string(),
                    Some(AgentAssetOrigin::Library)
                ),
                (
                    "beta".to_string(),
                    "Beta".to_string(),
                    Some(AgentAssetOrigin::Library)
                ),
                (
                    "other".to_string(),
                    "Other".to_string(),
                    Some(AgentAssetOrigin::Harness)
                ),
            ]
        );
        let other = result
            .skills
            .iter()
            .find(|skill| skill.slug == "other")
            .unwrap();
        assert_eq!(other.source, "Claude Code");
        let alpha = result
            .skills
            .iter()
            .find(|skill| skill.slug == "alpha")
            .unwrap();
        assert_eq!(alpha.description.as_deref(), Some("First skill"));
        let beta = result
            .skills
            .iter()
            .find(|skill| skill.slug == "beta")
            .unwrap();
        assert_eq!(beta.description, None);
        assert_eq!(
            result.scanned_paths,
            vec![
                path_to_string(&library.join("skills")),
                path_to_string(&home.join(".claude").join("skills")),
            ]
        );
        assert_eq!(result.scanned_at, "2026-01-01T00:00:00.000Z");
    }

    #[tokio::test]
    async fn reads_mcp_servers_from_the_app_library_and_harness_configs() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let data_directory = home.join(".t3");
        let mcp_path = data_directory.join("library").join("mcp.json");
        write_file(
            &mcp_path,
            &serde_json::json!({
                "mcpServers": {
                    "search": { "url": "https://search.example/mcp" },
                    "offline": { "command": "node", "disabled": true }
                }
            })
            .to_string(),
        );
        // MCP servers from a harness config are listed too, marked by that harness.
        write_file(
            &home.join(".claude.json"),
            &serde_json::json!({ "mcpServers": { "outside": { "command": "npx outside" } } })
                .to_string(),
        );

        let result = scan_agent_assets(input(home, Some(&data_directory))).await;

        let listed: Vec<_> = result
            .mcp_servers
            .iter()
            .map(|server| (server.name.clone(), server.origin.clone()))
            .collect();
        assert_eq!(
            listed,
            vec![
                ("offline".to_string(), Some(AgentAssetOrigin::Library)),
                ("search".to_string(), Some(AgentAssetOrigin::Library)),
                ("outside".to_string(), Some(AgentAssetOrigin::Harness)),
            ]
        );
        let outside = result
            .mcp_servers
            .iter()
            .find(|server| server.name == "outside")
            .unwrap();
        assert_eq!(outside.path, path_to_string(&home.join(".claude.json")));
        let search = result
            .mcp_servers
            .iter()
            .find(|server| server.name == "search")
            .unwrap();
        assert_eq!(search.url.as_deref(), Some("https://search.example/mcp"));
        let offline = result
            .mcp_servers
            .iter()
            .find(|server| server.name == "offline")
            .unwrap();
        assert!(offline.disabled);
    }

    #[tokio::test]
    async fn returns_empty_lists_when_the_library_has_nothing_installed() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let data_directory = home.join(".t3");

        let result = scan_agent_assets(input(home, Some(&data_directory))).await;

        assert_eq!(result.skills, Vec::new());
        assert_eq!(result.mcp_servers, Vec::new());
        assert_eq!(result.scanned_paths, Vec::<String>::new());
    }

    #[test]
    fn treats_an_empty_ortres_home_as_unset() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let scan_input = input(home, None);
        let environment = vec![("ORTRES_HOME".to_string(), Some(String::new()))];

        assert_eq!(
            data_directory_of_with_env(&scan_input, &environment),
            path_to_string(&home.join(".ortres"))
        );
    }

    #[test]
    fn uses_an_injected_data_directory_over_the_environment() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let server_base = temp.path().join("server-base");
        let scan_input = input(&home, Some(&server_base));
        let environment = vec![(
            "ORTRES_HOME".to_string(),
            Some(path_to_string(&temp.path().join("t3-env-home"))),
        )];

        assert_eq!(
            data_directory_of_with_env(&scan_input, &environment),
            path_to_string(&server_base)
        );
    }

    #[tokio::test]
    async fn lists_a_projects_skills_from_agents_and_claude_directories() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let data_directory = home.join(".t3");
        let project = temp.path().join("project");
        write_skill(&project.join(".agents"), "agent-side", "Agent side", None);
        write_skill(&project.join(".claude"), "claude-side", "Claude side", None);
        let mut scan_input = input(&home, Some(&data_directory));
        scan_input.project_roots = Some(vec![AgentAssetsProjectRoot {
            path: path_to_string(&project),
            title: "Project".to_string(),
        }]);

        let result = scan_agent_assets(scan_input).await;

        let mut names: Vec<_> = result
            .skills
            .iter()
            .filter(|skill| skill.origin == Some(AgentAssetOrigin::Project))
            .map(|skill| skill.name.clone())
            .collect();
        names.sort();
        assert_eq!(names, vec!["Agent side", "Claude side"]);
    }

    #[tokio::test]
    async fn scans_project_mcp_servers_and_dedups_repeated_roots() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let data_directory = home.join(".t3");
        let project = temp.path().join("project");
        write_file(
            &project.join(".mcp.json"),
            &serde_json::json!({ "mcpServers": { "known": { "command": "node" } } }).to_string(),
        );
        let project_path = path_to_string(&project);
        let separator = std::path::MAIN_SEPARATOR;
        let repeated_path = format!("{project_path}{separator}");
        let mut scan_input = input(&home, Some(&data_directory));
        scan_input.project_roots = Some(vec![
            AgentAssetsProjectRoot {
                path: project_path,
                title: "Known".to_string(),
            },
            AgentAssetsProjectRoot {
                path: repeated_path,
                title: "Known".to_string(),
            },
        ]);

        let result = scan_agent_assets(scan_input).await;

        let project_servers: Vec<_> = result
            .mcp_servers
            .iter()
            .filter(|server| server.origin == Some(AgentAssetOrigin::Project))
            .collect();
        assert_eq!(project_servers.len(), 1);
        let server = project_servers[0];
        assert_eq!(server.name, "known");
        assert_eq!(server.source, "Project · Known");
        assert_eq!(server.path, path_to_string(&project.join(".mcp.json")));
    }

    #[tokio::test]
    async fn lists_skills_and_mcp_servers_configured_directly_in_a_harness() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let data_directory = home.join("data");
        write_skill(
            &home.join(".config").join("kilo"),
            "kilo-only",
            "Kilo only",
            None,
        );
        write_skill(&home.join(".agents"), "find-skills", "Find skills", None);
        write_file(
            &home.join(".config").join("kilo").join("kilo.jsonc"),
            "{\n  // harness server\n  \"mcpServers\": { \"forma\": { \"command\": [\"npx\", \"forma\"] } },\n}",
        );
        write_file(
            &home.join(".config").join("opencode").join("opencode.json"),
            &serde_json::json!({
                "mcp": { "rea": { "type": "local", "command": ["rea"] } }
            })
            .to_string(),
        );
        let mut scan_input = input(home, Some(&data_directory));
        scan_input.project_roots = Some(Vec::new());

        let result = scan_agent_assets(scan_input).await;

        let mut harness_skills: Vec<_> = result
            .skills
            .iter()
            .filter(|skill| skill.origin == Some(AgentAssetOrigin::Harness))
            .map(|skill| skill.name.clone())
            .collect();
        harness_skills.sort();
        assert_eq!(harness_skills, vec!["Find skills", "Kilo only"]);
        let harness_servers: Vec<_> = result
            .mcp_servers
            .iter()
            .filter(|server| server.origin == Some(AgentAssetOrigin::Harness))
            .map(|server| (server.name.clone(), server.source.clone()))
            .collect();
        assert_eq!(
            harness_servers,
            vec![
                ("forma".to_string(), "Kilo Code".to_string()),
                ("rea".to_string(), "OpenCode".to_string()),
            ]
        );
        let forma = result
            .mcp_servers
            .iter()
            .find(|server| server.name == "forma")
            .unwrap();
        assert_eq!(forma.command.as_deref(), Some("npx forma"));
        let rea = result
            .mcp_servers
            .iter()
            .find(|server| server.name == "rea")
            .unwrap();
        assert_eq!(rea.transport.as_deref(), Some("local"));
    }
}
