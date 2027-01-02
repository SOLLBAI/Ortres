#![allow(dead_code)]
//! Port of `apps/server/src/provider/Drivers/ClaudeSkills.ts` lines 333–643 (part 2).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value};

use super::{
    ClaudeSkillRoot, ClaudeSkillScope, find_plugin_repository_root, plugin_name_key, resolve_path,
};
use crate::provider::claude_reset_credits::{
    claude_account_config_path, read_claude_oauth_account,
};
use crate::workspace_paths::expand_home_path;

struct PluginManifest {
    name: Option<String>,
    skills: Option<Vec<String>>,
    default_enabled: Option<Value>,
}

struct MarketplaceEntry {
    name: String,
    source: Value,
    skills: Option<Vec<String>>,
}

struct InstalledPlugin {
    scope: String,
    install_path: String,
    project_path: Option<String>,
}

struct SyncedPlugin {
    name: String,
    generation: Option<f64>,
}

fn non_empty(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

fn decode_installed_plugins(json: &str) -> Option<BTreeMap<String, Vec<Value>>> {
    let value: Value = serde_json::from_str(json).ok()?;
    value
        .as_object()?
        .get("plugins")?
        .as_object()?
        .iter()
        .map(|(key, entries)| Some((key.clone(), entries.as_array()?.clone())))
        .collect()
}

fn decode_installed_plugin(entry: &Value) -> Option<InstalledPlugin> {
    let object: &Map<String, Value> = entry.as_object()?;
    let scope = object.get("scope")?.as_str()?;
    if !["user", "project", "local", "managed"].contains(&scope) {
        return None;
    }
    Some(InstalledPlugin {
        scope: scope.to_string(),
        install_path: non_empty(object.get("installPath")?)?,
        project_path: match object.get("projectPath") {
            Some(value) => Some(non_empty(value)?),
            None => None,
        },
    })
}

fn decode_plugin_manifest(json: &str) -> Option<PluginManifest> {
    let value: Value = serde_json::from_str(json).ok()?;
    let object = value.as_object()?;
    let skills = match object.get("skills") {
        None => None,
        Some(Value::String(skill)) => Some(vec![skill.clone()]),
        Some(Value::Array(skills)) => Some(
            skills
                .iter()
                .map(|skill| skill.as_str().map(str::to_string))
                .collect::<Option<Vec<_>>>()?,
        ),
        Some(_) => return None,
    };
    Some(PluginManifest {
        name: match object.get("name") {
            Some(name) => Some(non_empty(name)?),
            None => None,
        },
        skills,
        default_enabled: object.get("defaultEnabled").cloned(),
    })
}

fn decode_synced_plugin(row: &Value) -> Option<SyncedPlugin> {
    let object = row.as_object()?;
    object.get("pluginId")?.as_str()?;
    Some(SyncedPlugin {
        name: object.get("name")?.as_str()?.to_string(),
        generation: match object.get("generation") {
            Some(generation) => Some(generation.as_f64()?),
            None => None,
        },
    })
}

fn decode_marketplace_entry(candidate: &Value) -> Option<MarketplaceEntry> {
    let object = candidate.as_object()?;
    let skills = match object.get("skills") {
        None => None,
        Some(Value::String(skill)) => Some(vec![skill.clone()]),
        Some(Value::Array(skills)) => Some(
            skills
                .iter()
                .map(|skill| skill.as_str().map(str::to_string))
                .collect::<Option<Vec<_>>>()?,
        ),
        Some(_) => return None,
    };
    Some(MarketplaceEntry {
        name: object.get("name")?.as_str()?.to_string(),
        source: object.get("source").cloned().unwrap_or(Value::Null),
        skills,
    })
}

fn decode_marketplace_plugins(json: &str) -> Option<Vec<Value>> {
    let value: Value = serde_json::from_str(json).ok()?;
    value.as_object()?.get("plugins")?.as_array().cloned()
}

/// `ACCOUNT_UUID_PATTERN`.
fn is_account_uuid(value: &str) -> bool {
    let groups: Vec<&str> = value.split('-').collect();
    groups.len() == 5
        && groups.iter().zip([8, 4, 4, 4, 12]).all(|(group, length)| {
            group.len() == length && group.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
}

/// Claude's folder for a synced row: reserved characters become `_`, trailing dots and spaces go.
fn synced_plugin_directory_name(name: &str) -> String {
    let replaced = name.replace(['<', '>', ':', '"', '|', '?', '*', '\\', '/'], "_");
    replaced.trim_end_matches(['.', ' ']).to_string()
}

fn is_inside_directory(directory: &Path, candidate: &Path) -> bool {
    candidate.starts_with(directory)
}

pub(super) fn path_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// `path.resolve(base, relative)`.
pub(super) fn resolve(base: &str, relative: &str) -> PathBuf {
    resolve_path(&Path::new(base).join(relative))
}

/// `fileSystem.realPath`, without the Windows verbatim prefix.
pub(super) fn real_path(path: &Path) -> Option<PathBuf> {
    let real = std::fs::canonicalize(path).ok()?;
    let text = real.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(plain) if plain.as_bytes().get(1) == Some(&b':') => Some(PathBuf::from(plain)),
        _ => Some(real),
    }
}

/// The sorted names in a directory, empty when it cannot be read.
pub(super) fn read_directory(directory: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort_by(|left, right| left.encode_utf16().cmp(right.encode_utf16()));
    names
}

fn base_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn read_plugin_manifest(plugin_path: &str) -> Option<PluginManifest> {
    let manifest = Path::new(plugin_path)
        .join(".claude-plugin")
        .join("plugin.json");
    decode_plugin_manifest(&std::fs::read_to_string(manifest).ok()?)
}

/// Declared skill folders that exist inside the install, through symlinks too, as the native
/// loader requires.
fn contained_skill_directories(install_path: &str, declared: &[String]) -> Vec<String> {
    let canonical_install_path = real_path(Path::new(install_path));
    let install = resolve_path(Path::new(install_path));
    let mut directories = Vec::new();
    for relative in declared {
        let directory = resolve(install_path, relative);
        let (true, Some(canonical_install_path)) = (
            is_inside_directory(&install, &directory),
            &canonical_install_path,
        ) else {
            continue;
        };
        // The native loader rejects manifest roots that escape through a symlink, too.
        if real_path(&directory)
            .is_some_and(|canonical| is_inside_directory(canonical_install_path, &canonical))
        {
            directories.push(path_string(&directory));
        }
    }
    directories
}

fn plugin_skill_roots(
    install_path: &str,
    scope: ClaudeSkillScope,
    prefix: &str,
    manifest: Option<&PluginManifest>,
    entry_skills: Option<&[String]>,
) -> Vec<ClaudeSkillRoot> {
    let root = |directory: String| ClaudeSkillRoot {
        directory,
        scope,
        prefix: Some(prefix.to_string()),
    };
    let default_directory = Path::new(install_path).join("skills");
    let default_directory_string = path_string(&default_directory);
    // A root-sourced marketplace entry's skills list replaces the plugin's skills; `./` means
    // `skills/`.
    if let Some(entry_skills) = entry_skills {
        let directories = contained_skill_directories(install_path, entry_skills);
        if !directories.is_empty() {
            return directories
                .into_iter()
                .map(|directory| {
                    if directory == install_path {
                        root(default_directory_string.clone())
                    } else {
                        root(directory)
                    }
                })
                .collect();
        }
    }
    let mut roots = Vec::new();
    let has_default_directory = default_directory.exists();
    if has_default_directory {
        roots.push(root(default_directory_string));
    }
    let declared = manifest.and_then(|manifest| manifest.skills.as_ref());
    if declared.is_none()
        && !has_default_directory
        && Path::new(install_path).join("SKILL.md").exists()
    {
        roots.push(root(install_path.to_string()));
    }
    let declared_skills = declared.map_or(&[][..], Vec::as_slice);
    for directory in contained_skill_directories(install_path, declared_skills) {
        roots.push(root(directory));
    }
    roots
}

/// Claude applies an entry's skills list only when the entry's source is the marketplace root.
fn read_root_entry_skills(
    marketplace: &str,
    plugin: &str,
    known_marketplaces: &Value,
    marketplace_entries: &mut HashMap<String, Vec<Value>>,
) -> Option<Vec<String>> {
    if !marketplace_entries.contains_key(marketplace) {
        let entries = known_marketplaces
            .as_object()
            .and_then(|known| known.get(marketplace))
            .and_then(|entry| entry.as_object())
            .and_then(|entry| entry.get("installLocation"))
            .and_then(non_empty)
            .and_then(|location| {
                let manifest = Path::new(&location)
                    .join(".claude-plugin")
                    .join("marketplace.json");
                let json = std::fs::read_to_string(manifest).ok()?;
                decode_marketplace_plugins(&json)
            })
            .unwrap_or_default();
        marketplace_entries.insert(marketplace.to_string(), entries);
    }
    let entries = marketplace_entries.get(marketplace)?;
    let entry = entries
        .iter()
        .filter_map(decode_marketplace_entry)
        .find(|entry| entry.name == plugin)?;
    let source = entry.source.as_str()?;
    if !source
        .split(['\\', '/'])
        .all(|segment| segment.is_empty() || segment == ".")
    {
        return None;
    }
    entry.skills
}

/// The `<org>_<account>` folder Claude syncs the signed-in account's claude.ai plugins into.
pub(super) fn resolve_synced_plugin_bucket(
    home_path: &str,
    config_dir_path: &str,
    environment: &HashMap<String, String>,
) -> Option<String> {
    let has_own_config = !js_trim(home_path).is_empty()
        || environment
            .get("CLAUDE_CONFIG_DIR")
            .is_some_and(|dir| !js_trim(dir).is_empty());
    let account_config_path =
        claude_account_config_path(has_own_config.then(|| Path::new(config_dir_path)));
    let account = read_claude_oauth_account(&account_config_path);
    let organization_id = environment
        .get("CLAUDE_CODE_ORGANIZATION_UUID")
        .cloned()
        .or_else(|| {
            account
                .as_ref()
                .and_then(|account| account.organization_uuid.clone())
        });
    // A stored claude.ai login names its own account; an injected token uses the env account.
    let environment_account_id = environment.get("CLAUDE_CODE_ACCOUNT_UUID");
    let has_token = environment
        .get("CLAUDE_CODE_OAUTH_TOKEN")
        .is_some_and(|token| !token.is_empty());
    let account_id = match &account {
        Some(account) if !has_token => account
            .account_uuid
            .as_ref()
            .and_then(Value::as_str)
            .map(str::to_string),
        _ => Some(
            environment_account_id
                .filter(|id| is_account_uuid(id))
                .cloned()
                .unwrap_or_else(|| "unbound".to_string()),
        ),
    };
    let (organization_id, account_id) = (organization_id?, account_id?);
    if !is_account_uuid(&organization_id)
        || (account_id != "unbound" && !is_account_uuid(&account_id))
    {
        return None;
    }
    Some(format!(
        "{}_{}",
        organization_id.to_lowercase(),
        account_id.to_lowercase()
    ))
}

/// A plugin folder itself, or else the manifest-bearing plugins directly inside it.
fn expand_inline_plugin_directory(directory: &Path) -> Vec<String> {
    let manifest = Path::new(".claude-plugin").join("plugin.json");
    if directory.join(&manifest).exists()
        || directory.join("skills").exists()
        || directory.join("SKILL.md").exists()
    {
        return vec![path_string(directory)];
    }
    read_directory(directory)
        .into_iter()
        .map(|child| directory.join(child))
        .filter(|child| child.join(&manifest).exists())
        .map(|child| path_string(&child))
        .collect()
}

pub(super) struct InlinePlugins {
    pub roots: Vec<ClaudeSkillRoot>,
    pub names: HashSet<String>,
}

/// Plugin folders Claude Code loads inline, from --plugin-dir launch arguments and then
/// CLAUDE_CODE_PLUGIN_DIRS, and their plugin names.
#[allow(clippy::too_many_arguments)]
pub(super) fn discover_inline_plugin_skill_roots(
    launch_arg_plugin_directories: &[String],
    environment_plugin_directories: Option<&str>,
    cwd: Option<&str>,
    enabled_plugins: &HashMap<String, bool>,
    managed_plugin_names: &HashSet<String>,
    home: &str,
    platform: &str,
) -> InlinePlugins {
    let mut roots = Vec::new();
    let mut names = HashSet::new();
    let mut seen = HashSet::new();
    let delimiter = if platform == "win32" { ';' } else { ':' };
    // Claude resolves a relative --plugin-dir against its cwd and expands no `~` in it.
    let mut directories: Vec<PathBuf> = launch_arg_plugin_directories
        .iter()
        .filter(|directory| {
            !directory.is_empty()
                && (cwd.is_some_and(|cwd| !cwd.is_empty()) || Path::new(directory).is_absolute())
        })
        .map(|directory| resolve(cwd.unwrap_or("."), directory))
        .collect();
    // Claude skips relative CLAUDE_CODE_PLUGIN_DIRS entries rather than resolving them.
    directories.extend(
        environment_plugin_directories
            .unwrap_or_default()
            .split(delimiter)
            .map(|entry| expand_home_path(js_trim(entry), home))
            .filter(|directory| !directory.is_empty() && Path::new(directory).is_absolute())
            .map(|directory| resolve_path(Path::new(&directory))),
    );
    for directory in directories {
        for install_path in expand_inline_plugin_directory(&directory) {
            if !seen.insert(install_path.clone()) {
                continue;
            }
            let manifest = read_plugin_manifest(&install_path);
            let prefix = manifest
                .as_ref()
                .and_then(|manifest| manifest.name.clone())
                .unwrap_or_else(|| base_name(&install_path));
            // A `<name>@inline` setting wins; otherwise the manifest's `defaultEnabled` decides.
            let setting = enabled_plugins.get(&format!("{prefix}@inline"));
            let default_disabled = manifest.as_ref().is_some_and(|manifest| {
                manifest.default_enabled.as_ref() == Some(&Value::Bool(false))
            });
            if setting == Some(&false) || (setting.is_none() && default_disabled) {
                continue;
            }
            // Managed enabledPlugins entries, true or false, lock the name against inline copies.
            if managed_plugin_names.contains(&plugin_name_key(&prefix)) {
                continue;
            }
            names.insert(plugin_name_key(&prefix));
            roots.extend(plugin_skill_roots(
                &install_path,
                ClaudeSkillScope::User,
                &prefix,
                manifest.as_ref(),
                None,
            ));
        }
    }
    InlinePlugins { roots, names }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn discover_plugin_skill_roots(
    config_dir_path: &str,
    cwd: Option<&str>,
    enabled_plugins: &HashMap<String, bool>,
    inline_plugin_names: &HashSet<String>,
    synced_bucket: Option<&str>,
    environment: &HashMap<String, String>,
    home: &str,
) -> Vec<ClaudeSkillRoot> {
    discover_plugin_skill_roots_with(
        config_dir_path,
        cwd,
        enabled_plugins,
        inline_plugin_names,
        synced_bucket,
        environment,
        home,
        &find_plugin_repository_root,
    )
}

/// `discoverPluginSkillRoots`, with the repository lookup passed in.
#[allow(clippy::too_many_arguments)]
pub(super) fn discover_plugin_skill_roots_with(
    config_dir_path: &str,
    cwd: Option<&str>,
    enabled_plugins: &HashMap<String, bool>,
    inline_plugin_names: &HashSet<String>,
    synced_bucket: Option<&str>,
    environment: &HashMap<String, String>,
    home: &str,
    find_root: &dyn Fn(&str) -> Option<String>,
) -> Vec<ClaudeSkillRoot> {
    let base = cwd.unwrap_or(".");
    let plugins_path = match environment
        .get("CLAUDE_CODE_PLUGIN_CACHE_DIR")
        .filter(|directory| !directory.is_empty())
    {
        Some(directory) => resolve(base, &expand_home_path(directory, home)),
        None => Path::new(config_dir_path).join("plugins"),
    };
    let installed = std::fs::read_to_string(plugins_path.join("installed_plugins.json"))
        .ok()
        .and_then(|json| decode_installed_plugins(&json));
    let mut roots = Vec::new();
    // An enabled inline plugin replaces installed and synced plugins of the same name.
    let mut claimed_plugin_names = inline_plugin_names.clone();
    // The CLI's process.cwd() resolves symlinks; registry projectPath values remain lexical.
    let workspace =
        cwd.map(|cwd| real_path(Path::new(cwd)).unwrap_or_else(|| resolve_path(Path::new(cwd))));
    // Install records repeat project paths, often hundreds of times per discovery.
    let mut project_repository_roots: HashMap<PathBuf, Option<String>> = HashMap::new();
    let repository_root = workspace
        .as_ref()
        .and_then(|workspace| find_root(&path_string(workspace)));
    let known_marketplaces = std::fs::read_to_string(plugins_path.join("known_marketplaces.json"))
        .ok()
        .and_then(|json| serde_json::from_str::<Value>(&json).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| Value::Object(Map::new()));
    let mut marketplace_entries: HashMap<String, Vec<Value>> = HashMap::new();

    for (key, entries) in installed.unwrap_or_default() {
        if enabled_plugins.get(&key) != Some(&true) {
            continue;
        }
        let applicable: Vec<InstalledPlugin> = entries
            .iter()
            .filter_map(decode_installed_plugin)
            .filter(|record| {
                if record.scope == "user" || record.scope == "managed" {
                    return true;
                }
                let (Some(project_path), Some(workspace)) = (&record.project_path, &workspace)
                else {
                    return false;
                };
                let project_path = resolve_path(Path::new(project_path));
                if &project_path == workspace {
                    return true;
                }
                repository_root.is_some()
                    && *project_repository_roots
                        .entry(project_path.clone())
                        .or_insert_with(|| find_root(&path_string(&project_path)))
                        == repository_root
            })
            .collect();
        // The native loader keeps registry order, preferring the first install that exists.
        let existing = applicable
            .iter()
            .find(|record| resolve(base, &record.install_path).exists());
        let Some(install) = existing.or_else(|| applicable.first()) else {
            continue;
        };
        let scope = if install.scope == "user" || install.scope == "managed" {
            ClaudeSkillScope::User
        } else {
            ClaudeSkillScope::Project
        };
        let install_path = path_string(&resolve(base, &install.install_path));
        let manifest = read_plugin_manifest(&install_path);
        let prefix = manifest
            .as_ref()
            .and_then(|manifest| manifest.name.clone())
            .unwrap_or_else(|| key.split('@').next().unwrap_or_default().to_string());
        if prefix.is_empty() || inline_plugin_names.contains(&plugin_name_key(&prefix)) {
            continue;
        }
        // A registry record whose install is gone loads nothing and claims no namespace.
        if existing.is_some() {
            claimed_plugin_names.insert(plugin_name_key(&prefix));
        }
        let entry_skills =
            key.rfind('@')
                .filter(|separator| *separator > 0)
                .and_then(|separator| {
                    read_root_entry_skills(
                        &key[separator + 1..],
                        &key[..separator],
                        &known_marketplaces,
                        &mut marketplace_entries,
                    )
                });
        roots.extend(plugin_skill_roots(
            &install_path,
            scope,
            &prefix,
            manifest.as_ref(),
            entry_skills.as_deref(),
        ));
    }
    let Some(synced_bucket) = synced_bucket else {
        return roots;
    };

    let synced_path = Path::new(config_dir_path).join("plugins").join("synced");
    let bucket_path = synced_path.join(synced_bucket);
    let disabled_synced_plugins: HashSet<String> = enabled_plugins
        .iter()
        .filter(|(_, enabled)| !**enabled)
        .filter_map(|(key, _)| key.strip_suffix("@synced").map(plugin_name_key))
        .collect();
    if !synced_path
        .join(format!(".bucket-{synced_bucket}"))
        .exists()
    {
        return roots;
    }
    let synced: Option<Value> = std::fs::read_to_string(bucket_path.join("manifest.json"))
        .ok()
        .and_then(|json| serde_json::from_str(&json).ok());
    let rows = synced
        .as_ref()
        .and_then(|synced| synced.get("plugins"))
        .and_then(Value::as_array);
    for row in rows.into_iter().flatten() {
        let Some(plugin) = decode_synced_plugin(row) else {
            continue;
        };
        let directory_name = synced_plugin_directory_name(&plugin.name);
        if directory_name.is_empty() || directory_name.starts_with('.') {
            continue;
        }
        let folder = match plugin.generation {
            Some(generation) if generation.fract() == 0.0 && generation >= 2.0 => {
                format!("{directory_name}~g{generation}")
            }
            _ => directory_name.clone(),
        };
        let plugin_path = path_string(&bucket_path.join(folder));
        let manifest = read_plugin_manifest(&plugin_path);
        let prefix = manifest
            .as_ref()
            .and_then(|manifest| manifest.name.clone())
            .unwrap_or(directory_name);
        // An installed plugin of the same name, then the first synced row, holds the namespace.
        let key = plugin_name_key(&prefix);
        if disabled_synced_plugins.contains(&key) || !claimed_plugin_names.insert(key) {
            continue;
        }
        roots.extend(plugin_skill_roots(
            &plugin_path,
            ClaudeSkillScope::User,
            &prefix,
            manifest.as_ref(),
            None,
        ));
    }
    roots
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_synced_folders_and_checks_account_ids() {
        assert_eq!(synced_plugin_directory_name("a/b:c. . "), "a_b_c");
        assert!(is_account_uuid("0123abcd-0000-1111-2222-0123456789ab"));
        assert!(!is_account_uuid("unbound"));
    }
}
