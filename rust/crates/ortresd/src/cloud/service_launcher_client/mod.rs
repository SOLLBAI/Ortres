#![allow(dead_code)]

//! Port of `apps/server/src/cloud/serviceLauncherClient.ts`: how a server talks to the service
//! launcher that started it.
//!
//! TS reads the channel from Node's `process`; here it is an injected [`ServiceLauncherProcess`].

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tokio::sync::mpsc::UnboundedReceiver;

use super::pinned_runtime::{pinned_runtime_paths, pinned_runtime_versions_dir};
use super::published_archive::{posix_launcher_script, read_posix_launcher_target};
use super::service_protocol::{
    SERVICE_LAUNCHER_CONTEXT_ENV, ServiceLauncherChildMessage, ServiceLauncherContext,
    ServiceLauncherParentMessage, ServiceUpdateRecord, SupportedLauncherProtocol,
    decode_service_launcher_context, decode_service_launcher_parent_message,
};
use super::user_manager_oom::RESTORE_OOMD_WATCH_SCRIPT;

const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceLauncherOperation {
    DecodeContext,
    VersionMismatch,
    Unmanaged,
    Send,
    Disconnect,
    Timeout,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceLauncherClientError {
    pub operation: ServiceLauncherOperation,
    pub cause: Option<String>,
}

impl From<ServiceLauncherOperation> for ServiceLauncherClientError {
    fn from(operation: ServiceLauncherOperation) -> Self {
        Self {
            operation,
            cause: None,
        }
    }
}

impl fmt::Display for ServiceLauncherClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.operation {
            ServiceLauncherOperation::DecodeContext => {
                "The service launcher supplied invalid startup context."
            }
            ServiceLauncherOperation::VersionMismatch => {
                "The service launcher started a different t3 version."
            }
            ServiceLauncherOperation::Unmanaged => "This server is not managed by the launcher.",
            ServiceLauncherOperation::Send => "Could not send a request to the service launcher.",
            ServiceLauncherOperation::Disconnect => {
                "The service launcher disconnected before acknowledging the request."
            }
            ServiceLauncherOperation::Timeout => {
                "The service launcher did not respond within 30 seconds."
            }
        })
    }
}

impl std::error::Error for ServiceLauncherClientError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceLauncherRejectedError {
    pub target_version: String,
    pub reason: String,
}

impl fmt::Display for ServiceLauncherRejectedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason)
    }
}

impl std::error::Error for ServiceLauncherRejectedError {}

/// What `request_update` fails with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestUpdateError {
    Client(ServiceLauncherClientError),
    Rejected(ServiceLauncherRejectedError),
}

impl fmt::Display for RequestUpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Client(error) => error.fmt(f),
            Self::Rejected(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for RequestUpdateError {}

#[derive(Debug, Clone, PartialEq)]
pub enum ServiceLauncherProcessEvent {
    Message(Value),
    Disconnect,
}

pub type SendFuture = Pin<Box<dyn Future<Output = Result<(), String>> + Send>>;

/// The IPC channel to the parent process.
pub trait ServiceLauncherProcess: Send + Sync {
    fn connected(&self) -> bool;
    fn send(&self, message: ServiceLauncherChildMessage) -> SendFuture;
    /// Events from now on; dropping the receiver unsubscribes.
    fn on(&self) -> UnboundedReceiver<ServiceLauncherProcessEvent>;
}

/// The `HostProcess` facts the client reads.
#[derive(Debug, Clone, Default)]
pub struct HostProcess {
    pub environment: HashMap<String, String>,
    pub platform: String,
    pub working_directory: String,
}

/// The launcher context this process was started with; `None` when no launcher manages it.
fn resolve_startup(
    host: &dyn ServiceLauncherProcess,
    environment: &HashMap<String, String>,
    current_version: &str,
) -> Result<Option<ServiceLauncherContext>, ServiceLauncherClientError> {
    // IPC channels are not inherited; without one, launcher context belongs to an ancestor.
    if !host.connected() {
        return Ok(None);
    }
    let Some(raw_context) = environment.get(SERVICE_LAUNCHER_CONTEXT_ENV) else {
        return Ok(None);
    };
    let context = decode_service_launcher_context(raw_context)
        .ok_or(ServiceLauncherOperation::DecodeContext)?;
    if context.child_version != current_version {
        return Err(ServiceLauncherOperation::VersionMismatch.into());
    }
    Ok(Some(context))
}

/// Whether a launcher manages this process.
pub fn resolve_service_launcher_mode(
    host: &dyn ServiceLauncherProcess,
    environment: &HashMap<String, String>,
    current_version: &str,
) -> Result<bool, ServiceLauncherClientError> {
    resolve_startup(host, environment, current_version).map(|context| context.is_some())
}

/// `path.resolve`: absolute, with `.` and `..` removed without reading links.
fn resolve_path(cwd: &str, path: &Path) -> PathBuf {
    let mut resolved = PathBuf::new();
    for component in Path::new(cwd).join(path).components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            other => resolved.push(other),
        }
    }
    resolved
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(info) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    let executable = std::os::unix::fs::PermissionsExt::mode(&info.permissions()) & 0o111 != 0;
    #[cfg(not(unix))]
    let executable = false;
    info.is_file() && executable
}

fn launcher_candidates(host: &HostProcess) -> Vec<PathBuf> {
    let set = |name: &str| host.environment.get(name).filter(|value| !value.is_empty());
    let mut candidates: Vec<PathBuf> = set("ORTRES_INSTALL_BIN_DIR")
        .map(PathBuf::from)
        .or_else(|| set("HOME").map(|home| Path::new(home).join(".local").join("bin")))
        .map(|directory| directory.join("t3"))
        .into_iter()
        .collect();
    let search_path = host.environment.get("PATH").map_or("", String::as_str);
    if search_path.is_empty() {
        return candidates;
    }
    for directory in search_path.split(':') {
        let found = if directory.is_empty() {
            // Like the shell, an empty entry of a nonempty PATH is the working directory, and one
            // it cannot run is passed over.
            let candidate = Path::new(&host.working_directory).join("t3");
            is_executable_file(&candidate).then_some(candidate)
        } else {
            let candidate = Path::new(directory).join("t3");
            let exists = candidate.try_exists().unwrap_or_else(|cause| {
                tracing::warn!(launched_as = %candidate.display(), %cause, "Could not check the t3 command on PATH");
                false
            });
            exists.then_some(candidate)
        };
        if let Some(candidate) = found {
            if !candidates.contains(&candidate) {
                candidates.push(candidate);
            }
            break;
        }
    }
    candidates
}

type Rename<'a> = &'a (dyn Fn(&Path, &Path) -> io::Result<()> + Send + Sync);

/// `writePosixLauncher` without `exclusive`: replaces `launcher` in one step.
fn write_posix_launcher(launcher: &Path, executable: &str, rename: Rename<'_>) -> io::Result<()> {
    let directory = launcher.parent().unwrap_or(Path::new("."));
    let staging = tempfile::Builder::new()
        .prefix(".t3-")
        .tempfile_in(directory)?
        .into_temp_path();
    std::fs::write(&staging, posix_launcher_script(executable))?;
    #[cfg(unix)]
    std::fs::set_permissions(
        &staging,
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )?;
    rename(&staging, launcher)
}

fn repoint_launcher(
    launched_as: &Path,
    cwd: &str,
    versions_dir: &Path,
    executable: &str,
    rename: Rename<'_>,
) -> io::Result<()> {
    // Windows reports a file that is not a link as ERROR_NOT_A_REPARSE_POINT, Node as EINVAL.
    let is_not_a_link = |error: &io::Error| {
        matches!(
            error.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::InvalidInput
        ) || (cfg!(windows) && error.raw_os_error() == Some(4390))
    };
    // A legacy symlink, or the script install.sh and `t3 update` write.
    let current = match std::fs::read_link(launched_as) {
        Ok(link) => {
            let directory = launched_as.parent().unwrap_or(Path::new("."));
            Some(resolve_path(cwd, &directory.join(link)))
        }
        Err(error) if is_not_a_link(&error) => {
            read_posix_launcher_target(&launched_as.to_string_lossy()).map(PathBuf::from)
        }
        Err(error) => return Err(error),
    };
    let Some(current) = current else {
        return Ok(());
    };
    let current = resolve_path(cwd, &current);
    let owned = current
        .strip_prefix(resolve_path(cwd, versions_dir))
        .is_ok_and(|relative| !relative.as_os_str().is_empty());
    if !owned {
        return Ok(());
    }
    write_posix_launcher(launched_as, executable, rename)
}

/// Returns the launchers that could not be moved, with why.
fn repoint_launchers_with(
    host: &HostProcess,
    base_dir: &str,
    target_version: &str,
    rename: Rename<'_>,
) -> Vec<(PathBuf, io::Error)> {
    if host.platform != "linux" && host.platform != "darwin" {
        return Vec::new();
    }
    let versions_dir = pinned_runtime_versions_dir(base_dir);
    let target = pinned_runtime_paths(base_dir, target_version, &host.platform);
    launcher_candidates(host)
        .into_iter()
        .filter_map(|launched_as| {
            repoint_launcher(
                &launched_as,
                &host.working_directory,
                &versions_dir,
                &target.entry_path,
                rename,
            )
            .err()
            .map(|cause| (launched_as, cause))
        })
        .collect()
}

pub fn repoint_launchers(host: &HostProcess, base_dir: &str, target_version: &str) {
    let rename = |from: &Path, to: &Path| std::fs::rename(from, to);
    for (launched_as, cause) in repoint_launchers_with(host, base_dir, target_version, &rename) {
        tracing::warn!(launched_as = %launched_as.display(), %cause, "Could not move the t3 command to the updated version");
    }
}

/// Completes when the launcher asks this server to stop, which Windows cannot signal.
pub async fn await_service_launcher_stop(
    host: &dyn ServiceLauncherProcess,
    environment: &HashMap<String, String>,
    current_version: &str,
) {
    if let Ok(Some(_)) = resolve_startup(host, environment, current_version) {
        let mut events = host.on();
        while let Some(event) = events.recv().await {
            if let ServiceLauncherProcessEvent::Message(message) = event
                && decode_service_launcher_parent_message(&message)
                    == Some(ServiceLauncherParentMessage::Stop)
            {
                return;
            }
        }
    }
    std::future::pending().await
}

pub struct ServiceLauncherClient {
    pub managed: bool,
    /// The supervising launcher's protocol. A remote update never replaces the launcher,
    /// so it can be older than this runtime's own.
    pub protocol: Option<SupportedLauncherProtocol>,
    host: Arc<dyn ServiceLauncherProcess>,
    host_process: HostProcess,
    update: Option<ServiceUpdateRecord>,
}

pub fn make(
    host: Arc<dyn ServiceLauncherProcess>,
    host_process: HostProcess,
    current_version: &str,
) -> Result<ServiceLauncherClient, ServiceLauncherClientError> {
    let context = resolve_startup(host.as_ref(), &host_process.environment, current_version)?;
    Ok(ServiceLauncherClient {
        managed: context.is_some(),
        protocol: context.as_ref().map(|context| context.protocol),
        update: context.and_then(|context| context.update),
        host,
        host_process,
    })
}

impl ServiceLauncherClient {
    /// The launcher that commits a remote update is the old one; its reload after commit
    /// keeps oomd's watch only if the policy is mirrored before it.
    async fn keep_oomd_watch(&self) {
        if self.host_process.platform != "linux" {
            return;
        }
        let child = tokio::process::Command::new("/bin/sh")
            .args(["-c", RESTORE_OOMD_WATCH_SCRIPT])
            .env_clear()
            .envs(&self.host_process.environment)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn();
        if let Ok(mut child) = child {
            let _ = tokio::time::timeout(Duration::from_secs(30), child.wait()).await;
        }
    }

    async fn exchange<T>(
        &self,
        message: ServiceLauncherChildMessage,
        accept: impl Fn(ServiceLauncherParentMessage) -> Option<T>,
    ) -> Result<T, ServiceLauncherClientError> {
        if !self.managed {
            return Err(ServiceLauncherOperation::Unmanaged.into());
        }
        let mut events = self.host.on();
        let mut sending = Some(self.host.send(message));
        let reply = async {
            loop {
                let event = tokio::select! {
                    sent = async {
                        match sending.as_mut() {
                            Some(sending) => sending.await,
                            None => std::future::pending().await,
                        }
                    } => {
                        sending = None;
                        if let Err(cause) = sent {
                            return Err(ServiceLauncherClientError {
                                operation: ServiceLauncherOperation::Send,
                                cause: Some(cause),
                            });
                        }
                        continue;
                    }
                    event = events.recv() => event,
                };
                match event {
                    Some(ServiceLauncherProcessEvent::Message(message)) => {
                        if let Some(reply) =
                            decode_service_launcher_parent_message(&message).and_then(&accept)
                        {
                            return Ok(reply);
                        }
                    }
                    Some(ServiceLauncherProcessEvent::Disconnect) | None => {
                        return Err(ServiceLauncherOperation::Disconnect.into());
                    }
                }
            }
        };
        tokio::time::timeout(EXCHANGE_TIMEOUT, reply)
            .await
            .unwrap_or_else(|_| Err(ServiceLauncherOperation::Timeout.into()))
    }

    /// The launcher's ID for the accepted update.
    pub async fn request_update(
        &self,
        target_version: &str,
        db_path: &str,
    ) -> Result<String, RequestUpdateError> {
        self.exchange(
            ServiceLauncherChildMessage::RequestUpdate {
                target_version: target_version.to_string(),
                db_path: db_path.to_string(),
            },
            |reply| match reply {
                ServiceLauncherParentMessage::UpdateAccepted { update_id } => Some(Ok(update_id)),
                ServiceLauncherParentMessage::UpdateRejected { reason } => Some(Err(reason)),
                _ => None,
            },
        )
        .await
        .map_err(RequestUpdateError::Client)?
        .map_err(|reason| {
            RequestUpdateError::Rejected(ServiceLauncherRejectedError {
                target_version: target_version.to_string(),
                reason,
            })
        })
    }

    /// Owned `t3` launchers move to the new runtime only when this start commits the trial.
    /// The outcome is never `Pending`.
    pub async fn prepare_trial(
        &self,
        base_dir: &str,
    ) -> Result<Option<ServiceUpdateRecord>, ServiceLauncherClientError> {
        let Some(ServiceUpdateRecord::Pending(pending)) = &self.update else {
            return Ok(self.update.clone());
        };
        self.keep_oomd_watch().await;
        self.exchange(
            ServiceLauncherChildMessage::Prepared {
                update_id: pending.id.clone(),
            },
            |reply| match reply {
                ServiceLauncherParentMessage::Committed { update_id } => {
                    (update_id == pending.id).then_some(())
                }
                _ => None,
            },
        )
        .await?;
        repoint_launchers(&self.host_process, base_dir, &pending.target_version);
        Ok(Some(ServiceUpdateRecord::Committed {
            id: pending.id.clone(),
            from_version: pending.from_version.clone(),
            target_version: pending.target_version.clone(),
            status: "committed".to_string(),
            reason: None,
        }))
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex;

    use serde_json::json;
    use tokio::sync::Notify;
    use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

    use super::*;

    #[derive(Default)]
    struct FakeLauncherProcess {
        disconnected: bool,
        send_error: Option<String>,
        sent: Mutex<Vec<ServiceLauncherChildMessage>>,
        sending: Notify,
        subscribed: Notify,
        listeners: Mutex<Vec<UnboundedSender<ServiceLauncherProcessEvent>>>,
    }

    impl FakeLauncherProcess {
        fn emit(&self, message: Value) {
            for listener in self.listeners.lock().unwrap().iter() {
                let _ = listener.send(ServiceLauncherProcessEvent::Message(message.clone()));
            }
        }
    }

    impl ServiceLauncherProcess for FakeLauncherProcess {
        fn connected(&self) -> bool {
            !self.disconnected
        }
        fn send(&self, message: ServiceLauncherChildMessage) -> SendFuture {
            self.sent.lock().unwrap().push(message);
            self.sending.notify_one();
            let result = self.send_error.clone().map_or(Ok(()), Err);
            Box::pin(async move { result })
        }
        fn on(&self) -> UnboundedReceiver<ServiceLauncherProcessEvent> {
            let (sender, receiver) = unbounded_channel();
            self.listeners.lock().unwrap().push(sender);
            self.subscribed.notify_one();
            receiver
        }
    }

    fn env(context: &Value) -> HashMap<String, String> {
        HashMap::from([(
            SERVICE_LAUNCHER_CONTEXT_ENV.to_string(),
            context.to_string(),
        )])
    }

    fn client(
        host: &Arc<FakeLauncherProcess>,
        context: &Value,
        version: &str,
    ) -> Result<ServiceLauncherClient, ServiceLauncherClientError> {
        make(
            Arc::clone(host) as Arc<dyn ServiceLauncherProcess>,
            HostProcess {
                environment: env(context),
                platform: "darwin".to_string(),
                working_directory: String::new(),
            },
            version,
        )
    }

    async fn request_update(reply: Value) -> Result<String, RequestUpdateError> {
        let host = Arc::new(FakeLauncherProcess::default());
        let client = client(
            &host,
            &json!({ "protocol": 4, "childVersion": "1.0.0" }),
            "1.0.0",
        )
        .unwrap();
        let (result, ()) =
            tokio::join!(client.request_update("1.1.0", "/tmp/state.sqlite"), async {
                host.sending.notified().await;
                host.emit(json!({ "type": "stop" }));
                host.emit(reply);
            });
        assert_eq!(
            *host.sent.lock().unwrap(),
            [ServiceLauncherChildMessage::RequestUpdate {
                target_version: "1.1.0".to_string(),
                db_path: "/tmp/state.sqlite".to_string(),
            }]
        );
        result
    }

    #[tokio::test]
    async fn returns_the_launcher_generated_id_only_after_update_acceptance() {
        let reply = json!({ "type": "update-accepted", "updateId": "launcher-id" });
        assert_eq!(request_update(reply).await.unwrap(), "launcher-id");
    }

    #[tokio::test]
    async fn preserves_a_launcher_rejection_as_a_distinct_error() {
        let reply = json!({ "type": "update-rejected", "reason": "requires local update" });
        assert_eq!(
            request_update(reply).await.unwrap_err(),
            RequestUpdateError::Rejected(ServiceLauncherRejectedError {
                target_version: "1.1.0".to_string(),
                reason: "requires local update".to_string(),
            })
        );
    }

    #[tokio::test]
    async fn stops_the_server_when_the_launcher_asks_over_ipc() {
        let host = FakeLauncherProcess::default();
        let environment = env(&json!({ "protocol": 4, "childVersion": "1.0.0" }));
        tokio::join!(
            await_service_launcher_stop(&host, &environment, "1.0.0"),
            async {
                host.subscribed.notified().await;
                host.emit(json!({ "type": "stop" }));
            }
        );
    }

    #[test]
    fn rejects_contradictory_trial_context_instead_of_leaving_activation_closed() {
        let host = Arc::new(FakeLauncherProcess::default());
        let context = json!({
            "protocol": 4,
            "childVersion": "1.1.0",
            "update": {
                "id": "update-1",
                "fromVersion": "1.0.0",
                "targetVersion": "1.2.0",
                "dbPath": "/tmp/state.sqlite",
                "status": "pending",
            },
        });
        assert_eq!(
            client(&host, &context, "1.1.0").err().unwrap().to_string(),
            "The service launcher supplied invalid startup context."
        );
        assert_eq!(
            client(
                &host,
                &json!({ "protocol": 4, "childVersion": "1.0.0" }),
                "1.1.0"
            )
            .err()
            .unwrap()
            .operation,
            ServiceLauncherOperation::VersionMismatch
        );
    }

    #[tokio::test]
    async fn ignores_launcher_context_inherited_without_an_ipc_channel() {
        let host = Arc::new(FakeLauncherProcess {
            disconnected: true,
            ..FakeLauncherProcess::default()
        });
        let client = client(
            &host,
            &json!({ "protocol": 4, "childVersion": "1.0.0" }),
            "1.1.0",
        )
        .unwrap();
        assert!(!client.managed);
        assert_eq!(
            client
                .request_update("1.2.0", "/tmp/state.sqlite")
                .await
                .unwrap_err(),
            RequestUpdateError::Client(ServiceLauncherOperation::Unmanaged.into())
        );
        assert!(host.sent.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_failed_send_fails_the_request() {
        let host = Arc::new(FakeLauncherProcess {
            send_error: Some("closed".to_string()),
            ..FakeLauncherProcess::default()
        });
        let client = client(
            &host,
            &json!({ "protocol": 3, "childVersion": "1.0.0" }),
            "1.0.0",
        )
        .unwrap();
        assert_eq!(client.protocol, Some(SupportedLauncherProtocol::V3));
        assert_eq!(
            client.request_update("1.2.0", "/db").await.unwrap_err(),
            RequestUpdateError::Client(ServiceLauncherClientError {
                operation: ServiceLauncherOperation::Send,
                cause: Some("closed".to_string()),
            })
        );
    }

    struct Home {
        root: tempfile::TempDir,
    }

    impl Home {
        fn new(versions: &[&str]) -> Self {
            let home = Self {
                root: tempfile::tempdir().unwrap(),
            };
            for version in versions {
                home.write(&home.exe(version), "");
            }
            home
        }
        fn path(&self, relative: &str) -> PathBuf {
            relative
                .split('/')
                .fold(self.root.path().to_path_buf(), |path, part| path.join(part))
        }
        fn base_dir(&self) -> String {
            self.path(".t3").to_string_lossy().into_owned()
        }
        fn exe(&self, version: &str) -> PathBuf {
            self.path(&format!(".t3/runtime/versions/{version}/t3"))
        }
        fn script(&self, version: &str) -> String {
            posix_launcher_script(&self.exe(version).to_string_lossy())
        }
        fn write(&self, path: &Path, contents: &str) {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, contents).unwrap();
        }
        fn host(&self, env: &[(&str, &str)]) -> HostProcess {
            let home = self.root.path().to_string_lossy().into_owned();
            HostProcess {
                environment: std::iter::once(("HOME".to_string(), home))
                    .chain(env.iter().map(|(k, v)| (k.to_string(), v.to_string())))
                    .collect(),
                platform: "linux".to_string(),
                working_directory: self.path("work").to_string_lossy().into_owned(),
            }
        }
    }

    fn read(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    #[test]
    fn moves_a_script_launcher_and_reports_one_it_cannot_write() {
        let home = Home::new(&["1.5.0", "2.0.0"]);
        let installed = home.path(".local/bin/t3");
        home.write(&installed, &home.script("1.5.0"));
        let host = home.host(&[]);

        let refuse = |_: &Path, _: &Path| Err(io::Error::from(io::ErrorKind::PermissionDenied));
        let failed = repoint_launchers_with(&host, &home.base_dir(), "2.0.0", &refuse);
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].0, installed);
        assert_eq!(read(&installed), home.script("1.5.0"));
        // The staged file is gone.
        assert_eq!(
            std::fs::read_dir(installed.parent().unwrap())
                .unwrap()
                .count(),
            1
        );

        let windows = HostProcess {
            platform: "win32".to_string(),
            ..host.clone()
        };
        repoint_launchers(&windows, &home.base_dir(), "2.0.0");
        assert_eq!(read(&installed), home.script("1.5.0"));

        repoint_launchers(&host, &home.base_dir(), "2.0.0");
        assert_eq!(read(&installed), home.script("2.0.0"));
    }

    #[test]
    fn leaves_unowned_install_files_untouched() {
        let home = Home::new(&["2.0.0"]);
        let installed = home.path(".local/bin/t3");
        for contents in [
            "user-owned file".to_string(),
            posix_launcher_script(
                &home
                    .path("other/runtime/versions/1.0.0/t3")
                    .to_string_lossy(),
            ),
            posix_launcher_script(
                &home
                    .path(".t3/runtime/versions/../elsewhere/t3")
                    .to_string_lossy(),
            ),
        ] {
            home.write(&installed, &contents);
            repoint_launchers(&home.host(&[]), &home.base_dir(), "2.0.0");
            assert_eq!(read(&installed), contents);
        }
    }

    #[tokio::test]
    async fn a_stored_outcome_is_replayed_without_asking_the_launcher() {
        let host = Arc::new(FakeLauncherProcess::default());
        let context = json!({
            "protocol": 3,
            "childVersion": "1.1.0",
            "update": {
                "id": "update-1",
                "fromVersion": "1.0.0",
                "targetVersion": "1.1.0",
                "status": "committed",
            },
        });
        let outcome = client(&host, &context, "1.1.0")
            .unwrap()
            .prepare_trial("/unused")
            .await
            .unwrap();
        assert!(matches!(
            outcome,
            Some(ServiceUpdateRecord::Committed { .. })
        ));
        assert!(host.sent.lock().unwrap().is_empty());
    }

    // These need symlinks, `:`-separated PATHs, execute bits or /bin/sh.
    #[cfg(unix)]
    mod posix {
        use std::os::unix::fs::{PermissionsExt, symlink};

        use super::*;

        fn link(target: &Path, path: &Path) {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            symlink(target, path).unwrap();
        }

        fn text(path: &Path) -> String {
            path.to_string_lossy().into_owned()
        }

        fn executable(path: &Path) {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        // regression: #34502 a remote update never replaces the launcher, so an installed one stays protocol 3
        #[tokio::test]
        async fn waits_for_the_launcher_to_commit_the_trial_then_moves_owned_launchers() {
            for protocol in [3, 4] {
                let home = Home::new(&["1.0.0", "1.1.0"]);
                let installed = home.path(".local/bin/t3");
                link(&home.exe("1.0.0"), &installed);
                // The launcher reloads the user manager after commit, so oomd's watch must already be mirrored.
                let calls = home.path("systemctl-calls");
                let systemctl = home.path("bin/systemctl");
                std::fs::create_dir_all(home.path("bin")).unwrap();
                crate::test_program::write_program(
                    &systemctl,
                    [
                        "#!/bin/sh",
                        &format!("echo \"$*\" >>'{}'", text(&calls)),
                        "case \"$*\" in",
                        "  *ControlGroup*) echo /user.slice/user-1000.slice/user@1000.service ;;",
                        "  *ManagedOOMMemoryPressureLimit*) echo 0 ;;",
                        "  *ManagedOOMMemoryPressure\\ *) echo kill ;;",
                        "esac",
                        "",
                    ]
                    .join("\n"),
                );
                let context = json!({
                    "protocol": protocol,
                    "childVersion": "1.1.0",
                    "update": {
                        "id": "update-1",
                        "fromVersion": "1.0.0",
                        "targetVersion": "1.1.0",
                        "dbPath": "/tmp/state.sqlite",
                        "status": "pending",
                    },
                });
                let host = Arc::new(FakeLauncherProcess::default());
                let mut host_process = home.host(&[(
                    "PATH",
                    &format!("{}:/usr/bin:/bin", text(&home.path("bin"))),
                )]);
                host_process.environment.extend(env(&context));
                let client = make(
                    Arc::clone(&host) as Arc<dyn ServiceLauncherProcess>,
                    host_process,
                    "1.1.0",
                )
                .unwrap();
                let base_dir = home.base_dir();
                let (outcome, ()) = tokio::join!(client.prepare_trial(&base_dir), async {
                    host.sending.notified().await;
                    // Nothing runs systemctl after "prepared", so the log is what ran before it.
                    assert!(read(&calls).contains(
                        "--user set-property --runtime -- -.slice ManagedOOMMemoryPressure=kill"
                    ));
                    assert_eq!(std::fs::read_link(&installed).unwrap(), home.exe("1.0.0"));
                    host.emit(json!({ "type": "committed", "updateId": "another" }));
                    host.emit(json!({ "type": "committed", "updateId": "update-1" }));
                });
                assert_eq!(
                    outcome.unwrap(),
                    Some(ServiceUpdateRecord::Committed {
                        id: "update-1".to_string(),
                        from_version: "1.0.0".to_string(),
                        target_version: "1.1.0".to_string(),
                        status: "committed".to_string(),
                        reason: None,
                    })
                );
                assert_eq!(
                    *host.sent.lock().unwrap(),
                    [ServiceLauncherChildMessage::Prepared {
                        update_id: "update-1".to_string()
                    }]
                );
                assert_eq!(read(&installed), home.script("1.1.0"));
            }
        }

        #[test]
        fn updates_custom_install_and_path_launchers_including_older_versions() {
            let home = Home::new(&["1.0.0", "1.5.0", "2.0.0"]);
            let installed = home.path("custom/bin/t3");
            let on_path = home.path("bin/t3");
            home.write(&installed, &home.script("1.5.0"));
            link(&home.exe("1.0.0"), &on_path);
            let host = home.host(&[
                ("ORTRES_INSTALL_BIN_DIR", &text(installed.parent().unwrap())),
                ("PATH", &text(on_path.parent().unwrap())),
            ]);
            repoint_launchers(&host, &home.base_dir(), "2.0.0");
            // The script is rewritten and the legacy symlink becomes one.
            assert_eq!(read(&installed), home.script("2.0.0"));
            assert_eq!(read(&on_path), home.script("2.0.0"));
        }

        #[test]
        fn still_moves_the_path_launcher_when_the_install_bin_one_cannot_be_rewritten() {
            let home = Home::new(&["1.0.0", "2.0.0"]);
            let installed = home.path(".local/bin/t3");
            let on_path = home.path("bin/t3");
            link(&home.exe("1.0.0"), &installed);
            link(&home.exe("1.0.0"), &on_path);
            let rename = |from: &Path, to: &Path| {
                if to == installed {
                    Err(io::Error::from(io::ErrorKind::PermissionDenied))
                } else {
                    std::fs::rename(from, to)
                }
            };
            let host = home.host(&[("PATH", &text(on_path.parent().unwrap()))]);
            let failed = repoint_launchers_with(&host, &home.base_dir(), "2.0.0", &rename);
            assert_eq!(failed.len(), 1);
            assert_eq!(failed[0].0, installed);
            assert_eq!(std::fs::read_link(&installed).unwrap(), home.exe("1.0.0"));
            assert_eq!(read(&on_path), home.script("2.0.0"));
        }

        #[test]
        fn leaves_unowned_path_symlinks_untouched_after_self_update() {
            let home = Home::new(&["2.0.0"]);
            let foreign = home.path("other-home/runtime/versions/1.0.0/t3");
            home.write(&foreign, "user-owned file");
            let on_path = home.path("bin/t3");
            link(&foreign, &on_path);
            let host = home.host(&[("PATH", &text(on_path.parent().unwrap()))]);
            repoint_launchers(&host, &home.base_dir(), "2.0.0");
            assert_eq!(std::fs::read_link(&on_path).unwrap(), foreign);
        }

        #[test]
        fn treats_an_empty_path_entry_like_the_shell_does() {
            let home = Home::new(&["1.0.0", "2.0.0"]);
            executable(&home.exe("1.0.0"));
            let missing = text(&home.path("missing"));
            let in_cwd = home.path("work/t3");
            for (search_path, moved) in [
                (format!(":{missing}"), true),
                (format!("{missing}:"), true),
                (String::new(), false),
            ] {
                let _ = std::fs::remove_file(&in_cwd);
                link(&home.exe("1.0.0"), &in_cwd);
                repoint_launchers(
                    &home.host(&[("PATH", &search_path)]),
                    &home.base_dir(),
                    "2.0.0",
                );
                // A nonempty PATH searches the working directory there; an empty PATH searches nothing.
                if moved {
                    assert_eq!(read(&in_cwd), home.script("2.0.0"));
                } else {
                    assert_eq!(std::fs::read_link(&in_cwd).unwrap(), home.exe("1.0.0"));
                }
            }
        }

        #[test]
        fn passes_over_a_working_directory_t3_the_shell_cannot_run() {
            let home = Home::new(&["1.0.0", "2.0.0"]);
            // A directory named t3 in the working directory, which the shell skips.
            std::fs::create_dir_all(home.path("work/t3")).unwrap();
            let on_path = home.path("bin/t3");
            link(&home.exe("1.0.0"), &on_path);
            let host = home.host(&[("PATH", &format!(":{}", text(on_path.parent().unwrap())))]);
            repoint_launchers(&host, &home.base_dir(), "2.0.0");
            assert_eq!(read(&on_path), home.script("2.0.0"));
        }
    }
}
