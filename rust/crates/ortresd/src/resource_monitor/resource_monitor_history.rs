#![allow(dead_code)]
//! Port of `apps/server/src/resourceMonitor/ResourceMonitorHistory.ts`.

use std::collections::{HashMap, HashSet};

use indexmap::IndexMap;
use serde_json::Value;

use crate::resource_monitor::desktop_host_channel::record_desktop_host_sample_health::DesktopHostSnapshot;
use crate::resource_monitor::model::aggregate::merge_processes;
use crate::resource_monitor::model::{
    MergeProcessesInput, ResourceMonitorProcess, ResourceMonitorProcessIdentity,
    ResourceMonitorSnapshotEvent, empty_monitor_counters, process_identity_key,
};
use crate::resource_monitor::resource_monitor::ResourceMonitorHealth;

const MAX_HISTORY_WINDOW_MS: i64 = 60 * 60_000;

/// Returns `(windowMs, bucketMs)`.
pub fn normalize_resource_monitor_history_input(window_ms: i64, bucket_ms: i64) -> (i64, i64) {
    let window_ms = window_ms.clamp(1_000, MAX_HISTORY_WINDOW_MS);
    (window_ms, bucket_ms.clamp(1_000, window_ms))
}

struct AggregateSample {
    sampled_at_ms: i64,
    cpu_percent: f64,
    rss_bytes: i64,
    process_count: i64,
    io_read_bytes: i64,
    io_write_bytes: i64,
}

struct ProcessSample {
    sampled_at_ms: i64,
    process: ResourceMonitorProcess,
    cpu_time_ms: i64,
    io_read_bytes: i64,
    io_write_bytes: i64,
}

#[derive(Debug, Clone)]
pub struct BuildResourceMonitorHistoryInput {
    pub read_at_ms: i64,
    pub window_ms: i64,
    pub bucket_ms: i64,
    pub sample_interval_ms: i64,
    pub server_pid: i64,
    pub sidecar_pid: Option<i64>,
    pub desktop_snapshot: Option<DesktopHostSnapshot>,
    pub snapshots: Vec<ResourceMonitorSnapshotEvent>,
    pub health: ResourceMonitorHealth,
}

/// The contract's `ResourceMonitorHistoryBucket`.
#[derive(Debug, Clone, PartialEq)]
pub struct ResourceMonitorHistoryBucket {
    pub started_at_ms: i64,
    pub ended_at_ms: i64,
    pub avg_cpu_percent: f64,
    pub max_cpu_percent: f64,
    pub max_rss_bytes: i64,
    pub io_read_bytes: i64,
    pub io_write_bytes: i64,
    pub max_process_count: i64,
}

/// The contract's `ResourceMonitorProcessSummary`.
#[derive(Debug, Clone, PartialEq)]
pub struct ResourceMonitorProcessSummary {
    pub identity: ResourceMonitorProcessIdentity,
    pub ppid: i64,
    pub depth: i64,
    pub name: String,
    pub command: String,
    pub category: String,
    pub first_seen_at: String,
    pub last_seen_at: String,
    pub current_cpu_percent: f64,
    pub avg_cpu_percent: f64,
    pub max_cpu_percent: f64,
    pub cpu_time_ms: i64,
    pub current_rss_bytes: i64,
    pub peak_rss_bytes: i64,
    pub io_read_bytes: i64,
    pub io_write_bytes: i64,
    pub io_semantics: String,
    pub sample_count: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResourceMonitorHistoryWithLegacyBuckets {
    pub read_at_ms: i64,
    pub window_ms: i64,
    pub bucket_ms: i64,
    pub sample_interval_ms: i64,
    pub retained_sample_count: i64,
    pub buckets: Vec<ResourceMonitorHistoryBucket>,
    pub legacy_backend_buckets: Vec<ResourceMonitorHistoryBucket>,
    pub top_processes: Vec<ResourceMonitorProcessSummary>,
    pub health: ResourceMonitorHealth,
}

fn summarize_processes(samples: Vec<ProcessSample>) -> Vec<ResourceMonitorProcessSummary> {
    let mut groups: IndexMap<String, Vec<ProcessSample>> = IndexMap::new();
    for sample in samples {
        let identity = &sample.process.identity;
        groups
            .entry(process_identity_key(identity.pid, identity.start_time_ms))
            .or_default()
            .push(sample);
    }

    let mut summaries: Vec<ResourceMonitorProcessSummary> = groups
        .into_values()
        .filter_map(|mut sorted| {
            sorted.sort_by_key(|sample| sample.sampled_at_ms);
            let (first, latest) = (sorted.first()?, sorted.last()?);
            let process = &latest.process;
            let cpu_total: f64 = sorted.iter().map(|sample| sample.process.cpu_percent).sum();
            Some(ResourceMonitorProcessSummary {
                identity: process.identity.clone(),
                ppid: process.ppid,
                depth: process.depth,
                name: process.name.clone(),
                command: process.command.clone(),
                category: process.category.clone(),
                first_seen_at: first.process.first_seen_at.clone(),
                last_seen_at: process.last_seen_at.clone(),
                current_cpu_percent: process.cpu_percent,
                avg_cpu_percent: cpu_total / sorted.len() as f64,
                max_cpu_percent: sorted
                    .iter()
                    .map(|sample| sample.process.cpu_percent)
                    .fold(0.0, f64::max),
                cpu_time_ms: sorted.iter().map(|sample| sample.cpu_time_ms).sum(),
                current_rss_bytes: process.resident_bytes,
                peak_rss_bytes: sorted
                    .iter()
                    .map(|sample| sample.process.resident_bytes)
                    .max()?,
                io_read_bytes: sorted.iter().map(|sample| sample.io_read_bytes).sum(),
                io_write_bytes: sorted.iter().map(|sample| sample.io_write_bytes).sum(),
                io_semantics: process.io_semantics.clone(),
                sample_count: sorted.len() as i64,
            })
        })
        .collect();
    summaries.sort_by(|left, right| {
        right
            .cpu_time_ms
            .cmp(&left.cpu_time_ms)
            .then_with(|| right.peak_rss_bytes.cmp(&left.peak_rss_bytes))
    });
    summaries
}

fn build_buckets(
    samples: &[AggregateSample],
    now_ms: i64,
    window_ms: i64,
    bucket_ms: i64,
) -> Vec<ResourceMonitorHistoryBucket> {
    let mut buckets = Vec::new();
    let mut started_at_ms = now_ms - window_ms;
    while started_at_ms < now_ms {
        let ended_at_ms = now_ms.min(started_at_ms + bucket_ms);
        let within: Vec<&AggregateSample> = samples
            .iter()
            .filter(|sample| {
                sample.sampled_at_ms >= started_at_ms
                    && if ended_at_ms == now_ms {
                        sample.sampled_at_ms <= ended_at_ms
                    } else {
                        sample.sampled_at_ms < ended_at_ms
                    }
            })
            .collect();
        let cpu_total: f64 = within.iter().map(|sample| sample.cpu_percent).sum();
        buckets.push(ResourceMonitorHistoryBucket {
            started_at_ms,
            ended_at_ms,
            avg_cpu_percent: if within.is_empty() {
                0.0
            } else {
                cpu_total / within.len() as f64
            },
            max_cpu_percent: within
                .iter()
                .map(|sample| sample.cpu_percent)
                .fold(0.0, f64::max),
            max_rss_bytes: within
                .iter()
                .map(|sample| sample.rss_bytes)
                .max()
                .unwrap_or(0),
            io_read_bytes: within.iter().map(|sample| sample.io_read_bytes).sum(),
            io_write_bytes: within.iter().map(|sample| sample.io_write_bytes).sum(),
            max_process_count: within
                .iter()
                .map(|sample| sample.process_count)
                .max()
                .unwrap_or(0),
        });
        started_at_ms += bucket_ms;
    }
    buckets
}

/// The `(pid, startTimeMs)` of the Electron roots to replay a sample with.
fn external_processes(
    snapshot: &ResourceMonitorSnapshotEvent,
    desktop: Option<&DesktopHostSnapshot>,
) -> Vec<(i64, Option<i64>)> {
    if let Some(recorded) = &snapshot.external_processes {
        return recorded
            .iter()
            .filter_map(|process| {
                Some((
                    process.get("pid")?.as_i64()?,
                    process.get("startTimeMs").and_then(Value::as_i64),
                ))
            })
            .collect();
    }
    desktop
        .map(|desktop| {
            let start_time_ms = desktop
                .electron_processes
                .iter()
                .find(|metric| metric.pid == desktop.electron_pid)
                .map(|metric| i64::try_from(metric.creation_time_ms).unwrap_or(i64::MAX));
            (
                i64::try_from(desktop.electron_pid.get()).unwrap_or(i64::MAX),
                start_time_ms,
            )
        })
        .into_iter()
        .collect()
}

pub fn build_resource_monitor_history(
    input: BuildResourceMonitorHistoryInput,
) -> ResourceMonitorHistoryWithLegacyBuckets {
    let read_at_ms = input.read_at_ms;
    let (window_ms, bucket_ms) =
        normalize_resource_monitor_history_input(input.window_ms, input.bucket_ms);
    let window_start_ms = read_at_ms - window_ms;
    let mut snapshots: Vec<&ResourceMonitorSnapshotEvent> = input
        .snapshots
        .iter()
        .filter(|snapshot| snapshot.sampled_at_unix_ms <= read_at_ms)
        .collect();
    snapshots.sort_by_key(|snapshot| snapshot.sampled_at_unix_ms);
    // Everything before the window but its last sample, which is the first delta's baseline.
    let preceding =
        snapshots.partition_point(|snapshot| snapshot.sampled_at_unix_ms < window_start_ms);
    snapshots.drain(..preceding.saturating_sub(1));

    let mut aggregate_samples = Vec::new();
    let mut legacy_backend_samples = Vec::new();
    let mut process_samples = Vec::new();
    let mut previous = HashMap::new();
    let counters = empty_monitor_counters();
    let mut previous_snapshot_at_ms: Option<i64> = None;

    for snapshot in snapshots {
        let sampled_at_ms = snapshot.sampled_at_unix_ms;
        let delta_window_fraction = match previous_snapshot_at_ms {
            Some(before) if before < window_start_ms && sampled_at_ms > before => {
                ((sampled_at_ms - window_start_ms) as f64 / (sampled_at_ms - before) as f64)
                    .clamp(0.0, 1.0)
            }
            _ => 1.0,
        };
        previous_snapshot_at_ms = Some(sampled_at_ms);
        let recorded = external_processes(snapshot, input.desktop_snapshot.as_ref());
        // Only this sample's identities are read, so exited processes are not copied each time.
        let baselines = snapshot
            .processes
            .iter()
            .filter_map(|process| {
                previous.remove_entry(&process_identity_key(process.pid, process.start_time_ms))
            })
            .collect();
        let merged = merge_processes(MergeProcessesInput {
            server_pid: input.server_pid,
            sidecar_pid: input.sidecar_pid,
            fallback_sampled_at_ms: sampled_at_ms,
            native_snapshot: Some(snapshot.clone()),
            desktop_snapshot: None,
            electron_root_pids: Some(recorded.iter().map(|(pid, _)| *pid).collect::<HashSet<_>>()),
            electron_root_start_times: Some(
                recorded
                    .iter()
                    .filter_map(|(pid, start)| Some((*pid, (*start)?)))
                    .collect(),
            ),
            previous: baselines,
            counters: counters.clone(),
            update_previous: true,
            accumulate_counters: Some(false),
        });
        previous.extend(merged.previous);
        if sampled_at_ms < window_start_ms {
            continue;
        }
        let mut deltas = merged.deltas;
        if delta_window_fraction != 1.0 {
            let prorate = |value: i64| (value as f64 * delta_window_fraction).round() as i64;
            for delta in &mut deltas {
                delta.cpu_time_ms = prorate(delta.cpu_time_ms);
                delta.io_read_bytes = prorate(delta.io_read_bytes);
                delta.io_write_bytes = prorate(delta.io_write_bytes);
            }
        }
        aggregate_samples.push(AggregateSample {
            sampled_at_ms,
            cpu_percent: merged.groups.all_t3.current_cpu_percent,
            rss_bytes: merged.groups.all_t3.current_rss_bytes,
            process_count: merged.groups.all_t3.process_count,
            io_read_bytes: deltas.iter().map(|delta| delta.io_read_bytes).sum(),
            io_write_bytes: deltas.iter().map(|delta| delta.io_write_bytes).sum(),
        });
        let backend_deltas = || {
            deltas.iter().filter(|delta| {
                matches!(
                    delta.category.as_str(),
                    "server" | "server-child" | "provider-root" | "terminal-root"
                )
            })
        };
        legacy_backend_samples.push(AggregateSample {
            sampled_at_ms,
            cpu_percent: merged.groups.backend.current_cpu_percent,
            rss_bytes: merged.groups.backend.current_rss_bytes,
            process_count: merged.groups.backend.process_count,
            io_read_bytes: backend_deltas().map(|delta| delta.io_read_bytes).sum(),
            io_write_bytes: backend_deltas().map(|delta| delta.io_write_bytes).sum(),
        });
        let deltas_by_identity: HashMap<&str, _> = deltas
            .iter()
            .map(|delta| (delta.identity_key.as_str(), delta))
            .collect();
        for process in merged.processes {
            let delta = deltas_by_identity
                .get(
                    process_identity_key(process.identity.pid, process.identity.start_time_ms)
                        .as_str(),
                )
                .copied();
            process_samples.push(ProcessSample {
                sampled_at_ms,
                cpu_time_ms: delta.map_or(0, |delta| delta.cpu_time_ms),
                io_read_bytes: delta.map_or(0, |delta| delta.io_read_bytes),
                io_write_bytes: delta.map_or(0, |delta| delta.io_write_bytes),
                process,
            });
        }
    }

    ResourceMonitorHistoryWithLegacyBuckets {
        read_at_ms,
        window_ms,
        bucket_ms,
        sample_interval_ms: input.sample_interval_ms,
        retained_sample_count: (aggregate_samples.len() + process_samples.len()) as i64,
        buckets: build_buckets(&aggregate_samples, read_at_ms, window_ms, bucket_ms),
        legacy_backend_buckets: build_buckets(
            &legacy_backend_samples,
            read_at_ms,
            window_ms,
            bucket_ms,
        ),
        top_processes: summarize_processes(process_samples),
        health: input.health,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::num::NonZeroU64;

    use serde_json::json;

    use super::*;
    use crate::resource_monitor::desktop_host_channel::record_desktop_host_sample_health::{
        BackgroundBooleanState, DesktopElectronProcessMetric, DesktopElectronProcessType,
        DesktopHostPowerSnapshot, HostPowerSource, HostPowerThermalState,
    };
    use crate::resource_monitor::model::ResourceMonitorProcessSample;
    use crate::resource_monitor::resource_monitor::ResourceMonitorSourceHealth;

    const SERVER_PID: i64 = 100;
    const ELECTRON_PID: i64 = 200;
    const CHILD_PID: i64 = 300;
    /// 2026-06-17T12:00:00.000Z
    const STARTED_AT_MS: i64 = 1_781_697_600_000;

    fn process_sample(pid: i64, ppid: i64, start_time_ms: i64) -> ResourceMonitorProcessSample {
        ResourceMonitorProcessSample {
            pid,
            ppid,
            start_time_ms,
            run_time_ms: 1_000,
            name: format!("process-{pid}"),
            command: format!("process-{pid}"),
            status: "Running".to_string(),
            cpu_percent: 0.0,
            cpu_time_ms: 0,
            resident_bytes: 1_024,
            virtual_bytes: 2_048,
            io_read_bytes: 0,
            io_write_bytes: 0,
            io_semantics: "storage".to_string(),
        }
    }

    fn named(
        mut sample: ResourceMonitorProcessSample,
        name: &str,
        command: &str,
    ) -> ResourceMonitorProcessSample {
        sample.name = name.to_string();
        sample.command = command.to_string();
        sample
    }

    fn snapshot(
        sequence: i64,
        sampled_at_unix_ms: i64,
        child_cpu_time_ms: i64,
        child_write_bytes: i64,
    ) -> ResourceMonitorSnapshotEvent {
        let mut child = named(
            process_sample(CHILD_PID, SERVER_PID, 30),
            "codex",
            "codex app-server",
        );
        child.cpu_time_ms = child_cpu_time_ms;
        child.io_write_bytes = child_write_bytes;
        ResourceMonitorSnapshotEvent {
            version: 3,
            r#type: "snapshot".to_string(),
            sequence,
            sampled_at_unix_ms,
            collection_duration_micros: 100,
            scanned_process_count: 3,
            retained_process_count: 3,
            inaccessible_process_count: 0,
            request_id: None,
            external_processes: None,
            processes: vec![
                process_sample(SERVER_PID, 1, 10),
                named(process_sample(ELECTRON_PID, 1, 20), "electron", "electron"),
                child,
            ],
        }
    }

    fn health() -> ResourceMonitorHealth {
        let source = ResourceMonitorSourceHealth {
            status: "healthy".to_string(),
            last_sample_at: None,
            last_error: None,
        };
        ResourceMonitorHealth {
            native: source.clone(),
            desktop: source,
            sidecar_version: Some("0.1.0".to_string()),
            sidecar_pid: Some(400),
            restart_count: 0,
            collection_duration_micros: 100,
            scanned_process_count: 3,
            retained_process_count: 3,
            inaccessible_process_count: 0,
        }
    }

    fn desktop_snapshot() -> DesktopHostSnapshot {
        let pid = NonZeroU64::new(200).unwrap();
        DesktopHostSnapshot {
            version: 1,
            sequence: 1,
            sampled_at_unix_ms: STARTED_AT_MS + 1_000,
            electron_pid: pid,
            power: DesktopHostPowerSnapshot {
                source: HostPowerSource::ElectronMain,
                idle: BackgroundBooleanState::False,
                idle_seconds: Some(0.0),
                locked: BackgroundBooleanState::False,
                suspended: false,
                on_battery: BackgroundBooleanState::False,
                low_power_mode: BackgroundBooleanState::Unknown,
                thermal_state: HostPowerThermalState::Nominal,
                stale: false,
                updated_at: "2026-06-17T12:00:01.000Z".to_string(),
            },
            speed_limit_percent: None,
            electron_processes: vec![DesktopElectronProcessMetric {
                pid,
                creation_time_ms: 20,
                kind: DesktopElectronProcessType::Browser,
                name: None,
                service_name: None,
                cpu_percent: 999.0,
                cumulative_cpu_seconds: None,
                idle_wakeups_per_second: 999.0,
                working_set_bytes: 999_999,
                peak_working_set_bytes: 999_999,
            }],
            memory_pressure: None,
        }
    }

    fn history(
        read_at_ms: i64,
        window_ms: i64,
        snapshots: Vec<ResourceMonitorSnapshotEvent>,
    ) -> ResourceMonitorHistoryWithLegacyBuckets {
        build_resource_monitor_history(BuildResourceMonitorHistoryInput {
            read_at_ms,
            window_ms,
            bucket_ms: window_ms,
            sample_interval_ms: 1_000,
            server_pid: SERVER_PID,
            sidecar_pid: None,
            desktop_snapshot: None,
            snapshots,
            health: health(),
        })
    }

    fn process(
        history: &ResourceMonitorHistoryWithLegacyBuckets,
        pid: i64,
    ) -> &ResourceMonitorProcessSummary {
        history
            .top_processes
            .iter()
            .find(|process| process.identity.pid == pid)
            .unwrap()
    }

    fn written(history: &ResourceMonitorHistoryWithLegacyBuckets) -> i64 {
        history
            .buckets
            .iter()
            .map(|bucket| bucket.io_write_bytes)
            .sum()
    }

    // TS: "replays native snapshots on demand without applying current Electron metrics"
    #[test]
    fn replays_native_snapshots_without_applying_current_electron_metrics() {
        let history = build_resource_monitor_history(BuildResourceMonitorHistoryInput {
            read_at_ms: STARTED_AT_MS + 2_000,
            window_ms: 10_000,
            bucket_ms: 10_000,
            sample_interval_ms: 1_000,
            server_pid: SERVER_PID,
            sidecar_pid: Some(400),
            desktop_snapshot: Some(desktop_snapshot()),
            snapshots: vec![
                snapshot(1, STARTED_AT_MS, 100, 1_000),
                snapshot(2, STARTED_AT_MS + 1_000, 350, 5_000),
            ],
            health: health(),
        });

        let child = process(&history, CHILD_PID);
        let electron = process(&history, ELECTRON_PID);
        assert_eq!(child.sample_count, 2);
        assert_eq!(child.cpu_time_ms, 250);
        assert_eq!(child.io_write_bytes, 4_000);
        assert_eq!(electron.category, "electron-main");
        assert_eq!(electron.current_rss_bytes, 1_024);
        assert_eq!(written(&history), 4_000);
    }

    // TS: "uses observed RSS for the history-window peak instead of the lifetime process peak"
    #[test]
    fn uses_observed_rss_for_the_history_window_peak() {
        // The native sample has no lifetime peak field, so only the resident sizes carry over.
        let mut first = snapshot(1, STARTED_AT_MS, 100, 1_000);
        first.processes[2].resident_bytes = 2_000;
        let mut second = snapshot(2, STARTED_AT_MS + 1_000, 200, 2_000);
        second.processes[2].resident_bytes = 3_000;

        let history = history(STARTED_AT_MS + 2_000, 10_000, vec![first, second]);

        assert_eq!(process(&history, CHILD_PID).peak_rss_bytes, 3_000);
    }

    // TS: "retains cumulative baselines while a process is absent from an intermediate sample"
    #[test]
    fn retains_cumulative_baselines_while_a_process_is_absent() {
        let mut absent = snapshot(2, STARTED_AT_MS + 1_000, 0, 0);
        absent.processes.retain(|process| process.pid != CHILD_PID);

        let history = history(
            STARTED_AT_MS + 3_000,
            10_000,
            vec![
                snapshot(1, STARTED_AT_MS, 100, 1_000),
                absent,
                snapshot(3, STARTED_AT_MS + 2_000, 350, 5_000),
            ],
        );

        let child = process(&history, CHILD_PID);
        assert_eq!(child.cpu_time_ms, 250);
        assert_eq!(child.io_write_bytes, 4_000);
    }

    // TS: "uses the preceding sample as a baseline without attributing pre-window deltas"
    #[test]
    fn uses_the_preceding_sample_as_a_baseline() {
        let read_at_ms = STARTED_AT_MS + 10_000;
        let history = history(
            read_at_ms,
            5_000,
            vec![
                snapshot(1, STARTED_AT_MS, 100, 1_000),
                snapshot(2, STARTED_AT_MS + 5_000, 600, 6_000),
                snapshot(3, read_at_ms + 1_000, 10_000, 20_000),
            ],
        );

        let child = process(&history, CHILD_PID);
        assert_eq!(child.sample_count, 1);
        assert_eq!(child.cpu_time_ms, 0);
        assert_eq!(child.io_write_bytes, 0);
        assert_eq!(written(&history), 0);
        assert!(
            history
                .buckets
                .iter()
                .all(|bucket| bucket.started_at_ms <= read_at_ms)
        );
    }

    // TS: "prorates a cumulative delta that crosses the history window boundary"
    #[test]
    fn prorates_a_cumulative_delta_that_crosses_the_window_boundary() {
        let history = history(
            STARTED_AT_MS + 10_000,
            5_000,
            vec![
                snapshot(1, STARTED_AT_MS, 100, 1_000),
                snapshot(2, STARTED_AT_MS + 7_500, 850, 8_500),
            ],
        );

        let child = process(&history, CHILD_PID);
        assert_eq!(child.cpu_time_ms, 250);
        assert_eq!(child.io_write_bytes, 2_500);
        assert_eq!(written(&history), 2_500);
    }

    // TS: "replays the Electron root identity recorded with each native sample"
    #[test]
    fn replays_the_electron_root_identity_recorded_with_each_sample() {
        let mut old_electron = snapshot(1, STARTED_AT_MS, 100, 1_000);
        old_electron.external_processes =
            Some(vec![json!({ "pid": ELECTRON_PID, "startTimeMs": 20 })]);
        let mut restarted = snapshot(2, STARTED_AT_MS + 1_000, 200, 2_000);
        restarted.external_processes = Some(vec![json!({ "pid": 201, "startTimeMs": 40 })]);
        restarted
            .processes
            .retain(|process| process.pid != ELECTRON_PID);
        restarted.processes.push(named(
            process_sample(ELECTRON_PID, SERVER_PID, 999),
            "reused",
            "unrelated process",
        ));
        restarted
            .processes
            .push(named(process_sample(201, 1, 40), "electron", "electron"));

        let history = history(STARTED_AT_MS + 2_000, 10_000, vec![old_electron, restarted]);

        let category = |start_time_ms| {
            history
                .top_processes
                .iter()
                .find(|process| {
                    process.identity.pid == ELECTRON_PID
                        && process.identity.start_time_ms == start_time_ms
                })
                .map(|process| process.category.as_str())
        };
        assert_eq!(category(20), Some("electron-main"));
        assert_eq!(category(999), Some("server-child"));
        assert_eq!(process(&history, 201).category, "electron-main");
    }
}
