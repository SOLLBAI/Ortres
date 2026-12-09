//! Hard memory limit supervisor for one harness process tree.
//!
//! Runs as `t3-resource-monitor supervise --limit-bytes N [--parent-pid P] -- <command> [args]`.
//! The harness is spawned as our child so the whole tree can be bounded and killed together:
//!
//! * Windows: a Job Object with `JOB_OBJECT_LIMIT_JOB_MEMORY`,
//!   `JOB_OBJECT_LIMIT_PROCESS_MEMORY` and `KILL_ON_JOB_CLOSE`.
//! * Unix: a process group with resident-memory polling and a group `SIGKILL`.
//! * Windows also uses Job Object peak commit and parent-exit detection; Unix detects a
//!   re-parented supervisor (parent exited).
//!
//! Diagnostics go to stderr on purpose: stdout carries the harness protocol.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::io::{self, Write};
use std::process::{ExitStatus, Stdio};
use std::thread;
use std::time::Duration;

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

pub const EXIT_LIMIT_REACHED: i32 = 101;
pub const EXIT_SUPERVISOR_FAILED: i32 = 102;

const POLL_INTERVAL: Duration = Duration::from_millis(50);
/// The OS ceiling sits a little above the enforced limit so the supervisor, not the
/// allocator, decides to kill and can report a clear reason.
const LIMIT_SLACK_DIVISOR: u64 = 4;
const MIN_LIMIT_SLACK: u64 = 32 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub struct Config {
    pub limit_bytes: u64,
    pub parent_pid: Option<u32>,
    pub program: OsString,
    pub args: Vec<OsString>,
}

pub fn run_cli(args: Vec<OsString>) -> i32 {
    match parse_args(args.into_iter()).and_then(|config| {
        run(&config, &mut io::stderr()).map_err(|error| error.to_string())
    }) {
        Ok(code) => code,
        Err(message) => {
            let _ = writeln!(io::stderr(), "t3-memory-limit: {message}");
            EXIT_SUPERVISOR_FAILED
        }
    }
}

pub fn parse_args<I>(mut args: I) -> Result<Config, String>
where
    I: Iterator<Item = OsString>,
{
    let mut limit_bytes = None;
    let mut parent_pid = None;
    let mut program = None;
    let mut rest = Vec::new();

    while let Some(arg) = args.next() {
        if program.is_some() {
            rest.push(arg);
            continue;
        }
        match arg.to_str() {
            Some("--limit-bytes") => {
                let value = args
                    .next()
                    .ok_or_else(|| "--limit-bytes needs a value".to_owned())?;
                let parsed = value
                    .to_str()
                    .and_then(|value| value.parse::<u64>().ok())
                    .filter(|value| *value > 0)
                    .ok_or_else(|| "--limit-bytes must be a positive byte count".to_owned())?;
                limit_bytes = Some(parsed);
            }
            Some("--parent-pid") => {
                let value = args
                    .next()
                    .ok_or_else(|| "--parent-pid needs a value".to_owned())?;
                let parsed = value
                    .to_str()
                    .and_then(|value| value.parse::<u32>().ok())
                    .filter(|value| *value > 0)
                    .ok_or_else(|| "--parent-pid must be a positive process id".to_owned())?;
                parent_pid = Some(parsed);
            }
            Some("--") => {
                program = Some(
                    args.next()
                        .ok_or_else(|| "-- must be followed by a command".to_owned())?,
                );
            }
            Some(other) => return Err(format!("unknown option '{other}'")),
            None => return Err("options must be UTF-8".to_owned()),
        }
    }

    Ok(Config {
        limit_bytes: limit_bytes.ok_or_else(|| "--limit-bytes is required".to_owned())?,
        parent_pid,
        program: program.ok_or_else(|| "-- must be followed by a command".to_owned())?,
        args: rest,
    })
}

pub fn run(config: &Config, stderr: &mut dyn Write) -> io::Result<i32> {
    platform::run(config, stderr)
}

fn os_ceiling(limit_bytes: u64) -> u64 {
    limit_bytes.saturating_add((limit_bytes / LIMIT_SLACK_DIVISOR).max(MIN_LIMIT_SLACK))
}

fn format_bytes(bytes: u64) -> String {
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * MIB;
    if bytes >= GIB {
        format!("{:.1} GiB", bytes as f64 / GIB as f64)
    } else {
        format!("{} MiB", bytes.div_ceil(MIB))
    }
}

fn exit_code(status: ExitStatus) -> i32 {
    status.code().unwrap_or(1)
}

fn report(stderr: &mut dyn Write, message: impl std::fmt::Display) {
    let _ = writeln!(stderr, "t3-memory-limit: {message}");
}

/// Resident memory of `root` and every descendant that still shares its tree.
fn tree_usage(system: &mut System, root: u32) -> (u64, Vec<u32>) {
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_memory().without_tasks(),
    );
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for (pid, process) in system.processes() {
        if let Some(parent) = process.parent() {
            children.entry(parent.as_u32()).or_default().push(pid.as_u32());
        }
    }
    let mut seen = HashSet::new();
    let mut queue = VecDeque::from([root]);
    let mut total = 0u64;
    while let Some(pid) = queue.pop_front() {
        if !seen.insert(pid) {
            continue;
        }
        if let Some(process) = system.process(Pid::from_u32(pid)) {
            total = total.saturating_add(process.memory());
        }
        if let Some(descendants) = children.get(&pid) {
            queue.extend(descendants.iter().copied());
        }
    }
    (total, seen.into_iter().collect())
}

fn spawn_harness(config: &Config) -> io::Result<std::process::Child> {
    let mut command = std::process::Command::new(&config.program);
    command
        .args(&config.args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    command.spawn()
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::process::Child;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_JOB_MEMORY,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
    };
    use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject};

    const SYNCHRONIZE: u32 = 0x0010_0000;

    struct Job(HANDLE);

    unsafe impl Send for Job {}
    unsafe impl Sync for Job {}

    impl Job {
        fn create(ceiling: u64) -> Option<Self> {
            unsafe {
                let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if handle == 0 {
                    return None;
                }
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
                    | JOB_OBJECT_LIMIT_JOB_MEMORY
                    | JOB_OBJECT_LIMIT_PROCESS_MEMORY;
                info.JobMemoryLimit = ceiling as usize;
                info.ProcessMemoryLimit = ceiling as usize;
                let ok = SetInformationJobObject(
                    handle,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const _,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
                if ok == 0 {
                    CloseHandle(handle);
                    return None;
                }
                Some(Self(handle))
            }
        }

        fn assign(&self, child: &Child) -> bool {
            use std::os::windows::io::AsRawHandle;
            unsafe { AssignProcessToJobObject(self.0, child.as_raw_handle() as HANDLE) != 0 }
        }

        fn peak_bytes(&self) -> Option<u64> {
            unsafe {
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                let ok = QueryInformationJobObject(
                    self.0,
                    JobObjectExtendedLimitInformation,
                    &mut info as *mut _ as *mut _,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                    std::ptr::null_mut(),
                );
                (ok != 0).then_some(info.PeakJobMemoryUsed as u64)
            }
        }

        fn terminate(&self) {
            unsafe { TerminateJobObject(self.0, EXIT_LIMIT_REACHED as u32) };
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            // KILL_ON_JOB_CLOSE: closing the last handle kills the whole tree.
            unsafe { CloseHandle(self.0) };
        }
    }

    struct ParentProcess(HANDLE);

    impl ParentProcess {
        fn open(pid: u32) -> Option<Self> {
            unsafe {
                let handle = OpenProcess(SYNCHRONIZE, 0, pid);
                (handle != 0).then_some(Self(handle))
            }
        }

        fn exited(&self) -> bool {
            unsafe { WaitForSingleObject(self.0, 0) == WAIT_OBJECT_0 }
        }
    }

    impl Drop for ParentProcess {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.0) };
        }
    }

    pub fn run(config: &Config, stderr: &mut dyn Write) -> io::Result<i32> {
        let ceiling = os_ceiling(config.limit_bytes);
        let job = Job::create(ceiling);
        if job.is_none() {
            report(stderr, "could not create a Job Object; running without a hard limit");
        }
        let mut child = spawn_harness(config)?;
        let pid = child.id();
        if let Some(job) = &job {
            if !job.assign(&child) {
                report(
                    stderr,
                    format!(
                        "could not assign harness {pid} to its Job Object: {}",
                        io::Error::last_os_error()
                    ),
                );
            }
        }
        let parent = config.parent_pid.and_then(ParentProcess::open);
        let mut system = System::new();

        loop {
            if parent.as_ref().is_some_and(ParentProcess::exited) {
                if let Some(job) = &job {
                    job.terminate();
                }
                let _ = child.wait();
                return Ok(EXIT_SUPERVISOR_FAILED);
            }
            if let Some(status) = child.try_wait()? {
                return Ok(exit_code(status));
            }
            let resident = tree_usage(&mut system, pid).0;
            let committed = job.as_ref().and_then(Job::peak_bytes).unwrap_or(0);
            let used = resident.max(committed);
            if used >= config.limit_bytes {
                if let Some(job) = &job {
                    job.terminate();
                }
                let _ = child.wait();
                report(
                    stderr,
                    format!(
                        "harness {pid} reached its {} limit ({used} bytes); process tree killed",
                        format_bytes(config.limit_bytes)
                    ),
                );
                return Ok(EXIT_LIMIT_REACHED);
            }
            thread::sleep(POLL_INTERVAL);
        }
    }
}

#[cfg(unix)]
mod platform {
    use super::*;
    use libc::{SIGKILL, getppid, kill};

    pub fn run(config: &Config, stderr: &mut dyn Write) -> io::Result<i32> {
        let mut child = spawn_harness(config)?;
        let pid = child.id();
        let supervisor_parent = unsafe { getppid() };
        let mut system = System::new();

        loop {
            if unsafe { getppid() } != supervisor_parent {
                let (_, pids) = tree_usage(&mut system, pid);
                kill_tree(pids);
                let _ = child.wait();
                return Ok(EXIT_SUPERVISOR_FAILED);
            }
            if let Some(status) = child.try_wait()? {
                return Ok(exit_code(status));
            }
            let (used, pids) = tree_usage(&mut system, pid);
            if used >= config.limit_bytes {
                kill_tree(pids);
                let _ = child.wait();
                report(
                    stderr,
                    format!(
                        "harness {pid} reached its {} limit ({used} bytes); process tree killed",
                        format_bytes(config.limit_bytes)
                    ),
                );
                return Ok(EXIT_LIMIT_REACHED);
            }
            thread::sleep(POLL_INTERVAL);
        }
    }

    fn kill_tree(pids: Vec<u32>) {
        // The tree stays in the runtime's process group so its own group kill still reaches it.
        for pid in pids.into_iter().rev() {
            unsafe {
                kill(pid as i32, SIGKILL);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args<'a>(values: &'a [&'a str]) -> impl Iterator<Item = OsString> + 'a {
        values.iter().map(OsString::from)
    }

    #[test]
    fn parses_limit_parent_and_command() {
        let config = parse_args(args(&[
            "--limit-bytes",
            "4294967296",
            "--parent-pid",
            "42",
            "--",
            "node",
            "-e",
            "0",
        ]))
        .expect("config");

        assert_eq!(config.limit_bytes, 4_294_967_296);
        assert_eq!(config.parent_pid, Some(42));
        assert_eq!(config.program, OsString::from("node"));
        assert_eq!(config.args, vec![OsString::from("-e"), OsString::from("0")]);
    }

    #[test]
    fn rejects_missing_or_invalid_arguments() {
        assert!(parse_args(args(&["--", "node"])).is_err());
        assert!(parse_args(args(&["--limit-bytes", "0", "--", "node"])).is_err());
        assert!(parse_args(args(&["--limit-bytes", "1"])).is_err());
        assert!(parse_args(args(&["--limit-bytes", "1", "--", "node"])).is_ok());
        assert!(parse_args(args(&["--bogus", "1", "--", "node"])).is_err());
    }

    #[cfg(any(windows, unix))]
    #[test]
    fn kills_an_over_limit_tree_and_keeps_a_small_command() {
        let (program, small_args): (&str, Vec<&str>) = if cfg!(windows) {
            ("cmd", vec!["/D", "/S", "/C", "echo ok"])
        } else {
            ("/bin/sh", vec!["-c", "echo ok"])
        };
        let small = Config {
            limit_bytes: 64 * 1024 * 1024,
            parent_pid: None,
            program: OsString::from(program),
            args: small_args.into_iter().map(OsString::from).collect(),
        };
        let mut noise = Vec::new();
        assert_eq!(run(&small, &mut noise).expect("small run"), 0);

        let hog = Config {
            limit_bytes: 64 * 1024 * 1024,
            parent_pid: None,
            program: OsString::from("node"),
            args: vec![
                OsString::from("-e"),
                OsString::from(
                    "const a=[];(async()=>{for(let i=0;i<40;i++){a.push(Buffer.alloc(4*1024*1024,1));await new Promise(r=>setTimeout(r,5))}setTimeout(()=>{},5000)})()",
                ),
            ],
        };
        let mut message = Vec::new();
        let code = run(&hog, &mut message).expect("hog run");
        assert_eq!(code, EXIT_LIMIT_REACHED);
        let text = String::from_utf8_lossy(&message);
        assert!(text.contains("limit"), "stderr: {text}");
    }
}
