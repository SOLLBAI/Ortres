#![allow(dead_code)]

//! `toHarnesses`, `sanitizeResult` and `make` of `apps/server/src/provider/HarnessDiscovery.ts`;
//! the scan itself is in [`super::scan`].

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};

use ortres_shared::js_text::{js_trim, locale_compare};
use serde::{Deserialize, Serialize};

use super::CATALOGUE;
use super::scan::compare_versions;

/// `HarnessInstall`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessInstall {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// `HarnessInstallKind`.
pub const INSTALL_KIND_CLI: &str = "cli";
pub const INSTALL_KIND_DESKTOP_APP: &str = "desktop-app";
pub const INSTALL_KIND_VSCODE_EXTENSION: &str = "vscode-extension";
pub const INSTALL_KIND_CONFIG_FOLDER: &str = "config-folder";

pub const CACHE_TTL_MILLIS: u64 = 30_000;
pub const FRESH_SCAN_MIN_INTERVAL_MILLIS: u64 = 5_000;

type ScanResultFuture =
    Pin<Box<dyn Future<Output = Result<HarnessDiscoveryResult, String>> + Send>>;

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
        versions.sort_by(|left, right| compare_versions(Some(right), Some(left)));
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
        right_has_driver
            .cmp(&left_has_driver)
            .then_with(|| locale_compare(&left.name, &right.name))
    });
    harnesses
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
        let guard = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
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
                eprintln!("Harness discovery failed");
                HarnessDiscoveryResult {
                    harnesses: Vec::new(),
                    scanned_at: (self.now_iso)(),
                    scanned_roots: Vec::new(),
                }
            }
        };
        let at = (self.now_ms)();
        *self.cache.lock().unwrap_or_else(PoisonError::into_inner) = Some((at, result.clone()));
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
        let claude = harnesses
            .iter()
            .find(|harness| harness.id == "claude")
            .expect("claude");
        assert_eq!(claude.version.as_deref(), Some("2.1.0"));
        assert_eq!(claude.installs.len(), 3);
        // Driver-bearing entries sort before driverless ones; names break ties.
        let driver_flags: Vec<bool> = harnesses
            .iter()
            .map(|harness| harness.driver.is_some())
            .collect();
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
}
