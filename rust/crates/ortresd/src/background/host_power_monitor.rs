#![allow(dead_code)]
//! Port of `apps/server/src/background/HostPowerMonitor.ts`.

use std::sync::{Arc, Mutex, PoisonError};

use jiff::Timestamp;
use tokio::sync::broadcast;
use tokio::sync::broadcast::error::RecvError;
use tokio::task::JoinSet;

use crate::resource_monitor::desktop_host_channel::record_desktop_host_sample_health::{
    BackgroundBooleanState, DesktopHostPowerSnapshot, DesktopHostSnapshot, HostPowerSource,
    HostPowerThermalState, SnapshotAndChanges,
};

/// The contract's `HostPowerSnapshot`.
pub type HostPowerSnapshot = DesktopHostPowerSnapshot;

/// `HostPowerMonitor`.
pub struct HostPowerMonitor {
    latest: Mutex<HostPowerSnapshot>,
    changes: broadcast::Sender<HostPowerSnapshot>,
}

fn make_unknown_snapshot(source: HostPowerSource, updated_at: String) -> HostPowerSnapshot {
    HostPowerSnapshot {
        source,
        idle: BackgroundBooleanState::Unknown,
        idle_seconds: None,
        locked: BackgroundBooleanState::Unknown,
        suspended: false,
        on_battery: BackgroundBooleanState::Unknown,
        low_power_mode: BackgroundBooleanState::Unknown,
        thermal_state: HostPowerThermalState::Unknown,
        stale: true,
        updated_at,
    }
}

fn same_power_state(left: &HostPowerSnapshot, right: &HostPowerSnapshot) -> bool {
    left.source == right.source
        && left.idle == right.idle
        && left.locked == right.locked
        && left.suspended == right.suspended
        && left.on_battery == right.on_battery
        && left.low_power_mode == right.low_power_mode
        && left.thermal_state == right.thermal_state
        && left.stale == right.stale
}

fn is_older(left: &str, right: &str) -> bool {
    match (left.parse::<Timestamp>(), right.parse::<Timestamp>()) {
        (Ok(left), Ok(right)) => left < right,
        _ => false,
    }
}

impl HostPowerMonitor {
    pub fn snapshot(&self) -> HostPowerSnapshot {
        self.latest
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn report(&self, snapshot: HostPowerSnapshot) {
        // Held while publishing so changes arrive in the order they were accepted.
        let mut current = self.latest.lock().unwrap_or_else(PoisonError::into_inner);
        if is_older(&snapshot.updated_at, &current.updated_at) {
            return;
        }
        let changed = !same_power_state(&current, &snapshot);
        *current = snapshot;
        if changed {
            // Nobody may be listening.
            let _ = self.changes.send(current.clone());
        }
    }

    /// A sliding stream of one: a slow reader gets `Lagged` and then the newest change.
    pub fn stream_changes(&self) -> broadcast::Receiver<HostPowerSnapshot> {
        self.changes.subscribe()
    }
}

/// `make`.
pub fn make(initial_snapshot: Option<HostPowerSnapshot>) -> HostPowerMonitor {
    let initial = initial_snapshot.unwrap_or_else(|| {
        make_unknown_snapshot(HostPowerSource::Unknown, format!("{:.3}", Timestamp::now()))
    });
    HostPowerMonitor {
        latest: Mutex::new(initial),
        changes: broadcast::Sender::new(1),
    }
}

/// `layer`: follows the desktop host's samples. Takes `DesktopHostChannel::subscribe`'s result;
/// dropping the returned tasks stops the forwarding.
pub fn layer(
    desktop_subscription: SnapshotAndChanges<DesktopHostSnapshot>,
) -> (Arc<HostPowerMonitor>, JoinSet<()>) {
    let SnapshotAndChanges {
        latest,
        mut changes,
    } = desktop_subscription;
    let monitor = Arc::new(make(latest.map(|snapshot| snapshot.power)));
    let mut tasks = JoinSet::new();
    let reporter = Arc::clone(&monitor);
    tasks.spawn(async move {
        loop {
            match changes.recv().await {
                Ok(snapshot) => reporter.report(snapshot.power),
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => return,
            }
        }
    });
    (monitor, tasks)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::num::NonZeroU64;

    use super::*;

    fn power(updated_at: &str) -> HostPowerSnapshot {
        HostPowerSnapshot {
            source: HostPowerSource::ElectronMain,
            idle: BackgroundBooleanState::False,
            idle_seconds: Some(0.0),
            locked: BackgroundBooleanState::False,
            suspended: false,
            on_battery: BackgroundBooleanState::False,
            low_power_mode: BackgroundBooleanState::Unknown,
            thermal_state: HostPowerThermalState::Nominal,
            stale: false,
            updated_at: updated_at.to_string(),
        }
    }

    // TS: "publishes semantic power changes without idle-time heartbeat churn"
    #[tokio::test]
    async fn publishes_semantic_power_changes_without_idle_time_heartbeat_churn() {
        // The TS test clock starts at the epoch.
        let monitor = make(Some(make_unknown_snapshot(
            HostPowerSource::Unknown,
            "1970-01-01T00:00:00.000Z".to_string(),
        )));
        let initial = power("2026-06-17T12:00:00.000Z");
        monitor.report(initial.clone());

        let mut changes = monitor.stream_changes();
        monitor.report(HostPowerSnapshot {
            idle_seconds: Some(1.0),
            updated_at: "2026-06-17T12:00:01.000Z".to_string(),
            ..initial.clone()
        });
        monitor.report(HostPowerSnapshot {
            locked: BackgroundBooleanState::True,
            updated_at: "2026-06-17T12:00:02.000Z".to_string(),
            ..initial
        });

        assert_eq!(
            changes.try_recv().unwrap().locked,
            BackgroundBooleanState::True
        );
    }

    // TS: "ignores host power reports older than the latest accepted snapshot"
    #[test]
    fn ignores_host_power_reports_older_than_the_latest_accepted_snapshot() {
        let initial = HostPowerSnapshot {
            low_power_mode: BackgroundBooleanState::False,
            ..power("2026-06-17T12:00:00.000Z")
        };
        let monitor = make(Some(initial.clone()));
        let latest_at = "2026-06-17T12:00:02.000Z";
        monitor.report(HostPowerSnapshot {
            locked: BackgroundBooleanState::True,
            updated_at: latest_at.to_string(),
            ..initial.clone()
        });
        monitor.report(HostPowerSnapshot {
            updated_at: "2026-06-17T12:00:01.000Z".to_string(),
            ..initial
        });

        let snapshot = monitor.snapshot();
        assert_eq!(snapshot.locked, BackgroundBooleanState::True);
        assert_eq!(snapshot.updated_at, latest_at);
    }

    // TS: "subscribes before reading the desktop snapshot so concurrent power updates survive"
    #[tokio::test]
    async fn subscribes_before_reading_the_desktop_snapshot_so_concurrent_updates_survive() {
        let initial = DesktopHostSnapshot {
            version: 1,
            sequence: 1,
            sampled_at_unix_ms: 1_781_697_600_000,
            electron_pid: NonZeroU64::new(100).unwrap(),
            power: power("2026-06-17T12:00:00.000Z"),
            speed_limit_percent: None,
            electron_processes: Vec::new(),
            memory_pressure: None,
        };
        let mut updated = initial.clone();
        updated.sequence = 2;
        updated.power.on_battery = BackgroundBooleanState::True;
        updated.power.updated_at = "2026-06-17T12:00:01.000Z".to_string();
        let desktop_changes = broadcast::Sender::new(1);
        let changes = desktop_changes.subscribe();
        desktop_changes.send(updated).unwrap();
        drop(desktop_changes);

        let (monitor, mut tasks) = layer(SnapshotAndChanges {
            latest: Some(initial),
            changes,
        });
        tasks.join_next().await.unwrap().unwrap();

        assert_eq!(monitor.snapshot().on_battery, BackgroundBooleanState::True);
    }
}
