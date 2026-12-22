#![allow(dead_code)]
//! Port of `packages/provider-core/src/server/maintenanceResolver.ts` lines 1388–1578 (part 5).

use std::convert::Infallible;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::WeakShared;
use ortres_types::server::{
    ServerProvider, ServerProviderVersionAdvisory, ServerProviderVersionAdvisoryStatus,
};
use serde_json::Value;
use tokio::time::Instant;

use super::is_win_get_claude_command_path::{BoxFuture, ResolvedMaintenance};
use super::npm_prefix::make_manual_provider_maintenance_capabilities;
use super::{
    LATEST_VERSION_TIMEOUT_MS, MAINTENANCE_CAPABILITIES_CACHE_TTL,
    PROVIDER_UPDATE_ACTION_TOAST_MESSAGE, make_targeted_provider_update_action, non_empty_string,
    resolve_latest_provider_update_action,
};
use crate::provider_core::server_provider_latest_versions::ProviderLatestVersions;
use crate::provider_failure::encode_uri_component;

type Resolve = dyn Fn() -> BoxFuture<ResolvedMaintenance> + Send + Sync;
type Run = BoxFuture<Arc<ResolvedMaintenance>>;

/// One cached resolution, shared by concurrent callers.
pub struct CachedProviderMaintenanceResolution {
    resolve: Box<Resolve>,
    state: Mutex<CacheState>,
}

#[derive(Default)]
struct CacheState {
    runs: u64,
    entry: Option<CacheEntry>,
}

enum CacheEntry {
    /// Held weakly: the run ends with its last caller, and the next caller starts another.
    Running(u64, WeakShared<Run>),
    Resolved(Instant, Arc<ResolvedMaintenance>),
}

impl CachedProviderMaintenanceResolution {
    fn state(&self) -> MutexGuard<'_, CacheState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `fresh` starts its own resolution instead of joining the one already running.
    pub async fn get(&self, fresh: bool) -> Arc<ResolvedMaintenance> {
        let (id, run) = {
            let mut state = self.state();
            let running = match &state.entry {
                Some(CacheEntry::Resolved(expires_at, value))
                    if !fresh && Instant::now() < *expires_at =>
                {
                    return value.clone();
                }
                Some(CacheEntry::Running(id, run)) if !fresh => run.upgrade().map(|run| (*id, run)),
                _ => None,
            };
            running.unwrap_or_else(|| {
                let resolution = (self.resolve)();
                let run: Run = Box::pin(async move { Arc::new(resolution.await) });
                let run = run.shared();
                state.runs += 1;
                let id = state.runs;
                state.entry = run.downgrade().map(|run| CacheEntry::Running(id, run));
                (id, run)
            })
        };
        let value = run.await;
        let mut state = self.state();
        if matches!(&state.entry, Some(CacheEntry::Running(current, _)) if *current == id) {
            state.entry = Some(CacheEntry::Resolved(
                Instant::now() + MAINTENANCE_CAPABILITIES_CACHE_TTL,
                value.clone(),
            ));
        }
        value
    }
}

pub fn make_cached_provider_maintenance_resolution(
    resolve: impl Fn() -> BoxFuture<ResolvedMaintenance> + Send + Sync + 'static,
) -> CachedProviderMaintenanceResolution {
    CachedProviderMaintenanceResolution {
        resolve: Box::new(resolve),
        state: Mutex::default(),
    }
}

fn manual_update_message(latest_version: &str, install_path: Option<&str>) -> String {
    match install_path.filter(|path| !path.is_empty()) {
        Some(install_path) => format!(
            "Version {latest_version} is out. Ortres runs {install_path}; update it with the app or tool that installed it."
        ),
        None => format!(
            "Version {latest_version} is out. Update it with the app or tool that installed it."
        ),
    }
}

fn derive_version_advisory(
    current_version: Option<&str>,
    latest_version: Option<&str>,
    resolved: &ResolvedMaintenance,
) -> (ServerProviderVersionAdvisoryStatus, Option<String>) {
    let (Some(current), Some(latest)) = (
        current_version.filter(|version| !version.is_empty()),
        latest_version.filter(|version| !version.is_empty()),
    ) else {
        return (ServerProviderVersionAdvisoryStatus::Unknown, None);
    };
    let capabilities = &resolved.capabilities;
    let behind = match &capabilities.compare_versions {
        Some(compare) => compare(current, latest) < 0,
        None => ortres_shared::semver::compare_semver_versions(current, latest).is_lt(),
    };
    if !behind {
        return (ServerProviderVersionAdvisoryStatus::Current, None);
    }
    let message = if capabilities.update.is_none() {
        manual_update_message(latest, capabilities.install_path.as_deref())
    } else {
        PROVIDER_UPDATE_ACTION_TOAST_MESSAGE.to_string()
    };
    (
        ServerProviderVersionAdvisoryStatus::BehindLatest,
        Some(message),
    )
}

pub struct VersionAdvisoryInput<'a> {
    pub driver: &'a str,
    pub current_version: Option<&'a str>,
    pub latest_version: Option<&'a str>,
    pub checked_at: Option<&'a str>,
    pub maintenance_capabilities: Option<&'a ResolvedMaintenance>,
}

pub fn create_provider_version_advisory(
    input: VersionAdvisoryInput<'_>,
) -> ServerProviderVersionAdvisory {
    let manual;
    let resolved = match input.maintenance_capabilities {
        Some(resolved) => resolved,
        None => {
            manual = make_manual_provider_maintenance_capabilities(input.driver);
            &manual
        }
    };
    let (status, message) =
        derive_version_advisory(input.current_version, input.latest_version, resolved);
    let basic = resolved.to_basic();
    ServerProviderVersionAdvisory {
        status,
        current_version: input.current_version.map(str::to_string),
        latest_version: input.latest_version.map(str::to_string),
        update_command: resolve_latest_provider_update_action(&basic, input.latest_version)
            .map(|action| action.command)
            .or_else(|| basic.manual_command.clone()),
        can_update: Some(Some(basic.update.is_some())),
        can_install_version: Some(make_targeted_provider_update_action(&basic, "0.0.0").is_some()),
        checked_at: input.checked_at.map(str::to_string),
        message,
        extra: serde_json::Map::new(),
    }
}

/// The `HttpClient` service: one GET returning status and body.
pub trait RegistryClient: Send + Sync {
    fn get(&self, url: String, accept: &'static str) -> BoxFuture<Result<(u16, String), String>>;

    /// How long one request may take, its body included.
    fn deadline(&self) -> Duration {
        Duration::from_millis(LATEST_VERSION_TIMEOUT_MS)
    }
}

impl RegistryClient for reqwest::Client {
    fn get(&self, url: String, accept: &'static str) -> BoxFuture<Result<(u16, String), String>> {
        let request = reqwest::Client::get(self, url).header("accept", accept);
        Box::pin(async move {
            let response = request.send().await.map_err(|error| error.to_string())?;
            let status = response.status().as_u16();
            let body = response.text().await.map_err(|error| error.to_string())?;
            Ok((status, body))
        })
    }
}

async fn fetch_npm_latest_version(
    client: Arc<dyn RegistryClient>,
    package_name: String,
) -> Option<String> {
    let url = format!(
        "https://registry.npmjs.org/{}/latest",
        encode_uri_component(&package_name)
    );
    // The deadline covers the body too: headers can arrive before the JSON stalls.
    let (status, body) =
        tokio::time::timeout(client.deadline(), client.get(url, "application/json"))
            .await
            .ok()?
            .ok()?;
    if !(200..300).contains(&status) {
        return None;
    }
    let payload: Value = serde_json::from_str(&body).ok()?;
    non_empty_string(payload.as_object()?.get("version")?.as_str())
}

/// The installer's own answer is cached apart from the npm registry entry. A
/// manual-only install has no command to key on, so its executable stands in.
pub(super) fn installer_latest_version_key(resolved: &ResolvedMaintenance) -> Option<String> {
    resolved.lookup_latest_version.as_ref()?;
    let capabilities = &resolved.capabilities;
    if let Some(key) = capabilities
        .latest_version_cache_key
        .as_ref()
        .filter(|key| !key.is_empty())
    {
        return Some(key.clone());
    }
    if let Some(update) = &capabilities.update {
        let mut parts = vec![update.lock_key.as_str(), update.executable.as_str()];
        parts.extend(update.args.iter().map(String::as_str));
        return Some(parts.join("\0"));
    }
    match capabilities
        .install_path
        .as_ref()
        .filter(|path| !path.is_empty())
    {
        Some(install_path) => Some(["manual", install_path].join("\0")),
        None => capabilities
            .package_name
            .as_ref()
            .map(|name| format!("npm-registry\0{name}")),
    }
}

pub fn latest_provider_version_cache_keys(resolved: &ResolvedMaintenance) -> Vec<String> {
    [
        resolved.capabilities.package_name.clone(),
        installer_latest_version_key(resolved),
    ]
    .into_iter()
    .flatten()
    .collect()
}

pub async fn resolve_latest_provider_version(
    latest_versions: &ProviderLatestVersions,
    client: &Arc<dyn RegistryClient>,
    resolved: &ResolvedMaintenance,
) -> Option<String> {
    let installer_key = installer_latest_version_key(resolved).filter(|key| !key.is_empty());
    if let (Some(installer_key), Some(lookup)) = (installer_key, &resolved.lookup_latest_version) {
        let lookup = lookup.clone();
        let installable = latest_versions
            .cached(
                &installer_key,
                move || {
                    let found = lookup();
                    async move { Ok::<_, Infallible>(found.await) }
                },
                false,
            )
            .await
            .unwrap_or_else(|never| match never {});
        if installable.is_some() {
            return installable;
        }
    }
    if let Some(latest_version) = &resolved.capabilities.latest_version {
        return latest_version.clone();
    }
    let package_name = resolved
        .capabilities
        .package_name
        .as_ref()
        .filter(|name| !name.is_empty())?;
    let client = client.clone();
    let name = package_name.clone();
    latest_versions
        .cached(
            package_name,
            move || {
                let found = fetch_npm_latest_version(client.clone(), name.clone());
                async move { Ok::<_, Infallible>(found.await) }
            },
            false,
        )
        .await
        .unwrap_or_else(|never| match never {})
}

pub async fn invalidate_latest_provider_version(
    latest_versions: &ProviderLatestVersions,
    resolved: &ResolvedMaintenance,
) {
    for key in latest_provider_version_cache_keys(resolved) {
        latest_versions.invalidate(&key).await;
    }
}

pub async fn enrich_provider_snapshot_with_version_advisory(
    latest_versions: &ProviderLatestVersions,
    client: &Arc<dyn RegistryClient>,
    now_iso: impl Fn() -> String,
    mut snapshot: ServerProvider,
    maintenance_capabilities: Option<&ResolvedMaintenance>,
    enable_provider_update_checks: Option<bool>,
) -> ServerProvider {
    let manual;
    let resolved = match maintenance_capabilities {
        Some(resolved) => resolved,
        None => {
            manual = make_manual_provider_maintenance_capabilities(&snapshot.driver);
            &manual
        }
    };
    let current_version = match &snapshot.installed_version {
        Some(installed_version) => installed_version.clone(),
        None => snapshot.version.clone(),
    };
    let should_resolve_latest_version = enable_provider_update_checks != Some(false)
        && snapshot.enabled
        && snapshot.installed
        && current_version
            .as_ref()
            .is_some_and(|version| !version.is_empty());
    let (latest_version, checked_at) = if should_resolve_latest_version {
        let latest = resolve_latest_provider_version(latest_versions, client, resolved).await;
        (latest, now_iso())
    } else {
        (None, snapshot.checked_at.clone())
    };
    snapshot.version_advisory = Some(create_provider_version_advisory(VersionAdvisoryInput {
        driver: &snapshot.driver,
        current_version: current_version.as_deref(),
        latest_version: latest_version.as_deref(),
        checked_at: Some(&checked_at),
        maintenance_capabilities: Some(resolved),
    }));
    snapshot
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::super::{
        MakeCapabilitiesInput, ManualOnlyInput, make_manual_only_provider_maintenance_capabilities,
        make_provider_maintenance_capabilities,
    };
    use super::*;

    struct Registry(Option<(u16, &'static str)>);

    impl RegistryClient for Registry {
        fn get(
            &self,
            _url: String,
            _accept: &'static str,
        ) -> BoxFuture<Result<(u16, String), String>> {
            let answer = self.0;
            Box::pin(async move {
                match answer {
                    Some((status, body)) => Ok((status, body.to_string())),
                    None => std::future::pending().await,
                }
            })
        }
    }

    fn manual_package_tool() -> ResolvedMaintenance {
        ResolvedMaintenance::from_basic(make_manual_only_provider_maintenance_capabilities(
            ManualOnlyInput {
                provider: "packageTool".into(),
                package_name: Some("@example/package-tool".into()),
                install_path: None,
                has_lookup: false,
                manual_command: None,
            },
        ))
    }

    fn tool(executable: &str, args: &[&str], lock_key: &str) -> ResolvedMaintenance {
        ResolvedMaintenance::from_basic(make_provider_maintenance_capabilities(
            MakeCapabilitiesInput {
                provider: "packageTool".into(),
                package_name: Some("@example/package-tool".into()),
                update_executable: Some(executable.into()),
                update_args: args.iter().map(|arg| (*arg).to_string()).collect(),
                update_lock_key: Some(lock_key.into()),
                update_command: None,
                platform: Some("linux".into()),
                env: None,
                latest_version: None,
                has_lookup: false,
            },
        ))
    }

    fn advisory(
        current: &str,
        latest: &str,
        resolved: &ResolvedMaintenance,
    ) -> ServerProviderVersionAdvisory {
        create_provider_version_advisory(VersionAdvisoryInput {
            driver: "packageTool",
            current_version: Some(current),
            latest_version: Some(latest),
            checked_at: None,
            maintenance_capabilities: Some(resolved),
        })
    }

    async fn latest_from(registry: Registry, resolved: &ResolvedMaintenance) -> Option<String> {
        let client: Arc<dyn RegistryClient> = Arc::new(registry);
        resolve_latest_provider_version(&ProviderLatestVersions::new(), &client, resolved).await
    }

    #[tokio::test]
    async fn prefers_the_installers_own_latest_version_over_the_npm_registry() {
        let mut resolved = manual_package_tool();
        resolved.capabilities.latest_version = Some(Some("1.2.0".into()));
        let version = latest_from(Registry(None), &resolved).await;
        assert_eq!(version.as_deref(), Some("1.2.0"));
    }

    #[tokio::test]
    async fn reads_the_latest_version_from_the_npm_registry() {
        let version = latest_from(
            Registry(Some((200, r#"{"version":"1.2.3"}"#))),
            &manual_package_tool(),
        )
        .await;
        assert_eq!(version.as_deref(), Some("1.2.3"));
    }

    #[test]
    fn pins_the_advertised_stable_version_in_a_pnpm_global_update_command() {
        let pnpm = tool(
            "pnpm",
            &[
                "add",
                "-g",
                "--allow-build=@example/package-tool",
                "@example/package-tool@latest",
            ],
            "pnpm-global",
        );
        assert_eq!(
            advisory("1.0.0", "1.1.0", &pnpm).update_command.as_deref(),
            Some("pnpm add -g --allow-build=@example/package-tool @example/package-tool@1.1.0")
        );
        assert_eq!(
            advisory("1.0.0", "1.1.0-beta.1", &pnpm)
                .update_command
                .as_deref(),
            Some("pnpm add -g --allow-build=@example/package-tool @example/package-tool@latest")
        );
        let npm = tool(
            "npm",
            &["install", "-g", "@example/package-tool@latest"],
            "npm-global:/opt/node",
        );
        assert_eq!(
            advisory("1.0.0", "1.1.0", &npm).update_command.as_deref(),
            Some("npm install -g @example/package-tool@latest")
        );
    }

    #[test]
    fn names_the_install_to_update_when_it_is_behind_but_unowned() {
        let mut resolved = manual_package_tool();
        resolved.capabilities.install_path =
            Some("/Applications/Tool.app/Contents/Resources/bin/package-tool".into());
        let advisory = advisory("2.1.110", "2.1.117", &resolved);
        assert!(matches!(
            advisory.status,
            ServerProviderVersionAdvisoryStatus::BehindLatest
        ));
        assert_eq!(advisory.latest_version.as_deref(), Some("2.1.117"));
        assert_eq!(advisory.update_command, None);
        assert_eq!(advisory.can_update, Some(Some(false)));
        assert_eq!(
            advisory.message.as_deref(),
            Some(
                "Version 2.1.117 is out. Ortres runs /Applications/Tool.app/Contents/Resources/bin/package-tool; update it with the app or tool that installed it."
            )
        );
    }

    #[test]
    fn offers_the_update_when_an_owned_install_is_behind() {
        let npm = tool(
            "npm",
            &["install", "-g", "@example/package-tool@latest"],
            "npm-global:/usr/local",
        );
        let advisory = advisory("2.1.110", "2.1.117", &npm);
        assert_eq!(advisory.can_update, Some(Some(true)));
        assert_eq!(
            advisory.message.as_deref(),
            Some("Install the update now or review provider settings.")
        );
    }

    #[test]
    fn shows_the_chocolatey_upgrade_command_without_offering_to_run_it() {
        let resolved = ResolvedMaintenance::from_basic(
            make_manual_only_provider_maintenance_capabilities(ManualOnlyInput {
                provider: "claudeAgent".into(),
                package_name: Some("@anthropic-ai/claude-code".into()),
                install_path: Some("C:\\ProgramData\\chocolatey\\bin\\claude.exe".into()),
                has_lookup: false,
                manual_command: Some("choco upgrade claude-code".into()),
            }),
        );
        let advisory = advisory("2.1.304", "2.1.306", &resolved);
        assert_eq!(advisory.can_update, Some(Some(false)));
        assert_eq!(advisory.can_install_version, Some(false));
        assert_eq!(
            advisory.update_command.as_deref(),
            Some("choco upgrade claude-code")
        );
    }

    #[tokio::test]
    async fn caches_the_resolution_until_asked_for_a_fresh_one() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let cached = make_cached_provider_maintenance_resolution(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { manual_package_tool() })
        });
        cached.get(false).await;
        cached.get(false).await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        cached.get(true).await;
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
}
