#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::atomic::{AtomicUsize, Ordering};

use futures::future::BoxFuture;
use futures::stream::{self, BoxStream};
use pretty_assertions::assert_eq;
use serde_json::json;
use tokio::sync::Notify;

use super::super::bridge::{Claim, Sampler};
use super::super::{DesktopReceiver, ExternalProcess, NativeMonitorClient};
use super::*;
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
use crate::vcs_branch::ChunkStream;

const SAMPLED_AT: i64 = 1_777_975_200_000;

fn process(pid: u32, ppid: u32, name: &str) -> Value {
    json!({
        "pid": pid, "ppid": ppid, "startTimeMs": 2_000, "runTimeMs": 4_000,
        "name": name, "command": name, "status": "Running", "cpuPercent": 1.5,
        "cpuTimeMs": 60, "residentBytes": 2_048, "virtualBytes": 4_096,
        "ioReadBytes": 300, "ioWriteBytes": 400, "ioSemantics": "storage",
    })
}

#[derive(Default)]
struct Seen {
    closed: AtomicUsize,
    close: Notify,
}

struct Fake {
    root: u32,
    seen: Arc<Seen>,
}

impl Fake {
    fn sample(&self) -> Value {
        let processes = [
            process(self.root, 1, "node"),
            process(self.root + 1, self.root, "codex"),
            // Sampled, but not under Node: what a second root would bring in.
            process(self.root + 2, 1, "stranger"),
        ];
        json!({
            "version": 3, "type": "snapshot", "sequence": 1, "sampledAtUnixMs": SAMPLED_AT,
            "collectionDurationMicros": 250, "scannedProcessCount": 3,
            "retainedProcessCount": 3, "inaccessibleProcessCount": 0,
            "processes": processes,
        })
    }
}

fn health() -> NativeMonitorClientHealth {
    NativeMonitorClientHealth {
        status: "healthy".to_owned(),
        hello: None,
        last_sample_at: None,
        last_error: None,
        restart_count: 0,
        sample_interval_ms: 1_000,
    }
}

impl NativeMonitorClient for Fake {
    fn subscribe_health(
        &self,
    ) -> (
        NativeMonitorClientHealth,
        BoxStream<'static, NativeMonitorClientHealth>,
    ) {
        (health(), stream::pending().boxed())
    }

    fn health(&self) -> BoxFuture<'_, NativeMonitorClientHealth> {
        async { health() }.boxed()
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
        stream::pending().boxed()
    }

    fn sample_now(&self) -> BoxFuture<'_, Result<NativeMonitorSnapshot, NativeMonitorClientError>> {
        let snapshot = self.sample();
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
    ) -> BoxFuture<'_, Result<Vec<ResourceMonitorSnapshotEvent>, NativeMonitorClientError>> {
        let sample = serde_json::from_value(self.sample()).unwrap();
        async move { Ok(vec![sample]) }.boxed()
    }

    fn retry(&self) -> BoxFuture<'_, bool> {
        async { true }.boxed()
    }
}

impl Sampler for Fake {
    fn close(&self) -> BoxFuture<'_, ()> {
        async {
            self.seen.closed.fetch_add(1, Ordering::SeqCst);
            self.seen.close.notify_one();
        }
        .boxed()
    }
}

/// A server with no desktop app above it.
struct NoDesktop;

impl DesktopReceiver for NoDesktop {
    fn subscribe_health(
        &self,
    ) -> (
        DesktopHostChannelHealth,
        BoxStream<'static, DesktopHostChannelHealth>,
    ) {
        (self.health(), stream::pending().boxed())
    }

    fn subscribe(
        &self,
    ) -> (
        Option<DesktopHostSnapshot>,
        BoxStream<'static, DesktopHostSnapshot>,
    ) {
        (None, stream::pending().boxed())
    }

    fn health(&self) -> DesktopHostChannelHealth {
        DesktopHostChannelHealth {
            status: "unavailable".to_owned(),
            last_sample_at: Some(None),
            last_error: Some(None),
        }
    }

    fn set_diagnostics_demand(
        &self,
        _enabled: bool,
    ) -> BoxFuture<'_, Result<(), DesktopHostControlError>> {
        async { Ok(()) }.boxed()
    }
}

fn resources() -> Resources {
    let mut resources = Resources::new();
    // The samples are dated `SAMPLED_AT`; history keeps what falls in the window before now.
    resources.now = || SAMPLED_AT + 1_000;
    resources
}

#[tokio::test]
async fn without_a_monitor_a_request_is_handed_back() {
    let handed_back = answer(&resources(), RETRY, json!({})).await;
    assert_eq!(handed_back, Err(crate::methods::hand_back()));
}

/// The client's stream until it names `pid`; the first snapshots can be from before a sample.
async fn next_with(stream: &mut ChunkStream, pid: u32) {
    let sampled = async {
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.unwrap();
            let processes = chunk[0]["processes"].as_array().unwrap();
            if processes
                .iter()
                .any(|entry| entry["identity"]["pid"] == pid)
            {
                return;
            }
        }
        panic!("the stream ended");
    };
    tokio::time::timeout(std::time::Duration::from_secs(30), sampled)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_client_stream_outlives_the_monitor_it_began_with() {
    let (resources, seen, claim) = running_alone().await;
    let mut client = resources.client_stream();
    next_with(&mut client, std::process::id()).await;
    drop(claim);
    let next = std::process::id() + 7;
    let waiting = next_with(&mut client, next);
    let restart = async {
        let claim = resources.claim().unwrap();
        let sampler = Arc::new(Fake { root: next, seen });
        resources.open(next, sampler, Arc::new(NoDesktop)).await;
        claim
    };
    let ((), _claim) = tokio::join!(waiting, restart);
}

#[tokio::test]
async fn hands_a_client_stream_to_node_without_a_monitor() {
    let resources = resources();
    let mut client = resources.client_stream();
    assert_eq!(client.next().await, Some(Err(crate::methods::hand_back())));
    assert_eq!(client.next().await, None);
}

/// Without Node: the tree of this process, which `Fake` gives one child that is not there.
async fn running_alone() -> (Resources, Arc<Seen>, Claim) {
    let resources = resources();
    let seen = Arc::new(Seen::default());
    let sampler = Arc::new(Fake {
        root: std::process::id(),
        seen: Arc::clone(&seen),
    });
    let claim = resources
        .run_alone(sampler, Arc::new(NoDesktop))
        .await
        .unwrap();
    (resources, seen, claim)
}

#[tokio::test]
async fn answers_from_its_own_tree_without_node() {
    let own = std::process::id();
    let (resources, seen, claim) = running_alone().await;
    let mut client = resources.client_stream();
    next_with(&mut client, own).await;
    drop(client);
    let diagnostics = answer(&resources, PROCESS_DIAGNOSTICS, json!({}));
    let diagnostics = diagnostics.await.unwrap();
    assert_eq!(diagnostics["serverPid"], own);
    let shown = diagnostics["processes"].as_array().unwrap().iter();
    let shown: Vec<_> = shown.map(|process| process["pid"].clone()).collect();
    // The list has all that was sampled, as Node's does. A signal goes to fewer of them.
    assert_eq!(shown, [json!(own + 1), json!(own + 2)]);
    let window = json!({ "windowMs": 60_000, "bucketMs": 1_000 });
    for tag in [PROCESS_HISTORY, MONITOR_HISTORY] {
        let history = answer(&resources, tag, window.clone()).await.unwrap();
        assert_eq!(history["retainedSampleCount"], 4, "{tag}");
    }
    let retry = answer(&resources, RETRY, json!({})).await.unwrap();
    assert_eq!(retry["accepted"], true);

    // There is one monitor, whoever asks for another.
    assert!(resources.claim().is_err());
    drop(claim);
    assert!(resources.running().is_none());
    seen.close.notified().await;
}

#[tokio::test]
async fn signals_nothing_outside_its_own_tree_without_node() {
    let own = std::process::id();
    let (resources, _seen, _claim) = running_alone().await;
    let server = "Refusing to signal the Ortres server process.".to_owned();
    let stranger = own + 2;
    let stale = own + 1;
    for (pid, started, message) in [
        (own, 2_000, server),
        (
            stranger,
            2_000,
            format!("Process {stranger} is not a signalable T3 backend descendant."),
        ),
        // The number went to another process since the client saw it.
        (
            stale,
            2_001,
            format!("Process {stale} no longer matches the selected process identity."),
        ),
    ] {
        let input = json!({ "pid": pid, "startTimeMs": started, "signal": "SIGKILL" });
        let result = answer(&resources, SIGNAL, input).await.unwrap();
        assert_eq!(result["signaled"], false, "{pid}");
        let message = json!({ "_tag": "Some", "value": message });
        assert_eq!(result["message"], message);
    }
}

#[test]
fn takes_only_the_inputs_node_reads_the_same_way() {
    let signal = json!({ "pid": 2, "startTimeMs": 0, "signal": "SIGINT" });
    let window = json!({ "windowMs": 0, "bucketMs": 0 });
    for (tag, payload) in [
        (PROCESS_DIAGNOSTICS, json!({})),
        (RETRY, json!({})),
        (SUBSCRIBE, json!({})),
        (PROCESS_HISTORY, window.clone()),
        (MONITOR_HISTORY, window),
        (SIGNAL, signal),
    ] {
        assert!(is_valid_input(tag, &payload), "{tag}");
    }
    for (tag, payload) in [
        (PROCESS_DIAGNOSTICS, json!(null)),
        (RETRY, json!({ "extra": 1 })),
        (SUBSCRIBE, json!(null)),
        (SUBSCRIBE, json!({ "extra": 1 })),
        (PROCESS_HISTORY, json!({ "windowMs": -1, "bucketMs": 1 })),
        (MONITOR_HISTORY, json!({ "windowMs": 1.5, "bucketMs": 1 })),
        (MONITOR_HISTORY, json!({ "windowMs": 1 })),
        (
            SIGNAL,
            json!({ "pid": 0, "startTimeMs": 0, "signal": "SIGINT" }),
        ),
        (
            SIGNAL,
            json!({ "pid": 2, "startTimeMs": 0, "signal": "SIGTERM" }),
        ),
        (SIGNAL, json!({ "pid": 2, "signal": "SIGINT" })),
    ] {
        assert!(!is_valid_input(tag, &payload), "{tag} {payload}");
    }
}

#[test]
fn signalling_needs_more_than_reading() {
    assert_eq!(scopes(SIGNAL), ["environment:maintain"]);
    assert_eq!(scopes(RETRY), ["environment:maintain", "diagnostics:read"]);
    assert_eq!(scopes(SUBSCRIBE), ["diagnostics:read"]);
}

/// The answers Node gave for one sample, recorded while it still sampled itself.
mod node_golden {
    use pretty_assertions::assert_eq;

    use super::*;

    const SERVER_PID: u32 = 4_000_000;

    /// `readAt` is the time of the call, and JSON has one kind of number.
    fn comparable(value: &Value) -> Value {
        match value {
            Value::Object(fields) => fields
                .iter()
                .map(|(key, field)| {
                    let field = if key == "readAt" {
                        json!("")
                    } else {
                        comparable(field)
                    };
                    (key.clone(), field)
                })
                .collect::<serde_json::Map<_, _>>()
                .into(),
            Value::Array(items) => items.iter().map(comparable).collect(),
            Value::Number(number) => number.as_f64().map_or(Value::Null, |number| json!(number)),
            other => other.clone(),
        }
    }

    struct Recorded {
        sample: Value,
    }

    impl NativeMonitorClient for Recorded {
        fn subscribe_health(
            &self,
        ) -> (
            NativeMonitorClientHealth,
            BoxStream<'static, NativeMonitorClientHealth>,
        ) {
            (recorded_health(), stream::pending().boxed())
        }

        fn health(&self) -> BoxFuture<'_, NativeMonitorClientHealth> {
            async { recorded_health() }.boxed()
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
            stream::pending().boxed()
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
            let sample = serde_json::from_value(self.sample.clone()).unwrap();
            async move { Ok(vec![sample]) }.boxed()
        }

        fn retry(&self) -> BoxFuture<'_, bool> {
            async { true }.boxed()
        }
    }

    impl Sampler for Recorded {
        fn close(&self) -> BoxFuture<'_, ()> {
            async {}.boxed()
        }
    }

    fn recorded_health() -> NativeMonitorClientHealth {
        NativeMonitorClientHealth {
            last_sample_at: crate::iso::format(SAMPLED_AT as f64),
            ..health()
        }
    }

    #[tokio::test]
    async fn answers_as_node_did_for_the_same_sample() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let path = std::env::var_os("CARGO_MANIFEST_DIR")
            .map_or_else(|| path.to_path_buf(), std::path::PathBuf::from)
            .join("../../fixtures/golden/resource-monitor/node.json");
        let golden: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let sample = golden["sample"].clone();
        // With the clock Node's test set.
        let resources = resources();
        let _claim = resources.claim().unwrap();
        let sampler = Arc::new(Recorded { sample });
        resources
            .open(SERVER_PID, sampler, Arc::new(NoDesktop))
            .await;

        let window = json!({ "windowMs": 60_000, "bucketMs": 60_000 });
        let signal = |pid: u32, start_time_ms: u64| json!({ "pid": pid, "startTimeMs": start_time_ms, "signal": "SIGINT" });
        for (name, tag, payload) in [
            ("getProcessDiagnostics", PROCESS_DIAGNOSTICS, json!({})),
            ("getProcessResourceHistory", PROCESS_HISTORY, window.clone()),
            ("getResourceMonitorHistory", MONITOR_HISTORY, window),
            ("retryResourceMonitor", RETRY, json!({})),
            ("signalServer", SIGNAL, signal(SERVER_PID, 2_000)),
            ("signalStale", SIGNAL, signal(SERVER_PID + 1, 1)),
        ] {
            let ours = answer(&resources, tag, payload).await.unwrap();
            assert_eq!(comparable(&ours), comparable(&golden[name]), "{name}");
        }

        // The stream carries the same snapshots.
        let mut client = resources.client_stream();
        let chunk = client.next().await.unwrap().unwrap();
        assert_eq!(chunk.len(), 1);
        let node = &golden["retryResourceMonitor"]["snapshot"];
        assert_eq!(comparable(&chunk[0]), comparable(node));
    }
}
