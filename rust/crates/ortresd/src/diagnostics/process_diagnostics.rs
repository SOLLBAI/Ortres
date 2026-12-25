#![allow(dead_code)]

//! Port of `apps/server/src/diagnostics/ProcessDiagnostics.ts`.

use std::fmt;
use std::sync::Arc;

use futures::future::{BoxFuture, FutureExt as _};
use serde::ser::SerializeMap as _;
use serde::{Deserialize, Serialize, Serializer};

use crate::resource_monitor::model::ResourceMonitorProcess;
use crate::resource_monitor::resource_monitor::{
    ResourceMonitor, ResourceMonitorRefreshFailed, ResourceMonitorSnapshot,
};

/// `ProcessSignalFailed`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessSignalFailed {
    pub pid: u64,
    pub signal: ServerProcessSignal,
    pub cause: String,
}

impl fmt::Display for ProcessSignalFailed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Failed to signal process {} with {}.",
            self.pid,
            self.signal.as_str()
        )
    }
}

impl std::error::Error for ProcessSignalFailed {}

/// The contract's `ServerProcessSignal`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ServerProcessSignal {
    #[serde(rename = "SIGINT")]
    Sigint,
    #[serde(rename = "SIGKILL")]
    Sigkill,
}

impl ServerProcessSignal {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sigint => "SIGINT",
            Self::Sigkill => "SIGKILL",
        }
    }
}

/// An Effect `Option` as `Schema.Option` writes it.
pub(super) fn option<T: Serialize, S: Serializer>(
    value: &Option<T>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let mut map = serializer.serialize_map(None)?;
    match value {
        Some(value) => {
            map.serialize_entry("_tag", "Some")?;
            map.serialize_entry("value", value)?;
        }
        None => map.serialize_entry("_tag", "None")?,
    }
    map.end()
}

/// The contract's `ServerProcessDiagnosticsEntry`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerProcessDiagnosticsEntry {
    pub pid: i64,
    pub start_time_ms: i64,
    pub ppid: i64,
    #[serde(serialize_with = "option")]
    pub pgid: Option<i64>,
    pub status: String,
    pub cpu_percent: f64,
    pub rss_bytes: i64,
    pub elapsed: String,
    pub command: String,
    pub depth: i64,
    pub child_pids: Vec<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ServerProcessDiagnosticsError {
    pub message: String,
}

/// The contract's `ServerProcessDiagnosticsResult`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerProcessDiagnosticsResult {
    pub server_pid: u32,
    pub read_at: String,
    pub process_count: usize,
    pub total_rss_bytes: i64,
    pub total_cpu_percent: f64,
    pub processes: Vec<ServerProcessDiagnosticsEntry>,
    #[serde(serialize_with = "option")]
    pub error: Option<ServerProcessDiagnosticsError>,
}

/// The input of `signal`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerSignalProcessInput {
    pub pid: u64,
    pub start_time_ms: i64,
    pub signal: ServerProcessSignal,
}

/// The contract's `ServerSignalProcessResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ServerSignalProcessResult {
    pub pid: u64,
    pub signal: ServerProcessSignal,
    pub signaled: bool,
    #[serde(serialize_with = "option")]
    pub message: Option<String>,
}

fn format_elapsed(run_time_ms: i64) -> String {
    let total_seconds = (run_time_ms / 1_000).max(0);
    let hours = total_seconds / 3_600;
    let minutes = (total_seconds % 3_600) / 60;
    let seconds = total_seconds % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

fn can_signal_category(category: &str) -> bool {
    matches!(category, "server-child" | "provider-root" | "terminal-root")
}

/// Whether the chain of parents from `parent` reaches `root`.
fn descends_from(processes: &[ResourceMonitorProcess], parent: i64, root: i64) -> bool {
    let mut visited = std::collections::HashSet::new();
    let mut current = parent;
    while visited.insert(current) {
        if current == root {
            return true;
        }
        let Some(entry) = processes.iter().find(|entry| entry.identity.pid == current) else {
            return false;
        };
        current = entry.ppid;
    }
    false
}

/// The parts of `ResourceMonitor` diagnostics reads.
pub trait DiagnosticsMonitor: Send + Sync {
    fn latest(&self) -> ResourceMonitorSnapshot;
    fn refresh(
        &self,
    ) -> BoxFuture<'_, Result<ResourceMonitorSnapshot, ResourceMonitorRefreshFailed>>;
}

impl DiagnosticsMonitor for ResourceMonitor {
    fn latest(&self) -> ResourceMonitorSnapshot {
        ResourceMonitor::latest(self)
    }

    fn refresh(
        &self,
    ) -> BoxFuture<'_, Result<ResourceMonitorSnapshot, ResourceMonitorRefreshFailed>> {
        ResourceMonitor::refresh(self).boxed()
    }
}

/// `process.kill(pid, signal)`.
type Kill =
    Arc<dyn Fn(u64, ServerProcessSignal) -> BoxFuture<'static, Result<(), String>> + Send + Sync>;

/// Node ends a Windows process outright for either signal.
#[cfg(windows)]
async fn process_kill(pid: u64, _signal: ServerProcessSignal) -> Result<(), String> {
    let taskkill = ortres_shared::windows_system::windows_system32_path(
        &|key| std::env::var(key).ok(),
        "taskkill.exe",
    );
    let mut command = tokio::process::Command::new(taskkill);
    command
        .args(["/F", "/PID", &pid.to_string()])
        .creation_flags(0x0800_0000);
    let output = command.output().await.map_err(|error| error.to_string())?;
    if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).into_owned())
    }
}

#[cfg(target_os = "linux")]
async fn process_kill(pid: u64, signal: ServerProcessSignal) -> Result<(), String> {
    let signal = match signal {
        ServerProcessSignal::Sigint => rustix::process::Signal::INT,
        ServerProcessSignal::Sigkill => rustix::process::Signal::KILL,
    };
    let target = i32::try_from(pid)
        .ok()
        .filter(|pid| *pid > 0)
        .and_then(rustix::process::Pid::from_raw)
        .ok_or_else(|| "kill ESRCH".to_owned())?;
    rustix::process::kill_process(target, signal).map_err(|error| error.to_string())
}

#[cfg(all(unix, not(target_os = "linux")))]
async fn process_kill(pid: u64, signal: ServerProcessSignal) -> Result<(), String> {
    let pid = i32::try_from(pid)
        .ok()
        .filter(|pid| *pid > 0)
        .ok_or_else(|| "kill ESRCH".to_owned())?;
    let name = match signal {
        ServerProcessSignal::Sigint => "INT",
        ServerProcessSignal::Sigkill => "KILL",
    };
    let status = tokio::process::Command::new("/bin/kill")
        .args(["-s", name, &pid.to_string()])
        .status()
        .await
        .map_err(|error| error.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err("kill failed".to_owned())
    }
}

/// `ProcessDiagnostics`.
pub struct ProcessDiagnostics {
    monitor: Arc<dyn DiagnosticsMonitor>,
    /// Node's `process.pid`: the only tree whose processes may be signalled.
    server_pid: u32,
    kill: Kill,
}

/// `make`.
pub fn make(monitor: Arc<dyn DiagnosticsMonitor>) -> ProcessDiagnostics {
    make_for_server(monitor, std::process::id())
}

/// `make` for a server that is another process.
pub fn make_for_server(
    monitor: Arc<dyn DiagnosticsMonitor>,
    server_pid: u32,
) -> ProcessDiagnostics {
    ProcessDiagnostics {
        monitor,
        server_pid,
        kill: Arc::new(|pid, signal| process_kill(pid, signal).boxed()),
    }
}

/// `layer`.
pub fn layer(monitor: Arc<dyn DiagnosticsMonitor>) -> ProcessDiagnostics {
    make(monitor)
}

impl ProcessDiagnostics {
    pub async fn read(&self) -> ServerProcessDiagnosticsResult {
        let snapshot = match self.monitor.refresh().await {
            Ok(snapshot) => snapshot,
            Err(_) => self.monitor.latest(),
        };
        let processes: Vec<ServerProcessDiagnosticsEntry> = snapshot
            .processes
            .into_iter()
            .filter(|entry| can_signal_category(&entry.category))
            .map(|entry| ServerProcessDiagnosticsEntry {
                pid: entry.identity.pid,
                start_time_ms: entry.identity.start_time_ms,
                ppid: entry.ppid,
                pgid: None,
                status: Some(entry.status)
                    .filter(|status| !status.is_empty())
                    .unwrap_or_else(|| "Unknown".to_owned()),
                cpu_percent: entry.cpu_percent,
                rss_bytes: entry.resident_bytes,
                elapsed: format_elapsed(entry.run_time_ms),
                command: [entry.command, entry.name]
                    .into_iter()
                    .find(|text| !text.is_empty())
                    .unwrap_or_else(|| "unknown".to_owned()),
                depth: (entry.depth - 1).max(0),
                child_pids: entry.child_pids,
            })
            .collect();
        ServerProcessDiagnosticsResult {
            server_pid: self.server_pid,
            read_at: crate::iso::format(snapshot.read_at_ms as f64).unwrap_or_default(),
            process_count: processes.len(),
            total_rss_bytes: processes.iter().map(|entry| entry.rss_bytes).sum(),
            total_cpu_percent: processes
                .iter()
                .fold(0.0, |total, entry| total + entry.cpu_percent),
            processes,
            error: snapshot
                .health
                .native
                .last_error
                .map(|message| ServerProcessDiagnosticsError { message }),
        }
    }

    pub async fn signal(&self, input: ServerSignalProcessInput) -> ServerSignalProcessResult {
        let ServerSignalProcessInput {
            pid,
            start_time_ms,
            signal,
        } = input;
        let refused = |message: String| ServerSignalProcessResult {
            pid,
            signal,
            signaled: false,
            message: Some(message),
        };
        // Neither the server nor, when ortresd started it, ortresd itself.
        if pid == u64::from(self.server_pid) || pid == u64::from(std::process::id()) {
            return refused("Refusing to signal the Ortres server process.".to_owned());
        }
        let Ok(current) = self.monitor.refresh().await else {
            return refused(format!(
                "Could not refresh process {pid}; refusing to signal a stale identity."
            ));
        };
        let Some(selected) = current.processes.iter().find(|entry| {
            u64::try_from(entry.identity.pid) == Ok(pid)
                && entry.identity.start_time_ms == start_time_ms
        }) else {
            return refused(format!(
                "Process {pid} no longer matches the selected process identity."
            ));
        };
        if !can_signal_category(&selected.category) {
            return refused(format!(
                "Process {pid} is not a signalable T3 backend descendant."
            ));
        }
        // Narrower than the category: a second sampled tree must never widen what may be signalled.
        if !descends_from(
            &current.processes,
            selected.ppid,
            i64::from(self.server_pid),
        ) {
            return refused(format!(
                "Process {pid} is not a signalable T3 backend descendant."
            ));
        }
        match (self.kill)(pid, signal).await {
            Ok(()) => ServerSignalProcessResult {
                pid,
                signal,
                signaled: true,
                message: None,
            },
            Err(cause) => refused(ProcessSignalFailed { pid, signal, cause }.to_string()),
        }
    }
}

/// A resource monitor over a scripted native client, for this module's and its sibling's tests.
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(super) mod test_support {
    use std::sync::Arc;

    use futures::future::{BoxFuture, FutureExt as _};
    use futures::stream::{self, BoxStream, StreamExt as _};
    use serde_json::{Value, json};

    use crate::resource_attribution;
    use crate::resource_monitor::desktop_host_channel::record_desktop_host_sample_health::{
        DesktopHostPowerSnapshot, DesktopHostSnapshot,
    };
    use crate::resource_monitor::desktop_host_channel::{
        DesktopHostChannelHealth, DesktopHostControlError,
    };
    use crate::resource_monitor::model::ResourceMonitorSnapshotEvent;
    use crate::resource_monitor::native_monitor_client::{
        NativeMonitorClientError, NativeMonitorClientHealth, NativeMonitorSnapshot,
    };
    use crate::resource_monitor::resource_monitor::{
        DesktopReceiver, ExternalProcess, NativeMonitorClient, ResourceMonitor, make,
    };

    // 2026-05-05T10:00:00.000Z
    pub const SAMPLED_AT: i64 = 1_777_975_200_000;

    pub fn process(pid: u32, ppid: u32, name: &str, command: &str) -> Value {
        json!({
            "pid": pid, "ppid": ppid, "startTimeMs": 2_000, "runTimeMs": 4_000,
            "name": name, "command": command, "status": "Running", "cpuPercent": 1.5,
            "cpuTimeMs": 60, "residentBytes": 2_048, "virtualBytes": 4_096,
            "ioReadBytes": 300, "ioWriteBytes": 400, "ioSemantics": "storage",
        })
    }

    pub fn snapshot(processes: &[Value]) -> Value {
        json!({
            "version": 3, "type": "snapshot", "sequence": 1, "sampledAtUnixMs": SAMPLED_AT,
            "collectionDurationMicros": 250, "scannedProcessCount": processes.len(),
            "retainedProcessCount": processes.len(), "inaccessibleProcessCount": 0,
            "processes": processes,
        })
    }

    struct FakeNative {
        sample: Value,
        history: Vec<ResourceMonitorSnapshotEvent>,
    }

    fn native_health() -> NativeMonitorClientHealth {
        NativeMonitorClientHealth {
            status: "healthy".to_owned(),
            hello: None,
            last_sample_at: Some("2026-05-05T10:00:00.000Z".to_owned()),
            last_error: None,
            restart_count: 0,
            sample_interval_ms: 1_000,
        }
    }

    impl NativeMonitorClient for FakeNative {
        fn subscribe_health(
            &self,
        ) -> (
            NativeMonitorClientHealth,
            BoxStream<'static, NativeMonitorClientHealth>,
        ) {
            (native_health(), stream::empty().boxed())
        }

        fn health(&self) -> BoxFuture<'_, NativeMonitorClientHealth> {
            async { native_health() }.boxed()
        }

        fn set_external_processes(
            &self,
            _processes: Vec<ExternalProcess>,
        ) -> BoxFuture<'_, Result<(), NativeMonitorClientError>> {
            async { Ok(()) }.boxed()
        }

        fn set_host_power_state(
            &self,
            _power: DesktopHostPowerSnapshot,
        ) -> BoxFuture<'_, Result<(), NativeMonitorClientError>> {
            async { Ok(()) }.boxed()
        }

        fn snapshots(
            &self,
        ) -> BoxStream<'static, Result<NativeMonitorSnapshot, NativeMonitorClientError>> {
            stream::empty().boxed()
        }

        fn sample_now(
            &self,
        ) -> BoxFuture<'_, Result<NativeMonitorSnapshot, NativeMonitorClientError>> {
            let snapshot = self.sample.clone();
            async move {
                Ok(NativeMonitorSnapshot {
                    generation: 0,
                    snapshot,
                })
            }
            .boxed()
        }

        fn read_history(
            &self,
            _window_ms: i64,
        ) -> BoxFuture<'_, Result<Vec<ResourceMonitorSnapshotEvent>, NativeMonitorClientError>>
        {
            let history = self.history.clone();
            async { Ok(history) }.boxed()
        }

        fn retry(&self) -> BoxFuture<'_, bool> {
            async { false }.boxed()
        }
    }

    struct FakeDesktop(Option<DesktopHostSnapshot>);

    fn desktop_health() -> DesktopHostChannelHealth {
        DesktopHostChannelHealth {
            status: "unavailable".to_owned(),
            last_sample_at: None,
            last_error: None,
        }
    }

    impl DesktopReceiver for FakeDesktop {
        fn subscribe_health(
            &self,
        ) -> (
            DesktopHostChannelHealth,
            BoxStream<'static, DesktopHostChannelHealth>,
        ) {
            (desktop_health(), stream::empty().boxed())
        }

        fn subscribe(
            &self,
        ) -> (
            Option<DesktopHostSnapshot>,
            BoxStream<'static, DesktopHostSnapshot>,
        ) {
            (self.0.clone(), stream::empty().boxed())
        }

        fn health(&self) -> DesktopHostChannelHealth {
            desktop_health()
        }

        fn set_diagnostics_demand(
            &self,
            _enabled: bool,
        ) -> BoxFuture<'_, Result<(), DesktopHostControlError>> {
            async { Ok(()) }.boxed()
        }
    }

    pub async fn monitor(
        sample: Value,
        history: Vec<Value>,
        desktop: Option<Value>,
    ) -> Arc<ResourceMonitor> {
        let history = history
            .into_iter()
            .map(|value| serde_json::from_value(value).unwrap())
            .collect();
        let desktop = desktop.map(|value| serde_json::from_value(value).unwrap());
        Arc::new(
            make(
                Arc::new(FakeNative { sample, history }),
                Arc::new(FakeDesktop(desktop)),
                Arc::new(resource_attribution::make()),
                Arc::new(|| SAMPLED_AT),
            )
            .await,
        )
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::process::Stdio;
    use std::sync::{Mutex, PoisonError};

    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::test_support::{SAMPLED_AT, monitor, process, snapshot};
    use super::*;
    use crate::resource_monitor::native_monitor_client::{
        NativeMonitorClientError, NativeMonitorStreamClosed,
    };

    fn server_pid() -> u32 {
        std::process::id()
    }

    fn child_pid() -> u32 {
        server_pid() + 1
    }

    fn input(pid: u32, signal: ServerProcessSignal) -> ServerSignalProcessInput {
        ServerSignalProcessInput {
            pid: u64::from(pid),
            start_time_ms: 2_000,
            signal,
        }
    }

    fn refused(pid: u32, signal: ServerProcessSignal, message: &str) -> ServerSignalProcessResult {
        ServerSignalProcessResult {
            pid: u64::from(pid),
            signal,
            signaled: false,
            message: Some(message.to_owned()),
        }
    }

    type Signals = Arc<Mutex<Vec<(u64, ServerProcessSignal)>>>;

    /// Records signals instead of sending them.
    fn recording(
        monitor: Arc<dyn DiagnosticsMonitor>,
        outcome: Result<(), String>,
    ) -> (ProcessDiagnostics, Signals) {
        let sent = Signals::default();
        let sink = Arc::clone(&sent);
        let kill: Kill = Arc::new(move |pid, signal| {
            sink.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((pid, signal));
            let outcome = outcome.clone();
            async { outcome }.boxed()
        });
        (
            ProcessDiagnostics {
                monitor,
                server_pid: server_pid(),
                kill,
            },
            sent,
        )
    }

    fn sent(signals: &Signals) -> usize {
        signals.lock().unwrap_or_else(PoisonError::into_inner).len()
    }

    // ProcessDiagnostics.test.ts:56 "rejects stale process identities before signaling"
    #[tokio::test]
    async fn rejects_stale_process_identities_before_signaling() {
        let (diagnostics, signals) =
            recording(monitor(snapshot(&[]), Vec::new(), None).await, Ok(()));

        let result = diagnostics
            .signal(input(child_pid(), ServerProcessSignal::Sigint))
            .await;

        assert_eq!(
            result,
            refused(
                child_pid(),
                ServerProcessSignal::Sigint,
                &format!(
                    "Process {} no longer matches the selected process identity.",
                    child_pid()
                ),
            )
        );
        assert_eq!(sent(&signals), 0);
    }

    struct FailingRefresh(ResourceMonitorSnapshot);

    impl DiagnosticsMonitor for FailingRefresh {
        fn latest(&self) -> ResourceMonitorSnapshot {
            self.0.clone()
        }

        fn refresh(
            &self,
        ) -> BoxFuture<'_, Result<ResourceMonitorSnapshot, ResourceMonitorRefreshFailed>> {
            async {
                Err(ResourceMonitorRefreshFailed {
                    operation: "refresh".to_owned(),
                    cause: NativeMonitorClientError::StreamClosed(NativeMonitorStreamClosed {
                        tag: "NativeMonitorStreamClosed".to_owned(),
                    }),
                })
            }
            .boxed()
        }
    }

    // ProcessDiagnostics.test.ts:82 "refuses to signal when a fresh identity check cannot be
    // collected"
    #[tokio::test]
    async fn refuses_to_signal_when_a_fresh_identity_check_cannot_be_collected() {
        let sample = snapshot(&[process(
            child_pid(),
            server_pid(),
            "agent",
            "codex app-server",
        )]);
        let stale = monitor(sample, Vec::new(), None).await.latest();
        let (diagnostics, signals) = recording(Arc::new(FailingRefresh(stale)), Ok(()));

        let result = diagnostics
            .signal(input(child_pid(), ServerProcessSignal::Sigint))
            .await;

        assert_eq!(
            result,
            refused(
                child_pid(),
                ServerProcessSignal::Sigint,
                &format!(
                    "Could not refresh process {}; refusing to signal a stale identity.",
                    child_pid()
                ),
            )
        );
        assert_eq!(sent(&signals), 0);
    }

    // ProcessDiagnostics.test.ts:138 "rejects Electron processes as signal targets"
    #[tokio::test]
    async fn rejects_electron_processes_as_signal_targets() {
        let sample = snapshot(&[process(child_pid(), 1, "electron", "electron")]);
        let desktop = json!({
            "version": 1, "type": "desktopHost", "sequence": 1, "sampledAtUnixMs": SAMPLED_AT,
            "electronPid": child_pid(),
            "power": {
                "source": "electron-main", "idle": "false", "idleSeconds": 0, "locked": "false",
                "suspended": false, "onBattery": "false", "lowPowerMode": "unknown",
                "thermalState": "nominal", "stale": false,
                "updatedAt": "2026-05-05T10:00:00.000Z",
            },
            "speedLimitPercent": null,
            "electronProcesses": [{
                "pid": child_pid(), "creationTimeMs": 2_000, "type": "Browser",
                "name": "electron", "cpuPercent": 1.5, "idleWakeupsPerSecond": 0,
                "workingSetBytes": 2_048, "peakWorkingSetBytes": 2_048,
            }],
        });
        let (diagnostics, signals) =
            recording(monitor(sample, Vec::new(), Some(desktop)).await, Ok(()));

        let result = diagnostics
            .signal(input(child_pid(), ServerProcessSignal::Sigkill))
            .await;

        assert_eq!(
            result,
            refused(
                child_pid(),
                ServerProcessSignal::Sigkill,
                &format!(
                    "Process {} is not a signalable T3 backend descendant.",
                    child_pid()
                ),
            )
        );
        assert_eq!(sent(&signals), 0);

        let read = diagnostics.read().await;
        assert_eq!(read.processes, []);
        assert_eq!(read.process_count, 0);
        assert_eq!(read.total_cpu_percent, 0.0);
        assert_eq!(read.total_rss_bytes, 0);
    }

    #[tokio::test]
    async fn lists_descendants_and_writes_them_as_the_contract_does() {
        let sample = snapshot(&[process(child_pid(), server_pid(), "agent", "")]);
        let (diagnostics, _) = recording(monitor(sample, Vec::new(), None).await, Ok(()));
        let read = serde_json::to_value(diagnostics.read().await).unwrap();
        assert_eq!(read["serverPid"], server_pid());
        assert_eq!(read["readAt"], "2026-05-05T10:00:00.000Z");
        assert_eq!(read["error"], json!({"_tag": "None"}));
        assert_eq!(read["processCount"], 1);
        assert_eq!(read["totalRssBytes"], 2_048);
        assert_eq!(read["totalCpuPercent"], 1.5);
        assert_eq!(
            read["processes"],
            json!([{
                "pid": child_pid(), "startTimeMs": 2_000, "ppid": server_pid(),
                "pgid": {"_tag": "None"}, "status": "Running", "cpuPercent": 1.5,
                "rssBytes": 2_048, "elapsed": "0:04", "command": "agent", "depth": 0,
                "childPids": [],
            }])
        );
    }

    #[test]
    fn formats_elapsed_time() {
        for (run_time_ms, text) in [
            (-5_000, "0:00"),
            (999, "0:00"),
            (65_000, "1:05"),
            (3_600_000, "1:00:00"),
            (3_725_000, "1:02:05"),
        ] {
            assert_eq!(format_elapsed(run_time_ms), text, "{run_time_ms}");
        }
    }

    #[tokio::test]
    async fn never_signals_itself_and_reports_a_signal_that_fails() {
        let sample = snapshot(&[process(child_pid(), server_pid(), "agent", "agent")]);
        let (diagnostics, signals) = recording(
            monitor(sample, Vec::new(), None).await,
            Err("kill EPERM".to_owned()),
        );
        assert_eq!(
            diagnostics
                .signal(input(server_pid(), ServerProcessSignal::Sigkill))
                .await,
            refused(
                server_pid(),
                ServerProcessSignal::Sigkill,
                "Refusing to signal the Ortres server process.",
            )
        );
        assert_eq!(sent(&signals), 0);
        assert_eq!(
            diagnostics
                .signal(input(child_pid(), ServerProcessSignal::Sigint))
                .await,
            refused(
                child_pid(),
                ServerProcessSignal::Sigint,
                &format!("Failed to signal process {} with SIGINT.", child_pid()),
            )
        );
        assert_eq!(sent(&signals), 1);
    }

    #[tokio::test]
    async fn signals_a_matching_descendant_this_test_started() {
        // Waits on its input, which stays open until it is signaled.
        let mut command = if cfg!(windows) {
            let mut command = tokio::process::Command::new("cmd.exe");
            command.args(["/D", "/C", "pause"]);
            command
        } else {
            tokio::process::Command::new("cat")
        };
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let _stdin = child.stdin.take();
        let pid = child.id().unwrap();
        let sample = snapshot(&[process(pid, server_pid(), "agent", "agent")]);
        let diagnostics = make(monitor(sample, Vec::new(), None).await);

        let result = diagnostics
            .signal(input(pid, ServerProcessSignal::Sigkill))
            .await;

        assert_eq!(
            result,
            ServerSignalProcessResult {
                pid: u64::from(pid),
                signal: ServerProcessSignal::Sigkill,
                signaled: true,
                message: None,
            }
        );
        assert!(!child.wait().await.unwrap().success());
    }

    struct Fixed(ResourceMonitorSnapshot);

    impl DiagnosticsMonitor for Fixed {
        fn latest(&self) -> ResourceMonitorSnapshot {
            self.0.clone()
        }

        fn refresh(
            &self,
        ) -> BoxFuture<'_, Result<ResourceMonitorSnapshot, ResourceMonitorRefreshFailed>> {
            async { Ok(self.0.clone()) }.boxed()
        }
    }

    // A sampled process outside the server's tree, however it is labelled.
    #[tokio::test]
    async fn refuses_a_server_child_that_does_not_descend_from_the_server() {
        let stranger = server_pid() + 40;
        let sample = snapshot(&[process(child_pid(), server_pid(), "agent", "codex")]);
        let mut listed = monitor(sample, Vec::new(), None).await.latest();
        listed.processes = monitor(
            snapshot(&[process(child_pid(), server_pid(), "agent", "codex")]),
            Vec::new(),
            None,
        )
        .await
        .refresh()
        .await
        .unwrap()
        .processes;
        listed.processes[0].ppid = i64::from(stranger);
        let (diagnostics, signals) = recording(Arc::new(Fixed(listed)), Ok(()));

        let result = diagnostics
            .signal(input(child_pid(), ServerProcessSignal::Sigkill))
            .await;

        assert_eq!(
            result,
            refused(
                child_pid(),
                ServerProcessSignal::Sigkill,
                &format!(
                    "Process {} is not a signalable T3 backend descendant.",
                    child_pid()
                ),
            )
        );
        assert_eq!(sent(&signals), 0);
    }
}
