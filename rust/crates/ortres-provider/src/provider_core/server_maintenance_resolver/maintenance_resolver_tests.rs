//! The cases of `packages/provider-core/src/server/maintenanceResolver.test.ts` that the parts'
//! own tests leave out. They look up real temporary files and script the spawned commands.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ortres_types::server::{ServerProvider, ServerProviderVersionAdvisory};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::{Notify, oneshot};

use super::is_win_get_claude_command_path::{
    BoxFuture, HomebrewKind, HomebrewOwnership, HostResolverServices, ProbeOutput,
    ResolvedMaintenance, ResolverServices, Services, homebrew_ownership_from_command_path,
    parse_chocolatey_latest_version, parse_homebrew_latest_version, path_join,
};
use super::make_cached_provider_maintenance_resolution::{
    RegistryClient, VersionAdvisoryInput, create_provider_version_advisory,
    enrich_provider_snapshot_with_version_advisory, invalidate_latest_provider_version,
    make_cached_provider_maintenance_resolution, resolve_latest_provider_version,
};
use super::npm_prefix::{
    NativeUpdateHooks, PackageManagedProviderMaintenanceResolver,
    make_package_managed_provider_maintenance_resolver,
    resolve_package_managed_provider_maintenance, resolve_provider_maintenance_capabilities_effect,
};
use super::*;
use crate::provider_core::server_maintenance::ProviderMaintenanceCommandAction as Action;
use crate::provider_core::server_provider_latest_versions::{self, ProviderLatestVersions};

const PACKAGE: &str = "@example/package-tool";
const NATIVE_PACKAGE: &str = "@example/native-package-tool";
const NPM_PACKAGE_DIR: &str = "lib/node_modules/@example/package-tool";
const PNPM_PACKAGE_DIR: &str = ".local/share/pnpm/global/5/node_modules/@example/package-tool";

enum Answer {
    Exit(String, i64),
    Hang,
    Refused,
}

fn prints(text: impl Into<String>) -> Answer {
    Answer::Exit(text.into(), 0)
}

type OnSpawn = dyn Fn(&str, &[String]) -> Answer + Send + Sync;
type Calls = Arc<Mutex<Vec<Vec<String>>>>;

/// The host's files, with another platform and environment and scripted commands.
struct Scripted {
    platform: String,
    environment: HashMap<String, String>,
    /// Real paths to report without a symbolic link, which Windows may not allow.
    links: HashMap<String, String>,
    calls: Calls,
    on_spawn: Box<OnSpawn>,
}

impl Scripted {
    fn new(on_spawn: impl Fn(&str, &[String]) -> Answer + Send + Sync + 'static) -> Self {
        Self {
            platform: HostResolverServices.host_platform(),
            environment: env(&[("PATH", "")]),
            links: HashMap::new(),
            calls: Calls::default(),
            on_spawn: Box::new(on_spawn),
        }
    }

    fn on(mut self, platform: &str) -> Self {
        self.platform = platform.to_string();
        self
    }

    fn host_path(mut self, path: &str) -> Self {
        self.environment = env(&[("PATH", path)]);
        self
    }

    fn link(mut self, link: &str, target: &str) -> Self {
        self.links.insert(link.to_string(), target.to_string());
        self
    }

    fn done(self) -> Services {
        Arc::new(self)
    }

    fn recorded(self) -> (Services, Calls) {
        let calls = self.calls.clone();
        (Arc::new(self), calls)
    }
}

fn no_spawn() -> Scripted {
    Scripted::new(|_, _| Answer::Refused)
}

impl ResolverServices for Scripted {
    fn host_platform(&self) -> String {
        self.platform.clone()
    }
    fn host_environment(&self) -> HashMap<String, String> {
        self.environment.clone()
    }
    fn resolve_command_path(&self, command: &str, env: &HashMap<String, String>) -> Option<String> {
        ortres_shared::shell::resolve_command_path_on(&self.platform, command, env)
    }
    fn exists(&self, path: &str) -> bool {
        HostResolverServices.exists(path)
    }
    fn file_size(&self, path: &str) -> Option<u64> {
        HostResolverServices.file_size(path)
    }
    fn read_file_string(&self, path: &str) -> Option<String> {
        HostResolverServices.read_file_string(path)
    }
    fn real_path(&self, path: &str) -> Option<String> {
        self.links
            .get(path)
            .cloned()
            .or_else(|| HostResolverServices.real_path(path))
    }
    fn spawn(
        &self,
        command: &str,
        args: &[String],
        _env: &HashMap<String, String>,
    ) -> BoxFuture<Result<ProbeOutput, String>> {
        let mut call = vec![command.to_string()];
        call.extend_from_slice(args);
        self.calls.lock().unwrap().push(call);
        let answer = (self.on_spawn)(command, args);
        Box::pin(async move {
            match answer {
                Answer::Exit(stdout, exit_code) => Ok(ProbeOutput {
                    stdout: stdout.into_bytes(),
                    exit_code,
                }),
                Answer::Hang => std::future::pending().await,
                Answer::Refused => Err("no process should start here".to_string()),
            }
        })
    }
    fn probe_timeout(&self) -> Duration {
        Duration::from_millis(200)
    }
}

/// The npm registry; `None` never finishes its answer.
struct Registry(Option<&'static str>);

impl RegistryClient for Registry {
    fn get(&self, _url: String, _accept: &'static str) -> BoxFuture<Result<(u16, String), String>> {
        let body = self.0;
        Box::pin(async move {
            match body {
                Some(body) => Ok((200, body.to_string())),
                None => std::future::pending().await,
            }
        })
    }
    fn deadline(&self) -> Duration {
        Duration::from_millis(20)
    }
}

struct NoRegistry;

impl RegistryClient for NoRegistry {
    fn get(&self, url: String, _accept: &'static str) -> BoxFuture<Result<(u16, String), String>> {
        panic!("unexpected request to {url}");
    }
}

fn no_registry() -> Arc<dyn RegistryClient> {
    Arc::new(NoRegistry)
}

fn env(entries: &[(&str, &str)]) -> HashMap<String, String> {
    entries
        .iter()
        .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
        .collect()
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_string()).collect()
}

fn definition(provider: &str, package: &str) -> PackageManagedProviderMaintenanceDefinition {
    PackageManagedProviderMaintenanceDefinition {
        provider: provider.to_string(),
        npm_package_name: package.to_string(),
        native_update: None,
        mise: None,
    }
}

fn native(args: &[&str]) -> Option<NativeUpdate> {
    Some(NativeUpdate {
        args: strings(args),
        is_command_path: None,
        requires_command_path: None,
    })
}

fn command_path_contains(segment: &'static str) -> NativeUpdateHooks {
    NativeUpdateHooks {
        is_command_path: Some(Arc::new(move |path| {
            normalize_command_path(path).contains(segment)
        })),
        env: None,
    }
}

fn package_tool() -> PackageManagedProviderMaintenanceResolver {
    make_package_managed_provider_maintenance_resolver(
        definition("packageTool", PACKAGE),
        NativeUpdateHooks::default(),
    )
}

#[cfg(unix)]
fn native_package_tool() -> PackageManagedProviderMaintenanceResolver {
    let (definition, hooks) = other_provider();
    make_package_managed_provider_maintenance_resolver(definition, hooks)
}

fn mise_tool(
    upgrade: Option<bool>,
    native_update: Option<NativeUpdate>,
) -> PackageManagedProviderMaintenanceResolver {
    let mut definition = definition("packageTool", PACKAGE);
    definition.native_update = native_update;
    definition.mise = Some(MiseProviderTool {
        tool: "package-tool".to_string(),
        upgrade,
    });
    make_package_managed_provider_maintenance_resolver(definition, NativeUpdateHooks::default())
}

type Definition = (
    PackageManagedProviderMaintenanceDefinition,
    NativeUpdateHooks,
);

fn claude() -> Definition {
    let mut definition = definition("claudeAgent", "@anthropic-ai/claude-code");
    definition.native_update = native(&["update"]);
    (definition, command_path_contains("/.local/bin/claude"))
}

fn other_provider() -> Definition {
    let mut definition = definition("nativePackageTool", NATIVE_PACKAGE);
    definition.native_update = native(&["update"]);
    (
        definition,
        command_path_contains("/.local/bin/native-package-tool"),
    )
}

async fn resolve(
    services: &Services,
    resolver: &PackageManagedProviderMaintenanceResolver,
    binary_path: &str,
    env: HashMap<String, String>,
) -> ResolvedMaintenance {
    resolve_provider_maintenance_capabilities_effect(
        services,
        resolver,
        Some(binary_path),
        Some(env),
    )
    .await
}

/// `resolveInstall`: a located command, without looking at the disk for it.
async fn resolve_install(
    services: &Services,
    (definition, hooks): &Definition,
    (resolved, real): (&str, &str),
    env: HashMap<String, String>,
) -> ResolvedMaintenance {
    let context = ProviderMaintenanceResolutionContext {
        binary_path: "claude".to_string(),
        resolved_command_path: resolved.to_string(),
        real_command_path: real.to_string(),
        env,
        platform: services.host_platform(),
    };
    resolve_package_managed_provider_maintenance(services, definition, hooks, Some(&context)).await
}

fn update(resolved: &ResolvedMaintenance) -> &Action {
    resolved.capabilities.update.as_ref().expect("an update")
}

#[cfg(unix)]
fn assert_manual_at(resolved: &ResolvedMaintenance, install_path: &str) {
    let capabilities = &resolved.capabilities;
    assert_eq!(capabilities.update, None);
    assert_eq!(capabilities.package_name.as_deref(), Some(PACKAGE));
    assert_eq!(capabilities.install_path.as_deref(), Some(install_path));
    assert_eq!(capabilities.latest_version, None);
    assert_eq!(capabilities.manual_command, None);
    assert!(resolved.lookup_latest_version.is_none());
}

fn temp_dir() -> (TempDir, String) {
    let dir = TempDir::new().unwrap();
    let root = HostResolverServices
        .real_path(dir.path().to_str().unwrap())
        .unwrap();
    (dir, root)
}

/// `path.join(root, relative)`.
fn at(root: &str, relative: &str) -> String {
    path_join(root, &relative.split('/').collect::<Vec<_>>())
}

fn write_file(path: &str, content: &str) {
    std::fs::create_dir_all(Path::new(path).parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn write_executable(path: &str) {
    write_file(path, "#!/bin/sh\n");
}

#[cfg(unix)]
fn symlink(target: &str, link: &str) {
    std::fs::create_dir_all(Path::new(link).parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[cfg(unix)]
fn link_into_package(root: &str, name: &str, package_dir: &str) -> String {
    let target = at(root, &format!("{package_dir}/bin/{name}.js"));
    write_executable(&target);
    let link = at(root, &format!("bin/{name}"));
    symlink(&target, &link);
    link
}

fn installed_package_tool() -> ServerProvider {
    serde_json::from_value(json!({
        "instanceId": "packageTool",
        "driver": "packageTool",
        "enabled": true,
        "installed": true,
        "version": "1.0.0",
        "status": "ready",
        "auth": { "status": "authenticated" },
        "checkedAt": "2026-04-10T00:00:00.000Z",
        "models": [],
        "slashCommands": [],
        "skills": [],
    }))
    .unwrap()
}

fn manual_package_tool() -> ResolvedMaintenance {
    ResolvedMaintenance::from_basic(make_manual_only_provider_maintenance_capabilities(
        ManualOnlyInput {
            provider: "packageTool".to_string(),
            package_name: Some(PACKAGE.to_string()),
            install_path: None,
            has_lookup: false,
            manual_command: None,
        },
    ))
}

async fn advise(
    versions: &ProviderLatestVersions,
    snapshot: ServerProvider,
    resolved: &ResolvedMaintenance,
    enabled: Option<bool>,
) -> ServerProviderVersionAdvisory {
    enrich_provider_snapshot_with_version_advisory(
        versions,
        &no_registry(),
        || "2026-04-11T00:00:00.000Z".to_string(),
        snapshot,
        Some(resolved),
        enabled,
    )
    .await
    .version_advisory
    .unwrap()
}

/// `[status, currentVersion, latestVersion]`.
fn summary(advisory: &ServerProviderVersionAdvisory) -> Value {
    let value = serde_json::to_value(advisory).unwrap();
    json!([
        value["status"],
        value["currentVersion"],
        value["latestVersion"]
    ])
}

#[cfg(unix)]
fn latest_seed(version: &str) -> ProviderLatestVersions {
    server_provider_latest_versions::make([
        (PACKAGE.to_string(), Some(version.to_string())),
        (NATIVE_PACKAGE.to_string(), Some(version.to_string())),
    ])
}

#[tokio::test]
async fn gives_up_on_a_registry_body_that_stalls_after_the_headers() {
    let client: Arc<dyn RegistryClient> = Arc::new(Registry(None));
    let latest = resolve_latest_provider_version(
        &ProviderLatestVersions::new(),
        &client,
        &manual_package_tool(),
    )
    .await;
    assert_eq!(latest, None);
    struct Unset;
    impl RegistryClient for Unset {
        fn get(&self, _: String, _: &'static str) -> BoxFuture<Result<(u16, String), String>> {
            Box::pin(std::future::pending())
        }
    }
    assert_eq!(Unset.deadline(), Duration::from_secs(4));
}

#[tokio::test]
async fn does_not_fetch_latest_provider_versions_when_update_checks_are_disabled() {
    let mut snapshot = installed_package_tool();
    snapshot.installed_version = Some(Some("1.1.0".to_string()));
    let advisory = advise(
        &ProviderLatestVersions::new(),
        snapshot,
        &manual_package_tool(),
        Some(false),
    )
    .await;
    assert_eq!(summary(&advisory), json!(["unknown", "1.1.0", null]));
    assert_eq!(
        advisory.checked_at.as_deref(),
        Some("2026-04-10T00:00:00.000Z")
    );
}

#[cfg(unix)]
#[tokio::test]
async fn uses_npms_registry_for_installs_it_does_not_own() {
    for (is_native, stdout, exit_code, latest) in [
        (true, r#""1.2.0""#, 0, Some("1.2.0")),
        (false, r#"["1.2.0"]"#, 0, Some("1.2.0")),
        (true, "", 1, None),
        (true, "not json", 0, None),
        (false, r#"["1.2.0", "1.3.0"]"#, 0, None),
        (false, r#""""#, 0, None),
    ] {
        let (_dir, root) = temp_dir();
        let npm = at(&root, "npm-bin/npm");
        write_executable(&npm);
        let binary = at(&root, ".local/bin/native-package-tool");
        write_executable(&binary);
        let (services, calls) =
            Scripted::new(move |_, _| Answer::Exit(stdout.to_string(), exit_code))
                .host_path(&at(&root, "npm-bin"))
                .recorded();
        let resolver = if is_native {
            native_package_tool()
        } else {
            package_tool()
        };
        let resolved = resolve(&services, &resolver, &binary, env(&[("PATH", "")])).await;
        let probes = || calls.lock().unwrap().len();
        let versions = latest_seed("9.9.9");

        advise(&versions, installed_package_tool(), &resolved, Some(false)).await;
        assert_eq!(probes(), 0);
        let advisory = advise(&versions, installed_package_tool(), &resolved, None).await;
        assert_eq!(advisory.latest_version.as_deref(), latest);
        assert_eq!(probes(), 1);
        let again = resolve_latest_provider_version(&versions, &no_registry(), &resolved).await;
        assert_eq!(again.as_deref(), latest);
        assert_eq!(probes(), 1);
        invalidate_latest_provider_version(&versions, &resolved).await;
        let fresh = resolve_latest_provider_version(&versions, &no_registry(), &resolved).await;
        assert_eq!(fresh.as_deref(), latest);
        let spec = format!(
            "{}@latest",
            if is_native { NATIVE_PACKAGE } else { PACKAGE }
        );
        let call = strings(&[&npm, "view", "--global", "--json", &spec, "version"]);
        assert_eq!(*calls.lock().unwrap(), [call.clone(), call]);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn does_not_offer_a_vite_plus_update_npms_release_age_policy_will_not_install() {
    let (_dir, root) = temp_dir();
    let npm = at(&root, "npm-bin/npm");
    write_executable(&npm);
    let node = at(&root, "vite-plus-node/bin/node");
    let node_npm = at(&root, "vite-plus-node/bin/npm");
    let binary = at(&root, ".vite-plus/bin/package-tool");
    write_executable(&binary);
    let versions = ProviderLatestVersions::new();
    let mut snapshot = installed_package_tool();
    snapshot.version = Some("1.1.0".to_string());
    for (extra, packs, source, expected) in [
        (
            vec![("npm_config_min_release_age", "7")],
            "1.1.0",
            "lts",
            json!(["current", "1.1.0", "1.1.0"]),
        ),
        (
            vec![],
            "1.2.0",
            "lts",
            json!(["behind_latest", "1.1.0", "1.2.0"]),
        ),
        // Install never uses the system Node `vp env off` reports, so this asks `npm view`.
        (
            vec![
                ("npm_config_min_release_age", "7"),
                ("VP_HOME", "system-first"),
            ],
            "1.1.0",
            "system PATH",
            json!(["behind_latest", "1.1.0", "1.2.0"]),
        ),
    ] {
        let (npm, node, node_npm) = (npm.clone(), node.clone(), node_npm.clone());
        // `vp i -g` runs the npm beside Vite+'s Node; `npm view` ignores min-release-age.
        let services = Scripted::new(move |command, args| {
            prints(if command == "vp" {
                json!({ "node": { "source": source, "bin_path": node, "installed": true } })
                    .to_string()
            } else if command == npm {
                if args[0] == "view" {
                    r#""1.2.0""#.to_string()
                } else {
                    "example-package-tool-1.2.0.tgz\n".to_string()
                }
            } else if command == node_npm && args[0] == "pack" {
                format!("example-package-tool-{packs}.tgz\n")
            } else {
                String::new()
            })
        })
        .done();
        let mut variables = env(&[("PATH", &at(&root, "npm-bin"))]);
        variables.extend(env(&extra));
        let resolved = resolve(&services, &package_tool(), &binary, variables).await;
        let advisory = advise(&versions, snapshot.clone(), &resolved, None).await;
        assert_eq!(summary(&advisory), expected);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn keeps_configured_npm_registries_latest_versions_apart_for_one_install() {
    let (_dir, root) = temp_dir();
    write_executable(&at(&root, "npm-bin/npm"));
    let binary = link_into_package(&root, "package-tool", NPM_PACKAGE_DIR);
    let versions = ProviderLatestVersions::new();
    let mut probes = 0;
    let first = "https://user:private-token@first.example.test";
    let second = "https://second.example.test";
    for (registry, version, expected) in [
        (first, "1.1.0", "1.1.0"),
        (second, "2.0.0", "2.0.0"),
        (first, "1.2.0", "1.1.0"),
    ] {
        let (services, calls) = Scripted::new(move |_, _| {
            prints(json!({ PACKAGE: { "latest": version } }).to_string())
        })
        .recorded();
        let variables = env(&[
            ("PATH", &at(&root, "npm-bin")),
            ("NPM_CONFIG_REGISTRY", registry),
        ]);
        let resolved = resolve(&services, &package_tool(), &binary, variables).await;
        let key = resolved.capabilities.latest_version_cache_key.as_ref();
        assert!(!key.unwrap().contains("private-token"));
        let latest = resolve_latest_provider_version(&versions, &no_registry(), &resolved).await;
        assert_eq!(latest.as_deref(), Some(expected));
        probes += calls.lock().unwrap().len();
    }
    assert_eq!(probes, 2);
}

// Windows runs no command without an extension, so TS offers no update for this link there.
#[cfg(unix)]
#[tokio::test]
async fn pins_npm_updates_to_the_owning_global_prefix_and_the_providers_path() {
    let (_dir, root) = temp_dir();
    let link = link_into_package(&root, "package-tool", NPM_PACKAGE_DIR);
    // A version manager's Node, which only the provider's settings put on PATH.
    let provider_env = env(&[("PATH", &at(&root, "bin"))]);
    let resolved = resolve(
        &no_spawn().done(),
        &package_tool(),
        &link,
        provider_env.clone(),
    )
    .await;
    let prefix = quote_shell_word(&root, &default_platform());
    assert_eq!(
        *update(&resolved),
        Action {
            command: format!(
                "npm install -g --prefix {prefix} --allow-scripts={PACKAGE} {PACKAGE}@latest"
            ),
            executable: "npm".to_string(),
            args: strings(&[
                "install",
                "-g",
                "--prefix",
                &root,
                "--allow-scripts=@example/package-tool",
                "@example/package-tool@latest",
            ]),
            lock_key: format!("npm-global:{}", normalize_command_path(&root)),
            env: Some(provider_env),
            unset_env: Vec::new(),
        }
    );
    assert_eq!(resolved.capabilities.latest_version, Some(None));
    assert!(resolved.capabilities.latest_version_cache_key.is_some());
    assert!(resolved.lookup_latest_version.is_some());
    assert_eq!(resolved.capabilities.install_path, None);
}

fn codex(requires_command_path: bool) -> Definition {
    let mut definition = definition("codex", "@openai/codex");
    definition.native_update = Some(NativeUpdate {
        args: strings(&["update"]),
        is_command_path: None,
        requires_command_path: Some(requires_command_path),
    });
    (definition, command_path_contains("/packages/standalone/"))
}

// The Windows Codex bin junction resolves into CODEX_HOME/packages/standalone/current/bin.
#[tokio::test]
async fn recognizes_a_windows_standalone_install_through_its_junctioned_bin_dir() {
    let visible = r"C:\Users\Theo\AppData\Local\Programs\OpenAI\Codex\bin\codex.exe";
    let real = r"C:\Users\Theo\.codex\packages\standalone\releases\0.120.0-x86_64\bin\codex.exe";
    let resolved = resolve_install(
        &no_spawn().on("win32").done(),
        &codex(false),
        (visible, real),
        HashMap::new(),
    )
    .await;
    let update = update(&resolved);
    assert_eq!(update.executable, visible);
    assert_eq!(update.args, ["update"]);
    assert_eq!(update.lock_key, "codex-native");
}

#[tokio::test]
async fn keeps_an_unrecognized_install_manual_only_when_the_native_updater_requires_its_path() {
    let system = "/usr/local/lib/codex/releases/rust-v0.162.1-x86_64-unknown-linux-musl/bin/codex";
    let resolved = resolve_install(
        &no_spawn().on("linux").done(),
        &codex(true),
        ("/usr/local/bin/codex", system),
        HashMap::new(),
    )
    .await;
    assert_eq!(resolved.capabilities.update, None);
    assert_eq!(resolved.capabilities.install_path.as_deref(), Some(system));
}

#[cfg(unix)]
#[tokio::test]
async fn checks_mac_ports_ownership() {
    // A launcher outside the prefix's bin, an unreadable registry, files MacPorts does not own.
    for (npm, alias, owner) in [
        (false, true, Some("claude-code")),
        (true, false, None),
        (true, false, Some("")),
    ] {
        let (_dir, prefix) = temp_dir();
        let port = at(&prefix, "bin/port");
        write_executable(&port);
        let real = at(
            &prefix,
            if npm {
                "lib/node_modules/@anthropic-ai/claude-code/cli.js"
            } else {
                "share/claude-code/claude"
            },
        );
        let launcher = at(
            &prefix,
            if alias {
                ".local/bin/claude"
            } else {
                "bin/claude"
            },
        );
        write_executable(&real);
        write_executable(&launcher);
        let files = [launcher.clone(), real.clone()];
        let (services, calls) = Scripted::new(move |_, _| {
            let text = files
                .iter()
                .map(|file| match owner {
                    Some(owner) if !owner.is_empty() => {
                        format!("{file} is provided by: {owner}\n")
                    }
                    _ => format!("{file} is not provided by a MacPorts port.\n"),
                })
                .collect();
            Answer::Exit(text, i64::from(owner.is_none()))
        })
        .on("darwin")
        .recorded();
        let resolved = resolve_install(
            &services,
            &claude(),
            (&launcher, &real),
            env(&[("PATH", "")]),
        )
        .await;
        assert_eq!(
            *calls.lock().unwrap(),
            [strings(&[&port, "provides", &launcher, &real])]
        );
        if owner == Some("") {
            assert_eq!(
                update(&resolved).lock_key,
                format!("npm-global:{}", normalize_command_path(&prefix))
            );
        } else {
            assert_eq!(resolved.capabilities.update, None);
            assert_eq!(
                resolved.capabilities.manual_command,
                owner.map(|owner| format!("sudo port upgrade {owner}"))
            );
        }
    }
}

const USER_WINGET_LINK: &str = r"C:\Users\me\AppData\Local\Microsoft\WinGet\Links\claude.exe";
const USER_WINGET_PACKAGE: &str = r"C:\Users\me\AppData\Local\Microsoft\WinGet\Packages\Anthropic.ClaudeCode_Microsoft.Winget.Source_8wekyb3d8bbwe\claude.exe";
const MACHINE_WINGET_LINK: &str = r"C:\Program Files\WinGet\Links\claude.exe";
const MACHINE_WINGET_PACKAGE: &str = r"C:\Program Files\WinGet\Packages\Anthropic.ClaudeCode_Microsoft.Winget.Source_8wekyb3d8bbwe\claude.exe";
const NATIVE_CLAUDE: &str = r"C:\Users\me\.local\bin\claude.exe";
const CHOCOLATEY_SHIM: &str = r"C:\ProgramData\chocolatey\bin\claude.exe";
const CHOCOLATEY_PACKAGE: &str = r"C:\ProgramData\chocolatey\lib\claude-code\tools\claude.exe";

#[tokio::test]
async fn keeps_a_winget_claude_install_manual_only() {
    let shouted = USER_WINGET_PACKAGE.to_uppercase();
    for paths in [
        (USER_WINGET_LINK, USER_WINGET_PACKAGE),
        (USER_WINGET_PACKAGE, USER_WINGET_PACKAGE),
        (MACHINE_WINGET_PACKAGE, MACHINE_WINGET_PACKAGE),
        (MACHINE_WINGET_LINK, MACHINE_WINGET_LINK),
        (
            r"c:\USERS\me\appdata\local\MICROSOFT\winget\links\Claude.EXE",
            shouted.as_str(),
        ),
        (NATIVE_CLAUDE, USER_WINGET_PACKAGE),
    ] {
        let services = no_spawn().on("win32").done();
        let resolved = resolve_install(&services, &claude(), paths, HashMap::new()).await;
        assert_eq!(resolved.capabilities.update, None, "{paths:?}");
    }
}

#[tokio::test]
async fn keeps_a_chocolatey_claude_install_manual_only() {
    let root = [("ChocolateyInstall", r"D:\Tools\Choco")];
    let custom_package = r"D:\Tools\Choco\lib\claude-code\tools\claude.exe";
    for (resolved_path, real, variables) in [
        (CHOCOLATEY_SHIM, CHOCOLATEY_SHIM, env(&[])),
        (CHOCOLATEY_PACKAGE, CHOCOLATEY_PACKAGE, env(&[])),
        (
            r"D:\Tools\Choco\bin\claude.exe",
            r"D:\Tools\Choco\bin\claude.exe",
            env(&root),
        ),
        (custom_package, custom_package, env(&root)),
        (
            r"D:\Tools\Choco\bin\Claude.EXE",
            r"D:\Tools\Choco\bin\Claude.EXE",
            env(&[("ChocolateyInstall", "d:/tools/choco/")]),
        ),
        (NATIVE_CLAUDE, CHOCOLATEY_PACKAGE, env(&[])),
    ] {
        let services = no_spawn().on("win32").done();
        let resolved =
            resolve_install(&services, &claude(), (resolved_path, real), variables).await;
        let capabilities = &resolved.capabilities;
        assert_eq!(capabilities.update, None);
        assert_eq!(capabilities.install_path.as_deref(), Some(real));
        assert_eq!(capabilities.latest_version, Some(None));
        assert!(resolved.lookup_latest_version.is_some());
        assert_eq!(
            capabilities.manual_command.as_deref(),
            Some("choco upgrade claude-code")
        );
    }
}

async fn chocolatey_latest(answer: fn() -> Answer) -> (ResolvedMaintenance, Option<String>) {
    let services = Scripted::new(move |_, _| answer()).on("win32").done();
    let resolved = resolve_install(
        &services,
        &claude(),
        (CHOCOLATEY_SHIM, CHOCOLATEY_SHIM),
        HashMap::new(),
    )
    .await;
    let versions = ProviderLatestVersions::new();
    let latest = resolve_latest_provider_version(&versions, &no_registry(), &resolved).await;
    (resolved, latest)
}

#[tokio::test]
async fn reports_a_chocolatey_install_at_chocos_release_as_current() {
    let (resolved, latest) = chocolatey_latest(|| prints("claude-code|2.1.304\r\n")).await;
    let advisory = create_provider_version_advisory(VersionAdvisoryInput {
        driver: "claudeAgent",
        current_version: Some("2.1.304"),
        latest_version: latest.as_deref(),
        checked_at: None,
        maintenance_capabilities: Some(&resolved),
    });
    assert_eq!(summary(&advisory), json!(["current", "2.1.304", "2.1.304"]));
    assert_eq!(advisory.can_update, Some(Some(false)));
    assert_eq!(advisory.can_install_version, Some(false));
}

#[tokio::test]
async fn stays_unknown_when_choco_search_fails_instead_of_asking_npm() {
    let (_, latest) = chocolatey_latest(|| Answer::Exit(String::new(), 1)).await;
    assert_eq!(latest, None);
}

#[tokio::test]
async fn keeps_the_native_updater_for_installs_that_only_look_packaged() {
    let other_winget = USER_WINGET_PACKAGE.replace("ClaudeCode_", "ClaudeCodeOther_");
    let one = |path| (path, path);
    for (definition, paths, platform) in [
        (claude(), one(NATIVE_CLAUDE), "win32"),
        (claude(), one("/home/me/winget/links/claude.exe"), "linux"),
        (claude(), one(r"C:\Work\WinGet\Links\claude.exe"), "win32"),
        (
            claude(),
            one(r"C:\Work\Microsoft\WinGet\Links\claude.exe"),
            "win32",
        ),
        (
            other_provider(),
            (USER_WINGET_LINK, USER_WINGET_PACKAGE),
            "win32",
        ),
        (
            claude(),
            one(r"C:\Work\lib\claude-code\tools\claude.exe"),
            "win32",
        ),
        (claude(), one(other_winget.as_str()), "win32"),
    ] {
        let services = no_spawn().on(platform).done();
        let resolved = resolve_install(&services, &definition, paths, HashMap::new()).await;
        let update = update(&resolved);
        assert_eq!(update.executable, paths.0);
        assert_eq!(update.args, ["update"]);
        assert_eq!(update.lock_key, format!("{}-native", definition.0.provider));
    }
}

#[tokio::test]
async fn updates_a_vite_plus_global_install_with_vp() {
    for (resolved, real, platform) in [
        (
            "/Users/theo/.vite-plus/bin/claude",
            "/Users/theo/.vite-plus/current/bin/vp",
            "darwin",
        ),
        (
            "/home/theo/.local/share/vite-plus/bin/claude",
            "/home/theo/.local/share/vite-plus/current/bin/vp",
            "linux",
        ),
        (
            r"C:\Users\Theo\AppData\Local\vite-plus\bin\claude.cmd",
            r"C:\Users\Theo\AppData\Local\vite-plus\packages\@anthropic-ai\claude-code\lib\node_modules\@anthropic-ai\claude-code\cli.js",
            "win32",
        ),
    ] {
        let services = no_spawn().on(platform).done();
        let resolved =
            resolve_install(&services, &claude(), (resolved, real), HashMap::new()).await;
        let update = update(&resolved);
        assert_eq!(update.command, "vp i -g @anthropic-ai/claude-code");
        assert_eq!(update.lock_key, "vite-plus-global");
    }
}

// `vp env off` makes each shim run the next matching executable on PATH instead.
#[cfg(unix)]
#[tokio::test]
async fn updates_through_vp_only_for_the_install_the_shim_runs() {
    for (vp_home, set_vp_home, configs, vite_plus) in [
        (
            ".vite-plus",
            true,
            vec![(".vite-plus", "system_first")],
            false,
        ),
        (
            ".local/share/vite-plus",
            false,
            vec![(".config/vite-plus", "system_first")],
            false,
        ),
        (
            ".local/share/vite-plus",
            true,
            vec![
                (".local/share/vite-plus", "managed"),
                (".config/vite-plus", "system_first"),
            ],
            true,
        ),
    ] {
        let (_dir, root) = temp_dir();
        let vp_home = at(&root, vp_home);
        for (dir, shim_mode) in configs {
            write_file(
                &at(&root, &format!("{dir}/config.json")),
                &json!({ "shimMode": shim_mode }).to_string(),
            );
        }
        let shim = at(&vp_home, "bin/package-tool");
        write_executable(&shim);
        link_into_package(&at(&root, "npm"), "package-tool", NPM_PACKAGE_DIR);
        let path = format!("{}:{}", at(&vp_home, "bin"), at(&root, "npm/bin"));
        let mut variables = env(&[("PATH", &path)]);
        if set_vp_home {
            variables.insert("VP_HOME".to_string(), vp_home.clone());
        }
        let resolved = resolve_install(
            &no_spawn().on("linux").done(),
            &(
                definition("packageTool", PACKAGE),
                NativeUpdateHooks::default(),
            ),
            (&shim, &at(&vp_home, "current/bin/vp")),
            variables,
        )
        .await;
        let lock_key = &update(&resolved).lock_key;
        assert_eq!(lock_key == "vite-plus-global", vite_plus);
    }
}

#[tokio::test]
async fn keeps_project_folders_and_nix_store_installs_manual_only() {
    for (definition, resolved, real) in [
        (
            claude(),
            "/work/vite-plus/bin/claude",
            "/work/vite-plus/node_modules/@anthropic-ai/claude-code/cli.js",
        ),
        (
            claude(),
            "/home/me/.local/bin/claude",
            "/nix/store/0c2kbzqz3m0m4hcx2g7hq1n5wfs9a6xd-claude-code-with-bun/bin/claude",
        ),
        (
            other_provider(),
            "/etc/profiles/per-user/me/bin/native-package-tool",
            "/nix/store/0c2kbzqz3m0m4hcx2g7hq1n5wfs9a6xd-native-package-tool-1.0.0/bin/native-package-tool",
        ),
    ] {
        let services = no_spawn().on("linux").done();
        let resolved =
            resolve_install(&services, &definition, (resolved, real), HashMap::new()).await;
        assert_eq!(resolved.capabilities.update, None);
    }
}

#[tokio::test]
async fn proves_windows_npm_ownership_from_the_package_manifest_beside_the_shim() {
    let (_dir, root) = temp_dir();
    let shim = at(&root, "package-tool.cmd");
    write_file(&shim, "@echo off\r\n");
    write_file(
        &at(&root, "node_modules/@example/package-tool/package.json"),
        "{}",
    );
    let resolved = resolve(
        &no_spawn().on("win32").done(),
        &package_tool(),
        &shim,
        env(&[("PATH", ""), ("PATHEXT", ".COM;.EXE;.BAT;.CMD")]),
    )
    .await;
    let update = update(&resolved);
    assert_eq!(update.executable, "npm");
    assert_eq!(
        update.args[..4],
        strings(&["install", "-g", "--prefix", &root])
    );
    assert_eq!(update.args.len(), 6);

    let script = at(&root, "package-tool");
    write_executable(&script);
    let posix = resolve(
        &no_spawn().on("linux").done(),
        &package_tool(),
        &script,
        env(&[("PATH", "")]),
    )
    .await;
    assert_eq!(posix.capabilities.update, None);
}

// Windows runs no command without an extension, so TS offers no update for this link there.
#[cfg(unix)]
#[tokio::test]
async fn switches_to_pnpm_updates_when_the_real_path_lives_in_pnpms_global_store() {
    let (_dir, root) = temp_dir();
    let link = link_into_package(&root, "package-tool", PNPM_PACKAGE_DIR);
    let plain = "pnpm add -g @example/package-tool@latest";
    for (version, command) in [
        (
            Some("11.1.3\n"),
            "pnpm add -g --allow-build=@example/package-tool @example/package-tool@latest",
        ),
        (Some("10.3.0\n"), plain),
        (None, plain),
    ] {
        let (services, calls) =
            Scripted::new(move |_, _| version.map_or(Answer::Refused, prints)).recorded();
        let resolved = resolve(&services, &package_tool(), &link, env(&[("PATH", "")])).await;
        assert_eq!(update(&resolved).command, command);
        assert_eq!(update(&resolved).lock_key, "pnpm-global");
        assert_eq!(calls.lock().unwrap()[0], ["pnpm", "--version"]);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn advertises_what_pnpm_would_install() {
    let eligible = json!({ PACKAGE: { "current": "1.0.0", "latest": "1.1.0" } });
    let view = Some(r#""1.2.0""#);
    for (inherit_path, outdated, exit_code, npm_output, expected) in [
        (true, eligible.clone(), 1, view, Some("1.1.0")),
        (false, json!({}), 0, view, Some("1.0.0")),
        (false, eligible, 2, None, Some("9.9.9")),
        (false, json!({}), 2, view, Some("1.2.0")),
        (false, json!({}), 2, Some("not json"), None),
    ] {
        let (_dir, root) = temp_dir();
        let bin = at(&root, "pnpm-bin");
        write_executable(&at(&bin, "pnpm"));
        if npm_output.is_some() {
            write_executable(&at(&bin, "npm"));
        }
        let link = link_into_package(&root, "package-tool", PNPM_PACKAGE_DIR);
        let (services, calls) = Scripted::new(move |_, args| match args[0].as_str() {
            "view" => prints(npm_output.unwrap_or_default()),
            "outdated" => Answer::Exit(outdated.to_string(), exit_code),
            _ => {
                prints(json!([{ "dependencies": { PACKAGE: { "version": "1.0.0" } } }]).to_string())
            }
        })
        .host_path(if inherit_path { &bin } else { "" })
        .recorded();
        let variables = if inherit_path {
            HashMap::new()
        } else {
            env(&[("PATH", &bin)])
        };
        let resolved = resolve(&services, &package_tool(), &link, variables).await;
        let versions = latest_seed("9.9.9");
        let advisory = advise(&versions, installed_package_tool(), &resolved, None).await;
        let status = match expected {
            None => "unknown",
            Some("1.0.0") => "current",
            Some(_) => "behind_latest",
        };
        assert_eq!(summary(&advisory), json!([status, "1.0.0", expected]));
        let npm_probes = calls
            .lock()
            .unwrap()
            .iter()
            .filter(|call| call[1] == "view")
            .count();
        assert_eq!(
            npm_probes,
            usize::from(exit_code == 2 && npm_output.is_some())
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn advertises_what_npm_would_install() {
    let eligible = json!({ PACKAGE: { "current": "1.0.0", "wanted": "1.1.0", "latest": "1.1.0" } });
    let unreachable = json!({ "error": { "code": "ECONNREFUSED" } });
    for (outdated, exit_code, list_exit_code, status, latest) in [
        (eligible, 1, 0, "behind_latest", Some("1.1.0")),
        (json!({}), 0, 0, "current", Some("1.0.0")),
        (json!({}), 0, 1, "current", Some("1.0.0")),
        (unreachable, 1, 0, "unknown", None),
    ] {
        let (_dir, root) = temp_dir();
        let npm = at(&root, "npm-bin/npm");
        write_executable(&npm);
        let link = link_into_package(&root, "package-tool", NPM_PACKAGE_DIR);
        // The updater's npm comes from the provider's PATH.
        let (services, calls) = Scripted::new(move |_, args| {
            if args[0] == "outdated" {
                Answer::Exit(outdated.to_string(), exit_code)
            } else {
                let listed = json!({ "dependencies": { PACKAGE: { "version": "1.0.0" } } });
                Answer::Exit(listed.to_string(), list_exit_code)
            }
        })
        .recorded();
        let variables = env(&[("PATH", &at(&root, "npm-bin"))]);
        let resolved = resolve(&services, &package_tool(), &link, variables).await;
        let versions = latest_seed("9.9.9");
        let advisory = advise(&versions, installed_package_tool(), &resolved, None).await;
        assert_eq!(summary(&advisory), json!([status, "1.0.0", latest]));
        assert!(
            advisory
                .update_command
                .unwrap()
                .ends_with("@example/package-tool@latest")
        );
        for call in calls.lock().unwrap().iter() {
            assert_eq!(call[0], npm);
            assert_eq!(call[2..5], strings(&["-g", "--prefix", &root]));
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn asks_npm_about_every_provider_package_installed_into_the_same_global_prefix() {
    let (_dir, root) = temp_dir();
    write_executable(&at(&root, "npm-bin/npm"));
    let binary = link_into_package(&root, "package-tool", NPM_PACKAGE_DIR);
    write_file(
        &at(&root, "lib/node_modules/@example/other-tool/package.json"),
        "{}",
    );
    // Registers a second provider package; the others this file registers are not installed.
    make_package_managed_provider_maintenance_resolver(
        definition("otherTool", "@example/other-tool"),
        NativeUpdateHooks::default(),
    );
    let (services, calls) = Scripted::new(|_, args| {
        if args[0] == "outdated" {
            let outdated =
                json!({ "@example/other-tool": { "current": "1.0.0", "latest": "1.1.0" } });
            Answer::Exit(outdated.to_string(), 1)
        } else {
            prints(json!({ "dependencies": { PACKAGE: { "version": "1.0.0" } } }).to_string())
        }
    })
    .recorded();
    let variables = env(&[("PATH", &at(&root, "npm-bin"))]);
    let resolved = resolve(&services, &package_tool(), &binary, variables).await;
    let versions = ProviderLatestVersions::new();
    let latest = resolve_latest_provider_version(&versions, &no_registry(), &resolved).await;
    assert_eq!(latest.as_deref(), Some("1.0.0"));
    let args: Vec<Vec<String>> = calls
        .lock()
        .unwrap()
        .iter()
        .map(|call| call[1..].to_vec())
        .collect();
    assert_eq!(
        args,
        [
            strings(&[
                "outdated",
                "-g",
                "--prefix",
                &root,
                "--json",
                PACKAGE,
                "@example/other-tool",
            ]),
            strings(&[
                "ls", "-g", "--prefix", &root, "--depth", "0", "--json", PACKAGE,
            ]),
        ]
    );
}

#[cfg(unix)]
#[tokio::test]
async fn updates_bun_global_installs_with_bun_and_advertises_what_it_would_install() {
    for (row, expected) in [
        (
            Some("| @example/package-tool | 1.0.0   | 1.0.0  | 1.1.0 *  |"),
            "1.1.0",
        ),
        (
            Some("| @example/package-tool | 1.0.0   | 1.0.0 * | 1.0.0 * |"),
            "1.0.0",
        ),
        // bun prints only its banner both when nothing is outdated and when the registry fails.
        (None, "1.2.0"),
    ] {
        let (_dir, root) = temp_dir();
        let bin = at(&root, ".bun/bin");
        write_executable(&at(&bin, "bun"));
        write_executable(&at(&bin, "package-tool"));
        let mut lines = vec!["bun outdated v1.3.3 (274e01c7)"];
        if let Some(row) = row {
            lines.extend([
                "|-------------------------------------------------------|",
                "| Package               | Current | Update | Latest   |",
                "|-----------------------|---------|--------|----------|",
                row,
                "|-------------------------------------------------------|",
                "Note: The * indicates that version isn't true latest due to minimum release age",
            ]);
        }
        let outdated = format!("{}\n", lines.join("\n"));
        let services = Scripted::new(move |_, args| {
            prints(if args[0] == "outdated" {
                outdated.clone()
            } else {
                "node_modules (1)\n└── @example/package-tool@1.0.0\n".to_string()
            })
        })
        .on("darwin")
        .done();
        let variables = env(&[("PATH", &bin)]);
        let resolved = resolve(&services, &package_tool(), "package-tool", variables).await;
        assert_eq!(
            update(&resolved).command,
            "bun i -g @example/package-tool@latest"
        );
        assert_eq!(update(&resolved).lock_key, "bun-global");
        let versions = latest_seed("1.2.0");
        let advisory = advise(&versions, installed_package_tool(), &resolved, None).await;
        let status = if expected == "1.0.0" {
            "current"
        } else {
            "behind_latest"
        };
        assert_eq!(summary(&advisory), json!([status, "1.0.0", expected]));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn switches_to_native_updates_and_runs_the_resolved_executable() {
    let (_dir, root) = temp_dir();
    let bin = at(&root, ".local/bin");
    let native_path = at(&bin, "native-package-tool");
    write_executable(&native_path);
    let variables = env(&[
        ("PATH", &bin),
        ("MISE_SHIMS_DIR", &bin),
        ("MISE_SYSTEM_SHIMS_DIR", &bin),
    ]);
    let services = no_spawn().on("darwin").done();
    let resolver = native_package_tool();
    let resolved = resolve(&services, &resolver, "native-package-tool", variables).await;
    let capabilities = &resolved.capabilities;
    assert_eq!(capabilities.provider, "nativePackageTool");
    assert_eq!(capabilities.package_name.as_deref(), Some(NATIVE_PACKAGE));
    assert_eq!(capabilities.latest_version, None);
    assert_eq!(capabilities.install_path, None);
    assert_eq!(*update(&resolved), native_action(&native_path));
}

#[cfg(unix)]
fn native_action(path: &str) -> Action {
    Action {
        command: format!("{path} update"),
        executable: path.to_string(),
        args: strings(&["update"]),
        lock_key: "nativePackageTool-native".to_string(),
        env: None,
        unset_env: Vec::new(),
    }
}

#[cfg(unix)]
#[tokio::test]
async fn keeps_mise_owned_launchers_in_a_native_install_location_manual_only() {
    for launcher in ["wrapper", "symlink", "custom-data"] {
        let (_dir, root) = temp_dir();
        let native_path = at(&root, ".local/bin/native-package-tool");
        let mut variables = env(&[("PATH", "")]);
        if launcher == "wrapper" {
            write_file(
                &native_path,
                "#!/bin/sh\nexec mise x native-package-tool -- native-package-tool \"$@\"\n",
            );
        } else {
            let custom = launcher == "custom-data";
            let data = at(&root, if custom { "managed-tools" } else { "mise" });
            let target = at(
                &data,
                "installs/native-package-tool/1.0.0/native-package-tool",
            );
            write_executable(&target);
            symlink(&target, &native_path);
            if custom {
                variables.insert("MISE_DATA_DIR".to_string(), data);
            }
        }
        let services = no_spawn().done();
        let resolved = resolve(&services, &native_package_tool(), &native_path, variables).await;
        assert_eq!(resolved.capabilities.update, None, "{launcher}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn updates_an_npm_owned_launcher_in_a_native_install_location_with_npm() {
    let (_dir, root) = temp_dir();
    let prefix = at(&root, ".local");
    let packaged = "lib/node_modules/@example/native-package-tool/bin/native-package-tool.exe";
    write_executable(&at(&prefix, packaged));
    let launcher = at(&prefix, "bin/native-package-tool");
    symlink(&format!("../{packaged}"), &launcher);
    let services = no_spawn().done();
    let resolver = native_package_tool();
    let resolved = resolve(&services, &resolver, &launcher, env(&[("PATH", "")])).await;
    assert_npm_prefix(&resolved, &prefix);
}

fn assert_npm_prefix(resolved: &ResolvedMaintenance, prefix: &str) {
    let update = update(resolved);
    assert_eq!(update.executable, "npm");
    assert_eq!(update.args[2..4], strings(&["--prefix", prefix]));
    assert_eq!(
        update.lock_key,
        format!("npm-global:{}", normalize_command_path(prefix))
    );
}

// Windows runs no command without an extension, so TS offers no update for this link there.
#[cfg(unix)]
#[tokio::test]
async fn prefers_npm_ownership_over_the_node_keg_the_package_lives_under() {
    let (_dir, root) = temp_dir();
    let keg = at(&root, "Cellar/node/22.1.0");
    let target = at(&keg, &format!("{NPM_PACKAGE_DIR}/bin/package-tool.js"));
    write_executable(&target);
    let link = at(&root, "bin/package-tool");
    symlink(&target, &link);
    let services = no_spawn().done();
    let resolved = resolve(&services, &package_tool(), &link, env(&[("PATH", "")])).await;
    assert_npm_prefix(&resolved, &keg);
}

#[cfg(unix)]
#[tokio::test]
async fn leaves_installs_owned_by_mac_ports_to_mac_ports() {
    for (resolver, target, name) in [
        (
            package_tool(),
            "lib/node_modules/@example/package-tool/bin/package-tool.exe",
            "package-tool",
        ),
        (
            native_package_tool(),
            "share/native-package-tool/native-package-tool",
            "native-package-tool",
        ),
    ] {
        let (_dir, prefix) = temp_dir();
        write_executable(&at(&prefix, "bin/port"));
        let target = at(&prefix, target);
        write_executable(&target);
        let launcher = at(&prefix, &format!("bin/{name}"));
        symlink(&target, &launcher);
        let services = Scripted::new(|command, args| {
            prints(if command.ends_with("/port") && args[0] == "provides" {
                args[1..]
                    .iter()
                    .map(|file| format!("{file} is provided by: package-tool\n"))
                    .collect()
            } else {
                String::new()
            })
        })
        .on("darwin")
        .done();
        let variables = env(&[("PATH", &at(&prefix, "bin"))]);
        let resolved = resolve(&services, &resolver, &launcher, variables).await;
        assert_eq!(resolved.capabilities.update, None);
        assert_eq!(
            resolved.capabilities.manual_command.as_deref(),
            Some("sudo port upgrade package-tool")
        );
    }
}

fn capabilities(
    package_name: Option<&str>,
    executable: &str,
    args: &[&str],
    lock_key: &str,
    platform: &str,
) -> ProviderMaintenanceCapabilities {
    make_provider_maintenance_capabilities(MakeCapabilitiesInput {
        provider: "packageTool".to_string(),
        package_name: package_name.map(str::to_string),
        update_executable: Some(executable.to_string()),
        update_args: strings(args),
        update_lock_key: Some(lock_key.to_string()),
        update_command: None,
        platform: Some(platform.to_string()),
        env: None,
        latest_version: None,
        has_lookup: false,
    })
}

#[test]
fn quotes_copyable_command_words_the_shell_would_split() {
    let latest = "@example/package-tool@latest";
    let posix = capabilities(
        Some(PACKAGE),
        "npm",
        &[
            "install",
            "-g",
            "--prefix",
            "/Users/Jane Doe/.npm-global",
            latest,
        ],
        "npm-global",
        "darwin",
    );
    assert_eq!(
        posix.update.unwrap().command,
        "npm install -g --prefix '/Users/Jane Doe/.npm-global' @example/package-tool@latest"
    );
    let windows = capabilities(
        None,
        r"C:\Program Files\Tool\tool.exe",
        &["update"],
        "tool",
        "win32",
    );
    assert_eq!(
        windows.update.unwrap().command,
        r"& 'C:\Program Files\Tool\tool.exe' update"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn carries_the_native_updaters_environment_into_the_action() {
    let (_dir, root) = temp_dir();
    let native_path = at(&root, ".local/bin/native-package-tool");
    write_executable(&native_path);
    let (definition, mut hooks) = other_provider();
    let tool_home = env(&[("TOOL_HOME", &root)]);
    hooks.env = Some(Arc::new({
        let tool_home = tool_home.clone();
        move |_| tool_home.clone()
    }));
    let resolver = make_package_managed_provider_maintenance_resolver(definition, hooks);
    let services = no_spawn().done();
    let resolved = resolve(&services, &resolver, &native_path, env(&[("PATH", "")])).await;
    assert_eq!(update(&resolved).env, Some(tool_home));
}

#[test]
fn reads_the_chocolatey_package_version_from_choco_search() {
    for (output, version) in [
        ("claude-code|2.1.304\r\n", Some("2.1.304")),
        ("Claude-Code|2.1.304\r\n", Some("2.1.304")),
        ("claude-code-other|9.9.9\r\n", None),
        ("", None),
    ] {
        let parsed = parse_chocolatey_latest_version(output, "claude-code");
        assert_eq!(parsed.as_deref(), version);
    }
}

#[test]
fn recognizes_homebrew_kegs_and_casks_from_the_real_executable_path() {
    let owned = |kind, name: &str, prefix: &str| {
        Some(HomebrewOwnership {
            kind,
            name: name.to_string(),
            prefix: prefix.to_string(),
        })
    };
    for (path, expected) in [
        (
            "/opt/homebrew/Cellar/claude-code@latest/2.1.0/bin/claude",
            owned(HomebrewKind::Formula, "claude-code@latest", "/opt/homebrew"),
        ),
        (
            "/usr/local/Caskroom/codex/0.148.0/codex",
            owned(HomebrewKind::Cask, "codex", "/usr/local"),
        ),
        ("/usr/local/bin/codex", None),
        (
            "/srv/Cellar/claude/1.0.0/bin/claude",
            owned(HomebrewKind::Formula, "claude", "/srv"),
        ),
    ] {
        assert_eq!(homebrew_ownership_from_command_path(path), expected);
    }
}

#[test]
fn reads_homebrew_versions_and_treats_a_latest_cask_as_unknown() {
    let formula = HomebrewOwnership {
        kind: HomebrewKind::Formula,
        name: "claude-code".to_string(),
        prefix: "/opt/homebrew".to_string(),
    };
    let info = json!({ "formulae": [{ "versions": { "stable": "2.1.5" } }] }).to_string();
    assert_eq!(
        parse_homebrew_latest_version(&info, &formula).as_deref(),
        Some("2.1.5")
    );
    assert_eq!(parse_homebrew_latest_version("not json", &formula), None);
    let cask = HomebrewOwnership {
        kind: HomebrewKind::Cask,
        name: "package-tool".to_string(),
        prefix: "/opt/homebrew".to_string(),
    };
    let info = json!({ "casks": [{ "version": "latest" }] }).to_string();
    assert_eq!(parse_homebrew_latest_version(&info, &cask), None);
}

fn brew(
    executable: &str,
    args: &[&str],
    version: &str,
    lookups: &Arc<AtomicUsize>,
) -> ResolvedMaintenance {
    let mut resolved = ResolvedMaintenance::from_basic(capabilities(
        Some(PACKAGE),
        executable,
        args,
        "homebrew",
        "darwin",
    ));
    resolved.capabilities.latest_version = Some(None);
    let (version, lookups) = (version.to_string(), lookups.clone());
    resolved.lookup_latest_version = Some(Arc::new(move || {
        lookups.fetch_add(1, Ordering::SeqCst);
        let version = version.clone();
        Box::pin(async move { Some(version) })
    }));
    resolved
}

#[tokio::test]
async fn shares_installer_lookups_only_for_the_same_executable_and_update_target() {
    const BREW: &str = "/opt/homebrew/bin/brew";
    let lookups = Arc::new(AtomicUsize::new(0));
    let versions = ProviderLatestVersions::new();
    let upgrade = ["upgrade", "package-tool"];
    let formula = brew(BREW, &upgrade, "2.0.0", &lookups);
    let cask = brew(
        BREW,
        &["upgrade", "--cask", "package-tool"],
        "3.0.0",
        &lookups,
    );
    let other = brew("/usr/local/bin/brew", &upgrade, "4.0.0", &lookups);
    let refreshed = brew(BREW, &upgrade, "5.0.0", &lookups);
    let registry = no_registry();
    for (resolved, expected) in [
        (&formula, "2.0.0"),
        (&cask, "3.0.0"),
        (&other, "4.0.0"),
        (&refreshed, "2.0.0"),
    ] {
        let latest = resolve_latest_provider_version(&versions, &registry, resolved).await;
        assert_eq!(latest.as_deref(), Some(expected));
    }
    assert_eq!(lookups.load(Ordering::SeqCst), 3);

    invalidate_latest_provider_version(&versions, &refreshed).await;
    for (resolved, expected) in [(&refreshed, "5.0.0"), (&cask, "3.0.0"), (&other, "4.0.0")] {
        let latest = resolve_latest_provider_version(&versions, &registry, resolved).await;
        assert_eq!(latest.as_deref(), Some(expected));
    }
    assert_eq!(lookups.load(Ordering::SeqCst), 4);
}

#[tokio::test]
async fn refreshes_installer_versions_without_letting_an_older_lookup_overwrite_the_result() {
    let lookups = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(Notify::new());
    let (release, released) = oneshot::channel::<String>();
    let mut resolved = brew(
        "/opt/homebrew/bin/brew",
        &["upgrade", "package-tool"],
        "2.0.0",
        &lookups,
    );
    let released = Mutex::new(Some(released));
    let later = resolved.lookup_latest_version.take().unwrap();
    resolved.lookup_latest_version = Some(Arc::new({
        let (started, lookups) = (started.clone(), lookups.clone());
        move || match released.lock().unwrap().take() {
            Some(released) => {
                lookups.fetch_add(1, Ordering::SeqCst);
                started.notify_one();
                Box::pin(async move { released.await.ok() })
            }
            None => later(),
        }
    }));
    let resolved = Arc::new(resolved);
    let versions = Arc::new(ProviderLatestVersions::new());
    let pending = tokio::spawn({
        let (versions, resolved) = (versions.clone(), resolved.clone());
        async move { resolve_latest_provider_version(&versions, &no_registry(), &resolved).await }
    });
    started.notified().await;
    invalidate_latest_provider_version(&versions, &resolved).await;
    let registry = no_registry();
    let latest = resolve_latest_provider_version(&versions, &registry, &resolved).await;
    assert_eq!(latest.as_deref(), Some("2.0.0"));

    release.send("1.0.0".to_string()).unwrap();
    assert_eq!(pending.await.unwrap().as_deref(), Some("1.0.0"));
    let latest = resolve_latest_provider_version(&versions, &registry, &resolved).await;
    assert_eq!(latest.as_deref(), Some("2.0.0"));
    assert_eq!(lookups.load(Ordering::SeqCst), 2);
}

#[cfg(unix)]
#[tokio::test]
async fn stays_manual_only_when_the_keg_is_not_under_the_resolved_brews_prefix() {
    let (_dir, root) = temp_dir();
    write_executable(&at(&root, "brew-bin/brew"));
    let keg_binary = at(
        &root,
        "elsewhere/Cellar/package-tool/1.0.0/bin/package-tool",
    );
    write_executable(&keg_binary);
    let services = Scripted::new(|_, _| prints("/opt/homebrew\n"))
        .on("darwin")
        .done();
    let variables = env(&[("PATH", &at(&root, "brew-bin"))]);
    let resolved = resolve(&services, &package_tool(), &keg_binary, variables).await;
    assert_manual_at(&resolved, &keg_binary);
}

#[cfg(unix)]
#[tokio::test]
async fn upgrades_with_the_kegs_own_brew_when_brew_is_not_on_path() {
    let (_dir, root) = temp_dir();
    let brew_path = at(&root, "bin/brew");
    write_executable(&brew_path);
    let keg_binary = at(&root, "Cellar/package-tool/1.0.0/bin/tool");
    write_executable(&keg_binary);
    let prefix = format!("{root}\n");
    let services =
        Scripted::new(move |_, args| prints(if args[0] == "--prefix" { &prefix } else { "{}" }))
            .on("darwin")
            .done();
    let resolver = package_tool();
    let resolved = resolve(&services, &resolver, &keg_binary, env(&[("PATH", "")])).await;
    let update = update(&resolved);
    assert_eq!(update.executable, brew_path);
    assert_eq!(update.args, ["upgrade", "package-tool"]);
    assert_eq!(update.lock_key, "homebrew");
}

#[cfg(unix)]
#[tokio::test]
async fn disables_one_click_updates_for_custom_binary_paths_it_cannot_safely_map() {
    let (_dir, root) = temp_dir();
    let custom = at(&root, "tools/package-tool");
    write_executable(&custom);
    let services = no_spawn().done();
    let resolved = resolve(&services, &package_tool(), &custom, env(&[("PATH", "")])).await;
    assert_manual_at(&resolved, &custom);
}

#[cfg(unix)]
#[tokio::test]
async fn falls_back_to_the_providers_own_updater_when_no_installer_is_proven() {
    let (_dir, root) = temp_dir();
    let custom = at(&root, "tools/package-tool");
    write_executable(&custom);
    let mut definition = definition("packageTool", PACKAGE);
    definition.native_update = native(&["update", "--self"]);
    let resolver = make_package_managed_provider_maintenance_resolver(
        definition,
        NativeUpdateHooks::default(),
    );
    let services = no_spawn().done();
    let resolved = resolve(&services, &resolver, &custom, env(&[("PATH", "")])).await;
    assert_eq!(update(&resolved).executable, custom);
    assert_eq!(update(&resolved).args, ["update", "--self"]);
    assert_eq!(update(&resolved).lock_key, "packageTool-native");

    let mise_install = at(&root, "mise/installs/package-tool/1.0.0/bin/package-tool");
    write_executable(&mise_install);
    // A mise command wrapper is a symlink to the mise binary, not to the tool.
    let mise = at(&root, "usr/bin/mise");
    write_executable(&mise);
    let wrapper = at(&root, ".local/share/mise/command-wrappers/bin/package-tool");
    symlink(&mise, &wrapper);
    for binary in [mise_install, wrapper] {
        let resolved = resolve(&services, &resolver, &binary, env(&[("PATH", "")])).await;
        assert_eq!(resolved.capabilities.update, None, "{binary}");
    }
}

#[cfg(unix)]
mod mise {
    use pretty_assertions::assert_eq;

    use super::*;

    #[derive(Clone, Default)]
    enum Latest {
        #[default]
        Empty,
        Version(&'static str),
        Fails,
        Hangs,
    }

    /// A `mise` answering `which`, `ls --json --installed [tool]` and `latest`.
    fn mise_spawner(which: &str, latest: Latest, installed: Value) -> Scripted {
        let which = format!("{which}\n");
        Scripted::new(move |_, args| match args[0].as_str() {
            "which" => prints(which.clone()),
            "latest" => match latest {
                Latest::Empty => prints(""),
                Latest::Version(version) => prints(format!("{version}\n")),
                Latest::Fails => Answer::Exit(String::new(), 1),
                Latest::Hangs => Answer::Hang,
            },
            // With a tool this lists its installs, those configured under a backend included.
            "ls" => match args[1..].iter().find(|arg| !arg.starts_with('-')) {
                None => prints(installed.to_string()),
                Some(tool) => {
                    let listed = installed.as_object().unwrap().iter().find(|(name, _)| {
                        *name == tool || name.split_once(':').is_some_and(|(_, name)| name == tool)
                    });
                    prints(listed.map_or_else(|| "[]".to_string(), |(_, own)| own.to_string()))
                }
            },
            _ => Answer::Exit(String::new(), 1),
        })
    }

    /// A mise binary on its own PATH dir and an install of `package-tool` 1.0.0 in its data dir,
    /// with the `latest` link mise keeps pointing at the newest install.
    struct Fixture {
        _dir: TempDir,
        root: String,
        bin_dir: String,
        mise: String,
        tool_dir: String,
        tool: String,
        install_path: String,
    }

    #[derive(Default)]
    struct Options<'a> {
        without_mise: bool,
        tool: Option<&'a str>,
        data_dir: Option<&'a str>,
        /// The backend name the config requests the tool by, such as `npm:package-tool`.
        backend: Option<&'a str>,
    }

    impl Fixture {
        fn new(options: Options<'_>) -> Self {
            let (dir, root) = temp_dir();
            let mise = at(&root, "mise-bin/mise");
            if !options.without_mise {
                write_executable(&mise);
            }
            let folder = options
                .backend
                .map_or_else(|| "package-tool".to_string(), |name| name.replace(':', "-"));
            let data_dir = at(&root, options.data_dir.unwrap_or("mise"));
            let mut fixture = Self {
                _dir: dir,
                bin_dir: at(&root, "mise-bin"),
                mise,
                tool_dir: at(&data_dir, &format!("installs/{folder}")),
                tool: options
                    .tool
                    .or(options.backend)
                    .unwrap_or("package-tool")
                    .to_string(),
                install_path: String::new(),
                root,
            };
            fixture.install("1.0.0");
            fixture
        }

        /// Installs `version` and points `latest` at it, as `mise upgrade` does.
        fn install(&mut self, version: &str) {
            self.install_path = at(&self.tool_dir, version);
            write_executable(&self.binary());
            let latest = at(&self.tool_dir, "latest");
            let _ = std::fs::remove_file(&latest);
            symlink(&self.install_path, &latest);
        }

        fn binary(&self) -> String {
            at(&self.install_path, "bin/package-tool")
        }

        fn latest_binary(&self) -> String {
            at(&self.tool_dir, "latest/bin/package-tool")
        }

        fn entry(&self, requested_version: &str, active: bool) -> Value {
            json!({
                "install_path": self.install_path,
                "requested_version": requested_version,
                "active": active,
            })
        }

        fn installed(&self) -> Value {
            json!({ self.tool.as_str(): [self.entry("latest", true)] })
        }

        fn env(&self) -> HashMap<String, String> {
            env(&[("PATH", &self.bin_dir)])
        }
    }

    #[tokio::test]
    async fn upgrades_a_mise_tool_through_a_shim_of_a_nix_installed_mise() {
        let fixture = Fixture::new(Options {
            without_mise: true,
            ..Options::default()
        });
        let nix_mise = "/nix/store/0c2kbzqz3m0m4hcx2g7hq1n5wfs9a6xd-mise-2026.1.0/bin/mise";
        let services = mise_spawner(&fixture.binary(), Latest::Empty, fixture.installed())
            .on("linux")
            .done();
        let mut definition = definition("packageTool", PACKAGE);
        definition.mise = Some(MiseProviderTool {
            tool: "package-tool".to_string(),
            upgrade: None,
        });
        let resolved = resolve_install(
            &services,
            &(definition, NativeUpdateHooks::default()),
            (&at(&fixture.root, "mise/shims/package-tool"), nix_mise),
            env(&[("PATH", "")]),
        )
        .await;
        assert_eq!(update(&resolved).executable, nix_mise);
        assert_eq!(update(&resolved).args, ["upgrade", "package-tool"]);
    }

    #[tokio::test]
    async fn upgrades_the_mapped_mise_tool_requested_as_latest() {
        for (via_shim, data_dir, backend) in [
            (false, None, None),
            (false, Some("data"), None),
            (true, None, None),
            // `mise upgrade package-tool` skips a tool configured by its backend name.
            (true, None, Some("npm:package-tool")),
        ] {
            let fixture = Fixture::new(Options {
                data_dir,
                backend,
                ..Options::default()
            });
            let binary = if via_shim {
                let shim = at(&fixture.root, "mise/shims/package-tool");
                symlink(&fixture.mise, &shim);
                shim
            } else {
                fixture.latest_binary()
            };
            let (services, calls) =
                mise_spawner(&fixture.binary(), Latest::Empty, fixture.installed()).recorded();
            let resolver = mise_tool(None, None);
            let resolved = resolve(&services, &resolver, &binary, fixture.env()).await;
            let tool = backend.unwrap_or("package-tool");
            let update = update(&resolved);
            assert_eq!(update.command, format!("mise upgrade {tool}"));
            assert_eq!(update.executable, fixture.mise);
            assert_eq!(update.args, ["upgrade", tool]);
            let calls = calls.lock().unwrap();
            assert!(calls.contains(&strings(&[&fixture.mise, "which", "package-tool"])));
            // Resolution proves ownership but never asks mise for releases.
            assert!(calls.iter().all(|call| call[1] != "latest"));
        }
    }

    #[tokio::test]
    async fn leaves_mise_installs_it_cannot_upgrade_manual_only() {
        for name in [
            "a pinned version",
            "an inactive install",
            "an install of another mise tool",
            "an install mise which does not run",
            "an install without mise on PATH",
            "a provider with no mise tool",
            "a mise x wrapper",
            "a fixed version path",
            "a version mise activate put on PATH",
        ] {
            let fixture = Fixture::new(Options {
                without_mise: name == "an install without mise on PATH",
                tool: (name == "an install of another mise tool").then_some("other-tool"),
                ..Options::default()
            });
            let mut binary = fixture.latest_binary();
            let mut variables = fixture.env();
            let mut which = fixture.binary();
            let mut installed = fixture.installed();
            let mut resolver = mise_tool(None, None);
            match name {
                "a pinned version" => {
                    installed = json!({ "package-tool": [fixture.entry("1.0.0", true)] });
                }
                "an inactive install" => {
                    installed = json!({ "package-tool": [fixture.entry("latest", false)] });
                }
                "an install mise which does not run" => {
                    which = at(&fixture.root, "elsewhere/package-tool");
                }
                "a provider with no mise tool" => resolver = package_tool(),
                "a mise x wrapper" => {
                    binary = at(&fixture.root, "bin/package-tool");
                    write_file(
                        &binary,
                        "#!/bin/sh\nexec mise x package-tool -- package-tool \"$@\"\n",
                    );
                }
                "a fixed version path" => binary = fixture.binary(),
                "a version mise activate put on PATH" => {
                    binary = "package-tool".to_string();
                    let path = format!("{}/bin:{}", fixture.install_path, fixture.bin_dir);
                    variables = env(&[("PATH", &path)]);
                }
                _ => {}
            }
            let services = mise_spawner(&which, Latest::Empty, installed).done();
            let resolved = resolve(&services, &resolver, &binary, variables).await;
            assert_eq!(resolved.capabilities.update, None, "{name}");
            assert!(resolved.lookup_latest_version.is_none(), "{name}");
        }
    }

    #[tokio::test]
    async fn keeps_the_providers_own_updater_for_an_install_mise_does_not_own() {
        let (_dir, root) = temp_dir();
        let native_path = at(&root, ".local/bin/native-package-tool");
        write_executable(&native_path);
        let (mut definition, hooks) = other_provider();
        definition.mise = Some(MiseProviderTool {
            tool: "native-package-tool".to_string(),
            upgrade: None,
        });
        let resolver = make_package_managed_provider_maintenance_resolver(definition, hooks);
        let services = no_spawn().done();
        let resolved = resolve(&services, &resolver, &native_path, env(&[("PATH", "")])).await;
        assert_eq!(*update(&resolved), native_action(&native_path));
    }

    #[tokio::test]
    async fn keeps_custom_data_dir_installs_manual_only_instead_of_running_their_own_updater() {
        for (upgrade, pinned, inactive) in [
            (Some(false), false, false),
            (None, true, false),
            (None, false, true),
            (Some(false), false, true),
        ] {
            let mut fixture = Fixture::new(Options {
                data_dir: Some("data"),
                ..Options::default()
            });
            let mut binary = fixture.latest_binary();
            let requested = if pinned { "1.0.0" } else { "latest" };
            let mut installed = json!({ "package-tool": [fixture.entry(requested, true)] });
            if inactive {
                // Configured to 1.0.0 while mise resolves its active 2.0.0 instead.
                binary = fixture.binary();
                let old = fixture.entry("latest", false);
                fixture.install("2.0.0");
                installed = json!({ "package-tool": [old, fixture.entry("latest", true)] });
            }
            let services = mise_spawner(&fixture.binary(), Latest::Empty, installed).done();
            let resolver = mise_tool(upgrade, native(&["upgrade"]));
            let resolved = resolve(&services, &resolver, &binary, fixture.env()).await;
            assert_eq!(resolved.capabilities.update, None);
        }
    }

    #[tokio::test]
    async fn updates_an_npm_global_under_mises_node_with_npm_even_when_mise_runs_it() {
        let fixture = Fixture::new(Options::default());
        let prefix = at(&fixture.root, "mise/installs/node/22.0.0");
        let binary = link_into_package(&prefix, "package-tool", NPM_PACKAGE_DIR);
        // mise resolves the npm global through its Node; no `package-tool` tool is installed.
        let services = mise_spawner(&binary, Latest::Empty, json!({})).done();
        let resolver = mise_tool(None, None);
        let resolved = resolve(&services, &resolver, &binary, fixture.env()).await;
        assert_eq!(
            update(&resolved).args,
            strings(&[
                "install",
                "-g",
                "--prefix",
                &prefix,
                "--allow-scripts=@example/package-tool",
                "@example/package-tool@latest",
            ])
        );
    }

    #[tokio::test]
    async fn asks_mise_for_its_latest_release_only_while_update_checks_are_enabled() {
        let fixture = Fixture::new(Options::default());
        // mise's `minimum_release_age` can hold it behind npm's 1.2.0.
        let latest = Latest::Version("1.1.0");
        let (services, calls) =
            mise_spawner(&fixture.binary(), latest, fixture.installed()).recorded();
        let resolver = mise_tool(None, None);
        let binary = fixture.latest_binary();
        let resolved = resolve(&services, &resolver, &binary, fixture.env()).await;
        let versions = ProviderLatestVersions::new();
        let asked = || {
            let calls = calls.lock().unwrap();
            calls
                .iter()
                .filter(|call| call[1] == "latest")
                .cloned()
                .collect::<Vec<_>>()
        };
        let advisory = advise(&versions, installed_package_tool(), &resolved, Some(false)).await;
        assert_eq!(summary(&advisory), json!(["unknown", "1.0.0", null]));
        assert!(asked().is_empty());
        for _ in 0..2 {
            let advisory = advise(&versions, installed_package_tool(), &resolved, Some(true)).await;
            assert_eq!(
                summary(&advisory),
                json!(["behind_latest", "1.0.0", "1.1.0"])
            );
        }
        assert_eq!(
            asked(),
            [strings(&[&fixture.mise, "latest", "package-tool"])]
        );
    }

    #[tokio::test]
    async fn keeps_each_mise_environments_latest_release_apart() {
        let fixture = Fixture::new(Options::default());
        let versions = ProviderLatestVersions::new();
        for (held, latest, expected) in [
            (true, "1.1.0", "1.1.0"),
            (false, "1.2.0", "1.2.0"),
            (true, "1.2.0", "1.1.0"),
        ] {
            let latest = Latest::Version(latest);
            let services = mise_spawner(&fixture.binary(), latest, fixture.installed()).done();
            let mut variables = fixture.env();
            if held {
                variables.insert("MISE_MINIMUM_RELEASE_AGE".to_string(), "7d".to_string());
            }
            let resolver = mise_tool(None, None);
            let binary = fixture.latest_binary();
            let resolved = resolve(&services, &resolver, &binary, variables).await;
            let advisory = advise(&versions, installed_package_tool(), &resolved, Some(true)).await;
            assert_eq!(advisory.latest_version.as_deref(), Some(expected));
        }
    }

    #[tokio::test]
    async fn reports_an_unknown_latest_version_when_mise_latest_has_no_answer() {
        for latest in [Latest::Fails, Latest::Empty, Latest::Hangs] {
            let fixture = Fixture::new(Options::default());
            let services = mise_spawner(&fixture.binary(), latest, fixture.installed()).done();
            let resolver = mise_tool(None, None);
            let binary = fixture.latest_binary();
            let resolved = resolve(&services, &resolver, &binary, fixture.env()).await;
            assert_eq!(update(&resolved).args, ["upgrade", "package-tool"]);
            let versions = ProviderLatestVersions::new();
            let advisory = advise(&versions, installed_package_tool(), &resolved, Some(true)).await;
            assert_eq!(summary(&advisory), json!(["unknown", "1.0.0", null]));
        }
    }
}

// Windows runs no command without an extension, so TS offers no update for this link there.
#[cfg(unix)]
#[tokio::test]
async fn updates_yarn_global_installs_with_yarn() {
    let (_dir, root) = temp_dir();
    let package_dir = ".config/yarn/global/node_modules/@example/package-tool";
    let link = link_into_package(&root, "package-tool", package_dir);
    let services = no_spawn().done();
    let resolved = resolve(&services, &package_tool(), &link, env(&[("PATH", "")])).await;
    assert_eq!(
        update(&resolved).command,
        "yarn global add @example/package-tool@latest"
    );
    assert_eq!(update(&resolved).lock_key, "yarn-global");
    let targeted = make_targeted_provider_update_action(&resolved.to_basic(), "2.0.0").unwrap();
    assert_eq!(
        targeted.args,
        ["global", "add", "@example/package-tool@2.0.0"]
    );
}

/// Not in the TS tests, whose links have no extension; the expected values are what the TS returns.
#[tokio::test]
async fn windows_updates_a_linked_command_only_when_it_has_an_executable_extension() {
    for (package_dir, command) in [
        (
            ".config/yarn/global/node_modules/@example/package-tool",
            Some("yarn global add @example/package-tool@latest"),
        ),
        (
            PNPM_PACKAGE_DIR,
            Some("pnpm add -g @example/package-tool@latest"),
        ),
        (NPM_PACKAGE_DIR, None),
    ] {
        let (_dir, root) = temp_dir();
        let target = at(&root, &format!("{package_dir}/bin/package-tool.js"));
        for extension in ["", ".cmd"] {
            let link = at(&root, &format!("bin/package-tool{extension}"));
            write_executable(&link);
            let services = no_spawn().on("win32").link(&link, &target).done();
            let resolved = resolve(&services, &package_tool(), &link, env(&[("PATH", "")])).await;
            if extension.is_empty() {
                assert_eq!(resolved.capabilities.update, None, "{package_dir}");
            } else if let Some(command) = command {
                assert_eq!(update(&resolved).command, command);
            } else {
                assert_npm_prefix(&resolved, &root.replace('\\', "/"));
            }
            std::fs::remove_file(&link).unwrap();
        }
    }
}

async fn assert_volta(services: &Services, volta_home: &str, shim: &str, owned: bool) {
    let resolver = package_tool();
    let before = resolve(services, &resolver, shim, env(&[("PATH", "")])).await;
    assert_eq!(before.capabilities.update, None);
    let image = at(volta_home, "tools/image/packages/@example/package-tool");
    std::fs::create_dir_all(image).unwrap();
    let after = resolve(services, &resolver, shim, env(&[("PATH", "")])).await;
    if owned {
        assert_eq!(
            update(&after).command,
            "volta install @example/package-tool@latest"
        );
        assert_eq!(update(&after).lock_key, "volta");
    } else {
        assert_eq!(after.capabilities.update, None);
    }
}

// Windows runs no command without an extension, so TS offers no update for this link there.
#[cfg(unix)]
#[tokio::test]
async fn updates_volta_installs_only_when_volta_has_the_package() {
    let (_dir, root) = temp_dir();
    let volta_home = at(&root, ".volta");
    let shim = at(&volta_home, "bin/volta-shim");
    write_executable(&shim);
    let link = at(&volta_home, "bin/package-tool");
    symlink(&shim, &link);
    assert_volta(&no_spawn().done(), &volta_home, &link, true).await;
}

#[tokio::test]
async fn updates_windows_volta_installs_only_from_voltas_own_shims() {
    for (script, owned) in [
        ("@echo off\r\nvolta run %~n0 %*\r\n", true),
        (
            "#!/bin/bash\nvolta run node /other/opencode/index.js \"$@\"\n",
            false,
        ),
        ("@echo off\r\nexit /b 0\r\nvolta run %~n0 %*\r\n", false),
        ("#!/bin/bash\nvolta run \"$(basename $0)\" \"$@\"", true),
    ] {
        let (_dir, root) = temp_dir();
        let volta_home = at(&root, "Volta");
        let shim = at(&volta_home, "bin/package-tool.CMD");
        write_file(&shim, script);
        assert_volta(&no_spawn().on("win32").done(), &volta_home, &shim, owned).await;
    }
}

#[tokio::test]
async fn starts_a_fresh_read_instead_of_joining_the_resolution_already_running() {
    let resolutions = Arc::new(AtomicUsize::new(0));
    let (release, released) = oneshot::channel::<()>();
    let released = Mutex::new(Some(released));
    let cached = make_cached_provider_maintenance_resolution({
        let resolutions = resolutions.clone();
        move || {
            resolutions.fetch_add(1, Ordering::SeqCst);
            let stale = released.lock().unwrap().take();
            Box::pin(async move {
                if let Some(stale) = stale {
                    let _ = stale.await;
                }
                manual_package_tool()
            })
        }
    });
    let mut advisory = Box::pin(cached.get(false));
    assert!(futures::poll!(&mut advisory).is_pending());
    let fresh = cached.get(true).await;
    assert_eq!(resolutions.load(Ordering::SeqCst), 2);
    release.send(()).unwrap();
    advisory.await;
    // The stale read does not replace the fresh one.
    assert!(Arc::ptr_eq(&cached.get(false).await, &fresh));
}

#[tokio::test]
async fn resolves_again_after_the_first_read_is_interrupted() {
    let resolutions = Arc::new(AtomicUsize::new(0));
    let (release, released) = oneshot::channel::<()>();
    let released = Mutex::new(Some(released));
    let cached = make_cached_provider_maintenance_resolution({
        let resolutions = resolutions.clone();
        move || {
            let first = resolutions.fetch_add(1, Ordering::SeqCst) == 0;
            let released = (!first).then(|| released.lock().unwrap().take()).flatten();
            Box::pin(async move {
                match released {
                    Some(released) => {
                        let _ = released.await;
                    }
                    None => std::future::pending().await,
                }
                manual_package_tool()
            })
        }
    });
    let mut first = Box::pin(cached.get(false));
    assert!(futures::poll!(&mut first).is_pending());
    drop(first);

    let mut owner = Box::pin(cached.get(false));
    assert!(futures::poll!(&mut owner).is_pending());
    let mut waiter = Box::pin(cached.get(false));
    assert!(futures::poll!(&mut waiter).is_pending());
    drop(owner);
    release.send(()).unwrap();
    let resolved = waiter.await;
    assert!(Arc::ptr_eq(&cached.get(false).await, &resolved));
    assert_eq!(resolutions.load(Ordering::SeqCst), 2);
}

#[test]
fn pins_only_owned_package_manager_installs_and_preserves_their_execution_context() {
    let mut codex = capabilities(
        Some("@openai/codex"),
        "npm",
        &[
            "install",
            "-g",
            "--prefix",
            "/opt/node",
            "--allow-scripts=@openai/codex",
            "@openai/codex@latest",
        ],
        "npm-global:/opt/node",
        "linux",
    );
    let update = codex.update.as_mut().unwrap();
    update.env = Some(env(&[("PATH", "/opt/node/bin")]));
    let pinned = make_targeted_provider_update_action(&codex, "2.0.0").unwrap();
    let update = codex.update.clone().unwrap();
    assert_eq!(pinned.executable, "npm");
    assert_eq!(pinned.lock_key, update.lock_key);
    assert_eq!(pinned.env, update.env);
    assert_eq!(pinned.args[..5], update.args[..5]);
    assert_eq!(pinned.args[5], "@openai/codex@2.0.0");
    assert!(pinned.command.contains("@openai/codex@2.0.0"));
    assert_eq!(
        make_targeted_provider_update_action(&codex, "2.0.0; rm -rf /"),
        None
    );
    for lock_key in ["codex-native", "homebrew", "manual"] {
        codex.update.as_mut().unwrap().lock_key = lock_key.to_string();
        assert_eq!(make_targeted_provider_update_action(&codex, "2.0.0"), None);
    }
}

#[tokio::test]
async fn runs_real_probes_and_reads_their_output_and_exit_code() {
    let (command, args) = if cfg!(windows) {
        (
            "cmd.exe",
            strings(&["/d", "/c", "echo %ORTRES_PROBE%&exit 3"]),
        )
    } else {
        ("sh", strings(&["-c", "echo $ORTRES_PROBE; exit 3"]))
    };
    let variables = env(&[("ORTRES_PROBE", "probed")]);
    let output = HostResolverServices
        .spawn(command, &args, &variables)
        .await
        .unwrap();
    assert_eq!(output.exit_code, 3);
    assert_eq!(String::from_utf8(output.stdout).unwrap().trim(), "probed");
    let missing = HostResolverServices.spawn("ortres-no-such-command", &[], &variables);
    assert!(missing.await.is_err());
}
