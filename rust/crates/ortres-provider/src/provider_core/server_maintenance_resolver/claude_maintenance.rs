#![allow(dead_code)]
//! Port of `apps/server/src/provider/Drivers/ClaudeMaintenance.ts`, beside the resolver whose
//! internals it uses. `ortresd` re-exports it from `provider::drivers::claude_maintenance`.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use ortres_shared::js_text::js_trim;

use super::is_win_get_claude_command_path::{
    HostResolverServices, LookupFactory, ResolvedMaintenance, ResolverServices, Services, path_join,
};
use super::make_cached_provider_maintenance_resolution::{
    CachedProviderMaintenanceResolution, RegistryClient,
    make_cached_provider_maintenance_resolution,
};
use super::npm_prefix::{
    NativeUpdateHooks, PackageManagedProviderMaintenanceResolver,
    make_package_managed_provider_maintenance_resolver,
    resolve_provider_maintenance_capabilities_effect,
};
use super::{
    MiseProviderTool, NativeUpdate, PackageManagedProviderMaintenanceDefinition,
    normalize_command_path,
};
use crate::claude_query_runner::parse_lenient_json_object;

const NATIVE_RELEASES: &str = "https://downloads.claude.ai/claude-code-releases";

/// The resolver's services, and the one `FileSystem` call only `readUpdateChannel` makes.
pub trait ClaudeMaintenanceServices: ResolverServices {
    /// The names in a directory; `None` when it cannot be read.
    fn read_directory(&self, path: &str) -> Option<Vec<String>>;
}

impl ClaudeMaintenanceServices for HostResolverServices {
    fn read_directory(&self, path: &str) -> Option<Vec<String>> {
        let entries = std::fs::read_dir(path).ok()?;
        entries
            .map(|entry| Some(entry.ok()?.file_name().to_string_lossy().into_owned()))
            .collect()
    }
}

/// On Unix the native launcher links into `${XDG_DATA_HOME:-~/.local/share}/claude/versions`; a
/// plain file at `~/.local/bin/claude` is a wrapper whose owner `claude update` cannot see.
fn is_native_command_path(command_path: &str) -> bool {
    let normalized = normalize_command_path(command_path);
    normalized.ends_with("/.local/bin/claude.exe")
        || normalized.contains("/.local/share/claude/")
        || normalized.contains("/claude/versions/")
}

/// `update`.
fn update() -> PackageManagedProviderMaintenanceResolver {
    make_package_managed_provider_maintenance_resolver(
        PackageManagedProviderMaintenanceDefinition {
            provider: "claudeAgent".to_owned(),
            npm_package_name: "@anthropic-ai/claude-code".to_owned(),
            native_update: Some(NativeUpdate {
                args: vec!["update".to_owned()],
                is_command_path: None,
                requires_command_path: Some(true),
            }),
            mise: Some(MiseProviderTool {
                tool: "claude".to_owned(),
                upgrade: None,
            }),
        },
        NativeUpdateHooks {
            is_command_path: Some(Arc::new(is_native_command_path)),
            env: None,
        },
    )
}

/// `UpdateChannelSettings`: a file with any other channel does not decode.
fn decode_update_channel(contents: &str) -> Option<&'static str> {
    let settings = parse_lenient_json_object(contents)?;
    match settings.get("autoUpdatesChannel")?.as_str()? {
        "latest" => Some("latest"),
        "stable" => Some("stable"),
        _ => None,
    }
}

/// `NativeVersion`: `/^\d+\.\d+\.\d+$/`.
fn is_native_version(version: &str) -> bool {
    let is_number = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    version.split('.').count() == 3 && version.split('.').all(is_number)
}

/// Node's Windows environment ignores the case of a name.
fn environment_value<'a>(
    environment: &'a HashMap<String, String>,
    platform: &str,
    name: &str,
) -> Option<&'a str> {
    let value = environment.get(name).or_else(|| {
        let mut entries = environment.iter().filter(|_| platform == "win32");
        let (_, value) = entries.find(|(candidate, _)| candidate.eq_ignore_ascii_case(name))?;
        Some(value)
    });
    value.map(String::as_str)
}

/// `resolveClaudeHomePath` for a blank `homePath`.
fn server_config_directory(environment: &HashMap<String, String>, platform: &str) -> String {
    let inherited = environment_value(environment, platform, "CLAUDE_CONFIG_DIR")
        .map(js_trim)
        .filter(|directory| !directory.is_empty());
    let directory = match inherited {
        Some(directory) => directory.to_owned(),
        None => path_join(&ortres_shared::host_process::home_directory(), &[".claude"]),
    };
    std::path::absolute(Path::new(&directory))
        .map(|absolute| absolute.to_string_lossy().into_owned())
        .unwrap_or(directory)
}

fn read_update_channel(services: &dyn ClaudeMaintenanceServices) -> &'static str {
    let environment = services.host_environment();
    let platform = services.host_platform();
    let managed_directory = match platform.as_str() {
        "darwin" => "/Library/Application Support/ClaudeCode".to_owned(),
        "win32" => {
            let program_files = environment_value(&environment, &platform, "PROGRAMFILES")
                .filter(|directory| !directory.is_empty())
                .unwrap_or("C:\\Program Files");
            path_join(program_files, &["ClaudeCode"])
        }
        _ => "/etc/claude-code".to_owned(),
    };
    let drop_in_directory = path_join(&managed_directory, &["managed-settings.d"]);
    let mut drop_ins = services
        .read_directory(&drop_in_directory)
        .unwrap_or_default();
    drop_ins.retain(|name| name.ends_with(".json") && !name.starts_with('.'));
    drop_ins.sort();
    // The updater inherits the server's config directory, not the instance's homePath.
    let config_directory = server_config_directory(&environment, &platform);
    let mut settings_paths = vec![
        path_join(&config_directory, &["settings.json"]),
        path_join(&managed_directory, &["managed-settings.json"]),
    ];
    settings_paths.extend(
        drop_ins
            .iter()
            .map(|name| path_join(&drop_in_directory, &[name])),
    );
    settings_paths
        .iter()
        .rev()
        .find_map(|path| decode_update_channel(&services.read_file_string(path)?))
        .unwrap_or("latest")
}

async fn latest_native_version(client: Arc<dyn RegistryClient>, url: String) -> Option<String> {
    let (status, body) = tokio::time::timeout(client.deadline(), client.get(url, "*/*"))
        .await
        .ok()?
        .ok()?;
    let version = js_trim(&body);
    ((200..300).contains(&status) && is_native_version(version)).then(|| version.to_owned())
}

/// `resolveClaudeMaintenance`.
fn resolve_claude_maintenance(
    services: &dyn ClaudeMaintenanceServices,
    client: &Arc<dyn RegistryClient>,
    installation: Arc<ResolvedMaintenance>,
) -> Arc<ResolvedMaintenance> {
    let update = installation.capabilities.update.as_ref();
    if update.is_none_or(|update| update.lock_key != "claudeAgent-native") {
        return installation;
    }
    let url = format!("{NATIVE_RELEASES}/{}", read_update_channel(services));
    let mut resolved = ResolvedMaintenance::from_basic(installation.to_basic());
    resolved.capabilities.latest_version = Some(None);
    resolved.capabilities.latest_version_cache_key = Some(url.clone());
    let client = client.clone();
    let lookup: LookupFactory =
        Arc::new(move || Box::pin(latest_native_version(client.clone(), url.clone())));
    resolved.lookup_latest_version = Some(lookup);
    Arc::new(resolved)
}

/// What `makeClaudeMaintenanceResolution` returns. The installation is cached; the update channel
/// is read on every call.
pub struct ClaudeMaintenanceResolution {
    services: Arc<dyn ClaudeMaintenanceServices>,
    client: Arc<dyn RegistryClient>,
    resolve_installation: CachedProviderMaintenanceResolution,
}

impl ClaudeMaintenanceResolution {
    pub async fn resolve(&self, fresh: bool) -> Arc<ResolvedMaintenance> {
        let installation = self.resolve_installation.get(fresh).await;
        resolve_claude_maintenance(self.services.as_ref(), &self.client, installation)
    }
}

/// `makeClaudeMaintenanceResolution`.
pub fn make_claude_maintenance_resolution<S: ClaudeMaintenanceServices + 'static>(
    services: Arc<S>,
    client: Arc<dyn RegistryClient>,
    binary_path: Option<String>,
    env: Option<HashMap<String, String>>,
) -> ClaudeMaintenanceResolution {
    let update = Arc::new(update());
    let resolver_services: Services = services.clone();
    let resolve_installation = make_cached_provider_maintenance_resolution(move || {
        let (services, update) = (resolver_services.clone(), update.clone());
        let (binary_path, env) = (binary_path.clone(), env.clone());
        Box::pin(async move {
            resolve_provider_maintenance_capabilities_effect(
                &services,
                update.as_ref(),
                binary_path.as_deref(),
                env,
            )
            .await
        })
    });
    ClaudeMaintenanceResolution {
        services,
        client,
        resolve_installation,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "claude_maintenance_tests.rs"]
mod tests;
