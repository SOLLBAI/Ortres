#![allow(dead_code)]
//! Port of `packages/provider-muse/src/server/maintenance.ts`.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use ortres_types::server::ServerProvider;
use serde_json::Value;

use crate::provider_core::server_maintenance_resolver::is_win_get_claude_command_path::{
    ResolvedMaintenance, Services,
};
use crate::provider_core::server_maintenance_resolver::make_cached_provider_maintenance_resolution::{
    RegistryClient, enrich_provider_snapshot_with_version_advisory,
};
use crate::provider_core::server_maintenance_resolver::npm_prefix::ProviderMaintenanceCapabilitiesResolver;
use crate::provider_core::server_maintenance_resolver::parse_npm_pack_version::{
    MaintenanceOwner, resolve_mise_provider_maintenance,
};
use crate::provider_core::server_maintenance_resolver::{
    MakeCapabilitiesInput, ManualOnlyInput, MiseProviderTool, ProviderMaintenanceResolutionContext,
    make_manual_only_provider_maintenance_capabilities, make_provider_maintenance_capabilities,
};
use crate::provider_core::server_provider_latest_versions::ProviderLatestVersions;
use crate::server_status::parse_generic_cli_version;

const DRIVER: &str = "muse";
const MUSE_CHANNELS: [&str; 2] = ["muse-stable", "muse-canary"];

/// `ChannelManifest`: the version when it matches `/^\d+\.\d+\.\d+-R\d+(?:\.\d+)?$/`.
fn decode_channel_manifest(body: &str) -> Option<String> {
    let manifest: Value = serde_json::from_str(body).ok()?;
    let version = manifest.get("version")?.as_str()?;
    muse_version_ends(version.as_bytes(), 0)
        .contains(&Some(version.len()))
        .then(|| version.to_string())
}

fn digits_end(bytes: &[u8], start: usize) -> Option<usize> {
    let count = bytes
        .get(start..)?
        .iter()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    (count > 0).then_some(start + count)
}

/// Ends of `\d+\.\d+\.\d+-R\d+(?:\.\d+)?` at `start`, the longer one first.
fn muse_version_ends(bytes: &[u8], start: usize) -> [Option<usize>; 2] {
    let after = |index: usize, separator: &[u8]| {
        bytes
            .get(index..)?
            .starts_with(separator)
            .then(|| digits_end(bytes, index + separator.len()))?
    };
    let short = digits_end(bytes, start)
        .and_then(|index| after(index, b"."))
        .and_then(|index| after(index, b"."))
        .and_then(|index| after(index, b"-R"));
    [short.and_then(|index| after(index, b".")), short]
}

pub fn parse_muse_version(output: &str) -> Option<String> {
    let bytes = output.as_bytes();
    let is_word = |byte: &u8| byte.is_ascii_alphanumeric() || *byte == b'_';
    (0..bytes.len())
        .filter(|&start| start == 0 || !is_word(&bytes[start - 1]))
        .find_map(|start| {
            let end = muse_version_ends(bytes, start)
                .into_iter()
                .flatten()
                .find(|&end| !bytes.get(end).is_some_and(is_word))?;
            Some(output[start..end].to_string())
        })
        .or_else(|| parse_generic_cli_version(output))
}

/// Where `MUSE_REVISION`, `/-R\d+(?:\.\d+)?$/`, matches.
fn muse_revision(version: &str) -> Option<usize> {
    let start = version.rfind("-R")?;
    let mut parts = version[start + 2..].split('.');
    let number = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    (number(parts.next()?) && parts.next().is_none_or(number) && parts.next().is_none())
        .then_some(start)
}

fn comparable_muse_version(version: &str) -> String {
    let replaced = match muse_revision(version) {
        Some(start) => {
            let revision = &version[start + 2..];
            let (major, minor) = revision.split_once('.').unwrap_or((revision, ""));
            format!("{}-release.{major}.{minor}", &version[..start])
        }
        None => version.to_string(),
    };
    if replaced.ends_with('.') {
        format!("{replaced}0")
    } else {
        replaced
    }
}

pub fn compare_muse_versions(current: &str, latest: &str) -> i64 {
    let (current_revision, latest_revision) = (muse_revision(current), muse_revision(latest));
    let ordering = if current_revision.is_some() == latest_revision.is_some() {
        ortres_shared::semver::compare_semver_versions(
            &comparable_muse_version(current),
            &comparable_muse_version(latest),
        )
    } else {
        ortres_shared::semver::compare_semver_versions(
            &current[..current_revision.unwrap_or(current.len())],
            &latest[..latest_revision.unwrap_or(latest.len())],
        )
    };
    ordering as i64
}

fn with_muse_comparison(mut resolved: ResolvedMaintenance) -> ResolvedMaintenance {
    resolved.capabilities.compare_versions = Some(Box::new(compare_muse_versions));
    resolved
}

/// Mise upgrades a binary it installed. Otherwise only the official launcher owns
/// an update channel; a standalone binary cannot update itself.
pub struct MuseMaintenance;

pub const MUSE_MAINTENANCE: MuseMaintenance = MuseMaintenance;

impl ProviderMaintenanceCapabilitiesResolver for MuseMaintenance {
    fn resolve<'a>(
        &'a self,
        services: &'a Services,
        context: Option<ProviderMaintenanceResolutionContext>,
    ) -> Pin<Box<dyn Future<Output = ResolvedMaintenance> + Send + 'a>> {
        Box::pin(resolve_muse_maintenance(services, context))
    }
}

async fn resolve_muse_maintenance(
    services: &Services,
    context: Option<ProviderMaintenanceResolutionContext>,
) -> ResolvedMaintenance {
    let manual = || {
        with_muse_comparison(ResolvedMaintenance::from_basic(
            make_manual_only_provider_maintenance_capabilities(ManualOnlyInput {
                provider: DRIVER.to_string(),
                package_name: None,
                install_path: None,
                has_lookup: false,
                manual_command: None,
            }),
        ))
    };
    let Some(context) = context.filter(|context| context.platform != "win32") else {
        return manual();
    };
    let owner = MaintenanceOwner {
        provider: DRIVER,
        package_name: None,
    };
    let tool = MiseProviderTool {
        tool: "muse".to_string(),
        upgrade: None,
    };
    if let Some(mise) =
        resolve_mise_provider_maintenance(services, &owner, Some(&tool), &context).await
    {
        return with_muse_comparison(mise);
    }
    let path = &context.real_command_path;
    let is_launcher = services
        .file_size(path)
        .is_some_and(|size| size <= 128 * 1_024)
        && services.read_file_string(path).is_some_and(|source| {
            source.contains("muse-code/launcher-") && source.contains("MUSE_SYNC_UPDATE")
        });
    if !is_launcher {
        return manual();
    }
    // The launcher has no `update` subcommand. Its documented launch environment
    // forces a synchronous refresh of this executable's own installation.
    let channel = context
        .env
        .get("MUSE_CHANNEL")
        .filter(|channel| !channel.is_empty());
    let update_env: Vec<(&str, &str)> = channel
        .map(|channel| ("MUSE_CHANNEL", channel.as_str()))
        .into_iter()
        .chain([
            ("MUSE_NO_AUTO_UPDATE", "0"),
            ("MUSE_SYNC_UPDATE", "1"),
            ("MUSE_UPDATE_INTERVAL_SECONDS", "0"),
        ])
        .collect();
    let command = update_env
        .iter()
        .map(|(key, value)| format!("{key}={}", shell_quote(value)))
        .chain([
            shell_quote(&context.resolved_command_path),
            "--version".to_string(),
        ])
        .collect::<Vec<_>>()
        .join(" ");
    let mut env = context.env.clone();
    env.extend(
        update_env
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string())),
    );
    with_muse_comparison(ResolvedMaintenance::from_basic(
        make_provider_maintenance_capabilities(MakeCapabilitiesInput {
            provider: DRIVER.to_string(),
            package_name: None,
            update_executable: Some(context.resolved_command_path.clone()),
            update_args: vec!["--version".to_string()],
            update_lock_key: Some(format!("muse:{}", context.real_command_path)),
            update_command: Some(command),
            platform: Some(context.platform.clone()),
            env: Some(env),
            latest_version: None,
            has_lookup: false,
        }),
    ))
}

fn shell_quote(word: &str) -> String {
    let safe = !word.is_empty()
        && word
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_./:@=-".contains(&byte));
    if safe {
        word.to_string()
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

pub async fn latest_muse_version(
    latest_versions: &ProviderLatestVersions,
    client: &Arc<dyn RegistryClient>,
    environment: &HashMap<String, String>,
    fresh: bool,
) -> Option<String> {
    let channel = environment
        .get("MUSE_CHANNEL")
        .filter(|channel| !channel.is_empty())
        .map_or("muse-stable", String::as_str);
    if !MUSE_CHANNELS.contains(&channel) {
        return None;
    }
    let channel_url = format!("https://api.meta.ai/muse-code/channels/{channel}");
    let key = format!("muse:{channel_url}");
    let client = client.clone();
    let lookup = move || {
        let (client, channel_url) = (client.clone(), channel_url.clone());
        async move {
            let answer =
                tokio::time::timeout(client.deadline(), client.get(channel_url, "*/*")).await;
            let version = match answer {
                Ok(Ok((status, body))) if (200..300).contains(&status) => {
                    decode_channel_manifest(&body).and_then(|version| parse_muse_version(&version))
                }
                _ => None,
            };
            Ok::<_, std::convert::Infallible>(version)
        }
    };
    latest_versions
        .cached(&key, lookup, fresh)
        .await
        .unwrap_or_else(|never| match never {})
}

pub async fn enrich_muse_snapshot(
    latest_versions: &ProviderLatestVersions,
    client: &Arc<dyn RegistryClient>,
    now_iso: impl Fn() -> String,
    snapshot: ServerProvider,
    mut maintenance_capabilities: ResolvedMaintenance,
    enable_provider_update_checks: bool,
    environment: &HashMap<String, String>,
) -> ServerProvider {
    // Mise names the version it would install, so its answer alone counts.
    if maintenance_capabilities.lookup_latest_version.is_none() {
        let wanted = enable_provider_update_checks
            && snapshot.enabled
            && snapshot.installed
            && snapshot
                .version
                .as_ref()
                .is_some_and(|version| !version.is_empty());
        let latest_version = if wanted {
            latest_muse_version(latest_versions, client, environment, false).await
        } else {
            None
        };
        maintenance_capabilities.capabilities.latest_version = Some(latest_version);
    }
    enrich_provider_snapshot_with_version_advisory(
        latest_versions,
        client,
        now_iso,
        snapshot,
        Some(&maintenance_capabilities),
        Some(enable_provider_update_checks),
    )
    .await
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use ortres_types::server::ServerProviderVersionAdvisoryStatus;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;
    use crate::provider_core::server_maintenance_resolver::is_win_get_claude_command_path::{
        BoxFuture, HostResolverServices,
    };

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

    fn snapshot() -> ServerProvider {
        serde_json::from_value(json!({
            "instanceId": "muse",
            "driver": "muse",
            "enabled": true,
            "installed": true,
            "version": "1.0.3",
            "status": "ready",
            "auth": { "status": "unknown" },
            "checkedAt": "2026-09-10T00:00:00.000Z",
            "models": [],
            "skills": [],
            "slashCommands": [],
        }))
        .unwrap()
    }

    #[test]
    fn compares_numeric_native_release_revisions_and_preserves_the_cli_release_identity() {
        assert_eq!(
            parse_muse_version("Muse Code 1.1.1 (1.1.1-R2514.1)").as_deref(),
            Some("1.1.1-R2514.1")
        );
        assert!(compare_muse_versions("1.1.1-R9.1", "1.1.1-R10.1") < 0);
        assert!(compare_muse_versions("1.1.1-R2514.1", "1.1.1-R2514.2") < 0);
        assert!(compare_muse_versions("1.2.0-R1.1", "1.1.1-R2514.2") > 0);
        assert_eq!(compare_muse_versions("1.4.3", "1.4.3-R5018.1"), 0);
        assert!(compare_muse_versions("1.4.2", "1.4.3-R5018.1") < 0);
    }

    #[tokio::test]
    async fn tolerates_invalid_release_manifests_and_unavailable_channels() {
        for response in [
            Serving(200, r#"{"version":12}"#),
            Serving(200, r#"{"version":"1.1.1"}"#),
            Serving(503, "unavailable"),
        ] {
            let services: Services = HostResolverServices::live();
            let capabilities = MUSE_MAINTENANCE.resolve(&services, None).await;
            let client: Arc<dyn RegistryClient> = Arc::new(response);
            let result = enrich_muse_snapshot(
                &ProviderLatestVersions::new(),
                &client,
                || "2026-09-10T00:00:00.000Z".to_string(),
                snapshot(),
                capabilities,
                true,
                &HashMap::new(),
            )
            .await;
            let value = serde_json::to_value(&result).unwrap();
            assert_eq!(value["status"], "ready");
            assert!(matches!(
                result.version_advisory.expect("advisory").status,
                ServerProviderVersionAdvisoryStatus::Unknown
            ));
        }
    }

    #[tokio::test]
    async fn updates_only_a_recognized_launcher_at_the_resolved_instance_path() {
        let directory = tempfile::Builder::new()
            .prefix("muse-maintenance-")
            .tempdir()
            .unwrap();
        let binary_path = format!("{}/custom muse", directory.path().display());
        let context = ProviderMaintenanceResolutionContext {
            binary_path: binary_path.clone(),
            resolved_command_path: binary_path.clone(),
            real_command_path: binary_path.clone(),
            platform: "linux".to_string(),
            env: HashMap::from([("MUSE_CHANNEL".to_string(), "muse-canary".to_string())]),
        };
        let services: Services = HostResolverServices::live();
        std::fs::write(
            &binary_path,
            "#!/bin/bash\n# muse-code/launcher-2\n# MUSE_SYNC_UPDATE\n",
        )
        .unwrap();
        let result = MUSE_MAINTENANCE
            .resolve(&services, Some(context.clone()))
            .await;
        let update = result.capabilities.update.expect("update");
        assert_eq!(update.executable, binary_path);
        assert_eq!(update.args, ["--version"]);
        assert_eq!(update.lock_key, format!("muse:{binary_path}"));
        let env = update.env.expect("env");
        for (key, value) in [
            ("MUSE_CHANNEL", "muse-canary"),
            ("MUSE_NO_AUTO_UPDATE", "0"),
            ("MUSE_SYNC_UPDATE", "1"),
            ("MUSE_UPDATE_INTERVAL_SECONDS", "0"),
        ] {
            assert_eq!(env.get(key).map(String::as_str), Some(value));
        }
        assert_eq!(
            update.command,
            format!(
                "MUSE_CHANNEL=muse-canary MUSE_NO_AUTO_UPDATE=0 MUSE_SYNC_UPDATE=1 MUSE_UPDATE_INTERVAL_SECONDS=0 '{binary_path}' --version"
            )
        );
        let compare = result
            .capabilities
            .compare_versions
            .expect("compareVersions");
        assert_eq!(compare("1.4.3", "1.4.3-R5018.1"), 0);
        assert!(compare("1.1.1-R9.1", "1.1.1-R10.1") < 0);
        std::fs::write(&binary_path, "standalone binary").unwrap();
        let standalone = MUSE_MAINTENANCE.resolve(&services, Some(context)).await;
        assert!(standalone.capabilities.update.is_none());
        let unresolved = MUSE_MAINTENANCE.resolve(&services, None).await;
        assert!(unresolved.capabilities.update.is_none());
    }
}
