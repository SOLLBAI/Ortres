//! How ortresd stops: what asks it to, how Node goes, and a limit on what is left.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use tokio::process::Child;
use tokio::runtime::Runtime;

/// As long as the desktop app gives Node (`DEFAULT_BACKEND_TERMINATE_GRACE`).
pub const NODE_GRACE: Duration = Duration::from_secs(5);
/// For blocking work still running when everything else has ended.
pub const RUNTIME_GRACE: Duration = Duration::from_secs(2);

/// What a shell reports for a program that Ctrl-C ended.
pub const STOPPED_CODE: i32 = 130;

/// Windows ends a process about 5 s after its console closed or its user logged off, with a code
/// that a parent takes for a crash. ortresd ends itself before that.
#[cfg(any(windows, test))]
const CLOSING_LIMIT: Duration = Duration::from_secs(4);
/// Of it, for the server log.
const LAST_LINES: Duration = Duration::from_millis(250);

/// When ortresd has to be gone, once Windows gave it a limit.
static CLOSING: OnceLock<Instant> = OnceLock::new();

pub fn is_closing() -> bool {
    CLOSING.get().is_some()
}

/// How long a step of the shutdown may take: `limit`, or while Windows closes ortresd no more than
/// what leaves `for_the_rest` to the steps after it.
pub fn within(limit: Duration, for_the_rest: Duration) -> Duration {
    let left = CLOSING
        .get()
        .map(|end| end.saturating_duration_since(Instant::now()));
    shortened(limit, left, for_the_rest)
}

fn shortened(limit: Duration, left: Option<Duration>, for_the_rest: Duration) -> Duration {
    left.map_or(limit, |left| limit.min(left.saturating_sub(for_the_rest)))
}

/// On a thread of its own, as a shutdown that hangs must not keep it from running. The code is that
/// of a stop: `t3` counts any other as a crash of ortresd and gives it up after two.
#[cfg(any(windows, test))]
fn begin_closing() {
    if CLOSING.set(Instant::now() + CLOSING_LIMIT).is_err() {
        return;
    }
    tracing::info!("the console was closed or the user logs off, so ortresd stops");
    let _ = std::thread::Builder::new()
        .name("ortres-closing".to_owned())
        .spawn(|| {
            std::thread::sleep(CLOSING_LIMIT - LAST_LINES);
            crate::without_node::server_log::flush(LAST_LINES);
            std::process::exit(0);
        });
}

/// Ctrl-C, on Unix the SIGTERM of a service manager or the desktop app, and on Windows the end of
/// the console or of the session. A request that comes before `next` is asked is kept, so this is
/// made before anything that must not be left behind.
pub struct StopRequests {
    #[cfg(unix)]
    interrupt: tokio::signal::unix::Signal,
    #[cfg(unix)]
    terminate: tokio::signal::unix::Signal,
    #[cfg(windows)]
    interrupt: tokio::signal::windows::CtrlC,
    #[cfg(windows)]
    closing: Closing,
}

/// Windows waits for the process after one of these, but not for long.
#[cfg(windows)]
struct Closing {
    console: tokio::signal::windows::CtrlClose,
    logoff: tokio::signal::windows::CtrlLogoff,
    shutdown: tokio::signal::windows::CtrlShutdown,
}

#[cfg(windows)]
impl Closing {
    fn new() -> std::io::Result<Self> {
        Ok(Self {
            console: tokio::signal::windows::ctrl_close()?,
            logoff: tokio::signal::windows::ctrl_logoff()?,
            shutdown: tokio::signal::windows::ctrl_shutdown()?,
        })
    }

    async fn begun(&mut self) {
        tokio::select! {
            _ = self.console.recv() => {}
            _ = self.logoff.recv() => {}
            _ = self.shutdown.recv() => {}
        }
        begin_closing();
    }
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
        // Also while a shutdown that Ctrl-C began does not ask for the next request.
        let mut watched = Closing::new()?;
        tokio::spawn(async move { watched.begun().await });
        Ok(Self {
            interrupt: tokio::signal::windows::ctrl_c()?,
            closing: Closing::new()?,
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
        tokio::select! {
            _ = self.interrupt.recv() => {}
            () = self.closing.begun() => {}
        }
    }

    /// For the rest of the shutdown: whoever asks again does not want to wait for it. `last` is
    /// what must happen even then, and has to be quick.
    pub fn exit_when_asked_again(mut self, last: impl Future<Output = ()> + Send + 'static) {
        tokio::spawn(async move {
            self.next().await;
            last.await;
            // Windows leaves time for the steps under way, and `begin_closing` ends the process.
            if !is_closing() {
                std::process::exit(STOPPED_CODE);
            }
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
    runtime.shutdown_timeout(within(grace, LAST_LINES));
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

    #[test]
    fn a_step_leaves_time_for_the_next_ones() {
        let seconds = Duration::from_secs;
        assert_eq!(shortened(seconds(5), None, seconds(1)), seconds(5));
        assert_eq!(
            shortened(seconds(5), Some(seconds(4)), seconds(1)),
            seconds(3)
        );
        assert_eq!(
            shortened(seconds(2), Some(seconds(4)), seconds(1)),
            seconds(2)
        );
        assert_eq!(
            shortened(seconds(5), Some(seconds(1)), seconds(2)),
            Duration::ZERO
        );
    }

    /// In a process of its own, which this ends.
    #[test]
    fn a_hanging_shutdown_ends_as_a_stop_before_windows_ends_it() {
        const CLOSES: &str = "ORTRES_TEST_CLOSES";
        if std::env::var_os(CLOSES).is_some() {
            assert_eq!(
                within(Duration::from_secs(5), Duration::ZERO),
                Duration::from_secs(5)
            );
            begin_closing();
            assert!(is_closing());
            assert!(within(Duration::from_secs(60), Duration::ZERO) <= CLOSING_LIMIT);
            loop {
                std::thread::park();
            }
        }
        let name = "shutdown::tests::a_hanging_shutdown_ends_as_a_stop_before_windows_ends_it";
        let started = Instant::now();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture"])
            .env(CLOSES, "1")
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(0));
        assert!(started.elapsed() >= CLOSING_LIMIT - LAST_LINES);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn listens_for_the_end_of_the_console_without_taking_itself_for_closed() {
        let mut requests = StopRequests::new().unwrap();
        let asked = tokio::time::timeout(Duration::from_millis(20), requests.next()).await;
        assert!(asked.is_err());
        assert!(!is_closing());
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
