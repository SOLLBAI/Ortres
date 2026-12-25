//! How ortresd stops: what asks it to, how Node goes, and a limit on what is left.

use std::time::Duration;

use tokio::process::Child;
use tokio::runtime::Runtime;

/// As long as the desktop app gives Node (`DEFAULT_BACKEND_TERMINATE_GRACE`).
pub const NODE_GRACE: Duration = Duration::from_secs(5);
/// For blocking work still running when everything else has ended.
pub const RUNTIME_GRACE: Duration = Duration::from_secs(2);

/// What a shell reports for a program that Ctrl-C ended.
pub const STOPPED_CODE: i32 = 130;

/// Ctrl-C, and on Unix the SIGTERM of a service manager or the desktop app. A request that comes
/// before `next` is asked is kept, so this is made before anything that must not be left behind.
pub struct StopRequests {
    #[cfg(unix)]
    interrupt: tokio::signal::unix::Signal,
    #[cfg(unix)]
    terminate: tokio::signal::unix::Signal,
    #[cfg(windows)]
    interrupt: tokio::signal::windows::CtrlC,
}

impl StopRequests {
    #[cfg(unix)]
    pub fn new() -> std::io::Result<Self> {
        use tokio::signal::unix::{SignalKind, signal};
        Ok(Self {
            interrupt: signal(SignalKind::interrupt())?,
            terminate: signal(SignalKind::terminate())?,
        })
    }

    #[cfg(windows)]
    pub fn new() -> std::io::Result<Self> {
        Ok(Self {
            interrupt: tokio::signal::windows::ctrl_c()?,
        })
    }

    #[cfg(unix)]
    pub async fn next(&mut self) {
        tokio::select! {
            _ = self.interrupt.recv() => {}
            _ = self.terminate.recv() => {}
        }
    }

    #[cfg(windows)]
    pub async fn next(&mut self) {
        self.interrupt.recv().await;
    }

    /// For the rest of the shutdown: whoever asks again does not want to wait for it. `last` is
    /// what must happen even then, and has to be quick.
    pub fn exit_when_asked_again(mut self, last: impl Future<Output = ()> + Send + 'static) {
        tokio::spawn(async move {
            self.next().await;
            last.await;
            std::process::exit(STOPPED_CODE);
        });
    }
}

/// SIGTERM, so Node ends the agents it started, then SIGKILL after `grace` or once `asked_again`
/// is done, which this returns. Windows has only the latter signal.
pub async fn stop_node(
    node: &mut Child,
    grace: Duration,
    asked_again: impl Future<Output = ()>,
) -> bool {
    #[cfg(unix)]
    let mut hurried = false;
    #[cfg(windows)]
    let (hurried, _) = (false, (grace, asked_again));
    #[cfg(unix)]
    {
        let pid = node.id().and_then(|pid| i32::try_from(pid).ok());
        if let Some(pid) = pid.and_then(rustix::process::Pid::from_raw)
            && rustix::process::kill_process(pid, rustix::process::Signal::TERM).is_ok()
        {
            tokio::select! {
                _ = node.wait() => return false,
                () = tokio::time::sleep(grace) => {}
                () = asked_again => hurried = true,
            }
        }
    }
    let _ = node.kill().await;
    hurried
}

/// Dropping a runtime waits for its blocking work without a limit; this does not.
pub fn run_to_end<T>(runtime: Runtime, serving: impl Future<Output = T>, grace: Duration) -> T {
    let result = runtime.block_on(serving);
    runtime.shutdown_timeout(grace);
    result
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn blocking_work_does_not_hold_up_the_end() {
        let runtime = crate::runtime().unwrap();
        let (release, waits) = std::sync::mpsc::channel::<()>();
        let (started, starts) = tokio::sync::oneshot::channel();
        let serving = async {
            tokio::task::spawn_blocking(move || {
                started.send(()).unwrap();
                let _ = waits.recv();
            });
            starts.await.unwrap();
            7
        };
        assert_eq!(run_to_end(runtime, serving, Duration::from_millis(10)), 7);
        drop(release);
    }

    #[tokio::test]
    async fn stops_a_node_that_does_not_go_by_itself() {
        let mut command = if cfg!(windows) {
            let mut command = tokio::process::Command::new("ping");
            command.args(["-n", "60", "127.0.0.1"]);
            command
        } else {
            let mut command = tokio::process::Command::new("/bin/sh");
            command.args(["-c", "trap '' TERM; while :; do sleep 1; done"]);
            command
        };
        command.stdout(std::process::Stdio::null());
        let mut node = command.kill_on_drop(true).spawn().unwrap();
        let asked_again = std::future::pending();
        stop_node(&mut node, Duration::from_millis(50), asked_again).await;
        assert!(!node.wait().await.unwrap().success());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn lets_node_end_itself() {
        use tokio::io::AsyncReadExt;
        let script = "trap 'exit 7' TERM; echo ready; while :; do sleep 0.1; done";
        let mut node = tokio::process::Command::new("/bin/sh")
            .args(["-c", script])
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut ready = [0; 6];
        let stdout = node.stdout.as_mut().unwrap();
        stdout.read_exact(&mut ready).await.unwrap();
        let asked_again = std::future::pending();
        assert!(!stop_node(&mut node, Duration::from_secs(60), asked_again).await);
        assert_eq!(node.wait().await.unwrap().code(), Some(7));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn asking_again_ends_the_wait_for_node() {
        let mut node = tokio::process::Command::new("/bin/sh")
            .args(["-c", "trap '' TERM; while :; do sleep 1; done"])
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let asked_again = std::future::ready(());
        assert!(stop_node(&mut node, Duration::from_secs(3600), asked_again).await);
        assert!(!node.wait().await.unwrap().success());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn keeps_a_sigterm_that_came_before_it_was_asked() {
        let mut requests = StopRequests::new().unwrap();
        let this = rustix::process::getpid();
        rustix::process::kill_process(this, rustix::process::Signal::TERM).unwrap();
        requests.next().await;
    }
}
