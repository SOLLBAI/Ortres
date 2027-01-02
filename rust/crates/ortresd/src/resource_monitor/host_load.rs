//! Warns when the machine is short of memory, disk or CPU, and tells managers what it sees.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::watch;

use crate::provider::antigravity_installation::free_space::read_disk;
use crate::resource_monitor::host_resources::{
    HostResourcesInput, make, node_os, read_file, vm_stat,
};

const GIB: u64 = 1024 * 1024 * 1024;
const MIB: u64 = 1024 * 1024;
const SAMPLE_INTERVAL: Duration = Duration::from_secs(5);

const LEVELS: [&str; 4] = ["ok", "elevated", "severe", "unknown"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Ok,
    Elevated,
    Severe,
    Unknown,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => LEVELS[0],
            Self::Elevated => LEVELS[1],
            Self::Severe => LEVELS[2],
            Self::Unknown => LEVELS[3],
        }
    }

    fn rank(self) -> u8 {
        match self {
            Self::Ok => 0,
            Self::Elevated => 1,
            Self::Severe => 2,
            Self::Unknown => 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentLoad {
    pub label: String,
    pub detail: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct HostSample {
    /// `(available, total)` bytes.
    pub memory: Option<(u64, u64)>,
    pub disk_free_bytes: Option<u64>,
    /// Utilization of all CPUs, from 0 to 1.
    pub cpu: Option<f64>,
    pub agents: Vec<AgentLoad>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HostLoadWarning {
    pub kind: &'static str,
    pub level: Level,
    pub message: String,
    pub agents: Vec<AgentLoad>,
}

impl HostLoadWarning {
    fn to_value(&self) -> Value {
        json!({
            "kind": self.kind,
            "level": self.level.as_str(),
            "message": self.message,
            "agents": self.agents.iter().map(|agent| json!({
                "label": agent.label,
                "detail": agent.detail,
            })).collect::<Vec<_>>(),
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct HostLoadSnapshot {
    pub memory: Level,
    pub disk: Level,
    pub cpu: Level,
    pub warning: Option<HostLoadWarning>,
}

impl HostLoadSnapshot {
    fn unknown() -> Self {
        Self {
            memory: Level::Unknown,
            disk: Level::Unknown,
            cpu: Level::Unknown,
            warning: None,
        }
    }

    /// Levels and the most urgent warning from one sample.
    pub fn from_sample(sample: HostSample) -> Self {
        let memory = sample.memory.map_or(Level::Unknown, |(available, total)| {
            if total == 0 {
                Level::Unknown
            } else if available < 512 * MIB || (available as f64) < total as f64 * 0.05 {
                Level::Severe
            } else if available < GIB || (available as f64) < total as f64 * 0.10 {
                Level::Elevated
            } else {
                Level::Ok
            }
        });
        let disk = sample.disk_free_bytes.map_or(Level::Unknown, |free| {
            if free < GIB {
                Level::Severe
            } else if free < 5 * GIB {
                Level::Elevated
            } else {
                Level::Ok
            }
        });
        let cpu = sample.cpu.map_or(Level::Unknown, |utilization| {
            if !utilization.is_finite() || utilization < 0.0 {
                Level::Unknown
            } else if utilization >= 0.9 {
                Level::Severe
            } else if utilization >= 0.75 {
                Level::Elevated
            } else {
                Level::Ok
            }
        });
        let top_agents = || {
            sample
                .agents
                .iter()
                .take(3)
                .cloned()
                .collect::<Vec<AgentLoad>>()
        };
        let warning = match (
            memory.rank() >= Level::Elevated.rank(),
            disk.rank() >= Level::Elevated.rank(),
            cpu.rank() >= Level::Elevated.rank(),
        ) {
            (true, _, _) => {
                let (available, total) = sample.memory.unwrap_or_default();
                Some(HostLoadWarning {
                    kind: "memory",
                    level: memory,
                    message: format!(
                        "Low memory: {} GB free of {} GB.",
                        gigabytes(available),
                        gigabytes(total)
                    ),
                    agents: top_agents(),
                })
            }
            (_, true, _) => Some(HostLoadWarning {
                kind: "disk",
                level: disk,
                message: format!(
                    "Low disk space: {} GB free.",
                    gigabytes(sample.disk_free_bytes.unwrap_or_default())
                ),
                agents: Vec::new(),
            }),
            (_, _, true) => Some(HostLoadWarning {
                kind: "cpu",
                level: cpu,
                message: format!(
                    "High CPU load: {:.0}% busy.",
                    sample.cpu.unwrap_or_default() * 100.0
                ),
                agents: top_agents(),
            }),
            _ => None,
        };
        Self {
            memory,
            disk,
            cpu,
            warning,
        }
    }

    pub fn to_value(&self) -> Value {
        json!({
            "memory": self.memory.as_str(),
            "disk": self.disk.as_str(),
            "cpu": self.cpu.as_str(),
            "warning": self.warning.as_ref().map_or(Value::Null, HostLoadWarning::to_value),
        })
    }

    fn note(&self) -> &str {
        if let Some(warning) = &self.warning {
            return &warning.message;
        }
        if [self.memory, self.disk, self.cpu]
            .iter()
            .all(|level| *level == Level::Ok)
        {
            "Machine load is normal."
        } else {
            "Machine load is unknown; hold off starting new agents unless sure."
        }
    }

    pub fn capabilities_value(&self) -> Value {
        json!({
            "memory": self.memory.as_str(),
            "disk": self.disk.as_str(),
            "cpu": self.cpu.as_str(),
            "note": self.note(),
        })
    }
}

fn gigabytes(bytes: u64) -> f64 {
    bytes as f64 / GIB as f64
}

/// Judges one sample and publishes it when its warning changes.
pub struct HostLoadMonitor {
    snapshot: Mutex<HostLoadSnapshot>,
    changed: watch::Sender<Value>,
}

impl HostLoadMonitor {
    pub fn new() -> Self {
        let snapshot = HostLoadSnapshot::unknown();
        let (changed, _) = watch::channel(snapshot.to_value());
        Self {
            snapshot: Mutex::new(snapshot),
            changed,
        }
    }

    pub fn snapshot(&self) -> HostLoadSnapshot {
        self.snapshot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn subscribe(&self) -> watch::Receiver<Value> {
        self.changed.subscribe()
    }

    /// Updates the snapshot; `true` when the published value changed.
    pub fn observe(&self, sample: HostSample) -> bool {
        let next = HostLoadSnapshot::from_sample(sample);
        let mut current = self.snapshot.lock().unwrap_or_else(PoisonError::into_inner);
        if *current == next {
            return false;
        }
        *current = next.clone();
        let _ = self.changed.send(next.to_value());
        true
    }
}

impl Default for HostLoadMonitor {
    fn default() -> Self {
        Self::new()
    }
}

static MONITOR: OnceLock<HostLoadMonitor> = OnceLock::new();
static STARTED: AtomicBool = AtomicBool::new(false);

pub fn monitor() -> &'static HostLoadMonitor {
    MONITOR.get_or_init(HostLoadMonitor::new)
}

pub fn current_snapshot() -> HostLoadSnapshot {
    monitor().snapshot()
}

pub fn current_value() -> Value {
    current_snapshot().to_value()
}

pub fn capabilities_value() -> Value {
    current_snapshot().capabilities_value()
}

pub fn subscribe() -> watch::Receiver<Value> {
    monitor().subscribe()
}

/// Samples this machine every few seconds for the life of the server.
pub fn start() {
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    if tokio::runtime::Handle::try_current().is_err() {
        STARTED.store(false, Ordering::SeqCst);
        return;
    }
    tokio::spawn(async {
        let resources = Arc::new(make(HostResourcesInput {
            platform: ortres_shared::host_process::platform().to_owned(),
            os: node_os(),
            read_file: read_file(),
            vm_stat: vm_stat(),
            clock: Arc::new(crate::device::local_device_host::scope::SystemClock),
        }));
        loop {
            let snapshot = resources.read().await;
            let memory = (snapshot.total_memory_bytes > 0)
                .then_some((snapshot.available_memory_bytes, snapshot.total_memory_bytes));
            let disk_free_bytes = tokio::task::spawn_blocking(|| {
                let directory = std::env::current_dir().unwrap_or_default();
                read_disk(&directory).map(|(_, free)| free)
            })
            .await
            .ok()
            .flatten();
            monitor().observe(HostSample {
                memory,
                disk_free_bytes,
                cpu: snapshot.cpu_utilization,
                agents: Vec::new(),
            });
            tokio::time::sleep(SAMPLE_INTERVAL).await;
        }
    });
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[tokio::test]
    async fn crossing_a_threshold_publishes_one_warning_and_clearing_removes_it() {
        let monitor = HostLoadMonitor::new();
        let mut rx = monitor.subscribe();
        assert_eq!(monitor.snapshot().memory, Level::Unknown);
        assert_eq!(monitor.snapshot().capabilities_value()["memory"], "unknown");

        let low = HostSample {
            memory: Some((256 * MIB, 16 * GIB)),
            disk_free_bytes: Some(50 * GIB),
            cpu: Some(0.1),
            agents: vec![AgentLoad {
                label: "codex".to_owned(),
                detail: "2.1 GB".to_owned(),
            }],
        };
        assert!(monitor.observe(low.clone()));
        rx.changed().await.unwrap();
        let value = rx.borrow_and_update().clone();
        assert_eq!(value["memory"], "severe");
        assert_eq!(value["warning"]["kind"], "memory");
        assert_eq!(value["warning"]["level"], "severe");
        assert_eq!(value["warning"]["agents"][0]["label"], "codex");
        assert!(!monitor.observe(low));
        assert!(!rx.has_changed().unwrap());

        let clear = HostSample {
            memory: Some((12 * GIB, 16 * GIB)),
            disk_free_bytes: Some(50 * GIB),
            cpu: Some(0.1),
            agents: Vec::new(),
        };
        assert!(monitor.observe(clear));
        rx.changed().await.unwrap();
        let value = rx.borrow_and_update().clone();
        assert_eq!(value["warning"], Value::Null);
        assert_eq!(value["memory"], "ok");
        assert_eq!(monitor.snapshot().note(), "Machine load is normal.");
    }

    #[test]
    fn unmeasured_levels_stay_unknown() {
        let snapshot = HostLoadSnapshot::from_sample(HostSample::default());
        assert_eq!(
            snapshot.capabilities_value(),
            json!({
                "memory": "unknown",
                "disk": "unknown",
                "cpu": "unknown",
                "note": "Machine load is unknown; hold off starting new agents unless sure.",
            })
        );
    }
}
