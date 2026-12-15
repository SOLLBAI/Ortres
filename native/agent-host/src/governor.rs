//! Shell governor (#491 candidate 1): a global semaphore bounds concurrent
//! shell commands, and every command tree runs under a memory cap with
//! reliable tree kill.
//!
//! * Windows: a Job Object with `JOB_OBJECT_LIMIT_JOB_MEMORY` and
//!   `KILL_ON_JOB_CLOSE`; timeout / cancel calls `TerminateJobObject`.
//! * Unix: the child gets its own process group; timeout / cancel sends
//!   `SIGKILL` to the group. On Linux the governor also polls the tree's
//!   resident memory and kills it past the cap. It deliberately does not use
//!   `RLIMIT_AS`: that caps reserved address space, which the JVM and V8/Bun
//!   inflate far beyond real use, so such tools failed to even start. cgroups
//!   v2 would be stricter but need a delegated hierarchy.
//! * macOS: group kill only; no resident-memory supervision (no `/proc`).

use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

pub struct Governor {
    permits: Arc<Semaphore>,
    memory_limit: u64,
    default_timeout: Duration,
}

#[derive(Debug)]
pub struct ShellOutput {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    pub cancelled: bool,
    /// The tree's resident memory passed the cap and the group was killed.
    pub memory_exceeded: bool,
}

impl ShellOutput {
    fn blank(cancelled: bool) -> Self {
        ShellOutput {
            exit_code: None,
            stdout: String::new(),
            stderr: String::new(),
            timed_out: false,
            cancelled,
            memory_exceeded: false,
        }
    }
}

const MAX_CAPTURE: usize = 256 * 1024;

impl Governor {
    pub fn new(concurrency: usize, memory_limit: u64, default_timeout_secs: u64) -> Self {
        Governor {
            permits: Arc::new(Semaphore::new(concurrency)),
            memory_limit,
            default_timeout: Duration::from_secs(default_timeout_secs),
        }
    }

    pub fn available(&self) -> usize {
        self.permits.available_permits()
    }

    pub async fn run(
        &self,
        command: &str,
        cwd: &Path,
        timeout: Option<Duration>,
        cancel: &CancellationToken,
    ) -> anyhow::Result<ShellOutput> {
        let _permit = tokio::select! {
            p = self.permits.clone().acquire_owned() => p?,
            _ = cancel.cancelled() => return Ok(ShellOutput::blank(true)),
        };
        let timeout = timeout
            .unwrap_or(self.default_timeout)
            .min(Duration::from_secs(600));

        let mut cmd = shell_command(command);
        cmd.current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let guard = platform::prepare(&mut cmd, self.memory_limit);
        let mut child = cmd.spawn()?;
        let tree = platform::attach(guard, &child)?;

        let child_pid = child.id().unwrap_or(0);
        let mut out = child.stdout.take().unwrap();
        let mut err = child.stderr.take().unwrap();
        let read_out = async move { read_capped(&mut out).await };
        let read_err = async move { read_capped(&mut err).await };
        let io = async { tokio::join!(read_out, read_err, child.wait()) };
        let over_limit = platform::watch_memory_limit(child_pid, self.memory_limit);

        tokio::select! {
            (o, e, status) = io => {
                let status = status?;
                Ok(ShellOutput { exit_code: status.code(), stdout: o, stderr: e, timed_out: false, cancelled: false, memory_exceeded: false })
            }
            _ = tokio::time::sleep(timeout) => {
                tree.kill();
                Ok(ShellOutput { exit_code: None, stdout: String::new(), stderr: format!("command timed out after {}s; process tree killed", timeout.as_secs()), timed_out: true, cancelled: false, memory_exceeded: false })
            }
            _ = cancel.cancelled() => {
                tree.kill();
                Ok(ShellOutput { exit_code: None, stdout: String::new(), stderr: "cancelled; process tree killed".into(), timed_out: false, cancelled: true, memory_exceeded: false })
            }
            _ = over_limit => {
                tree.kill();
                let mut out = ShellOutput::blank(false);
                out.stderr = format!("command exceeded the {} MiB memory limit; process tree killed", self.memory_limit / (1024 * 1024));
                out.memory_exceeded = true;
                Ok(out)
            }
        }
    }
}

async fn read_capped(r: &mut (impl AsyncReadExt + Unpin)) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match r.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if buf.len() < MAX_CAPTURE {
                    let take = n.min(MAX_CAPTURE - buf.len());
                    buf.extend_from_slice(&chunk[..take]);
                }
            }
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

fn shell_command(command: &str) -> tokio::process::Command {
    #[cfg(windows)]
    {
        let mut c = tokio::process::Command::new("cmd.exe");
        // raw_arg keeps cmd's own quoting rules intact.
        c.arg("/D")
            .arg("/S")
            .arg("/C")
            .raw_arg(format!("\"{command}\""));
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        c
    }
    #[cfg(not(windows))]
    {
        let mut c = tokio::process::Command::new("/bin/sh");
        c.arg("-c").arg(command);
        c
    }
}

#[cfg(windows)]
mod platform {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_JOB_MEMORY,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
    };

    pub struct Job(HANDLE);
    unsafe impl Send for Job {}
    unsafe impl Sync for Job {}

    impl Drop for Job {
        fn drop(&mut self) {
            // KILL_ON_JOB_CLOSE: closing the last handle kills the whole tree.
            unsafe { CloseHandle(self.0) };
        }
    }

    pub struct Tree(Option<Job>);

    impl Tree {
        pub fn kill(&self) {
            if let Some(job) = &self.0 {
                unsafe { TerminateJobObject(job.0, 1) };
            }
        }
    }

    pub fn prepare(_cmd: &mut tokio::process::Command, memory_limit: u64) -> Option<Job> {
        unsafe {
            let h = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if h.is_null() {
                return None;
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags =
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_JOB_MEMORY;
            info.JobMemoryLimit = memory_limit as usize;
            let ok = SetInformationJobObject(
                h,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const _,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if ok == 0 {
                CloseHandle(h);
                return None;
            }
            Some(Job(h))
        }
    }

    /// Windows enforces the cap in the Job Object itself; nothing to poll.
    pub async fn watch_memory_limit(_root_pid: u32, _limit: u64) {
        std::future::pending::<()>().await
    }

    pub fn attach(job: Option<Job>, child: &tokio::process::Child) -> anyhow::Result<Tree> {
        if let (Some(job), Some(handle)) = (&job, child.raw_handle()) {
            // The child is assigned right after spawn; a grandchild started in
            // that window escapes the job. cmd.exe needs far longer than that
            // to parse and launch anything.
            let ok = unsafe { AssignProcessToJobObject(job.0, handle as HANDLE) };
            if ok == 0 {
                anyhow::bail!(
                    "AssignProcessToJobObject failed: {}",
                    std::io::Error::last_os_error()
                );
            }
        }
        Ok(Tree(job))
    }
}

#[cfg(unix)]
mod platform {
    pub struct Tree(Option<i32>);

    impl Tree {
        pub fn kill(&self) {
            if let Some(pgid) = self.0 {
                unsafe { libc::kill(-pgid, libc::SIGKILL) };
            }
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            // Session end: make sure no background grandchild survives.
            self.kill();
        }
    }

    pub fn prepare(cmd: &mut tokio::process::Command, _memory_limit: u64) -> Option<()> {
        // No RLIMIT_AS: it caps reserved address space, not use, and stops
        // the JVM/V8 from starting at all. Resident memory is supervised
        // from watch_memory_limit instead.
        cmd.process_group(0);
        Some(())
    }

    pub fn attach(_: Option<()>, child: &tokio::process::Child) -> anyhow::Result<Tree> {
        Ok(Tree(child.id().map(|p| p as i32)))
    }

    /// Resolves once the tree's resident memory passes `limit`. Linux walks
    /// `/proc`; other Unixes have no `/proc`, so this never resolves there
    /// and only the process-group kill bounds the tree.
    pub async fn watch_memory_limit(root_pid: u32, limit: u64) {
        #[cfg(target_os = "linux")]
        {
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                if tree_rss_bytes(root_pid).is_some_and(|rss| limit > 0 && rss > limit) {
                    return;
                }
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (root_pid, limit);
            std::future::pending::<()>().await
        }
    }

    #[cfg(target_os = "linux")]
    fn tree_rss_bytes(root: u32) -> Option<u64> {
        use std::collections::{HashMap, HashSet, VecDeque};
        // status lines: Name, PPid and VmRSS (kB) per process.
        let mut entries: HashMap<u32, (u32, u64)> = HashMap::new();
        for entry in std::fs::read_dir("/proc").ok()? {
            let Ok(entry) = entry else { continue };
            let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            let Ok(status) = std::fs::read_to_string(entry.path().join("status")) else {
                continue;
            };
            let mut ppid = 0u32;
            let mut rss_kib = 0u64;
            for line in status.lines() {
                let Some((key, value)) = line.split_once(':') else {
                    continue;
                };
                let value = value.trim();
                match key {
                    "PPid" => ppid = value.parse().unwrap_or(0),
                    "VmRSS" => {
                        rss_kib = value
                            .strip_suffix("kB")
                            .and_then(|v| v.trim().parse().ok())
                            .unwrap_or(0)
                    }
                    _ => {}
                }
            }
            entries.insert(pid, (ppid, rss_kib * 1024));
        }
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        for (pid, (ppid, _)) in &entries {
            children.entry(*ppid).or_default().push(*pid);
        }
        let mut seen = HashSet::new();
        let mut queue = VecDeque::from([root]);
        let mut total = 0u64;
        let mut any = false;
        while let Some(pid) = queue.pop_front() {
            if !seen.insert(pid) {
                continue;
            }
            if let Some((_, rss)) = entries.get(&pid) {
                total = total.saturating_add(*rss);
                any = true;
            }
            if let Some(kids) = children.get(&pid) {
                queue.extend(kids.iter().copied());
            }
        }
        any.then_some(total)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A large virtual reservation with small resident use (the JVM shape)
    /// must start and finish under the default cap; actually touching past
    /// the cap is killed and reported.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn reserves_much_but_uses_little_under_the_cap() {
        let cwd = std::env::current_dir().unwrap();
        let tok = CancellationToken::new();
        let g = Governor::new(2, 256 * 1024 * 1024, 30);

        // Reserves 2 GiB of address space, touches one page, exits 0.
        let reserve = "python3 -c 'import mmap; m = mmap.mmap(-1, 2 * 1024 * 1024 * 1024); m[0] = 1; print(\"reserved\")'";
        let out = g.run(reserve, &cwd, None, &tok).await.unwrap();
        if out.exit_code == Some(0) {
            assert!(out.stdout.contains("reserved"), "stderr: {}", out.stderr);
            assert!(!out.memory_exceeded);
        } else if out.stderr.contains("No such file") {
            // python3 unavailable in this environment; nothing to verify.
            return;
        } else {
            panic!(
                "reserve run failed: exit={:?} stderr={}",
                out.exit_code, out.stderr
            );
        }

        // Touches ~512 MiB of resident memory: past the 256 MiB cap.
        let hog = "python3 -c 'x = bytearray(512 * 1024 * 1024); x[::4096] = b\"\\x01\" * (len(x) // 4096); print(len(x))'";
        let out = g.run(hog, &cwd, None, &tok).await.unwrap();
        assert!(
            out.memory_exceeded,
            "expected memory kill, got {:?}",
            out.exit_code
        );
        assert!(
            out.stderr.contains("memory limit"),
            "stderr: {}",
            out.stderr
        );
    }

    #[tokio::test]
    async fn runs_and_times_out() {
        let g = Governor::new(2, 512 * 1024 * 1024, 30);
        let cwd = std::env::current_dir().unwrap();
        let tok = CancellationToken::new();
        let out = g.run("echo hello", &cwd, None, &tok).await.unwrap();
        assert_eq!(out.exit_code, Some(0));
        assert!(out.stdout.contains("hello"));
        let slow = if cfg!(windows) {
            "ping -n 30 127.0.0.1"
        } else {
            "sleep 30"
        };
        let started = std::time::Instant::now();
        let out = g
            .run(slow, &cwd, Some(Duration::from_millis(500)), &tok)
            .await
            .unwrap();
        assert!(out.timed_out);
        assert!(started.elapsed() < Duration::from_secs(10));
        assert_eq!(g.available(), 2);
    }
}
