#![allow(dead_code)]
//! Ported from `packages/provider-core/src/server/maintenance.ts`.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

/// `ProviderMaintenanceCommandAction`.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderMaintenanceCommandAction {
    pub command: String,
    pub executable: String,
    pub args: Vec<String>,
    pub lock_key: String,
    /// The provider's environment, including its PATH and custom home
    /// (`NodeJS.ProcessEnv`; entries with no value are absent).
    pub env: Option<HashMap<String, String>>,
    /// The entries of `env` that TypeScript sets to `undefined`. The runner extends the server's
    /// own environment, so it must remove these names from it.
    pub unset_env: Vec<String>,
}

/// `(current, latest)` comparison, by sign like the TS number return.
pub type CompareVersions = Box<dyn Fn(&str, &str) -> i64 + Send + Sync>;

/// One run of `lookupLatestVersion`.
pub type LookupLatestVersion = Pin<Box<dyn Future<Output = Option<String>> + Send>>;

/// The re-runnable `lookupLatestVersion` effect.
pub type LookupFactory = Arc<dyn Fn() -> LookupLatestVersion + Send + Sync>;

/// `ProviderMaintenanceCapabilities`.
pub struct ProviderMaintenanceCapabilities {
    /// `ProviderDriverKind`; the kind is a bare slug in Rust ports (no generated type).
    pub provider: String,
    pub package_name: Option<String>,
    pub update: Option<ProviderMaintenanceCommandAction>,
    /// `undefined` defers to npm; `null` means the installer could not determine the
    /// latest version.
    pub latest_version: Option<Option<String>>,
    /// Deferred until update checks are enabled; `null` falls back to
    /// `latest_version`, then npm.
    pub lookup_latest_version: Option<LookupFactory>,
    /// Separates installer release channels that share an update command.
    pub latest_version_cache_key: Option<String>,
    /// `(current, latest)` version comparison, by sign like the TS number return.
    pub compare_versions: Option<CompareVersions>,
    /// Resolved executable path for advisories when no update command is proven.
    pub install_path: Option<String>,
    /// Displayed for manual updates; never executed by Ortres.
    pub manual_command: Option<String>,
}

impl std::fmt::Debug for ProviderMaintenanceCapabilities {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProviderMaintenanceCapabilities")
            .field("provider", &self.provider)
            .field("package_name", &self.package_name)
            .field("update", &self.update)
            .field("latest_version", &self.latest_version)
            .field(
                "lookup_latest_version",
                &self.lookup_latest_version.as_ref().map(|_| "<future>"),
            )
            .field("latest_version_cache_key", &self.latest_version_cache_key)
            .field(
                "compare_versions",
                &self.compare_versions.as_ref().map(|_| "<fn>"),
            )
            .field("install_path", &self.install_path)
            .field("manual_command", &self.manual_command)
            .finish()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::collections::HashMap;

    use pretty_assertions::assert_eq;

    use super::*;

    fn capabilities() -> ProviderMaintenanceCapabilities {
        ProviderMaintenanceCapabilities {
            provider: "omp".into(),
            package_name: Some("@oh-my-pi/pi-coding-agent".into()),
            update: Some(ProviderMaintenanceCommandAction {
                command: "npm install -g @oh-my-pi/pi-coding-agent@latest".into(),
                executable: "npm".into(),
                args: vec!["install".into(), "-g".into()],
                lock_key: "omp-update".into(),
                env: Some(HashMap::from([("PATH".into(), "/usr/bin".into())])),
                unset_env: Vec::new(),
            }),
            latest_version: Some(Some("1.2.3".into())),
            lookup_latest_version: Some(Arc::new(|| Box::pin(async { Some("1.2.3".to_string()) }))),
            latest_version_cache_key: Some("stable".into()),
            compare_versions: Some(Box::new(|current, latest| {
                current.cmp(latest) as i64 - latest.cmp(current) as i64
            })),
            install_path: Some("/usr/local/bin/omp".into()),
            manual_command: Some("omp update".into()),
        }
    }

    #[tokio::test]
    async fn carries_every_field_ts_declares() {
        let capabilities = capabilities();
        assert_eq!(capabilities.provider, "omp");
        let update = capabilities.update.as_ref().expect("update action");
        assert_eq!(update.executable, "npm");
        assert_eq!(update.lock_key, "omp-update");
        assert_eq!(
            update
                .env
                .as_ref()
                .expect("env")
                .get("PATH")
                .map(String::as_str),
            Some("/usr/bin")
        );
        assert_eq!(capabilities.latest_version, Some(Some("1.2.3".into())));
        let lookup = capabilities.lookup_latest_version.as_ref().expect("lookup");
        assert_eq!(lookup().await.as_deref(), Some("1.2.3"));
        assert_eq!(lookup().await.as_deref(), Some("1.2.3"));
        let compare = capabilities.compare_versions.as_ref().expect("compare");
        assert!(compare("1.0.0", "2.0.0") < 0);
        assert!(compare("2.0.0", "1.0.0") > 0);
        assert_eq!(
            capabilities.latest_version_cache_key.as_deref(),
            Some("stable")
        );
        assert_eq!(capabilities.manual_command.as_deref(), Some("omp update"));
    }

    #[test]
    fn absent_optional_fields_stay_absent() {
        let capabilities = ProviderMaintenanceCapabilities {
            provider: "omp".into(),
            package_name: None,
            update: None,
            latest_version: None,
            lookup_latest_version: None,
            latest_version_cache_key: None,
            compare_versions: None,
            install_path: None,
            manual_command: None,
        };
        assert_eq!(capabilities.latest_version, None);
        assert!(capabilities.update.is_none());
    }
}
