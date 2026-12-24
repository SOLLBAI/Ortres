#![allow(dead_code)]
//! Ported from `packages/provider-core/src/server/snapshot.ts`.
//!
//! The snapshot types are the managed-provider surface: `ManagedServerProvider` is the
//! service `makeManagedServerProvider` (slice 3) builds, and `ProviderUsageLimitsReport`
//! is what drivers hand it through `applyUsageLimits`.

use futures::stream::BoxStream;
pub use ortres_types::server::{ServerProvider, ServerProviderUpdateState, ServerSettingsError};

use crate::provider_core::server_maintenance::ProviderMaintenanceCapabilities;
use crate::provider_core::server_usage_limits::ServerProviderUsageWindow;

/// `ProviderUsageLimitsReport`: a `ProviderUsageLimitsUpdate` plus the reading's own
/// metadata. `auth_label` names the plan, for drivers whose usage report carries it;
/// `complete` marks a full reading that replaces sparse windows and clears a previous
/// probe failure.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderUsageLimitsReport {
    pub windows: Vec<ServerProviderUsageWindow>,
    pub checked_at: String,
    pub auth_label: Option<String>,
    pub complete: Option<bool>,
}

/// `ManagedServerProvider` (`Context.Service`-shaped in TS, a trait here).
#[allow(async_fn_in_trait)]
pub trait ManagedServerProvider: Send + Sync {
    /// Cached; pass `fresh: true` before executing updates.
    async fn resolve_maintenance(&self, fresh: bool) -> ProviderMaintenanceCapabilities;

    async fn get_snapshot(&self) -> ServerProvider;

    /// True while `get_snapshot` still returns the placeholder from before the first
    /// completed check. `None` where the provider does not report it.
    async fn is_awaiting_first_check(&self) -> Option<bool> {
        None
    }

    async fn refresh(&self) -> ServerProvider;

    /// `None` where the provider has no usage refresh of its own.
    async fn refresh_usage(&self) -> Option<Result<(), ServerSettingsError>> {
        None
    }

    fn stream_changes(&self) -> BoxStream<'_, ServerProvider>;

    /// Merge windows by ID and set any auth label; an update with no window leaves the
    /// snapshot untouched.
    async fn apply_usage_limits(&self, update: ProviderUsageLimitsReport);
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::{Arc, Mutex};

    use futures::StreamExt;
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::provider_core::server_maintenance::ProviderMaintenanceCapabilities;

    fn snapshot() -> ServerProvider {
        serde_json::from_value(serde_json::json!({
            "instanceId": "omp",
            "driver": "omp",
            "enabled": true,
            "installed": true,
            "version": null,
            "status": "ready",
            "auth": { "status": "unknown" },
            "checkedAt": "2026-01-01T00:00:00.000Z",
            "models": [],
        }))
        .expect("minimal snapshot decodes")
    }

    #[derive(Default)]
    struct FakeProvider {
        fresh_calls: Mutex<Vec<bool>>,
        applied: Arc<Mutex<Vec<ProviderUsageLimitsReport>>>,
        snapshot: Option<ServerProvider>,
    }

    impl ManagedServerProvider for FakeProvider {
        async fn resolve_maintenance(&self, fresh: bool) -> ProviderMaintenanceCapabilities {
            self.fresh_calls.lock().expect("lock").push(fresh);
            ProviderMaintenanceCapabilities {
                provider: "omp".into(),
                package_name: Some("@oh-my-pi/pi-coding-agent".into()),
                update: None,
                latest_version: None,
                lookup_latest_version: None,
                latest_version_cache_key: None,
                compare_versions: None,
                install_path: None,
                manual_command: None,
            }
        }

        async fn get_snapshot(&self) -> ServerProvider {
            self.snapshot.clone().expect("fake snapshot set")
        }

        async fn refresh(&self) -> ServerProvider {
            self.get_snapshot().await
        }

        fn stream_changes(&self) -> BoxStream<'_, ServerProvider> {
            futures::stream::iter(vec![self.snapshot.clone().expect("fake snapshot set")]).boxed()
        }

        async fn apply_usage_limits(&self, update: ProviderUsageLimitsReport) {
            self.applied.lock().expect("lock").push(update);
        }
    }

    #[tokio::test]
    async fn defaults_report_no_first_check_and_no_usage_refresh() {
        let fake = FakeProvider {
            snapshot: Some(snapshot()),
            ..FakeProvider::default()
        };
        assert_eq!(fake.is_awaiting_first_check().await, None);
        assert!(fake.refresh_usage().await.is_none());
    }

    #[tokio::test]
    async fn fake_records_fresh_and_applied_reports() {
        let applied = Arc::new(Mutex::new(Vec::new()));
        let fake = FakeProvider {
            applied: applied.clone(),
            snapshot: Some(snapshot()),
            ..FakeProvider::default()
        };
        let maintenance = fake.resolve_maintenance(true).await;
        assert_eq!(maintenance.provider, "omp");
        assert_eq!(*fake.fresh_calls.lock().expect("lock"), vec![true]);

        let report = ProviderUsageLimitsReport {
            windows: Vec::new(),
            checked_at: "2026-01-01T00:00:00.000Z".into(),
            auth_label: Some("Team".into()),
            complete: Some(true),
        };
        fake.apply_usage_limits(report.clone()).await;
        assert_eq!(*applied.lock().expect("lock"), vec![report]);

        let streamed: Vec<ServerProvider> = fake.stream_changes().collect().await;
        assert_eq!(streamed.len(), 1);
        assert_eq!(streamed[0].instance_id, "omp");
        assert_eq!(fake.refresh().await.instance_id, "omp");
    }
}
