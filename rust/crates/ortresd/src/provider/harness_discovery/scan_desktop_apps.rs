#![allow(dead_code)]

//! Port of `apps/server/src/provider/HarnessDiscovery.ts` lines 649–826 (part 3 of 5).
//!
//! Declarations: `scanDesktopApps`, `toHarnesses`, `scanHarnesses`,
//! `isDiscoveredHarness`, `cleanText`, `sanitizeResult`, `make`, `layer`.
//! Part 1 (`mod.rs`, #2253) holds the catalogue; part 2 (`newest_extensions.rs`,
//! #2326, not on this base) holds `HarnessInstall`/`compareVersions`/scans — the
//! shapes this slice reads are carried locally below. Effects become futures
//! over injected scan dependencies; cache/semaphore use std/tokio primitives.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::{CATALOGUE, ExtensionRoot, extension_roots};

/// `HarnessInstall` (part 2 shape carried locally).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessInstall {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// `HarnessInstallKind` literals this slice writes/checks.
pub const INSTALL_KIND_CLI: &str = "cli";
pub const INSTALL_KIND_DESKTOP_APP: &str = "desktop-app";
pub const INSTALL_KIND_VSCODE_EXTENSION: &str = "vscode-extension";
pub const INSTALL_KIND_CONFIG_FOLDER: &str = "config-folder";

/// `compareVersions` (part 2, #2326 not on this base).
pub fn compare_versions(left: Option<&str>, right: Option<&str>) -> i64 {
    if left == right {
        return 0;
    }
    let Some(left) = left else {
        return -1;
    };
    let Some(right) = right else {
        return 1;
    };
    let parse = |value: &str| -> Vec<i64> {
        value
            .split(['.', '-'])
            .map(|part| match parse_js_int(part) {
                Some(number) => number,
                None => i64::MIN,
            })
            .collect()
    };
    let a = parse(left);
    let b = parse(right);
    for index in 0..a.len().max(b.len()) {
        let difference = a.get(index).copied().unwrap_or(0) - b.get(index).copied().unwrap_or(0);
        if difference != 0 {
            if a.get(index) == Some(&i64::MIN) || b.get(index) == Some(&i64::MIN) {
                return match left.cmp(right) {
                    std::cmp::Ordering::Less => -1,
                    std::cmp::Ordering::Equal => 0,
                    std::cmp::Ordering::Greater => 1,
                };
            }
            return difference;
        }
    }
    0
}

fn parse_js_int(part: &str) -> Option<i64> {
    let mut digits = String::new();
    let mut chars = part.chars().peekable();
    if matches!(chars.peek(), Some('-') | Some('+')) {
        digits.push(chars.next().expect("sign"));
    }
    let start = digits.len();
    for character in chars {
        if character.is_ascii_digit() {
            digits.push(character);
        } else {
            break;
        }
    }
    if digits.len() == start {
        return None;
    }
    digits.parse().ok()
}

pub const CACHE_TTL_MILLIS: u64 = 30_000;
pub const FRESH_SCAN_MIN_INTERVAL_MILLIS: u64 = 5_000;

/// Filesystem existence slice for `scanDesktopApps`/`scanConfigHomes`.
pub type FileExistsFn = Arc<dyn Fn(&str) -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>;

/// `desktopBinaryCandidates` (part 2, lines 619–647; #2326 not on this base).
pub fn desktop_binary_candidates(
    platform: &str,
    environment: &std::collections::HashMap<String, String>,
    join: &dyn Fn(&[&str]) -> String,
) -> Vec<(String, String, String)> {
    let mut candidates: Vec<(String, String, String)> = Vec::new();
    if platform == "win32" {
        if let Some(local_app_data) = environment
            .get("LOCALAPPDATA")
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
        {
            candidates.push((
                "opencode".to_string(),
                "OpenCode desktop".to_string(),
                join(&[
                    &local_app_data,
                    "Programs",
                    "@opencodedesktop",
                    "resources",
                    "opencode-cli.exe",
                ]),
            ));
        }
        if let Some(program_files) = environment
            .get("ProgramFiles")
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
        {
            candidates.push((
                "opencode".to_string(),
                "OpenCode desktop".to_string(),
                join(&[
                    &program_files,
                    "OpenCode",
                    "resources",
                    "opencode-cli.exe",
                ]),
            ));
        }
    }
    candidates
}

/// `addInstall` (part 2, #2326 not on this base): capped, deduped by kind+path.
pub const MAX_INSTALLS: usize = 6;

pub fn add_install(
    found: &mut HashMap<String, Vec<HarnessInstall>>,
    harness_id: &str,
    install: HarnessInstall,
) {
    let installs = found.entry(harness_id.to_string()).or_default();
    if installs.len() >= MAX_INSTALLS {
        return;
    }
    if installs
        .iter()
        .any(|existing| existing.kind == install.kind && existing.path == install.path)
    {
        return;
    }
    installs.push(install);
}

/// `scanDesktopApps` (lines 649–665).
pub async fn scan_desktop_apps(
    platform: &str,
    environment: &std::collections::HashMap<String, String>,
    join: &dyn Fn(&[&str]) -> String,
    file_exists: &FileExistsFn,
    found: &mut HashMap<String, Vec<HarnessInstall>>,
) {
    for (harness_id, host, path) in desktop_binary_candidates(platform, environment, join) {
        if !file_exists(&path).await {
            continue;
        }
        add_install(
            found,
            &harness_id,
            HarnessInstall {
                kind: INSTALL_KIND_DESKTOP_APP.to_string(),
                host: Some(host),
                path,
                version: None,
            },
        );
    }
}

/// `DiscoveredHarness` (fields this part returns).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredHarness {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vendor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp: Option<AcpLaunch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub installs: Vec<HarnessInstall>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpLaunch {
    pub command: String,
    pub args: Vec<String>,
}

/// `HarnessDiscoveryResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessDiscoveryResult {
    pub harnesses: Vec<DiscoveredHarness>,
    #[serde(rename = "scannedAt")]
    pub scanned_at: String,
    #[serde(rename = "scannedRoots")]
    pub scanned_roots: Vec<String>,
}

/// `toHarnesses` (lines 667–698).
pub fn to_harnesses(
    found: &HashMap<String, Vec<HarnessInstall>>,
    acp_launches: &HashMap<String, AcpLaunch>,
) -> Vec<DiscoveredHarness> {
    let mut harnesses: Vec<DiscoveredHarness> = Vec::new();
    for entry in CATALOGUE {
        let Some(installs) = found.get(entry.id).filter(|installs| !installs.is_empty()) else {
            continue;
        };
        let mut versions: Vec<String> = installs
            .iter()
            .filter_map(|install| install.version.clone())
            .collect();
        versions.sort_by(|left, right| {
            compare_versions(Some(right), Some(left)).cmp(&0)
        });
        let version = versions.into_iter().next();
        harnesses.push(DiscoveredHarness {
            id: entry.id.to_string(),
            name: entry.name.to_string(),
            vendor: entry.vendor.map(str::to_string),
            driver: entry.driver.map(str::to_string),
            acp: acp_launches.get(entry.id).cloned(),
            version,
            installs: installs.clone(),
        });
    }
    harnesses.sort_by(|left, right| {
        let left_has_driver = u8::from(left.driver.is_some());
        let right_has_driver = u8::from(right.driver.is_some());
        right_has_driver.cmp(&left_has_driver).then_with(|| left.name.cmp(&right.name))
    });
    harnesses
}

type ScanResultFuture =
    Pin<Box<dyn Future<Output = Result<HarnessDiscoveryResult, String>> + Send>>;

/// Injected scan dependencies for `scanHarnesses`.
pub struct ScanHarnessesDeps {
    pub home: String,
    pub platform: String,
    pub environment: std::collections::HashMap<String, String>,
    pub join: Arc<dyn Fn(&[&str]) -> String + Send + Sync>,
    pub scan_config_homes: Arc<
        dyn Fn(String, Arc<Mutex<HashMap<String, Vec<HarnessInstall>>>>) -> Pin<Box<dyn Future<Output = ()> + Send>>
            + Send
            + Sync,
    >,
    pub scan_desktop_apps_fn: Arc<
        dyn Fn(HarnessInstallMap) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync,
    >,
    pub scan_path: Arc<
        dyn Fn(Arc<Mutex<HashMap<String, Vec<HarnessInstall>>>>) -> Pin<Box<dyn Future<Output = ()> + Send>>
            + Send
            + Sync,
    >,
    pub scan_user_bins: Arc<
        dyn Fn(
                String,
                String,
                std::collections::HashMap<String, String>,
                Arc<dyn Fn(&[&str]) -> String + Send + Sync>,
                Arc<Mutex<HashMap<String, Vec<HarnessInstall>>>>,
            ) -> Pin<Box<dyn Future<Output = ()> + Send>>
            + Send
            + Sync,
    >,
    pub scan_extensions: Arc<
        dyn Fn(
                Vec<ExtensionRoot>,
                String,
                Arc<Mutex<HashMap<String, Vec<HarnessInstall>>>>,
            ) -> Pin<Box<dyn Future<Output = ()> + Send>>
            + Send
            + Sync,
    >,
    pub acp_launch: Arc<
        dyn Fn(
                String,
                Vec<String>,
            ) -> Pin<Box<dyn Future<Output = Option<AcpLaunch>> + Send>>
            + Send
            + Sync,
    >,
    pub now_iso: Arc<dyn Fn() -> String + Send + Sync>,
}

pub type HarnessInstallMap = Arc<Mutex<HashMap<String, Vec<HarnessInstall>>>>;

/// `scanHarnesses` (lines 700–738).
pub async fn scan_harnesses(deps: &ScanHarnessesDeps) -> HarnessDiscoveryResult {
    let found: HarnessInstallMap = Arc::new(Mutex::new(HashMap::new()));
    let roots = extension_roots(&deps.home, &deps.platform, &*deps.join);
    (deps.scan_config_homes)(deps.home.clone(), Arc::clone(&found)).await;
    (deps.scan_desktop_apps_fn)(Arc::clone(&found)).await;
    (deps.scan_path)(Arc::clone(&found)).await;
    (deps.scan_user_bins)(
        deps.home.clone(),
        deps.platform.clone(),
        deps.environment.clone(),
        Arc::clone(&deps.join),
        Arc::clone(&found),
    )
    .await;
    // Extensions last: a bundled binary is the most specific evidence and is not repeated.
    (deps.scan_extensions)(roots.clone(), deps.platform.clone(), Arc::clone(&found)).await;

    let mut acp_launches: HashMap<String, AcpLaunch> = HashMap::new();
    {
        let found_guard = found.lock().expect("found lock");
        for entry in CATALOGUE {
            let Some(acp_args) = entry.acp_args else {
                continue;
            };
            let Some(installs) = found_guard.get(entry.id) else {
                continue;
            };
            let executable = installs
                .iter()
                .find(|install| install.kind == INSTALL_KIND_DESKTOP_APP)
                .or_else(|| installs.iter().find(|install| install.kind == INSTALL_KIND_CLI));
            let Some(executable) = executable else {
                continue;
            };
            let launch = (deps.acp_launch)(
                executable.path.clone(),
                acp_args.iter().map(|arg| (*arg).to_string()).collect(),
            )
            .await;
            if let Some(launch) = launch {
                acp_launches.insert(entry.id.to_string(), launch);
            }
        }
    }
    let scanned_at = (deps.now_iso)();
    let found_snapshot = found.lock().expect("found lock").clone();
    HarnessDiscoveryResult {
        harnesses: to_harnesses(&found_snapshot, &acp_launches),
        scanned_at,
        scanned_roots: roots.iter().map(|root| root.root.clone()).collect(),
    }
}

fn js_trim(value: &str) -> &str {
    value.trim_matches(|c: char| {
        matches!(
            c,
            '\u{9}'..='\u{d}'
                | '\u{20}'
                | '\u{a0}'
                | '\u{1680}'
                | '\u{2000}'..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
        )
    })
}

/// `cleanText` (lines 742–745).
pub fn clean_text(value: Option<&str>) -> Option<String> {
    let trimmed = js_trim(value?);
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// `isDiscoveredHarness`: the RPC schema's checks (`Schema.is(DiscoveredHarnessSchema)`).
pub fn is_discovered_harness(harness: &DiscoveredHarness) -> bool {
    // name/id non-blank, installs all have paths (sanitizeResult already filtered).
    !js_trim(&harness.id).is_empty()
        && !js_trim(&harness.name).is_empty()
        && harness
            .installs
            .iter()
            .all(|install| !js_trim(&install.path).is_empty())
}

/// `sanitizeResult` (lines 748–773): drops blank optional strings and schema-invalid entries.
pub fn sanitize_result(result: HarnessDiscoveryResult) -> HarnessDiscoveryResult {
    let harnesses: Vec<DiscoveredHarness> = result
        .harnesses
        .into_iter()
        .map(|harness| {
            let version = clean_text(harness.version.as_deref());
            let installs: Vec<HarnessInstall> = harness
                .installs
                .into_iter()
                .filter(|install| clean_text(Some(&install.path)).is_some())
                .map(|install| HarnessInstall {
                    kind: install.kind,
                    host: clean_text(install.host.as_deref()),
                    path: js_trim(&install.path).to_string(),
                    version: clean_text(install.version.as_deref()),
                })
                .collect();
            DiscoveredHarness {
                version,
                installs,
                ..harness
            }
        })
        .filter(is_discovered_harness)
        .collect();
    HarnessDiscoveryResult {
        scanned_roots: result
            .scanned_roots
            .into_iter()
            .filter(|root| clean_text(Some(root)).is_some())
            .collect(),
        harnesses,
        ..result
    }
}

/// `HarnessDiscoveryInput`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HarnessDiscoveryInput {
    pub fresh: bool,
}

/// `make` (lines 775–824): cached discover with a single-flight scan lock.
/// The scan must never defect: failures yield an empty result with a fresh timestamp.
pub struct HarnessDiscoveryService {
    scan: Arc<dyn Fn() -> ScanResultFuture + Send + Sync>,
    cache: Arc<Mutex<Option<(i64, HarnessDiscoveryResult)>>>,
    scan_lock: Arc<tokio::sync::Mutex<()>>,
    now_ms: Arc<dyn Fn() -> i64 + Send + Sync>,
    now_iso: Arc<dyn Fn() -> String + Send + Sync>,
}

impl HarnessDiscoveryService {
    pub fn make(
        scan: Arc<dyn Fn() -> ScanResultFuture + Send + Sync>,
        now_ms: Arc<dyn Fn() -> i64 + Send + Sync>,
        now_iso: Arc<dyn Fn() -> String + Send + Sync>,
    ) -> Self {
        Self {
            scan,
            cache: Arc::new(Mutex::new(None)),
            scan_lock: Arc::new(tokio::sync::Mutex::new(())),
            now_ms,
            now_iso,
        }
    }

    /// `layer` equivalent.
    pub fn layer(self) -> Self {
        self
    }

    fn cached_result(&self, input: HarnessDiscoveryInput) -> Option<HarnessDiscoveryResult> {
        let guard = self.cache.lock().ok()?;
        let (at, result) = guard.as_ref()?;
        let max_age = if input.fresh {
            FRESH_SCAN_MIN_INTERVAL_MILLIS
        } else {
            CACHE_TTL_MILLIS
        };
        if (self.now_ms)() - *at < max_age as i64 {
            Some(result.clone())
        } else {
            None
        }
    }

    /// `discover` (lines 794–821).
    pub async fn discover(&self, input: HarnessDiscoveryInput) -> HarnessDiscoveryResult {
        if let Some(cached) = self.cached_result(input) {
            return cached;
        }
        let _permit = self.scan_lock.lock().await;
        if let Some(cached) = self.cached_result(input) {
            return cached;
        }
        // A scan must never defect: a defect here tears down the client's whole RPC session.
        let result = match (self.scan)().await {
            Ok(result) => sanitize_result(result),
            Err(_) => {
                tracing::warn!("Harness discovery failed");
                HarnessDiscoveryResult {
                    harnesses: Vec::new(),
                    scanned_at: (self.now_iso)(),
                    scanned_roots: Vec::new(),
                }
            }
        };
        let at = (self.now_ms)();
        if let Ok(mut cache) = self.cache.lock() {
            *cache = Some((at, result.clone()));
        }
        result
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn install(kind: &str, path: &str, version: Option<&str>) -> HarnessInstall {
        HarnessInstall {
            kind: kind.to_string(),
            host: None,
            path: path.to_string(),
            version: version.map(str::to_string),
        }
    }

    // TS: toHarnesses / sanitizeResult branches (part-3 slice)
    #[test]
    fn to_harnesses_picks_newest_version_and_sorts_drivers_first() {
        let mut found: HashMap<String, Vec<HarnessInstall>> = HashMap::new();
        found.insert(
            "claude".to_string(),
            vec![
                install("cli", "/a/claude", Some("1.0.0")),
                install("cli", "/b/claude", Some("2.1.0")),
                install("cli", "/c/claude", None),
            ],
        );
        found.insert(
            "codex".to_string(),
            vec![install("cli", "/bin/codex", Some("0.5.0"))],
        );
        let harnesses = to_harnesses(&found, &HashMap::new());
        let claude = harnesses.iter().find(|harness| harness.id == "claude").expect("claude");
        assert_eq!(claude.version.as_deref(), Some("2.1.0"));
        assert_eq!(claude.installs.len(), 3);
        // Driver-bearing entries sort before driverless ones; names break ties.
        let driver_flags: Vec<bool> = harnesses.iter().map(|harness| harness.driver.is_some()).collect();
        assert!(driver_flags.windows(2).all(|pair| pair[0] || !pair[1]));
    }

    #[test]
    fn sanitize_drops_blanks_and_invalid_entries() {
        let result = HarnessDiscoveryResult {
            harnesses: vec![
                DiscoveredHarness {
                    id: "claude".to_string(),
                    name: "Claude Code".to_string(),
                    vendor: Some("Anthropic".to_string()),
                    driver: Some("claude-code".to_string()),
                    acp: None,
                    version: Some("  ".to_string()),
                    installs: vec![
                        HarnessInstall {
                            kind: "cli".to_string(),
                            host: Some("  ".to_string()),
                            path: " /bin/claude ".to_string(),
                            version: Some(" ".to_string()),
                        },
                        install("cli", "   ", None),
                    ],
                },
                DiscoveredHarness {
                    id: "  ".to_string(),
                    name: "Blank".to_string(),
                    vendor: None,
                    driver: None,
                    acp: None,
                    version: None,
                    installs: vec![install("cli", "/bin/x", None)],
                },
            ],
            scanned_at: "2026-01-01T00:00:00Z".to_string(),
            scanned_roots: vec!["/roots/a".to_string(), " ".to_string()],
        };
        let sanitized = sanitize_result(result);
        assert_eq!(sanitized.harnesses.len(), 1);
        let harness = &sanitized.harnesses[0];
        assert_eq!(harness.version, None);
        assert_eq!(harness.installs.len(), 1);
        assert_eq!(harness.installs[0].path, "/bin/claude");
        assert_eq!(harness.installs[0].host, None);
        assert_eq!(sanitized.scanned_roots, ["/roots/a".to_string()]);
        assert_eq!(clean_text(Some("  padded ")).as_deref(), Some("padded"));
        assert_eq!(clean_text(Some("  ")), None);
        assert_eq!(clean_text(None), None);
        assert_eq!(CACHE_TTL_MILLIS, 30_000);
        assert_eq!(FRESH_SCAN_MIN_INTERVAL_MILLIS, 5_000);
    }

    #[tokio::test]
    async fn discover_caches_and_rescans_after_ttl() {
        use std::sync::atomic::{AtomicI64, Ordering};
        let clock = Arc::new(AtomicI64::new(1_700_000_000_000));
        let clock_clone = Arc::clone(&clock);
        let scans = Arc::new(std::sync::atomic::AtomicI64::new(0));
        let scans_clone = Arc::clone(&scans);
        let service = HarnessDiscoveryService::make(
            Arc::new(move || {
                let scans = Arc::clone(&scans_clone);
                Box::pin(async move {
                    scans.fetch_add(1, Ordering::SeqCst);
                    Ok(HarnessDiscoveryResult {
                        harnesses: Vec::new(),
                        scanned_at: "2026-01-01T00:00:00Z".to_string(),
                        scanned_roots: Vec::new(),
                    })
                })
            }),
            Arc::new(move || clock_clone.load(Ordering::SeqCst)),
            Arc::new(|| "2026-01-01T00:00:00Z".to_string()),
        );
        service.discover(HarnessDiscoveryInput::default()).await;
        service.discover(HarnessDiscoveryInput::default()).await;
        assert_eq!(scans.load(Ordering::SeqCst), 1, "cached within TTL");
        clock.store(1_700_000_000_000 + 31_000, Ordering::SeqCst);
        service.discover(HarnessDiscoveryInput::default()).await;
        assert_eq!(scans.load(Ordering::SeqCst), 2, "rescans after TTL");
        // Fresh requests rescan after the fresh interval even inside the TTL window.
        clock.store(1_700_000_000_000 + 31_000 + 6_000, Ordering::SeqCst);
        service
            .discover(HarnessDiscoveryInput { fresh: true })
            .await;
        assert_eq!(scans.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn discover_swallows_scan_failures_into_empty_result() {
        let service = HarnessDiscoveryService::make(
            Arc::new(|| Box::pin(async { Err("boom".to_string()) })),
            Arc::new(|| 1_700_000_000_000),
            Arc::new(|| "2026-01-01T00:00:00Z".to_string()),
        );
        let result = service.discover(HarnessDiscoveryInput::default()).await;
        assert!(result.harnesses.is_empty());
        assert!(result.scanned_roots.is_empty());
        assert_eq!(result.scanned_at, "2026-01-01T00:00:00Z");
    }

    #[tokio::test]
    async fn scan_desktop_apps_adds_existing_opencode_desktop() {
        let env: std::collections::HashMap<String, String> = std::collections::HashMap::from([
            ("LOCALAPPDATA".to_string(), r"C:\Users\u\AppData\Local".to_string()),
        ]);
        let join = |parts: &[&str]| parts.join("\\");
        let exists: FileExistsFn = Arc::new(|path| {
            let expected = r"C:\Users\u\AppData\Local\Programs\@opencodedesktop\resources\opencode-cli.exe";
            Box::pin(async move { path == expected })
        });
        let mut found: HashMap<String, Vec<HarnessInstall>> = HashMap::new();
        scan_desktop_apps("win32", &env, &join, &exists, &mut found).await;
        let installs = found.get("opencode").expect("opencode installs");
        assert_eq!(installs[0].kind, "desktop-app");
        assert_eq!(installs[0].host.as_deref(), Some("OpenCode desktop"));
    }
}
