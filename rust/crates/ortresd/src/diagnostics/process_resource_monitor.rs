#![allow(dead_code)]

//! Port of `apps/server/src/diagnostics/ProcessResourceMonitor.ts`.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::diagnostics::process_diagnostics::option;
use crate::resource_monitor::resource_monitor::ResourceMonitor;
use crate::resource_monitor::resource_monitor_history::ResourceMonitorHistoryWithLegacyBuckets;

/// The contract's `ServerProcessResourceHistoryInput`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerProcessResourceHistoryInput {
    pub window_ms: i64,
    pub bucket_ms: i64,
}

/// The contract's `ServerProcessResourceHistoryBucket`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerProcessResourceHistoryBucket {
    pub started_at: String,
    pub ended_at: String,
    pub avg_cpu_percent: f64,
    pub max_cpu_percent: f64,
    pub max_rss_bytes: i64,
    pub max_process_count: i64,
}

/// The contract's `ServerProcessResourceHistorySummary`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerProcessResourceHistorySummary {
    pub process_key: String,
    pub pid: i64,
    pub ppid: i64,
    pub command: String,
    pub depth: i64,
    pub is_server_root: bool,
    pub first_seen_at: String,
    pub last_seen_at: String,
    pub current_cpu_percent: f64,
    pub avg_cpu_percent: f64,
    pub max_cpu_percent: f64,
    pub cpu_seconds_approx: f64,
    pub current_rss_bytes: i64,
    pub max_rss_bytes: i64,
    pub sample_count: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerProcessResourceHistoryFailure {
    pub failure_tag: &'static str,
    pub message: String,
}

/// The contract's `ServerProcessResourceHistoryResult`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerProcessResourceHistoryResult {
    pub read_at: String,
    pub window_ms: i64,
    pub bucket_ms: i64,
    pub sample_interval_ms: i64,
    pub retained_sample_count: i64,
    pub total_cpu_seconds_approx: f64,
    pub buckets: Vec<ServerProcessResourceHistoryBucket>,
    pub top_processes: Vec<ServerProcessResourceHistorySummary>,
    #[serde(serialize_with = "option")]
    pub error: Option<ServerProcessResourceHistoryFailure>,
}

fn is_legacy_backend_category(category: &str) -> bool {
    matches!(
        category,
        "server" | "server-child" | "provider-root" | "terminal-root"
    )
}

fn iso(millis: i64) -> String {
    crate::iso::format(millis as f64).unwrap_or_default()
}

fn result_of(
    history: ResourceMonitorHistoryWithLegacyBuckets,
) -> ServerProcessResourceHistoryResult {
    let top_processes: Vec<ServerProcessResourceHistorySummary> = history
        .top_processes
        .into_iter()
        .filter(|entry| is_legacy_backend_category(&entry.category))
        .map(|entry| ServerProcessResourceHistorySummary {
            process_key: format!("{}:{}", entry.identity.pid, entry.identity.start_time_ms),
            pid: entry.identity.pid,
            ppid: entry.ppid,
            command: [entry.command, entry.name]
                .into_iter()
                .find(|text| !text.is_empty())
                .unwrap_or_else(|| "unknown".to_owned()),
            depth: entry.depth,
            is_server_root: entry.category == "server",
            first_seen_at: entry.first_seen_at,
            last_seen_at: entry.last_seen_at,
            current_cpu_percent: entry.current_cpu_percent,
            avg_cpu_percent: entry.avg_cpu_percent,
            max_cpu_percent: entry.max_cpu_percent,
            cpu_seconds_approx: entry.cpu_time_ms as f64 / 1_000.0,
            current_rss_bytes: entry.current_rss_bytes,
            max_rss_bytes: entry.peak_rss_bytes,
            sample_count: entry.sample_count,
        })
        .collect();
    ServerProcessResourceHistoryResult {
        read_at: iso(history.read_at_ms),
        window_ms: history.window_ms,
        bucket_ms: history.bucket_ms,
        sample_interval_ms: history.sample_interval_ms,
        retained_sample_count: history.retained_sample_count,
        total_cpu_seconds_approx: top_processes
            .iter()
            .fold(0.0, |total, entry| total + entry.cpu_seconds_approx),
        buckets: history
            .legacy_backend_buckets
            .into_iter()
            .map(|bucket| ServerProcessResourceHistoryBucket {
                started_at: iso(bucket.started_at_ms),
                ended_at: iso(bucket.ended_at_ms),
                avg_cpu_percent: bucket.avg_cpu_percent,
                max_cpu_percent: bucket.max_cpu_percent,
                max_rss_bytes: bucket.max_rss_bytes,
                max_process_count: bucket.max_process_count,
            })
            .collect(),
        top_processes,
        error: history.health.native.last_error.map(|message| {
            ServerProcessResourceHistoryFailure {
                failure_tag: "ProcessDiagnosticsQueryFailedError",
                message,
            }
        }),
    }
}

/// `ProcessResourceMonitor`.
pub struct ProcessResourceMonitor {
    monitor: Arc<ResourceMonitor>,
}

/// `make`.
pub fn make(monitor: Arc<ResourceMonitor>) -> ProcessResourceMonitor {
    ProcessResourceMonitor { monitor }
}

/// `layer`.
pub fn layer(monitor: Arc<ResourceMonitor>) -> ProcessResourceMonitor {
    make(monitor)
}

impl ProcessResourceMonitor {
    pub async fn read_history(
        &self,
        input: ServerProcessResourceHistoryInput,
    ) -> ServerProcessResourceHistoryResult {
        result_of(
            self.monitor
                .read_history(input.window_ms, input.bucket_ms)
                .await,
        )
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;
    use crate::diagnostics::process_diagnostics::test_support::{
        SAMPLED_AT, monitor, process, snapshot,
    };

    #[test]
    fn keeps_only_the_backend_categories() {
        for category in ["server", "server-child", "provider-root", "terminal-root"] {
            assert!(is_legacy_backend_category(category), "{category}");
        }
        for category in ["monitor", "electron-main", "electron-renderer", "other"] {
            assert!(!is_legacy_backend_category(category), "{category}");
        }
    }

    #[tokio::test]
    async fn summarizes_backend_history_as_the_contract_does() {
        let server = std::process::id();
        let child = server + 1;
        // The desktop app's own process, which is not part of the backend.
        let electron = server + 2;
        let sample = snapshot(&[
            process(server, 1, "t3", "t3 serve"),
            process(child, server, "agent", ""),
            process(electron, 1, "electron", "electron"),
        ]);
        let desktop = json!({
            "version": 1, "sequence": 1, "sampledAtUnixMs": SAMPLED_AT,
            "electronPid": electron,
            "power": {
                "source": "electron-main", "idle": "false", "idleSeconds": 0, "locked": "false",
                "suspended": false, "onBattery": "false", "lowPowerMode": "unknown",
                "thermalState": "nominal", "stale": false,
                "updatedAt": "2026-05-05T10:00:00.000Z",
            },
            "speedLimitPercent": null,
            "electronProcesses": [{
                "pid": electron, "creationTimeMs": 2_000, "type": "Browser",
                "name": "electron", "cpuPercent": 1.5, "idleWakeupsPerSecond": 0,
                "workingSetBytes": 2_048, "peakWorkingSetBytes": 2_048,
            }],
        });
        let service = make(monitor(sample.clone(), vec![sample], Some(desktop)).await);

        let history = service
            .read_history(ServerProcessResourceHistoryInput {
                window_ms: 60_000,
                bucket_ms: 10_000,
            })
            .await;

        let keys: Vec<_> = history
            .top_processes
            .iter()
            .map(|entry| (entry.process_key.clone(), entry.is_server_root))
            .collect();
        assert_eq!(keys.len(), 2);
        assert!(keys.contains(&(format!("{server}:2000"), true)));
        assert!(keys.contains(&(format!("{child}:2000"), false)));
        let summary = history
            .top_processes
            .iter()
            .find(|entry| entry.pid == i64::from(child))
            .unwrap();
        assert_eq!(summary.command, "agent");
        assert_eq!(summary.depth, 1);
        assert_eq!(summary.max_rss_bytes, 2_048);
        assert_eq!(history.read_at, iso(SAMPLED_AT));
        assert_eq!((history.window_ms, history.bucket_ms), (60_000, 10_000));
        let total: f64 = history
            .top_processes
            .iter()
            .map(|entry| entry.cpu_seconds_approx)
            .sum();
        assert_eq!(history.total_cpu_seconds_approx, total);
        assert!(history.buckets.iter().any(|b| b.max_process_count == 2));
        let value = serde_json::to_value(&history).unwrap();
        assert_eq!(value["error"], json!({"_tag": "None"}));
    }
}
