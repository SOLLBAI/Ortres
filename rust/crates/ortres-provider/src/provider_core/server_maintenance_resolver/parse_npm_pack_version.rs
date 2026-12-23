#![allow(dead_code)]
//! Port of `packages/provider-core/src/server/maintenanceResolver.ts` lines 610–873 (part 3).
//! `resolvePackageManagedProviderMaintenance` (874 onwards) is in part 4.

use std::collections::HashMap;
use std::sync::Arc;

use serde::Deserialize;
use serde_json::Value;

use super::is_win_get_claude_command_path::{
    LookupFactory, ResolvedMaintenance, Services, merged_host_environment, optional, path_basename,
    path_dirname, path_join, run_probe,
};
use super::npm_prefix::{environment_cache_key, is_mise_wrapper_script};
use super::{
    MakeCapabilitiesInput, ManualOnlyInput, MiseProviderTool, ProviderMaintenanceResolutionContext,
    is_mise_command_path, is_mise_executable_path, is_vite_plus_global_command_path,
    make_manual_only_provider_maintenance_capabilities, make_provider_maintenance_capabilities,
    non_empty_string, normalize_command_path,
};
use ortres_shared::js_text::{is_js_space, js_trim};

// npm names the tarball `${name}-${version}.tgz`, dropping a scope's `@` and its `/`.
pub(super) fn parse_npm_pack_version(stdout: &str, package_name: &str) -> Option<String> {
    let prefix = format!(
        "{}-",
        package_name
            .strip_prefix('@')
            .unwrap_or(package_name)
            .replacen('/', "-", 1)
    );
    let filename = js_trim(stdout);
    let version = filename.strip_prefix(&prefix)?;
    let version = version.strip_suffix(".tgz")?;
    (!version.is_empty() && !version.chars().any(is_js_space)).then(|| version.to_string())
}

#[derive(Deserialize)]
struct VitePlusCurrentEnv {
    node: VitePlusNode,
}

#[derive(Deserialize)]
struct VitePlusNode {
    source: String,
    bin_path: String,
    installed: bool,
}

// `vp i -g` installs through the npm beside Vite+'s managed Node, even under `vp env off`, and
// `vp env current` names that Node unless it reports a system one, which install does not use.
// Pack honours npm's min-release-age and `before`, which `npm view` ignores, and resolves
// `@latest` the way install does. `--json=false` keeps its output to the tarball name.
pub(super) async fn resolve_vite_plus_installable_latest_version(
    services: Services,
    package_name: String,
    env: HashMap<String, String>,
    platform: String,
) -> Option<String> {
    let current = run_probe(&services, "vp", &["env", "current", "--json"], &env, &[0]).await?;
    let node = serde_json::from_str::<VitePlusCurrentEnv>(&current)
        .ok()?
        .node;
    if !node.installed
        || node.source == "system PATH"
        || !std::path::Path::new(&node.bin_path).is_absolute()
    {
        return None;
    }
    let npm_path = path_join(
        &path_dirname(&node.bin_path),
        &[if platform == "win32" {
            "npm.cmd"
        } else {
            "npm"
        }],
    );
    let spec = format!("{package_name}@latest");
    let packed = run_probe(
        &services,
        &npm_path,
        &["pack", "--dry-run", "--json=false", "--global", &spec],
        &env,
        &[0],
    )
    .await?;
    parse_npm_pack_version(&packed, &package_name)
}

// `bun outdated` has no JSON output; its `Latest` column is what `@latest` installs
// under minimumReleaseAge (marked `*`). `Update` is only the global package.json range.
pub(super) fn parse_bun_outdated_latest_version(
    output: &str,
    package_name: &str,
) -> Option<String> {
    for line in output.split('\n') {
        let cells: Vec<&str> = line.split('|').map(js_trim).collect();
        if cells.len() == 6 && cells[1] == package_name {
            return non_empty_string(Some(cells[4].strip_suffix(" *").unwrap_or(cells[4])));
        }
    }
    None
}

// bun rejects an exact pin to a release inside minimumReleaseAge, so the update stays `@latest`.
pub(super) async fn resolve_bun_global_latest_version(
    services: Services,
    package_name: String,
    env: HashMap<String, String>,
) -> Option<String> {
    // Match the updater's bun and environment.
    let bun_path =
        services.resolve_command_path("bun", &merged_host_environment(&services, &env))?;
    // FORCE_COLOR=1 draws the table with box characters and splits versions with ANSI codes.
    let mut probe_env = env;
    probe_env.insert("FORCE_COLOR".to_string(), "0".to_string());
    // A missing row reads the same whether bun is current or its registry failed, so npm decides.
    let outdated = run_probe(
        &services,
        &bun_path,
        &["outdated", "-g", &package_name],
        &probe_env,
        &[0],
    )
    .await?;
    parse_bun_outdated_latest_version(&outdated, &package_name)
}

#[derive(Debug, Clone, Deserialize)]
struct MiseInstall {
    install_path: String,
    #[serde(default)]
    requested_version: Option<String>,
    #[serde(default, deserialize_with = "optional")]
    active: Option<bool>,
}

fn decode_mise_tool_installs(listing: &str) -> Option<Vec<MiseInstall>> {
    serde_json::from_str(listing).ok()
}

/// `decodeMiseInstalls`: entries in the listing's key order.
fn decode_mise_installs(listing: &str) -> Option<Vec<(String, Vec<MiseInstall>)>> {
    let value: serde_json::Map<String, Value> = serde_json::from_str(listing).ok()?;
    value
        .into_iter()
        .map(|(tool, installs)| Some((tool, serde_json::from_value(installs).ok()?)))
        .collect()
}

/// The installs `mise ls --json --installed <tool>` lists, refusing any other tool's.
fn mise_tool_installs(listing: &str, mise_tool: &str) -> Vec<MiseInstall> {
    if let Some(installs) = decode_mise_tool_installs(listing) {
        return installs;
    }
    match decode_mise_installs(listing) {
        Some(by_tool) if by_tool.iter().all(|(tool, _)| tool == mise_tool) => by_tool
            .into_iter()
            .next()
            .map(|(_, installs)| installs)
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// Removes `.exe`, `.cmd`, `.bat` or `.ps1`.
fn strip_command_extension(name: &str) -> &str {
    name.rsplit_once('.')
        .filter(|(_, extension)| {
            ["exe", "cmd", "bat", "ps1"]
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known))
        })
        .map_or(name, |(stem, _)| stem)
}

pub(crate) struct MaintenanceOwner<'a> {
    pub provider: &'a str,
    pub package_name: Option<&'a str>,
}

/// `path.startsWith(`${dir}/`)` on normalized paths.
fn is_under(path: &str, dir: &str) -> bool {
    path.starts_with(&format!(
        "{}/",
        normalize_command_path(dir).trim_end_matches('/')
    ))
}

/// Null when mise does not own the executable. Upgrades need an active `latest` install of the
/// driver's fixed mise tool, launched through a shim or the `latest` link `mise upgrade` moves;
/// a fixed version's path would keep running the pruned binary, so it stays manual-only.
pub(crate) async fn resolve_mise_provider_maintenance(
    services: &Services,
    owner: &MaintenanceOwner<'_>,
    mise: Option<&MiseProviderTool>,
    context: &ProviderMaintenanceResolutionContext,
) -> Option<ResolvedMaintenance> {
    let command_paths = [&context.resolved_command_path, &context.real_command_path];
    let is_shim = is_mise_executable_path(&context.real_command_path);
    let looks_mise = is_shim
        || command_paths
            .iter()
            .any(|command_path| is_mise_command_path(command_path, &context.env))
        || is_mise_wrapper_script(services, context);
    let manual = |install_path: &str| {
        ResolvedMaintenance::from_basic(make_manual_only_provider_maintenance_capabilities(
            ManualOnlyInput {
                provider: owner.provider.to_string(),
                package_name: owner.package_name.map(str::to_string),
                install_path: (!install_path.is_empty()).then(|| install_path.to_string()),
                has_lookup: false,
                manual_command: None,
            },
        ))
    };
    let not_owned = |install_path: &str| looks_mise.then(|| manual(install_path));
    let normalized_resolved = normalize_command_path(&context.resolved_command_path);
    let command_name =
        strip_command_extension(normalized_resolved.rsplit('/').next().unwrap_or_default());
    let Some(mise) = mise else {
        return not_owned(&context.real_command_path);
    };
    let mise_tool = mise.tool.as_str();
    // A shim runs whatever mise resolves for its own name, which must be the mapped tool's.
    if is_shim && command_name != mise_tool {
        return Some(manual(&context.real_command_path));
    }

    let real_path = |target: &str| {
        services
            .real_path(target)
            .unwrap_or_else(|| target.to_string())
    };
    let Some(mise_path) = services
        .resolve_command_path("mise", &context.env)
        .or_else(|| is_shim.then(|| context.real_command_path.clone()))
    else {
        return not_owned(&context.real_command_path);
    };
    // Asked even off mise's usual paths, since `MISE_DATA_DIR` can put installs anywhere.
    let which = run_probe(
        services,
        &mise_path,
        &["which", mise_tool],
        &context.env,
        &[0],
    )
    .await;
    let resolved_path = non_empty_string(which.as_deref()).map(|which| real_path(&which));
    // Through a shim Ortres runs whatever mise resolves; otherwise the configured binary.
    let binary_path = if is_shim {
        resolved_path.clone()
    } else {
        Some(context.real_command_path.clone())
    };
    let Some(binary_path) = binary_path.filter(|path| !path.is_empty()) else {
        return Some(manual(&context.real_command_path));
    };
    let binary = normalize_command_path(&binary_path);
    let runs_binary = resolved_path
        .as_deref()
        .is_some_and(|path| normalize_command_path(path) == binary);
    let listing = run_probe(
        services,
        &mise_path,
        &["ls", "--json", "--installed", mise_tool],
        &context.env,
        &[0],
    )
    .await;
    let Some(listing) = listing.filter(|listing| !listing.is_empty()) else {
        return if runs_binary {
            Some(manual(&binary_path))
        } else {
            not_owned(&binary_path)
        };
    };
    // An inactive or shadowed install is still mise's, even when `mise which` resolves another.
    let owning: Vec<MiseInstall> = mise_tool_installs(&listing, mise_tool)
        .into_iter()
        .filter(|install| is_under(&binary, &real_path(&install.install_path)))
        .collect();
    // `mise which` also resolves binaries from other tools, such as npm globals under mise's Node.
    if owning.is_empty() {
        return not_owned(&binary_path);
    }
    if !runs_binary {
        return Some(manual(&binary_path));
    }
    let install = owning.iter().find(|candidate| {
        candidate.active == Some(true) && candidate.requested_version.as_deref() == Some("latest")
    });
    let Some(install) = install.filter(|_| mise.upgrade != Some(false)) else {
        return Some(manual(&binary_path));
    };
    if !is_shim {
        // Keep the path's case: `realPath` needs it on case-sensitive filesystems.
        let slashed = install.install_path.replace('\\', "/");
        let trimmed = slashed.trim_end_matches('/');
        let tool_dir = match trimmed.rsplit_once('/') {
            Some((parent, name)) if !name.is_empty() => parent,
            _ => trimmed,
        };
        let latest_dirs =
            [tool_dir.to_string(), real_path(tool_dir)].map(|dir| format!("{dir}/latest"));
        if !latest_dirs
            .iter()
            .any(|dir| is_under(&normalized_resolved, dir))
        {
            return Some(manual(&binary_path));
        }
    }
    // `mise upgrade <short name>` skips a tool configured by its backend name, like `npm:<pkg>`.
    let all = run_probe(
        services,
        &mise_path,
        &["ls", "--json", "--installed"],
        &context.env,
        &[0],
    )
    .await;
    let configured_tool = all
        .as_deref()
        .and_then(decode_mise_installs)
        .and_then(|configured| {
            configured.into_iter().find(|(_, installs)| {
                installs
                    .iter()
                    .any(|candidate| candidate.install_path == install.install_path)
            })
        })
        .map_or_else(|| mise_tool.to_string(), |(tool, _)| tool);
    let args = vec!["upgrade".to_string(), configured_tool];
    let mut resolved = ResolvedMaintenance::from_basic(make_provider_maintenance_capabilities(
        MakeCapabilitiesInput {
            provider: owner.provider.to_string(),
            package_name: owner.package_name.map(str::to_string),
            update_executable: Some(mise_path.clone()),
            update_command: Some(format!("mise {}", args.join(" "))),
            update_args: args,
            update_lock_key: Some("mise".to_string()),
            platform: Some(context.platform.clone()),
            // Mise read its config from this environment, so the upgrade runs in it too.
            env: Some(context.env.clone()),
            // Settings such as `minimum_release_age` can hold mise behind the registry,
            // so only mise can say what it installs. It may go to the network, so ask lazily.
            latest_version: Some(None),
            has_lookup: false,
        },
    ));
    resolved.capabilities.latest_version_cache_key = Some(
        [
            "mise",
            mise_path.as_str(),
            mise_tool,
            environment_cache_key(&context.env).as_str(),
        ]
        .join("\0"),
    );
    let lookup: LookupFactory = {
        let services = services.clone();
        let env = context.env.clone();
        let tool = mise_tool.to_string();
        Arc::new(move || {
            let (services, mise_path, tool, env) = (
                services.clone(),
                mise_path.clone(),
                tool.clone(),
                env.clone(),
            );
            Box::pin(async move {
                let latest = run_probe(&services, &mise_path, &["latest", &tool], &env, &[0]).await;
                non_empty_string(latest.as_deref())
                    .filter(|version| !version.chars().any(is_js_space))
            })
        })
    };
    resolved.lookup_latest_version = Some(lookup);
    Some(resolved)
}

/// With `shimMode: "system_first"` (`vp env off`), a Vite+ shim runs the next same-named command on PATH.
pub(super) fn follow_vite_plus_system_first_shim(
    services: &Services,
    context: &ProviderMaintenanceResolutionContext,
) -> ProviderMaintenanceResolutionContext {
    if !is_vite_plus_global_command_path(&context.resolved_command_path) {
        return context.clone();
    }
    let shim_dir = path_dirname(&context.resolved_command_path);
    let data_dir = path_dirname(&shim_dir);
    let non_empty_env = |name: &str| context.env.get(name).filter(|value| !value.is_empty());
    // Without VP_HOME, the XDG layout keeps shims in `~/.local/share/vite-plus` and config in `$XDG_CONFIG_HOME/vite-plus`.
    let home = match non_empty_env("VP_HOME") {
        Some(_) => None,
        None => data_dir
            .replace('\\', "/")
            .strip_suffix("/.local/share/vite-plus")
            .map(str::to_string),
    };
    let mut config_dirs = Vec::new();
    if let Some(home) = home {
        let config_home = non_empty_env("XDG_CONFIG_HOME")
            .cloned()
            .unwrap_or_else(|| path_join(&home, &[".config"]));
        config_dirs.push(path_join(&config_home, &["vite-plus"]));
    }
    config_dirs.push(data_dir);
    let config = config_dirs
        .iter()
        .find_map(|dir| services.read_file_string(&path_join(dir, &["config.json"])))
        .unwrap_or_default();
    let system_first = serde_json::from_str::<Value>(&config)
        .ok()
        .is_some_and(|config| {
            config.get("shimMode").and_then(Value::as_str) == Some("system_first")
        });
    if !system_first {
        return context.clone();
    }
    let delimiter = if context.platform == "win32" {
        ";"
    } else {
        ":"
    };
    let dir_key = |dir: &str| {
        normalize_command_path(dir)
            .trim_end_matches('/')
            .to_string()
    };
    let shim_dir_key = dir_key(&shim_dir);
    let env: HashMap<String, String> = context
        .env
        .iter()
        .map(|(name, value)| {
            let value = if name.to_lowercase() == "path" && !value.is_empty() {
                value
                    .split(delimiter)
                    .filter(|entry| dir_key(entry) != shim_dir_key)
                    .collect::<Vec<_>>()
                    .join(delimiter)
            } else {
                value.clone()
            };
            (name.clone(), value)
        })
        .collect();
    let base = path_basename(&context.resolved_command_path);
    let command = strip_command_extension(&base);
    let Some(resolved_command_path) = services.resolve_command_path(command, &env) else {
        return context.clone();
    };
    let real_command_path = services
        .real_path(&resolved_command_path)
        .unwrap_or_else(|| resolved_command_path.clone());
    ProviderMaintenanceResolutionContext {
        resolved_command_path,
        real_command_path,
        env,
        ..context.clone()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn parses_npm_pack_and_bun_outdated_output() {
        assert_eq!(
            parse_npm_pack_version("example-package-tool-1.2.0.tgz\n", "@example/package-tool")
                .as_deref(),
            Some("1.2.0")
        );
        assert_eq!(
            parse_npm_pack_version("other-1.2.0.tgz", "@example/package-tool"),
            None
        );
        let table = [
            "|-------------------------------------------------------|",
            "| Package               | Current | Update | Latest   |",
            "|-----------------------|---------|--------|----------|",
            "| @example/package-tool | 1.0.0   | 1.0.0  | 1.1.0 *  |",
        ]
        .join("\n");
        assert_eq!(
            parse_bun_outdated_latest_version(&table, "@example/package-tool").as_deref(),
            Some("1.1.0")
        );
    }

    #[test]
    fn mise_listing_refuses_other_tools() {
        let own = r#"{"package-tool":[{"install_path":"/m/1"}]}"#;
        assert_eq!(mise_tool_installs(own, "package-tool").len(), 1);
        assert!(mise_tool_installs(own, "other").is_empty());
    }
}
