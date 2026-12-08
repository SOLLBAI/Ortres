//! Shell governor (#491 candidate 1): a global semaphore bounds concurrent
//! shell commands, and every command tree runs under a memory cap with
//! reliable tree kill.
//!
//! * Windows: a Job Object with `JOB_OBJECT_LIMIT_JOB_MEMORY` and
//!   `KILL_ON_JOB_CLOSE`; timeout / cancel calls `TerminateJobObject`.
//! * Unix: the child gets its own process group and `RLIMIT_AS`; timeout /
//!   cancel sends `SIGKILL` to the group. cgroups v2 would be stricter but need
//!   a delegated hierarchy, so rlimits are the best-effort default.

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
            _ = cancel.cancelled() => return Ok(ShellOutput { exit_code: None, stdout: String::new(), stderr: String::new(), timed_out: false, cancelled: true }),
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

        let mut out = child.stdout.take().unwrap();
        let mut err = child.stderr.take().unwrap();
        let read_out = async move { read_capped(&mut out).await };
        let read_err = async move { read_capped(&mut err).await };
        let io = async { tokio::join!(read_out, read_err, child.wait()) };

        tokio::select! {
            (o, e, status) = io => {
                let status = status?;
                Ok(ShellOutput { exit_code: status.code(), stdout: o, stderr: e, timed_out: false, cancelled: false })
            }
            _ = tokio::time::sleep(timeout) => {
                tree.kill();
                Ok(ShellOutput { exit_code: None, stdout: String::new(), stderr: format!("command timed out after {}s; process tree killed", timeout.as_secs()), timed_out: true, cancelled: false })
            }
            _ = cancel.cancelled() => {
                tree.kill();
                Ok(ShellOutput { exit_code: None, stdout: String::new(), stderr: "cancelled; process tree killed".into(), timed_out: false, cancelled: true })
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

    pub fn prepare(cmd: &mut tokio::process::Command, memory_limit: u64) -> Option<()> {
        cmd.process_group(0);
        let limit = memory_limit as libc::rlim_t;
        unsafe {
            cmd.pre_exec(move || {
                let rl = libc::rlimit {
                    rlim_cur: limit,
                    rlim_max: limit,
                };
                // Best effort: RLIMIT_AS is per process, not per tree.
                libc::setrlimit(libc::RLIMIT_AS, &rl);
                Ok(())
            });
        }
        Some(())
    }

    pub fn attach(_: Option<()>, child: &tokio::process::Child) -> anyhow::Result<Tree> {
        Ok(Tree(child.id().map(|p| p as i32)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
