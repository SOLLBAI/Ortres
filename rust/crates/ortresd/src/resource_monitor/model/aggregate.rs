#![allow(dead_code)]

//! Ported from `apps/server/src/resourceMonitor/Model.ts` lines 353Ã¢â‚¬â€œ613.
//! Uses the shared types/helpers defined in this folder's `mod.rs` (part 1); it does not redefine them.

use std::collections::{HashMap, HashSet};

use super::{
    ELECTRON_IDENTITY_TOLERANCE_MS, GroupCounters, MAX_DELTA_INTERVAL_MS, MergeProcessesInput,
    MergeProcessesResult, ProcessDelta, ProcessState, ResourceMonitorAggregate,
    ResourceMonitorProcess, ResourceMonitorProcessIdentity, apply_lifecycle_counters,
    category_group, delta, electron_category, finite_non_negative, has_electron_ancestor,
    inferred_electron_category, is_electron_descendant, match_electron_metric, order_process_tree,
    process_depths, process_identity_key, synthetic_native_sample,
};

fn aggregate(
    processes: &[ResourceMonitorProcess],
    counters: &GroupCounters,
) -> ResourceMonitorAggregate {
    ResourceMonitorAggregate {
        process_count: processes.len() as i64,
        current_cpu_percent: processes.iter().map(|p| p.cpu_percent).sum(),
        cpu_time_ms: counters.cpu_time_ms,
        current_rss_bytes: processes.iter().map(|p| p.resident_bytes).sum(),
        peak_rss_bytes: processes.iter().map(|p| p.peak_resident_bytes).sum(),
        io_read_bytes: counters.io_read_bytes,
        io_write_bytes: counters.io_write_bytes,
        io_read_bytes_per_second: processes.iter().map(|p| p.io_read_bytes_per_second).sum(),
        io_write_bytes_per_second: processes.iter().map(|p| p.io_write_bytes_per_second).sum(),
        process_starts: counters.process_starts,
        process_exits: counters.process_exits,
    }
}

fn iso_ms(ms: i64) -> String {
    crate::iso::format(ms as f64).unwrap_or_default()
}

pub fn merge_processes(input: MergeProcessesInput) -> MergeProcessesResult {
    let native_processes: &[super::ResourceMonitorProcessSample] = input
        .native_snapshot
        .as_ref()
        .map(|s| s.processes.as_slice())
        .unwrap_or(&[]);
    let electron_metrics: &[super::DesktopElectronProcessMetric] = input
        .desktop_snapshot
        .as_ref()
        .map(|s| s.electron_processes.as_slice())
        .unwrap_or(&[]);

    let native_sampled_at_ms = input.native_snapshot.as_ref().map(|s| s.sampled_at_unix_ms);
    let desktop_sampled_at_ms = input
        .desktop_snapshot
        .as_ref()
        .map(|s| s.sampled_at_unix_ms);
    let sampled_at_ms = match (native_sampled_at_ms, desktop_sampled_at_ms) {
        (Some(n), Some(d)) => n.max(d),
        (Some(n), None) => n,
        (None, Some(d)) => d,
        (None, None) => input.fallback_sampled_at_ms,
    };

    let native_process_pids: HashSet<i64> = native_processes.iter().map(|p| p.pid).collect();
    let mut native_by_pid: HashMap<i64, super::ResourceMonitorProcessSample> = HashMap::new();
    let mut native_order: Vec<i64> = Vec::new();
    for proc_sample in native_processes {
        if !native_by_pid.contains_key(&proc_sample.pid) {
            native_order.push(proc_sample.pid);
        }
        native_by_pid.insert(proc_sample.pid, proc_sample.clone());
    }
    let mut metrics_by_pid: HashMap<i64, super::DesktopElectronProcessMetric> = HashMap::new();
    for metric in electron_metrics {
        let native_process = native_by_pid.get(&metric.pid).cloned();
        if native_process.is_none() {
            let synthetic = synthetic_native_sample(
                metric,
                desktop_sampled_at_ms.unwrap_or(sampled_at_ms),
                input
                    .previous
                    .get(&process_identity_key(metric.pid, metric.creation_time_ms)),
            );
            if !native_by_pid.contains_key(&metric.pid) {
                native_order.push(metric.pid);
            }
            native_by_pid.insert(metric.pid, synthetic);
            metrics_by_pid.insert(metric.pid, metric.clone());
            continue;
        }
        let native_process = match native_process {
            Some(p) => p,
            None => continue,
        };
        if (metric.creation_time_ms - native_process.start_time_ms).abs()
            <= ELECTRON_IDENTITY_TOLERANCE_MS
        {
            metrics_by_pid.insert(metric.pid, metric.clone());
        }
    }
    let processes: Vec<super::ResourceMonitorProcessSample> = native_order
        .iter()
        .filter_map(|pid| native_by_pid.get(pid).cloned())
        .collect();
    let processes_by_pid: HashMap<i64, super::ResourceMonitorProcessSample> =
        processes.iter().map(|p| (p.pid, p.clone())).collect();

    let requested_electron_root_pids: HashSet<i64> =
        input.electron_root_pids.clone().unwrap_or_default();
    let explicit_electron_root_pids: HashSet<i64> = requested_electron_root_pids
        .iter()
        .copied()
        .filter(|pid| {
            let Some(process) = processes_by_pid.get(pid) else {
                return false;
            };
            if let Some(expected_start_time) = input
                .electron_root_start_times
                .as_ref()
                .and_then(|m| m.get(pid))
            {
                return (process.start_time_ms - *expected_start_time).abs()
                    <= ELECTRON_IDENTITY_TOLERANCE_MS;
            }
            if metrics_by_pid.contains_key(pid) {
                return true;
            }
            input.previous.values().any(|previous| {
                previous.process.category == "electron-main"
                    && previous.process.identity.pid == *pid
                    && previous.process.identity.start_time_ms == process.start_time_ms
            })
        })
        .collect();

    let electron_pids: HashSet<i64> = metrics_by_pid
        .keys()
        .copied()
        .chain(explicit_electron_root_pids.iter().copied())
        .collect();
    let mut extra_roots: Vec<i64> = electron_pids
        .iter()
        .copied()
        .filter(|pid| {
            if explicit_electron_root_pids.contains(pid) {
                return false;
            }
            match processes_by_pid.get(pid) {
                None => true,
                Some(process) => !has_electron_ancestor(process, &processes_by_pid, &electron_pids),
            }
        })
        .collect();
    extra_roots.sort_unstable();
    let mut electron_root_pids: Vec<i64> = Vec::new();
    for pid in explicit_electron_root_pids
        .iter()
        .copied()
        .chain(extra_roots)
    {
        if !electron_root_pids.contains(&pid) {
            electron_root_pids.push(pid);
        }
    }
    let root_pids: Vec<i64> = std::iter::once(input.server_pid)
        .chain(electron_root_pids.iter().copied())
        .collect();
    let roots: HashSet<i64> = root_pids.iter().copied().collect();
    let depths = process_depths(&processes, &roots);
    let mut children_by_parent: HashMap<i64, Vec<i64>> = HashMap::new();
    for process in &processes {
        children_by_parent
            .entry(process.ppid)
            .or_default()
            .push(process.pid);
    }

    let mut next_previous: HashMap<String, ProcessState> = HashMap::new();
    let mut process_deltas: Vec<ProcessDelta> = Vec::new();
    let normalized: Vec<ResourceMonitorProcess> = processes
        .iter()
        .map(|process| {
            let identity_key = process_identity_key(process.pid, process.start_time_ms);
            let previous = input.previous.get(&identity_key);
            let counter_sampled_at_ms = if native_process_pids.contains(&process.pid) {
                native_sampled_at_ms.unwrap_or(sampled_at_ms)
            } else {
                desktop_sampled_at_ms.unwrap_or(sampled_at_ms)
            };
            let elapsed_ms = previous
                .map(|prev| counter_sampled_at_ms - prev.sampled_at_ms)
                .unwrap_or(0);
            let cpu_time_delta = previous
                .map(|prev| delta(process.cpu_time_ms, prev.process.cpu_time_ms, elapsed_ms))
                .unwrap_or(0);
            let io_read_delta = previous
                .map(|prev| {
                    delta(
                        process.io_read_bytes,
                        prev.process.io_read_bytes,
                        elapsed_ms,
                    )
                })
                .unwrap_or(0);
            let io_write_delta = previous
                .map(|prev| {
                    delta(
                        process.io_write_bytes,
                        prev.process.io_write_bytes,
                        elapsed_ms,
                    )
                })
                .unwrap_or(0);

            let electron_metric = match_electron_metric(process, &metrics_by_pid);
            let category: String = if process.pid == input.server_pid {
                "server".to_string()
            } else if input.sidecar_pid == Some(process.pid) {
                "resource-monitor".to_string()
            } else if explicit_electron_root_pids.contains(&process.pid) {
                "electron-main".to_string()
            } else if let Some(metric) = electron_metric {
                electron_category(metric)
            } else if is_electron_descendant(
                process.pid,
                &processes_by_pid,
                &electron_pids,
                input.server_pid,
            ) {
                inferred_electron_category(process)
            } else {
                "server-child".to_string()
            };

            let first_seen_at = previous
                .map(|p| p.process.first_seen_at.clone())
                .unwrap_or_else(|| iso_ms(sampled_at_ms));
            let preserve_previous_rates = !input.update_previous && previous.is_some();
            let cpu_percent = if preserve_previous_rates {
                previous.map(|p| p.process.cpu_percent).unwrap_or(0.0)
            } else if previous.is_some() && elapsed_ms > 0 && elapsed_ms <= MAX_DELTA_INTERVAL_MS {
                (cpu_time_delta as f64 / elapsed_ms as f64) * 100.0
            } else {
                finite_non_negative(process.cpu_percent)
            };

            let mut child_pids = children_by_parent
                .get(&process.pid)
                .cloned()
                .unwrap_or_default();
            child_pids.sort_unstable();

            let normalized_process = ResourceMonitorProcess {
                identity: ResourceMonitorProcessIdentity {
                    pid: process.pid,
                    start_time_ms: process.start_time_ms,
                },
                ppid: process.ppid,
                child_pids,
                depth: depths.get(&process.pid).copied().unwrap_or(0),
                // The OS calls every renderer the same; the desktop names what each one draws.
                name: electron_metric
                    .filter(|m| m.r#type == "Tab")
                    .and_then(|m| m.name.clone())
                    .unwrap_or_else(|| process.name.clone()),
                command: process.command.clone(),
                status: process.status.clone(),
                category: category.clone(),
                electron_type: electron_metric.map(|m| m.r#type.clone()),
                electron_service_name: electron_metric.and_then(|m| m.service_name.clone()),
                cpu_percent: finite_non_negative(cpu_percent),
                cpu_time_ms: process.cpu_time_ms,
                resident_bytes: process.resident_bytes,
                peak_resident_bytes: process
                    .resident_bytes
                    .max(
                        electron_metric
                            .map(|m| m.peak_working_set_bytes)
                            .unwrap_or(0),
                    )
                    .max(previous.map(|p| p.process.peak_resident_bytes).unwrap_or(0)),
                virtual_bytes: process.virtual_bytes,
                io_read_bytes: process.io_read_bytes,
                io_write_bytes: process.io_write_bytes,
                io_read_bytes_per_second: if preserve_previous_rates {
                    previous
                        .map(|p| p.process.io_read_bytes_per_second)
                        .unwrap_or(0.0)
                } else if elapsed_ms > 0 {
                    finite_non_negative((io_read_delta as f64 * 1_000.0) / elapsed_ms as f64)
                } else {
                    0.0
                },
                io_write_bytes_per_second: if preserve_previous_rates {
                    previous
                        .map(|p| p.process.io_write_bytes_per_second)
                        .unwrap_or(0.0)
                } else if elapsed_ms > 0 {
                    finite_non_negative((io_write_delta as f64 * 1_000.0) / elapsed_ms as f64)
                } else {
                    0.0
                },
                io_semantics: process.io_semantics.clone(),
                idle_wakeups_per_second: electron_metric.map(|m| m.idle_wakeups_per_second),
                run_time_ms: process.run_time_ms,
                first_seen_at,
                last_seen_at: iso_ms(sampled_at_ms),
            };

            next_previous.insert(
                identity_key.clone(),
                ProcessState {
                    process: normalized_process.clone(),
                    sampled_at_ms: counter_sampled_at_ms,
                },
            );
            process_deltas.push(ProcessDelta {
                identity_key: identity_key.clone(),
                category: category.clone(),
                cpu_time_ms: cpu_time_delta,
                io_read_bytes: io_read_delta,
                io_write_bytes: io_write_delta,
            });
            normalized_process
        })
        .collect();

    let ordered = order_process_tree(&normalized, &root_pids);
    let counters = if input.update_previous && input.accumulate_counters != Some(false) {
        apply_lifecycle_counters(
            &input.counters,
            &process_deltas,
            &next_previous,
            &input.previous,
        )
    } else {
        input.counters.clone()
    };
    let backend_processes: Vec<ResourceMonitorProcess> = ordered
        .iter()
        .filter(|p| category_group(&p.category) == "backend")
        .cloned()
        .collect();
    let electron_processes: Vec<ResourceMonitorProcess> = ordered
        .iter()
        .filter(|p| category_group(&p.category) == "electron")
        .cloned()
        .collect();
    let monitor_processes: Vec<ResourceMonitorProcess> = ordered
        .iter()
        .filter(|p| category_group(&p.category) == "monitor")
        .cloned()
        .collect();

    MergeProcessesResult {
        sampled_at_ms,
        previous: if input.update_previous {
            next_previous
        } else {
            input.previous.clone()
        },
        counters: counters.clone(),
        groups: super::ResourceMonitorGroups {
            backend: aggregate(&backend_processes, &counters.backend),
            electron: aggregate(&electron_processes, &counters.electron),
            monitor: aggregate(&monitor_processes, &counters.monitor),
            all_t3: aggregate(&ordered, &counters.all_t3),
        },
        deltas: process_deltas,
        processes: ordered,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::resource_monitor::model::{
        DesktopElectronProcessMetric, DesktopHostSnapshot, ResourceMonitorProcessSample,
        ResourceMonitorSnapshotEvent, empty_monitor_counters,
    };
    use pretty_assertions::assert_eq;

    const SERVER_PID: i64 = 100;
    fn base_time_ms() -> i64 {
        jiff::Timestamp::from_millisecond(1_781_697_600_000)
            .map(|_| 1_781_697_600_000)
            .unwrap_or(0)
    }
    // 2026-06-17T12:00:00.000Z epoch ms is computed in the helper below instead of a literal.
    fn base() -> i64 {
        jiff::Timestamp::from_millisecond(1_781_697_600_000)
            .unwrap()
            .as_millisecond()
    }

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

    fn native_snapshot(
        sampled_at_unix_ms: i64,
        processes: Vec<ResourceMonitorProcessSample>,
    ) -> ResourceMonitorSnapshotEvent {
        native_snapshot_seq(sampled_at_unix_ms, processes, 1)
    }
    fn native_snapshot_seq(
        sampled_at_unix_ms: i64,
        processes: Vec<ResourceMonitorProcessSample>,
        sequence: i64,
    ) -> ResourceMonitorSnapshotEvent {
        let n = processes.len() as i64;
        ResourceMonitorSnapshotEvent {
            version: 3,
            r#type: "snapshot".to_string(),
            sequence,
            sampled_at_unix_ms,
            collection_duration_micros: 250,
            scanned_process_count: n,
            retained_process_count: n,
            inaccessible_process_count: 0,
            request_id: None,
            external_processes: None,
            processes,
        }
    }

    fn electron_metric(pid: i64, creation_time_ms: i64, ty: &str) -> DesktopElectronProcessMetric {
        DesktopElectronProcessMetric {
            pid,
            creation_time_ms,
            r#type: ty.to_string(),
            name: None,
            service_name: None,
            cpu_percent: 0.0,
            cumulative_cpu_seconds: None,
            idle_wakeups_per_second: 0.0,
            working_set_bytes: 1_024,
            peak_working_set_bytes: 2_048,
        }
    }

    fn desktop_snapshot(
        sampled_at_unix_ms: i64,
        electron_processes: Vec<DesktopElectronProcessMetric>,
    ) -> DesktopHostSnapshot {
        DesktopHostSnapshot {
            sampled_at_unix_ms,
            electron_processes,
        }
    }

    fn merge(
        native: ResourceMonitorSnapshotEvent,
        desktop: Option<DesktopHostSnapshot>,
        previous: Option<MergeProcessesResult>,
        sidecar_pid: Option<i64>,
    ) -> MergeProcessesResult {
        merge_processes(MergeProcessesInput {
            server_pid: SERVER_PID,
            sidecar_pid,
            fallback_sampled_at_ms: native.sampled_at_unix_ms,
            native_snapshot: Some(native),
            desktop_snapshot: desktop,
            electron_root_pids: None,
            electron_root_start_times: None,
            previous: previous
                .as_ref()
                .map(|p| p.previous.clone())
                .unwrap_or_default(),
            counters: previous
                .as_ref()
                .map(|p| p.counters.clone())
                .unwrap_or_else(empty_monitor_counters),
            update_previous: true,
            accumulate_counters: None,
        })
    }

    #[test]
    fn builds_complete_descendant_depths_and_isolates_monitor_overhead() {
        let base = base();
        let result = merge(
            native_snapshot(
                base,
                vec![
                    process_sample(100, 1, 1_000),
                    process_sample(200, 100, 2_000),
                    process_sample(201, 200, 3_000),
                    process_sample(202, 201, 4_000),
                    process_sample(900, 100, 5_000),
                ],
            ),
            None,
            None,
            Some(900),
        );
        let got: Vec<(i64, i64)> = result
            .processes
            .iter()
            .map(|p| (p.identity.pid, p.depth))
            .collect();
        assert_eq!(got, vec![(100, 0), (200, 1), (201, 2), (202, 3), (900, 1)]);
        assert_eq!(
            result
                .processes
                .iter()
                .find(|p| p.identity.pid == 900)
                .map(|p| p.category.as_str()),
            Some("resource-monitor")
        );
        assert_eq!(result.groups.backend.process_count, 4);
        assert_eq!(result.groups.monitor.process_count, 1);
        assert_eq!(result.groups.monitor.process_starts, 1);
        assert_eq!(result.groups.all_t3.process_starts, 5);
    }

    #[test]
    fn deduplicates_electron_metrics_and_classifies_descendants() {
        let base = base();
        let electron_start = 10_000;
        let mut m1 = electron_metric(300, electron_start + 500, "Browser");
        m1.name = Some("electron".to_string());
        let mut m2 = electron_metric(301, electron_start + 500, "Utility");
        m2.name = Some("network-service".to_string());
        let result = merge(
            native_snapshot(
                base,
                vec![
                    process_sample(100, 1, 1_000),
                    process_sample(300, 1, electron_start),
                    process_sample(301, 300, electron_start + 1),
                ],
            ),
            Some(desktop_snapshot(base, vec![m1, m2])),
            None,
            None,
        );
        assert_eq!(
            result
                .processes
                .iter()
                .filter(|p| p.identity.pid == 300)
                .count(),
            1
        );
        assert_eq!(
            result
                .processes
                .iter()
                .find(|p| p.identity.pid == 300)
                .map(|p| p.category.as_str()),
            Some("electron-main")
        );
        assert_eq!(
            result
                .processes
                .iter()
                .find(|p| p.identity.pid == 301)
                .map(|p| p.category.as_str()),
            Some("electron-utility")
        );
        assert_eq!(
            result
                .processes
                .iter()
                .find(|p| p.identity.pid == 301)
                .map(|p| p.depth),
            Some(1)
        );
        assert_eq!(result.groups.electron.process_count, 2);
    }

    #[test]
    fn keeps_backend_descendants_out_of_desktop_totals() {
        let base = base();
        let mut samples = vec![
            process_sample(300, 1, 1_000),
            process_sample(100, 300, 2_000),
            process_sample(200, 100, 3_000),
            process_sample(201, 200, 4_000),
            process_sample(301, 300, 3_000),
            process_sample(900, 100, 3_000),
        ];
        samples[0].cpu_percent = 2.0;
        samples[1].cpu_percent = 5.0;
        samples[2].cpu_percent = 400.0;
        samples[3].cpu_percent = 100.0;
        samples[4].cpu_percent = 3.0;
        samples[5].cpu_percent = 1.0;
        let desktop = desktop_snapshot(base, vec![electron_metric(300, 1_000, "Browser")]);
        let first = merge(
            native_snapshot(base, samples.clone()),
            Some(desktop.clone()),
            None,
            Some(900),
        );
        let next_samples: Vec<_> = samples
            .iter()
            .map(|s| {
                let mut c = s.clone();
                c.cpu_time_ms = (s.cpu_percent as i64) * 10;
                c.io_read_bytes = (s.cpu_percent as i64) * 100;
                c.io_write_bytes = (s.cpu_percent as i64) * 200;
                c
            })
            .collect();
        let result = merge(
            native_snapshot_seq(base + 1_000, next_samples, 2),
            Some(desktop),
            Some(first),
            Some(900),
        );
        assert_eq!(
            result
                .processes
                .iter()
                .find(|p| p.identity.pid == 200)
                .map(|p| p.category.as_str()),
            Some("server-child")
        );
        assert_eq!(
            result
                .processes
                .iter()
                .find(|p| p.identity.pid == 201)
                .map(|p| p.category.as_str()),
            Some("server-child")
        );
        assert_eq!(result.groups.backend.process_count, 3);
        assert_eq!(result.groups.backend.current_cpu_percent, 505.0);
        assert_eq!(result.groups.backend.cpu_time_ms, 5_050);
        assert_eq!(result.groups.backend.current_rss_bytes, 3_072);
        assert_eq!(result.groups.backend.io_read_bytes, 50_500);
        assert_eq!(result.groups.backend.io_write_bytes, 101_000);
        assert_eq!(result.groups.backend.process_starts, 3);
        assert_eq!(result.groups.electron.process_count, 2);
        assert_eq!(result.groups.electron.current_cpu_percent, 5.0);
        assert_eq!(result.groups.electron.cpu_time_ms, 50);
        assert_eq!(result.groups.electron.current_rss_bytes, 2_048);
        assert_eq!(result.groups.electron.io_read_bytes, 500);
        assert_eq!(result.groups.electron.io_write_bytes, 1_000);
        assert_eq!(result.groups.electron.process_starts, 2);
        assert_eq!(result.groups.monitor.process_count, 1);
        assert_eq!(result.groups.all_t3.current_cpu_percent, 511.0);
        assert_eq!(result.groups.all_t3.current_rss_bytes, 6_144);
    }

    #[test]
    fn ignores_stale_electron_metrics_after_pid_reuse() {
        let base = base();
        let result = merge(
            native_snapshot(
                base,
                vec![
                    process_sample(100, 1, 1_000),
                    process_sample(300, 100, 50_000),
                ],
            ),
            Some(desktop_snapshot(
                base,
                vec![electron_metric(300, 10_000, "Browser")],
            )),
            None,
            None,
        );
        assert_eq!(
            result
                .processes
                .iter()
                .find(|p| p.identity.pid == 300)
                .map(|p| p.category.as_str()),
            Some("server-child")
        );
        assert_eq!(result.groups.electron.process_count, 0);
    }

    #[test]
    fn derives_cumulative_cpu_time_for_synthetic_electron_only_processes() {
        let base = base();
        let mut metric = electron_metric(300, 10_000, "Browser");
        metric.cpu_percent = 50.0;
        let first = merge(
            native_snapshot(base, vec![process_sample(100, 1, 1_000)]),
            Some(desktop_snapshot(base, vec![metric.clone()])),
            None,
            None,
        );
        let second = merge(
            native_snapshot_seq(base + 1_000, vec![process_sample(100, 1, 1_000)], 2),
            Some(desktop_snapshot(base + 1_000, vec![metric])),
            Some(first),
            None,
        );
        assert_eq!(
            second
                .processes
                .iter()
                .find(|p| p.identity.pid == 300)
                .map(|p| p.cpu_time_ms),
            Some(500)
        );
        assert_eq!(second.groups.electron.cpu_time_ms, 500);
    }

    #[test]
    fn uses_native_timestamp_for_native_cumulative_counter_deltas() {
        let base = base();
        let mut p1 = process_sample(100, 1, 1_000);
        p1.cpu_time_ms = 1_000;
        let first = merge(
            native_snapshot(base, vec![p1]),
            Some(desktop_snapshot(base + 10_000, vec![])),
            None,
            None,
        );
        let mut p2 = process_sample(100, 1, 1_000);
        p2.cpu_time_ms = 1_500;
        let second = merge_processes(MergeProcessesInput {
            server_pid: SERVER_PID,
            sidecar_pid: None,
            fallback_sampled_at_ms: base + 1_000,
            native_snapshot: Some(native_snapshot_seq(base + 1_000, vec![p2], 2)),
            desktop_snapshot: Some(desktop_snapshot(base + 11_000, vec![])),
            electron_root_pids: None,
            electron_root_start_times: None,
            previous: first.previous.clone(),
            counters: first.counters.clone(),
            update_previous: true,
            accumulate_counters: None,
        });
        assert_eq!(second.processes[0].cpu_percent, 50.0);
        assert_eq!(second.groups.backend.cpu_time_ms, 500);
    }

    #[test]
    fn does_not_advance_synthetic_cpu_time_when_reusing_same_desktop_sample() {
        let base = base();
        let mut metric = electron_metric(300, 10_000, "Browser");
        metric.cpu_percent = 50.0;
        let first = merge(
            native_snapshot(base, vec![process_sample(100, 1, 1_000)]),
            Some(desktop_snapshot(base, vec![metric.clone()])),
            None,
            None,
        );
        let second = merge(
            native_snapshot_seq(base + 1_000, vec![process_sample(100, 1, 1_000)], 2),
            Some(desktop_snapshot(base, vec![metric])),
            Some(first),
            None,
        );
        assert_eq!(
            second
                .processes
                .iter()
                .find(|p| p.identity.pid == 300)
                .map(|p| p.cpu_time_ms),
            Some(0)
        );
        assert_eq!(second.groups.electron.cpu_time_ms, 0);
    }

    #[test]
    fn does_not_apply_explicit_electron_root_to_a_reused_pid() {
        let base = base();
        let first = merge_processes(MergeProcessesInput {
            server_pid: SERVER_PID,
            sidecar_pid: None,
            electron_root_pids: Some([300].into_iter().collect()),
            fallback_sampled_at_ms: base,
            native_snapshot: Some(native_snapshot(
                base,
                vec![
                    process_sample(100, 1, 1_000),
                    process_sample(300, 1, 10_000),
                ],
            )),
            desktop_snapshot: Some(desktop_snapshot(
                base,
                vec![electron_metric(300, 10_000, "Browser")],
            )),
            electron_root_start_times: None,
            previous: HashMap::new(),
            counters: empty_monitor_counters(),
            update_previous: true,
            accumulate_counters: None,
        });
        let reused = merge_processes(MergeProcessesInput {
            server_pid: SERVER_PID,
            sidecar_pid: None,
            electron_root_pids: Some([300].into_iter().collect()),
            fallback_sampled_at_ms: base + 1_000,
            native_snapshot: Some(native_snapshot_seq(
                base + 1_000,
                vec![
                    process_sample(100, 1, 1_000),
                    process_sample(300, 100, 20_000),
                ],
                2,
            )),
            desktop_snapshot: None,
            electron_root_start_times: None,
            previous: first.previous.clone(),
            counters: first.counters.clone(),
            update_previous: true,
            accumulate_counters: None,
        });
        assert_eq!(
            reused
                .processes
                .iter()
                .find(|p| p.identity.pid == 300)
                .map(|p| p.category.as_str()),
            Some("server-child")
        );
        assert_eq!(reused.groups.electron.process_count, 0);
    }

    #[test]
    fn derives_rates_from_cumulative_counters_and_preserves_io_semantics() {
        let base = base();
        let mut p1 = process_sample(100, 1, 1_000);
        p1.cpu_time_ms = 1_000;
        p1.io_read_bytes = 10_000;
        p1.io_write_bytes = 20_000;
        p1.io_semantics = "all-io".to_string();
        let first = merge(native_snapshot(base, vec![p1]), None, None, None);
        let mut p2 = process_sample(100, 1, 1_000);
        p2.cpu_time_ms = 1_250;
        p2.io_read_bytes = 12_000;
        p2.io_write_bytes = 23_000;
        p2.io_semantics = "all-io".to_string();
        let second = merge(
            native_snapshot_seq(base + 1_000, vec![p2], 2),
            None,
            Some(first),
            None,
        );
        let server = &second.processes[0];
        assert_eq!(server.cpu_percent, 25.0);
        assert_eq!(server.io_read_bytes_per_second, 2_000.0);
        assert_eq!(server.io_write_bytes_per_second, 3_000.0);
        assert_eq!(server.io_semantics, "all-io");
        assert_eq!(second.groups.backend.cpu_time_ms, 250);
        assert_eq!(second.groups.backend.io_read_bytes, 2_000);
        assert_eq!(second.groups.backend.io_write_bytes, 3_000);
    }

    #[test]
    fn preserves_native_rates_while_applying_a_desktop_only_update() {
        let base = base();
        let mut p1 = process_sample(100, 1, 1_000);
        p1.cpu_time_ms = 1_000;
        p1.io_read_bytes = 10_000;
        p1.io_write_bytes = 20_000;
        let first = merge(native_snapshot(base, vec![p1]), None, None, None);
        let mut p2 = process_sample(100, 1, 1_000);
        p2.cpu_time_ms = 1_250;
        p2.io_read_bytes = 12_000;
        p2.io_write_bytes = 23_000;
        let second = merge(
            native_snapshot_seq(base + 1_000, vec![p2.clone()], 2),
            None,
            Some(first),
            None,
        );
        let desktop_only = merge_processes(MergeProcessesInput {
            server_pid: SERVER_PID,
            sidecar_pid: None,
            fallback_sampled_at_ms: base + 1_000,
            native_snapshot: Some(native_snapshot_seq(base + 1_000, vec![p2], 2)),
            desktop_snapshot: Some(desktop_snapshot(base + 1_500, vec![])),
            electron_root_pids: None,
            electron_root_start_times: None,
            previous: second.previous.clone(),
            counters: second.counters.clone(),
            update_previous: false,
            accumulate_counters: None,
        });
        assert_eq!(desktop_only.processes[0].cpu_percent, 25.0);
        assert_eq!(desktop_only.processes[0].io_read_bytes_per_second, 2_000.0);
        assert_eq!(desktop_only.processes[0].io_write_bytes_per_second, 3_000.0);
        assert_eq!(desktop_only.sampled_at_ms, base + 1_500);
    }

    #[test]
    fn resets_deltas_when_counters_decrease_or_sampling_gap_is_unsafe() {
        let base = base();
        let mut p1 = process_sample(100, 1, 1_000);
        p1.cpu_time_ms = 1_000;
        p1.io_read_bytes = 10_000;
        p1.io_write_bytes = 20_000;
        let first = merge(native_snapshot(base, vec![p1]), None, None, None);
        let decreased = merge(
            native_snapshot_seq(
                base + 1_000,
                vec![{
                    let mut p = process_sample(100, 1, 1_000);
                    p.cpu_time_ms = 100;
                    p.io_read_bytes = 100;
                    p.io_write_bytes = 200;
                    p
                }],
                2,
            ),
            None,
            Some(first),
            None,
        );
        assert_eq!(decreased.processes[0].cpu_percent, 0.0);
        assert_eq!(decreased.processes[0].io_read_bytes_per_second, 0.0);
        assert_eq!(decreased.processes[0].io_write_bytes_per_second, 0.0);
        let delayed = merge(
            native_snapshot_seq(
                base + 90_000,
                vec![{
                    let mut p = process_sample(100, 1, 1_000);
                    p.cpu_time_ms = 10_000;
                    p.io_read_bytes = 100_000;
                    p.io_write_bytes = 200_000;
                    p
                }],
                3,
            ),
            None,
            Some(decreased),
            None,
        );
        assert_eq!(delayed.processes[0].cpu_percent, 0.0);
        assert_eq!(delayed.groups.backend.cpu_time_ms, 0);
        assert_eq!(delayed.groups.backend.io_read_bytes, 0);
        assert_eq!(delayed.groups.backend.io_write_bytes, 0);
    }

    #[test]
    fn treats_reused_pids_as_an_exit_plus_a_new_process() {
        let base = base();
        let first = merge(
            native_snapshot(
                base,
                vec![
                    process_sample(100, 1, 1_000),
                    process_sample(200, 100, 2_000),
                ],
            ),
            None,
            None,
            None,
        );
        let mut reused_sample = process_sample(200, 100, 9_000);
        reused_sample.cpu_time_ms = 999;
        reused_sample.io_read_bytes = 999;
        reused_sample.io_write_bytes = 999;
        let second = merge(
            native_snapshot_seq(
                base + 1_000,
                vec![process_sample(100, 1, 1_000), reused_sample],
                2,
            ),
            None,
            Some(first),
            None,
        );
        let reused = second
            .processes
            .iter()
            .find(|p| p.identity.pid == 200)
            .expect("reused");
        assert_eq!(reused.identity.start_time_ms, 9_000);
        assert_eq!(reused.cpu_percent, 0.0);
        assert_eq!(reused.io_read_bytes_per_second, 0.0);
        assert_eq!(second.groups.backend.process_starts, 3);
        assert_eq!(second.groups.backend.process_exits, 1);
    }

    #[test]
    fn a_renderer_takes_the_name_the_desktop_gives_it() {
        let base = base();
        let mut tab = electron_metric(200, 2_000, "Tab");
        tab.name = Some("preview-tab".to_string());
        let result = merge(
            native_snapshot(
                base,
                vec![
                    process_sample(100, 1, 1_000),
                    process_sample(200, 100, 2_000),
                ],
            ),
            Some(desktop_snapshot(base, vec![tab])),
            None,
            None,
        );
        let renderer = result.processes.iter().find(|p| p.identity.pid == 200);
        assert_eq!(renderer.map(|p| p.name.as_str()), Some("preview-tab"));
    }
}
