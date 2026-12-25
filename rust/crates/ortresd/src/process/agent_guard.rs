//! `ortresd __agent-guard`: ends the agents of an ortresd that was killed. A closed pipe is all an
//! agent sees of that, some ignore it, and one that lives on would write to its native session
//! beside the agent that resumes it.
//!
//! The guard reads `+<pid>` and `-<pid>` lines. Its input ends with ortresd, however that ended.

use std::collections::HashSet;
use std::io::{BufRead, Write as _};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use ortres_provider::server_acp_session_runtime::spawn::AcpProcessWatch;
use ortres_shared::host_process;

/// The first argument that selects the guard.
pub const AGENT_GUARD_ARGUMENT: &str = "__agent-guard";

pub fn run_agent_guard() -> i32 {
    for pid in agents_left(std::io::stdin().lock()) {
        kill_agent(pid);
    }
    0
}

/// The agents that still ran when the input ended.
fn agents_left(input: impl BufRead) -> HashSet<u32> {
    let mut agents = HashSet::new();
    for line in input.lines().map_while(Result::ok) {
        if let Some(pid) = line.strip_prefix('+').and_then(|pid| pid.parse().ok()) {
            agents.insert(pid);
        } else if let Some(pid) = line.strip_prefix('-').and_then(|pid| pid.parse().ok()) {
            agents.remove(&pid);
        }
    }
    agents
}

/// The agent leads a process group unless its options keep it in ortresd's.
#[cfg(unix)]
fn kill_agent(pid: u32) {
    use rustix::process::{Pid, Signal, kill_process, kill_process_group};

    if let Some(pid) = i32::try_from(pid).ok().and_then(Pid::from_raw)
        && kill_process_group(pid, Signal::KILL).is_err()
    {
        let _ = kill_process(pid, Signal::KILL);
    }
}

#[cfg(windows)]
fn kill_agent(pid: u32) {
    let taskkill = ortres_shared::windows_system::windows_system32_path(
        &|name| std::env::var(name).ok(),
        "taskkill.exe",
    );
    let _ = Command::new(taskkill)
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[derive(Default)]
struct Guard {
    process: Option<Child>,
    agents: HashSet<u32>,
}

impl Guard {
    /// A new guard gets every agent, because one that ended has forgotten them.
    fn tell(&mut self, line: &str) {
        if self.write(line).is_ok() {
            return;
        }
        if let Some(mut ended) = self.process.take() {
            let _ = ended.try_wait();
        }
        if self.agents.is_empty() {
            return;
        }
        let agents: String = self.agents.iter().map(|pid| format!("+{pid}\n")).collect();
        let started = start().and_then(|process| {
            self.process = Some(process);
            self.write(&agents)
        });
        if let Err(error) = started {
            eprintln!("ortresd could not start its agent guard: {error}");
        }
    }

    fn write(&mut self, lines: &str) -> std::io::Result<()> {
        let input = self.process.as_mut().and_then(|guard| guard.stdin.as_mut());
        let input = input.ok_or(std::io::ErrorKind::NotConnected)?;
        input.write_all(lines.as_bytes())
    }
}

/// In a session of its own, so that a signal to ortresd's process group does not end it too.
fn start() -> std::io::Result<Child> {
    let ortresd = host_process::executable_path();
    let mut command = Command::new(&ortresd);
    #[cfg(unix)]
    command
        .arg(super::new_session::NEW_SESSION_ARGUMENT)
        .arg(&ortresd);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
        .arg(AGENT_GUARD_ARGUMENT)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

fn lock(guard: &Mutex<Guard>) -> MutexGuard<'_, Guard> {
    guard.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Agent {
    guard: Arc<Mutex<Guard>>,
    pid: u32,
}

impl Drop for Agent {
    fn drop(&mut self) {
        let mut guard = lock(&self.guard);
        if guard.agents.remove(&self.pid) {
            guard.tell(&format!("-{}\n", self.pid));
        }
    }
}

/// Starts the guard with the first agent. ortresd has one for all its agents.
pub fn watch_agents() -> AcpProcessWatch {
    static GUARD: Mutex<Option<Arc<Mutex<Guard>>>> = Mutex::new(None);
    let guard = Arc::clone(
        GUARD
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert_default(),
    );
    Arc::new(move |pid| {
        let mut held = lock(&guard);
        held.agents.insert(pid);
        held.tell(&format!("+{pid}\n"));
        drop(held);
        Box::new(Agent {
            guard: Arc::clone(&guard),
            pid,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_agents_that_did_not_end() {
        let input = "+10\n+11\n-10\nnoise\n+x\n+12\n".as_bytes();
        assert_eq!(agents_left(input), HashSet::from([11, 12]));
        assert_eq!(agents_left("".as_bytes()), HashSet::new());
    }
}
