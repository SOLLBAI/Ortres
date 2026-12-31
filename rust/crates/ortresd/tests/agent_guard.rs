//! The guard that ends the agents of an ortresd that was killed, run with the built binary and
//! driven as ortresd drives it: `+<pid>` lines on a pipe that ends with ortresd.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use sysinfo::{Pid, ProcessesToUpdate, System};
use tokio::io::AsyncWriteExt as _;
use tokio::process::{Child, Command};

/// An agent that starts a job and ignores the end of its input, in a group of its own as ortresd
/// starts agents.
fn start_agent(folder: &Path) -> Child {
    let (pid, job) = (folder.join("pid"), folder.join("job"));
    let (program, script) = if cfg!(windows) {
        let script = format!(
            "const job = require('child_process').spawn(process.execPath, ['-e', 'setInterval(() => {{}}, 1000)'], {{ stdio: 'ignore' }});
require('fs').writeFileSync({}, String(job.pid));
require('fs').writeFileSync({}, String(process.pid));
process.stdin.resume();
setInterval(() => {{}}, 1000);",
            serde_json::json!(job),
            serde_json::json!(pid),
        );
        ("node", script)
    } else {
        let script = format!(
            "trap '' HUP PIPE\nsleep 600 </dev/null >/dev/null 2>&1 &\necho $! > '{}'\necho $$ > '{}'\nread -r line\nexec sleep 600\n",
            job.display(),
            pid.display()
        );
        ("sh", script)
    };
    let path = folder.join("agent.cjs");
    std::fs::write(&path, script).unwrap();
    let mut command = Command::new(program);
    command.arg(path).stdin(Stdio::piped()).kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    command.spawn().unwrap()
}

fn start_guard() -> Child {
    Command::new(env!("CARGO_BIN_EXE_ortresd"))
        .arg("__agent-guard")
        .stdin(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap()
}

fn is_running(pid: Pid) -> bool {
    let mut system = System::new();
    system.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
    system.process(pid).is_some()
}

async fn written(file: &Path) -> Pid {
    loop {
        if let Ok(pid) = std::fs::read_to_string(file)
            && let Ok(pid) = pid.trim().parse()
        {
            return pid;
        }
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn an_agent_and_its_job_end_when_the_pipe_to_the_guard_does() {
    let folder = tempfile::tempdir().unwrap();
    let mut agent = start_agent(folder.path());
    let files = async {
        let job = written(&folder.path().join("job")).await;
        (written(&folder.path().join("pid")).await, job)
    };
    let (pid, job) = tokio::time::timeout(Duration::from_secs(60), files)
        .await
        .expect("the agent starts");
    let other = tempfile::tempdir().unwrap();
    let mut unrelated = start_agent(other.path());

    let mut guard = start_guard();
    let mut pipe = guard.stdin.take().unwrap();
    let told = format!("+{}\n", agent.id().unwrap());
    pipe.write_all(told.as_bytes()).await.unwrap();
    pipe.flush().await.unwrap();
    assert!(is_running(pid) && is_running(job));
    drop(pipe);

    let ending = async {
        // It is a child of this test, so it stays a zombie until it is waited for.
        agent.wait().await.unwrap();
        while is_running(job) {
            tokio::task::yield_now().await;
        }
    };
    // The first start of a new binary can alone take seconds.
    if tokio::time::timeout(Duration::from_secs(60), ending)
        .await
        .is_err()
    {
        let mut system = System::new();
        system.refresh_processes(ProcessesToUpdate::Some(&[pid, job]), true);
        let left = [pid, job].map(|pid| system.process(pid).map(sysinfo::Process::kill));
        panic!("the agent or its job outlived the pipe: {left:?}");
    }
    assert!(unrelated.try_wait().unwrap().is_none());
    assert!(guard.wait().await.unwrap().success());
}
