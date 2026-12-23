#![allow(dead_code)]
//! Port of `packages/provider-fx/src/server/maintenance.ts`.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use ortres_shared::js_text::js_trim;

use crate::provider_core::server_maintenance_resolver::is_win_get_claude_command_path::{
    HomebrewKind, LookupFactory, ResolvedMaintenance, Services, homebrew_ownership_from_command_path,
};
use crate::provider_core::server_maintenance_resolver::make_cached_provider_maintenance_resolution::RegistryClient;
use crate::provider_core::server_maintenance_resolver::npm_prefix::{
    ProviderMaintenanceCapabilitiesResolver, resolve_homebrew_provider_maintenance,
    resolve_mac_ports_owner,
};
use crate::provider_core::server_maintenance_resolver::parse_npm_pack_version::{
    MaintenanceOwner, resolve_mise_provider_maintenance,
};
use crate::provider_core::server_maintenance_resolver::{
    MakeCapabilitiesInput, ManualOnlyInput, ProviderMaintenanceResolutionContext,
    is_nix_store_command_path, make_manual_only_provider_maintenance_capabilities,
    make_provider_maintenance_capabilities,
};
use crate::provider_fx::server_acp_support::FX_DRIVER_KIND;

/// The stable release `fx upgrade` and fx's setup script install.
const FX_LATEST_RELEASE_URL: &str = "https://releases.fx.sh/latest.txt";

pub async fn fetch_latest_fx_version(client: Arc<dyn RegistryClient>) -> Option<String> {
    let answer = tokio::time::timeout(
        client.deadline(),
        client.get(FX_LATEST_RELEASE_URL.to_string(), "*/*"),
    )
    .await;
    let Ok(Ok((status, body))) = answer else {
        return None;
    };
    if !(200..300).contains(&status) {
        return None;
    }
    // /^v?(\d+\.\d+\.\d+)$/
    let body = js_trim(&body);
    let version = body.strip_prefix('v').unwrap_or(body);
    let parts: Vec<&str> = version.split('.').collect();
    (parts.len() == 3
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())))
    .then(|| version.to_string())
}

pub struct FxMaintenance {
    lookup_latest_version: LookupFactory,
    /// `HostProcess.KernelRelease`.
    kernel_release: String,
}

// fx after 0.0.13 needs Darwin 24, but its updater does not check the host version.
pub fn make_fx_maintenance(
    lookup_latest_version: LookupFactory,
    kernel_release: String,
) -> FxMaintenance {
    FxMaintenance {
        lookup_latest_version,
        kernel_release,
    }
}

impl ProviderMaintenanceCapabilitiesResolver for FxMaintenance {
    fn resolve<'a>(
        &'a self,
        services: &'a Services,
        context: Option<ProviderMaintenanceResolutionContext>,
    ) -> Pin<Box<dyn Future<Output = ResolvedMaintenance> + Send + 'a>> {
        Box::pin(self.resolve_context(services, context))
    }
}

/// `Number.parseInt(release, 10) < 24`, false for no number.
fn is_before_darwin_24(release: &str) -> bool {
    let release = js_trim(release);
    if let Some(negative) = release.strip_prefix('-') {
        return negative.starts_with(|c: char| c.is_ascii_digit());
    }
    let digits: String = release
        .strip_prefix('+')
        .unwrap_or(release)
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse::<u64>().is_ok_and(|major| major < 24)
}

/// `makeManualOnlyProviderMaintenanceCapabilities` with fx's input.
fn manual_only(
    install_path: Option<&str>,
    lookup_latest_version: Option<&LookupFactory>,
    manual_command: Option<String>,
) -> ResolvedMaintenance {
    let mut resolved = ResolvedMaintenance::from_basic(
        make_manual_only_provider_maintenance_capabilities(ManualOnlyInput {
            provider: FX_DRIVER_KIND.to_string(),
            package_name: None,
            install_path: install_path
                .filter(|path| !path.is_empty())
                .map(str::to_string),
            has_lookup: lookup_latest_version.is_some(),
            manual_command,
        }),
    );
    resolved.lookup_latest_version = lookup_latest_version.cloned();
    resolved
}

impl FxMaintenance {
    async fn resolve_context(
        &self,
        services: &Services,
        context: Option<ProviderMaintenanceResolutionContext>,
    ) -> ResolvedMaintenance {
        let Some(context) = context.filter(|context| {
            !(context.platform == "darwin" && is_before_darwin_24(&self.kernel_release))
        }) else {
            return manual_only(None, None, None);
        };
        let install_path = Some(context.real_command_path.as_str());
        let owner = MaintenanceOwner {
            provider: FX_DRIVER_KIND,
            package_name: None,
        };
        // fx has no mise registry tool, so a mise-owned install stays manual-only.
        if resolve_mise_provider_maintenance(services, &owner, None, &context)
            .await
            .is_some()
        {
            return manual_only(install_path, Some(&self.lookup_latest_version), None);
        }
        if [&context.resolved_command_path, &context.real_command_path]
            .into_iter()
            .any(|path| is_nix_store_command_path(path))
        {
            return manual_only(install_path, None, None);
        }
        if let Some(mac_ports_name) = resolve_mac_ports_owner(services, &context).await {
            let manual_command =
                (!mac_ports_name.is_empty()).then(|| format!("sudo port upgrade {mac_ports_name}"));
            return manual_only(install_path, None, manual_command);
        }
        if let Some(homebrew) = homebrew_ownership_from_command_path(&context.real_command_path) {
            if homebrew.kind != HomebrewKind::Formula || homebrew.name != "fx-agent" {
                return manual_only(None, None, None);
            }
            return resolve_homebrew_provider_maintenance(services, &owner, &homebrew, &context)
                .await
                .unwrap_or_else(|| manual_only(None, None, None));
        }
        let mut resolved = ResolvedMaintenance::from_basic(make_provider_maintenance_capabilities(
            MakeCapabilitiesInput {
                provider: FX_DRIVER_KIND.to_string(),
                package_name: None,
                update_executable: Some(context.resolved_command_path.clone()),
                update_args: vec!["upgrade".to_string()],
                update_lock_key: Some(format!("fx:{}", context.real_command_path)),
                update_command: None,
                platform: Some(context.platform.clone()),
                env: Some(context.env.clone()),
                latest_version: None,
                has_lookup: false,
            },
        ));
        resolved.lookup_latest_version = Some(self.lookup_latest_version.clone());
        resolved
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use ortres_types::server::ServerProvider;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;
    use crate::provider_core::server_maintenance_resolver::is_win_get_claude_command_path::{
        BoxFuture, HostResolverServices, ProbeOutput, ResolverServices,
    };
    use crate::provider_core::server_maintenance_resolver::make_cached_provider_maintenance_resolution::enrich_provider_snapshot_with_version_advisory;
    use crate::provider_core::server_provider_latest_versions::ProviderLatestVersions;

    struct Serving(u16, &'static str);

    impl RegistryClient for Serving {
        fn get(
            &self,
            _url: String,
            _accept: &'static str,
        ) -> BoxFuture<Result<(u16, String), String>> {
            let answer = (self.0, self.1.to_string());
            Box::pin(async move { Ok(answer) })
        }
    }

    /// The host's files, with `brew` answered from memory.
    struct Brew {
        reported_prefix: Arc<Mutex<String>>,
    }

    impl ResolverServices for Brew {
        fn host_platform(&self) -> String {
            "darwin".to_string()
        }
        fn host_environment(&self) -> HashMap<String, String> {
            HashMap::new()
        }
        fn resolve_command_path(
            &self,
            _command: &str,
            _env: &HashMap<String, String>,
        ) -> Option<String> {
            None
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
            HostResolverServices.real_path(path)
        }
        fn spawn(
            &self,
            _command: &str,
            args: &[String],
            _env: &HashMap<String, String>,
        ) -> BoxFuture<Result<ProbeOutput, String>> {
            let output = if args.first().is_some_and(|arg| arg == "--prefix") {
                self.reported_prefix.lock().unwrap().clone()
            } else {
                json!({ "formulae": [{ "versions": { "stable": "0.0.14" } }] }).to_string()
            };
            Box::pin(async move {
                Ok(ProbeOutput {
                    stdout: output.into_bytes(),
                    exit_code: 0,
                })
            })
        }
    }

    fn lookup(version: &'static str) -> LookupFactory {
        Arc::new(move || Box::pin(async move { Some(version.to_string()) }))
    }

    fn context(
        binary: &str,
        resolved: &str,
        real: &str,
        platform: &str,
        env: &[(&str, &str)],
    ) -> ProviderMaintenanceResolutionContext {
        ProviderMaintenanceResolutionContext {
            binary_path: binary.to_string(),
            resolved_command_path: resolved.to_string(),
            real_command_path: real.to_string(),
            platform: platform.to_string(),
            env: env
                .iter()
                .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
                .collect(),
        }
    }

    async fn resolve(
        resolver: &FxMaintenance,
        services: &Services,
        context: ProviderMaintenanceResolutionContext,
    ) -> ResolvedMaintenance {
        resolver.resolve(services, Some(context)).await
    }

    async fn advisory(capabilities: &ResolvedMaintenance) -> serde_json::Value {
        let snapshot: ServerProvider = serde_json::from_value(json!({
            "instanceId": "fx",
            "driver": "fx",
            "enabled": true,
            "installed": true,
            "version": "0.0.13",
            "status": "ready",
            "auth": { "status": "authenticated" },
            "checkedAt": "2026-10-29T00:00:00.000Z",
            "models": [],
            "skills": [],
            "slashCommands": [],
        }))
        .unwrap();
        let client: Arc<dyn RegistryClient> = Arc::new(Serving(200, "unused"));
        let enriched = enrich_provider_snapshot_with_version_advisory(
            &ProviderLatestVersions::new(),
            &client,
            || "2026-10-29T00:00:00.000Z".to_string(),
            snapshot,
            Some(capabilities),
            Some(true),
        )
        .await;
        serde_json::to_value(enriched.version_advisory.expect("advisory")).unwrap()
    }

    #[tokio::test]
    async fn uses_the_owning_homebrew_installation_and_otherwise_stays_manual_only() {
        let directory = tempfile::Builder::new()
            .prefix("t3-fx-brew-")
            .tempdir()
            .unwrap();
        let prefix = HostResolverServices
            .real_path(&directory.path().to_string_lossy())
            .unwrap();
        let join = |parts: &[&str]| {
            let mut path = std::path::PathBuf::from(&prefix);
            path.extend(parts);
            path.to_string_lossy().into_owned()
        };
        let brew_path = join(&["bin", "brew"]);
        std::fs::create_dir_all(join(&["bin"])).unwrap();
        std::fs::write(&brew_path, "").unwrap();
        let reported_prefix = Arc::new(Mutex::new(prefix.clone()));
        let services: Services = Arc::new(Brew {
            reported_prefix: reported_prefix.clone(),
        });
        let binary = join(&["bin", "fx"]);
        let keg = join(&["Cellar", "fx-agent", "0.0.13", "bin", "fx"]);
        let context_of = |real: &str| context(&binary, &binary, real, "darwin", &[("PATH", "")]);
        // Homebrew must not use fx's release channel.
        let release_channel: LookupFactory =
            Arc::new(|| Box::pin(async { panic!("Homebrew must not use fx's release channel") }));
        let resolver = make_fx_maintenance(release_channel, "24.0.0".to_string());

        let capabilities = resolve(&resolver, &services, context_of(&keg)).await;
        let update = capabilities.capabilities.update.expect("update");
        assert_eq!(update.executable, brew_path);
        assert_eq!(update.args, ["upgrade", "fx-agent"]);
        assert_eq!(update.lock_key, "homebrew");
        let latest = capabilities.lookup_latest_version.expect("lookup");
        assert_eq!(latest().await.as_deref(), Some("0.0.14"));

        *reported_prefix.lock().unwrap() = join(&["another-installation"]);
        let other = resolve(&resolver, &services, context_of(&keg)).await;
        assert!(other.capabilities.update.is_none());
        std::fs::remove_file(&brew_path).unwrap();
        let without_brew = resolve(&resolver, &services, context_of(&keg)).await;
        assert!(without_brew.capabilities.update.is_none());
        let other_keg = join(&["Cellar", "mise", "1.0.0", "bin", "fx"]);
        let other_formula = resolve(&resolver, &services, context_of(&other_keg)).await;
        assert!(other_formula.capabilities.update.is_none());
    }

    #[tokio::test]
    async fn offers_fx_upgrade_on_the_instances_own_binary_once_a_newer_release_is_out() {
        let services: Services = HostResolverServices::live();
        let binary_path = "/opt/tools/custom fx";
        let release_file: Arc<dyn RegistryClient> = Arc::new(Serving(200, "v0.0.15\n"));
        let fetch: LookupFactory =
            Arc::new(move || Box::pin(fetch_latest_fx_version(release_file.clone())));
        let capabilities = resolve(
            &make_fx_maintenance(fetch, "24.0.0".to_string()),
            &services,
            context(
                binary_path,
                binary_path,
                "/opt/tools/fx-real",
                "darwin",
                &[("HOME", "/home/fx")],
            ),
        )
        .await;
        let update = capabilities.capabilities.update.as_ref().expect("update");
        assert_eq!(update.executable, binary_path);
        assert_eq!(update.args, ["upgrade"]);
        assert_eq!(update.command, format!("'{binary_path}' upgrade"));
        assert_eq!(update.lock_key, "fx:/opt/tools/fx-real");
        assert_eq!(
            update.env,
            Some(HashMap::from([(
                "HOME".to_string(),
                "/home/fx".to_string()
            )]))
        );

        let enriched = advisory(&capabilities).await;
        assert_eq!(enriched["status"], "behind_latest");
        assert_eq!(enriched["currentVersion"], "0.0.13");
        assert_eq!(enriched["latestVersion"], "0.0.15");
        assert_eq!(enriched["canUpdate"], true);
        assert_eq!(
            enriched["updateCommand"],
            format!("'{binary_path}' upgrade")
        );

        let resolver = make_fx_maintenance(lookup("0.0.15"), "24.0.0".to_string());
        let directory = tempfile::Builder::new()
            .prefix("t3-fx-mise-")
            .tempdir()
            .unwrap();
        let directory_path = directory.path().to_string_lossy().into_owned();
        let wrapper_path = directory.path().join("fx").to_string_lossy().into_owned();
        for (managed_path, env) in [
            ("/home/fx/.local/share/mise/installs/fx/0.0.15/bin/fx", None),
            ("/home/fx/.local/share/mise/shims/fx", None),
            ("/home/fx/.local/share/mise/command-wrappers/fx", None),
            (
                "/opt/tools/installs/fx/0.0.15/bin/fx",
                Some(("MISE_DATA_DIR", "/opt/tools/")),
            ),
            (
                "/opt/versions/fx/0.0.15/bin/fx",
                Some(("MISE_INSTALLS_DIR", "/opt/versions")),
            ),
            (
                "/opt/store/fx-abc/bin/fx",
                Some(("MISE_INSTALL_STORE_DIR", "/opt/store")),
            ),
            (
                "/opt/system/installs/fx/0.0.15/bin/fx",
                Some(("MISE_SYSTEM_DATA_DIR", "/opt/system")),
            ),
            (
                "/opt/system-installs/fx/0.0.15/bin/fx",
                Some(("MISE_SYSTEM_INSTALLS_DIR", "/opt/system-installs")),
            ),
        ] {
            let env: Vec<(&str, &str)> = env.into_iter().collect();
            for (resolved_path, real_path) in
                [(managed_path, binary_path), (binary_path, managed_path)]
            {
                let managed = resolve(
                    &resolver,
                    &services,
                    context(binary_path, resolved_path, real_path, "linux", &env),
                )
                .await;
                assert!(managed.capabilities.update.is_none(), "{managed_path}");
                let managed_advisory = advisory(&managed).await;
                assert_eq!(managed_advisory["status"], "behind_latest");
                assert_eq!(managed_advisory["latestVersion"], "0.0.15");
                assert_eq!(managed_advisory["canUpdate"], false);
                assert_eq!(
                    managed.capabilities.install_path.as_deref(),
                    Some(real_path)
                );
            }
        }
        let shims = [
            ("MISE_SHIMS_DIR", directory_path.as_str()),
            ("MISE_SYSTEM_SHIMS_DIR", directory_path.as_str()),
        ];
        let wrapper = || context(&wrapper_path, &wrapper_path, &wrapper_path, "linux", &shims);
        for command in ["x", "exec"] {
            std::fs::write(
                &wrapper_path,
                format!("#!/bin/sh\nexec mise {command} -- fx \"$@\"\n"),
            )
            .unwrap();
            let managed = resolve(&resolver, &services, wrapper()).await;
            assert!(managed.capabilities.update.is_none());
            assert_eq!(
                managed.capabilities.install_path.as_deref(),
                Some(wrapper_path.as_str())
            );
            let latest = managed.lookup_latest_version.expect("lookup");
            assert_eq!(latest().await.as_deref(), Some("0.0.15"));
        }
        std::fs::write(&wrapper_path, "#!/bin/sh\nexit 0\n").unwrap();
        let unmanaged = resolve(&resolver, &services, wrapper()).await;
        assert!(unmanaged.capabilities.update.is_some());
        let outside_mise = "/opt/tools-extra/installs/fx/0.0.15/bin/fx";
        let outside = resolve(
            &resolver,
            &services,
            context(
                outside_mise,
                outside_mise,
                outside_mise,
                "linux",
                &[("MISE_DATA_DIR", "/opt/tools")],
            ),
        )
        .await;
        assert!(outside.capabilities.update.is_some());
    }

    #[tokio::test]
    async fn leaves_the_latest_version_unknown_when_the_release_file_is_unusable() {
        for response in [
            Serving(200, "<html>not found</html>"),
            Serving(503, "v0.0.15"),
        ] {
            assert_eq!(fetch_latest_fx_version(Arc::new(response)).await, None);
        }
        let services: Services = HostResolverServices::live();
        let unresolved = make_fx_maintenance(lookup("0.0.15"), "24.0.0".to_string())
            .resolve(&services, None)
            .await;
        assert!(unresolved.capabilities.update.is_none());
    }

    #[tokio::test]
    async fn offers_no_update_or_latest_version_on_macos_14_which_newer_fx_cannot_run_on() {
        let services: Services = HostResolverServices::live();
        let binary_path = "/opt/tools/fx";
        let capabilities = resolve(
            &make_fx_maintenance(lookup("0.0.15"), "23.6.0".to_string()),
            &services,
            context(binary_path, binary_path, binary_path, "darwin", &[]),
        )
        .await;
        assert!(capabilities.capabilities.update.is_none());
        assert!(capabilities.lookup_latest_version.is_none());
    }
}
