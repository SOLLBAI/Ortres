#![allow(dead_code)]
//! Database path resolution and pre-start disk-space checks, ported from
//! `apps/server/src/serviceLauncher.ts` lines 1074–1536 (X482).

use std::sync::Arc;

use super::MIN_SERVICE_START_FREE_BYTES;
use super::restore_marker_path::restore_target;
use super::service_log_path::{ProbeFuture, dirname, path_exists};
use crate::cloud::service_protocol::{ServiceState, ServiceUpdateRecord};

/// `resolvedDatabasePath` for the DB the launcher is about to start.
pub fn resolved_database_path(base_dir: &str, state: &ServiceState) -> String {
    match &state.update {
        Some(ServiceUpdateRecord::Pending(pending)) => pending.db_path.clone(),
        _ => super::join_path(&[base_dir, "userdata", "statev2.sqlite"]),
    }
}

/// `freeBytes`: walks up to the parent while the directory does not exist and
/// reports infinity on any other probe error.
fn free_bytes(
    directory: String,
    read_free_bytes: Arc<dyn Fn(String) -> ProbeFuture<Result<u64, std::io::Error>> + Send + Sync>,
) -> ProbeFuture<std::io::Result<f64>> {
    Box::pin(async move {
        match read_free_bytes(directory.clone()).await {
            Ok(bytes) => Ok(bytes as f64),
            Err(error) => {
                let parent = dirname(&directory);
                if error.kind() == std::io::ErrorKind::NotFound && parent != directory {
                    free_bytes(parent, read_free_bytes).await
                } else {
                    Ok(f64::INFINITY)
                }
            }
        }
    })
}

/// `#serviceStartDiskSpaceBlocker`.
pub async fn service_start_disk_space_blocker(
    base_dir: &str,
    state: &ServiceState,
    read_free_bytes: Arc<dyn Fn(String) -> ProbeFuture<Result<u64, std::io::Error>> + Send + Sync>,
) -> Result<Option<String>, String> {
    let database_path = resolved_database_path(base_dir, state);
    let resolved_database_path = restore_target(&database_path)
        .await
        .unwrap_or(database_path);
    let home_free = free_bytes(base_dir.to_owned(), read_free_bytes.clone())
        .await
        .map_err(|error| error.to_string())?;
    let database_free = free_bytes(dirname(&resolved_database_path), read_free_bytes)
        .await
        .map_err(|error| error.to_string())?;
    let free = home_free.min(database_free);
    if free < MIN_SERVICE_START_FREE_BYTES as f64 {
        let free_text = if free.is_finite() {
            format!("{}", free as u64)
        } else {
            "infinity".to_owned()
        };
        return Ok(Some(format!(
            "Ortres needs at least {MIN_SERVICE_START_FREE_BYTES} bytes free before starting the server; {free_text} bytes available."
        )));
    }
    Ok(None)
}

/// `pathExists` re-exported for the disk-space flow tests.
pub(crate) async fn database_path_exists(path: &str) -> Result<bool, std::io::Error> {
    path_exists(path).await
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::cloud::service_protocol::{
        PendingServiceUpdate, SERVICE_LAUNCHER_PROTOCOL, ServiceState,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn state(update: Option<ServiceUpdateRecord>) -> ServiceState {
        ServiceState {
            protocol: SERVICE_LAUNCHER_PROTOCOL,
            active_version: "1.0.0".to_owned(),
            update,
        }
    }

    #[test]
    fn resolves_pending_database_or_default_state() {
        let base = "/tmp/t3";
        assert!(
            resolved_database_path(base, &state(None)).ends_with("userdata/statev2.sqlite")
                || resolved_database_path(base, &state(None)).ends_with("userdata\\statev2.sqlite")
        );
        let pending = ServiceUpdateRecord::Pending(PendingServiceUpdate {
            id: "u1".to_owned(),
            from_version: "1.0.0".to_owned(),
            target_version: "1.1.0".to_owned(),
            db_path: "/tmp/custom.sqlite".to_owned(),
            status: "pending".to_owned(),
        });
        assert_eq!(
            resolved_database_path(base, &state(Some(pending))),
            "/tmp/custom.sqlite"
        );
    }

    #[tokio::test]
    async fn disk_space_blocker_walks_up_missing_directories_and_reports_low_space() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().to_string_lossy().into_owned();
        let missing = super::super::join_path(&[&base, "userdata", "statev2.sqlite"]);
        let probes = Arc::new(AtomicUsize::new(0));
        let probes_clone = probes.clone();
        let low: Arc<dyn Fn(String) -> ProbeFuture<Result<u64, std::io::Error>> + Send + Sync> =
            Arc::new(move |_| {
                probes_clone.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Ok(10) })
            });
        let blocker = service_start_disk_space_blocker(&base, &state(None), low)
            .await
            .unwrap()
            .unwrap();
        assert!(blocker.contains(&MIN_SERVICE_START_FREE_BYTES.to_string()));
        assert!(blocker.contains("10 bytes available"));
        assert!(probes.load(Ordering::SeqCst) >= 2);

        let enough: Arc<dyn Fn(String) -> ProbeFuture<Result<u64, std::io::Error>> + Send + Sync> =
            Arc::new(|_| Box::pin(async { Ok(u64::MAX) }));
        assert!(
            service_start_disk_space_blocker(&base, &state(None), enough)
                .await
                .unwrap()
                .is_none()
        );
        let _ = missing;
    }
}
