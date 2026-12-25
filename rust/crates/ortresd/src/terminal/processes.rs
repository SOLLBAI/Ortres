//! What runs inside each terminal (`terminal/Manager.ts`'s process table and inspector).

use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};
use tokio::io::AsyncReadExt;

use crate::terminal_process::{
    InspectResult, ProcessTable, derive_subprocess_inspect_result, parse_posix_process_table,
    parse_proc_stat_foreground_process_group, process_table_from_processes,
};

const FOREGROUND_QUERY_TIMEOUT: Duration = Duration::from_secs(1);
const POSIX_TABLE_MAX_BYTES: u64 = 524_288;
const WINDOWS_TABLE_MAX_BYTES: u64 = 262_144;

pub trait Inspector: Send + Sync {
    fn inspect<'a>(
        &'a self,
        terminal_pid: u32,
        shell: Option<&'a str>,
    ) -> BoxFuture<'a, Result<InspectResult, String>>;
}

/// One look at the processes, from which every terminal of a poll is answered.
pub struct Inspection {
    pub inspector: Result<Arc<dyn Inspector>, String>,
    /// Whether the preferred source answered; the poll backs off when it did not.
    pub snapshot_succeeded: bool,
    /// How long the `ps` or PowerShell query took, so that a slow one is asked less often.
    pub query_elapsed_ms: u64,
}

pub trait InspectorSource: Send + Sync {
    /// `timeout` bounds the `ps` or PowerShell query only.
    fn acquire(&self, timeout: Duration) -> BoxFuture<'_, Inspection>;
}

/// The foreground process group of a shell's terminal.
pub type Foreground = Arc<dyn Fn(u32) -> Option<u64> + Send + Sync>;

pub type TableSource =
    Arc<dyn Fn() -> BoxFuture<'static, Result<ProcessTable, String>> + Send + Sync>;

/// This process's own look at the process table, as the resource monitor takes it for Node.
fn native_table() -> TableSource {
    Arc::new(|| {
        Box::pin(async {
            let listed = tokio::task::spawn_blocking(|| {
                let mut system = System::new();
                let nothing = ProcessRefreshKind::nothing();
                system.refresh_processes_specifics(ProcessesToUpdate::All, true, nothing);
                let processes: Vec<(u64, u64, String)> = (system.processes().values())
                    // Linux lists each thread as a process of its own.
                    .filter(|process| process.thread_kind().is_none())
                    .map(|process| {
                        let parent = process.parent().map_or(0, |pid| u64::from(pid.as_u32()));
                        let name = process.name().to_string_lossy().into_owned();
                        (u64::from(process.pid().as_u32()), parent, name)
                    })
                    .collect();
                processes
            });
            let processes = listed.await.map_err(|error| error.to_string())?;
            if processes.is_empty() {
                return Err("No process could be listed.".to_owned());
            }
            Ok(process_table_from_processes(&processes))
        })
    })
}

/// The output of `command`, or nothing when it failed, took too long or said too much: a partial
/// table would mark busy terminals as idle.
async fn output(
    command: &str,
    args: &[&str],
    timeout: Duration,
    max_bytes: u64,
) -> Result<String, String> {
    let mut command_line = tokio::process::Command::new(command);
    command_line
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    command_line.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    let run = async {
        let mut child = command_line.spawn().map_err(|error| error.to_string())?;
        let mut bytes = Vec::new();
        let stdout = child.stdout.take().ok_or("stdout is not piped")?;
        (stdout.take(max_bytes + 1).read_to_end(&mut bytes).await)
            .map_err(|error| error.to_string())?;
        if bytes.len() as u64 > max_bytes {
            return Err("output truncated".to_owned());
        }
        let status = child.wait().await.map_err(|error| error.to_string())?;
        if !status.success() {
            return Err(format!("exit code {}", status.code().unwrap_or(-1)));
        }
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    };
    (tokio::time::timeout(timeout, run).await).unwrap_or_else(|_| Err("timed out".to_owned()))
}

const WINDOWS_TABLE_SCRIPT: &str = "[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false); Get-CimInstance Win32_Process -ErrorAction Stop | ForEach-Object { Write-Output \"$($_.ProcessId)|$($_.ParentProcessId)|$($_.Name)\" }";

fn parse_windows_table(stdout: &str) -> ProcessTable {
    let processes: Vec<(u64, u64, String)> = (stdout.lines())
        .filter_map(|line| {
            let mut fields = line.trim().split('|');
            let pid: u64 = fields.next()?.parse().ok().filter(|pid| *pid > 0)?;
            let parent = fields.next()?.parse().ok()?;
            Some((pid, parent, fields.next().unwrap_or_default().to_owned()))
        })
        .collect();
    process_table_from_processes(&processes)
}

/// The host's processes: the native table, with `ps` or PowerShell when it fails.
pub struct SystemProcesses {
    platform: String,
    table: TableSource,
    foreground: Option<Foreground>,
    ps: &'static str,
    powershell: String,
}

impl SystemProcesses {
    /// `powershell` is the path of Windows PowerShell, which only Windows uses.
    pub fn new(platform: &str, powershell: String) -> Self {
        // A bare name would be looked up along a long PATH at every poll.
        let ps = (["/bin/ps", "/usr/bin/ps"].into_iter())
            .find(|path| std::path::Path::new(path).exists());
        Self {
            platform: platform.to_owned(),
            table: native_table(),
            foreground: None,
            ps: ps.unwrap_or("ps"),
            powershell,
        }
    }

    /// Another preferred source than the native table.
    #[cfg(test)]
    pub fn with_table(mut self, table: TableSource) -> Self {
        self.table = table;
        self
    }

    /// Another way to read the foreground group than the operating system's.
    #[cfg(test)]
    pub fn with_foreground(mut self, foreground: Foreground) -> Self {
        self.foreground = Some(foreground);
        self
    }

    async fn fallback(&self, timeout: Duration) -> Result<ProcessTable, String> {
        if self.platform == "win32" {
            let args = [
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                WINDOWS_TABLE_SCRIPT,
            ];
            let stdout = output(&self.powershell, &args, timeout, WINDOWS_TABLE_MAX_BYTES).await;
            return stdout
                .map(|stdout| parse_windows_table(&stdout))
                .map_err(|why| {
                    format!("Failed to inspect terminal subprocesses with powershell ({why})")
                });
        }
        let args = ["-eo", "pid=,ppid=,comm="];
        let stdout = output(self.ps, &args, timeout, POSIX_TABLE_MAX_BYTES).await;
        stdout
            .map(|stdout| parse_posix_process_table(&stdout))
            .map_err(|why| format!("Failed to inspect terminal subprocesses with ps ({why})"))
    }
}

struct TableInspector {
    table: ProcessTable,
    platform: String,
    foreground: Option<Foreground>,
    ps: &'static str,
}

impl TableInspector {
    async fn foreground_group(&self, pid: u32) -> Option<u64> {
        if let Some(foreground) = &self.foreground {
            return foreground(pid);
        }
        if self.platform == "linux" {
            let stat = tokio::fs::read_to_string(format!("/proc/{pid}/stat"))
                .await
                .ok()?;
            let group = parse_proc_stat_foreground_process_group(&stat)?;
            return u64::try_from(group).ok();
        }
        let pid = pid.to_string();
        let args = ["-o", "tpgid=", "-p", &pid];
        let stdout = output(self.ps, &args, FOREGROUND_QUERY_TIMEOUT, 1024)
            .await
            .ok()?;
        stdout.trim().parse().ok().filter(|group| *group > 0)
    }
}

impl Inspector for TableInspector {
    fn inspect<'a>(
        &'a self,
        terminal_pid: u32,
        shell: Option<&'a str>,
    ) -> BoxFuture<'a, Result<InspectResult, String>> {
        Box::pin(async move {
            let windows = self.platform == "win32";
            let pid = u64::from(terminal_pid);
            let derive =
                |group| derive_subprocess_inspect_result(&self.table, pid, shell, windows, group);
            let result = derive(None);
            let has_children = (self.table.children_by_parent.get(&pid))
                .is_some_and(|children| !children.is_empty());
            // Only shell-named childless children are ambiguous; the foreground group is read
            // for those alone.
            if result.has_running_subprocess || windows || !has_children {
                return Ok(result);
            }
            Ok(derive(Some(self.foreground_group(terminal_pid).await)))
        })
    }
}

impl InspectorSource for SystemProcesses {
    fn acquire(&self, timeout: Duration) -> BoxFuture<'_, Inspection> {
        Box::pin(async move {
            let (table, snapshot_succeeded, query_elapsed_ms) = match (self.table)().await {
                Ok(table) => (Ok(table), true, 0),
                Err(_) => {
                    let started = Instant::now();
                    let table = self.fallback(timeout).await;
                    let elapsed = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                    (table, false, elapsed)
                }
            };
            let inspector = table.map(|table| {
                Arc::new(TableInspector {
                    table,
                    platform: self.platform.clone(),
                    foreground: self.foreground.clone(),
                    ps: self.ps,
                }) as Arc<dyn Inspector>
            });
            Inspection {
                inspector,
                snapshot_succeeded,
                query_elapsed_ms,
            }
        })
    }
}
