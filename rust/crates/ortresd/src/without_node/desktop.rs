//! The desktop app's channel to this server, and the background policy that follows it and the live
//! settings: `DesktopHostChannel.layer`, `HostPowerMonitor.layer` and `OrtresdBackgroundPolicy.ts`.

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex};

use futures::StreamExt as _;
use futures::stream;
use ortres_shared::background_activity_settings::resolve_server_background_activity_settings;
use ortres_shared::server_settings_pick_override_keys::background_activity_settings;
use serde_json::{Value, json};
use tokio::sync::broadcast;
use tokio::sync::broadcast::error::RecvError;

use super::feeds::Events;
use super::options::Options;
use super::settings::SettingsService;
use super::shell_environment::ShellEnvironment;
use crate::background::background_policy::live_policy::LivePolicy;
use crate::background::host_power_monitor;
use crate::owned_tables::now_millis;
use crate::resource_monitor::desktop_host_channel::host_descriptor::{
    open_desktop_host, open_desktop_host_control,
};
use crate::resource_monitor::desktop_host_channel::record_desktop_host_sample_health::{
    DesktopHostChannel, MakeOptions, SettingsSubscription, SnapshotAndChanges, make,
    make_desktop_shell_environment_updates,
};
use crate::watch_directory_replacements::AbortOnDrop;

/// Without the descriptor the server runs as it does without a desktop app.
fn opened<Descriptor>(
    fd: Option<i64>,
    open: fn(i64) -> io::Result<Descriptor>,
) -> Option<Descriptor> {
    let opened = open(fd?);
    opened
        .inspect_err(|error| tracing::warn!(%error, "a channel of the desktop app did not open"))
        .ok()
}

fn inherited() -> HashMap<String, String> {
    let lossy = |text: std::ffi::OsString| text.to_string_lossy().into_owned();
    let variables = std::env::vars_os();
    variables
        .map(|(name, value)| (lossy(name), lossy(value)))
        .collect()
}

/// The policy follows until the second part is dropped. Has to be called on a runtime.
pub async fn start(
    options: &Options,
    settings: &SettingsService,
    policy: Arc<LivePolicy>,
    shell: &ShellEnvironment,
) -> anyhow::Result<(Arc<DesktopHostChannel>, AbortOnDrop)> {
    let mut changes = settings.changes();
    let activity = |settings: &Value| Some(background_activity_settings(settings.as_object()?));
    let now = settings.get().await?;
    let now = activity(&now).ok_or_else(|| anyhow::anyhow!("the settings are no object"))?;
    policy.apply_settings(resolve_server_background_activity_settings(&now));

    let (telling, told) = broadcast::channel(16);
    let given = options.desktop_bootstrap.as_ref();
    let channel = make(MakeOptions {
        mode: options.mode.name().to_owned(),
        desktop_host: opened(given.and_then(|given| given.host_fd), open_desktop_host),
        desktop_host_control: opened(
            given.and_then(|given| given.host_control_fd),
            open_desktop_host_control,
        ),
        // What this process inherited, to tell whether a snapshot changes PATH.
        shell_environment: make_desktop_shell_environment_updates(
            Arc::new(Mutex::new(inherited())),
            shell.applier(),
        ),
        settings: SettingsSubscription {
            settings: now,
            changes: told,
        },
        now_ms: Arc::new(now_millis),
    });
    let channel = Arc::new(channel.await);
    let SnapshotAndChanges {
        latest,
        changes: mut samples,
    } = channel.subscribe();
    policy.report_host_power(latest.map_or_else(
        || host_power_monitor::make(None).snapshot(),
        |sample| sample.power,
    ));
    let platform_power = options
        .desktop_bootstrap
        .as_ref()
        .and_then(|given| given.host_fd)
        .is_none();
    let following = tokio::spawn(async move {
        let mut platform_tick = tokio::time::interval(std::time::Duration::from_secs(15));
        platform_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = platform_tick.tick(), if platform_power => {
                    if let Ok(Some(snapshot)) =
                        tokio::task::spawn_blocking(host_power_monitor::platform_snapshot).await
                    {
                        policy.report_host_power(snapshot);
                    }
                }
                changed = changes.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    let now = changes.borrow_and_update().clone();
                    if let Some(now) = now.as_deref().and_then(activity) {
                        policy.apply_settings(resolve_server_background_activity_settings(&now));
                        // Without a control channel nobody listens.
                        let _ = telling.send(now);
                    }
                }
                sample = samples.recv() => match sample {
                    Ok(sample) => policy.report_host_power(sample.power),
                    Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => return,
                }
            }
        }
    });
    Ok((channel, AbortOnDrop(following)))
}

/// `desktopUpdates` of OrtresdHostFeeds.ts, which starts with `null` before the first report.
pub fn updates(channel: &DesktopHostChannel) -> Events {
    let SnapshotAndChanges { latest, changes } = channel.desktop_updates();
    let later = stream::unfold(changes, |mut changes| async move {
        loop {
            match changes.recv().await {
                Ok(report) => return Some((json!(report), changes)),
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => return None,
            }
        }
    });
    stream::iter([json!(latest)]).chain(later).boxed()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::super::new_database;
    use super::super::options::Mode;
    use super::*;
    use crate::background::background_policy::BackgroundScope;
    use crate::server_settings_codec::patch::decode_server_patch;
    use crate::server_update_settings::Update;

    #[tokio::test]
    async fn the_policy_follows_the_settings() {
        let home = tempfile::tempdir().unwrap();
        let saved = json!({ "backgroundActivity": { "profile": "performance" } });
        std::fs::write(home.path().join("settings.json"), saved.to_string()).unwrap();
        let database = home.path().join("statev2.sqlite");
        new_database::ensure(&database, &mut |_| {}).unwrap();
        let settings = SettingsService::open(home.path(), database).unwrap();
        let options = Options {
            mode: Mode::Web,
            base_dir: home.path().to_owned(),
            cwd: home.path().to_owned(),
            host: None,
            private_network_only: false,
            port: None,
            static_dir: None,
            dev_server: None,
            mtls: None,
            tailscale_serve_port: None,
            bootstraps_project: false,
            opens_browser: false,
            is_headless: false,
            log_level: tracing::level_filters::LevelFilter::WARN,
            is_supervised: false,
            desktop_bootstrap: None,
        };
        let policy = LivePolicy::new();
        let client = policy.connection();
        let hidden = json!({
            "clientId": "client-1",
            "clientKind": "web",
            "visible": false,
            "focused": true,
            "recentlyInteracted": true,
            "scopes": [{ "type": "vcs-status", "cwd": "/repo" }],
            "ttlMs": 45_000,
            "observedAt": "2026-05-13T00:00:00.000Z",
        });
        client.report(&hidden).unwrap();
        let should_run = policy.should_run_scope_work();
        let runs = || {
            should_run(BackgroundScope::VcsStatus {
                cwd: "/repo".to_owned(),
            })
        };
        assert!(!runs().await);

        let (channel, mut following) =
            start(&options, &settings, policy, &ShellEnvironment::default())
                .await
                .unwrap();
        // Only the performance profile runs scoped work for a hidden client.
        assert!(runs().await);
        assert_eq!(updates(&channel).next().await, Some(Value::Null));

        let patch = json!({ "backgroundActivity": {
            "schemaVersion": 1,
            "profile": "balanced",
            "overrides": {},
        } });
        let update = Update {
            patch: decode_server_patch(&patch).unwrap(),
            instance_mutation: None,
        };
        settings.update(update).await.unwrap();
        // The task takes the last change before it ends with the settings.
        drop(settings);
        (&mut following.0).await.unwrap();
        assert!(!runs().await);
    }
}
