//! Keeps this machine from sleeping while an agent works, as the user's setting says
//! (`apps/server/src/background/KeepAwake.ts`).

use std::convert::Infallible;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt as _;
use futures::stream::{self, BoxStream};
use ortres_orchestration::orchestrator::OrchestratorV2;
use ortres_shared::host_process;
use ortres_shared::windows_system::windows_powershell_path;
use rusqlite::Connection;
use tokio::io::AsyncReadExt as _;
use tokio::process::Command;
use tokio::sync::watch;

use super::settings::{Settings, SettingsService};
use crate::orchestrator_runtime::run::RunningThreads;
use crate::owned_tables::OwnedTables;
use crate::watch_directory_replacements::AbortOnDrop;

/// Bridges gaps between back-to-back runs, so a long-idle machine does not sleep mid-queue.
const RELEASE_GRACE: Duration = Duration::from_secs(60);
const FIRST_RETRY: Duration = Duration::from_secs(5);
/// Keeps a host without an inhibitor (e.g. no logind) from retrying and warning constantly.
const LAST_RETRY: Duration = Duration::from_secs(10 * 60);

// ES_CONTINUOUS | ES_SYSTEM_REQUIRED, held by the calling thread until the script ends.
const WINDOWS_HOLD_SCRIPT: &str = r#"$t = Add-Type -Name Power -Namespace T3 -PassThru -MemberDefinition '[DllImport("kernel32.dll")] public static extern uint SetThreadExecutionState(uint f);'; [void]$t::SetThreadExecutionState([uint32]2147483649); [Console]::Out.WriteLine()"#;

/// Writes a line to stdout once it holds, holds until it exits, and exits by itself if this
/// server dies.
#[derive(Debug, PartialEq, Eq)]
struct Inhibitor {
    command: String,
    args: Vec<String>,
    /// It ends when its stdin does.
    reads_stdin: bool,
}

fn inhibitor(platform: &str, pid: u32, is_wsl: bool, powershell: &str) -> Option<Inhibitor> {
    let of = |command: &str, args: &[&str], reads_stdin: bool| Inhibitor {
        command: command.to_owned(),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        reads_stdin,
    };
    let in_powershell = |command: &str, wait: &str, reads_stdin: bool| {
        let script = format!("{WINDOWS_HOLD_SCRIPT}; {wait}");
        let args = ["-NoProfile", "-NonInteractive", "-Command", &script];
        of(command, &args, reads_stdin)
    };
    // logind inside the WSL VM cannot block Windows sleep, and Windows cannot wait on a Linux pid.
    if is_wsl {
        let wait = "[void][Console]::In.ReadToEnd()";
        return Some(in_powershell("powershell.exe", wait, true));
    }
    let pid = pid.to_string();
    match platform {
        "darwin" => {
            let script = r#"echo && exec caffeinate -i -w "$0""#;
            Some(of("sh", &["-c", script, &pid], false))
        }
        "linux" => {
            let args = [
                "-c",
                // systemd 257+ lets polkit ask for a password unless told not to. Older versions
                // never ask and exit on the unknown option.
                r#"case "$(systemd-inhibit --help 2>/dev/null)" in *--no-ask-password*) set -- --no-ask-password "$@" ;; esac; exec systemd-inhibit "$@""#,
                "sh",
                "--what=sleep",
                "--who=Ortres",
                "--why=Agents are working",
                "--mode=block",
                // systemd-inhibit starts this only after logind grants the lock.
                "sh",
                "-c",
                r#"echo && exec tail --pid="$0" -f /dev/null"#,
                &pid,
            ];
            Some(of("sh", &args, false))
        }
        "win32" => {
            let wait = format!("Wait-Process -Id {pid}");
            Some(in_powershell(powershell, &wait, false))
        }
        _ => None,
    }
}

impl Inhibitor {
    fn of_this_machine() -> Option<Self> {
        let platform = host_process::platform();
        // Services started by systemd lack the variables of WSL; the kernel release does not.
        let release = std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
        let is_wsl = platform == "linux" && release.to_lowercase().contains("microsoft");
        let powershell = windows_powershell_path(&|name| std::env::var(name).ok());
        inhibitor(platform, std::process::id(), is_wsl, &powershell)
    }

    /// Returns why it no longer holds. Dropping the future ends the program.
    async fn hold(&self) -> std::io::Result<Infallible> {
        let mut command = Command::new(&self.command);
        command
            .args(&self.args)
            .stdin(if self.reads_stdin {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        // CREATE_NO_WINDOW
        #[cfg(windows)]
        command.creation_flags(0x0800_0000);
        let mut child = command.spawn()?;
        let pid = child.id();
        let _stdin = child.stdin.take();
        let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
        let telling = async {
            let Some(mut stdout) = stdout else { return };
            let mut line = [0; 1];
            if stdout.read(&mut line).await.is_ok_and(|read| read > 0) {
                tracing::info!(pid, "keep-awake holding sleep inhibitor");
            }
        };
        let complaint = async {
            let mut text = String::new();
            if let Some(mut stderr) = stderr {
                let _ = stderr.read_to_string(&mut text).await;
            }
            text
        };
        let ((), complaint, status) = tokio::join!(telling, complaint, child.wait());
        let complaint = complaint.trim();
        let status = status?;
        if is_polkit_denial(complaint) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("sleep inhibitor denied: {complaint}"),
            ));
        }
        Err(std::io::Error::other(format!(
            "sleep inhibitor ended with {status}: {complaint}"
        )))
    }

    async fn keep_holding(&self) {
        keep_holding_with(|| self.hold()).await;
    }
}

/// systemd-inhibit prints these when polkit refuses the lock; every other failure is worth a retry.
fn is_polkit_denial(complaint: &str) -> bool {
    complaint.lines().any(|line| {
        let line = line.trim_start();
        line.starts_with("Failed to inhibit: Access denied")
            || line.starts_with("Failed to inhibit: Interactive authentication required")
    })
}

async fn keep_holding_with<F, Fut>(mut hold: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = std::io::Result<Infallible>>,
{
    let mut wait = FIRST_RETRY;
    loop {
        let Err(error) = hold().await;
        if error.kind() == std::io::ErrorKind::PermissionDenied {
            // Not worth retrying this work period: a polkit refusal would ask a password every
            // time. The next stretch of work checks once more for a new polkit rule or login.
            tracing::warn!(
                %error,
                "keep-awake is on, but this system does not let Ortres block sleep without a password, so it can sleep while agents work. Add a polkit rule that allows org.freedesktop.login1.inhibit-block-sleep for this user, or turn off Keep awake while agents work. Ortres checks again the next time agents start working."
            );
            return;
        }
        tracing::warn!(%error, "keep-awake sleep inhibitor stopped");
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(LAST_RETRY);
    }
}

/// Runs `hold` while `wanted` is true and for [`RELEASE_GRACE`] after it turns false; a true
/// inside the grace keeps the same hold. Returns when nobody can want it any more.
async fn hold_while_wanted<H: Future<Output = ()>>(
    mut wanted: watch::Receiver<bool>,
    hold: impl Fn() -> H,
) {
    while wanted.wait_for(|wanted| *wanted).await.is_ok() {
        let released = async {
            while wanted.wait_for(|wanted| !*wanted).await.is_ok() {
                let again = wanted.wait_for(|wanted| *wanted);
                match tokio::time::timeout(RELEASE_GRACE, again).await {
                    Ok(Ok(_)) => {}
                    Ok(Err(_)) => return false,
                    Err(_) => return true,
                }
            }
            false
        };
        let is_released = tokio::select! {
            is_released = released => is_released,
            () = async {
                hold().await;
                std::future::pending().await
            } => false,
        };
        if !is_released {
            return;
        }
        tracing::info!("keep-awake released sleep inhibitor");
    }
}

fn has_active_run(connection: &Connection) -> rusqlite::Result<bool> {
    connection.query_row(
        "SELECT EXISTS (
           SELECT 1 FROM orchestration_v2_projection_runs
           WHERE status IN ('preparing', 'starting', 'running')
         )",
        [],
        |row| row.get(0),
    )
}

async fn is_busy(tables: &OwnedTables) -> Option<bool> {
    let reader = tables.reader().await?;
    let busy = reader.read(has_active_run).await;
    busy.inspect_err(|error| tracing::warn!(%error, "keep-awake could not read active runs"))
        .ok()
}

fn is_on(settings: &watch::Receiver<Option<Settings>>) -> bool {
    let settings = settings.borrow();
    let settings = settings.as_deref();
    settings.is_none_or(|settings| settings["keepAwakeWhileAgentsWork"] != false)
}

/// Says after each change of a run and of the settings whether to hold.
async fn follow(
    mut settings: watch::Receiver<Option<Settings>>,
    mut runs: BoxStream<'static, ()>,
    tables: Arc<OwnedTables>,
    wanted: watch::Sender<bool>,
) {
    loop {
        settings.mark_unchanged();
        let busy = if is_on(&settings) {
            is_busy(&tables).await
        } else {
            Some(false)
        };
        if let Some(busy) = busy {
            wanted.send_if_modified(|wanted| std::mem::replace(wanted, busy) != busy);
        }
        tokio::select! {
            changed = settings.changed() => {
                if changed.is_err() {
                    return;
                }
            }
            Some(()) = runs.next() => {}
            () = tokio::time::sleep(FIRST_RETRY), if busy.is_none() => {}
        }
    }
}

/// Something at once, and then after each change of a run. A stream that ends is opened again.
fn run_changes(orchestrator: Arc<OrchestratorV2>) -> BoxStream<'static, ()> {
    let openings = stream::iter(0_u32..).then(|opened| async move {
        if opened > 0 {
            tokio::time::sleep(FIRST_RETRY).await;
        }
    });
    let changes = openings.flat_map(move |()| {
        let events = orchestrator.stream_domain_events();
        let runs = events.filter_map(|event| {
            let is_run = event.is_ok_and(|event| {
                matches!(event["type"].as_str(), Some("run.created" | "run.updated"))
            });
            std::future::ready(is_run.then_some(()))
        });
        stream::iter([()]).chain(runs)
    });
    changes.boxed()
}

/// Follows the threads for as long as what it returns lives. `None` where nothing can hold.
pub fn start(
    threads: &RunningThreads,
    settings: &SettingsService,
    tables: &Arc<OwnedTables>,
) -> Option<AbortOnDrop> {
    let inhibitor = Inhibitor::of_this_machine()?;
    let runs = run_changes(Arc::clone(&threads.runtime.orchestrator));
    let (wanted, wants) = watch::channel(false);
    let following = follow(settings.changes(), runs, Arc::clone(tables), wanted);
    Some(AbortOnDrop(tokio::spawn(async move {
        tokio::join!(
            following,
            hold_while_wanted(wants, || inhibitor.keep_holding())
        );
    })))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "work_keep_awake_tests.rs"]
mod tests;
