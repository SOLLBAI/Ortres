//! Port of apps/server/src/launcherWatch.ts: ends the server once the desktop app that started it is gone. An app
//! that crashed or was killed cannot stop it, and it would keep the home from the next start.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Notify;

use super::server_log;
use crate::watch_directory_replacements::AbortOnDrop;

const POLL_INTERVAL: Duration = Duration::from_secs(2);
/// What the desktop app leaves a server between SIGTERM and SIGKILL; an app that is gone does neither.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);
const LAST_LINES: Duration = Duration::from_millis(250);

/// The process that started this one.
#[derive(Clone, Copy)]
pub struct Launcher(Option<u32>);

impl Launcher {
    /// Asked first of all, so that a launcher lost while the server still reads its options counts.
    pub fn of_this_process() -> Self {
        Self(parent_id())
    }

    /// Any other parent means it is gone: a subreaper may adopt the server instead of init.
    async fn lost(self, parent: impl Fn() -> Option<u32>) {
        let Some(launcher) = self.0.filter(|pid| *pid > 1) else {
            return std::future::pending().await;
        };
        while parent() == Some(launcher) {
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }
}

#[cfg(unix)]
#[allow(clippy::unnecessary_wraps)]
fn parent_id() -> Option<u32> {
    Some(std::os::unix::process::parent_id())
}

/// Windows keeps naming a parent that has ended. There the next start of the app stops the server.
#[cfg(not(unix))]
fn parent_id() -> Option<u32> {
    None
}

/// Asks for a `stop` like that of SIGTERM, and ends the process if that takes too long.
pub fn stop_with(launcher: Launcher, stop: Arc<Notify>) -> AbortOnDrop {
    AbortOnDrop(tokio::spawn(async move {
        launcher.lost(parent_id).await;
        tracing::warn!("the desktop app is gone, so ortresd stops");
        // On a thread of its own, as a shutdown that hangs must not keep it from running.
        let _ = std::thread::Builder::new()
            .name("ortres-launcher-lost".to_owned())
            .spawn(|| {
                std::thread::sleep(SHUTDOWN_GRACE);
                tracing::warn!("the shutdown without the desktop app took too long");
                server_log::flush(LAST_LINES);
                std::process::exit(1);
            });
        stop.notify_one();
    }))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    const LAUNCHER: u32 = 4100;
    const SUBREAPER: u32 = 1800;
    const HOUR: Duration = Duration::from_secs(3600);

    #[tokio::test(start_paused = true)]
    async fn notices_a_launcher_that_was_already_gone() {
        let lost = Launcher(Some(LAUNCHER)).lost(|| Some(SUBREAPER));
        tokio::time::timeout(Duration::ZERO, lost).await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn notices_a_launcher_that_goes_later() {
        let parent = AtomicU32::new(LAUNCHER);
        let lost = Launcher(Some(LAUNCHER)).lost(|| Some(parent.load(Ordering::Relaxed)));
        tokio::pin!(lost);
        assert!(tokio::time::timeout(HOUR, &mut lost).await.is_err());
        parent.store(1, Ordering::Relaxed);
        tokio::time::timeout(POLL_INTERVAL, lost).await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn does_not_watch_init_or_an_unknown_parent() {
        for launcher in [Some(1), Some(0), None] {
            let lost = Launcher(launcher).lost(|| Some(SUBREAPER));
            assert!(tokio::time::timeout(HOUR, lost).await.is_err());
        }
    }

    /// In processes of their own: a shell for the desktop app, and this test again for the server.
    #[cfg(unix)]
    #[test]
    fn a_server_ends_with_the_app_that_started_it() {
        use std::io::{BufRead as _, BufReader};
        const SERVES: &str = "ORTRES_TEST_LAUNCHED";
        if std::env::var_os(SERVES).is_some() {
            let launcher = Launcher::of_this_process();
            crate::runtime().unwrap().block_on(async {
                let stop = Arc::new(Notify::new());
                let _watch = stop_with(launcher, Arc::clone(&stop));
                println!("\nserving {}", std::process::id());
                stop.notified().await;
                println!("\nstopping");
                // A shutdown that hangs.
                std::future::pending::<()>().await;
            });
        }
        let name =
            "without_node::launcher_watch::tests::a_server_ends_with_the_app_that_started_it";
        let mut app = std::process::Command::new("sh")
            .args(["-c", "\"$0\" --exact \"$1\" --nocapture & wait"])
            .arg(std::env::current_exe().unwrap())
            .arg(name)
            .env(SERVES, "1")
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(app.stdout.take().unwrap()).lines();
        let mut next = |start: &str| {
            lines
                .by_ref()
                .map(Result::unwrap)
                .find(|line| line.starts_with(start))
        };
        next("serving ").unwrap();
        app.kill().unwrap();
        app.wait().unwrap();
        let killed = std::time::Instant::now();
        next("stopping").unwrap();
        // The pipe closes once the server has ended.
        assert_eq!(next("never"), None);
        assert!(killed.elapsed() >= SHUTDOWN_GRACE);
    }
}
