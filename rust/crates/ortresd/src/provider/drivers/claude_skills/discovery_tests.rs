//! Port of `apps/server/src/provider/Drivers/ClaudeSkills.test.ts`.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::find_plugin_repository_root;
use super::installed_plugins::{discover_plugin_skill_roots_with, path_string, real_path};
use super::resolve_claude_config_dir_path::{
    ClaudeSkillsConfig, ServerProviderSkill, SkillHost, discover_claude_skills,
};
use crate::provider::drivers::claude_skill_dispatch::{
    ClaudeSkillDispatch, ClaudeSkillTarget, plan_claude_skill_dispatch,
};

const ORGANIZATION: &str = "11111111-2222-4333-8444-555555555555";
const ACCOUNT: &str = "66666666-7777-4888-9999-aaaaaaaaaaaa";

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::Builder::new()
            .prefix("t3-claude-skills-")
            .tempdir()
            .unwrap();
        // macOS temp dirs sit behind a /var -> /private/var symlink.
        let root = real_path(temp.path()).unwrap();
        Self { _temp: temp, root }
    }

    fn join(&self, parts: &[&str]) -> PathBuf {
        join(&self.root, parts)
    }

    /// Windows makes the managed directory fixture-controlled without reading host policy.
    fn discover_with(
        &self,
        home_path: &Path,
        launch_args: Option<&str>,
        cwd: Option<&Path>,
        environment: &[(&str, &str)],
    ) -> Vec<ServerProviderSkill> {
        let home_path = path_string(home_path);
        let environment: HashMap<String, String> = environment
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect();
        let cwd = cwd.map(path_string);
        discover_claude_skills(
            &ClaudeSkillsConfig {
                home_path: &home_path,
                launch_args,
            },
            cwd.as_deref(),
            &environment,
            &SkillHost {
                home: path_string(&self.root.join("host-home")),
                platform: "win32".to_string(),
            },
        )
    }

    fn discover(&self, home_path: &Path, cwd: Option<&Path>) -> Vec<ServerProviderSkill> {
        self.discover_with(home_path, None, cwd, &[])
    }
}

fn join(base: &Path, parts: &[&str]) -> PathBuf {
    let mut path = base.to_path_buf();
    path.extend(parts);
    path
}

fn mkdir(path: &Path) {
    std::fs::create_dir_all(path).unwrap();
}

fn write(path: &Path, contents: &str) {
    mkdir(path.parent().unwrap());
    std::fs::write(path, contents).unwrap();
}

fn write_json(path: &Path, value: &Value) {
    write(path, &value.to_string());
}

fn write_skill(skills_dir: &Path, directory_name: &str, contents: &str) {
    write(&join(skills_dir, &[directory_name, "SKILL.md"]), contents);
}

fn write_manifest(plugin: &Path, contents: &str) {
    write(&join(plugin, &[".claude-plugin", "plugin.json"]), contents);
}

#[cfg(unix)]
fn link_directory(target: &Path, link: &Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

/// A junction needs no privilege, unlike a Windows symlink.
#[cfg(windows)]
fn link_directory(target: &Path, link: &Path) {
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
}

fn names(skills: &[ServerProviderSkill]) -> Vec<&str> {
    skills.iter().map(|skill| skill.name.as_str()).collect()
}

fn enablement(skills: &[ServerProviderSkill]) -> Vec<(&str, bool)> {
    skills
        .iter()
        .map(|skill| (skill.name.as_str(), skill.enabled))
        .collect()
}

fn summaries(skills: &[ServerProviderSkill]) -> Vec<(&str, &str, Option<&str>)> {
    skills
        .iter()
        .map(|skill| {
            (
                skill.name.as_str(),
                skill.scope,
                skill.description.as_deref(),
            )
        })
        .collect()
}

fn located(skills: &[ServerProviderSkill]) -> Vec<(String, &'static str, String)> {
    skills
        .iter()
        .map(|skill| (skill.name.clone(), skill.scope, skill.path.clone()))
        .collect()
}

fn review(name: &str, scope: &'static str, install: &Path) -> (String, &'static str, String) {
    (
        name.to_string(),
        scope,
        path_string(&join(install, &["skills", "review", "SKILL.md"])),
    )
}

fn skill(
    name: &str,
    path: &Path,
    scope: &'static str,
    description: Option<&str>,
) -> ServerProviderSkill {
    ServerProviderSkill {
        name: name.to_string(),
        path: path_string(path),
        enabled: true,
        scope,
        description: description.map(str::to_string),
        user_invocation_only: None,
        user_invocable: None,
    }
}

fn dispatch(prompt: &str, skills: &[ServerProviderSkill]) -> Option<ClaudeSkillDispatch> {
    let targets: HashMap<String, ClaudeSkillTarget> = skills
        .iter()
        .map(|skill| {
            let target = ClaudeSkillTarget {
                path: skill.path.clone(),
                user_invocation_only: skill.user_invocation_only,
            };
            (skill.name.clone(), target)
        })
        .collect();
    plan_claude_skill_dispatch(prompt, &targets, 0)
}

fn installed_at_user_scope(plugin: &Path) -> Value {
    json!({ "plugins": {
        "plugin@shop": [{ "scope": "user", "installPath": path_string(plugin) }],
    } })
}

#[test]
fn discovers_enabled_plugin_skills_with_manifest_names_and_ignores_skill_overrides() {
    let fixture = Fixture::new();
    let config_dir = fixture.join(&["claude-home"]);
    let plugin = join(
        &config_dir,
        &["plugins", "cache", "shop", "plugin", "1.0.0"],
    );
    let disabled = join(&config_dir, &["plugins", "disabled"]);
    write_skill(&disabled.join("skills"), "hidden", "# Hidden");
    write_skill(&plugin.join("skills"), "plain", "# Plain");
    write_skill(
        &plugin.join("engineering"),
        "review",
        "---\nname: review-alias\ndescription: Review changes.\ndisable-model-invocation: true\nuser-invocable: false\n---\n",
    );
    write_manifest(
        &plugin,
        r#"{"name":"manifest-plugin","skills":["./engineering/review"]}"#,
    );
    write_json(
        &join(&config_dir, &["plugins", "installed_plugins.json"]),
        &json!({ "plugins": {
            "plugin@shop": [{ "scope": "user", "installPath": path_string(&plugin) }],
            "disabled@shop": [{ "scope": "user", "installPath": path_string(&disabled) }],
            "unconfigured@shop": [{ "scope": "user", "installPath": path_string(&disabled) }],
        } }),
    );
    write(
        &config_dir.join("settings.json"),
        r#"{"enabledPlugins":{"plugin@shop":true,"disabled@shop":false,"uninstalled@shop":true,"other@shop":["^1.0.0"]},"skillOverrides":{"manifest-plugin:plain":"off"}}"#,
    );

    let mut aliased = skill(
        "manifest-plugin:review-alias",
        &join(&plugin, &["engineering", "review", "SKILL.md"]),
        "user",
        Some("Review changes."),
    );
    aliased.user_invocation_only = Some(true);
    aliased.user_invocable = Some(false);
    let plain = skill(
        "manifest-plugin:plain",
        &join(&plugin, &["skills", "plain", "SKILL.md"]),
        "user",
        None,
    );
    assert_eq!(fixture.discover(&config_dir, None), [plain, aliased]);
}

#[test]
fn loads_only_the_skills_a_non_strict_marketplace_entry_declares() {
    let fixture = Fixture::new();
    let config_dir = fixture.join(&["claude-home"]);
    let marketplace = fixture.join(&["marketplace"]);
    let marketplace_json = json!({
        "name": "shared-root",
        "plugins": [
            { "name": "collection-a", "source": "./", "strict": false, "skills": ["./skills/skill-one"] },
            { "name": "collection-b", "source": "./", "strict": false, "skills": ["./skills/skill-two"] },
        ],
    });
    let installs: Vec<PathBuf> = ["collection-a", "collection-b"]
        .iter()
        .map(|name| {
            join(
                &config_dir,
                &["plugins", "cache", "shared-root", name, "abc123"],
            )
        })
        .collect();
    for root in [&marketplace].into_iter().chain(&installs) {
        write_skill(&root.join("skills"), "skill-one", "# One");
        write_skill(&root.join("skills"), "skill-two", "# Two");
        write(
            &join(root, &[".claude-plugin", "marketplace.json"]),
            &marketplace_json.to_string(),
        );
    }
    write_json(
        &join(&config_dir, &["plugins", "known_marketplaces.json"]),
        &json!({
            "shared-root": {
                "source": { "source": "directory", "path": path_string(&marketplace) },
                "installLocation": path_string(&marketplace),
            },
        }),
    );
    write_json(
        &join(&config_dir, &["plugins", "installed_plugins.json"]),
        &json!({
            "version": 2,
            "plugins": {
                "collection-a@shared-root": [{ "scope": "user", "installPath": path_string(&installs[0]) }],
                "collection-b@shared-root": [{ "scope": "user", "installPath": path_string(&installs[1]) }],
            },
        }),
    );
    write(
        &config_dir.join("settings.json"),
        r#"{"enabledPlugins":{"collection-a@shared-root":true,"collection-b@shared-root":true}}"#,
    );

    let skills = fixture.discover(&config_dir, None);
    assert_eq!(
        names(&skills),
        ["collection-a:skill-one", "collection-b:skill-two"]
    );
}

#[test]
fn merges_plugin_enablement_and_selects_installs_in_native_registry_order() {
    let fixture = Fixture::new();
    let config_dir = fixture.join(&["claude-home"]);
    let workspace = fixture.join(&["workspace"]);
    let nested_workspace = join(&workspace, &["packages", "app"]);
    let aliased_workspace = fixture.join(&["aliased-workspace"]);
    let user_install = join(&config_dir, &["plugins", "user"]);
    let project_install = join(&config_dir, &["plugins", "project"]);
    let local_install = join(&config_dir, &["plugins", "local"]);
    let managed_install = join(&config_dir, &["plugins", "managed"]);
    mkdir(&workspace.join(".git"));
    mkdir(&nested_workspace);
    link_directory(&workspace, &aliased_workspace);
    for install in [
        &user_install,
        &project_install,
        &local_install,
        &managed_install,
    ] {
        write_skill(&install.join("skills"), "review", "# Review");
    }
    let record = |scope: &str, project: Option<&Path>, install: &Path| {
        let mut record = json!({ "scope": scope, "installPath": path_string(install) });
        if let Some(project) = project {
            record["projectPath"] = Value::String(path_string(project));
        }
        record
    };
    write_json(
        &join(&config_dir, &["plugins", "installed_plugins.json"]),
        &json!({ "plugins": {
            "plugin@shop": [
                record("project", Some(&aliased_workspace), &local_install),
                record("project", Some(&workspace), &project_install),
                record("user", None, &user_install),
                record("managed", None, &managed_install),
            ],
            "local@shop": [
                record("local", Some(&workspace), &local_install),
                record("project", Some(&workspace), &project_install),
                record("managed", None, &join(&config_dir, &["plugins", "missing"])),
                record("managed", None, &managed_install),
                record("user", None, &user_install),
            ],
        } }),
    );
    write(
        &config_dir.join("settings.json"),
        r#"{"enabledPlugins":{"plugin@shop":true,"local@shop":false}}"#,
    );
    write(
        &join(&workspace, &[".claude", "settings.json"]),
        r#"{"enabledPlugins":{"plugin@shop":false,"local@shop":true,"other@shop":["^1.0.0"]}}"#,
    );
    let local_settings_path = join(&workspace, &[".claude", "settings.local.json"]);
    let at = |cwd: Option<&Path>| fixture.discover(&config_dir, cwd);

    let project_settings = at(Some(&workspace));
    assert_eq!(
        located(&project_settings),
        [review("local:review", "project", &local_install)]
    );
    assert_eq!(
        located(&at(Some(&nested_workspace))),
        [review("plugin:review", "project", &project_install)]
    );
    write(
        &local_settings_path,
        r#"{"enabledPlugins":{"plugin@shop":true,"local@shop":false},"skillOverrides":{"invalid":"bogus"}}"#,
    );
    assert_eq!(at(Some(&workspace)), project_settings);
    write(
        &local_settings_path,
        r#"{"enabledPlugins":{"plugin@shop":true,"local@shop":true}}"#,
    );
    let local_settings = at(Some(&workspace));
    assert_eq!(
        located(&local_settings),
        [
            review("local:review", "project", &local_install),
            review("plugin:review", "project", &project_install),
        ]
    );
    assert_eq!(at(Some(&nested_workspace)), local_settings);
    assert_eq!(at(Some(&aliased_workspace)), local_settings);
    write(
        &local_settings_path,
        r#"{"enabledPlugins":{"local@shop":["^1.0.0"]}}"#,
    );
    assert_eq!(at(Some(&workspace)), []);
    write(
        &config_dir.join("settings.json"),
        r#"{"enabledPlugins":{"plugin@shop":true,"local@shop":true}}"#,
    );
    let separate_repository = workspace.join("separate");
    mkdir(&separate_repository.join(".git"));
    let elsewhere_directory = fixture.join(&["elsewhere"]);
    for cwd in [
        None,
        Some(elsewhere_directory.as_path()),
        Some(separate_repository.as_path()),
    ] {
        assert_eq!(
            located(&at(cwd)),
            [
                review("local:review", "user", &managed_install),
                review("plugin:review", "user", &user_install),
            ]
        );
    }
    let worktree = fixture.join(&["worktree"]);
    let worktree_git_directory = join(&workspace, &[".git", "worktrees", "fixture"]);
    mkdir(&worktree);
    mkdir(&worktree_git_directory);
    write(
        &worktree.join(".git"),
        &format!("gitdir: {}\n", path_string(&worktree_git_directory)),
    );
    write(&worktree_git_directory.join("commondir"), "../..\n");
    write(
        &worktree_git_directory.join("gitdir"),
        &path_string(&worktree.join(".git")),
    );
    assert_eq!(at(Some(&worktree)), local_settings);
    let linked_worktree = fixture.join(&["linked-worktree"]);
    link_directory(&worktree, &linked_worktree);
    assert_eq!(at(Some(&linked_worktree)), local_settings);
}

#[test]
fn resolves_each_install_records_project_repository_once_per_discovery() {
    let fixture = Fixture::new();
    let config_dir = fixture.join(&["claude-home"]);
    let workspace = fixture.join(&["workspace"]);
    let other_project = fixture.join(&["other", "packages", "app"]);
    let same_repo_project = join(&workspace, &["packages", "app"]);
    mkdir(&workspace.join(".git"));
    mkdir(&fixture.join(&["other", ".git"]));
    mkdir(&other_project);
    mkdir(&same_repo_project);
    let elsewhere_install = join(&config_dir, &["plugins", "elsewhere"]);
    let same_repo_install = join(&config_dir, &["plugins", "same-repo"]);
    write_skill(
        &elsewhere_install.join("skills"),
        "elsewhere",
        "# Elsewhere",
    );
    write_skill(
        &same_repo_install.join("skills"),
        "same-repo",
        "# Same repo",
    );
    let records = vec![
        json!({
            "scope": "project",
            "projectPath": path_string(&other_project),
            "installPath": path_string(&elsewhere_install),
        });
        4
    ];
    write_json(
        &join(&config_dir, &["plugins", "installed_plugins.json"]),
        &json!({ "plugins": {
            "a@shop": records,
            "b@shop": records,
            "c@shop": records,
            "d@shop": [{
                "scope": "project",
                "projectPath": path_string(&same_repo_project),
                "installPath": path_string(&same_repo_install),
            }],
        } }),
    );
    write(
        &config_dir.join("settings.json"),
        r#"{"enabledPlugins":{"a@shop":true,"b@shop":true,"c@shop":true,"d@shop":true}}"#,
    );

    let probed = RefCell::new(Vec::new());
    let enabled: HashMap<String, bool> = ["a@shop", "b@shop", "c@shop", "d@shop"]
        .iter()
        .map(|key| ((*key).to_string(), true))
        .collect();
    discover_plugin_skill_roots_with(
        &path_string(&config_dir),
        Some(&path_string(&workspace)),
        &enabled,
        &HashSet::new(),
        None,
        &HashMap::new(),
        &path_string(&fixture.root),
        &|cwd| {
            probed.borrow_mut().push(cwd.to_string());
            find_plugin_repository_root(cwd)
        },
    );
    let other = path_string(&other_project);
    assert_eq!(
        probed.borrow().iter().filter(|cwd| **cwd == other).count(),
        1
    );
    assert_eq!(
        names(&fixture.discover(&config_dir, Some(&workspace))),
        ["d:same-repo"]
    );
}

#[test]
fn publishes_and_dispatches_canonical_plugin_folder_names_regardless_of_aliases() {
    let fixture = Fixture::new();
    let config_dir = fixture.root.clone();
    let plugin = join(&config_dir, &["plugins", "installed"]);
    write_skill(
        &plugin.join("skills"),
        "review",
        "---\nname: review-alias\n---\n",
    );
    write_skill(
        &plugin.join("skills"),
        "alias",
        "---\nname: dot.alias\n---\n",
    );
    write_json(
        &join(&config_dir, &["plugins", "installed_plugins.json"]),
        &installed_at_user_scope(&plugin),
    );
    write(
        &config_dir.join("settings.json"),
        r#"{"enabledPlugins":{"plugin@shop":true}}"#,
    );

    let skills = fixture.discover(&config_dir, None);
    assert_eq!(
        dispatch("$plugin:alias focus on auth", &skills),
        Some(ClaudeSkillDispatch {
            leading_text: None,
            command_text: "/plugin:alias focus on auth".to_string(),
        })
    );
    assert_eq!(names(&skills), ["plugin:alias", "plugin:review"]);
}

#[test]
fn uses_the_native_cache_root_root_skill_fallback_and_manifest_path_boundaries() {
    let fixture = Fixture::new();
    let workspace = fixture.root.clone();
    let config_dir = workspace.join("config");
    let plugins_dir = workspace.join("plugin-cache");
    let plugin = plugins_dir.join("installed");
    let outside = workspace.join("outside");
    write_skill(
        &plugins_dir,
        "installed",
        "---\nname: plugin:root.alias\n---\n",
    );
    mkdir(&config_dir);
    write(
        &config_dir.join("settings.json"),
        r#"{"enabledPlugins":{"plugin@shop":true}}"#,
    );
    write_json(
        &plugins_dir.join("installed_plugins.json"),
        &installed_at_user_scope(&plugin),
    );
    let discover = || {
        fixture.discover_with(
            &config_dir,
            None,
            Some(&workspace),
            &[("CLAUDE_CODE_PLUGIN_CACHE_DIR", "plugin-cache")],
        )
    };
    assert_eq!(names(&discover()), ["plugin:root-alias"]);

    write_skill(&plugin.join("skills"), "plain", "# Plain");
    write_skill(&plugin, "custom", "---\nname: custom.review\n---\n");
    write_skill(&outside, "escaped", "# Outside");
    link_directory(&outside, &plugin.join("escape"));
    write_manifest(
        &plugin,
        r#"{"skills":["./custom","./escape","../../outside"]}"#,
    );
    assert_eq!(names(&discover()), ["plugin:custom-review", "plugin:plain"]);
}

#[test]
fn discovers_skills_from_the_current_accounts_synced_plugins() {
    let fixture = Fixture::new();
    let config_dir = fixture.root.clone();
    let synced = join(&config_dir, &["plugins", "synced"]);
    let write_bucket = |account: &str, suffix: &str| {
        let bucket_name = format!("{ORGANIZATION}_{account}");
        let bucket = synced.join(&bucket_name);
        for (directory, name, skill) in [
            ("pstack", "pstack", "poteto-mode"),
            (
                "0f6a7c9e-1111-4222-8333-444444444444~g2",
                "design",
                "design-critique",
            ),
        ] {
            let plugin_dir = bucket.join(directory);
            write_skill(
                &plugin_dir.join("skills"),
                &format!("{skill}{suffix}"),
                "# Synced",
            );
            write_manifest(&plugin_dir, &json!({ "name": name }).to_string());
        }
        write_json(
            &bucket.join("manifest.json"),
            &json!({ "lastUpdated": 1_761_990_000_000_u64, "plugins": [
                { "pluginId": "plugin_01pstack", "name": "pstack" },
                {
                    "pluginId": "plugin_01design",
                    "name": "0f6a7c9e-1111-4222-8333-444444444444",
                    "generation": 2,
                },
            ] }),
        );
        write(&synced.join(format!(".bucket-{bucket_name}")), "");
        bucket
    };
    let bucket = write_bucket(ACCOUNT, "");
    write_bucket("77777777-8888-4999-aaaa-bbbbbbbbbbbb", "-other-account");
    write_json(
        &config_dir.join(".claude.json"),
        &json!({ "oauthAccount": {
            "organizationUuid": ORGANIZATION,
            "accountUuid": ACCOUNT,
        } }),
    );
    let discover =
        |environment: &[(&str, &str)]| fixture.discover_with(&config_dir, None, None, environment);

    let paths: Vec<(String, String)> = discover(&[])
        .into_iter()
        .map(|skill| (skill.name, skill.path))
        .collect();
    let design = join(
        &bucket,
        &[
            "0f6a7c9e-1111-4222-8333-444444444444~g2",
            "skills",
            "design-critique",
            "SKILL.md",
        ],
    );
    let pstack = join(&bucket, &["pstack", "skills", "poteto-mode", "SKILL.md"]);
    assert_eq!(
        paths,
        [
            ("design:design-critique".to_string(), path_string(&design)),
            ("pstack:poteto-mode".to_string(), path_string(&pstack)),
        ]
    );
    let relocated = path_string(&config_dir.join("relocated-cache"));
    assert_eq!(
        names(&discover(&[(
            "CLAUDE_CODE_PLUGIN_CACHE_DIR",
            relocated.as_str()
        )])),
        ["design:design-critique", "pstack:poteto-mode"]
    );
    assert_eq!(
        names(&discover(&[
            ("CLAUDE_CODE_OAUTH_TOKEN", "token"),
            (
                "CLAUDE_CODE_ACCOUNT_UUID",
                "77777777-8888-4999-aaaa-bbbbbbbbbbbb"
            ),
        ])),
        [
            "design:design-critique-other-account",
            "pstack:poteto-mode-other-account"
        ]
    );
    write(
        &config_dir.join("settings.json"),
        r#"{"enabledPlugins":{"pstack@synced":false}}"#,
    );
    assert_eq!(names(&discover(&[])), ["design:design-critique"]);
    write(
        &config_dir.join("settings.json"),
        r#"{"syncClaudeAiPlugins":false}"#,
    );
    assert_eq!(discover(&[]), []);
}

#[test]
fn gives_a_synced_namespace_to_an_installed_plugin_then_the_first_synced_row() {
    let fixture = Fixture::new();
    let config_dir = fixture.root.clone();
    let bucket_name = format!("{ORGANIZATION}_unbound");
    let synced = join(&config_dir, &["plugins", "synced"]);
    let bucket = synced.join(&bucket_name);
    for (directory, prefix, skill) in [
        ("pstack", Some("pstack"), "poteto-mode"),
        ("pstack-copy", Some("pstack"), "copied"),
        ("tools", Some("tools"), "synced-tool"),
        ("a_b", None, "renamed"),
        ("PSTACK", Some("PSTACK"), "shouted"),
    ] {
        // Windows and macOS would merge `PSTACK` into `pstack`; its manifest row stays.
        if directory == "PSTACK" && bucket.join(directory).exists() {
            continue;
        }
        write_skill(&join(&bucket, &[directory, "skills"]), skill, "# Synced");
        if let Some(prefix) = prefix {
            write_manifest(
                &bucket.join(directory),
                &json!({ "name": prefix }).to_string(),
            );
        }
    }
    let rows: Vec<Value> = ["pstack", "pstack-copy", "tools", "a:b. ", "PSTACK", "no-id"]
        .iter()
        .enumerate()
        .map(|(index, name)| {
            if *name == "no-id" {
                json!({ "name": name })
            } else {
                json!({ "pluginId": format!("plugin_0{index}"), "name": name })
            }
        })
        .collect();
    write_json(&bucket.join("manifest.json"), &json!({ "plugins": rows }));
    write(&synced.join(format!(".bucket-{bucket_name}")), "");
    let installed = join(&config_dir, &["plugins", "cache", "shop", "tools"]);
    write_skill(&installed.join("skills"), "installed-tool", "# Installed");
    write_json(
        &join(&config_dir, &["plugins", "installed_plugins.json"]),
        &json!({ "plugins": {
            "tools@shop": [{ "scope": "user", "installPath": path_string(&installed) }],
            "pstack@shop": [{
                "scope": "user",
                "installPath": path_string(&config_dir.join("missing")),
            }],
        } }),
    );
    let listed = |enabled: bool| {
        write_json(
            &config_dir.join("settings.json"),
            &json!({ "enabledPlugins": { "tools@shop": enabled, "pstack@shop": true } }),
        );
        fixture.discover_with(
            &config_dir,
            None,
            None,
            &[
                ("CLAUDE_CODE_ORGANIZATION_UUID", ORGANIZATION),
                ("CLAUDE_CODE_ACCOUNT_UUID", "not-a-uuid"),
            ],
        )
    };

    assert_eq!(
        names(&listed(true)),
        ["a_b:renamed", "pstack:poteto-mode", "tools:installed-tool"]
    );
    assert_eq!(
        names(&listed(false)),
        ["a_b:renamed", "pstack:poteto-mode", "tools:synced-tool"]
    );
    write_skill(&join(&bucket, &["no-id", "skills"]), "unlisted", "# Synced");
    let skills = fixture.discover_with(
        &config_dir,
        None,
        None,
        &[("CLAUDE_CODE_ORGANIZATION_UUID", ORGANIZATION)],
    );
    assert!(!names(&skills).contains(&"no-id:unlisted"));
}

#[test]
fn hides_synced_plugins_from_local_settings_but_not_shared_project_settings() {
    let fixture = Fixture::new();
    let config_dir = fixture.join(&["claude-home"]);
    let workspace = fixture.join(&["workspace"]);
    let bucket_name = format!("{ORGANIZATION}_{ACCOUNT}");
    let synced = join(&config_dir, &["plugins", "synced"]);
    write_skill(
        &join(&synced, &[&bucket_name, "pstack", "skills"]),
        "poteto-mode",
        "# S",
    );
    write(
        &join(&synced, &[&bucket_name, "manifest.json"]),
        r#"{"plugins":[{"pluginId":"plugin_01pstack","name":"pstack"}]}"#,
    );
    write(&synced.join(format!(".bucket-{bucket_name}")), "");
    write(
        &join(&workspace, &[".claude", "settings.json"]),
        r#"{"syncClaudeAiPlugins":false}"#,
    );
    let account = "66666666-7777-4888-9999-AAAAAAAAAAAA";
    let discover = || {
        fixture.discover_with(
            &config_dir,
            None,
            Some(&workspace),
            &[
                ("CLAUDE_CODE_ORGANIZATION_UUID", ORGANIZATION),
                ("CLAUDE_CODE_ACCOUNT_UUID", account),
            ],
        )
    };
    assert_eq!(names(&discover()), ["pstack:poteto-mode"]);
    write(
        &join(&workspace, &[".claude", "settings.local.json"]),
        r#"{"syncClaudeAiPlugins":false}"#,
    );
    assert_eq!(discover(), []);
}

#[test]
fn discovers_inline_plugins_from_plugin_dirs_over_installed_namesakes() {
    let fixture = Fixture::new();
    let workspace = fixture.root.clone();
    let config_dir = workspace.join("config");
    let named = workspace.join("named");
    let unnamed = workspace.join("unnamed");
    let inherited = workspace.join("inherited");
    let muted = workspace.join("muted");
    let installed = workspace.join("installed-acme");
    write_manifest(&named, r#"{"name":"acme"}"#);
    write_skill(
        &named.join("skills"),
        "qa",
        "---\ndescription: QA a ticket\n---\n",
    );
    write_skill(&installed.join("skills"), "old", "# Old");
    write_skill(&unnamed.join("skills"), "lint", "# Lint");
    write_skill(&muted.join("skills"), "hidden", "# Hidden");
    let quiet = workspace.join("quiet");
    write_manifest(&quiet, r#"{"name":"quiet","defaultEnabled":false}"#);
    write_skill(&quiet.join("skills"), "hush", "# Hush");
    let bundle = workspace.join("bundle");
    write_manifest(&bundle.join("tools"), r#"{"name":"tools"}"#);
    write_skill(&join(&bundle, &["tools", "skills"]), "fmt", "# Fmt");
    write_skill(&join(&bundle, &["loose", "skills"]), "ignored", "# Ignored");
    write_skill(&inherited.join("skills"), "stale", "# Stale");
    write_skill(
        &join(&workspace, &["relative", "skills"]),
        "skipped",
        "# Skipped",
    );
    write_json(
        &join(&config_dir, &["plugins", "installed_plugins.json"]),
        &json!({ "plugins": {
            "acme@shop": [{ "scope": "user", "installPath": path_string(&installed) }],
        } }),
    );
    let directories = [
        path_string(&named),
        "relative".to_string(),
        format!(" {} ", path_string(&unnamed)),
        path_string(&muted),
        path_string(&quiet),
        path_string(&bundle),
    ]
    .join(";");
    write_json(
        &config_dir.join("settings.json"),
        &json!({
            "enabledPlugins": { "acme@shop": true, "muted@inline": false },
            "env": { "CLAUDE_CODE_PLUGIN_DIRS": directories },
        }),
    );

    let inherited_path = path_string(&inherited);
    let skills = fixture.discover_with(
        &config_dir,
        None,
        Some(&workspace),
        &[("CLAUDE_CODE_PLUGIN_DIRS", &inherited_path)],
    );
    assert_eq!(
        summaries(&skills),
        [
            ("acme:qa", "user", Some("QA a ticket")),
            ("tools:fmt", "user", None),
            ("unnamed:lint", "user", None),
        ]
    );

    // Managed enabledPlugins entries lock their plugin name against inline copies.
    let program_files = workspace.join("program-files");
    write(
        &join(&program_files, &["ClaudeCode", "managed-settings.json"]),
        r#"{"enabledPlugins":{"acme@shop":true}}"#,
    );
    let both = [path_string(&named), path_string(&unnamed)].join(";");
    let program_files = path_string(&program_files);
    let empty = workspace.join("empty");
    let managed = fixture.discover_with(
        &empty,
        None,
        Some(&workspace),
        &[
            ("CLAUDE_CODE_PLUGIN_DIRS", &both),
            ("ProgramFiles", &program_files),
        ],
    );
    assert_eq!(names(&managed), ["unnamed:lint"]);
    let stale = fixture.discover_with(
        &empty,
        None,
        Some(&workspace),
        &[("CLAUDE_CODE_PLUGIN_DIRS", &inherited_path)],
    );
    assert_eq!(names(&stale), ["inherited:stale"]);
}

#[test]
fn discovers_inline_plugins_from_plugin_dir_launch_args() {
    let fixture = Fixture::new();
    let workspace = fixture.root.clone();
    let config_dir = workspace.join("config");
    let named = workspace.join("named");
    write_manifest(&named, r#"{"name":"acme"}"#);
    write_skill(
        &named.join("skills"),
        "qa",
        "---\ndescription: QA a ticket\n---\n",
    );
    write_skill(&join(&workspace, &["local", "skills"]), "lint", "# Lint");
    let bundle = workspace.join("bundle");
    write_manifest(&bundle.join("tools"), r#"{"name":"tools"}"#);
    write_skill(&join(&bundle, &["tools", "skills"]), "fmt", "# Fmt");
    write_skill(
        &join(&workspace, &["muted", "skills"]),
        "hidden",
        "# Hidden",
    );
    write(
        &config_dir.join("settings.json"),
        r#"{"enabledPlugins":{"muted@inline":false}}"#,
    );

    let launch_args = format!(
        "--plugin-dir {} --plugin-dir=local --model sonnet --plugin-dir {} --plugin-dir muted",
        path_string(&named),
        path_string(&bundle)
    );
    let skills = fixture.discover_with(&config_dir, Some(&launch_args), Some(&workspace), &[]);
    assert_eq!(
        summaries(&skills),
        [
            ("acme:qa", "user", Some("QA a ticket")),
            ("local:lint", "user", None),
            ("tools:fmt", "user", None),
        ]
    );
    // Without a cwd, a relative --plugin-dir has nothing to resolve against.
    assert_eq!(
        names(&fixture.discover_with(&config_dir, Some(&launch_args), None, &[])),
        ["acme:qa", "tools:fmt"]
    );
}

#[test]
fn discovers_user_and_project_skills_with_frontmatter_metadata() {
    let fixture = Fixture::new();
    let config_dir = fixture.join(&["claude-home"]);
    let workspace = fixture.join(&["workspace"]);
    write_skill(
        &config_dir.join("skills"),
        "codex-review",
        "---\nname: codex-review\ndescription: Ask Codex for a review.\n---\n\n# Body",
    );
    write_skill(
        &join(&workspace, &[".claude", "skills"]),
        "deploy",
        "---\nname: deploy\ndescription: Deploy the app.\n---\n\n# Deploy",
    );

    assert_eq!(
        fixture.discover(&config_dir, Some(&workspace)),
        [
            skill(
                "codex-review",
                &join(&config_dir, &["skills", "codex-review", "SKILL.md"]),
                "user",
                Some("Ask Codex for a review."),
            ),
            skill(
                "deploy",
                &join(&workspace, &[".claude", "skills", "deploy", "SKILL.md"]),
                "project",
                Some("Deploy the app."),
            ),
        ]
    );
}

#[test]
fn discovers_skills_from_the_settings_launch_argument_file_with_claude_precedence() {
    let fixture = Fixture::new();
    let config_dir = fixture.join(&["claude-home"]);
    let plugin = join(&config_dir, &["plugins", "cache", "shop", "work", "1.0.0"]);
    write_skill(&plugin.join("skills"), "deploy", "# Deploy");
    write_json(
        &join(&config_dir, &["plugins", "installed_plugins.json"]),
        &json!({ "plugins": {
            "work@shop": [{ "scope": "user", "installPath": path_string(&plugin) }],
        } }),
    );
    let settings_path = fixture.join(&["work-settings.json"]);
    write(&settings_path, r#"{"enabledPlugins":{"work@shop":true}}"#);
    let launch_args = format!("--settings '{}'", path_string(&settings_path));
    assert_eq!(
        names(&fixture.discover_with(&config_dir, Some(&launch_args), None, &[])),
        ["work:deploy"]
    );

    // --settings outranks the project's local file and yields to managed policy.
    let workspace = fixture.join(&["workspace"]);
    write(
        &join(&workspace, &[".claude", "settings.local.json"]),
        r#"{"enabledPlugins":{"work@shop":false}}"#,
    );
    assert_eq!(
        names(&fixture.discover_with(&config_dir, Some(&launch_args), Some(&workspace), &[])),
        ["work:deploy"]
    );
    let program_files = fixture.join(&["ProgramFiles"]);
    write(
        &join(&program_files, &["ClaudeCode", "managed-settings.json"]),
        r#"{"enabledPlugins":{"work@shop":false}}"#,
    );
    let program_files = path_string(&program_files);
    let environment = [("ProgramFiles", program_files.as_str())];
    assert_eq!(
        fixture.discover_with(
            &config_dir,
            Some(&launch_args),
            Some(&workspace),
            &environment
        ),
        []
    );
}

#[test]
fn applies_skill_overrides_from_inline_settings_launch_argument() {
    let fixture = Fixture::new();
    let config_dir = fixture.join(&["claude-home"]);
    write_skill(&config_dir.join("skills"), "review", "# Review");
    let settings_path = fixture.join(&["work-settings.json"]);
    write(&settings_path, r#"{"skillOverrides":{"review":"off"}}"#);
    let launch_args = format!("--settings '{}'", path_string(&settings_path));
    assert_eq!(
        enablement(&fixture.discover_with(&config_dir, Some(&launch_args), None, &[])),
        [("review", false)]
    );
    assert_eq!(
        enablement(&fixture.discover_with(
            &config_dir,
            Some("--settings '{\"skillOverrides\":{\"review\":\"on\"}}'"),
            None,
            &[]
        )),
        [("review", true)]
    );
}

#[test]
fn discovers_skills_from_the_instances_add_dir_launch_args() {
    let fixture = Fixture::new();
    let config_dir = fixture.join(&["claude-home"]);
    let workspace = fixture.join(&["workspace"]);
    let extra_dir = workspace.join("extra skills");
    mkdir(&workspace);
    write_skill(
        &join(&extra_dir, &[".claude", "skills"]),
        "demo",
        "---\ndescription: From an additional directory.\n---",
    );
    let discover = |launch_args: &str, cwd: Option<&Path>| {
        fixture.discover_with(&config_dir, Some(launch_args), cwd, &[])
    };

    assert_eq!(fixture.discover(&config_dir, Some(&workspace)), []);
    let extra = path_string(&extra_dir);
    for launch_args in [
        format!("--add-dir \"{extra}\""),
        format!("--add-dir=\"{extra}\""),
        "--add-dir \"extra skills\"".to_string(),
        "--add-dir=\"extra skills\"".to_string(),
        format!("--add-dir missing --add-dir \"{extra}\""),
        format!("--add-dir \"{extra}\" --add-dir missing"),
        format!("--add-dir missing \"{extra}\""),
    ] {
        let expected = skill(
            "demo",
            &join(&extra_dir, &[".claude", "skills", "demo", "SKILL.md"]),
            "project",
            Some("From an additional directory."),
        );
        assert_eq!(
            discover(&launch_args, Some(&workspace)),
            [expected],
            "{launch_args}"
        );
    }
    let launch_args = format!("--add-dir \"{extra}\"");
    let skills = discover(&launch_args, Some(&workspace));
    assert_eq!(
        dispatch("$demo", &skills),
        Some(ClaudeSkillDispatch {
            leading_text: None,
            command_text: "/demo".to_string(),
        })
    );
    write_skill(
        &join(&workspace, &[".claude", "skills"]),
        "demo",
        "---\ndescription: Project copy.\n---",
    );
    let project = discover(&launch_args, Some(&workspace));
    assert_eq!(project[0].description.as_deref(), Some("Project copy."));
    for launch_args in ["--add-dir", "--add-dir=\"\"", "--add-dir \"extra skills\""] {
        assert_eq!(discover(launch_args, None), []);
    }
}

#[test]
fn prefers_managed_then_user_skills_on_collisions_even_with_a_stray_agents_copy() {
    let fixture = Fixture::new();
    let config_dir = fixture.join(&["claude-home"]);
    let workspace = fixture.join(&["workspace"]);
    write_skill(
        &config_dir.join("skills"),
        "deploy",
        "---\nname: deploy\ndescription: User deploy.\n---",
    );
    write_skill(
        &join(&workspace, &[".agents", "skills"]),
        "deploy",
        "---\nname: deploy\ndescription: Agents deploy.\n---",
    );
    write_skill(
        &join(&workspace, &[".claude", "skills"]),
        "deploy",
        "---\nname: deploy\ndescription: Claude deploy.\n---",
    );

    let skills = fixture.discover(&config_dir, Some(&workspace));
    assert_eq!(
        skills,
        [skill(
            "deploy",
            &join(&config_dir, &["skills", "deploy", "SKILL.md"]),
            "user",
            Some("User deploy."),
        )]
    );

    let program_files = fixture.join(&["Program Files"]);
    let program_data = fixture.join(&["ProgramData"]);
    write_skill(
        &join(&program_data, &["ClaudeCode", ".claude", "skills"]),
        "legacy-only",
        "# Legacy skills must not be discovered",
    );
    write(
        &join(&program_data, &["ClaudeCode", "managed-settings.json"]),
        r#"{"skillOverrides":{"deploy":"off"}}"#,
    );
    let data = path_string(&program_data);
    let files = path_string(&program_files);
    let discover = |environment: &[(&str, &str)]| {
        fixture.discover_with(&config_dir, None, Some(&workspace), environment)
    };
    let disabled: Vec<ServerProviderSkill> = skills
        .iter()
        .map(|skill| ServerProviderSkill {
            enabled: false,
            ..skill.clone()
        })
        .collect();
    for candidate in [None, Some(""), Some(files.as_str())] {
        let mut environment = vec![("PROGRAMDATA", data.as_str())];
        if let Some(candidate) = candidate {
            environment.push(("ProgramFiles", candidate));
        }
        assert_eq!(discover(&environment), disabled);
    }
    write_skill(
        &join(&program_files, &["ClaudeCode", ".claude", "skills"]),
        "deploy",
        "---\nname: deploy\ndescription: Managed deploy.\n---",
    );
    write(
        &config_dir.join("settings.json"),
        r#"{"skillOverrides":{"deploy":"off"}}"#,
    );
    write(
        &join(&program_files, &["ClaudeCode", "managed-settings.json"]),
        r#"{"skillOverrides":{"deploy":"on"}}"#,
    );
    let managed = discover(&[("ProgramFiles", &files), ("PROGRAMDATA", &data)]);
    let expected = skill(
        "deploy",
        &join(
            &program_files,
            &["ClaudeCode", ".claude", "skills", "deploy", "SKILL.md"],
        ),
        "user",
        Some("Managed deploy."),
    );
    assert_eq!(managed, [expected]);
    let padded = format!(" {files} ");
    assert_eq!(
        discover(&[("PROGRAMFILES", &padded), ("PROGRAMDATA", &data)]),
        managed
    );
}

#[test]
fn recovers_colon_bearing_descriptions_with_invocation_metadata_intact() {
    let fixture = Fixture::new();
    let config_dir = fixture.join(&["claude-home"]);
    for (description, comment) in [
        (
            "Browser automation + AI test authoring via kane-cli: run browser objectives, ...",
            "",
        ),
        (
            "Read C:\\skills\\guide#tag: continue with \"quoted\".",
            " # trailing: comment",
        ),
    ] {
        write_skill(
            &config_dir.join("skills"),
            "kane-cli",
            &format!(
                "---\nname: frontmatter-alias\ndescription: {description}{comment}\nallowed-tools: [Read, Write]\ndisable-model-invocation: yes\nuser-invocable: no\n---"
            ),
        );
        let mut expected = skill(
            "kane-cli",
            &join(&config_dir, &["skills", "kane-cli", "SKILL.md"]),
            "user",
            Some(description),
        );
        expected.user_invocation_only = Some(true);
        expected.user_invocable = Some(false);
        assert_eq!(fixture.discover(&config_dir, None), [expected]);
    }
}

#[test]
fn falls_back_to_the_directory_name_and_skips_malformed_frontmatter() {
    let fixture = Fixture::new();
    let config_dir = fixture.join(&["claude-home"]);
    let skills_dir = config_dir.join("skills");
    write_skill(&skills_dir, "no-frontmatter", "# Just a heading\n");
    for (directory_name, field) in [
        ("broken-yaml", "name: [unclosed"),
        ("broken-tools", "allowed-tools: [Read, Write"),
        ("broken-quoted", "name: \"unclosed: text"),
    ] {
        write_skill(
            &skills_dir,
            directory_name,
            &format!("---\ndescription: Run: browser objectives.\n{field}\n---"),
        );
    }
    write(&skills_dir.join("README.md"), "not a skill");

    let skills = fixture.discover(&config_dir, None);
    // Claude falls back to directory names without frontmatter, but skips malformed frontmatter.
    assert_eq!(names(&skills), ["no-frontmatter"]);
    assert_eq!(skills[0].description, None);
}

#[test]
fn honors_claude_config_dir_from_the_environment_when_home_path_is_unset() {
    let fixture = Fixture::new();
    let environment_config_dir = fixture.join(&["env-config"]);
    write_skill(
        &environment_config_dir.join("skills"),
        "env-skill",
        "---\nname: env-skill\ndescription: From env config dir.\n---",
    );
    let config = path_string(&environment_config_dir);
    let environment = [("CLAUDE_CONFIG_DIR", config.as_str())];
    let skills = fixture.discover_with(Path::new(""), None, None, &environment);
    assert_eq!(names(&skills), ["env-skill"]);

    let explicit_home = fixture.join(&["explicit-home"]);
    write_skill(
        &explicit_home.join("skills"),
        "explicit-skill",
        "---\nname: explicit-skill\n---",
    );
    let explicit = fixture.discover_with(&explicit_home, None, None, &environment);
    assert_eq!(names(&explicit), ["explicit-skill"]);
}

#[test]
fn resolves_a_relative_claude_config_dir_against_the_workspace_cwd() {
    let fixture = Fixture::new();
    let workspace = fixture.join(&["workspace"]);
    // The CLI resolves relative CLAUDE_CONFIG_DIR against workspace cwd.
    write_skill(
        &join(&workspace, &["relative-config", "skills"]),
        "relative-skill",
        "---\nname: relative-skill\n---",
    );
    let skills = fixture.discover_with(
        Path::new(""),
        None,
        Some(&workspace),
        &[("CLAUDE_CONFIG_DIR", "relative-config")],
    );
    assert_eq!(names(&skills), ["relative-skill"]);
    assert_eq!(skills[0].scope, "user");
}

fn write_named_skills(config_dir: &Path, names: &[&str]) {
    for name in names {
        write_skill(
            &config_dir.join("skills"),
            name,
            &format!("---\nname: {name}\n---\n\n# Body"),
        );
    }
}

#[test]
fn disables_skills_switched_off_by_skill_overrides() {
    let fixture = Fixture::new();
    let config_dir = fixture.join(&["claude-home"]);
    let workspace = fixture.join(&["workspace"]);
    write_named_skills(&config_dir, &["kept", "off-by-user", "off-by-project"]);
    write(
        &config_dir.join("settings.json"),
        r#"{ "skillOverrides": { "off-by-user": "off", "kept": "on" } }"#,
    );
    write(
        &join(&workspace, &[".claude", "settings.json"]),
        r#"{ "skillOverrides": { "off-by-project": "off" } }"#,
    );
    assert_eq!(
        enablement(&fixture.discover(&config_dir, Some(&workspace))),
        [
            ("kept", true),
            ("off-by-project", false),
            ("off-by-user", false),
        ]
    );
}

#[test]
fn ignores_unreadable_settings_when_resolving_skill_overrides() {
    let fixture = Fixture::new();
    let config_dir = fixture.join(&["claude-home"]);
    write_named_skills(&config_dir, &["kept"]);
    write(&config_dir.join("settings.json"), "{ not json");
    assert_eq!(
        enablement(&fixture.discover(&config_dir, None)),
        [("kept", true)]
    );
}

#[test]
fn treats_a_user_invocable_only_override_like_disable_model_invocation() {
    let fixture = Fixture::new();
    let config_dir = fixture.join(&["claude-home"]);
    write_named_skills(&config_dir, &["ask-matt"]);
    write(
        &config_dir.join("settings.json"),
        r#"{ "skillOverrides": { "ask-matt": "user-invocable-only" } }"#,
    );
    let skills = fixture.discover(&config_dir, None);
    assert_eq!(enablement(&skills), [("ask-matt", true)]);
    assert_eq!(skills[0].user_invocation_only, Some(true));
}

#[test]
fn drops_every_override_in_a_file_when_one_value_is_invalid() {
    let fixture = Fixture::new();
    let config_dir = fixture.join(&["claude-home"]);
    write_named_skills(
        &config_dir,
        &["unknown-mode", "boolean-false", "sibling-off"],
    );
    // Claude ignores the entire override map when any value is an unknown string or boolean.
    write(
        &config_dir.join("settings.json"),
        r#"{ "skillOverrides": { "unknown-mode": "some-future-mode", "boolean-false": false, "sibling-off": "off" } }"#,
    );
    assert_eq!(
        enablement(&fixture.discover(&config_dir, None)),
        [
            ("boolean-false", true),
            ("sibling-off", true),
            ("unknown-mode", true),
        ]
    );
}

#[test]
fn reads_repository_root_settings_from_a_nested_workspace() {
    let fixture = Fixture::new();
    let config_dir = fixture.join(&["claude-home"]);
    let repo = fixture.join(&["repo"]);
    let workspace = join(&repo, &["packages", "app"]);
    write_named_skills(
        &config_dir,
        &["root-off", "root-off-cwd-on", "cwd-off-root-on"],
    );
    mkdir(&repo.join(".git"));
    // The CLI ignores the root's plain settings.json from a nested cwd.
    write(
        &join(&repo, &[".claude", "settings.json"]),
        r#"{ "skillOverrides": { "cwd-off-root-on": "off" } }"#,
    );
    // The root local file outranks the workspace local file, as in the CLI.
    write(
        &join(&repo, &[".claude", "settings.local.json"]),
        r#"{ "skillOverrides": { "root-off": "off", "root-off-cwd-on": "off", "cwd-off-root-on": "on" } }"#,
    );
    write(
        &join(&workspace, &[".claude", "settings.local.json"]),
        r#"{ "skillOverrides": { "root-off-cwd-on": "on", "cwd-off-root-on": "off" } }"#,
    );
    assert_eq!(
        enablement(&fixture.discover(&config_dir, Some(&workspace))),
        [
            ("cwd-off-root-on", true),
            ("root-off", false),
            ("root-off-cwd-on", false),
        ]
    );
}

#[test]
fn ignores_ancestor_settings_outside_a_repository() {
    let fixture = Fixture::new();
    let config_dir = fixture.join(&["claude-home"]);
    let parent = fixture.join(&["not-a-repo"]);
    let workspace = parent.join("workspace");
    write_named_skills(&config_dir, &["kept"]);
    mkdir(&workspace);
    write(
        &join(&parent, &[".claude", "settings.local.json"]),
        r#"{ "skillOverrides": { "kept": "off" } }"#,
    );
    assert_eq!(
        enablement(&fixture.discover(&config_dir, Some(&workspace))),
        [("kept", true)]
    );
}

fn probe_alias_enablement(overrides: &str) -> Vec<(String, bool)> {
    let fixture = Fixture::new();
    let config_dir = fixture.join(&["claude-home"]);
    write_skill(
        &config_dir.join("skills"),
        "probe-alias",
        "---\nname: probe-alias-frontmatter\n---\n\n# Body",
    );
    write(&config_dir.join("settings.json"), overrides);
    fixture
        .discover(&config_dir, None)
        .into_iter()
        .map(|skill| (skill.name, skill.enabled))
        .collect()
}

#[test]
fn identifies_a_skill_by_its_directory() {
    assert_eq!(
        probe_alias_enablement(r#"{ "skillOverrides": { "probe-alias-frontmatter": "off" } }"#),
        [("probe-alias".to_string(), true)]
    );
}

// regression: #9128 skills picked from the composer did not run
#[test]
fn switches_a_skill_off_by_its_directory_name() {
    assert_eq!(
        probe_alias_enablement(r#"{ "skillOverrides": { "probe-alias": "off" } }"#),
        [("probe-alias".to_string(), false)]
    );
}

#[test]
fn accepts_the_yaml_11_boolean_spellings() {
    let fixture = Fixture::new();
    let config_dir = fixture.join(&["claude-home"]);
    let skills_dir = config_dir.join("skills");
    for (directory, field) in [
        ("user-only-yes", "disable-model-invocation: yes"),
        ("agent-only-no", "user-invocable: no"),
        ("plain-off", "disable-model-invocation: off"),
    ] {
        write_skill(
            &skills_dir,
            directory,
            &format!("---\n{field}\n---\n\n# Body"),
        );
    }
    let flags: Vec<(String, bool, bool)> = fixture
        .discover(&config_dir, None)
        .into_iter()
        .map(|skill| {
            (
                skill.name,
                skill.user_invocation_only == Some(true),
                skill.user_invocable == Some(false),
            )
        })
        .collect();
    assert_eq!(
        flags,
        [
            ("agent-only-no".to_string(), false, true),
            ("plain-off".to_string(), false, false),
            ("user-only-yes".to_string(), true, false),
        ]
    );
}
