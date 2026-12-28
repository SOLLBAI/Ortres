//! Port of `apps/server/src/resourceMonitor/HostResources.ts`.

// Linux reads `/proc`; what the others read through `sysinfo` runs only in its tests there.
#![cfg_attr(target_os = "linux", allow(dead_code))]

use std::collections::HashSet;
use std::process::Stdio;
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

use futures::future::{BoxFuture, FutureExt};
use ortres_shared::available_memory::{darwin_available_memory, linux_mem_available_bytes};
use regex::{Captures, Regex};
use serde::Serialize;
use sysinfo::System;
use tokio::sync::Mutex;

use crate::device::local_device_host::scope::DeviceClock;

const CPU_SAMPLE_INTERVAL: Duration = Duration::from_millis(200);
const VM_STAT_TIMEOUT: Duration = Duration::from_secs(1);
const TIME_TO_LIVE_MS: i64 = 5_000;

/// The contract's `HostResourcesSnapshot`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostResourcesSnapshot {
    pub sampled_at: i64,
    pub cpu_utilization: Option<f64>,
    pub cpu_count: usize,
    pub available_memory_bytes: u64,
    pub total_memory_bytes: u64,
}

/// One CPU's `times` of `os.cpus()`, in milliseconds since boot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CpuTimes {
    pub user: f64,
    pub nice: f64,
    pub sys: f64,
    pub idle: f64,
    pub irq: f64,
}

/// The `node:os` calls this service makes.
pub trait NodeOs: Send + Sync {
    fn cpus(&self) -> Vec<CpuTimes>;
    fn totalmem(&self) -> u64;
    /// On Windows this must include standby memory, as `ullAvailPhys` does.
    fn freemem(&self) -> u64;
}

/// A file's text; empty when it cannot be read.
pub type ReadFile = Arc<dyn Fn(String) -> BoxFuture<'static, String> + Send + Sync>;
/// The output of `/usr/bin/vm_stat`; empty when it cannot run.
pub type VmStat = Arc<dyn Fn() -> BoxFuture<'static, String> + Send + Sync>;

pub fn read_file() -> ReadFile {
    Arc::new(|path| {
        async move {
            tokio::task::spawn_blocking(move || std::fs::read(path))
                .await
                .ok()
                .and_then(Result::ok)
                .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                .unwrap_or_default()
        }
        .boxed()
    })
}

pub fn vm_stat() -> VmStat {
    Arc::new(|| {
        async {
            tokio::process::Command::new("/usr/bin/vm_stat")
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .output()
                .await
                .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
                .unwrap_or_default()
        }
        .boxed()
    })
}

/// `node:os` of this machine.
pub fn node_os() -> Arc<dyn NodeOs> {
    #[cfg(target_os = "linux")]
    {
        Arc::new(LinuxOs)
    }
    #[cfg(not(target_os = "linux"))]
    {
        Arc::new(SysinfoOs::default())
    }
}

/// `node:os` for Windows and macOS.
#[derive(Default)]
pub struct SysinfoOs {
    state: std::sync::Mutex<SysinfoState>,
}

struct SysinfoState {
    system: System,
    counters: CpuCounters,
    refreshed_at: Option<Instant>,
}

impl Default for SysinfoState {
    fn default() -> Self {
        Self {
            system: System::new(),
            counters: CpuCounters::default(),
            refreshed_at: None,
        }
    }
}

/// `sysinfo` gives each CPU's use since the last refresh, but `os.cpus()` counts up from boot and
/// its readers take the difference of two reads. These counters turn the one into the other.
#[derive(Default)]
struct CpuCounters {
    times: Vec<CpuTimes>,
}

impl CpuCounters {
    /// Adds what the CPUs did in `elapsed`. The first refresh has no `elapsed`: its percentages
    /// describe no known period, so it only sets the starting point.
    fn record(&mut self, percentages: &[f32], elapsed: Option<Duration>) {
        let Some(elapsed) = elapsed.filter(|_| self.times.len() == percentages.len()) else {
            let zero = CpuTimes {
                user: 0.0,
                nice: 0.0,
                sys: 0.0,
                idle: 0.0,
                irq: 0.0,
            };
            self.times = vec![zero; percentages.len()];
            return;
        };
        let elapsed_ms = elapsed.as_secs_f64() * 1000.0;
        for (times, percentage) in self.times.iter_mut().zip(percentages) {
            let busy_ms = elapsed_ms * f64::from(percentage.clamp(0.0, 100.0)) / 100.0;
            times.user += busy_ms;
            times.idle += elapsed_ms - busy_ms;
        }
    }
}

impl SysinfoOs {
    fn memory(&self, read: impl FnOnce(&System) -> u64) -> u64 {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.system.refresh_memory();
        read(&state.system)
    }
}

impl NodeOs for SysinfoOs {
    fn cpus(&self) -> Vec<CpuTimes> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let state = &mut *state;
        let elapsed = state
            .refreshed_at
            .map(|refreshed_at| refreshed_at.elapsed());
        // Sooner than this, macOS repeats the last percentages and Windows gives noise.
        if elapsed.is_none_or(|elapsed| elapsed >= sysinfo::MINIMUM_CPU_UPDATE_INTERVAL) {
            state.system.refresh_cpu_usage();
            state.refreshed_at = Some(Instant::now());
            let percentages: Vec<f32> = state
                .system
                .cpus()
                .iter()
                .map(sysinfo::Cpu::cpu_usage)
                .collect();
            state.counters.record(&percentages, elapsed);
        }
        state.counters.times.clone()
    }

    fn totalmem(&self) -> u64 {
        self.memory(System::total_memory)
    }

    fn freemem(&self) -> u64 {
        // `ullAvailPhys` on Windows and the free pages on macOS.
        self.memory(System::free_memory)
    }
}

/// `node:os` as libuv reads it on Linux.
#[cfg(target_os = "linux")]
pub struct LinuxOs;

#[cfg(target_os = "linux")]
impl NodeOs for LinuxOs {
    fn cpus(&self) -> Vec<CpuTimes> {
        linux_cpus(&std::fs::read_to_string("/proc/stat").unwrap_or_default())
    }

    fn totalmem(&self) -> u64 {
        linux_meminfo_bytes("MemTotal")
    }

    fn freemem(&self) -> u64 {
        linux_meminfo_bytes("MemFree")
    }
}

#[cfg(target_os = "linux")]
fn linux_meminfo_bytes(key: &str) -> u64 {
    let meminfo = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    captures(&format!(r"(?m)^{key}:\s+([0-9]+) kB$"), &meminfo)
        .and_then(|found| found.get(1)?.as_str().parse::<u64>().ok())
        .map_or(0, |kibibytes| kibibytes * 1024)
}

#[cfg(any(target_os = "linux", test))]
fn linux_cpus(stat: &str) -> Vec<CpuTimes> {
    // The kernel reports these counters in USER_HZ, which is 100 on every platform Node supports.
    const MS_PER_TICK: f64 = 10.0;
    cpu_lines(stat)
        .map(|(_, counters)| {
            let at = |index: usize| counters.get(index).copied().unwrap_or(0.0) * MS_PER_TICK;
            CpuTimes {
                user: at(0),
                nice: at(1),
                sys: at(2),
                idle: at(3),
                irq: at(5),
            }
        })
        .collect()
}

fn captures<'t>(pattern: &str, text: &'t str) -> Option<Captures<'t>> {
    Regex::new(pattern).ok()?.captures(text)
}

/// The `cpu<id> …` lines of `/proc/stat`, without the total over all CPUs.
fn cpu_lines(stat: &str) -> impl Iterator<Item = (u32, Vec<f64>)> {
    stat.lines().filter_map(|line| {
        let (id, fields) = line.strip_prefix("cpu")?.split_once(' ')?;
        let counters = fields
            .split_whitespace()
            .map(|field| field.parse().unwrap_or(f64::NAN))
            .collect();
        Some((id.parse().ok()?, counters))
    })
}

/// Linux CPU list syntax, as in `Cpus_allowed_list`: "0-3,8,10-11".
fn parse_cpu_list(list: &str) -> Option<HashSet<u32>> {
    let range_pattern = Regex::new(r"^([0-9]+)(?:-([0-9]+))?$").ok()?;
    let mut cpus = HashSet::new();
    for range in list.split(',') {
        let found = range_pattern.captures(range.trim())?;
        let first: u32 = found.get(1)?.as_str().parse().ok()?;
        let last = match found.get(2) {
            Some(last) => last.as_str().parse().ok()?,
            None => first,
        };
        cpus.extend(first..=last);
    }
    Some(cpus)
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Cpu {
    idle: f64,
    total: f64,
    count: usize,
}

impl Cpu {
    const NONE: Self = Self {
        idle: 0.0,
        total: 0.0,
        count: 0,
    };
}

/// `os.cpus()` compacts online CPUs, so its indices are not CPU ids; `/proc/stat` lines are keyed.
fn pinned_cpu(stat: &str, allowed: &HashSet<u32>) -> Option<Cpu> {
    let mut cpu = Cpu::NONE;
    for (id, counters) in cpu_lines(stat) {
        if !allowed.contains(&id) {
            continue;
        }
        let at = |index: usize| counters.get(index).copied().unwrap_or(0.0);
        // user nice system idle iowait irq softirq steal
        let idle = at(3) + at(4);
        cpu.idle += idle;
        cpu.total += idle + at(0) + at(1) + at(2) + at(5) + at(6) + at(7);
        cpu.count += 1;
    }
    (cpu.count > 0).then_some(cpu)
}

fn read_cpu(os: &dyn NodeOs) -> Cpu {
    let cpus = os.cpus();
    Cpu {
        idle: cpus.iter().map(|times| times.idle).sum(),
        total: cpus
            .iter()
            .map(|times| times.user + times.nice + times.sys + times.idle + times.irq)
            .sum(),
        count: cpus.len(),
    }
}

fn cgroup_number(text: &str, pattern: &str) -> Option<f64> {
    captures(pattern, text)?.get(1)?.as_str().parse().ok()
}

/// What `make` takes from its surroundings.
pub struct HostResourcesInput {
    /// Node's name of the platform.
    pub platform: String,
    pub os: Arc<dyn NodeOs>,
    pub read_file: ReadFile,
    pub vm_stat: VmStat,
    pub clock: Arc<dyn DeviceClock>,
}

struct Cached {
    expires_at_ms: i64,
    snapshot: HostResourcesSnapshot,
}

/// `HostResources`.
pub struct HostResources {
    input: HostResourcesInput,
    cache: Mutex<Option<Cached>>,
}

/// `make`.
pub fn make(input: HostResourcesInput) -> HostResources {
    HostResources {
        input,
        cache: Mutex::new(None),
    }
}

impl HostResources {
    /// The host's resources, at most five seconds old. Callers at the same time share one sample.
    pub async fn read(&self) -> HostResourcesSnapshot {
        let mut cache = self.cache.lock().await;
        if let Some(cached) = &*cache
            && self.input.clock.now_ms() < cached.expires_at_ms
        {
            return cached.snapshot.clone();
        }
        let snapshot = self.sample().await;
        *cache = Some(Cached {
            expires_at_ms: self.input.clock.now_ms() + TIME_TO_LIVE_MS,
            snapshot: snapshot.clone(),
        });
        snapshot
    }

    async fn read_file(&self, path: impl Into<String>) -> String {
        (self.input.read_file)(path.into()).await
    }

    async fn sample_cpu(&self, allowed_cpus: Option<&HashSet<u32>>) -> Cpu {
        let pinned = match allowed_cpus {
            Some(allowed) => pinned_cpu(&self.read_file("/proc/stat").await, allowed),
            None => None,
        };
        match pinned {
            Some(cpu) => cpu,
            None => {
                // The first read on Windows opens the performance counters, which is slow.
                let os = Arc::clone(&self.input.os);
                tokio::task::spawn_blocking(move || read_cpu(&*os))
                    .await
                    .unwrap_or(Cpu::NONE)
            }
        }
    }

    /// The CPU time the limited cgroup has used, in microseconds.
    async fn read_cpu_usage(&self, limited_cgroup: Option<&str>) -> Option<f64> {
        let stat = self
            .read_file(format!("{}/cpu.stat", limited_cgroup?))
            .await;
        cgroup_number(&stat, r"(?m)^usage_usec ([0-9]+)$")
    }

    async fn sample(&self) -> HostResourcesSnapshot {
        let HostResourcesInput {
            platform,
            os,
            clock,
            ..
        } = &self.input;
        let linux = platform == "linux";
        // cgroup v2 only; limits of the server's own cgroup, which is `/` inside a container.
        let cgroup = if linux {
            captures(
                r"(?m)^0::(/.*)$",
                &self.read_file("/proc/self/cgroup").await,
            )
            .and_then(|found| {
                let path = found.get(1)?.as_str();
                Some(format!(
                    "/sys/fs/cgroup{}",
                    path.strip_suffix('/').unwrap_or(path)
                ))
            })
        } else {
            None
        };
        let cpu_max = match &cgroup {
            Some(cgroup) => {
                let text = self.read_file(format!("{cgroup}/cpu.max")).await;
                captures(r"^([0-9]+) ([0-9]+)$", text.trim()).and_then(|found| {
                    let quota: f64 = found.get(1)?.as_str().parse().ok()?;
                    let period: f64 = found.get(2)?.as_str().parse().ok()?;
                    Some(quota / period)
                })
            }
            None => None,
        };
        let limited_cgroup = cgroup.as_deref().filter(|_| cpu_max.is_some());
        // Affinity (cpuset) pins the server to some CPUs; idle CPUs outside it are of no use.
        let allowed_cpus = if linux {
            captures(
                r"(?m)^Cpus_allowed_list:\s*(\S+)$",
                &self.read_file("/proc/self/status").await,
            )
            .and_then(|found| parse_cpu_list(found.get(1)?.as_str()))
        } else {
            None
        };

        let previous_cpu = self.sample_cpu(allowed_cpus.as_ref()).await;
        let previous_usage = self.read_cpu_usage(limited_cgroup).await;
        let started_at = clock.now_ms();
        clock.sleep(CPU_SAMPLE_INTERVAL).await;
        let cpu = self.sample_cpu(allowed_cpus.as_ref()).await;
        let usage = self.read_cpu_usage(limited_cgroup).await;
        let elapsed_micros = (clock.now_ms() - started_at) as f64 * 1000.0;

        let total_delta = cpu.total - previous_cpu.total;
        let idle_delta = cpu.idle - previous_cpu.idle;
        let host_count = cpu.count as f64;
        let mut cpu_count = cpu.count;
        let host_utilization =
            (previous_cpu.count == cpu.count && total_delta > 0.0 && idle_delta >= 0.0)
                .then(|| (1.0 - idle_delta / total_delta).clamp(0.0, 1.0));
        let mut cpu_utilization = host_utilization;
        if let Some(quota) = cpu_max {
            let capacity = quota.min(host_count);
            cpu_count = (capacity.floor() as usize).max(1);
            let cgroup_idle = match (previous_usage, usage) {
                (Some(previous), Some(usage)) if elapsed_micros > 0.0 => {
                    Some(capacity - (usage - previous) / elapsed_micros)
                }
                _ => None,
            };
            // Agents can run in sibling cgroups (agentScope.ts), so a busy host still counts.
            let host_idle = host_utilization.map(|utilization| host_count * (1.0 - utilization));
            let idle = match (cgroup_idle, host_idle) {
                (Some(cgroup_idle), Some(host_idle)) => Some(cgroup_idle.min(host_idle)),
                (cgroup_idle, host_idle) => cgroup_idle.or(host_idle),
            };
            cpu_utilization = idle.map(|idle| (1.0 - idle / capacity).clamp(0.0, 1.0));
        }

        let mut total_memory_bytes = os.totalmem() as f64;
        let mut available_memory_bytes = os.freemem() as f64;
        if linux {
            let meminfo = self.read_file("/proc/meminfo").await;
            if let Some(available) = linux_mem_available_bytes(&meminfo) {
                available_memory_bytes = available as f64;
            }
        } else if platform == "darwin" {
            let output = tokio::select! {
                biased;
                output = (self.input.vm_stat)() => output,
                () = clock.sleep(VM_STAT_TIMEOUT) => String::new(),
            };
            if let Some(available) = darwin_available_memory(&output) {
                available_memory_bytes = available as f64;
            }
        }
        if let Some(cgroup) = &cgroup
            && let Some(memory_max) = cgroup_number(
                &self.read_file(format!("{cgroup}/memory.max")).await,
                r"(?m)^([0-9]+)$",
            )
            // Without usage, a capped total would read as a near-empty cgroup; keep host values.
            && let Some(memory_current) = cgroup_number(
                &self.read_file(format!("{cgroup}/memory.current")).await,
                r"(?m)^([0-9]+)$",
            )
        {
            total_memory_bytes = total_memory_bytes.min(memory_max);
            // inactive_file is page cache the kernel reclaims before hitting memory.max.
            let stat = self.read_file(format!("{cgroup}/memory.stat")).await;
            let reclaimable = cgroup_number(&stat, r"(?m)^inactive_file ([0-9]+)$").unwrap_or(0.0);
            available_memory_bytes =
                available_memory_bytes.min(memory_max - (memory_current - reclaimable));
        }
        HostResourcesSnapshot {
            sampled_at: clock.now_ms(),
            cpu_utilization,
            cpu_count,
            available_memory_bytes: available_memory_bytes.max(0.0).min(total_memory_bytes) as u64,
            total_memory_bytes: total_memory_bytes as u64,
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};

    use pretty_assertions::assert_eq;

    use super::*;

    const GIB: u64 = 1024 * 1024 * 1024;
    const MIB: u64 = 1024 * 1024;
    const CGROUP: &str = "/sys/fs/cgroup/t3.slice/server.scope";

    /// An 8-CPU host; every `cpus()` call advances each CPU by 100 ms at `busy` utilization.
    struct TestOs {
        busy: f64,
        reads: AtomicU32,
    }

    impl NodeOs for TestOs {
        fn cpus(&self) -> Vec<CpuTimes> {
            let elapsed = 100.0 * f64::from(self.reads.fetch_add(1, Ordering::SeqCst));
            vec![
                CpuTimes {
                    user: elapsed * self.busy,
                    nice: 0.0,
                    sys: 0.0,
                    idle: elapsed * (1.0 - self.busy),
                    irq: 0.0,
                };
                8
            ]
        }

        fn totalmem(&self) -> u64 {
            4 * GIB
        }

        fn freemem(&self) -> u64 {
            GIB / 2
        }
    }

    /// A sleep moves the time and ends at once.
    #[derive(Default)]
    struct TestClock(AtomicI64);

    impl DeviceClock for TestClock {
        fn now_ms(&self) -> i64 {
            self.0.load(Ordering::SeqCst)
        }

        fn sleep(&self, duration: Duration) -> BoxFuture<'static, ()> {
            let elapsed = i64::try_from(duration.as_millis()).unwrap();
            self.0.fetch_add(elapsed, Ordering::SeqCst);
            async {}.boxed()
        }
    }

    type Files = HashMap<String, Vec<String>>;

    fn unlimited_cgroup() -> Files {
        [
            (
                "/proc/self/cgroup".to_owned(),
                "0::/t3.slice/server.scope\n".to_owned(),
            ),
            (
                "/proc/meminfo".to_owned(),
                format!(
                    "MemTotal: {} kB\nMemAvailable: {} kB\n",
                    4 * 1024 * 1024,
                    2 * 1024 * 1024
                ),
            ),
            (format!("{CGROUP}/cpu.max"), "max 100000\n".to_owned()),
            (
                format!("{CGROUP}/cpu.stat"),
                "usage_usec 5000000\n".to_owned(),
            ),
            (format!("{CGROUP}/memory.max"), "max\n".to_owned()),
            (
                format!("{CGROUP}/memory.current"),
                format!("{}\n", 600 * MIB),
            ),
            (
                format!("{CGROUP}/memory.stat"),
                format!("anon {}\ninactive_file {}\n", 450 * MIB, 100 * MIB),
            ),
        ]
        .into_iter()
        .map(|(path, text)| (path, vec![text]))
        .collect()
    }

    fn with(changes: &[(&str, &[&str])]) -> Files {
        let mut files = unlimited_cgroup();
        for (path, values) in changes {
            let path = match path.strip_prefix('/') {
                Some(_) => (*path).to_owned(),
                None => format!("{CGROUP}/{path}"),
            };
            files.insert(
                path,
                values.iter().map(|value| (*value).to_owned()).collect(),
            );
        }
        files
    }

    /// Each path serves its values in order and repeats the last one.
    fn serve(files: Files) -> ReadFile {
        let reads = std::sync::Mutex::new(HashMap::<String, usize>::new());
        Arc::new(move |path| {
            let mut reads = reads.lock().unwrap();
            let index = reads.entry(path.clone()).or_default();
            let text = files
                .get(&path)
                .map(|values| values[(*index).min(values.len() - 1)].clone())
                .unwrap_or_default();
            *index += 1;
            async move { text }.boxed()
        })
    }

    fn host(
        platform: &str,
        busy: f64,
        files: Files,
        vm_stat: VmStat,
    ) -> (HostResources, Arc<TestClock>) {
        let clock = Arc::new(TestClock::default());
        let resources = make(HostResourcesInput {
            platform: platform.to_owned(),
            os: Arc::new(TestOs {
                busy,
                reads: AtomicU32::new(0),
            }),
            read_file: serve(files),
            vm_stat,
            clock: Arc::clone(&clock) as Arc<dyn DeviceClock>,
        });
        (resources, clock)
    }

    fn no_vm_stat() -> VmStat {
        Arc::new(|| panic!("HostResources spawned"))
    }

    async fn read_linux(busy: f64, files: Files) -> HostResourcesSnapshot {
        host("linux", busy, files, no_vm_stat()).0.read().await
    }

    fn assert_close(actual: Option<f64>, expected: f64) {
        let actual = actual.unwrap();
        assert!(
            (actual - expected).abs() < 1e-9,
            "{actual} is not {expected}"
        );
    }

    #[tokio::test]
    async fn reports_the_cpu_quota_and_usage_of_the_servers_cgroup() {
        let snapshot = read_linux(
            0.0,
            with(&[
                ("cpu.max", &["100000 100000\n"]),
                (
                    "cpu.stat",
                    &[
                        "usage_usec 5000000\nuser_usec 4000000\nsystem_usec 1000000\n",
                        "usage_usec 5150000\nuser_usec 4100000\nsystem_usec 1050000\n",
                    ],
                ),
            ]),
        )
        .await;
        // One CPU of quota, 150 ms of it used during the 200 ms sample.
        assert_eq!(snapshot.cpu_count, 1);
        assert_eq!(snapshot.cpu_utilization, Some(0.75));
    }

    #[tokio::test]
    async fn reports_memory_against_the_server_cgroups_memory_max() {
        let snapshot = read_linux(0.0, with(&[("memory.max", &["1073741824\n"])])).await;
        assert_eq!(snapshot.total_memory_bytes, GIB);
        // 600 MiB charged, of which 100 MiB is reclaimable page cache.
        assert_eq!(snapshot.available_memory_bytes, GIB - 500 * MIB);
    }

    #[tokio::test]
    async fn counts_a_busy_host_against_an_idle_quota_limited_server_cgroup() {
        // Agents in sibling cgroups keep the host 90% busy; the server's own cgroup is idle.
        let snapshot = read_linux(0.9, with(&[("cpu.max", &["200000 100000\n"])])).await;
        assert_eq!(snapshot.cpu_count, 2);
        // Only 0.8 of 8 host CPUs are free, which is 60% of the 2-CPU quota in use.
        assert_close(snapshot.cpu_utilization, 0.6);
    }

    #[tokio::test]
    async fn samples_the_cpus_the_server_is_pinned_to_by_id_not_by_os_cpus_index() {
        // CPU 1 is offline; the server's CPU 4 is saturated, everything else is idle.
        let stat = |elapsed: u32| {
            [0, 2, 3, 4, 5, 6, 7]
                .map(|id| {
                    if id == 4 {
                        format!("cpu{id} {elapsed} 0 0 0 0 0 0 0")
                    } else {
                        format!("cpu{id} 0 0 0 {elapsed} 0 0 0 0")
                    }
                })
                .join("\n")
        };
        let snapshot = read_linux(
            0.0,
            with(&[
                (
                    "/proc/self/status",
                    &["Name:\tnode\nCpus_allowed_list:\t4\n"],
                ),
                ("/proc/stat", &[&stat(0), &stat(100)]),
            ]),
        )
        .await;
        assert_eq!(snapshot.cpu_count, 1);
        assert_eq!(snapshot.cpu_utilization, Some(1.0));
    }

    #[tokio::test]
    async fn keeps_host_memory_when_the_cgroups_memory_current_is_unreadable() {
        let snapshot = read_linux(
            0.0,
            with(&[("memory.max", &["1073741824\n"]), ("memory.current", &[""])]),
        )
        .await;
        assert_eq!(snapshot.total_memory_bytes, 4 * GIB);
        assert_eq!(snapshot.available_memory_bytes, 2 * GIB);
    }

    #[tokio::test]
    async fn keeps_host_values_when_the_cgroup_has_no_limits() {
        let snapshot = read_linux(0.25, unlimited_cgroup()).await;
        assert_eq!(snapshot.cpu_count, 8);
        assert_close(snapshot.cpu_utilization, 0.25);
        assert_eq!(snapshot.available_memory_bytes, 2 * GIB);
    }

    #[tokio::test]
    async fn falls_back_to_host_load_when_the_cgroups_cpu_stat_is_unreadable() {
        let snapshot = read_linux(
            0.9,
            with(&[("cpu.max", &["200000 100000\n"]), ("cpu.stat", &[""])]),
        )
        .await;
        assert_eq!(snapshot.cpu_count, 2);
        assert_close(snapshot.cpu_utilization, 0.6);
    }

    #[tokio::test]
    async fn keeps_a_sample_for_five_seconds() {
        let (resources, clock) = host("linux", 0.0, unlimited_cgroup(), no_vm_stat());
        let first = resources.read().await;
        assert_eq!(first.sampled_at, 200);
        clock.0.fetch_add(4_999, Ordering::SeqCst);
        assert_eq!(resources.read().await, first);
        clock.0.fetch_add(1, Ordering::SeqCst);
        assert_eq!(resources.read().await.sampled_at, 5_400);
    }

    #[tokio::test]
    async fn reads_vm_stat_on_macos_and_no_linux_files() {
        let output = "Mach Virtual Memory Statistics: (page size of 16384 bytes)\n\
            Pages free:                               1000.\n\
            Pages active:                             5000.\n\
            Pages inactive:                           2000.\n\
            Pages speculative:                         500.\n";
        let (resources, _) = host(
            "darwin",
            0.5,
            with(&[("memory.max", &["1\n"])]),
            Arc::new(move || async move { output.to_owned() }.boxed()),
        );
        let snapshot = resources.read().await;
        assert_eq!(snapshot.available_memory_bytes, 3_500 * 16_384);
        assert_eq!(snapshot.total_memory_bytes, 4 * GIB);
        assert_eq!(snapshot.cpu_utilization, Some(0.5));

        // One that hangs or fails leaves `os.freemem()`.
        for vm_stat in [
            Arc::new(|| futures::future::pending().boxed()) as VmStat,
            Arc::new(|| async { String::new() }.boxed()) as VmStat,
        ] {
            let (resources, _) = host("darwin", 0.5, Files::new(), vm_stat);
            assert_eq!(resources.read().await.available_memory_bytes, GIB / 2);
        }
    }

    #[tokio::test]
    async fn uses_only_node_os_on_windows() {
        let (resources, _) = host("win32", 0.25, unlimited_cgroup(), no_vm_stat());
        let snapshot = resources.read().await;
        assert_eq!(
            serde_json::to_value(&snapshot).unwrap(),
            serde_json::json!({
                "sampledAt": 200, "cpuUtilization": 0.25, "cpuCount": 8,
                "availableMemoryBytes": GIB / 2, "totalMemoryBytes": 4 * GIB,
            })
        );
    }

    #[test]
    fn parses_cpu_lists() {
        assert_eq!(
            parse_cpu_list("0-3,8,10-11"),
            Some(HashSet::from([0, 1, 2, 3, 8, 10, 11]))
        );
        assert_eq!(parse_cpu_list("3-1"), Some(HashSet::new()));
        assert_eq!(parse_cpu_list(""), None);
        assert_eq!(parse_cpu_list("0-3,,8"), None);
        assert_eq!(parse_cpu_list("a-b"), None);
    }

    #[test]
    fn reads_linux_cpu_times_as_node_does() {
        assert_eq!(
            linux_cpus("cpu  9 9 9 9 9 9 9 9 0 0\ncpu0 1 2 3 4 5 6 7 8 0 0\nintr 5\n"),
            vec![CpuTimes {
                user: 10.0,
                nice: 20.0,
                sys: 30.0,
                idle: 40.0,
                irq: 60.0,
            }]
        );
    }

    #[test]
    fn counts_cpu_percentages_up_from_the_first_refresh() {
        let busy_and_idle = |counters: &CpuCounters| -> Vec<(f64, f64)> {
            let times = counters.times.iter();
            times.map(|times| (times.user, times.idle)).collect()
        };
        let mut counters = CpuCounters::default();
        // Neither 100 % nor 0 % of the first refresh counts.
        counters.record(&[100.0, 0.0], None);
        assert_eq!(busy_and_idle(&counters), [(0.0, 0.0), (0.0, 0.0)]);

        counters.record(&[25.0, 100.0], Some(Duration::from_millis(200)));
        assert_eq!(busy_and_idle(&counters), [(50.0, 150.0), (200.0, 0.0)]);

        counters.record(&[50.0, -1.0], Some(Duration::from_secs(5)));
        assert_eq!(
            busy_and_idle(&counters),
            [(2_550.0, 2_650.0), (200.0, 5_000.0)]
        );

        // Another number of CPUs starts over.
        counters.record(&[50.0], Some(Duration::from_secs(5)));
        assert_eq!(busy_and_idle(&counters), [(0.0, 0.0)]);
    }

    #[tokio::test]
    async fn reads_this_machine() {
        for os in [node_os(), Arc::new(SysinfoOs::default())] {
            let resources = make(HostResourcesInput {
                platform: ortres_shared::host_process::platform().to_owned(),
                os,
                read_file: read_file(),
                vm_stat: vm_stat(),
                clock: Arc::new(crate::device::local_device_host::scope::SystemClock),
            });
            let snapshot = resources.read().await;
            assert!(snapshot.cpu_count > 0, "{snapshot:?}");
            let utilization = snapshot.cpu_utilization.unwrap();
            assert!((0.0..=1.0).contains(&utilization), "{snapshot:?}");
            assert!(snapshot.total_memory_bytes > 64 * MIB, "{snapshot:?}");
            assert!(snapshot.available_memory_bytes > 0, "{snapshot:?}");
            assert!(
                snapshot.available_memory_bytes <= snapshot.total_memory_bytes,
                "{snapshot:?}"
            );
        }
    }

    #[tokio::test]
    async fn reads_a_file_and_gives_an_empty_text_without_one() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("cpu.max");
        std::fs::write(&path, "max 100000\n").unwrap();
        let read = read_file();
        assert_eq!(
            read(path.to_string_lossy().into_owned()).await,
            "max 100000\n"
        );
        let missing = directory.path().join("missing");
        assert_eq!(read(missing.to_string_lossy().into_owned()).await, "");
    }
}
