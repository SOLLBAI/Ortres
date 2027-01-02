//! Stopping the process tree an ACP runtime owns: `signalOwnedProcessGroup`, the tree
//! terminators, `terminateOwnedProcessGroupImpl` and the force-stop finalizer of
//! `spawnAcpConnection` in `packages/provider-acp/src/server/AcpSessionRuntime.ts`.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::{BoxFuture, Shared};
use tokio::sync::Mutex;

use crate::claude_process::{ClaudeProcessError, ProcessSignal, signal_process_group};
use crate::server_acp_session_runtime::AcpProcessGroupTerminationError;
use crate::server_acp_session_runtime::linux_cgroup::{
    AcpLinuxCgroupLease, terminate_linux_cgroup_lease,
};
use crate::server_acp_session_runtime::process_tree::{
    AcpPosixOwnershipState, AcpPosixProcessTreeController, AcpPosixSignal,
    make_posix_process_tree_controller, read_linux_process_identity, signal_linux_cgroup_root_term,
    terminate_posix_owned_process_tree,
};
use crate::server_acp_session_runtime::windows_taskkill::terminate_windows_process_tree_with_taskkill;

/// How long the tree has between SIGTERM and SIGKILL when the options leave it out.
pub const DEFAULT_PROCESS_GROUP_TERMINATION_GRACE: Duration = Duration::from_secs(1);

pub type AcpTermination = BoxFuture<'static, Result<(), AcpProcessGroupTerminationError>>;
/// Stops the whole tree of one pid: `windowsProcessTreeTerminator` or taskkill.
pub type AcpProcessTreeTerminatorFn = Arc<dyn Fn(i64) -> AcpTermination + Send + Sync>;
/// Signals the group a pid leads; `false` when the group is already gone.
pub type AcpProcessGroupSignalFn = Arc<
    dyn Fn(i64, AcpPosixSignal) -> BoxFuture<'static, Result<bool, AcpProcessGroupTerminationError>>
        + Send
        + Sync,
>;

pub fn acp_taskkill_terminator() -> AcpProcessTreeTerminatorFn {
    Arc::new(|pid| Box::pin(terminate_windows_process_tree_with_taskkill(pid)))
}

pub fn acp_process_group_signaler() -> AcpProcessGroupSignalFn {
    Arc::new(|pid, signal| Box::pin(signal_owned_process_group(pid, signal)))
}

/// The server's own pid and, where `/proc` tells them, its group and session.
fn is_own_process_group(pid: i64) -> bool {
    let own = i64::from(std::process::id());
    pid == own
        || read_linux_process_identity(own)
            .is_some_and(|identity| pid == identity.pgid || pid == identity.sid)
}

async fn signal_owned_process_group(
    pid: i64,
    signal: AcpPosixSignal,
) -> Result<bool, AcpProcessGroupTerminationError> {
    let failure = |cause: String| AcpProcessGroupTerminationError {
        cause: Some(cause),
        ..AcpProcessGroupTerminationError::new(format!(
            "Failed to signal ACP process group {pid} with {}",
            signal.as_str()
        ))
    };
    if is_own_process_group(pid) {
        return Err(failure("the group is the server's own".to_owned()));
    }
    let process_signal = match signal {
        AcpPosixSignal::Term => ProcessSignal::Term,
        AcpPosixSignal::Kill => ProcessSignal::Kill,
    };
    match signal_process_group(pid, process_signal).await {
        Ok(()) => Ok(true),
        Err(ClaudeProcessError::Signal { reason, .. }) if reason.contains("No such process") => {
            Ok(false)
        }
        Err(error) => Err(failure(error.to_string())),
    }
}

/// What the runtime knows about its agent process when it has to stop it.
pub struct AcpOwnedProcess {
    pub pid: i64,
    /// `ownDetachedProcessGroup`; a child without it is stopped by whoever spawned it.
    pub own_detached_process_group: bool,
    /// `ownDescendantProcessGroups`.
    pub own_descendant_process_groups: bool,
    /// `processGroupPlatform`, as Node names platforms.
    pub process_group_platform: Option<String>,
    /// `processGroupTerminationGrace`.
    pub process_group_termination_grace: Option<Duration>,
    /// The platform this process runs on, as Node names it.
    pub host_platform: String,
    pub linux_cgroup_lease: Option<Arc<dyn AcpLinuxCgroupLease>>,
    pub posix_controller: Option<Arc<dyn AcpPosixProcessTreeController>>,
    /// The ledger the ownership observer fills.
    pub posix_ownership: Arc<Mutex<AcpPosixOwnershipState>>,
    /// `windowsProcessTreeTerminator`; taskkill when absent.
    pub windows_process_tree_terminator: Option<AcpProcessTreeTerminatorFn>,
    pub taskkill: AcpProcessTreeTerminatorFn,
    pub signal_group: AcpProcessGroupSignalFn,
}

impl AcpOwnedProcess {
    async fn terminate_posix_tree(
        &self,
        grace: Duration,
        platform: Option<&str>,
    ) -> Result<(), AcpProcessGroupTerminationError> {
        let platform = platform
            .filter(|platform| *platform != "win32")
            .ok_or_else(|| {
                AcpProcessGroupTerminationError::new(
                    "POSIX ACP descendant ownership requires a supported host platform",
                )
            })?;
        let controller: Arc<dyn AcpPosixProcessTreeController> = match &self.posix_controller {
            Some(controller) => Arc::clone(controller),
            None => Arc::from(make_posix_process_tree_controller(platform)?),
        };
        let mut ownership = self.posix_ownership.lock().await;
        let AcpPosixOwnershipState { ledger, root, .. } = &mut *ownership;
        terminate_posix_owned_process_tree(
            controller.as_ref(),
            self.pid,
            Some(ledger),
            Some(root),
            None,
            Some(grace),
        )
        .await
    }

    async fn signal(
        &self,
        signal: AcpPosixSignal,
    ) -> Result<bool, AcpProcessGroupTerminationError> {
        (self.signal_group)(self.pid, signal).await
    }

    async fn terminate(&self) -> Result<(), AcpProcessGroupTerminationError> {
        if !self.own_detached_process_group {
            return Ok(());
        }
        let Some(platform) = self.process_group_platform.as_deref() else {
            return Err(AcpProcessGroupTerminationError::new(
                "Detached ACP process-group ownership requires a host platform",
            ));
        };
        if platform == "win32" {
            let terminator = self
                .windows_process_tree_terminator
                .as_ref()
                .unwrap_or(&self.taskkill);
            return terminator(self.pid).await;
        }
        let grace = self
            .process_group_termination_grace
            .unwrap_or(DEFAULT_PROCESS_GROUP_TERMINATION_GRACE);
        if let Some(lease) = &self.linux_cgroup_lease {
            if let Some(controller) = &self.posix_controller {
                let ownership = self.posix_ownership.lock().await;
                signal_linux_cgroup_root_term(controller.as_ref(), lease.as_ref(), &ownership.root);
            }
            if !grace.is_zero() {
                tokio::time::sleep(grace).await;
            }
            return terminate_linux_cgroup_lease(lease.as_ref()).await;
        }
        if self.own_descendant_process_groups {
            return self.terminate_posix_tree(grace, Some(platform)).await;
        }
        if !self.signal(AcpPosixSignal::Term).await? {
            return Ok(());
        }
        if !grace.is_zero() {
            tokio::time::sleep(grace).await;
        }
        self.signal(AcpPosixSignal::Kill).await.map(drop)
    }

    async fn force_terminate(&self) -> Result<(), AcpProcessGroupTerminationError> {
        if self.host_platform == "win32" {
            (self.taskkill)(self.pid).await
        } else if let Some(lease) = &self.linux_cgroup_lease {
            terminate_linux_cgroup_lease(lease.as_ref()).await
        } else if self.own_descendant_process_groups {
            self.terminate_posix_tree(Duration::ZERO, Some(&self.host_platform))
                .await
        } else {
            self.signal(AcpPosixSignal::Kill).await.map(drop)
        }
    }
}

/// Runs `work` to its end even when nothing waits for it any more.
fn run_to_completion<F>(work: F) -> AcpTermination
where
    F: Future<Output = Result<(), AcpProcessGroupTerminationError>> + Send + 'static,
{
    let task = tokio::spawn(work);
    async move {
        task.await.unwrap_or_else(|error| {
            Err(AcpProcessGroupTerminationError::new(format!(
                "ACP process termination did not finish: {error}"
            )))
        })
    }
    .boxed()
}

/// `terminateProcessGroup` and the finalizer that goes with it.
pub struct AcpProcessGroupStop {
    process: Arc<AcpOwnedProcess>,
    stop: OnceLock<Shared<AcpTermination>>,
}

impl AcpProcessGroupStop {
    pub fn new(process: AcpOwnedProcess) -> Self {
        Self {
            process: Arc::new(process),
            stop: OnceLock::new(),
        }
    }

    /// The one stop of the owned group; every caller gets its result.
    pub async fn terminate(&self) -> Result<(), AcpProcessGroupTerminationError> {
        let stop = self.stop.get_or_init(|| {
            let process = Arc::clone(&self.process);
            run_to_completion(async move { process.terminate().await }).shared()
        });
        stop.clone().await
    }

    /// For the closing runtime scope: stops an owned group again, at once, even after
    /// [`Self::terminate`]. A failure is only logged.
    pub async fn close(&self) {
        if !self.process.own_detached_process_group {
            return;
        }
        let process = Arc::clone(&self.process);
        let result = run_to_completion(async move { process.force_terminate().await }).await;
        if let Err(error) = result {
            eprintln!(
                "{error} pid={} cause={}",
                self.process.pid,
                error.cause.as_deref().unwrap_or_default()
            );
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::io;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex as StdMutex, PoisonError};

    use pretty_assertions::assert_eq;
    use tokio::sync::Semaphore;
    use tokio::sync::mpsc;

    use super::*;
    use crate::server_acp_session_runtime::process_tree::{
        AcpOwnedPosixProcess, AcpPosixProcessIdentity,
    };

    type Log = Arc<StdMutex<Vec<String>>>;

    fn record(log: &Log, entry: String) {
        log.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(entry);
    }

    fn entries(log: &Log) -> Vec<String> {
        log.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn tree_terminator(log: &Log, name: &'static str) -> AcpProcessTreeTerminatorFn {
        let log = Arc::clone(log);
        Arc::new(move |pid| {
            record(&log, format!("{name} {pid}"));
            Box::pin(async { Ok(()) })
        })
    }

    fn signaler(
        log: &Log,
        answer: Result<bool, AcpProcessGroupTerminationError>,
    ) -> AcpProcessGroupSignalFn {
        let log = Arc::clone(log);
        Arc::new(move |pid, signal| {
            record(&log, format!("group {pid} {}", signal.as_str()));
            let answer = answer.clone();
            Box::pin(async move { answer })
        })
    }

    /// A detached Linux child, pid 100, with nothing else to its name and no grace.
    fn owned(log: &Log) -> AcpOwnedProcess {
        AcpOwnedProcess {
            pid: 100,
            own_detached_process_group: true,
            own_descendant_process_groups: false,
            process_group_platform: Some("linux".to_owned()),
            process_group_termination_grace: Some(Duration::ZERO),
            host_platform: "linux".to_owned(),
            linux_cgroup_lease: None,
            posix_controller: None,
            posix_ownership: Arc::default(),
            windows_process_tree_terminator: None,
            taskkill: tree_terminator(log, "taskkill"),
            signal_group: signaler(log, Ok(true)),
        }
    }

    #[tokio::test]
    async fn leaves_a_child_it_does_not_own_to_its_spawner() {
        let log = Log::default();
        let stop = AcpProcessGroupStop::new(AcpOwnedProcess {
            own_detached_process_group: false,
            ..owned(&log)
        });
        stop.terminate().await.unwrap();
        stop.close().await;
        assert_eq!(entries(&log), Vec::<String>::new());
    }

    #[tokio::test]
    async fn requires_a_platform_for_an_owned_group() {
        let log = Log::default();
        let stop = AcpProcessGroupStop::new(AcpOwnedProcess {
            process_group_platform: None,
            ..owned(&log)
        });
        assert_eq!(
            stop.terminate().await.unwrap_err().detail,
            "Detached ACP process-group ownership requires a host platform"
        );
        assert_eq!(entries(&log), Vec::<String>::new());
    }

    #[tokio::test]
    async fn stops_a_windows_tree_and_forces_it_with_taskkill_on_close() {
        let log = Log::default();
        let stop = AcpProcessGroupStop::new(AcpOwnedProcess {
            process_group_platform: Some("win32".to_owned()),
            host_platform: "win32".to_owned(),
            windows_process_tree_terminator: Some(tree_terminator(&log, "given")),
            ..owned(&log)
        });
        stop.terminate().await.unwrap();
        stop.close().await;
        assert_eq!(entries(&log), ["given 100", "taskkill 100"]);
    }

    #[tokio::test]
    async fn signals_the_group_with_term_then_kill_once_and_kills_again_on_close() {
        let log = Log::default();
        let stop = AcpProcessGroupStop::new(owned(&log));
        let (first, second) = tokio::join!(stop.terminate(), stop.terminate());
        first.unwrap();
        second.unwrap();
        assert_eq!(entries(&log), ["group 100 SIGTERM", "group 100 SIGKILL"]);
        stop.close().await;
        assert_eq!(
            entries(&log),
            [
                "group 100 SIGTERM",
                "group 100 SIGKILL",
                "group 100 SIGKILL"
            ]
        );
    }

    #[tokio::test]
    async fn takes_a_group_that_is_already_gone_as_stopped() {
        let log = Log::default();
        let stop = AcpProcessGroupStop::new(AcpOwnedProcess {
            signal_group: signaler(&log, Ok(false)),
            ..owned(&log)
        });
        stop.terminate().await.unwrap();
        assert_eq!(entries(&log), ["group 100 SIGTERM"]);
    }

    #[tokio::test]
    async fn gives_every_caller_the_same_failure_and_only_logs_it_on_close() {
        let log = Log::default();
        let failure = AcpProcessGroupTerminationError::new("not permitted");
        let stop = AcpProcessGroupStop::new(AcpOwnedProcess {
            signal_group: signaler(&log, Err(failure.clone())),
            ..owned(&log)
        });
        assert_eq!(stop.terminate().await, Err(failure.clone()));
        assert_eq!(stop.terminate().await, Err(failure));
        stop.close().await;
        assert_eq!(entries(&log), ["group 100 SIGTERM", "group 100 SIGKILL"]);
    }

    #[tokio::test]
    async fn finishes_a_stop_whose_caller_went_away() {
        let gate = Arc::new(Semaphore::new(0));
        let (sent, mut received) = mpsc::unbounded_channel();
        let held = Arc::clone(&gate);
        let signal_group: AcpProcessGroupSignalFn = Arc::new(move |_, signal| {
            let held = Arc::clone(&held);
            let sent = sent.clone();
            Box::pin(async move {
                let _ = sent.send(signal);
                if signal == AcpPosixSignal::Term {
                    held.acquire().await.unwrap().forget();
                }
                Ok(true)
            })
        });
        let stop = AcpProcessGroupStop::new(AcpOwnedProcess {
            signal_group,
            ..owned(&Log::default())
        });
        {
            let caller = stop.terminate();
            tokio::pin!(caller);
            assert!(futures::poll!(caller.as_mut()).is_pending());
        }
        assert_eq!(received.recv().await, Some(AcpPosixSignal::Term));
        gate.add_permits(1);
        assert_eq!(received.recv().await, Some(AcpPosixSignal::Kill));
    }

    #[derive(Default)]
    struct Lease {
        log: Log,
        killed: AtomicBool,
    }

    impl AcpLinuxCgroupLease for Lease {
        fn contains(&self, _pid: i64) -> bool {
            true
        }
        fn exists(&self) -> bool {
            !self.killed.load(Ordering::SeqCst)
        }
        fn path(&self) -> &str {
            "/test/t3-acp-root"
        }
        fn relative_path(&self) -> &str {
            "/test/t3-acp-root"
        }
        fn kill(&self) -> io::Result<()> {
            record(&self.log, "cgroup.kill".to_owned());
            self.killed.store(true, Ordering::SeqCst);
            Ok(())
        }
        fn populated(&self) -> io::Result<bool> {
            Ok(false)
        }
        fn remove(&self) -> io::Result<()> {
            Ok(())
        }
    }

    fn identity(pid: i64) -> AcpPosixProcessIdentity {
        AcpPosixProcessIdentity {
            executable: Some("agent".to_owned()),
            pgid: pid,
            pid,
            ppid: 1,
            sid: pid,
            state: None,
            start_time: "1".to_owned(),
        }
    }

    /// One process, pid 100, that any signal ends.
    struct Tree {
        log: Log,
        alive: AtomicBool,
    }

    impl AcpPosixProcessTreeController for Tree {
        fn child_pids_of(&self, _pid: i64) -> Vec<i64> {
            Vec::new()
        }
        fn children_of(&self, _pid: i64) -> Vec<AcpPosixProcessIdentity> {
            Vec::new()
        }
        fn identity(&self, pid: i64) -> Option<AcpPosixProcessIdentity> {
            // The terminator reads its own group and session before it signals anything.
            let server = i64::from(std::process::id());
            (pid == server || (pid == 100 && self.alive.load(Ordering::SeqCst)))
                .then(|| identity(pid))
        }
        fn snapshot(&self) -> Result<Vec<AcpPosixProcessIdentity>, String> {
            Ok(self.identity(100).into_iter().collect())
        }
        fn signal_process(&self, pid: i64, signal: AcpPosixSignal) -> Result<(), String> {
            record(&self.log, format!("process {pid} {}", signal.as_str()));
            self.alive.store(false, Ordering::SeqCst);
            Ok(())
        }
    }

    fn tree(log: &Log) -> Option<Arc<dyn AcpPosixProcessTreeController>> {
        Some(Arc::new(Tree {
            log: Arc::clone(log),
            alive: AtomicBool::new(true),
        }))
    }

    fn captured_root() -> Arc<Mutex<AcpPosixOwnershipState>> {
        let root = AcpOwnedPosixProcess::from_identity(&identity(100), None, String::new());
        let mut state = AcpPosixOwnershipState::default();
        state.root.capture_attempted = true;
        state.root.value = Some(root.clone());
        state.ledger.insert("100:1".to_owned(), root);
        Arc::new(Mutex::new(state))
    }

    #[tokio::test]
    async fn terminates_the_cgroup_after_asking_its_root_to_end() {
        let log = Log::default();
        let lease = Arc::new(Lease {
            log: Arc::clone(&log),
            ..Lease::default()
        });
        let stop = AcpProcessGroupStop::new(AcpOwnedProcess {
            own_descendant_process_groups: true,
            linux_cgroup_lease: Some(lease),
            posix_controller: tree(&log),
            posix_ownership: captured_root(),
            ..owned(&log)
        });
        stop.terminate().await.unwrap();
        assert_eq!(entries(&log), ["process 100 SIGTERM", "cgroup.kill"]);
    }

    #[tokio::test]
    async fn stops_the_recorded_tree_when_descendants_are_owned() {
        let log = Log::default();
        let stop = AcpProcessGroupStop::new(AcpOwnedProcess {
            own_descendant_process_groups: true,
            posix_controller: tree(&log),
            posix_ownership: captured_root(),
            ..owned(&log)
        });
        stop.terminate().await.unwrap();
        let entries = entries(&log);
        assert_eq!(entries[0], "process 100 SIGTERM");
        assert!(entries.iter().all(|entry| !entry.starts_with("group")));
    }

    #[tokio::test]
    async fn refuses_descendant_ownership_where_no_controller_exists() {
        let log = Log::default();
        let stop = AcpProcessGroupStop::new(AcpOwnedProcess {
            own_descendant_process_groups: true,
            process_group_platform: Some("freebsd".to_owned()),
            ..owned(&log)
        });
        assert_eq!(
            stop.terminate().await.unwrap_err().detail,
            "Detached ACP descendant ownership is unsupported on freebsd"
        );
        assert_eq!(entries(&log), Vec::<String>::new());
    }

    #[tokio::test]
    async fn never_signals_its_own_group() {
        let own = i64::from(std::process::id());
        let error = acp_process_group_signaler()(own, AcpPosixSignal::Kill)
            .await
            .unwrap_err();
        assert_eq!(
            error.detail,
            format!("Failed to signal ACP process group {own} with SIGKILL")
        );
    }

    /// `setsid` is part of util-linux; macOS has no such command.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn stops_a_grandchild_in_the_new_session_with_the_agent() {
        use std::process::Stdio;

        use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, BufReader};
        use tokio::process::Command;

        use crate::server_acp_session_runtime::process_tree::make_linux_process_tree_controller;

        for own_descendants in [false, true] {
            // Not a group leader yet, so `setsid` keeps the pid it was spawned with.
            let mut child = Command::new("setsid")
                .args(["sh", "-c", "sleep 600 & echo ready; wait"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            let mut output = BufReader::new(child.stdout.take().unwrap());
            let mut line = String::new();
            output.read_line(&mut line).await.unwrap();
            assert_eq!(line, "ready\n");
            let stop = AcpProcessGroupStop::new(AcpOwnedProcess {
                pid: i64::from(child.id().unwrap()),
                own_descendant_process_groups: own_descendants,
                posix_controller: own_descendants.then(|| {
                    Arc::new(make_linux_process_tree_controller())
                        as Arc<dyn AcpPosixProcessTreeController>
                }),
                process_group_termination_grace: Some(Duration::from_millis(100)),
                signal_group: acp_process_group_signaler(),
                ..owned(&Log::default())
            });
            // Reaped while the stop runs, or the agent would stay behind as a zombie.
            let reaped = tokio::spawn(async move { child.wait().await });
            stop.terminate().await.unwrap();
            // The pipe ends only once the grandchild that holds it is gone too.
            let mut rest = Vec::new();
            output.read_to_end(&mut rest).await.unwrap();
            assert!(rest.is_empty());
            reaped.await.unwrap().unwrap();
        }
    }
}
