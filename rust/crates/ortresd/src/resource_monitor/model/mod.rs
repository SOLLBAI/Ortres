#![allow(dead_code)]

//! Resource monitor process model, part 1, ported from
//! `apps/server/src/resourceMonitor/Model.ts` lines 1â€“352.
//!
//! The resource-monitor contract types are not generated in `ortres-types`; the local structs
//! below mirror the fields these shared types and helpers read.

use std::collections::{HashMap, HashSet, VecDeque};

use serde::{Deserialize, Serialize};

pub mod aggregate;

pub const MAX_DELTA_INTERVAL_MS: i64 = 30_000;
pub const ELECTRON_IDENTITY_TOLERANCE_MS: i64 = 2_000;

pub type ResourceMonitorProcessCategory = String;
pub type ResourceMonitorIoSemantics = String;
pub type DesktopElectronProcessType = String;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceMonitorProcessIdentity {
    pub pid: i64,
    pub start_time_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceMonitorProcessSample {
    pub pid: i64,
    pub ppid: i64,
    pub start_time_ms: i64,
    pub run_time_ms: i64,
    pub name: String,
    pub command: String,
    pub status: String,
    pub cpu_percent: f64,
    pub cpu_time_ms: i64,
    pub resident_bytes: i64,
    pub virtual_bytes: i64,
    pub io_read_bytes: i64,
    pub io_write_bytes: i64,
    pub io_semantics: ResourceMonitorIoSemantics,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopElectronProcessMetric {
    pub pid: i64,
    pub creation_time_ms: i64,
    #[serde(rename = "type")]
    pub r#type: DesktopElectronProcessType,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub service_name: Option<String>,
    pub cpu_percent: f64,
    #[serde(default)]
    pub cumulative_cpu_seconds: Option<f64>,
    pub idle_wakeups_per_second: f64,
    pub working_set_bytes: i64,
    pub peak_working_set_bytes: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceMonitorSnapshotEvent {
    pub version: i64,
    #[serde(rename = "type")]
    pub r#type: String,
    pub sequence: i64,
    pub sampled_at_unix_ms: i64,
    pub collection_duration_micros: i64,
    pub scanned_process_count: i64,
    pub retained_process_count: i64,
    pub inaccessible_process_count: i64,
    #[serde(default)]
    pub request_id: Option<String>,
    #[serde(default)]
    pub external_processes: Option<Vec<serde_json::Value>>,
    pub processes: Vec<ResourceMonitorProcessSample>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopHostSnapshot {
    pub sampled_at_unix_ms: i64,
    pub electron_processes: Vec<DesktopElectronProcessMetric>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceMonitorProcess {
    pub identity: ResourceMonitorProcessIdentity,
    pub ppid: i64,
    pub child_pids: Vec<i64>,
    pub depth: i64,
    pub name: String,
    pub command: String,
    pub status: String,
    pub category: ResourceMonitorProcessCategory,
    #[serde(default)]
    pub electron_type: Option<DesktopElectronProcessType>,
    #[serde(default)]
    pub electron_service_name: Option<String>,
    pub cpu_percent: f64,
    pub cpu_time_ms: i64,
    pub resident_bytes: i64,
    pub peak_resident_bytes: i64,
    pub virtual_bytes: i64,
    pub io_read_bytes: i64,
    pub io_write_bytes: i64,
    pub io_read_bytes_per_second: f64,
    pub io_write_bytes_per_second: f64,
    pub io_semantics: ResourceMonitorIoSemantics,
    #[serde(default)]
    pub idle_wakeups_per_second: Option<f64>,
    pub run_time_ms: i64,
    pub first_seen_at: String,
    pub last_seen_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceMonitorAggregate {
    pub process_count: i64,
    pub current_cpu_percent: f64,
    pub cpu_time_ms: i64,
    pub current_rss_bytes: i64,
    pub peak_rss_bytes: i64,
    pub io_read_bytes: i64,
    pub io_write_bytes: i64,
    pub io_read_bytes_per_second: f64,
    pub io_write_bytes_per_second: f64,
    pub process_starts: i64,
    pub process_exits: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceMonitorGroups {
    pub backend: ResourceMonitorAggregate,
    pub electron: ResourceMonitorAggregate,
    pub monitor: ResourceMonitorAggregate,
    #[serde(rename = "allT3")]
    pub all_t3: ResourceMonitorAggregate,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProcessState {
    pub process: ResourceMonitorProcess,
    pub sampled_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupCounters {
    pub cpu_time_ms: i64,
    pub io_read_bytes: i64,
    pub io_write_bytes: i64,
    pub process_starts: i64,
    pub process_exits: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorCounters {
    pub backend: GroupCounters,
    pub electron: GroupCounters,
    pub monitor: GroupCounters,
    pub all_t3: GroupCounters,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessDelta {
    pub identity_key: String,
    pub category: ResourceMonitorProcessCategory,
    pub cpu_time_ms: i64,
    pub io_read_bytes: i64,
    pub io_write_bytes: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MergeProcessesInput {
    pub server_pid: i64,
    pub sidecar_pid: Option<i64>,
    pub fallback_sampled_at_ms: i64,
    pub native_snapshot: Option<ResourceMonitorSnapshotEvent>,
    pub desktop_snapshot: Option<DesktopHostSnapshot>,
    pub electron_root_pids: Option<HashSet<i64>>,
    pub electron_root_start_times: Option<HashMap<i64, i64>>,
    pub previous: HashMap<String, ProcessState>,
    pub counters: MonitorCounters,
    pub update_previous: bool,
    pub accumulate_counters: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MergeProcessesResult {
    pub sampled_at_ms: i64,
    pub processes: Vec<ResourceMonitorProcess>,
    pub previous: HashMap<String, ProcessState>,
    pub counters: MonitorCounters,
    pub groups: ResourceMonitorGroups,
    pub deltas: Vec<ProcessDelta>,
}

pub fn empty_group_counters() -> GroupCounters {
    GroupCounters {
        cpu_time_ms: 0,
        io_read_bytes: 0,
        io_write_bytes: 0,
        process_starts: 0,
        process_exits: 0,
    }
}

pub fn empty_monitor_counters() -> MonitorCounters {
    MonitorCounters {
        backend: empty_group_counters(),
        electron: empty_group_counters(),
        monitor: empty_group_counters(),
        all_t3: empty_group_counters(),
    }
}

pub fn process_identity_key(pid: i64, start_time_ms: i64) -> String {
    format!("{pid}:{start_time_ms}")
}

pub fn finite_non_negative(value: f64) -> f64 {
    if value.is_finite() {
        value.max(0.0)
    } else {
        0.0
    }
}

pub fn category_group(category: &str) -> &'static str {
    if category == "resource-monitor" {
        return "monitor";
    }
    if category.starts_with("electron-") {
        return "electron";
    }
    "backend"
}

pub fn electron_category(metric: &DesktopElectronProcessMetric) -> ResourceMonitorProcessCategory {
    match metric.r#type.as_str() {
        "Browser" => "electron-main",
        "Tab" => "electron-renderer",
        "GPU" => "electron-gpu",
        _ => "electron-utility",
    }
    .to_string()
}

pub fn inferred_electron_category(
    process: &ResourceMonitorProcessSample,
) -> ResourceMonitorProcessCategory {
    let command = process.command.to_lowercase();
    if command.contains("--type=renderer") {
        return "electron-renderer".to_string();
    }
    if command.contains("--type=gpu-process") {
        return "electron-gpu".to_string();
    }
    "electron-utility".to_string()
}

pub fn match_electron_metric<'a>(
    process: &ResourceMonitorProcessSample,
    metrics_by_pid: &'a HashMap<i64, DesktopElectronProcessMetric>,
) -> Option<&'a DesktopElectronProcessMetric> {
    let metric = metrics_by_pid.get(&process.pid)?;
    ((metric.creation_time_ms - process.start_time_ms).abs() <= ELECTRON_IDENTITY_TOLERANCE_MS)
        .then_some(metric)
}

pub fn synthetic_native_sample(
    metric: &DesktopElectronProcessMetric,
    sampled_at_ms: i64,
    previous: Option<&ProcessState>,
) -> ResourceMonitorProcessSample {
    let cpu_time_ms = match metric.cumulative_cpu_seconds {
        Some(seconds) => (seconds * 1_000.0).round().max(0.0) as i64,
        None => match previous {
            Some(previous) => {
                previous.process.cpu_time_ms
                    + (((sampled_at_ms - previous.sampled_at_ms) as f64 * metric.cpu_percent)
                        / 100.0)
                        .max(0.0) as i64
            }
            None => 0,
        },
    };
    let name = metric
        .name
        .clone()
        .or_else(|| metric.service_name.clone())
        .unwrap_or_else(|| metric.r#type.clone());
    ResourceMonitorProcessSample {
        pid: metric.pid,
        ppid: 0,
        start_time_ms: metric.creation_time_ms,
        run_time_ms: (sampled_at_ms - metric.creation_time_ms).max(0),
        name: name.clone(),
        command: name,
        status: "Running".to_string(),
        cpu_percent: metric.cpu_percent,
        cpu_time_ms,
        resident_bytes: metric.working_set_bytes,
        virtual_bytes: 0,
        io_read_bytes: 0,
        io_write_bytes: 0,
        io_semantics: "storage".to_string(),
    }
}

pub fn process_depths(
    processes: &[ResourceMonitorProcessSample],
    roots: &HashSet<i64>,
) -> HashMap<i64, i64> {
    let mut children_by_parent: HashMap<i64, Vec<i64>> = HashMap::new();
    for process in processes {
        children_by_parent
            .entry(process.ppid)
            .or_default()
            .push(process.pid);
    }
    let mut depths = HashMap::new();
    let mut queue: VecDeque<(i64, i64)> = roots.iter().map(|pid| (*pid, 0)).collect();
    while let Some((pid, depth)) = queue.pop_front() {
        if depths.contains_key(&pid) {
            continue;
        }
        depths.insert(pid, depth);
        if let Some(children) = children_by_parent.get(&pid) {
            for child_pid in children {
                queue.push_back((*child_pid, depth + 1));
            }
        }
    }
    depths
}

pub fn is_electron_descendant(
    pid: i64,
    processes_by_pid: &HashMap<i64, ResourceMonitorProcessSample>,
    electron_pids: &HashSet<i64>,
    server_pid: i64,
) -> bool {
    let mut visited = HashSet::new();
    let mut current_pid = pid;
    while visited.insert(current_pid) {
        if current_pid == server_pid {
            return false;
        }
        if electron_pids.contains(&current_pid) {
            return true;
        }
        let Some(current) = processes_by_pid.get(&current_pid) else {
            return false;
        };
        if current.ppid <= 0 || current.ppid == current_pid {
            return false;
        }
        current_pid = current.ppid;
    }
    false
}

pub fn has_electron_ancestor(
    process: &ResourceMonitorProcessSample,
    processes_by_pid: &HashMap<i64, ResourceMonitorProcessSample>,
    electron_pids: &HashSet<i64>,
) -> bool {
    let mut visited = HashSet::new();
    let mut current_pid = process.ppid;
    while current_pid > 0 && visited.insert(current_pid) {
        if electron_pids.contains(&current_pid) {
            return true;
        }
        let Some(current) = processes_by_pid.get(&current_pid) else {
            return false;
        };
        if current.ppid == current_pid {
            return false;
        }
        current_pid = current.ppid;
    }
    false
}

fn visit_process(
    index: usize,
    processes: &[ResourceMonitorProcess],
    children_by_parent: &HashMap<i64, Vec<usize>>,
    visited: &mut HashSet<i64>,
    ordered: &mut Vec<ResourceMonitorProcess>,
) {
    let pid = processes[index].identity.pid;
    if !visited.insert(pid) {
        return;
    }
    ordered.push(processes[index].clone());
    if let Some(children) = children_by_parent.get(&pid) {
        for &child in children {
            visit_process(child, processes, children_by_parent, visited, ordered);
        }
    }
}

pub fn order_process_tree(
    processes: &[ResourceMonitorProcess],
    root_pids: &[i64],
) -> Vec<ResourceMonitorProcess> {
    let mut processes_by_pid: HashMap<i64, usize> = HashMap::new();
    let mut children_by_parent: HashMap<i64, Vec<usize>> = HashMap::new();
    for (index, process) in processes.iter().enumerate() {
        processes_by_pid.insert(process.identity.pid, index);
        children_by_parent
            .entry(process.ppid)
            .or_default()
            .push(index);
    }
    for children in children_by_parent.values_mut() {
        children.sort_by_key(|index| processes[*index].identity.pid);
    }

    let mut ordered = Vec::new();
    let mut visited = HashSet::new();
    for root_pid in root_pids {
        if let Some(index) = processes_by_pid.get(root_pid) {
            visit_process(
                *index,
                processes,
                &children_by_parent,
                &mut visited,
                &mut ordered,
            );
        }
    }
    let mut remaining: Vec<usize> = (0..processes.len()).collect();
    remaining.sort_by_key(|index| (processes[*index].depth, processes[*index].identity.pid));
    for index in remaining {
        visit_process(
            index,
            processes,
            &children_by_parent,
            &mut visited,
            &mut ordered,
        );
    }
    ordered
}

pub fn delta(current: i64, previous: i64, elapsed_ms: i64) -> i64 {
    if elapsed_ms <= 0 || elapsed_ms > MAX_DELTA_INTERVAL_MS || current < previous {
        return 0;
    }
    current - previous
}

#[derive(Clone, Copy)]
struct CounterUpdate {
    cpu_time_ms: i64,
    io_read_bytes: i64,
    io_write_bytes: i64,
    process_starts: i64,
    process_exits: i64,
}

fn empty_counter_update() -> CounterUpdate {
    CounterUpdate {
        cpu_time_ms: 0,
        io_read_bytes: 0,
        io_write_bytes: 0,
        process_starts: 0,
        process_exits: 0,
    }
}

fn increment_counters(counters: &GroupCounters, update: CounterUpdate) -> GroupCounters {
    GroupCounters {
        cpu_time_ms: counters.cpu_time_ms + update.cpu_time_ms,
        io_read_bytes: counters.io_read_bytes + update.io_read_bytes,
        io_write_bytes: counters.io_write_bytes + update.io_write_bytes,
        process_starts: counters.process_starts + update.process_starts,
        process_exits: counters.process_exits + update.process_exits,
    }
}

fn add_to_group(
    group: &str,
    backend: &mut GroupCounters,
    electron: &mut GroupCounters,
    monitor: &mut GroupCounters,
    update: CounterUpdate,
) {
    match group {
        "backend" => *backend = increment_counters(backend, update),
        "electron" => *electron = increment_counters(electron, update),
        "monitor" => *monitor = increment_counters(monitor, update),
        _ => {}
    }
}

pub fn apply_lifecycle_counters(
    counters: &MonitorCounters,
    deltas: &[ProcessDelta],
    current: &HashMap<String, ProcessState>,
    previous: &HashMap<String, ProcessState>,
) -> MonitorCounters {
    let mut backend = counters.backend.clone();
    let mut electron = counters.electron.clone();
    let mut monitor = counters.monitor.clone();
    let mut all_t3 = counters.all_t3.clone();

    for process_delta in deltas {
        let update = CounterUpdate {
            cpu_time_ms: process_delta.cpu_time_ms,
            io_read_bytes: process_delta.io_read_bytes,
            io_write_bytes: process_delta.io_write_bytes,
            process_starts: 0,
            process_exits: 0,
        };
        add_to_group(
            category_group(&process_delta.category),
            &mut backend,
            &mut electron,
            &mut monitor,
            update,
        );
        all_t3 = increment_counters(&all_t3, update);
    }

    for (identity_key, current_state) in current {
        if previous.contains_key(identity_key) {
            continue;
        }
        let update = CounterUpdate {
            process_starts: 1,
            ..empty_counter_update()
        };
        add_to_group(
            category_group(&current_state.process.category),
            &mut backend,
            &mut electron,
            &mut monitor,
            update,
        );
        all_t3 = increment_counters(&all_t3, update);
    }

    for (identity_key, previous_state) in previous {
        if current.contains_key(identity_key) {
            continue;
        }
        let update = CounterUpdate {
            process_exits: 1,
            ..empty_counter_update()
        };
        add_to_group(
            category_group(&previous_state.process.category),
            &mut backend,
            &mut electron,
            &mut monitor,
            update,
        );
        all_t3 = increment_counters(&all_t3, update);
    }

    MonitorCounters {
        backend,
        electron,
        monitor,
        all_t3,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn sample(pid: i64, ppid: i64, start_time_ms: i64) -> ResourceMonitorProcessSample {
        ResourceMonitorProcessSample {
            pid,
            ppid,
            start_time_ms,
            run_time_ms: 0,
            name: String::new(),
            command: String::new(),
            status: "Running".to_string(),
            cpu_percent: 0.0,
            cpu_time_ms: 0,
            resident_bytes: 0,
            virtual_bytes: 0,
            io_read_bytes: 0,
            io_write_bytes: 0,
            io_semantics: "storage".to_string(),
        }
    }

    fn metric(pid: i64, creation_time_ms: i64, kind: &str) -> DesktopElectronProcessMetric {
        DesktopElectronProcessMetric {
            pid,
            creation_time_ms,
            r#type: kind.to_string(),
            name: None,
            service_name: None,
            cpu_percent: 0.0,
            cumulative_cpu_seconds: None,
            idle_wakeups_per_second: 0.0,
            working_set_bytes: 0,
            peak_working_set_bytes: 0,
        }
    }

    fn managed(pid: i64, ppid: i64, depth: i64) -> ResourceMonitorProcess {
        ResourceMonitorProcess {
            identity: ResourceMonitorProcessIdentity {
                pid,
                start_time_ms: 0,
            },
            ppid,
            child_pids: Vec::new(),
            depth,
            name: String::new(),
            command: String::new(),
            status: "Running".to_string(),
            category: "server".to_string(),
            electron_type: None,
            electron_service_name: None,
            cpu_percent: 0.0,
            cpu_time_ms: 0,
            resident_bytes: 0,
            peak_resident_bytes: 0,
            virtual_bytes: 0,
            io_read_bytes: 0,
            io_write_bytes: 0,
            io_read_bytes_per_second: 0.0,
            io_write_bytes_per_second: 0.0,
            io_semantics: "storage".to_string(),
            idle_wakeups_per_second: None,
            run_time_ms: 0,
            first_seen_at: String::new(),
            last_seen_at: String::new(),
        }
    }

    #[test]
    fn empty_counters_and_identity_keys_match_the_source() {
        assert_eq!(empty_group_counters().process_starts, 0);
        let counters = empty_monitor_counters();
        assert_eq!(counters.backend, counters.electron);
        assert_eq!(counters.electron, counters.monitor);
        assert_eq!(counters.monitor, counters.all_t3);
        assert_eq!(process_identity_key(42, 1_000), "42:1000");
    }

    #[test]
    fn finite_non_negative_clamps_and_drops_non_finite_numbers() {
        assert_eq!(finite_non_negative(12.5), 12.5);
        assert_eq!(finite_non_negative(-3.0), 0.0);
        assert_eq!(finite_non_negative(f64::NAN), 0.0);
        assert_eq!(finite_non_negative(f64::INFINITY), 0.0);
        assert_eq!(finite_non_negative(f64::NEG_INFINITY), 0.0);
    }

    #[test]
    fn category_groups_and_electron_categories_follow_the_source_strings() {
        assert_eq!(category_group("resource-monitor"), "monitor");
        assert_eq!(category_group("electron-main"), "electron");
        assert_eq!(category_group("electron-utility"), "electron");
        assert_eq!(category_group("server-child"), "backend");
        assert_eq!(electron_category(&metric(1, 0, "Browser")), "electron-main");
        assert_eq!(electron_category(&metric(1, 0, "Tab")), "electron-renderer");
        assert_eq!(electron_category(&metric(1, 0, "GPU")), "electron-gpu");
        assert_eq!(
            electron_category(&metric(1, 0, "Utility")),
            "electron-utility"
        );
        let mut renderer = sample(1, 0, 0);
        renderer.command = "app --TYPE=RENDERER".to_string();
        assert_eq!(inferred_electron_category(&renderer), "electron-renderer");
        let mut gpu = sample(1, 0, 0);
        gpu.command = "app --type=gpu-process".to_string();
        assert_eq!(inferred_electron_category(&gpu), "electron-gpu");
        assert_eq!(
            inferred_electron_category(&sample(1, 0, 0)),
            "electron-utility"
        );
    }

    #[test]
    fn matches_electron_metrics_within_the_identity_tolerance() {
        let mut metrics = HashMap::new();
        metrics.insert(1, metric(1, 10_000, "Browser"));
        let mut process = sample(1, 0, 12_000);
        assert!(match_electron_metric(&process, &metrics).is_some());
        process.start_time_ms = 12_001;
        assert!(match_electron_metric(&process, &metrics).is_none());
        process.pid = 2;
        assert!(match_electron_metric(&process, &metrics).is_none());
    }

    #[test]
    fn synthetic_native_samples_use_cumulative_time_delta_or_zero() {
        let mut with_cumulative = metric(1, 10_000, "Browser");
        with_cumulative.name = Some("electron".to_string());
        with_cumulative.cumulative_cpu_seconds = Some(1.5);
        with_cumulative.cpu_percent = 50.0;
        let sample = synthetic_native_sample(&with_cumulative, 12_000, None);
        assert_eq!(sample.cpu_time_ms, 1_500);
        assert_eq!(sample.run_time_ms, 2_000);
        assert_eq!(sample.name, "electron");
        assert_eq!(sample.status, "Running");
        assert_eq!(sample.io_semantics, "storage");

        let mut derived = metric(1, 10_000, "Browser");
        derived.service_name = Some("network-service".to_string());
        derived.cpu_percent = 50.0;
        let previous = ProcessState {
            process: managed(1, 0, 0),
            sampled_at_ms: 11_000,
        };
        let sample = synthetic_native_sample(&derived, 12_000, Some(&previous));
        assert_eq!(sample.cpu_time_ms, 500);
        assert_eq!(sample.name, "network-service");
        assert_eq!(sample.command, "network-service");

        let no_previous = synthetic_native_sample(&metric(1, 10_000, "GPU"), 12_000, None);
        assert_eq!(no_previous.cpu_time_ms, 0);
        assert_eq!(no_previous.name, "GPU");
    }

    #[test]
    fn computes_descendant_depths_and_handles_repeated_or_orphan_nodes() {
        let processes = vec![
            sample(100, 1, 1_000),
            sample(200, 100, 2_000),
            sample(201, 200, 3_000),
            sample(202, 201, 4_000),
        ];
        let roots = HashSet::from([100]);
        let depths = process_depths(&processes, &roots);
        assert_eq!(depths.get(&100), Some(&0));
        assert_eq!(depths.get(&200), Some(&1));
        assert_eq!(depths.get(&201), Some(&2));
        assert_eq!(depths.get(&202), Some(&3));
        assert_eq!(depths.get(&999), None);
    }

    #[test]
    fn electron_descendant_walks_stop_at_the_server_or_a_cycle() {
        let processes: HashMap<i64, ResourceMonitorProcessSample> = [
            (100, sample(100, 300, 1)),
            (200, sample(200, 100, 1)),
            (300, sample(300, 1, 1)),
        ]
        .into_iter()
        .collect();
        let electrons = HashSet::from([300]);
        assert!(!is_electron_descendant(200, &processes, &electrons, 100));
        assert!(is_electron_descendant(300, &processes, &electrons, 100));
        assert!(!is_electron_descendant(999, &processes, &electrons, 100));
        let cycle: HashMap<i64, ResourceMonitorProcessSample> =
            [(1, sample(1, 2, 1)), (2, sample(2, 1, 1))]
                .into_iter()
                .collect();
        assert!(!is_electron_descendant(1, &cycle, &HashSet::new(), 100));
        let ancestor = sample(201, 200, 1);
        let ancestors: HashMap<i64, ResourceMonitorProcessSample> =
            [(200, sample(200, 1, 1)), (1, sample(1, 0, 1))]
                .into_iter()
                .collect();
        let with_electron = HashSet::from([200]);
        assert!(has_electron_ancestor(&ancestor, &ancestors, &with_electron));
        assert!(!has_electron_ancestor(
            &ancestor,
            &ancestors,
            &HashSet::from([99])
        ));
        let root_process = sample(5, 0, 1);
        assert!(!has_electron_ancestor(
            &root_process,
            &HashMap::new(),
            &with_electron
        ));
    }

    #[test]
    fn orders_roots_then_remaining_processes_by_depth_and_pid() {
        let processes = vec![
            managed(202, 201, 3),
            managed(100, 1, 0),
            managed(200, 100, 1),
            managed(201, 200, 2),
            managed(50, 0, 0),
        ];
        let ordered = order_process_tree(&processes, &[100]);
        let pids: Vec<i64> = ordered.iter().map(|process| process.identity.pid).collect();
        assert_eq!(pids, vec![100, 200, 201, 202, 50]);

        let children = vec![managed(30, 10, 1), managed(20, 10, 1), managed(10, 1, 0)];
        let ordered = order_process_tree(&children, &[10]);
        let pids: Vec<i64> = ordered.iter().map(|process| process.identity.pid).collect();
        assert_eq!(pids, vec![10, 20, 30]);
    }

    #[test]
    fn delta_resets_for_unsafe_gaps_and_decreases() {
        assert_eq!(delta(1_500, 1_000, 1_000), 500);
        assert_eq!(delta(1_500, 1_000, 0), 0);
        assert_eq!(delta(1_500, 1_000, MAX_DELTA_INTERVAL_MS + 1), 0);
        assert_eq!(delta(900, 1_000, 1_000), 0);
    }

    #[test]
    fn lifecycle_counters_add_deltas_starts_and_exits_per_group() {
        let mut delta = ProcessDelta {
            identity_key: "1:1000".to_string(),
            category: "server".to_string(),
            cpu_time_ms: 100,
            io_read_bytes: 10,
            io_write_bytes: 20,
        };
        let mut electron_delta = ProcessDelta {
            identity_key: "2:1000".to_string(),
            category: "electron-main".to_string(),
            cpu_time_ms: 5,
            io_read_bytes: 1,
            io_write_bytes: 2,
        };
        let lifecycle_delta = {
            let mut item = delta.clone();
            item.category = "resource-monitor".to_string();
            item
        };
        let counters = empty_monitor_counters();
        let current = HashMap::from([
            (
                "1:1000".to_string(),
                ProcessState {
                    process: managed(1, 0, 0),
                    sampled_at_ms: 1000,
                },
            ),
            (
                "3:1000".to_string(),
                ProcessState {
                    process: ResourceMonitorProcess {
                        category: "electron-renderer".to_string(),
                        ..managed(3, 0, 0)
                    },
                    sampled_at_ms: 1000,
                },
            ),
        ]);
        let previous = HashMap::from([(
            "9:1000".to_string(),
            ProcessState {
                process: ResourceMonitorProcess {
                    category: "electron-gpu".to_string(),
                    ..managed(9, 0, 0)
                },
                sampled_at_ms: 500,
            },
        )]);
        let next = apply_lifecycle_counters(
            &counters,
            &[delta.clone(), electron_delta.clone(), lifecycle_delta],
            &current,
            &previous,
        );
        assert_eq!(next.backend.cpu_time_ms, 100);
        assert_eq!(next.backend.process_starts, 1);
        assert_eq!(next.backend.process_exits, 0);
        assert_eq!(next.electron.cpu_time_ms, 5);
        assert_eq!(next.electron.io_read_bytes, 1);
        assert_eq!(next.electron.io_write_bytes, 2);
        assert_eq!(next.electron.process_starts, 1);
        assert_eq!(next.electron.process_exits, 1);
        assert_eq!(next.all_t3.cpu_time_ms, 205);
        assert_eq!(next.all_t3.process_starts, 2);
        assert_eq!(next.all_t3.process_exits, 1);
        // Mutating the inputs used in the assertions would have no effect on the result.
        delta.cpu_time_ms = 0;
        electron_delta.cpu_time_ms = 0;
    }
}
