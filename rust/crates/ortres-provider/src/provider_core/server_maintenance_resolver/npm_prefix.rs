#![allow(dead_code)]
//! Port of `packages/provider-core/src/server/maintenanceResolver.ts` lines 874–1387
//! (`resolvePackageManagedProviderMaintenance` and part 4).

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::Value;
use sha2::{Digest, Sha256};

use super::is_win_get_claude_command_path::{
    CHOCOLATEY_CLAUDE_PACKAGE_ID, HomebrewKind, HomebrewOwnership, LookupFactory,
    ResolvedMaintenance, Services, add_npm_provider_package_name,
    homebrew_ownership_from_command_path, is_chocolatey_claude_command_path,
    is_pnpm_global_command_path, merged_host_environment, npm_global_prefix_from_command_path,
    parse_chocolatey_latest_version, parse_homebrew_latest_version, path_basename, path_dirname,
    path_join, resolve_npm_global_latest_version, resolve_pnpm_global_latest_version, run_probe,
};
use super::make_cached_provider_maintenance_resolution::installer_latest_version_key;
use super::parse_npm_pack_version::{
    MaintenanceOwner, follow_vite_plus_system_first_shim, resolve_bun_global_latest_version,
    resolve_mise_provider_maintenance, resolve_vite_plus_installable_latest_version,
};
use super::{
    MakeCapabilitiesInput, ManualOnlyInput, PackageManagedProviderMaintenanceDefinition,
    ProviderMaintenanceResolutionContext, WRAPPER_SCRIPT_MAX_BYTES, is_bun_global_command_path,
    is_nix_store_command_path, is_vite_plus_global_command_path, is_winget_claude_command_path,
    is_yarn_global_command_path, make_manual_only_provider_maintenance_capabilities,
    make_provider_maintenance_capabilities, non_empty_string, normalize_command_path,
    read_command_lookup_env,
};
use ortres_shared::js_text::{is_js_space, js_trim};

type CommandPathCheck = dyn Fn(&str) -> bool + Send + Sync;
type NativeUpdateEnv =
    dyn Fn(&ProviderMaintenanceResolutionContext) -> HashMap<String, String> + Send + Sync;

/// The function-valued members of `nativeUpdate`, which part 1's definition cannot hold.
#[derive(Default, Clone)]
pub struct NativeUpdateHooks {
    pub is_command_path: Option<Arc<CommandPathCheck>>,
    pub env: Option<Arc<NativeUpdateEnv>>,
}

#[allow(clippy::too_many_arguments)]
fn capabilities(
    provider: &str,
    package_name: &str,
    executable: &str,
    args: Vec<String>,
    lock_key: String,
    platform: Option<String>,
    env: Option<HashMap<String, String>>,
    latest_version: Option<Option<String>>,
) -> ResolvedMaintenance {
    ResolvedMaintenance::from_basic(make_provider_maintenance_capabilities(
        MakeCapabilitiesInput {
            provider: provider.to_string(),
            package_name: Some(package_name.to_string()),
            update_executable: Some(executable.to_string()),
            update_args: args,
            update_lock_key: Some(lock_key),
            update_command: None,
            platform,
            env,
            latest_version,
            has_lookup: false,
        },
    ))
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_string()).collect()
}

fn manual_only(
    provider: &str,
    package_name: Option<&str>,
    install_path: Option<&str>,
    manual_command: Option<String>,
) -> ResolvedMaintenance {
    ResolvedMaintenance::from_basic(make_manual_only_provider_maintenance_capabilities(
        ManualOnlyInput {
            provider: provider.to_string(),
            package_name: package_name.map(str::to_string),
            install_path: install_path
                .filter(|path| !path.is_empty())
                .map(str::to_string),
            has_lookup: false,
            manual_command,
        },
    ))
}

pub async fn resolve_package_managed_provider_maintenance(
    services: &Services,
    definition: &PackageManagedProviderMaintenanceDefinition,
    hooks: &NativeUpdateHooks,
    configured_context: Option<&ProviderMaintenanceResolutionContext>,
) -> ResolvedMaintenance {
    let provider = definition.provider.as_str();
    let package_name = definition.npm_package_name.as_str();
    let Some(configured_context) = configured_context else {
        return manual_only(provider, Some(package_name), None, None);
    };
    let context = follow_vite_plus_system_first_shim(services, configured_context);
    let manual = || {
        manual_only(
            provider,
            Some(package_name),
            Some(&context.real_command_path),
            None,
        )
    };
    let command_paths = [
        context.resolved_command_path.as_str(),
        context.real_command_path.as_str(),
    ];
    // WinGet-managed claude update exits 0 without updating; T3 does not run winget upgrade.
    if provider == "claudeAgent"
        && context.platform == "win32"
        && command_paths
            .iter()
            .any(|path| is_winget_claude_command_path(path))
    {
        return manual();
    }
    // Chocolatey's package directory is writable only by administrators, so an
    // unelevated server cannot run `choco upgrade`; `claude update` through the
    // shim installs a native copy elsewhere and leaves the shim's version alone.
    if provider == "claudeAgent"
        && context.platform == "win32"
        && command_paths
            .iter()
            .any(|path| is_chocolatey_claude_command_path(path, &context.env))
    {
        let mut resolved = manual_only(
            provider,
            Some(package_name),
            Some(&context.real_command_path),
            Some("choco upgrade claude-code".to_string()),
        );
        resolved.capabilities.latest_version = Some(None);
        let services = services.clone();
        let env = context.env.clone();
        let lookup: LookupFactory = Arc::new(move || {
            let (services, env) = (services.clone(), env.clone());
            Box::pin(async move {
                let output = run_probe(
                    &services,
                    "choco",
                    &[
                        "search",
                        CHOCOLATEY_CLAUDE_PACKAGE_ID,
                        "--exact",
                        "--limit-output",
                    ],
                    &env,
                    &[0],
                )
                .await?;
                parse_chocolatey_latest_version(&output, CHOCOLATEY_CLAUDE_PACKAGE_ID)
            })
        });
        resolved.lookup_latest_version = Some(lookup);
        return resolved;
    }

    let owner = MaintenanceOwner {
        provider,
        package_name: Some(package_name),
    };
    if let Some(mise) =
        resolve_mise_provider_maintenance(services, &owner, definition.mise.as_ref(), &context)
            .await
    {
        return mise;
    }
    // After mise: a shim of a Nix-installed mise resolves into the store, yet its installs are writable.
    if command_paths
        .iter()
        .any(|path| is_nix_store_command_path(path))
    {
        return manual();
    }
    if let Some(mac_ports_name) = resolve_mac_ports_owner(services, &context).await {
        return manual_only(
            provider,
            Some(package_name),
            Some(&context.real_command_path),
            (!mac_ports_name.is_empty()).then(|| format!("sudo port upgrade {mac_ports_name}")),
        );
    }

    let native = || match &definition.native_update {
        Some(native_update) => capabilities(
            provider,
            package_name,
            &context.resolved_command_path,
            native_update.args.clone(),
            format!("{provider}-native"),
            Some(context.platform.clone()),
            hooks.env.as_ref().map(|env| env(&context)),
            None,
        ),
        None => manual(),
    };
    // A native-looking launcher can still delegate to an npm-owned install.
    if definition.native_update.is_some()
        && hooks
            .is_command_path
            .as_ref()
            .is_some_and(|is_command_path| command_paths.iter().any(|path| is_command_path(path)))
        && npm_global_prefix_from_command_path(&context.real_command_path, package_name).is_none()
    {
        return native();
    }
    // A `node_modules` path not proven below belongs to another package or a
    // project, so the provider's own updater could act on the wrong install.
    let use_manual_fallback = definition
        .native_update
        .as_ref()
        .is_some_and(|native_update| native_update.requires_command_path == Some(true))
        || command_paths
            .iter()
            .any(|path| normalize_command_path(path).contains("/node_modules/"));
    let fallback = || {
        if use_manual_fallback {
            manual()
        } else {
            native()
        }
    };
    let latest_spec = format!("{package_name}@latest");
    if command_paths
        .iter()
        .any(|path| is_vite_plus_global_command_path(path))
    {
        let mut resolved = capabilities(
            provider,
            package_name,
            "vp",
            strings(&["i", "-g", package_name]),
            "vite-plus-global".to_string(),
            None,
            Some(context.env.clone()),
            None,
        );
        resolved.capabilities.latest_version_cache_key = Some(
            [
                "vite-plus-global",
                package_name,
                environment_cache_key(&context.env).as_str(),
            ]
            .join("\0"),
        );
        let services = services.clone();
        let name = package_name.to_string();
        let env = context.env.clone();
        let platform = context.platform.clone();
        resolved.lookup_latest_version = Some(Arc::new(move || {
            Box::pin(resolve_vite_plus_installable_latest_version(
                services.clone(),
                name.clone(),
                env.clone(),
                platform.clone(),
            ))
        }));
        return resolved;
    }
    if command_paths
        .iter()
        .any(|path| is_bun_global_command_path(path))
    {
        let mut resolved = capabilities(
            provider,
            package_name,
            "bun",
            strings(&["i", "-g", &latest_spec]),
            "bun-global".to_string(),
            None,
            Some(context.env.clone()),
            None,
        );
        let services = services.clone();
        let name = package_name.to_string();
        let env = context.env.clone();
        resolved.lookup_latest_version = Some(Arc::new(move || {
            Box::pin(resolve_bun_global_latest_version(
                services.clone(),
                name.clone(),
                env.clone(),
            ))
        }));
        return resolved;
    }
    if command_paths
        .iter()
        .any(|path| is_pnpm_global_command_path(path))
    {
        // pnpm 10 skips unapproved scripts; the approval flag requires 10.4+.
        let pnpm_version = run_probe(services, "pnpm", &["--version"], &context.env, &[0]).await;
        let mut args = strings(&["add", "-g"]);
        if pnpm_version.is_some_and(|version| {
            ortres_shared::semver::satisfies_semver_range(&version, ">=10.4.0")
        }) {
            args.push(format!("--allow-build={package_name}"));
        }
        args.push(latest_spec);
        let mut resolved = capabilities(
            provider,
            package_name,
            "pnpm",
            args,
            "pnpm-global".to_string(),
            None,
            Some(context.env.clone()),
            None,
        );
        let services = services.clone();
        let name = package_name.to_string();
        let env = context.env.clone();
        resolved.lookup_latest_version = Some(Arc::new(move || {
            Box::pin(resolve_pnpm_global_latest_version(
                services.clone(),
                name.clone(),
                env.clone(),
            ))
        }));
        return resolved;
    }

    if command_paths
        .iter()
        .any(|path| is_yarn_global_command_path(path))
    {
        return capabilities(
            provider,
            package_name,
            "yarn",
            strings(&["global", "add", &latest_spec]),
            "yarn-global".to_string(),
            None,
            Some(context.env.clone()),
            None,
        );
    }
    if is_volta_package_install(services, &context, package_name) {
        return capabilities(
            provider,
            package_name,
            "volta",
            strings(&["install", &latest_spec]),
            "volta".to_string(),
            None,
            Some(context.env.clone()),
            None,
        );
    }

    // npm proof outranks a containing Homebrew keg; Homebrew Node globals still belong to npm.
    if let Some(npm_prefix) = resolve_npm_global_prefix(services, &context, package_name) {
        add_npm_provider_package_name(package_name);
        // npm 12 requires script approval to install native binaries; older npm only warns about the flag.
        // Inside min-release-age `@latest` installs an older release than the
        // registry's tag, so only npm's own answer is worth advertising.
        let mut resolved = capabilities(
            provider,
            package_name,
            "npm",
            strings(&[
                "install",
                "-g",
                "--prefix",
                &npm_prefix,
                &format!("--allow-scripts={package_name}"),
                &latest_spec,
            ]),
            format!("npm-global:{}", normalize_command_path(&npm_prefix)),
            None,
            Some(context.env.clone()),
            Some(None),
        );
        resolved.capabilities.latest_version_cache_key = Some(
            [
                "npm-global",
                normalize_command_path(&npm_prefix).as_str(),
                package_name,
                environment_cache_key(&context.env).as_str(),
            ]
            .join("\0"),
        );
        let services = services.clone();
        let name = package_name.to_string();
        let env = context.env.clone();
        resolved.lookup_latest_version = Some(Arc::new(move || {
            Box::pin(resolve_npm_global_latest_version(
                services.clone(),
                name.clone(),
                npm_prefix.clone(),
                env.clone(),
            ))
        }));
        return resolved;
    }

    if let Some(homebrew) = homebrew_ownership_from_command_path(&context.real_command_path)
        && let Some(resolved) =
            resolve_homebrew_provider_maintenance(services, &owner, &homebrew, &context).await
    {
        return resolved;
    }

    fallback()
}

/// `brew upgrade` capabilities once the keg's prefix is confirmed by a `brew`
/// that reports it as its own. Version checks defer `brew info` until needed.
/// Null when no `brew` is found or it owns another prefix.
pub(super) async fn resolve_homebrew_provider_maintenance(
    services: &Services,
    input: &MaintenanceOwner<'_>,
    homebrew: &HomebrewOwnership,
    context: &ProviderMaintenanceResolutionContext,
) -> Option<ResolvedMaintenance> {
    // GUI servers may lack Homebrew on PATH; use the keg brew with the same prefix check.
    let keg_brew_path = path_join(&homebrew.prefix, &["bin", "brew"]);
    let brew_path = if services.exists(&keg_brew_path) {
        keg_brew_path
    } else {
        services.resolve_command_path("brew", &context.env)?
    };
    let output = run_probe(services, &brew_path, &["--prefix"], &context.env, &[0]).await;
    let brew_prefix = non_empty_string(output.as_deref())?;
    let real_brew_prefix = services.real_path(&brew_prefix).unwrap_or(brew_prefix);
    if normalize_command_path(&real_brew_prefix) != normalize_command_path(&homebrew.prefix) {
        return None;
    }
    let args = match homebrew.kind {
        HomebrewKind::Cask => strings(&["upgrade", "--cask", &homebrew.name]),
        HomebrewKind::Formula => strings(&["upgrade", &homebrew.name]),
    };
    let mut resolved = ResolvedMaintenance::from_basic(make_provider_maintenance_capabilities(
        MakeCapabilitiesInput {
            provider: input.provider.to_string(),
            package_name: input.package_name.map(str::to_string),
            update_executable: Some(brew_path.clone()),
            update_command: Some(format!("brew {}", args.join(" "))),
            update_args: args,
            update_lock_key: Some("homebrew".to_string()),
            platform: None,
            env: None,
            // Brew's release can lag npm; only its own channel can say what upgrade installs.
            latest_version: Some(None),
            has_lookup: false,
        },
    ));
    let services = services.clone();
    let env = context.env.clone();
    let homebrew = homebrew.clone();
    resolved.lookup_latest_version = Some(Arc::new(move || {
        let (services, brew_path, env, homebrew) = (
            services.clone(),
            brew_path.clone(),
            env.clone(),
            homebrew.clone(),
        );
        Box::pin(async move {
            let info = run_probe(
                &services,
                &brew_path,
                &["info", "--json=v2", &homebrew.name],
                &env,
                &[0],
            )
            .await?;
            parse_homebrew_latest_version(&info, &homebrew)
        })
    }));
    Some(resolved)
}

/// The command's text when it is small enough to be a wrapper script, else "".
fn read_wrapper_script(services: &Services, command_path: &str) -> String {
    match services.file_size(command_path) {
        Some(size) if size <= WRAPPER_SCRIPT_MAX_BYTES as u64 => {
            services.read_file_string(command_path).unwrap_or_default()
        }
        _ => String::new(),
    }
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

pub(super) fn is_mise_wrapper_script(
    services: &Services,
    context: &ProviderMaintenanceResolutionContext,
) -> bool {
    let script = read_wrapper_script(services, &context.real_command_path);
    // /\bmise\s+(?:x|exec)\b/
    script.starts_with("#!")
        && script.match_indices("mise").any(|(index, found)| {
            let after = &script[index + found.len()..];
            let rest = after.trim_start_matches(is_js_space);
            !script[..index].chars().next_back().is_some_and(is_word)
                && rest.len() < after.len()
                && ["x", "exec"].iter().any(|word| {
                    rest.strip_prefix(word)
                        .is_some_and(|tail| !tail.chars().next().is_some_and(is_word))
                })
        })
}

/// The port that installed the launcher or its target, "" when MacPorts owns it under an
/// unusable name or its registry cannot be read, or null when it does not. MacPorts prefixes
/// are root-owned and its Claude port disables `claude update`, so neither npm nor the native
/// updater can upgrade these installs.
pub async fn resolve_mac_ports_owner(
    services: &Services,
    context: &ProviderMaintenanceResolutionContext,
) -> Option<String> {
    if context.platform == "win32" {
        return None;
    }
    let mut command_paths = vec![context.resolved_command_path.as_str()];
    if context.real_command_path != context.resolved_command_path {
        command_paths.push(&context.real_command_path);
    }
    // A MacPorts prefix holds `bin/port`, so every prefix containing a command path is an ancestor.
    let mut port_paths: Vec<String> = Vec::new();
    for command_path in &command_paths {
        let mut dir = path_dirname(command_path);
        loop {
            let port_path = path_join(&dir, &["bin", "port"]);
            if !port_paths.contains(&port_path) {
                port_paths.push(port_path);
            }
            let parent = path_dirname(&dir);
            if parent == dir {
                break;
            }
            dir = parent;
        }
    }
    for port_path in port_paths {
        if !services.exists(&port_path) {
            continue;
        }
        let prefix = format!(
            "{}/",
            normalize_command_path(&path_dirname(&path_dirname(&port_path)))
        );
        let owned: Vec<&str> = command_paths
            .iter()
            .copied()
            .filter(|path| normalize_command_path(path).starts_with(&prefix))
            .collect();
        if owned.is_empty() {
            continue;
        }
        let mut args = vec!["provides"];
        args.extend(&owned);
        // A failed registry lookup is no proof that the files are free to update.
        let Some(output) = run_probe(services, &port_path, &args, &context.env, &[0]).await else {
            return Some(String::new());
        };
        if let Some(name) = mac_ports_provider(&output) {
            let usable = name
                .chars()
                .all(|c| is_word(c) || matches!(c, '.' | '+' | '-'));
            return Some(if usable { name } else { String::new() });
        }
    }
    None
}

/// `/\bis provided by: (\S+)/`.
fn mac_ports_provider(output: &str) -> Option<String> {
    const MARKER: &str = "is provided by: ";
    output.match_indices(MARKER).find_map(|(index, _)| {
        if output[..index].chars().next_back().is_some_and(is_word) {
            return None;
        }
        let name: String = output[index + MARKER.len()..]
            .chars()
            .take_while(|c| !is_js_space(*c))
            .collect();
        (!name.is_empty()).then_some(name)
    })
}

// Volta bin entries only identify its shim; the package image proves ownership.
// POSIX links point at `volta-shim`; Windows Volta 2 writes `volta run %~n0 %*` scripts.
fn is_volta_package_install(
    services: &Services,
    context: &ProviderMaintenanceResolutionContext,
    package_name: &str,
) -> bool {
    let volta_home = path_dirname(&path_dirname(&context.resolved_command_path));
    let mut parts = vec!["tools", "image", "packages"];
    parts.extend(package_name.split('/'));
    if !services.exists(&path_join(&volta_home, &parts)) {
        return false;
    }
    let base = path_basename(&normalize_command_path(&context.real_command_path));
    if base == "volta-shim" || base == "volta-shim.exe" {
        return true;
    }
    let script = read_wrapper_script(services, &context.real_command_path).replace("\r\n", "\n");
    let script = script.strip_suffix('\n').unwrap_or(&script);
    script == "@echo off\nvolta run %~n0 %*"
        || script == "#!/bin/bash\nvolta run \"$(basename $0)\" \"$@\""
}

fn resolve_npm_global_prefix(
    services: &Services,
    context: &ProviderMaintenanceResolutionContext,
    package_name: &str,
) -> Option<String> {
    let from_real_path =
        npm_global_prefix_from_command_path(&context.real_command_path, package_name);
    if from_real_path.is_some() {
        return from_real_path;
    }
    if services.host_platform() != "win32" {
        return None;
    }
    let shim_dir = path_dirname(&context.resolved_command_path);
    let mut parts = vec!["node_modules"];
    parts.extend(package_name.split('/'));
    parts.push("package.json");
    // Windows npm shims sit beside node_modules; POSIX project checkouts can mimic this layout.
    services
        .exists(&path_join(&shim_dir, &parts))
        .then_some(shim_dir)
}

/// `ProviderMaintenanceCapabilitiesResolver`.
pub trait ProviderMaintenanceCapabilitiesResolver: Send + Sync {
    fn resolve<'a>(
        &'a self,
        services: &'a Services,
        context: Option<ProviderMaintenanceResolutionContext>,
    ) -> std::pin::Pin<Box<dyn Future<Output = ResolvedMaintenance> + Send + 'a>>;
}

pub struct PackageManagedProviderMaintenanceResolver {
    definition: PackageManagedProviderMaintenanceDefinition,
    hooks: NativeUpdateHooks,
}

impl ProviderMaintenanceCapabilitiesResolver for PackageManagedProviderMaintenanceResolver {
    fn resolve<'a>(
        &'a self,
        services: &'a Services,
        context: Option<ProviderMaintenanceResolutionContext>,
    ) -> std::pin::Pin<Box<dyn Future<Output = ResolvedMaintenance> + Send + 'a>> {
        Box::pin(async move {
            resolve_package_managed_provider_maintenance(
                services,
                &self.definition,
                &self.hooks,
                context.as_ref(),
            )
            .await
        })
    }
}

pub fn make_package_managed_provider_maintenance_resolver(
    definition: PackageManagedProviderMaintenanceDefinition,
    hooks: NativeUpdateHooks,
) -> PackageManagedProviderMaintenanceResolver {
    add_npm_provider_package_name(&definition.npm_package_name);
    PackageManagedProviderMaintenanceResolver { definition, hooks }
}

pub(super) fn make_manual_provider_maintenance_capabilities(provider: &str) -> ResolvedMaintenance {
    manual_only(provider, None, None, None)
}

/// `decodeNpmViewVersion`: a string or a one-string tuple.
fn decode_npm_view_version(json: &str) -> Option<String> {
    match serde_json::from_str(json).ok()? {
        Value::String(version) => Some(version),
        Value::Array(values) => match values.as_slice() {
            [Value::String(version)] => Some(version.clone()),
            _ => None,
        },
        _ => None,
    }
}

pub(super) fn environment_cache_key(env: &HashMap<String, String>) -> String {
    let mut entries: Vec<(&String, &String)> = env.iter().collect();
    entries.sort_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
    let json = serde_json::to_string(&entries).unwrap_or_default();
    Sha256::digest(json.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

async fn with_configured_npm_version_lookup(
    services: &Services,
    mut resolved: ResolvedMaintenance,
) -> ResolvedMaintenance {
    let Some(package_name) = resolved
        .capabilities
        .package_name
        .clone()
        .filter(|name| !name.is_empty())
    else {
        return resolved;
    };
    if resolved.capabilities.latest_version.is_some() {
        return resolved;
    }
    let update_env = resolved
        .capabilities
        .update
        .as_ref()
        .and_then(|update| update.env.clone())
        .unwrap_or_default();
    let env = merged_host_environment(services, &update_env);
    let Some(npm_path) = services.resolve_command_path("npm", &env) else {
        return resolved;
    };
    let cache_key = [
        "configured-npm",
        npm_path.as_str(),
        package_name.as_str(),
        environment_cache_key(&env).as_str(),
        installer_latest_version_key(&resolved)
            .unwrap_or_default()
            .as_str(),
    ]
    .join("\0");
    let installer = resolved.lookup_latest_version.take();
    let services = services.clone();
    let lookup: LookupFactory = Arc::new(move || {
        let installer = installer.clone();
        let (services, npm_path, package_name, env) = (
            services.clone(),
            npm_path.clone(),
            package_name.clone(),
            env.clone(),
        );
        Box::pin(async move {
            if let Some(installer) = installer
                && let Some(version) = installer().await
            {
                return Some(version);
            }
            let spec = format!("{package_name}@latest");
            let stdout = run_probe(
                &services,
                &npm_path,
                &["view", "--global", "--json", &spec, "version"],
                &env,
                &[0],
            )
            .await;
            let value = stdout
                .filter(|stdout| !stdout.is_empty())
                .and_then(|stdout| decode_npm_view_version(js_trim(&stdout)));
            let version = non_empty_string(value.as_deref());
            if version.is_none() {
                eprintln!("Configured npm version lookup failed packageName={package_name}");
            }
            version
        })
    });
    // npm owns registry, scoped auth and proxy configuration; failure must not retry public npm.
    resolved.capabilities.latest_version = Some(None);
    resolved.capabilities.latest_version_cache_key = Some(cache_key);
    resolved.lookup_latest_version = Some(lookup);
    resolved
}

pub async fn resolve_provider_maintenance_capabilities_effect(
    services: &Services,
    resolver: &dyn ProviderMaintenanceCapabilitiesResolver,
    binary_path: Option<&str>,
    env: Option<HashMap<String, String>>,
) -> ResolvedMaintenance {
    let context = non_empty_string(binary_path).and_then(|binary_path| {
        let env = env.unwrap_or_else(|| read_command_lookup_env(&services.host_environment()));
        let resolved_command_path = services.resolve_command_path(&binary_path, &env)?;
        let real_command_path = services
            .real_path(&resolved_command_path)
            .filter(|path| !path.is_empty())?;
        Some(ProviderMaintenanceResolutionContext {
            binary_path,
            resolved_command_path,
            real_command_path,
            env,
            platform: services.host_platform(),
        })
    });
    let resolved = resolver.resolve(services, context).await;
    with_configured_npm_version_lookup(services, resolved).await
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::super::NativeUpdate;
    use super::super::is_win_get_claude_command_path::testing::FakeServices;
    use super::*;

    fn definition(
        provider: &str,
        package: &str,
        native: bool,
    ) -> PackageManagedProviderMaintenanceDefinition {
        PackageManagedProviderMaintenanceDefinition {
            provider: provider.into(),
            npm_package_name: package.into(),
            native_update: native.then(|| NativeUpdate {
                args: vec!["update".into()],
                is_command_path: None,
                requires_command_path: None,
            }),
            mise: None,
        }
    }

    fn context(path: &str, platform: &str) -> ProviderMaintenanceResolutionContext {
        ProviderMaintenanceResolutionContext {
            binary_path: "claude".into(),
            resolved_command_path: path.into(),
            real_command_path: path.into(),
            env: HashMap::new(),
            platform: platform.into(),
        }
    }

    #[tokio::test]
    async fn keeps_a_chocolatey_shaped_path_off_windows_on_the_native_updater() {
        let services: Services = Arc::new(FakeServices::new("linux"));
        let resolved = resolve_package_managed_provider_maintenance(
            &services,
            &definition("claudeAgent", "@anthropic-ai/claude-code", true),
            &NativeUpdateHooks::default(),
            Some(&context("/home/me/chocolatey/bin/claude.exe", "linux")),
        )
        .await;
        assert_eq!(
            resolved.capabilities.update.expect("update").lock_key,
            "claudeAgent-native"
        );
    }

    #[tokio::test]
    async fn compares_a_chocolatey_claude_install_against_choco_search() {
        let mut fake = FakeServices::new("win32");
        fake.on_spawn = Box::new(|_, _| ("claude-code|2.1.304\r\n".into(), 0));
        let spawned = fake.spawned.clone();
        let services: Services = Arc::new(fake);
        let resolved = resolve_package_managed_provider_maintenance(
            &services,
            &definition("claudeAgent", "@anthropic-ai/claude-code", true),
            &NativeUpdateHooks::default(),
            Some(&context(
                "C:\\ProgramData\\chocolatey\\bin\\claude.exe",
                "win32",
            )),
        )
        .await;
        assert!(resolved.capabilities.update.is_none());
        assert_eq!(
            resolved.capabilities.manual_command.as_deref(),
            Some("choco upgrade claude-code")
        );
        assert!(spawned.lock().expect("calls").is_empty());
        let lookup = resolved.lookup_latest_version.expect("lookup");
        assert_eq!(lookup().await.as_deref(), Some("2.1.304"));
        assert_eq!(
            spawned.lock().expect("calls")[0],
            [
                "choco",
                "search",
                "claude-code",
                "--exact",
                "--limit-output"
            ]
        );
    }

    #[tokio::test]
    async fn pins_npm_updates_to_the_global_prefix_that_owns_the_package() {
        let services: Services = Arc::new(FakeServices::new("linux"));
        let resolver = make_package_managed_provider_maintenance_resolver(
            definition("packageTool", "@example/package-tool", false),
            NativeUpdateHooks::default(),
        );
        let env = HashMap::from([("PATH".to_string(), "/t/bin".to_string())]);
        let mut ctx = context("/t/bin/package-tool", "linux");
        ctx.real_command_path = "/t/lib/node_modules/@example/package-tool/bin/tool.js".into();
        ctx.env = env.clone();
        let resolved = resolver.resolve(&services, Some(ctx)).await;
        let update = resolved.capabilities.update.expect("update");
        assert_eq!(
            update.command,
            "npm install -g --prefix /t --allow-scripts=@example/package-tool @example/package-tool@latest"
        );
        assert_eq!(update.lock_key, "npm-global:/t");
        assert_eq!(update.env, Some(env));
        assert_eq!(resolved.capabilities.latest_version, Some(None));
        assert!(resolved.capabilities.latest_version_cache_key.is_some());
        assert!(resolved.lookup_latest_version.is_some());
    }

    #[tokio::test]
    async fn stays_manual_only_when_the_binary_cannot_be_located() {
        let services: Services = Arc::new(FakeServices::new("linux"));
        let resolver = make_package_managed_provider_maintenance_resolver(
            definition("packageTool", "@example/package-tool", false),
            NativeUpdateHooks::default(),
        );
        let resolved = resolve_provider_maintenance_capabilities_effect(
            &services,
            &resolver,
            Some("package-tool"),
            Some(HashMap::new()),
        )
        .await;
        assert!(resolved.capabilities.update.is_none());
        assert_eq!(resolved.capabilities.install_path, None);
        assert_eq!(resolved.capabilities.latest_version, None);
        assert!(resolved.lookup_latest_version.is_none());
    }
}
