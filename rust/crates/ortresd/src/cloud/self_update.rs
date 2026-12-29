//! Port of `apps/server/src/cloud/selfUpdate.ts`.

use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use futures::FutureExt;
use futures::Stream;
use futures::future::BoxFuture;
use ortres_protocol::message::error_defect;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::mpsc;

use crate::cloud::boot_service::boot_service_unit_path::boot_service_unit_path;
use crate::cloud::pinned_runtime::write_posix_launcher::{
    LauncherFsDeps, ProcessRunOutput, RunningDeps, prune_pinned_runtimes, select_unused_runtimes,
};
use crate::cloud::pinned_runtime::{
    PINNED_RUNTIME_INSTALL_LOCK, PinnedRuntimeError, PinnedRuntimeHttpClient,
    PinnedRuntimeInstallInput, PinnedRuntimeRunner, PinnedRuntimeValidateFn, pinned_runtime_paths,
};
use crate::cloud::published_archive::{ensure_pinned_runtime_installed, is_unpublished_release};
use crate::cloud::service_preflight::{
    check_runs_alone, database_migration_head, run_staged_service_preflight,
};
use crate::cloud::service_protocol::{
    decode_service_unit, is_exact_service_version, service_unit_program_of,
};
use crate::desktop_update::desktop_app_update::{
    DesktopAppUpdate, ServerSelfUpdateError, ServerSelfUpdateProgressStage, ServerSelfUpdateResult,
};
use crate::desktop_update::desktop_update_marker;
use crate::managed_updates::{
    CliReleaseChannel, ManagedPolicyDocument, managed_update_mirror, managed_update_refusal,
};
use crate::process_runner::ProcessRunInput;
use crate::resource_monitor::desktop_host_channel::DesktopTrackSwitch;
use crate::resource_monitor::desktop_host_channel::record_desktop_host_sample_health::DesktopUpdateChannel;
use ortres_shared::cli_release::{
    CLI_RELEASE_BASE_URL_ENV, cli_release_channel_of, crosses_release_track,
};

/// `DESKTOP_UPDATE_IN_PROGRESS_MARKER_FILE` of `@ortres/contracts`.
const DESKTOP_UPDATE_IN_PROGRESS_MARKER_FILE: &str = "desktop-update-in-progress";

/// The contract's `ServerSelfUpdateInput`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerSelfUpdateInput {
    pub target_version: String,
    pub channel: Option<DesktopUpdateChannel>,
    pub target_database_migration: Option<i64>,
    pub stage_only: Option<bool>,
}

/// The contract's `ServerSelfUpdateProgressEvent`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ServerSelfUpdateProgressEvent {
    Progress {
        stage: ServerSelfUpdateProgressStage,
    },
    Complete {
        result: ServerSelfUpdateResult,
    },
}

/// Why the service launcher did not take an update.
pub struct LauncherRefusal {
    /// The launcher's own words, when it answered.
    pub reason: Option<String>,
    /// The error as `Schema.Defect` sends it.
    pub cause: Value,
}

/// The `ServiceLauncherClient` members this service reads.
pub trait UpdateLauncher: Send + Sync {
    /// The launcher's protocol, when one manages this server.
    fn protocol(&self) -> Option<u32>;
    /// The launcher's id for the accepted update.
    fn request_update<'a>(
        &'a self,
        target_version: &'a str,
        db_path: &'a str,
    ) -> BoxFuture<'a, Result<String, LauncherRefusal>>;
}

/// Held around an install, so that no prune in Node removes what the install finds.
pub type InstallHold = Arc<dyn Fn() -> BoxFuture<'static, Box<dyn Any + Send>> + Send + Sync>;

/// `resolveServerSelfUpdateCapability`.
pub fn resolve_server_self_update_capability(
    desktop_managed: bool,
    launcher_managed: bool,
) -> Option<&'static str> {
    if desktop_managed {
        return Some("desktop-managed");
    }
    launcher_managed.then_some("boot-service")
}

/// The `HostProcess` facts and `package.json` version the update reads.
#[derive(Debug, Clone)]
pub struct SelfUpdateHost {
    pub platform: String,
    pub arch: String,
    pub executable_path: String,
    pub home_dir: String,
    pub environment: HashMap<String, String>,
    pub current_version: String,
}

/// Node's `realpath` returns plain Windows paths; `canonicalize` adds the `\\?\` prefix.
fn plain_path(real: &std::path::Path) -> String {
    let real = real.to_string_lossy();
    if let Some(share) = real.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{share}")
    } else {
        real.strip_prefix(r"\\?\").unwrap_or(&real).to_owned()
    }
}

async fn real_path(path: &str) -> Option<String> {
    let real = tokio::fs::canonicalize(path).await.ok()?;
    Some(plain_path(&real))
}

/// The host's filesystem, as `prunePinnedRuntimes` reads and changes it.
fn host_fs_deps(host: &SelfUpdateHost) -> LauncherFsDeps {
    fn text(error: std::io::Error) -> String {
        error.to_string()
    }
    LauncherFsDeps {
        make_temp_file: Arc::new(|directory, prefix| {
            let prefix = prefix.to_owned();
            async move {
                tempfile::Builder::new()
                    .prefix(&prefix)
                    .tempfile_in(directory)
                    .and_then(|file| file.into_temp_path().keep().map_err(|error| error.error))
                    .map(|path| path.to_string_lossy().into_owned())
                    .map_err(text)
            }
            .boxed()
        }),
        write_file_string: Arc::new(|path, contents| {
            async move { tokio::fs::write(path, contents).await.map_err(text) }.boxed()
        }),
        chmod: Arc::new(|path, mode| {
            let path = path.to_owned();
            async move {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt as _;
                    let permissions = std::fs::Permissions::from_mode(mode);
                    tokio::fs::set_permissions(path, permissions)
                        .await
                        .map_err(text)
                }
                #[cfg(not(unix))]
                {
                    let _ = (path, mode);
                    Ok(())
                }
            }
            .boxed()
        }),
        link: Arc::new(|from, to| {
            async move { tokio::fs::hard_link(from, to).await.map_err(text) }.boxed()
        }),
        rename: Arc::new(|from, to| {
            async move { tokio::fs::rename(from, to).await.map_err(text) }.boxed()
        }),
        // `rm` with `force`: a missing path is no failure.
        remove: Arc::new(|path, recursive| {
            async move {
                let removed = match tokio::fs::symlink_metadata(&path).await {
                    Ok(metadata) if metadata.is_dir() && recursive => {
                        tokio::fs::remove_dir_all(&path).await
                    }
                    Ok(_) => tokio::fs::remove_file(&path).await,
                    Err(error) => Err(error),
                };
                match removed {
                    Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(text(error)),
                    _ => Ok(()),
                }
            }
            .boxed()
        }),
        read_file_string: Arc::new(|path| {
            async move { tokio::fs::read_to_string(path).await.map_err(text) }.boxed()
        }),
        exists: Arc::new(|path| {
            let path = path.to_owned();
            // A lookup that fails is not a missing file: pruning must not go on without it.
            async move { !matches!(tokio::fs::try_exists(path).await, Ok(false)) }.boxed()
        }),
        real_path: Arc::new(|path| {
            let path = path.to_owned();
            async move { tokio::fs::canonicalize(path).await }
                .map(|real| real.map(|real| plain_path(&real)).map_err(text))
                .boxed()
        }),
        read_directory: Arc::new(|directory| read_directory(directory).boxed()),
        read_link: Arc::new(|path| read_link(path.to_owned()).boxed()),
        stat_mtime_ms: Arc::new(|path| {
            let path = path.to_owned();
            async move {
                let modified = tokio::fs::metadata(path).await.ok()?.modified().ok()?;
                let since = modified.duration_since(UNIX_EPOCH).ok()?;
                i64::try_from(since.as_millis()).ok()
            }
            .boxed()
        }),
        platform: host.platform.clone(),
        environment: host.environment.clone(),
        home: host.home_dir.clone(),
    }
}

async fn read_directory(directory: String) -> Result<Vec<String>, String> {
    let mut entries = tokio::fs::read_dir(directory)
        .await
        .map_err(|error| error.to_string())?;
    let mut names = Vec::new();
    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|error| error.to_string())?
    {
        names.push(entry.file_name().to_string_lossy().into_owned());
    }
    Ok(names)
}

async fn read_link(path: String) -> Option<String> {
    let target = tokio::fs::read_link(path).await.ok()?;
    Some(target.to_string_lossy().into_owned())
}

fn process_input(command: String, args: Vec<String>) -> ProcessRunInput {
    ProcessRunInput {
        command,
        args,
        cwd: None,
        spawn_cwd: None,
        timeout: None,
        env: None,
        stdin: None,
        on_stdout_chunk: None,
        on_spawn: None,
        max_output_bytes: None,
        output_mode: None,
        truncated_marker: None,
        timeout_behavior: None,
    }
}

fn running_deps(host: &SelfUpdateHost, runner: &PinnedRuntimeRunner) -> RunningDeps {
    let runner = runner.clone();
    RunningDeps {
        read_directory: Arc::new(|directory| read_directory(directory).boxed()),
        read_link: Arc::new(|path| read_link(path.to_owned()).boxed()),
        run_process: Arc::new(move |command, args| {
            let run = runner.run(ProcessRunInput {
                timeout: Some("10000".to_owned()),
                max_output_bytes: Some(16 * 1024 * 1024),
                ..process_input(command, args)
            });
            async move {
                let output = run.await.map_err(|error| error.to_string())?;
                Ok(ProcessRunOutput {
                    stdout: output.stdout,
                    exit_code: i64::from(output.code.unwrap_or(-1)),
                })
            }
            .boxed()
        }),
        windows_powershell_path: ortres_shared::windows_system::windows_powershell_path(&|name| {
            host.environment.get(name).cloned()
        }),
    }
}

/// `pruneRuntimesOnStart`: a server starting from the runtime its launcher settled on means
/// runtimes left by earlier updates can go. Node still does this while it starts the server, and
/// `t3 update` once it has switched.
pub async fn prune_runtimes_on_start(
    base_dir: &str,
    managed: bool,
    host: &SelfUpdateHost,
    runner: &PinnedRuntimeRunner,
) -> Vec<String> {
    let entry_path =
        pinned_runtime_paths(base_dir, &host.current_version, &host.platform).entry_path;
    // The executable path is resolved, so it names the real path of a symlinked T3 home.
    let real_entry_path = real_path(&entry_path)
        .await
        .unwrap_or_else(|| entry_path.clone());
    if !managed && host.executable_path != entry_path && host.executable_path != real_entry_path {
        return Vec::new();
    }
    let environment = host
        .environment
        .iter()
        .map(|(name, value)| (name.clone(), Some(value.clone())))
        .collect();
    // A stopped service's unit still names the launcher runtime it will start.
    let unit_path =
        boot_service_unit_path(&host.platform, &host.home_dir, &environment, runner).await;
    let program = match unit_path {
        Some(unit_path) => tokio::fs::read(unit_path)
            .await
            .ok()
            .and_then(|bytes| service_unit_program_of(&decode_service_unit(&bytes))),
        None => None,
    };
    // The unit may name it through another spelling of a symlinked T3 home.
    let references = match program {
        Some(program) => {
            let real = real_path(&program).await.unwrap_or_else(|| program.clone());
            vec![program, real]
        }
        None => Vec::new(),
    };
    let fs = host_fs_deps(host);
    let running = running_deps(host, runner);
    let keep = [host.current_version.clone()];
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|since| i64::try_from(since.as_millis()).ok())
        .unwrap_or_default();
    let removed = prune_pinned_runtimes(&fs, &running, base_dir, &keep, &references, || async {
        match PINNED_RUNTIME_INSTALL_LOCK.acquire().await {
            Ok(_permit) => {
                select_unused_runtimes(&fs, &running, base_dir, &keep, &references, now_ms).await
            }
            Err(_) => HashSet::new(),
        }
    })
    .await;
    if !removed.is_empty() {
        tracing::info!(versions = ?removed, "Removed unused t3 runtimes.");
    }
    removed
}

/// The client checks this when planning; the host checks again because its database may have
/// moved on since (another client updated it). Stable and Nightly each build their own commits,
/// so crossing tracks needs the target release to know every migration this database holds.
/// `database_migration` is read only for a crossing; `None` when the database cannot be read.
pub fn track_switch_block_reason(
    server_version: &str,
    target_version: &str,
    target_database_migration: Option<i64>,
    database_migration: impl FnOnce() -> Option<i64>,
) -> Option<String> {
    if !crosses_release_track(server_version, target_version) {
        return None;
    }
    match (target_database_migration, database_migration()) {
        (Some(target), Some(database)) => (target < database).then(|| {
            format!(
                "This database has changes t3@{target_version} does not support yet; it stays on this release."
            )
        }),
        _ => Some(format!(
            "Cannot confirm this database works with t3@{target_version}. Switch tracks from Settings → About → Update track, which checks it first."
        )),
    }
}

/// What `make` takes from its context.
pub struct ServerSelfUpdateContext {
    pub base_dir: String,
    pub db_path: String,
    /// `ServerConfig.mode`.
    pub mode: String,
    pub desktop_app_update: DesktopAppUpdate,
    pub policy: Option<ManagedPolicyDocument>,
    pub launcher: Box<dyn UpdateLauncher>,
    pub install_hold: InstallHold,
    pub runner: PinnedRuntimeRunner,
    pub http_client: PinnedRuntimeHttpClient,
    pub host: SelfUpdateHost,
    /// This server has no Node, and so none for the target.
    pub runs_without_node: bool,
}

/// `ServerSelfUpdate`.
pub struct ServerSelfUpdate {
    context: ServerSelfUpdateContext,
    capability: Option<&'static str>,
    release_base_url: Option<String>,
    in_flight: AtomicBool,
}

const NOT_ASKED: &str = "Could not ask the service launcher to activate the prepared update.";

/// Gives the slot back unless the update was handed off; a dropped update gives it back too.
struct InFlight<'a>(Option<&'a AtomicBool>);

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        if let Some(in_flight) = self.0 {
            in_flight.store(false, Ordering::SeqCst);
        }
    }
}

fn fail_with(reason: impl Into<String>) -> ServerSelfUpdateError {
    ServerSelfUpdateError {
        reason: reason.into(),
        track_mismatch: None,
        cause: None,
    }
}

fn fail_with_cause(reason: impl Into<String>, cause: Value) -> ServerSelfUpdateError {
    ServerSelfUpdateError {
        cause: Some(cause),
        ..fail_with(reason)
    }
}

/// `make`, without the prune at the start of a server, which Node does.
pub fn make(context: ServerSelfUpdateContext) -> Arc<ServerSelfUpdate> {
    let mirror = managed_update_mirror(context.policy.as_ref());
    let release_base_url = mirror.map(|mirror| mirror.feed_url).or_else(|| {
        context
            .host
            .environment
            .get(CLI_RELEASE_BASE_URL_ENV)
            .cloned()
    });
    let capability = if context.mode == "desktop" {
        Some("desktop-managed")
    } else {
        context.launcher.protocol().map(|_| "boot-service")
    };
    Arc::new(ServerSelfUpdate {
        context,
        capability,
        release_base_url,
        in_flight: AtomicBool::new(false),
    })
}

impl ServerSelfUpdate {
    fn crosses_track_unsafely(&self, input: &ServerSelfUpdateInput) -> Option<String> {
        track_switch_block_reason(
            &self.context.host.current_version,
            &input.target_version,
            input.target_database_migration,
            || database_migration_head(&self.context.db_path),
        )
    }

    /// `update`.
    pub async fn update<F, Fut, H, Hut>(
        self: &Arc<Self>,
        input: ServerSelfUpdateInput,
        mut report_progress: F,
        on_handoff_accepted: H,
    ) -> Result<ServerSelfUpdateResult, ServerSelfUpdateError>
    where
        F: FnMut(ServerSelfUpdateProgressStage) -> Fut + Send,
        Fut: Future<Output = Result<(), ServerSelfUpdateError>> + Send,
        H: FnOnce() -> Hut + Send + 'static,
        Hut: Future<Output = ()> + Send + 'static,
    {
        let target_channel = (self.capability == Some("boot-service")).then(|| {
            match cli_release_channel_of(input.target_version.trim()) {
                "nightly" => CliReleaseChannel::Nightly,
                "preview" => CliReleaseChannel::Preview,
                _ => CliReleaseChannel::Stable,
            }
        });
        if let Some(refusal) = managed_update_refusal(self.context.policy.as_ref(), target_channel)
        {
            return Err(fail_with(refusal));
        }
        if self.capability == Some("desktop-managed") {
            let unsafe_crossing = input
                .channel
                .and_then(|_| self.crosses_track_unsafely(&input));
            if let Some(reason) = unsafe_crossing {
                return Err(fail_with(reason));
            }
            if self.context.desktop_app_update.available {
                let track_switch = input.channel.map(|channel| DesktopTrackSwitch {
                    channel: match channel {
                        DesktopUpdateChannel::Latest => "latest".to_owned(),
                        DesktopUpdateChannel::Nightly => "nightly".to_owned(),
                    },
                    target_version: input.target_version.clone(),
                });
                return self
                    .context
                    .desktop_app_update
                    .run(report_progress, track_switch.as_ref())
                    .await;
            }
            return Err(fail_with(
                "This server is managed by the Ortres desktop app on its machine; update the desktop app to update it.",
            ));
        }
        // The target must accept the launcher that will run it, which can be older than this server.
        let (Some(_), Some(protocol)) = (self.capability, self.context.launcher.protocol()) else {
            return Err(fail_with(
                "Remote updates require the Ortres background service. Run `t3 service install` on the server machine.",
            ));
        };
        if let Some(reason) = self.crosses_track_unsafely(&input) {
            return Err(fail_with(reason));
        }
        let target_version = input.target_version.trim().to_owned();
        if !is_exact_service_version(&target_version) {
            return Err(fail_with(format!(
                "'{target_version}' is not an exact t3 version."
            )));
        }
        if self.in_flight.swap(true, Ordering::SeqCst) {
            return Err(fail_with("A server update is already in progress."));
        }
        let mut slot = InFlight(Some(&self.in_flight));

        report_progress(ServerSelfUpdateProgressStage::Downloading).await?;
        let paths = self
            .install(&target_version, protocol)
            .await
            .map_err(|error| self.install_failure(&target_version, error))?;

        if input.stage_only == Some(true) {
            return Ok(ServerSelfUpdateResult {
                target_version,
                method: "boot-service",
                update_id: None,
                desktop_update_token: None,
            });
        }
        report_progress(ServerSelfUpdateProgressStage::Installing).await?;
        // Spawned so that dropping this future cannot split the request from the marker.
        let service = Arc::clone(self);
        let target = target_version.clone();
        let handoff = tokio::spawn(async move {
            let update_id = service
                .context
                .launcher
                .request_update(&target, &service.context.db_path)
                .await
                .map_err(|refusal| {
                    let reason = refusal.reason.unwrap_or_else(|| NOT_ASKED.to_owned());
                    fail_with_cause(reason, refusal.cause)
                })?;
            // The launcher stops this server next; one from before its serving lock holds nothing
            // until the new server starts, so this marker is what an SSH launch waits on.
            let marker = std::path::Path::new(&service.context.base_dir)
                .join("runtime")
                .join(DESKTOP_UPDATE_IN_PROGRESS_MARKER_FILE);
            if let Err(cause) = desktop_update_marker::publish(&marker.to_string_lossy()) {
                tracing::warn!(%cause, "Could not publish the update marker.");
            }
            on_handoff_accepted().await;
            Ok::<_, ServerSelfUpdateError>(update_id)
        });
        let update_id = handoff.await.map_err(|error| {
            fail_with_cause(NOT_ASKED, error_defect("Error", &error.to_string()))
        })??;
        // The launcher stops this server: no further update may start.
        slot.0 = None;
        tracing::info!(
            %update_id,
            %target_version,
            runtime_path = %paths,
            "Server update prepared; handing off to the service launcher."
        );
        Ok(ServerSelfUpdateResult {
            target_version,
            method: "boot-service",
            update_id: Some(update_id),
            desktop_update_token: None,
        })
    }

    /// The staged runtime's entry path.
    async fn install(
        &self,
        target_version: &str,
        launcher_protocol: u32,
    ) -> Result<String, PinnedRuntimeError> {
        let context = &self.context;
        let _hold = (context.install_hold)().await;
        let validate: PinnedRuntimeValidateFn = {
            let (runner, target) = (context.runner.clone(), target_version.to_owned());
            let db_path = context.db_path.clone();
            let runs_without_node = context.runs_without_node;
            Arc::new(move |runtime| {
                let (runner, target, db_path) = (runner.clone(), target.clone(), db_path.clone());
                async move {
                    if runs_without_node {
                        check_runs_alone(&runner, &runtime, &target).await?;
                    }
                    run_staged_service_preflight(
                        &runner,
                        &runtime,
                        &target,
                        &db_path,
                        launcher_protocol,
                    )
                    .await
                }
                .boxed() as BoxFuture<'static, Result<(), PinnedRuntimeError>>
            })
        };
        let paths = ensure_pinned_runtime_installed(PinnedRuntimeInstallInput {
            base_dir: context.base_dir.clone(),
            version: target_version.to_owned(),
            platform: context.host.platform.clone(),
            arch: context.host.arch.clone(),
            release_base_url: self.release_base_url.clone(),
            require_published_release: Some(
                managed_update_mirror(context.policy.as_ref()).is_some(),
            ),
            http_client: context.http_client.clone(),
            runner: context.runner.clone(),
            validate,
            on_progress: None,
            retry_delay_ms: None,
            stall_timeout_ms: None,
        })
        .await?;
        Ok(paths.entry_path)
    }

    fn install_failure(
        &self,
        target_version: &str,
        error: PinnedRuntimeError,
    ) -> ServerSelfUpdateError {
        let cause = error.defect();
        let install = match &error {
            PinnedRuntimeError::Preflight(blocked) => {
                return fail_with_cause(blocked.reason.clone(), cause);
            }
            PinnedRuntimeError::Install(install) => install,
        };
        if let Some(mirror) = managed_update_mirror(self.context.policy.as_ref())
            && is_unpublished_release(&error)
        {
            return fail_with_cause(
                format!(
                    "{}'s update mirror has no t3@{target_version} for this machine.",
                    mirror.organization
                ),
                cause,
            );
        }
        let download_failure: Vec<_> = [
            install.http_status.map(|status| format!("HTTP {status}")),
            install
                .download_host
                .as_ref()
                .map(|host| format!("from {host}")),
        ]
        .into_iter()
        .flatten()
        .collect();
        let download_failure = if download_failure.is_empty() {
            String::new()
        } else {
            format!(" ({})", download_failure.join(" "))
        };
        fail_with_cause(
            format!(
                "Could not prepare t3@{target_version} while {}{download_failure}.",
                install.step
            ),
            cause,
        )
    }

    /// `commitDesktopUpdate`: success stops the server.
    pub async fn commit_desktop_update<H, Hut>(
        &self,
        request_id: &str,
        on_handoff_accepted: H,
    ) -> Result<std::convert::Infallible, ServerSelfUpdateError>
    where
        H: FnOnce() -> Hut + Send + 'static,
        Hut: Future<Output = ()> + Send + 'static,
    {
        self.context
            .desktop_app_update
            .commit(request_id, on_handoff_accepted)
            .await
    }
}

/// `updateProgressStream`. The update outlives client sockets; progress offers to a closed
/// stream are ignored.
pub fn update_progress_stream(
    self_update: Arc<ServerSelfUpdate>,
    input: ServerSelfUpdateInput,
) -> impl Stream<Item = Result<ServerSelfUpdateProgressEvent, ServerSelfUpdateError>> {
    let (offer, events) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let progress = offer.clone();
        let result = self_update
            .update(
                input,
                move |stage| {
                    let _ = progress.send(Ok(ServerSelfUpdateProgressEvent::Progress { stage }));
                    std::future::ready(Ok(()))
                },
                || std::future::ready(()),
            )
            .await;
        let _ = offer.send(result.map(|result| ServerSelfUpdateProgressEvent::Complete { result }));
    });
    futures::stream::unfold(events, |mut events| async move {
        events.recv().await.map(|event| (event, events))
    })
}

#[cfg(test)]
#[path = "self_update_tests.rs"]
mod tests;
