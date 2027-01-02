use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::Mutex;

use super::AcpProcessGroupTerminationError;
use super::linux_cgroup::AcpLinuxCgroupLease;

const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;
const DEFAULT_DISCOVERY_PASSES: usize = 4;
const DEFAULT_GRACE: Duration = Duration::from_secs(1);
const PASS_INTERVAL: Duration = Duration::from_millis(10);
const CONTINUOUS_OBSERVATION_BUDGET: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpPosixProcessIdentity {
    pub executable: Option<String>,
    pub pgid: i64,
    pub pid: i64,
    pub ppid: i64,
    pub sid: i64,
    pub state: Option<String>,
    pub start_time: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpOwnedPosixProcess {
    pub executable: Option<String>,
    pub pgid: i64,
    pub pid: i64,
    pub ppid: i64,
    pub sid: i64,
    pub state: Option<String>,
    pub start_time: String,
    pub parent_executable: Option<String>,
    pub parent_start_time: String,
}

impl AcpOwnedPosixProcess {
    pub fn from_identity(
        identity: &AcpPosixProcessIdentity,
        parent_executable: Option<String>,
        parent_start_time: String,
    ) -> Self {
        Self {
            executable: identity.executable.clone(),
            pgid: identity.pgid,
            pid: identity.pid,
            ppid: identity.ppid,
            sid: identity.sid,
            state: identity.state.clone(),
            start_time: identity.start_time.clone(),
            parent_executable,
            parent_start_time,
        }
    }

    pub fn identity(&self) -> AcpPosixProcessIdentity {
        AcpPosixProcessIdentity {
            executable: self.executable.clone(),
            pgid: self.pgid,
            pid: self.pid,
            ppid: self.ppid,
            sid: self.sid,
            state: self.state.clone(),
            start_time: self.start_time.clone(),
        }
    }

    pub fn merge_observed(&self, observed: &AcpPosixProcessIdentity) -> Self {
        Self {
            executable: observed.executable.clone(),
            pgid: observed.pgid,
            pid: observed.pid,
            ppid: observed.ppid,
            sid: observed.sid,
            state: observed.state.clone(),
            start_time: observed.start_time.clone(),
            parent_executable: self.parent_executable.clone(),
            parent_start_time: self.parent_start_time.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AcpPosixOwnershipRoot {
    pub capture_attempted: bool,
    pub value: Option<AcpOwnedPosixProcess>,
}

#[derive(Debug, Default)]
pub struct AcpPosixOwnershipState {
    pub child_queues: HashMap<i64, VecDeque<i64>>,
    pub frontier: Vec<AcpOwnedPosixProcess>,
    pub ledger: BTreeMap<String, AcpOwnedPosixProcess>,
    pub root: AcpPosixOwnershipRoot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpPosixSignal {
    Term,
    Kill,
}

impl AcpPosixSignal {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Term => "SIGTERM",
            Self::Kill => "SIGKILL",
        }
    }
}

pub trait AcpPosixProcessTreeController: Send + Sync {
    fn child_pids_of(&self, pid: i64) -> Vec<i64>;
    fn children_of(&self, pid: i64) -> Vec<AcpPosixProcessIdentity>;
    fn identity(&self, pid: i64) -> Option<AcpPosixProcessIdentity>;
    fn snapshot(&self) -> Result<Vec<AcpPosixProcessIdentity>, String>;
    fn signal_process(&self, pid: i64, signal: AcpPosixSignal) -> Result<(), String>;
}

impl AcpPosixProcessTreeController for Box<dyn AcpPosixProcessTreeController> {
    fn child_pids_of(&self, pid: i64) -> Vec<i64> {
        (**self).child_pids_of(pid)
    }

    fn children_of(&self, pid: i64) -> Vec<AcpPosixProcessIdentity> {
        (**self).children_of(pid)
    }

    fn identity(&self, pid: i64) -> Option<AcpPosixProcessIdentity> {
        (**self).identity(pid)
    }

    fn snapshot(&self) -> Result<Vec<AcpPosixProcessIdentity>, String> {
        (**self).snapshot()
    }

    fn signal_process(&self, pid: i64, signal: AcpPosixSignal) -> Result<(), String> {
        (**self).signal_process(pid, signal)
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct LinuxProcessTreeController;

impl AcpPosixProcessTreeController for LinuxProcessTreeController {
    fn child_pids_of(&self, pid: i64) -> Vec<i64> {
        read_linux_child_pids(pid)
    }

    fn children_of(&self, pid: i64) -> Vec<AcpPosixProcessIdentity> {
        read_linux_child_pids(pid)
            .into_iter()
            .filter_map(read_linux_process_identity)
            .collect()
    }

    fn identity(&self, pid: i64) -> Option<AcpPosixProcessIdentity> {
        read_linux_process_identity(pid)
    }

    fn snapshot(&self) -> Result<Vec<AcpPosixProcessIdentity>, String> {
        let entries = fs::read_dir("/proc").map_err(|error| error.to_string())?;
        let mut processes = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| error.to_string())?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !is_positive_decimal(&name) {
                continue;
            }
            let Ok(pid) = name.parse::<i64>() else {
                continue;
            };
            if let Some(identity) = read_linux_process_identity(pid) {
                processes.push(identity);
            }
        }
        Ok(processes)
    }

    fn signal_process(&self, pid: i64, signal: AcpPosixSignal) -> Result<(), String> {
        signal_linux_process(pid, signal)
    }
}

pub fn make_linux_process_tree_controller() -> LinuxProcessTreeController {
    LinuxProcessTreeController
}

#[derive(Debug, Clone, Copy, Default)]
pub struct MacProcessTreeController;

fn parse_mac_process_line(line: &str) -> Option<AcpPosixProcessIdentity> {
    let fields: Vec<&str> = line.split_whitespace().collect();
    if fields.len() < 10 {
        return None;
    }
    let pid = parse_safe_i64(fields[0])?;
    let ppid = parse_safe_i64(fields[1])?;
    let pgid = parse_safe_i64(fields[2])?;
    let sid = parse_safe_i64(fields[3])?;
    let state = fields[4].chars().next().map(|state| state.to_string());
    let start_time = fields[5..10].join(" ");
    let executable = (fields.len() > 10).then(|| fields[10..].join(" "));
    Some(AcpPosixProcessIdentity {
        executable,
        pgid,
        pid,
        ppid,
        sid,
        state,
        start_time,
    })
}

fn mac_ps_output(args: &[&str]) -> Result<String, String> {
    let output = Command::new("/bin/ps")
        .args(args)
        .env("LC_ALL", "C")
        .env("TZ", "UTC0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(if stderr.trim().is_empty() {
            format!("ps exited with status {}", output.status)
        } else {
            stderr.trim().to_owned()
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

const MAC_PS_FIELDS: &str = "pid=,ppid=,pgid=,sess=,stat=,lstart=,comm=";

impl AcpPosixProcessTreeController for MacProcessTreeController {
    fn child_pids_of(&self, pid: i64) -> Vec<i64> {
        self.snapshot()
            .unwrap_or_default()
            .into_iter()
            .filter(|process| process.ppid == pid)
            .map(|process| process.pid)
            .collect()
    }

    fn children_of(&self, pid: i64) -> Vec<AcpPosixProcessIdentity> {
        self.snapshot()
            .unwrap_or_default()
            .into_iter()
            .filter(|process| process.ppid == pid)
            .collect()
    }

    fn identity(&self, pid: i64) -> Option<AcpPosixProcessIdentity> {
        let pid_text = pid.to_string();
        let output = mac_ps_output(&["-p", &pid_text, "-o", MAC_PS_FIELDS]).ok()?;
        output.lines().find_map(parse_mac_process_line)
    }

    fn snapshot(&self) -> Result<Vec<AcpPosixProcessIdentity>, String> {
        let output = mac_ps_output(&["-x", "-o", MAC_PS_FIELDS])?;
        Ok(output.lines().filter_map(parse_mac_process_line).collect())
    }

    fn signal_process(&self, pid: i64, signal: AcpPosixSignal) -> Result<(), String> {
        signal_linux_process(pid, signal)
    }
}

pub fn make_mac_process_tree_controller() -> MacProcessTreeController {
    MacProcessTreeController
}

pub fn make_posix_process_tree_controller(
    platform: &str,
) -> Result<Box<dyn AcpPosixProcessTreeController>, AcpProcessGroupTerminationError> {
    match platform {
        "linux" => Ok(Box::new(LinuxProcessTreeController)),
        "darwin" => Ok(Box::new(MacProcessTreeController)),
        _ => Err(AcpProcessGroupTerminationError::new(format!(
            "Detached ACP descendant ownership is unsupported on {platform}"
        ))),
    }
}

pub fn process_identity_key(process: &AcpPosixProcessIdentity) -> String {
    format!("{}:{}", process.pid, process.start_time)
}

pub fn same_posix_process_identity(
    expected: &AcpPosixProcessIdentity,
    observed: Option<&AcpPosixProcessIdentity>,
) -> bool {
    observed.is_some_and(|observed| {
        observed.pid == expected.pid && observed.start_time == expected.start_time
    })
}

fn same_owned_posix_process_identity(
    expected: &AcpOwnedPosixProcess,
    observed: Option<&AcpPosixProcessIdentity>,
) -> bool {
    observed.is_some_and(|observed| {
        observed.pid == expected.pid && observed.start_time == expected.start_time
    })
}

fn root_exit_error(root_pid: i64) -> AcpProcessGroupTerminationError {
    AcpProcessGroupTerminationError::new(format!(
        "ACP process {root_pid} exited before its ownership ledger was captured"
    ))
}

fn termination_error(
    detail: impl Into<String>,
    cause: Option<String>,
) -> AcpProcessGroupTerminationError {
    AcpProcessGroupTerminationError {
        detail: detail.into(),
        cause,
        ..AcpProcessGroupTerminationError::default()
    }
}

pub fn posix_process_is_zombie(process: &AcpPosixProcessIdentity) -> bool {
    process.state.as_deref() == Some("Z")
}

fn parse_safe_i64(value: &str) -> Option<i64> {
    let parsed = value.parse::<i64>().ok()?;
    ((-MAX_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(&parsed)).then_some(parsed)
}

fn is_positive_decimal(value: &str) -> bool {
    let mut bytes = value.bytes();
    matches!(bytes.next(), Some(b'1'..=b'9')) && bytes.all(|byte| byte.is_ascii_digit())
}

fn parse_linux_process_stat(
    pid: i64,
    stat: &str,
    executable: Option<String>,
) -> Option<AcpPosixProcessIdentity> {
    let command_end = stat.rfind(')')?;
    let rest = stat.get(command_end + 1..)?.trim_start();
    let fields: Vec<&str> = rest.split_whitespace().collect();
    let state = *fields.first()?;
    let ppid = parse_safe_i64(fields.get(1)?)?;
    let pgid = parse_safe_i64(fields.get(2)?)?;
    let sid = parse_safe_i64(fields.get(3)?)?;
    let start_time = (*fields.get(19)?).to_owned();
    Some(AcpPosixProcessIdentity {
        executable,
        pgid,
        pid,
        ppid,
        sid,
        state: Some(state.to_owned()),
        start_time,
    })
}

pub fn read_linux_process_identity(pid: i64) -> Option<AcpPosixProcessIdentity> {
    let stat = fs::read(format!("/proc/{pid}/stat")).ok()?;
    let stat = String::from_utf8_lossy(&stat);
    let executable = fs::read_link(format!("/proc/{pid}/exe"))
        .ok()
        .map(|path| path.to_string_lossy().into_owned());
    parse_linux_process_stat(pid, &stat, executable)
}

pub fn read_linux_child_pids(pid: i64) -> Vec<i64> {
    let Ok(entries) = fs::read_dir(format!("/proc/{pid}/task")) else {
        return Vec::new();
    };
    let mut task_ids = Vec::new();
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if is_positive_decimal(&name) {
            task_ids.push(name);
        }
    }
    let mut seen = HashSet::new();
    let mut child_pids = Vec::new();
    for task_id in task_ids {
        let Ok(contents) = fs::read(format!("/proc/{pid}/task/{task_id}/children")) else {
            continue;
        };
        let contents = String::from_utf8_lossy(&contents);
        for field in contents.split_whitespace() {
            let Some(child_pid) = parse_safe_i64(field) else {
                continue;
            };
            if seen.insert(child_pid) {
                child_pids.push(child_pid);
            }
        }
    }
    child_pids
}

fn signal_linux_process(pid: i64, signal: AcpPosixSignal) -> Result<(), String> {
    if pid <= 1 || pid > MAX_SAFE_INTEGER {
        return Err(format!("Refusing to signal ACP process {pid}"));
    }
    let output = Command::new("/bin/sh")
        .arg("-c")
        .arg("kill -s \"$1\" \"$2\"")
        .arg("ortres-acp-kill")
        // POSIX `kill -s` takes the name without "SIG", and dash accepts nothing else.
        .arg(signal.as_str().trim_start_matches("SIG"))
        .arg(pid.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|error| error.to_string())?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let detail = stderr.trim();
    if detail.is_empty() {
        Err(format!("kill exited with status {}", output.status))
    } else {
        Err(detail.to_owned())
    }
}

pub fn signal_linux_cgroup_root_term(
    controller: &dyn AcpPosixProcessTreeController,
    lease: &dyn AcpLinuxCgroupLease,
    root: &AcpPosixOwnershipRoot,
) {
    let Some(root) = root.value.as_ref() else {
        return;
    };
    let observed = controller.identity(root.pid);
    if !same_owned_posix_process_identity(root, observed.as_ref()) || !lease.contains(root.pid) {
        return;
    }
    let _ = controller.signal_process(root.pid, AcpPosixSignal::Term);
}

fn frontier_position(frontier: &[AcpOwnedPosixProcess], pid: i64) -> Option<usize> {
    frontier.iter().position(|process| process.pid == pid)
}

fn frontier_set(frontier: &mut Vec<AcpOwnedPosixProcess>, process: AcpOwnedPosixProcess) {
    if let Some(index) = frontier_position(frontier, process.pid) {
        frontier[index] = process;
    } else {
        frontier.push(process);
    }
}

fn frontier_remove(
    frontier: &mut Vec<AcpOwnedPosixProcess>,
    pid: i64,
) -> Option<AcpOwnedPosixProcess> {
    frontier_position(frontier, pid).map(|index| frontier.remove(index))
}

pub fn observe_posix_ownership_ledger(
    state: &mut AcpPosixOwnershipState,
    controller: &dyn AcpPosixProcessTreeController,
    root_pid: i64,
    max_processes: Option<usize>,
) -> Result<(), AcpProcessGroupTerminationError> {
    let AcpPosixOwnershipState {
        child_queues,
        frontier,
        ledger,
        root,
    } = state;
    if root.value.is_none() {
        if root.capture_attempted {
            return Err(root_exit_error(root_pid));
        }
        root.capture_attempted = true;
        let Some(identity) = controller.identity(root_pid) else {
            return Err(root_exit_error(root_pid));
        };
        let parent = controller.identity(identity.ppid);
        let owned_root = AcpOwnedPosixProcess::from_identity(
            &identity,
            parent.as_ref().and_then(|parent| parent.executable.clone()),
            parent
                .as_ref()
                .map_or_else(String::new, |parent| parent.start_time.clone()),
        );
        ledger.insert(process_identity_key(&identity), owned_root.clone());
        frontier_set(frontier, owned_root.clone());
        root.value = Some(owned_root);
    }

    let mut remaining_budget = max_processes.map_or(usize::MAX, |limit| limit.max(1));
    let mut pending: VecDeque<AcpOwnedPosixProcess> = frontier.iter().cloned().collect();
    let mut visited = HashSet::new();
    while !pending.is_empty() && remaining_budget > 0 {
        let Some(parent) = pending.pop_front() else {
            break;
        };
        frontier_remove(frontier, parent.pid);
        if !visited.insert(parent.pid) {
            continue;
        }
        remaining_budget -= 1;
        let observed_parent = controller.identity(parent.pid);
        if !same_owned_posix_process_identity(&parent, observed_parent.as_ref()) {
            child_queues.remove(&parent.pid);
            continue;
        }
        let Some(observed_parent) = observed_parent else {
            continue;
        };
        let parent_pid = parent.pid;
        let refreshed_parent = parent.merge_observed(&observed_parent);
        ledger.insert(
            process_identity_key(&refreshed_parent.identity()),
            refreshed_parent.clone(),
        );
        frontier_set(frontier, refreshed_parent.clone());

        let mut queued_children = if let Some(queue) = child_queues.remove(&refreshed_parent.pid) {
            queue
        } else {
            if remaining_budget == 0 {
                continue;
            }
            remaining_budget -= 1;
            controller
                .child_pids_of(refreshed_parent.pid)
                .into_iter()
                .collect()
        };

        while !queued_children.is_empty() && remaining_budget > 0 {
            let Some(child_pid) = queued_children.pop_front() else {
                break;
            };
            remaining_budget -= 1;
            let Some(child) = controller.identity(child_pid) else {
                continue;
            };
            if child.ppid != parent_pid {
                continue;
            }
            let mut reserved_pid = frontier
                .iter()
                .find(|process| process.pid == child.pid)
                .cloned();
            let reserved_conflicts = reserved_pid
                .as_ref()
                .is_some_and(|reserved| !same_owned_posix_process_identity(reserved, Some(&child)));
            if reserved_conflicts {
                frontier_remove(frontier, child.pid);
                ledger.retain(|_, owned| owned.pid != child.pid);
                reserved_pid = None;
            }
            let owned = match reserved_pid {
                Some(reserved) => reserved.merge_observed(&child),
                None => AcpOwnedPosixProcess::from_identity(
                    &child,
                    refreshed_parent.executable.clone(),
                    refreshed_parent.start_time.clone(),
                ),
            };
            ledger.insert(process_identity_key(&child), owned.clone());
            frontier_set(frontier, owned);
        }
        if queued_children.is_empty() {
            child_queues.remove(&refreshed_parent.pid);
        } else {
            child_queues.insert(refreshed_parent.pid, queued_children);
        }
    }
    Ok(())
}

pub async fn observe_posix_ownership_ledger_continuously(
    state: Arc<Mutex<AcpPosixOwnershipState>>,
    controller: Arc<dyn AcpPosixProcessTreeController>,
    root_pid: i64,
) -> ! {
    loop {
        let started_at = Instant::now();
        let frontier_len = {
            let mut state = state.lock().await;
            let _ = observe_posix_ownership_ledger(
                &mut state,
                controller.as_ref(),
                root_pid,
                Some(CONTINUOUS_OBSERVATION_BUDGET),
            );
            state.frontier.len()
        };
        let target_interval: u64 = if frontier_len <= 32 {
            25
        } else if frontier_len <= 128 {
            50
        } else {
            100
        };
        let elapsed = u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
        let delay = target_interval.saturating_sub(elapsed).max(5);
        tokio::time::sleep(Duration::from_millis(delay)).await;
    }
}

fn process_depth(
    process: &AcpOwnedPosixProcess,
    ledger_by_pid: &HashMap<i64, AcpOwnedPosixProcess>,
) -> usize {
    let mut depth = 0;
    let mut current_pid = process.pid;
    let mut current_ppid = process.ppid;
    let mut seen = HashSet::new();
    while !seen.contains(&current_pid) {
        seen.insert(current_pid);
        let Some(parent) = ledger_by_pid.get(&current_ppid) else {
            break;
        };
        depth += 1;
        current_pid = parent.pid;
        current_ppid = parent.ppid;
    }
    depth
}

pub fn capture_posix_ownership_ledger(
    controller: &dyn AcpPosixProcessTreeController,
    ledger: &mut BTreeMap<String, AcpOwnedPosixProcess>,
    root_pid: i64,
    root: Option<&mut AcpPosixOwnershipRoot>,
    table: Option<&[AcpPosixProcessIdentity]>,
) -> Result<Vec<AcpPosixProcessIdentity>, AcpProcessGroupTerminationError> {
    let table = match table {
        Some(table) => table.to_vec(),
        None => controller.snapshot().map_err(|cause| {
            termination_error(
                format!("Failed to snapshot ACP process tree {root_pid}"),
                Some(cause),
            )
        })?,
    };
    let by_pid: HashMap<i64, AcpPosixProcessIdentity> = table
        .iter()
        .map(|process| (process.pid, process.clone()))
        .collect();
    let has_root = root.as_ref().is_some_and(|root| root.value.is_some())
        || ledger.values().any(|process| process.pid == root_pid);
    if !has_root {
        let Some(root_identity) = by_pid.get(&root_pid).cloned() else {
            return Err(root_exit_error(root_pid));
        };
        let parent = by_pid.get(&root_identity.ppid);
        let owned_root = AcpOwnedPosixProcess::from_identity(
            &root_identity,
            parent.and_then(|parent| parent.executable.clone()),
            parent.map_or_else(String::new, |parent| parent.start_time.clone()),
        );
        ledger.insert(process_identity_key(&root_identity), owned_root.clone());
        if let Some(root) = root {
            root.value = Some(owned_root);
        }
    }

    ledger.retain(|_, owned| {
        owned.pid == root_pid
            || by_pid
                .get(&owned.pid)
                .is_some_and(|live| same_owned_posix_process_identity(owned, Some(live)))
    });

    let mut children: HashMap<i64, Vec<AcpPosixProcessIdentity>> = HashMap::new();
    for process in &table {
        children
            .entry(process.ppid)
            .or_default()
            .push(process.clone());
    }
    let mut retained_by_pid: HashMap<i64, AcpOwnedPosixProcess> = ledger
        .values()
        .filter(|owned| {
            by_pid
                .get(&owned.pid)
                .is_some_and(|live| same_owned_posix_process_identity(owned, Some(live)))
        })
        .map(|owned| (owned.pid, owned.clone()))
        .collect();
    let mut pending: VecDeque<AcpOwnedPosixProcess> = ledger
        .values()
        .filter(|owned| {
            by_pid
                .get(&owned.pid)
                .is_some_and(|live| same_owned_posix_process_identity(owned, Some(live)))
        })
        .cloned()
        .collect();
    let mut visited = HashSet::new();
    while let Some(parent) = pending.pop_front() {
        if !visited.insert(parent.pid) {
            continue;
        }
        let Some(observed_parent) = by_pid.get(&parent.pid) else {
            continue;
        };
        if !same_owned_posix_process_identity(&parent, Some(observed_parent)) {
            continue;
        }
        let refreshed_parent = parent.merge_observed(observed_parent);
        ledger.insert(
            process_identity_key(&refreshed_parent.identity()),
            refreshed_parent.clone(),
        );
        let Some(siblings) = children.get(&refreshed_parent.pid) else {
            continue;
        };
        for process in siblings {
            let reserved_pid = retained_by_pid.get(&process.pid).cloned();
            if reserved_pid
                .as_ref()
                .is_some_and(|reserved| !same_owned_posix_process_identity(reserved, Some(process)))
            {
                continue;
            }
            let owned = match reserved_pid {
                Some(reserved) => reserved.merge_observed(process),
                None => AcpOwnedPosixProcess::from_identity(
                    process,
                    refreshed_parent.executable.clone(),
                    refreshed_parent.start_time.clone(),
                ),
            };
            ledger.insert(process_identity_key(process), owned.clone());
            retained_by_pid.insert(process.pid, owned.clone());
            pending.push_back(owned);
        }
    }
    Ok(table)
}

fn snapshot_process_table(
    controller: &dyn AcpPosixProcessTreeController,
    root_pid: i64,
) -> Result<Vec<AcpPosixProcessIdentity>, AcpProcessGroupTerminationError> {
    controller.snapshot().map_err(|cause| {
        termination_error(
            format!("Failed to snapshot ACP process tree {root_pid}"),
            Some(cause),
        )
    })
}

fn signal_process_tree_phase(
    controller: &dyn AcpPosixProcessTreeController,
    ledger: &mut BTreeMap<String, AcpOwnedPosixProcess>,
    root: Option<&mut AcpPosixOwnershipRoot>,
    root_pid: i64,
    signal: AcpPosixSignal,
    include_root: bool,
) -> Result<(), AcpProcessGroupTerminationError> {
    let table = snapshot_process_table(controller, root_pid)?;
    capture_posix_ownership_ledger(controller, ledger, root_pid, root, Some(&table))?;
    let by_pid: HashMap<i64, AcpPosixProcessIdentity> = table
        .iter()
        .map(|process| (process.pid, process.clone()))
        .collect();
    let current_pid = i64::from(std::process::id());
    let current = controller
        .identity(current_pid)
        .ok_or_else(|| termination_error("Cannot identify the current T3 process group", None))?;
    let mut ledger_by_pid: HashMap<i64, AcpOwnedPosixProcess> = ledger
        .values()
        .map(|process| (process.pid, process.clone()))
        .collect();
    let mut pending: Vec<AcpOwnedPosixProcess> = ledger
        .values()
        .filter(|candidate| {
            (include_root || candidate.pid != root_pid)
                && by_pid
                    .get(&candidate.pid)
                    .is_some_and(|live| same_owned_posix_process_identity(candidate, Some(live)))
        })
        .cloned()
        .collect();
    let mut retained_by_pid: HashMap<i64, AcpOwnedPosixProcess> = ledger
        .values()
        .filter(|owned| {
            by_pid
                .get(&owned.pid)
                .is_some_and(|live| same_owned_posix_process_identity(owned, Some(live)))
        })
        .map(|owned| (owned.pid, owned.clone()))
        .collect();
    let mut signalled = HashSet::new();

    while !pending.is_empty() {
        pending.sort_by(|left, right| {
            process_depth(right, &ledger_by_pid).cmp(&process_depth(left, &ledger_by_pid))
        });
        let candidate = pending.remove(0);
        if signalled.contains(&candidate.pid) {
            continue;
        }
        let observed = controller.identity(candidate.pid);
        let Some(observed) = observed else {
            continue;
        };
        if candidate.pid <= 1
            || candidate.pid == current_pid
            || observed.pgid == current.pgid
            || observed.sid == current.sid
            || !same_owned_posix_process_identity(&candidate, Some(&observed))
        {
            continue;
        }

        for child in controller.children_of(candidate.pid) {
            if child.ppid != candidate.pid {
                continue;
            }
            let reserved_pid = retained_by_pid.get(&child.pid).cloned();
            if reserved_pid
                .as_ref()
                .is_some_and(|reserved| !same_owned_posix_process_identity(reserved, Some(&child)))
            {
                continue;
            }
            let owned = match reserved_pid {
                Some(reserved) => reserved.merge_observed(&child),
                None => AcpOwnedPosixProcess::from_identity(
                    &child,
                    observed.executable.clone(),
                    observed.start_time.clone(),
                ),
            };
            ledger.insert(process_identity_key(&child), owned.clone());
            ledger_by_pid.insert(child.pid, owned.clone());
            retained_by_pid.insert(child.pid, owned.clone());
            if (include_root || child.pid != root_pid) && !signalled.contains(&child.pid) {
                let live = controller.identity(child.pid);
                if same_owned_posix_process_identity(&owned, live.as_ref()) {
                    pending.push(owned);
                }
            }
        }

        match controller.signal_process(candidate.pid, signal) {
            Ok(()) => {
                signalled.insert(candidate.pid);
            }
            Err(cause) => {
                let observed_after = controller.identity(candidate.pid);
                if same_owned_posix_process_identity(&candidate, observed_after.as_ref()) {
                    return Err(termination_error(
                        format!("Failed to signal ACP process {}", candidate.pid),
                        Some(cause),
                    ));
                }
            }
        }
    }
    Ok(())
}

pub async fn terminate_posix_owned_process_tree(
    controller: &dyn AcpPosixProcessTreeController,
    root_pid: i64,
    ledger: Option<&mut BTreeMap<String, AcpOwnedPosixProcess>>,
    mut root: Option<&mut AcpPosixOwnershipRoot>,
    discovery_passes: Option<usize>,
    grace: Option<Duration>,
) -> Result<(), AcpProcessGroupTerminationError> {
    let mut fallback_ledger = BTreeMap::new();
    let ledger = ledger.unwrap_or(&mut fallback_ledger);
    let passes = discovery_passes
        .unwrap_or(DEFAULT_DISCOVERY_PASSES)
        .clamp(2, 8);
    for _ in 0..passes {
        signal_process_tree_phase(
            controller,
            ledger,
            root.as_deref_mut(),
            root_pid,
            AcpPosixSignal::Term,
            false,
        )?;
        tokio::time::sleep(PASS_INTERVAL).await;
    }
    signal_process_tree_phase(
        controller,
        ledger,
        root.as_deref_mut(),
        root_pid,
        AcpPosixSignal::Term,
        true,
    )?;
    let grace = grace.unwrap_or(DEFAULT_GRACE);
    if !grace.is_zero() {
        tokio::time::sleep(grace).await;
    }
    for _ in 0..passes {
        signal_process_tree_phase(
            controller,
            ledger,
            root.as_deref_mut(),
            root_pid,
            AcpPosixSignal::Kill,
            true,
        )?;
        tokio::time::sleep(PASS_INTERVAL).await;
    }

    let final_table = snapshot_process_table(controller, root_pid)?;
    capture_posix_ownership_ledger(controller, ledger, root_pid, root, Some(&final_table))?;
    let survivors: HashMap<i64, AcpPosixProcessIdentity> = final_table
        .into_iter()
        .map(|process| (process.pid, process))
        .collect();
    let mut residual_pids = Vec::new();
    for owned in ledger.values() {
        let Some(observed) = survivors.get(&owned.pid) else {
            continue;
        };
        if same_owned_posix_process_identity(owned, Some(observed))
            && !posix_process_is_zombie(observed)
        {
            residual_pids.push(owned.pid);
        }
    }
    if !residual_pids.is_empty() {
        let pids = residual_pids
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        return Err(termination_error(
            format!("ACP process tree {root_pid} retained owned processes: {pids}"),
            None,
        ));
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::collections::HashMap;
    use std::io;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use super::*;

    type OnProcess =
        Box<dyn Fn(&mut HashMap<i64, AcpPosixProcessIdentity>, i64, AcpPosixSignal) + Send + Sync>;

    struct FixtureController {
        child_list_reads: AtomicUsize,
        identity_calls: AtomicUsize,
        on_process: Mutex<Option<OnProcess>>,
        processes: Mutex<HashMap<i64, AcpPosixProcessIdentity>>,
        signals: Mutex<Vec<String>>,
        snapshot_calls: AtomicUsize,
    }

    impl FixtureController {
        fn new(processes: impl IntoIterator<Item = AcpPosixProcessIdentity>) -> Self {
            Self::from_parts(processes, None)
        }

        fn with_on_process(
            processes: impl IntoIterator<Item = AcpPosixProcessIdentity>,
            on_process: impl Fn(&mut HashMap<i64, AcpPosixProcessIdentity>, i64, AcpPosixSignal)
            + Send
            + Sync
            + 'static,
        ) -> Self {
            Self::from_parts(processes, Some(Box::new(on_process)))
        }

        fn from_parts(
            processes: impl IntoIterator<Item = AcpPosixProcessIdentity>,
            on_process: Option<OnProcess>,
        ) -> Self {
            Self {
                child_list_reads: AtomicUsize::new(0),
                identity_calls: AtomicUsize::new(0),
                on_process: Mutex::new(on_process),
                processes: Mutex::new(
                    processes
                        .into_iter()
                        .map(|process| (process.pid, process))
                        .collect(),
                ),
                signals: Mutex::new(Vec::new()),
                snapshot_calls: AtomicUsize::new(0),
            }
        }

        fn child_list_reads(&self) -> usize {
            self.child_list_reads.load(Ordering::SeqCst)
        }

        fn contains_process(&self, pid: i64) -> bool {
            self.processes.lock().unwrap().contains_key(&pid)
        }

        fn identity_calls(&self) -> usize {
            self.identity_calls.load(Ordering::SeqCst)
        }

        fn process(&self, pid: i64) -> Option<AcpPosixProcessIdentity> {
            self.processes.lock().unwrap().get(&pid).cloned()
        }

        fn reset_counts(&self) {
            self.child_list_reads.store(0, Ordering::SeqCst);
            self.identity_calls.store(0, Ordering::SeqCst);
            self.snapshot_calls.store(0, Ordering::SeqCst);
        }

        fn signals(&self) -> Vec<String> {
            self.signals.lock().unwrap().clone()
        }

        fn signals_for(&self, pid: i64) -> Vec<String> {
            let prefix = format!("process:{pid}:");
            self.signals()
                .into_iter()
                .filter(|entry| entry.starts_with(&prefix))
                .collect()
        }

        fn snapshot_calls(&self) -> usize {
            self.snapshot_calls.load(Ordering::SeqCst)
        }
    }

    impl AcpPosixProcessTreeController for FixtureController {
        fn child_pids_of(&self, pid: i64) -> Vec<i64> {
            self.child_list_reads.fetch_add(1, Ordering::SeqCst);
            let processes = self.processes.lock().unwrap();
            let mut pids = processes
                .values()
                .filter(|process| process.ppid == pid)
                .map(|process| process.pid)
                .collect::<Vec<_>>();
            pids.sort_unstable();
            pids
        }

        fn children_of(&self, pid: i64) -> Vec<AcpPosixProcessIdentity> {
            let processes = self.processes.lock().unwrap();
            let mut children = processes
                .values()
                .filter(|process| process.ppid == pid)
                .cloned()
                .collect::<Vec<_>>();
            children.sort_by_key(|process| process.pid);
            children
        }

        fn identity(&self, pid: i64) -> Option<AcpPosixProcessIdentity> {
            self.identity_calls.fetch_add(1, Ordering::SeqCst);
            self.processes.lock().unwrap().get(&pid).cloned()
        }

        fn snapshot(&self) -> Result<Vec<AcpPosixProcessIdentity>, String> {
            self.snapshot_calls.fetch_add(1, Ordering::SeqCst);
            let mut processes = self
                .processes
                .lock()
                .unwrap()
                .values()
                .cloned()
                .collect::<Vec<_>>();
            processes.sort_by_key(|process| process.pid);
            Ok(processes)
        }

        fn signal_process(&self, pid: i64, signal: AcpPosixSignal) -> Result<(), String> {
            self.signals
                .lock()
                .unwrap()
                .push(format!("process:{pid}:{}", signal.as_str()));
            let mut processes = self.processes.lock().unwrap();
            if let Some(on_process) = self.on_process.lock().unwrap().as_ref() {
                on_process(&mut processes, pid, signal);
            } else {
                processes.remove(&pid);
            }
            Ok(())
        }
    }

    struct SnapshotController<'a> {
        inner: &'a FixtureController,
        late_child: AcpPosixProcessIdentity,
        snapshot_calls: AtomicUsize,
    }

    impl<'a> SnapshotController<'a> {
        fn new(inner: &'a FixtureController, late_child: AcpPosixProcessIdentity) -> Self {
            Self {
                inner,
                late_child,
                snapshot_calls: AtomicUsize::new(0),
            }
        }

        fn snapshot_calls(&self) -> usize {
            self.snapshot_calls.load(Ordering::SeqCst)
        }
    }

    impl AcpPosixProcessTreeController for SnapshotController<'_> {
        fn child_pids_of(&self, pid: i64) -> Vec<i64> {
            self.inner.child_pids_of(pid)
        }

        fn children_of(&self, pid: i64) -> Vec<AcpPosixProcessIdentity> {
            self.inner.children_of(pid)
        }

        fn identity(&self, pid: i64) -> Option<AcpPosixProcessIdentity> {
            self.inner.identity(pid)
        }

        fn snapshot(&self) -> Result<Vec<AcpPosixProcessIdentity>, String> {
            let call = self.snapshot_calls.fetch_add(1, Ordering::SeqCst) + 1;
            if call == 6 {
                self.inner
                    .processes
                    .lock()
                    .unwrap()
                    .insert(self.late_child.pid, self.late_child.clone());
            }
            self.inner.snapshot()
        }

        fn signal_process(&self, pid: i64, signal: AcpPosixSignal) -> Result<(), String> {
            self.inner.signal_process(pid, signal)
        }
    }

    struct MockLease {
        contains: bool,
    }

    impl AcpLinuxCgroupLease for MockLease {
        fn contains(&self, _pid: i64) -> bool {
            self.contains
        }

        fn exists(&self) -> bool {
            true
        }

        fn path(&self) -> &str {
            "/test/t3-acp-root"
        }

        fn relative_path(&self) -> &str {
            "t3-acp-root"
        }

        fn kill(&self) -> io::Result<()> {
            Ok(())
        }

        fn populated(&self) -> io::Result<bool> {
            Ok(!self.contains)
        }

        fn remove(&self) -> io::Result<()> {
            Ok(())
        }
    }

    fn identity(
        pid: i64,
        ppid: i64,
        pgid: i64,
        sid: i64,
        start_time: &str,
        state: Option<&str>,
    ) -> AcpPosixProcessIdentity {
        AcpPosixProcessIdentity {
            executable: Some(format!("/proc/{pid}/exe")),
            pgid,
            pid,
            ppid,
            sid,
            state: state.map(str::to_owned),
            start_time: start_time.to_owned(),
        }
    }

    fn basic_identity(pid: i64, ppid: i64, pgid: i64, sid: i64) -> AcpPosixProcessIdentity {
        identity(pid, ppid, pgid, sid, &pid.to_string(), Some("S"))
    }

    fn owned_from(
        process: &AcpPosixProcessIdentity,
        parent: &AcpPosixProcessIdentity,
    ) -> AcpOwnedPosixProcess {
        AcpOwnedPosixProcess::from_identity(
            process,
            parent.executable.clone(),
            parent.start_time.clone(),
        )
    }

    fn server_process() -> AcpPosixProcessIdentity {
        let current = i64::from(std::process::id());
        identity(current, 1, current, current, "server", Some("S"))
    }

    #[test]
    fn signal_linux_cgroup_root_term_requires_exact_root_identity_and_membership() {
        let server = server_process();
        let root_identity = basic_identity(100, server.pid, 100, 100);
        let root = root_identity.clone();
        let owned_root = owned_from(&root_identity, &server);
        let state_root = AcpPosixOwnershipRoot {
            capture_attempted: true,
            value: Some(owned_root),
        };
        let fixture = FixtureController::new([server.clone(), root_identity]);
        signal_linux_cgroup_root_term(&fixture, &MockLease { contains: true }, &state_root);
        assert_eq!(fixture.signals(), vec!["process:100:SIGTERM".to_owned()]);

        let reused = identity(100, server.pid, 100, 100, "reused", Some("S"));
        let fixture = FixtureController::new([server.clone(), reused]);
        signal_linux_cgroup_root_term(&fixture, &MockLease { contains: true }, &state_root);
        assert!(fixture.signals().is_empty());

        let fixture = FixtureController::new([server, root]);
        signal_linux_cgroup_root_term(&fixture, &MockLease { contains: false }, &state_root);
        assert!(fixture.signals().is_empty());
    }

    #[tokio::test]
    async fn owned_identity_survives_fork_before_exec_and_tracks_executable() {
        let server = server_process();
        let root = basic_identity(100, server.pid, 100, 100);
        let mut before_exec = basic_identity(110, 100, 110, 110);
        before_exec.executable = Some("/provider/fork".to_owned());
        let fixture = FixtureController::new([server, root, before_exec]);
        let mut state = AcpPosixOwnershipState::default();

        observe_posix_ownership_ledger(&mut state, &fixture, 100, None).unwrap();
        fixture
            .processes
            .lock()
            .unwrap()
            .get_mut(&110)
            .unwrap()
            .executable = Some("/usr/bin/bash".to_owned());
        observe_posix_ownership_ledger(&mut state, &fixture, 100, None).unwrap();
        assert_eq!(
            state
                .ledger
                .values()
                .find(|owned| owned.pid == 110)
                .and_then(|owned| owned.executable.as_deref()),
            Some("/usr/bin/bash")
        );

        terminate_posix_owned_process_tree(
            &fixture,
            100,
            Some(&mut state.ledger),
            Some(&mut state.root),
            None,
            Some(Duration::ZERO),
        )
        .await
        .unwrap();
        assert!(
            fixture
                .signals()
                .iter()
                .any(|signal| signal == "process:110:SIGTERM")
        );
        assert!(!fixture.contains_process(110));
    }

    #[tokio::test]
    async fn failed_initial_root_capture_never_adopts_replacement() {
        let fixture = FixtureController::new([server_process()]);
        let mut state = AcpPosixOwnershipState::default();
        let first = observe_posix_ownership_ledger(&mut state, &fixture, 100, None)
            .expect_err("missing root must fail capture");
        assert_eq!(
            first.detail,
            "ACP process 100 exited before its ownership ledger was captured"
        );
        assert!(state.root.capture_attempted);
        assert!(state.root.value.is_none());

        fixture
            .processes
            .lock()
            .unwrap()
            .insert(100, basic_identity(100, 1, 100, 100));
        let second = observe_posix_ownership_ledger(&mut state, &fixture, 100, None)
            .expect_err("replacement root must not be adopted");
        assert_eq!(second.detail, first.detail);
        assert!(state.ledger.is_empty());
        assert!(state.root.value.is_none());
    }

    #[tokio::test]
    async fn rotates_live_parent_frontier_without_scanning_retained_tombstones() {
        let current_pid = i64::from(std::process::id());
        let parent_base = if current_pid < 500_000 {
            500_000
        } else {
            1_000
        };
        let server = server_process();
        let root = basic_identity(100, server.pid, 100, 100);
        let fixture = FixtureController::new([server, root.clone()]);
        let mut state = AcpPosixOwnershipState::default();
        for index in 0..5_000 {
            let pid = 100_000 + index;
            let tombstone = basic_identity(pid, 1, pid, pid);
            state.ledger.insert(
                process_identity_key(&tombstone),
                AcpOwnedPosixProcess::from_identity(&tombstone, None, String::new()),
            );
        }
        observe_posix_ownership_ledger(&mut state, &fixture, 100, None).unwrap();

        let parents = (0..130)
            .map(|index| {
                let pid = parent_base + index;
                basic_identity(pid, 100, pid, pid)
            })
            .collect::<Vec<_>>();
        for parent in &parents {
            fixture
                .processes
                .lock()
                .unwrap()
                .insert(parent.pid, parent.clone());
            let child = basic_identity(parent.pid + 10_000, parent.pid, parent.pid, parent.pid);
            fixture.processes.lock().unwrap().insert(child.pid, child);
        }
        let all_children_owned = |state: &AcpPosixOwnershipState| {
            parents.iter().all(|parent| {
                state
                    .ledger
                    .values()
                    .any(|owned| owned.pid == parent.pid + 10_000)
            })
        };
        let mut passes = 0;
        while !all_children_owned(&state) && passes < 40 {
            fixture.reset_counts();
            observe_posix_ownership_ledger(&mut state, &fixture, 100, Some(64)).unwrap();
            let work = fixture.identity_calls() + fixture.child_list_reads();
            assert!(work <= 64, "pass {passes} performed {work} reads");
            passes += 1;
        }
        assert!(all_children_owned(&state));
        assert!(passes > 2);

        terminate_posix_owned_process_tree(
            &fixture,
            100,
            Some(&mut state.ledger),
            Some(&mut state.root),
            None,
            Some(Duration::ZERO),
        )
        .await
        .unwrap();
        assert_eq!(fixture.snapshot_calls(), 10);
        assert_eq!(fixture.processes.lock().unwrap().len(), 1);
        assert!(fixture.contains_process(server_pid(&fixture)));
    }

    fn server_pid(fixture: &FixtureController) -> i64 {
        fixture
            .processes
            .lock()
            .unwrap()
            .values()
            .find(|process| process.start_time == "server")
            .map(|process| process.pid)
            .expect("server fixture process must exist")
    }

    #[tokio::test]
    async fn terminates_nested_owned_groups_bottom_up_and_catches_term_fork_race() {
        let server = server_process();
        let root = basic_identity(100, server.pid, 100, 100);
        let forked = Arc::new(AtomicBool::new(false));
        let forked_in_callback = Arc::clone(&forked);
        let fixture = FixtureController::with_on_process(
            [
                server,
                root,
                basic_identity(110, 100, 110, 110),
                basic_identity(115, 110, 115, 115),
                basic_identity(120, 110, 120, 120),
                basic_identity(121, 120, 121, 121),
            ],
            move |processes, pid, signal| {
                if signal == AcpPosixSignal::Term
                    && pid == 121
                    && !forked_in_callback.swap(true, Ordering::SeqCst)
                {
                    processes.insert(122, basic_identity(122, 110, 122, 122));
                }
                processes.remove(&pid);
            },
        );

        terminate_posix_owned_process_tree(&fixture, 100, None, None, None, Some(Duration::ZERO))
            .await
            .unwrap();

        assert!(forked.load(Ordering::SeqCst));
        assert!(!fixture.contains_process(100));
        assert!(!fixture.contains_process(122));
        let signals = fixture.signals();
        let position = |needle: &str| {
            signals
                .iter()
                .position(|signal| signal == needle)
                .expect("expected signal must be recorded")
        };
        assert!(position("process:121:SIGTERM") < position("process:120:SIGTERM"));
        assert!(position("process:115:SIGTERM") < position("process:110:SIGTERM"));
    }

    #[tokio::test]
    async fn signals_exact_owned_pids_when_group_members_are_unknown_and_leader_is_gone() {
        let server = server_process();
        let root = basic_identity(100, server.pid, 100, 100);
        let unrelated = basic_identity(999, 1, 110, 110);
        let fixture = FixtureController::with_on_process(
            [
                server,
                root,
                basic_identity(110, 100, 110, 110),
                basic_identity(111, 110, 110, 110),
                unrelated.clone(),
            ],
            |processes, pid, _signal| {
                processes.remove(&pid);
                if pid == 111 {
                    processes.remove(&110);
                }
            },
        );

        terminate_posix_owned_process_tree(&fixture, 100, None, None, None, Some(Duration::ZERO))
            .await
            .unwrap();

        assert!(
            fixture
                .signals()
                .iter()
                .any(|signal| signal == "process:111:SIGTERM")
        );
        assert_eq!(fixture.process(999), Some(unrelated));
    }

    #[tokio::test]
    async fn readmits_reused_still_owned_child_and_never_signals_current_session() {
        let server = server_process();
        let current_pid = server.pid;
        let root = basic_identity(100, server.pid, 100, 100);
        let reused = identity(110, 100, 110, 110, "reused", Some("S"));
        let reused_in_callback = reused.clone();
        let fixture = FixtureController::with_on_process(
            [
                server,
                root,
                basic_identity(110, 100, 110, 110),
                basic_identity(120, 100, 120, current_pid),
            ],
            move |processes, pid, _signal| {
                if pid == 110 {
                    processes.insert(110, reused_in_callback.clone());
                } else {
                    processes.remove(&pid);
                }
            },
        );

        let error = terminate_posix_owned_process_tree(
            &fixture,
            100,
            None,
            None,
            None,
            Some(Duration::ZERO),
        )
        .await
        .expect_err("reused live child should remain a survivor");
        assert!(
            error
                .detail
                .contains("ACP process tree 100 retained owned processes:")
        );
        assert_eq!(fixture.process(110), Some(reused));
        assert!(!fixture.signals_for(110).is_empty());
        assert!(fixture.signals_for(120).is_empty());
    }

    #[tokio::test]
    async fn ignores_zombie_children_in_final_residual_check() {
        assert!(posix_process_is_zombie(&identity(
            1,
            0,
            1,
            1,
            "z",
            Some("Z")
        )));
        assert!(!posix_process_is_zombie(&identity(
            1,
            0,
            1,
            1,
            "s",
            Some("S")
        )));
        assert!(!posix_process_is_zombie(&identity(
            1, 0, 1, 1, "none", None
        )));

        let server = server_process();
        let root = basic_identity(100, server.pid, 100, 100);
        let fixture = FixtureController::with_on_process(
            [server, root, basic_identity(110, 100, 110, 110)],
            |processes, pid, _signal| {
                if let Some(process) = processes.get_mut(&pid) {
                    process.state = Some("Z".to_owned());
                }
            },
        );

        terminate_posix_owned_process_tree(&fixture, 100, None, None, None, Some(Duration::ZERO))
            .await
            .unwrap();
        assert_eq!(
            fixture.process(100).and_then(|process| process.state),
            Some("Z".to_owned())
        );
        assert_eq!(
            fixture.process(110).and_then(|process| process.state),
            Some("Z".to_owned())
        );
    }

    #[test]
    fn admits_live_child_after_free_pid_was_previously_reserved_by_dead_entry() {
        let server = server_process();
        let root = basic_identity(100, server.pid, 100, 100);
        let stale_child = identity(200, 100, 200, 200, "stale-child", Some("S"));
        let live_child = identity(200, 100, 200, 200, "live-child", Some("S"));
        let mut ledger = BTreeMap::new();
        ledger.insert(process_identity_key(&root), owned_from(&root, &server));
        ledger.insert(
            process_identity_key(&stale_child),
            owned_from(&stale_child, &root),
        );

        let fixture = FixtureController::new([server.clone(), root.clone()]);
        capture_posix_ownership_ledger(
            &fixture,
            &mut ledger,
            100,
            None,
            Some(std::slice::from_ref(&root)),
        )
        .unwrap();
        assert!(!ledger.values().any(|owned| owned.pid == 200));

        let fixture = FixtureController::new([server, root.clone(), live_child.clone()]);
        capture_posix_ownership_ledger(&fixture, &mut ledger, 100, None, Some(&[root, live_child]))
            .unwrap();
        let admitted = ledger
            .values()
            .find(|owned| owned.pid == 200)
            .expect("live child must be admitted under freed pid");
        assert_eq!(admitted.start_time, "live-child");
        assert_eq!(admitted.ppid, 100);
    }

    #[tokio::test]
    async fn signals_children_forked_under_still_live_parent_in_same_pass() {
        let server = server_process();
        let root = basic_identity(100, server.pid, 100, 100);
        let forked = Arc::new(AtomicBool::new(false));
        let forked_in_callback = Arc::clone(&forked);
        let fixture = FixtureController::with_on_process(
            [
                server,
                root,
                basic_identity(110, 100, 110, 110),
                basic_identity(111, 110, 111, 111),
            ],
            move |processes, pid, _signal| {
                if pid == 111 && !forked_in_callback.swap(true, Ordering::SeqCst) {
                    processes.insert(112, basic_identity(112, 110, 112, 112));
                }
                processes.remove(&pid);
            },
        );

        terminate_posix_owned_process_tree(&fixture, 100, None, None, None, Some(Duration::ZERO))
            .await
            .unwrap();

        assert!(forked.load(Ordering::SeqCst));
        assert!(!fixture.contains_process(112));
        assert!(
            fixture
                .signals()
                .iter()
                .any(|signal| signal == "process:112:SIGTERM")
        );
    }

    #[tokio::test]
    async fn detects_owned_child_first_observed_in_final_survivor_snapshot() {
        let server = server_process();
        let root = basic_identity(100, server.pid, 100, 100);
        let fixture = FixtureController::with_on_process(
            [server, root, basic_identity(110, 100, 110, 110)],
            |processes, pid, _signal| {
                if pid != 110 {
                    processes.remove(&pid);
                }
            },
        );
        let controller = SnapshotController::new(&fixture, basic_identity(111, 110, 111, 111));

        let error = terminate_posix_owned_process_tree(
            &controller,
            100,
            None,
            None,
            Some(2),
            Some(Duration::ZERO),
        )
        .await
        .expect_err("late owned child must be reported");
        assert!(error.detail.ends_with("retained owned processes: 110, 111"));
        assert_eq!(controller.snapshot_calls(), 6);
    }

    #[tokio::test]
    async fn retains_owned_ledger_across_root_exit_and_retry() {
        let server = server_process();
        let root = basic_identity(100, server.pid, 100, 100);
        let ignore_signals = Arc::new(AtomicBool::new(true));
        let ignore_in_callback = Arc::clone(&ignore_signals);
        let fixture = FixtureController::with_on_process(
            [
                server,
                root,
                basic_identity(110, 100, 110, 110),
                basic_identity(111, 110, 111, 111),
            ],
            move |processes, pid, _signal| {
                if ignore_in_callback.load(Ordering::SeqCst) {
                    if pid == 100 {
                        processes.remove(&100);
                    }
                } else {
                    processes.remove(&pid);
                }
            },
        );
        let mut state = AcpPosixOwnershipState::default();
        observe_posix_ownership_ledger(&mut state, &fixture, 100, None).unwrap();

        let first = terminate_posix_owned_process_tree(
            &fixture,
            100,
            Some(&mut state.ledger),
            Some(&mut state.root),
            None,
            Some(Duration::ZERO),
        )
        .await;
        assert!(first.is_err());
        assert!(!fixture.contains_process(100));
        assert!(fixture.contains_process(111));

        fixture
            .processes
            .lock()
            .unwrap()
            .insert(112, basic_identity(112, 110, 110, 110));
        observe_posix_ownership_ledger(&mut state, &fixture, 100, None).unwrap();
        ignore_signals.store(false, Ordering::SeqCst);
        terminate_posix_owned_process_tree(
            &fixture,
            100,
            Some(&mut state.ledger),
            Some(&mut state.root),
            None,
            Some(Duration::ZERO),
        )
        .await
        .unwrap();

        assert!(!fixture.contains_process(110));
        assert!(!fixture.contains_process(111));
        assert!(!fixture.contains_process(112));
    }

    #[test]
    fn unsupported_platform_is_refused_closed() {
        let error = make_posix_process_tree_controller("freebsd")
            .err()
            .expect("freebsd must be unsupported");
        assert_eq!(
            error.detail,
            "Detached ACP descendant ownership is unsupported on freebsd"
        );
    }

    #[test]
    fn linux_controller_factory_is_supported() {
        assert!(make_posix_process_tree_controller("linux").is_ok());
    }

    #[test]
    fn macos_controller_factory_is_supported() {
        assert!(make_posix_process_tree_controller("darwin").is_ok());
    }

    #[test]
    fn parses_mac_ps_line_with_spaced_start_time() {
        let identity =
            parse_mac_process_line("  123   1 123 123 S Thu Jan  1 00:00:00 2026 /usr/bin/sleep")
                .unwrap();
        assert_eq!(identity.pid, 123);
        assert_eq!(identity.ppid, 1);
        assert_eq!(identity.pgid, 123);
        assert_eq!(identity.sid, 123);
        assert_eq!(identity.state.as_deref(), Some("S"));
        assert_eq!(identity.start_time, "Thu Jan 1 00:00:00 2026");
        assert_eq!(identity.executable.as_deref(), Some("/usr/bin/sleep"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_controller_snapshots_current_process() {
        let controller = make_posix_process_tree_controller("linux").unwrap();
        let current_pid = i64::from(std::process::id());
        let snapshot = controller.snapshot().unwrap();
        assert!(snapshot.iter().any(|process| process.pid == current_pid));
    }

    #[test]
    fn parses_proc_stat_with_parentheses_in_command_name() {
        let fields = [
            "S", "7", "8", "9", "0", "0", "0", "0", "0", "0", "0", "0", "0", "0", "0", "0", "0",
            "0", "0", "4242",
        ];
        let stat = format!("123 (a) b) {}\n", fields.join(" "));
        let parsed = parse_linux_process_stat(123, &stat, Some("/proc/123/exe".to_owned()))
            .expect("stat must parse");
        assert_eq!(parsed.pid, 123);
        assert_eq!(parsed.ppid, 7);
        assert_eq!(parsed.pgid, 8);
        assert_eq!(parsed.sid, 9);
        assert_eq!(parsed.state.as_deref(), Some("S"));
        assert_eq!(parsed.start_time, "4242");
        assert_eq!(parsed.executable.as_deref(), Some("/proc/123/exe"));
        assert!(parse_linux_process_stat(123, "malformed", None).is_none());
    }

    #[test]
    fn refuses_unsafe_signal_targets_without_spawning_kill() {
        assert!(signal_linux_process(0, AcpPosixSignal::Term).is_err());
        assert!(signal_linux_process(1, AcpPosixSignal::Kill).is_err());
        assert!(signal_linux_process(MAX_SAFE_INTEGER + 1, AcpPosixSignal::Term).is_err());
    }

    #[test]
    fn parses_process_identity_keys_and_equality() {
        let first = basic_identity(42, 1, 42, 42);
        let mut second = first.clone();
        second.start_time = "43".to_owned();
        assert_eq!(process_identity_key(&first), "42:42");
        assert!(same_posix_process_identity(&first, Some(&first)));
        assert!(!same_posix_process_identity(&first, Some(&second)));
        assert!(!same_posix_process_identity(&first, None));
        assert!(is_positive_decimal("42"));
        assert!(!is_positive_decimal("0"));
        assert!(!is_positive_decimal("042"));
        assert!(!is_positive_decimal("abc"));

        let posix_error =
            signal_linux_process(0, AcpPosixSignal::Term).expect_err("pid zero must be refused");
        assert!(posix_error.contains("Refusing to signal ACP process 0"));
    }
}
