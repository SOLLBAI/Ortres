#![allow(dead_code)]
//! Port of `apps/server/src/desktopUpdate/DesktopAppUpdate.ts`.
//!
//! The service takes what it reads of `ServerConfig` (`mode`, `desktopHostControlFd`) and the
//! update methods of the desktop host channel.

use std::convert::Infallible;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures::future::{BoxFuture, FutureExt};
use futures::stream::{self, BoxStream, StreamExt};
use serde::Serialize;
use tokio::sync::broadcast;
use tokio::sync::broadcast::error::RecvError;

use crate::resource_monitor::desktop_host_channel::record_desktop_host_sample_health::{
    DesktopHostChannel, DesktopUpdateChannel, DesktopUpdateRemoteOutcome, DesktopUpdateState,
    DesktopUpdateStatus, DesktopUpdateStatusReport,
};
use crate::resource_monitor::desktop_host_channel::{DesktopHostControlError, DesktopTrackSwitch};

const DESKTOP_UPDATE_TIMEOUT: Duration = Duration::from_secs(20 * 60);
const DESKTOP_INSTALL_TIMEOUT: Duration = Duration::from_secs(2 * 60);

/// The contract's `ServerSelfUpdateProgressStage`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ServerSelfUpdateProgressStage {
    Downloading,
    Installing,
}

/// The contract's `ServerSelfUpdateResult`, as the desktop app's update fills it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerSelfUpdateResult {
    pub target_version: String,
    pub method: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub desktop_update_token: Option<String>,
}

/// `ServerSelfUpdateError.trackMismatch`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerSelfUpdateTrackMismatch {
    pub build_channel: DesktopUpdateChannel,
    pub saved_channel: DesktopUpdateChannel,
}

/// The contract's `ServerSelfUpdateError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerSelfUpdateError {
    pub reason: String,
    pub track_mismatch: Option<ServerSelfUpdateTrackMismatch>,
    pub cause: Option<String>,
}

impl ServerSelfUpdateError {
    pub fn message(&self) -> String {
        format!("Server update failed: {}", self.reason)
    }
}

fn fail_with(reason: impl Into<String>) -> ServerSelfUpdateError {
    ServerSelfUpdateError {
        reason: reason.into(),
        track_mismatch: None,
        cause: None,
    }
}

fn fail_with_cause(reason: &str, cause: impl Into<String>) -> ServerSelfUpdateError {
    ServerSelfUpdateError {
        cause: Some(cause.into()),
        ..fail_with(reason)
    }
}

/// The `{ latest, changes }` of `DesktopHostChannel.desktopUpdates`.
pub struct DesktopUpdates {
    pub latest: Option<DesktopUpdateStatusReport>,
    pub changes: BoxStream<'static, DesktopUpdateStatusReport>,
}

/// The `DesktopHostChannel` methods this service calls.
pub trait DesktopUpdateReceiver: Send + Sync + 'static {
    fn desktop_updates(&self) -> DesktopUpdates;
    fn request_desktop_update<'a>(
        &'a self,
        request_id: &'a str,
        track_switch: Option<&'a DesktopTrackSwitch>,
    ) -> BoxFuture<'a, Result<(), DesktopHostControlError>>;
    fn commit_desktop_update<'a>(
        &'a self,
        request_id: &'a str,
    ) -> BoxFuture<'a, Result<(), DesktopHostControlError>>;
    fn cancel_desktop_update<'a>(
        &'a self,
        request_id: &'a str,
    ) -> BoxFuture<'a, Result<(), DesktopHostControlError>>;
}

fn sliding_stream<T: Clone + Send + 'static>(
    changes: broadcast::Receiver<T>,
) -> BoxStream<'static, T> {
    stream::unfold(changes, |mut changes| async move {
        loop {
            match changes.recv().await {
                Ok(change) => return Some((change, changes)),
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => return None,
            }
        }
    })
    .boxed()
}

impl DesktopUpdateReceiver for DesktopHostChannel {
    fn desktop_updates(&self) -> DesktopUpdates {
        let updates = DesktopHostChannel::desktop_updates(self);
        DesktopUpdates {
            latest: updates.latest,
            changes: sliding_stream(updates.changes),
        }
    }

    fn request_desktop_update<'a>(
        &'a self,
        request_id: &'a str,
        track_switch: Option<&'a DesktopTrackSwitch>,
    ) -> BoxFuture<'a, Result<(), DesktopHostControlError>> {
        DesktopHostChannel::request_desktop_update(self, request_id, track_switch).boxed()
    }

    fn commit_desktop_update<'a>(
        &'a self,
        request_id: &'a str,
    ) -> BoxFuture<'a, Result<(), DesktopHostControlError>> {
        DesktopHostChannel::commit_desktop_update(self, request_id).boxed()
    }

    fn cancel_desktop_update<'a>(
        &'a self,
        request_id: &'a str,
    ) -> BoxFuture<'a, Result<(), DesktopHostControlError>> {
        DesktopHostChannel::cancel_desktop_update(self, request_id).boxed()
    }
}

fn desktop_update_progress_stage(
    state: &DesktopUpdateState,
) -> Option<ServerSelfUpdateProgressStage> {
    match state.status {
        DesktopUpdateStatus::Checking
        | DesktopUpdateStatus::Available
        | DesktopUpdateStatus::Downloading => Some(ServerSelfUpdateProgressStage::Downloading),
        DesktopUpdateStatus::Downloaded => Some(ServerSelfUpdateProgressStage::Installing),
        _ => None,
    }
}

/// Clears the in-flight flag however `run` ends, and cancels the request when `run` is dropped.
struct RunGuard {
    in_flight: Arc<AtomicBool>,
    receiver: Arc<dyn DesktopUpdateReceiver>,
    cancel: Option<String>,
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        self.in_flight.store(false, Ordering::SeqCst);
        if let Some(request_id) = self.cancel.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            let receiver = Arc::clone(&self.receiver);
            runtime.spawn(async move {
                // The run is gone; there is nobody to tell.
                let _ = receiver.cancel_desktop_update(&request_id).await;
            });
        }
    }
}

/// `DesktopAppUpdate`.
pub struct DesktopAppUpdate {
    pub available: bool,
    receiver: Arc<dyn DesktopUpdateReceiver>,
    in_flight: Arc<AtomicBool>,
}

/// `make`.
pub fn make(
    mode: &str,
    desktop_host_control_fd: Option<i64>,
    receiver: Arc<dyn DesktopUpdateReceiver>,
) -> DesktopAppUpdate {
    DesktopAppUpdate {
        available: mode == "desktop" && desktop_host_control_fd.is_some(),
        receiver,
        in_flight: Arc::new(AtomicBool::new(false)),
    }
}

/// `layer`.
pub fn layer(
    mode: &str,
    desktop_host_control_fd: Option<i64>,
    receiver: Arc<dyn DesktopUpdateReceiver>,
) -> DesktopAppUpdate {
    make(mode, desktop_host_control_fd, receiver)
}

async fn consume_reports<F, Fut>(
    request_id: &str,
    mut changes: BoxStream<'static, DesktopUpdateStatusReport>,
    report_progress: &mut F,
    track_switch: bool,
) -> Result<ServerSelfUpdateResult, ServerSelfUpdateError>
where
    F: FnMut(ServerSelfUpdateProgressStage) -> Fut + Send,
    Fut: Future<Output = Result<(), ServerSelfUpdateError>> + Send,
{
    let mut last_stage = None;
    let mut emit_stage = |stage: Option<ServerSelfUpdateProgressStage>| {
        let next = stage.filter(|stage| last_stage != Some(*stage));
        if next.is_some() {
            last_stage = next;
        }
        next.map(&mut *report_progress)
    };

    let report = loop {
        let Some(report) = changes.next().await else {
            return Err(fail_with("The desktop app stopped reporting its update."));
        };
        if report.request_id.as_deref() != Some(request_id) {
            continue;
        }
        if report.outcome.is_some() {
            break report;
        }
        if let Some(emitted) = emit_stage(desktop_update_progress_stage(&report.state)) {
            emitted.await?;
        }
    };

    if report.outcome == Some(DesktopUpdateRemoteOutcome::ReadyToInstall) {
        if let Some(emitted) = emit_stage(Some(ServerSelfUpdateProgressStage::Installing)) {
            emitted.await?;
        }
        let target_version = report
            .state
            .downloaded_version
            .or(report.state.available_version)
            .unwrap_or(report.state.current_version);
        tracing::info!(%target_version, "Desktop app update prepared for install.");
        return Ok(ServerSelfUpdateResult {
            target_version,
            method: "desktop-app",
            update_id: None,
            desktop_update_token: Some(
                report
                    .prepared_request_id
                    .unwrap_or_else(|| request_id.to_string()),
            ),
        });
    }
    if report.outcome == Some(DesktopUpdateRemoteOutcome::UpToDate) {
        // A switch's host already on the newest build of its track only saved the track.
        if track_switch {
            return Ok(ServerSelfUpdateResult {
                target_version: report.state.current_version,
                method: "desktop-app",
                update_id: None,
                desktop_update_token: None,
            });
        }
        return Err(fail_with(format!(
            "The Ortres desktop app on this machine is already up to date on {}.",
            report.state.current_version
        )));
    }
    let reason = report
        .reason
        .clone()
        .or_else(|| report.state.message.clone())
        .unwrap_or_else(|| "The desktop app update failed.".to_string());
    let track_mismatch = report
        .state
        .track_mismatch
        .filter(|_| report.state.message.as_deref() == Some(reason.as_str()))
        .map(|mismatch| ServerSelfUpdateTrackMismatch {
            build_channel: mismatch.build_channel,
            saved_channel: report.state.channel,
        });
    Err(ServerSelfUpdateError {
        track_mismatch,
        ..fail_with(reason)
    })
}

impl DesktopAppUpdate {
    /// `run`.
    pub async fn run<F, Fut>(
        &self,
        mut report_progress: F,
        track_switch: Option<&DesktopTrackSwitch>,
    ) -> Result<ServerSelfUpdateResult, ServerSelfUpdateError>
    where
        F: FnMut(ServerSelfUpdateProgressStage) -> Fut + Send,
        Fut: Future<Output = Result<(), ServerSelfUpdateError>> + Send,
    {
        if !self.available {
            return Err(fail_with(
                "This server was not started by the Ortres desktop app, so it cannot drive a desktop update.",
            ));
        }
        if self.in_flight.swap(true, Ordering::SeqCst) {
            return Err(fail_with("A desktop app update is already in progress."));
        }
        let mut guard = RunGuard {
            in_flight: Arc::clone(&self.in_flight),
            receiver: Arc::clone(&self.receiver),
            cancel: None,
        };

        let attempt = async {
            let mut random = [0_u8; 16];
            getrandom::fill(&mut random).map_err(|error| {
                fail_with_cause(
                    "Could not generate a desktop update request id.",
                    error.to_string(),
                )
            })?;
            let request_id = uuid::Builder::from_random_bytes(random)
                .into_uuid()
                .to_string();
            // Subscribe before requesting to catch fast reports.
            let changes = self.receiver.desktop_updates().changes;
            self.receiver
                .request_desktop_update(&request_id, track_switch)
                .await
                .map_err(|error| {
                    fail_with_cause(
                        "Could not reach the Ortres desktop app on this machine.",
                        error.message(),
                    )
                })?;
            guard.cancel = Some(request_id.clone());
            let result = consume_reports(
                &request_id,
                changes,
                &mut report_progress,
                track_switch.is_some(),
            )
            .await;
            guard.cancel = None;
            result
        };
        let result = tokio::time::timeout(DESKTOP_UPDATE_TIMEOUT, attempt).await;
        match result {
            Ok(result) => result,
            Err(_) => {
                if let Some(request_id) = guard.cancel.take() {
                    // The timeout is what gets reported.
                    let _ = self.receiver.cancel_desktop_update(&request_id).await;
                }
                Err(fail_with(
                    "The desktop app did not finish the update in time.",
                ))
            }
        }
    }

    /// `commit`: success stops the server; returns only on installation failure or timeout.
    pub async fn commit<F, Fut>(
        &self,
        request_id: &str,
        on_handoff_accepted: F,
    ) -> Result<Infallible, ServerSelfUpdateError>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        if !self.available {
            return Err(fail_with("This server cannot commit a desktop app update."));
        }
        let DesktopUpdates { latest, changes } = self.receiver.desktop_updates();
        let mut reports = stream::iter(latest).chain(changes);
        // Spawned so that dropping this future cannot split the request from its callback.
        let receiver = Arc::clone(&self.receiver);
        let id = request_id.to_string();
        let handoff = tokio::spawn(async move {
            receiver.commit_desktop_update(&id).await.map_err(|error| {
                fail_with_cause("Could not reach the Ortres desktop app.", error.message())
            })?;
            on_handoff_accepted().await;
            Ok::<(), ServerSelfUpdateError>(())
        });
        handoff.await.map_err(|error| {
            fail_with_cause("Could not reach the Ortres desktop app.", error.to_string())
        })??;

        let failed = async {
            while let Some(report) = reports.next().await {
                if report.request_id.as_deref() == Some(request_id)
                    && report.outcome == Some(DesktopUpdateRemoteOutcome::Failed)
                {
                    return Some(report);
                }
            }
            None
        };
        let terminal = tokio::time::timeout(DESKTOP_INSTALL_TIMEOUT, failed)
            .await
            .map_err(|_| fail_with("The desktop app did not report an install result in time."))?;
        let Some(report) = terminal else {
            return Err(fail_with("The desktop app stopped reporting the install."));
        };
        Err(fail_with(
            report
                .reason
                .or(report.state.message)
                .unwrap_or_else(|| "The desktop app failed to install the update.".to_string()),
        ))
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex;

    use tokio::sync::watch;

    use super::*;
    use crate::resource_monitor::desktop_host_channel::record_desktop_host_sample_health::{
        DesktopRuntimeArch, DesktopUpdateErrorContext, DesktopUpdateTrackMismatch,
    };

    fn state(status: DesktopUpdateStatus) -> DesktopUpdateState {
        DesktopUpdateState {
            enabled: true,
            status,
            channel: DesktopUpdateChannel::Latest,
            current_version: "1.2.3".to_string(),
            host_arch: DesktopRuntimeArch::Arm64,
            app_arch: DesktopRuntimeArch::Arm64,
            running_under_arm64_translation: false,
            available_version: None,
            downloaded_version: None,
            release_notes: Vec::new(),
            download_percent: None,
            checked_at: None,
            message: None,
            error_context: None,
            can_retry: false,
            omitted_release_count: 0.0,
            not_applied_version: None,
            channel_blocked_by_policy: None,
            track_mismatch: None,
        }
    }

    fn downloaded() -> DesktopUpdateState {
        DesktopUpdateState {
            downloaded_version: Some("1.2.4".to_string()),
            ..state(DesktopUpdateStatus::Downloaded)
        }
    }

    fn report(
        request_id: &str,
        state: DesktopUpdateState,
        outcome: Option<DesktopUpdateRemoteOutcome>,
    ) -> DesktopUpdateStatusReport {
        DesktopUpdateStatusReport {
            version: 1,
            request_id: Some(request_id.to_string()),
            prepared_request_id: None,
            outcome,
            reason: None,
            state,
        }
    }

    fn failed(
        request_id: &str,
        state: DesktopUpdateState,
        reason: &str,
    ) -> DesktopUpdateStatusReport {
        DesktopUpdateStatusReport {
            reason: Some(reason.to_string()),
            ..report(request_id, state, Some(DesktopUpdateRemoteOutcome::Failed))
        }
    }

    type Reports = Box<dyn Fn(&str) -> Vec<DesktopUpdateStatusReport> + Send + Sync>;

    struct Fake {
        request_id: watch::Sender<Option<String>>,
        reports: Arc<Reports>,
        keep_open: bool,
        cancelled: Mutex<Vec<String>>,
    }

    impl DesktopUpdateReceiver for Fake {
        fn desktop_updates(&self) -> DesktopUpdates {
            let mut request_id = self.request_id.subscribe();
            let reports = Arc::clone(&self.reports);
            let keep_open = self.keep_open;
            let changes = stream::once(async move {
                let id = request_id
                    .wait_for(Option::is_some)
                    .await
                    .ok()
                    .and_then(|id| id.clone())
                    .unwrap_or_default();
                let emitted = stream::iter(reports(&id));
                if keep_open {
                    emitted.chain(stream::pending()).boxed()
                } else {
                    emitted.boxed()
                }
            })
            .flatten()
            .boxed();
            DesktopUpdates {
                latest: None,
                changes,
            }
        }

        fn request_desktop_update<'a>(
            &'a self,
            request_id: &'a str,
            _track_switch: Option<&'a DesktopTrackSwitch>,
        ) -> BoxFuture<'a, Result<(), DesktopHostControlError>> {
            self.request_id.send_if_modified(|current| {
                let first = current.is_none();
                if first {
                    *current = Some(request_id.to_string());
                }
                first
            });
            async { Ok(()) }.boxed()
        }

        fn commit_desktop_update<'a>(
            &'a self,
            _request_id: &'a str,
        ) -> BoxFuture<'a, Result<(), DesktopHostControlError>> {
            async { Ok(()) }.boxed()
        }

        fn cancel_desktop_update<'a>(
            &'a self,
            request_id: &'a str,
        ) -> BoxFuture<'a, Result<(), DesktopHostControlError>> {
            self.cancelled.lock().unwrap().push(request_id.to_string());
            async { Ok(()) }.boxed()
        }
    }

    fn harness(
        keep_open: bool,
        reports: impl Fn(&str) -> Vec<DesktopUpdateStatusReport> + Send + Sync + 'static,
    ) -> (DesktopAppUpdate, Arc<Fake>) {
        let fake = Arc::new(Fake {
            request_id: watch::Sender::new(None),
            reports: Arc::new(Box::new(reports)),
            keep_open,
            cancelled: Mutex::new(Vec::new()),
        });
        (make("desktop", Some(5), fake.clone()), fake)
    }

    async fn run(
        service: &DesktopAppUpdate,
        track_switch: Option<&DesktopTrackSwitch>,
    ) -> Result<ServerSelfUpdateResult, ServerSelfUpdateError> {
        service.run(|_| async { Ok(()) }, track_switch).await
    }

    async fn commit_reason(service: &DesktopAppUpdate, token: Option<String>) -> String {
        let token = token.unwrap_or_else(|| "missing".to_string());
        match service.commit(&token, || async {}).await {
            Err(error) => error.reason,
        }
    }

    // TS: "collapses state reports into progress stages and succeeds on installing"
    #[tokio::test]
    async fn collapses_state_reports_into_progress_stages_and_succeeds_on_installing() {
        let (service, _) = harness(false, |id| {
            vec![
                report(id, state(DesktopUpdateStatus::Checking), None),
                report(
                    id,
                    DesktopUpdateState {
                        available_version: Some("1.2.4".to_string()),
                        ..state(DesktopUpdateStatus::Available)
                    },
                    None,
                ),
                report(
                    id,
                    DesktopUpdateState {
                        download_percent: Some(40.0),
                        ..state(DesktopUpdateStatus::Downloading)
                    },
                    None,
                ),
                report(
                    "other-run",
                    DesktopUpdateState {
                        message: Some("unrelated".to_string()),
                        ..state(DesktopUpdateStatus::Error)
                    },
                    None,
                ),
                report(
                    id,
                    downloaded(),
                    Some(DesktopUpdateRemoteOutcome::ReadyToInstall),
                ),
            ]
        });
        let stages = Mutex::new(Vec::new());
        let result = service
            .run(
                |stage| {
                    stages.lock().unwrap().push(stage);
                    async { Ok(()) }
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(result.target_version, "1.2.4");
        assert_eq!(result.method, "desktop-app");
        assert!(result.desktop_update_token.is_some());
        assert_eq!(
            *stages.lock().unwrap(),
            vec![
                ServerSelfUpdateProgressStage::Downloading,
                ServerSelfUpdateProgressStage::Installing
            ]
        );

        let retry = run(&service, None).await.unwrap_err();
        assert_ne!(retry.reason, "A desktop app update is already in progress.");
    }

    // TS: "commits the original preparation when a retry joins its downloaded update"
    #[tokio::test]
    async fn commits_the_original_preparation_when_a_retry_joins_its_downloaded_update() {
        let (service, _) = harness(false, |id| {
            vec![
                DesktopUpdateStatusReport {
                    prepared_request_id: Some("original-preparation".to_string()),
                    ..report(
                        id,
                        downloaded(),
                        Some(DesktopUpdateRemoteOutcome::ReadyToInstall),
                    )
                },
                failed(
                    "original-preparation",
                    state(DesktopUpdateStatus::Downloaded),
                    "installer refused",
                ),
            ]
        });
        let prepared = run(&service, None).await.unwrap();
        assert_eq!(
            prepared.desktop_update_token.as_deref(),
            Some("original-preparation")
        );
        assert_eq!(
            commit_reason(&service, prepared.desktop_update_token).await,
            "installer refused"
        );
    }

    // TS: "succeeds without an install when a track switch finds the host current"
    #[tokio::test]
    async fn succeeds_without_an_install_when_a_track_switch_finds_the_host_current() {
        let (service, _) = harness(false, |id| {
            vec![report(
                id,
                state(DesktopUpdateStatus::UpToDate),
                Some(DesktopUpdateRemoteOutcome::UpToDate),
            )]
        });
        let track_switch = DesktopTrackSwitch {
            channel: "latest".to_string(),
            target_version: "1.2.3".to_string(),
        };

        assert_eq!(
            run(&service, Some(&track_switch)).await.unwrap(),
            ServerSelfUpdateResult {
                target_version: "1.2.3".to_string(),
                method: "desktop-app",
                update_id: None,
                desktop_update_token: None,
            }
        );
    }

    // TS: "replays a retained commit failure for the preparation token"
    #[tokio::test]
    async fn replays_a_retained_commit_failure_for_the_preparation_token() {
        let (service, _) = harness(false, |id| {
            vec![
                report(
                    id,
                    downloaded(),
                    Some(DesktopUpdateRemoteOutcome::ReadyToInstall),
                ),
                failed(
                    id,
                    DesktopUpdateState {
                        error_context: Some(DesktopUpdateErrorContext::Install),
                        message: Some("installer refused".to_string()),
                        ..downloaded()
                    },
                    "installer refused",
                ),
            ]
        });
        let prepared = run(&service, None).await.unwrap();

        assert_eq!(
            commit_reason(&service, prepared.desktop_update_token).await,
            "installer refused"
        );
    }

    // TS: "carries the track mismatch only for its own failure (%s)", true and false
    #[tokio::test]
    async fn carries_the_track_mismatch_only_for_its_own_failure() {
        for matching_reason in [true, false] {
            let mismatch = "This Stable build can't update from the Nightly track on its own.";
            let reason = if matching_reason {
                mismatch
            } else {
                "The desktop update was cancelled."
            };
            let (service, _) = harness(false, move |id| {
                vec![failed(
                    id,
                    DesktopUpdateState {
                        channel: DesktopUpdateChannel::Nightly,
                        message: Some(mismatch.to_string()),
                        error_context: Some(DesktopUpdateErrorContext::Check),
                        track_mismatch: Some(DesktopUpdateTrackMismatch {
                            build_channel: DesktopUpdateChannel::Latest,
                        }),
                        ..state(DesktopUpdateStatus::Error)
                    },
                    reason,
                )]
            });
            let error = run(&service, None).await.unwrap_err();
            assert_eq!(error.reason, reason);
            assert_eq!(
                error.track_mismatch,
                matching_reason.then_some(ServerSelfUpdateTrackMismatch {
                    build_channel: DesktopUpdateChannel::Latest,
                    saved_channel: DesktopUpdateChannel::Nightly,
                })
            );
        }
    }

    // TS: "fails when the desktop stops reporting before a terminal outcome"
    #[tokio::test]
    async fn fails_when_the_desktop_stops_reporting_before_a_terminal_outcome() {
        let (service, _) = harness(false, |id| {
            vec![report(id, state(DesktopUpdateStatus::Checking), None)]
        });
        assert_eq!(
            run(&service, None).await.unwrap_err().reason,
            "The desktop app stopped reporting its update."
        );
    }

    // TS: "allows only one desktop update at a time"
    #[tokio::test]
    async fn allows_only_one_desktop_update_at_a_time() {
        let (service, fake) = harness(true, |_| Vec::new());
        let in_progress = "A desktop app update is already in progress.";
        {
            let mut first = std::pin::pin!(run(&service, None));
            assert!(futures::poll!(first.as_mut()).is_pending());
            assert_eq!(run(&service, None).await.unwrap_err().reason, in_progress);
        }
        let mut retry = Box::pin(run(&service, None));
        assert!(futures::poll!(retry.as_mut()).is_pending());
        assert_eq!(run(&service, None).await.unwrap_err().reason, in_progress);
        drop(retry);
        tokio::task::yield_now().await;
        assert_eq!(fake.cancelled.lock().unwrap().len(), 2);
    }
}
