#![allow(dead_code)]
//! Port of `packages/provider-core/src/server/maintenanceResolver.ts` lines 302–609 (part 2).
//! `isWinGetClaudeCommandPath` is `is_winget_claude_command_path` from part 1.

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use futures::StreamExt as _;
use futures::stream::BoxStream;
use ortres_shared::host_process;
use ortres_shared::shell::resolve_command_path::{SpawnCommandOptions, resolve_spawn_command};
use ortres_shared::shell::resolve_command_path_on;
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use tokio::sync::OnceCell;

use super::npm_prefix::environment_cache_key;
use super::{
    PROBE_MAX_BYTES, PROBE_TIMEOUT_MS, ProviderMaintenanceCapabilities as BasicCapabilities,
    ProviderMaintenanceCommandAction as BasicAction, non_empty_string, normalize_command_path,
};
use crate::node_child_process::{ChildCommand, chunks, spawn_child, spawn_error_message};
use crate::provider_core::server_collect_stream_text::collect_uint8_stream_text_from_iter;
pub use crate::provider_core::server_maintenance::LookupFactory;
use crate::provider_core::server_maintenance::{
    ProviderMaintenanceCapabilities, ProviderMaintenanceCommandAction,
};

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// Raw result of one spawned probe.
pub struct ProbeOutput {
    pub stdout: Vec<u8>,
    pub exit_code: i64,
}

/// The `FileSystem`, `ChildProcessSpawner` and `HostProcess` services of the resolver.
pub trait ResolverServices: Send + Sync {
    fn host_platform(&self) -> String;
    fn host_environment(&self) -> HashMap<String, String>;
    fn resolve_command_path(&self, command: &str, env: &HashMap<String, String>) -> Option<String>;
    fn exists(&self, path: &str) -> bool;
    fn file_size(&self, path: &str) -> Option<u64>;
    fn read_file_string(&self, path: &str) -> Option<String>;
    fn real_path(&self, path: &str) -> Option<String>;
    /// Resolves the spawn command (Windows `.cmd` shims need the shell), spawns it with the
    /// environment extending the host's, drains stderr, and kills the child when dropped.
    fn spawn(
        &self,
        command: &str,
        args: &[String],
        env: &HashMap<String, String>,
    ) -> BoxFuture<Result<ProbeOutput, String>>;
    /// How long one probe may run.
    fn probe_timeout(&self) -> Duration {
        Duration::from_millis(PROBE_TIMEOUT_MS)
    }
}

pub type Services = Arc<dyn ResolverServices>;

/// This host's own services.
#[derive(Debug, Clone, Copy, Default)]
pub struct HostResolverServices;

impl HostResolverServices {
    pub fn live() -> Services {
        Arc::new(Self)
    }
}

impl ResolverServices for HostResolverServices {
    fn host_platform(&self) -> String {
        host_process::platform().to_string()
    }

    fn host_environment(&self) -> HashMap<String, String> {
        host_process::environment()
            .into_iter()
            .filter_map(|(name, value)| Some((name, value?)))
            .collect()
    }

    fn resolve_command_path(&self, command: &str, env: &HashMap<String, String>) -> Option<String> {
        resolve_command_path_on(host_process::platform(), command, env)
    }

    fn exists(&self, path: &str) -> bool {
        std::path::Path::new(path).exists()
    }

    fn file_size(&self, path: &str) -> Option<u64> {
        std::fs::metadata(path).ok().map(|metadata| metadata.len())
    }

    fn read_file_string(&self, path: &str) -> Option<String> {
        let bytes = std::fs::read(path).ok()?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }

    fn real_path(&self, path: &str) -> Option<String> {
        let real = std::fs::canonicalize(path).ok()?;
        let real = real.to_string_lossy();
        // Windows canonical paths carry a prefix `fs.realpath` leaves out.
        Some(if let Some(share) = real.strip_prefix(r"\\?\UNC\") {
            format!(r"\\{share}")
        } else {
            real.strip_prefix(r"\\?\").unwrap_or(&real).to_string()
        })
    }

    fn spawn(
        &self,
        command: &str,
        args: &[String],
        env: &HashMap<String, String>,
    ) -> BoxFuture<Result<ProbeOutput, String>> {
        // Windows package managers are `.cmd` shims that need the shell.
        let resolved = resolve_spawn_command(
            command,
            args,
            &SpawnCommandOptions {
                env: Some(env.clone()),
                extend_env: Some(true),
                bypass_npm_shim: None,
            },
        );
        let input = ChildCommand {
            command: resolved.command,
            args: resolved.args,
            shell: resolved.shell,
            env: Some(env.clone().into_iter().collect()),
            extend_env: true,
            ..ChildCommand::default()
        };
        Box::pin(async move {
            let child =
                spawn_child(&input).map_err(|error| spawn_error_message(&input.command, &error))?;
            // stderr is drained so a chatty tool cannot block on a full pipe.
            let (stdout, exit_code, ()) = futures::join!(
                read_probe_stdout(chunks(child.stdout)),
                child.scope.exit_code(),
                chunks(child.stderr).for_each(|_| std::future::ready(())),
            );
            let exit_code = i64::from(exit_code?);
            child.scope.close().await;
            Ok(ProbeOutput { stdout, exit_code })
        })
    }
}

/// Keeps one byte over the limit, which is enough to see that the output was cut.
async fn read_probe_stdout(mut stdout: BoxStream<'static, Vec<u8>>) -> Vec<u8> {
    let mut read = Vec::new();
    while let Some(chunk) = stdout.next().await {
        let room = (PROBE_MAX_BYTES + 1).saturating_sub(read.len());
        read.extend(chunk.into_iter().take(room));
    }
    read
}

/// `ProviderMaintenanceCapabilities` with its re-runnable lookup;
/// `capabilities.lookup_latest_version` stays `None`.
pub struct ResolvedMaintenance {
    pub capabilities: ProviderMaintenanceCapabilities,
    pub lookup_latest_version: Option<LookupFactory>,
}

impl ResolvedMaintenance {
    pub fn from_basic(basic: BasicCapabilities) -> Self {
        Self {
            capabilities: ProviderMaintenanceCapabilities {
                provider: basic.provider,
                package_name: basic.package_name,
                update: basic.update.map(|update| ProviderMaintenanceCommandAction {
                    command: update.command,
                    executable: update.executable,
                    args: update.args,
                    lock_key: update.lock_key,
                    env: update.env,
                    unset_env: update.unset_env,
                }),
                latest_version: basic.latest_version,
                lookup_latest_version: None,
                latest_version_cache_key: None,
                compare_versions: None,
                install_path: basic.install_path,
                manual_command: basic.manual_command,
            },
            lookup_latest_version: None,
        }
    }

    /// The part 1 shape, for part 1's update-action helpers.
    pub fn to_basic(&self) -> BasicCapabilities {
        let full = &self.capabilities;
        BasicCapabilities {
            provider: full.provider.clone(),
            package_name: full.package_name.clone(),
            update: full.update.as_ref().map(|update| BasicAction {
                command: update.command.clone(),
                executable: update.executable.clone(),
                args: update.args.clone(),
                lock_key: update.lock_key.clone(),
                env: update.env.clone(),
                unset_env: update.unset_env.clone(),
            }),
            latest_version: full.latest_version.clone(),
            lookup_latest_version: self.lookup_latest_version.as_ref().map(|_| ()),
            install_path: full.install_path.clone(),
            manual_command: full.manual_command.clone(),
        }
    }
}

/// Node's `path.join`, without `..` normalization.
pub(super) fn path_join(base: &str, parts: &[&str]) -> String {
    let mut path = PathBuf::from(base);
    for part in parts {
        path.push(part);
    }
    let joined = path.to_string_lossy().into_owned();
    if cfg!(windows) {
        joined.replace('/', "\\")
    } else {
        joined
    }
}

/// Node's `path.dirname`.
pub(super) fn path_dirname(path: &str) -> String {
    match std::path::Path::new(path).parent() {
        Some(parent) if parent.as_os_str().is_empty() => ".".to_string(),
        Some(parent) => parent.to_string_lossy().into_owned(),
        None => path.to_string(),
    }
}

/// Node's `path.basename`.
pub(super) fn path_basename(path: &str) -> String {
    std::path::Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

pub const CHOCOLATEY_CLAUDE_PACKAGE_ID: &str = "claude-code";

// Chocolatey's executable shim is not a symlink, so realpath cannot prove its owner.
pub fn is_chocolatey_claude_command_path(
    command_path: &str,
    env: &HashMap<String, String>,
) -> bool {
    let normalized = normalize_command_path(command_path);
    if normalized.ends_with("/chocolatey/bin/claude.exe")
        || normalized.ends_with("/chocolatey/lib/claude-code/tools/claude.exe")
    {
        return true;
    }
    let Some(root) = non_empty_string(env.get("ChocolateyInstall").map(String::as_str)) else {
        return false;
    };
    let prefix = normalize_command_path(root.trim_end_matches(['\\', '/']));
    normalized == format!("{prefix}/bin/claude.exe")
        || normalized == format!("{prefix}/lib/claude-code/tools/claude.exe")
}

/// `choco search --exact --limit-output` prints `<id>|<version>` for a match and nothing otherwise.
pub fn parse_chocolatey_latest_version(output: &str, package_id: &str) -> Option<String> {
    for line in output.split('\n') {
        let line = ortres_shared::js_text::js_trim(line);
        let mut cells = line.split('|');
        let id = cells.next().unwrap_or("");
        if id.to_lowercase() == package_id.to_lowercase() {
            return non_empty_string(cells.next());
        }
    }
    None
}

pub fn is_pnpm_global_command_path(command_path: &str) -> bool {
    let normalized = normalize_command_path(command_path);
    normalized.contains("/.local/share/pnpm/")
        || normalized.contains("/library/pnpm/")
        || normalized.contains("/local/share/pnpm/")
        || normalized.contains("/appdata/local/pnpm/")
        || normalized.contains("/pnpm/global/")
}

pub fn npm_global_prefix_from_command_path(
    real_command_path: &str,
    package_name: &str,
) -> Option<String> {
    let slash_path = real_command_path.replace('\\', "/");
    // ASCII lowering keeps byte offsets valid for slicing `slash_path`.
    let normalized = slash_path.to_ascii_lowercase();
    let package_segment = format!("/lib/node_modules/{}/", package_name.to_ascii_lowercase());
    let package_index = normalized.rfind(&package_segment)?;
    if normalized[..package_index].contains("/node_modules/") {
        return None;
    }
    // Mise tool layouts resemble npm globals; only globals under its Node install belong to npm.
    let segments: Vec<&str> = normalized[..package_index].split('/').collect();
    let count = segments.len();
    if count >= 5
        && segments[count - 4] == "mise"
        && segments[count - 3] == "installs"
        && !segments[count - 2].is_empty()
        && !segments[count - 1].is_empty()
        && segments[count - 2] != "node"
    {
        return None;
    }
    Some(if package_index == 0 {
        "/".to_string()
    } else {
        slash_path[..package_index].to_string()
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HomebrewKind {
    Formula,
    Cask,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HomebrewOwnership {
    pub kind: HomebrewKind,
    pub name: String,
    pub prefix: String,
}

/// `HOMEBREW_KEG_PATTERN`: `/^(.*)\/(cellar|caskroom)\/([^/]+)\/[^/]+\//i`.
pub fn homebrew_ownership_from_command_path(real_command_path: &str) -> Option<HomebrewOwnership> {
    let path = real_command_path.replace('\\', "/");
    let segments: Vec<&str> = path.split('/').collect();
    // The greedy prefix takes the last keg segment that has a name, a version and a slash.
    (1..segments.len().saturating_sub(3))
        .rev()
        .find_map(|index| {
            let kind = if segments[index].eq_ignore_ascii_case("cellar") {
                HomebrewKind::Formula
            } else if segments[index].eq_ignore_ascii_case("caskroom") {
                HomebrewKind::Cask
            } else {
                return None;
            };
            if segments[index + 1].is_empty() || segments[index + 2].is_empty() {
                return None;
            }
            Some(HomebrewOwnership {
                kind,
                name: segments[index + 1].to_string(),
                prefix: segments[..index].join("/"),
            })
        })
}

/// `Schema.optional`: absent is fine, `null` is not.
pub(super) fn optional<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
struct HomebrewInfoResponse {
    #[serde(default, deserialize_with = "optional")]
    formulae: Option<Vec<HomebrewFormula>>,
    #[serde(default, deserialize_with = "optional")]
    casks: Option<Vec<HomebrewCask>>,
}

#[derive(Deserialize)]
struct HomebrewFormula {
    #[serde(default, deserialize_with = "optional")]
    versions: Option<HomebrewVersions>,
}

#[derive(Deserialize)]
struct HomebrewVersions {
    #[serde(default, deserialize_with = "optional")]
    stable: Option<String>,
}

#[derive(Deserialize)]
struct HomebrewCask {
    #[serde(default, deserialize_with = "optional")]
    version: Option<String>,
}

pub fn parse_homebrew_latest_version(
    info_json: &str,
    ownership: &HomebrewOwnership,
) -> Option<String> {
    let decoded: HomebrewInfoResponse = serde_json::from_str(info_json).ok()?;
    let raw = match ownership.kind {
        HomebrewKind::Formula => decoded.formulae?.into_iter().next()?.versions?.stable,
        HomebrewKind::Cask => decoded
            .casks?
            .into_iter()
            .next()?
            .version
            .map(|version| version.split(',').next().unwrap_or("").to_string()),
    };
    non_empty_string(raw.as_deref()).filter(|version| version != "latest")
}

pub(super) async fn run_probe(
    services: &Services,
    command: &str,
    args: &[&str],
    env: &HashMap<String, String>,
    ok_exit_codes: &[i64],
) -> Option<String> {
    let args: Vec<String> = args.iter().map(|arg| (*arg).to_string()).collect();
    let spawned = tokio::time::timeout(
        services.probe_timeout(),
        services.spawn(command, &args, env),
    )
    .await;
    match spawned {
        Err(_) => None,
        Ok(Err(_)) => {
            let subcommand = args.first().map_or("", String::as_str);
            eprintln!(
                "Maintenance probe failed command={command} subcommand={subcommand} errorTag=PlatformError"
            );
            None
        }
        Ok(Ok(output)) => {
            let stdout =
                collect_uint8_stream_text_from_iter([output.stdout], Some(PROBE_MAX_BYTES), None);
            (ok_exit_codes.contains(&output.exit_code) && !stdout.truncated).then_some(stdout.text)
        }
    }
}

/// `decodeOutdated`: each package's `latest`.
fn decode_outdated(json: &str) -> Option<HashMap<String, Option<String>>> {
    let value: Value = serde_json::from_str(json).ok()?;
    value
        .as_object()?
        .iter()
        .map(|(name, entry)| Some((name.clone(), optional_string(entry, "latest")?)))
        .collect()
}

/// A `Schema.Struct` with one optional string field; `None` when the value does not decode.
fn optional_string(value: &Value, field: &str) -> Option<Option<String>> {
    match value.as_object()?.get(field) {
        None => Some(None),
        Some(Value::String(text)) => Some(Some(text.clone())),
        Some(_) => None,
    }
}

/// `GlobalPackageList`: each dependency's `version`.
fn decode_global_package_list(value: &Value) -> Option<HashMap<String, Option<String>>> {
    match value.as_object()?.get("dependencies") {
        None => Some(HashMap::new()),
        Some(dependencies) => dependencies
            .as_object()?
            .iter()
            .map(|(name, entry)| Some((name.clone(), optional_string(entry, "version")?)))
            .collect(),
    }
}

fn decode_pnpm_list(json: &str) -> Option<Vec<HashMap<String, Option<String>>>> {
    let value: Value = serde_json::from_str(json).ok()?;
    value
        .as_array()?
        .iter()
        .map(decode_global_package_list)
        .collect()
}

fn decode_npm_list(json: &str) -> Option<HashMap<String, Option<String>>> {
    decode_global_package_list(&serde_json::from_str(json).ok()?)
}

pub(super) fn merged_host_environment(
    services: &Services,
    env: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut merged = services.host_environment();
    merged.extend(env.clone());
    merged
}

// Unlike the registry's latest tag, pnpm outdated respects minimumReleaseAge and its excludes.
pub(super) async fn resolve_pnpm_global_latest_version(
    services: Services,
    package_name: String,
    env: HashMap<String, String>,
) -> Option<String> {
    // Match the updater's pnpm and environment.
    let pnpm_path =
        services.resolve_command_path("pnpm", &merged_host_environment(&services, &env))?;
    // Silent reporting keeps project package-manager warnings out of the JSON.
    let outdated = run_probe(
        &services,
        &pnpm_path,
        &[
            "outdated",
            "-g",
            "--reporter=silent",
            "--format",
            "json",
            &package_name,
        ],
        &env,
        // pnpm outdated exits 1 when updates are available.
        &[0, 1],
    )
    .await?;
    let outdated_entries = decode_outdated(&outdated)?;
    let latest = non_empty_string(
        outdated_entries
            .get(&package_name)
            .and_then(Option::as_deref),
    );
    if latest.is_some() {
        return latest;
    }
    // An empty result means the installed version is still the eligible release.
    let listed = run_probe(
        &services,
        &pnpm_path,
        &[
            "ls",
            "-g",
            "--reporter=silent",
            "--depth",
            "0",
            "--json",
            &package_name,
        ],
        &env,
        &[0],
    )
    .await?;
    let listed_entries = decode_pnpm_list(&listed)?;
    non_empty_string(
        listed_entries
            .first()
            .and_then(|list| list.get(&package_name))
            .and_then(Option::as_deref),
    )
}

// Provider packages npm may own. Naming all of them costs one npm start, about a second on
// Windows, the same as naming one, so providers sharing a global prefix share a run.
static NPM_PROVIDER_PACKAGE_NAMES: LazyLock<Mutex<Vec<String>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

pub(super) fn add_npm_provider_package_name(name: &str) {
    let mut names = NPM_PROVIDER_PACKAGE_NAMES
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if !names.iter().any(|known| known == name) {
        names.push(name.to_string());
    }
}

/// `NPM_IGNORED_VARIABLE`: `/^(?:CLAUDE|ELECTRON_RUN_AS_NODE$)/i`.
fn is_npm_ignored_variable(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    upper.starts_with("CLAUDE") || upper == "ELECTRON_RUN_AS_NODE"
}

type NpmGlobalLatestVersions = HashMap<String, Option<String>>;
type NpmRun = Arc<OnceCell<NpmGlobalLatestVersions>>;
static NPM_GLOBAL_LATEST_VERSION_RUNS: LazyLock<Mutex<HashMap<String, NpmRun>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Releases a claimed run, also when the claiming future is dropped.
struct NpmRunClaim {
    key: String,
    run: NpmRun,
}

impl Drop for NpmRunClaim {
    fn drop(&mut self) {
        let mut runs = NPM_GLOBAL_LATEST_VERSION_RUNS
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if runs
            .get(&self.key)
            .is_some_and(|run| Arc::ptr_eq(run, &self.run))
        {
            runs.remove(&self.key);
        }
    }
}

// Unlike `npm view`, `outdated` applies min-release-age, before and their excludes.
async fn run_npm_global_latest_versions(
    services: &Services,
    npm_path: &str,
    npm_prefix: &str,
    env: &HashMap<String, String>,
    package_name: &str,
) -> NpmGlobalLatestVersions {
    let known = NPM_PROVIDER_PACKAGE_NAMES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    // Only installed packages, so a missing one cannot force the `ls` fallback.
    let others = known.into_iter().filter(|name| {
        name != package_name
            && [path_join(npm_prefix, &["lib"]), npm_prefix.to_string()]
                .iter()
                .any(|root| {
                    let mut parts = vec!["node_modules"];
                    parts.extend(name.split('/'));
                    parts.push("package.json");
                    services.exists(&path_join(root, &parts))
                })
    });
    let package_names: Vec<String> = std::iter::once(package_name.to_string())
        .chain(others)
        .collect();
    let mut versions: NpmGlobalLatestVersions = package_names
        .iter()
        .map(|name| (name.clone(), None))
        .collect();
    let mut args = vec!["outdated", "-g", "--prefix", npm_prefix, "--json"];
    args.extend(package_names.iter().map(String::as_str));
    // npm outdated exits 1 when updates are available.
    let outdated = run_probe(services, npm_path, &args, env, &[0, 1]).await;
    // npm prints failures such as an unreachable registry as `{"error": ...}`, also exiting 1.
    let Some(outdated_entries) = outdated.as_deref().and_then(decode_outdated) else {
        return versions;
    };
    if outdated_entries.contains_key("error") {
        return versions;
    }
    for name in &package_names {
        let latest = outdated_entries.get(name).and_then(Option::as_deref);
        versions.insert(name.clone(), non_empty_string(latest));
    }
    // An empty result means the installed version is still the eligible release.
    let current: Vec<&String> = package_names
        .iter()
        .filter(|name| versions.get(*name).is_some_and(Option::is_none))
        .collect();
    if current.is_empty() {
        return versions;
    }
    let mut args = vec!["ls", "-g", "--prefix", npm_prefix, "--depth", "0", "--json"];
    args.extend(current.iter().map(|name| name.as_str()));
    // npm ls still prints the tree but exits 1 when other globals have problems.
    let listed = run_probe(services, npm_path, &args, env, &[0, 1]).await;
    let listed_entries = listed.as_deref().and_then(decode_npm_list);
    for name in current {
        let version = listed_entries
            .as_ref()
            .and_then(|entries| entries.get(name))
            .and_then(Option::as_deref);
        versions.insert(name.clone(), non_empty_string(version));
    }
    versions
}

pub(super) async fn resolve_npm_global_latest_version(
    services: Services,
    package_name: String,
    npm_prefix: String,
    env: HashMap<String, String>,
) -> Option<String> {
    // Match the updater's npm and environment.
    let npm_path =
        services.resolve_command_path("npm", &merged_host_environment(&services, &env))?;
    // Claude's driver sets its own variables and drops ELECTRON_RUN_AS_NODE; npm reads neither.
    let npm_env: HashMap<String, String> = env
        .iter()
        .filter(|(name, _)| !is_npm_ignored_variable(name))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    let key = [
        npm_path.as_str(),
        npm_prefix.as_str(),
        environment_cache_key(&npm_env).as_str(),
    ]
    .join("\0");
    // A run started before this package was known retries.
    loop {
        let run = NPM_GLOBAL_LATEST_VERSION_RUNS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(key.clone())
            .or_default()
            .clone();
        let claim = NpmRunClaim {
            key: key.clone(),
            run,
        };
        let version = claim
            .run
            .get_or_init(|| {
                run_npm_global_latest_versions(
                    &services,
                    &npm_path,
                    &npm_prefix,
                    &env,
                    &package_name,
                )
            })
            .await
            .get(&package_name)
            .cloned();
        if let Some(version) = version {
            return version;
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(crate) mod testing {
    use super::*;

    type OnSpawn = dyn Fn(&str, &[String]) -> (String, i64) + Send + Sync;

    /// Fake services: a platform, a host PATH lookup, a set of files and a scripted spawner.
    pub struct FakeServices {
        pub platform: String,
        pub commands: HashMap<String, String>,
        pub files: HashMap<String, String>,
        pub links: HashMap<String, String>,
        pub spawned: Arc<Mutex<Vec<Vec<String>>>>,
        pub on_spawn: Box<OnSpawn>,
    }

    impl FakeServices {
        pub fn new(platform: &str) -> Self {
            Self {
                platform: platform.to_string(),
                commands: HashMap::new(),
                files: HashMap::new(),
                links: HashMap::new(),
                spawned: Arc::default(),
                on_spawn: Box::new(|_, _| (String::new(), 1)),
            }
        }
    }

    impl ResolverServices for FakeServices {
        fn host_platform(&self) -> String {
            self.platform.clone()
        }
        fn host_environment(&self) -> HashMap<String, String> {
            HashMap::new()
        }
        fn resolve_command_path(
            &self,
            command: &str,
            _env: &HashMap<String, String>,
        ) -> Option<String> {
            self.commands.get(command).cloned()
        }
        fn exists(&self, path: &str) -> bool {
            self.files.contains_key(&normalize_command_path(path))
        }
        fn file_size(&self, path: &str) -> Option<u64> {
            self.read_file_string(path).map(|text| text.len() as u64)
        }
        fn read_file_string(&self, path: &str) -> Option<String> {
            self.files.get(&normalize_command_path(path)).cloned()
        }
        fn real_path(&self, path: &str) -> Option<String> {
            Some(
                self.links
                    .get(path)
                    .cloned()
                    .unwrap_or_else(|| path.to_string()),
            )
        }
        fn spawn(
            &self,
            command: &str,
            args: &[String],
            _env: &HashMap<String, String>,
        ) -> BoxFuture<Result<ProbeOutput, String>> {
            let mut call = vec![command.to_string()];
            call.extend_from_slice(args);
            self.spawned
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(call);
            let (stdout, exit_code) = (self.on_spawn)(command, args);
            Box::pin(async move {
                Ok(ProbeOutput {
                    stdout: stdout.into_bytes(),
                    exit_code,
                })
            })
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn derives_the_npm_prefix_only_from_the_global_lib_node_modules_layout() {
        let prefix = |path| npm_global_prefix_from_command_path(path, "@openai/codex");
        assert_eq!(
            prefix("/usr/local/lib/node_modules/@openai/codex/bin/codex.js").as_deref(),
            Some("/usr/local")
        );
        assert_eq!(
            prefix("/usr/local/lib/node_modules/other/node_modules/@openai/codex/bin/codex.js"),
            None
        );
        assert_eq!(
            prefix("/lib/node_modules/@openai/codex/bin/codex.js").as_deref(),
            Some("/")
        );
        assert_eq!(
            prefix("/work/app/node_modules/@openai/codex/bin/codex.js"),
            None
        );
    }

    #[test]
    fn parses_homebrew_and_chocolatey_outputs() {
        let owned =
            homebrew_ownership_from_command_path("/opt/homebrew/Cellar/codex/1.0/bin/codex")
                .expect("keg");
        assert_eq!(owned.kind, HomebrewKind::Formula);
        assert_eq!(owned.name, "codex");
        assert_eq!(owned.prefix, "/opt/homebrew");
        assert_eq!(
            parse_homebrew_latest_version(
                r#"{"formulae":[{"versions":{"stable":"1.2.0"}}]}"#,
                &owned
            )
            .as_deref(),
            Some("1.2.0")
        );
        assert_eq!(
            parse_chocolatey_latest_version("claude-code|2.1.304\r\n", "claude-code").as_deref(),
            Some("2.1.304")
        );
        assert_eq!(parse_chocolatey_latest_version("", "claude-code"), None);
    }

    #[tokio::test]
    async fn asks_npm_outdated_then_ls_for_current_packages() {
        let mut services = testing::FakeServices::new("linux");
        services
            .commands
            .insert("npm".into(), "/usr/bin/npm".into());
        services.on_spawn = Box::new(|_, args| {
            if args[0] == "outdated" {
                ("{}".into(), 0)
            } else {
                (
                    r#"{"dependencies":{"@example/outdated-ls":{"version":"1.0.0"}}}"#.into(),
                    0,
                )
            }
        });
        let version = resolve_npm_global_latest_version(
            Arc::new(services),
            "@example/outdated-ls".into(),
            "/opt/node".into(),
            HashMap::new(),
        )
        .await;
        assert_eq!(version.as_deref(), Some("1.0.0"));
    }
}
