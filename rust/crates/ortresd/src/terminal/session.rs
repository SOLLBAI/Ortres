//! The state of one terminal session and the rules of `terminal/Manager.ts` that need no process,
//! file or clock of their own.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde_json::{Map, Value, json};

use crate::terminal_history::{BoundedHistory, PersistenceCursor, PersistenceUpdate};
use crate::terminal_sanitize::sanitize_history_chunk;
use crate::terminal_wire::{SessionView, snapshot_json, summary_json, wire_label};

pub const DEFAULT_OPEN_COLS: u16 = 120;
pub const DEFAULT_OPEN_ROWS: u16 = 30;

/// `TerminalError`, as `packages/contracts/src/terminal.ts` encodes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalError {
    CwdNotFound {
        cwd: String,
    },
    CwdNotDirectory {
        cwd: String,
    },
    CwdStat {
        cwd: String,
        cause: String,
    },
    History {
        operation: &'static str,
        thread_id: String,
        terminal_id: String,
        cause: String,
    },
    SessionLookup {
        thread_id: String,
        terminal_id: String,
    },
    NotRunning {
        thread_id: String,
        terminal_id: String,
    },
    ProviderInstanceNotFound {
        provider_instance_id: String,
    },
    ProviderEnvironment {
        provider_instance_id: String,
        cause: String,
    },
    Write {
        thread_id: String,
        terminal_id: String,
        pid: u32,
        cause: String,
    },
    Resize {
        thread_id: String,
        terminal_id: String,
        pid: u32,
        cols: u16,
        rows: u16,
        cause: String,
    },
    /// Something the host needs could not be had. It has no wire form of its own: a handler
    /// reports it as a defect with this text.
    Unavailable(String),
}

fn defect(cause: &str) -> Value {
    json!({ "name": "Error", "message": cause })
}

impl TerminalError {
    pub fn to_wire(&self) -> Value {
        match self {
            Self::CwdNotFound { cwd } => json!({ "_tag": "TerminalCwdNotFoundError", "cwd": cwd }),
            Self::CwdNotDirectory { cwd } => {
                json!({ "_tag": "TerminalCwdNotDirectoryError", "cwd": cwd })
            }
            Self::CwdStat { cwd, cause } => {
                json!({ "_tag": "TerminalCwdStatError", "cwd": cwd, "cause": defect(cause) })
            }
            Self::History {
                operation,
                thread_id,
                terminal_id,
                cause,
            } => json!({
                "_tag": "TerminalHistoryError", "operation": operation,
                "threadId": thread_id, "terminalId": terminal_id, "cause": defect(cause),
            }),
            Self::SessionLookup {
                thread_id,
                terminal_id,
            } => json!({
                "_tag": "TerminalSessionLookupError",
                "threadId": thread_id, "terminalId": terminal_id,
            }),
            Self::NotRunning {
                thread_id,
                terminal_id,
            } => json!({
                "_tag": "TerminalNotRunningError",
                "threadId": thread_id, "terminalId": terminal_id,
            }),
            Self::ProviderInstanceNotFound {
                provider_instance_id,
            } => json!({
                "_tag": "TerminalProviderInstanceNotFoundError",
                "providerInstanceId": provider_instance_id,
            }),
            Self::ProviderEnvironment {
                provider_instance_id,
                cause,
            } => json!({
                "_tag": "TerminalProviderEnvironmentError",
                "providerInstanceId": provider_instance_id, "cause": defect(cause),
            }),
            Self::Write {
                thread_id,
                terminal_id,
                pid,
                cause,
            } => json!({
                "_tag": "TerminalWriteError", "threadId": thread_id, "terminalId": terminal_id,
                "terminalPid": pid, "cause": defect(cause),
            }),
            Self::Resize {
                thread_id,
                terminal_id,
                pid,
                cols,
                rows,
                cause,
            } => json!({
                "_tag": "TerminalResizeError", "threadId": thread_id, "terminalId": terminal_id,
                "terminalPid": pid, "cols": cols, "rows": rows, "cause": defect(cause),
            }),
            Self::Unavailable(cause) => defect(cause),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OpenInput {
    pub thread_id: String,
    pub terminal_id: String,
    pub cwd: String,
    /// `None` keeps the session's; `Some(None)` clears it.
    pub worktree_path: Option<Option<String>>,
    pub cols: Option<u16>,
    pub rows: Option<u16>,
    pub env: Option<Vec<(String, String)>>,
    pub provider_instance_id: Option<String>,
    pub stop_on_settle: Option<bool>,
    /// The folder is in the thread's own worktree, which can be restored. Not from the client.
    pub restorable: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AttachInput {
    pub thread_id: String,
    pub terminal_id: String,
    pub cwd: Option<String>,
    pub worktree_path: Option<Option<String>>,
    pub cols: Option<u16>,
    pub rows: Option<u16>,
    pub env: Option<Vec<(String, String)>>,
    pub provider_instance_id: Option<String>,
    pub stop_on_settle: Option<bool>,
    pub restart_if_not_running: bool,
    pub resume: bool,
    /// As in `OpenInput`.
    pub restorable: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WriteInput {
    pub thread_id: String,
    pub terminal_id: String,
    pub data: String,
    pub binary: bool,
    pub reply: bool,
}

fn string_field(value: &Value, key: &str) -> Option<String> {
    value.get(key)?.as_str().map(str::to_owned)
}

fn number_field(value: &Value, key: &str) -> Option<u16> {
    u16::try_from(value.get(key)?.as_u64()?).ok()
}

impl AttachInput {
    /// From a payload the RPC schema accepted.
    pub fn from_json(value: &Value) -> Option<Self> {
        Some(Self {
            thread_id: string_field(value, "threadId")?,
            terminal_id: string_field(value, "terminalId")?,
            cwd: string_field(value, "cwd"),
            worktree_path: (value.get("worktreePath")).map(|path| path.as_str().map(str::to_owned)),
            cols: number_field(value, "cols"),
            rows: number_field(value, "rows"),
            env: value.get("env").and_then(Value::as_object).map(|env| {
                (env.iter())
                    .filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_owned())))
                    .collect()
            }),
            provider_instance_id: string_field(value, "providerInstanceId"),
            stop_on_settle: value.get("stopOnSettle").and_then(Value::as_bool),
            restart_if_not_running: value["restartIfNotRunning"] == true,
            resume: value["resume"] == true,
            restorable: false,
        })
    }

    pub fn into_open(self, cwd: String) -> OpenInput {
        OpenInput {
            thread_id: self.thread_id,
            terminal_id: self.terminal_id,
            cwd,
            worktree_path: self.worktree_path,
            cols: self.cols,
            rows: self.rows,
            env: self.env,
            provider_instance_id: self.provider_instance_id,
            stop_on_settle: self.stop_on_settle,
            restorable: self.restorable,
        }
    }
}

impl OpenInput {
    /// From a payload the RPC schema accepted.
    pub fn from_json(value: &Value) -> Option<Self> {
        let input = AttachInput::from_json(value)?;
        let cwd = input.cwd.clone()?;
        Some(input.into_open(cwd))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Starting,
    Running,
    Exited,
    Error,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Exited => "exited",
            Self::Error => "error",
        }
    }
}

/// A session's history and how much of it is in its file. Shared with the write that is queued, so
/// that a closed session's last output still reaches the file.
pub struct History {
    state: Mutex<(BoundedHistory, Option<PersistenceCursor>)>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl History {
    pub fn new(history: BoundedHistory) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new((history, None)),
        })
    }

    pub fn append(&self, text: &str) {
        locked(&self.state).0.append(text);
    }

    pub fn clear(&self) {
        locked(&self.state).0.clear();
    }

    pub fn with_value<T>(&self, read: impl FnOnce(&str) -> T) -> T {
        read(locked(&self.state).0.value())
    }

    /// What to write next: the new output only, unless the file has to be rewritten whole. The
    /// cursor is forgotten until `written`: a failed append leaves the file's length unknown.
    pub fn take_update(&self, whole: bool) -> PersistenceUpdate {
        let mut state = locked(&self.state);
        let previous = state.1.take().filter(|_| !whole);
        state.0.persistence_update(previous.as_ref())
    }

    /// The file holds what `cursor` describes.
    pub fn written(&self, cursor: PersistenceCursor) {
        locked(&self.state).1 = Some(cursor);
    }
}

pub struct Session<P> {
    pub thread_id: String,
    pub terminal_id: String,
    pub cwd: String,
    pub worktree_path: Option<String>,
    pub status: Status,
    pub history: Arc<History>,
    /// The start of a control sequence whose end has not arrived.
    pub held: String,
    pub exit_code: Option<i64>,
    pub exit_signal: Option<i64>,
    pub updated_at: String,
    pub event_sequence: u64,
    pub input_count: u64,
    pub cols: u16,
    pub rows: u16,
    pub process: Option<P>,
    pub pid: Option<u32>,
    pub shell: Option<String>,
    pub has_running_subprocess: bool,
    pub child_command_label: Option<String>,
    /// Sorted by name, so that the same variables compare equal.
    pub runtime_env: Option<Vec<(String, String)>>,
    pub stop_on_settle: bool,
    pub startup_error: Option<String>,
}

/// `normalizedRuntimeEnv`.
pub fn normalized_runtime_env(env: Option<&[(String, String)]>) -> Option<Vec<(String, String)>> {
    let mut env = env.filter(|env| !env.is_empty())?.to_vec();
    env.sort();
    Some(env)
}

impl<P> Session<P> {
    pub fn new(input: &OpenInput, history: Arc<History>, now: String) -> Self {
        Self {
            thread_id: input.thread_id.clone(),
            terminal_id: input.terminal_id.clone(),
            cwd: input.cwd.clone(),
            worktree_path: input.worktree_path.clone().flatten(),
            status: Status::Starting,
            history,
            held: String::new(),
            exit_code: None,
            exit_signal: None,
            updated_at: now,
            event_sequence: 0,
            input_count: 0,
            cols: input.cols.unwrap_or(DEFAULT_OPEN_COLS),
            rows: input.rows.unwrap_or(DEFAULT_OPEN_ROWS),
            process: None,
            pid: None,
            shell: None,
            has_running_subprocess: false,
            child_command_label: None,
            runtime_env: normalized_runtime_env(input.env.as_deref()),
            stop_on_settle: input.stop_on_settle.unwrap_or(false),
            startup_error: None,
        }
    }

    fn view(&self) -> SessionView<'_> {
        SessionView {
            thread_id: &self.thread_id,
            terminal_id: &self.terminal_id,
            cwd: &self.cwd,
            worktree_path: self.worktree_path.as_deref(),
            status: self.status.as_str(),
            pid: self.pid.map(i64::from),
            exit_code: self.exit_code,
            exit_signal: self.exit_signal,
            has_running_subprocess: self.has_running_subprocess,
            child_command_label: self.child_command_label.as_deref(),
            updated_at: &self.updated_at,
            event_sequence: i64::try_from(self.event_sequence).unwrap_or(i64::MAX),
            cols: i64::from(self.cols),
            rows: i64::from(self.rows),
            startup_error: self.startup_error.as_deref(),
        }
    }

    pub fn snapshot(&self) -> Value {
        (self.history).with_value(|history| snapshot_json(&self.view(), history, &self.held))
    }

    pub fn summary(&self) -> Value {
        summary_json(&self.view())
    }

    pub fn label(&self) -> String {
        wire_label(&self.view())
    }

    /// Counts one more event of this session, which the result then describes.
    pub fn event(&mut self, event_type: &str, now: String) -> Map<String, Value> {
        self.updated_at = now;
        self.event_sequence += 1;
        let mut event = Map::new();
        event.insert("type".to_owned(), event_type.into());
        event.insert("threadId".to_owned(), self.thread_id.as_str().into());
        event.insert("terminalId".to_owned(), self.terminal_id.as_str().into());
        event.insert("sequence".to_owned(), self.event_sequence.into());
        event
    }

    /// Changes when the session had an event or input since it was last read.
    pub fn activity_mark(&self) -> u64 {
        self.event_sequence + self.input_count
    }

    /// Output of the process: keeps what a later viewer should see and returns the event, which
    /// carries the output as it came. The flag says whether the history grew.
    pub fn output(&mut self, data: String, now: String) -> (Value, bool) {
        let sanitized = sanitize_history_chunk(&self.held, &data);
        self.held = sanitized.pending_control_sequence;
        let grew = !sanitized.visible_text.is_empty();
        if grew {
            self.history.append(&sanitized.visible_text);
        }
        let mut event = self.event("output", now);
        event.insert("data".to_owned(), data.into());
        (Value::Object(event), grew)
    }

    /// Forgets the process, which the caller ends or has seen end.
    pub fn detach_process(&mut self) -> Option<P> {
        self.pid = None;
        self.has_running_subprocess = false;
        self.child_command_label = None;
        self.process.take()
    }

    /// The process ended by itself.
    pub fn exited(
        &mut self,
        exit_code: Option<i64>,
        exit_signal: Option<i64>,
        now: String,
    ) -> (Option<P>, Value) {
        let process = self.detach_process();
        self.held.clear();
        self.status = Status::Exited;
        self.exit_code = exit_code;
        self.exit_signal = exit_signal;
        let mut event = self.event("exited", now);
        event.insert("exitCode".to_owned(), json!(exit_code));
        event.insert("exitSignal".to_owned(), json!(exit_signal));
        (process, Value::Object(event))
    }

    pub fn clear_history(&mut self) {
        self.history.clear();
        self.held.clear();
    }
}

/// One client connection attached to a terminal, possibly through several streams.
#[derive(Debug)]
struct Viewer {
    streams: usize,
    grid: Option<(u16, u16)>,
    answers_queries: bool,
}

/// The viewers of each terminal, by session key.
#[derive(Debug, Default)]
pub struct Viewers(HashMap<String, HashMap<String, Viewer>>);

impl Viewers {
    pub fn retain(&mut self, key: &str, viewer: &str, grid: Option<(u16, u16)>) {
        let viewers = self.0.entry(key.to_owned()).or_default();
        match viewers.get_mut(viewer) {
            Some(viewer) => {
                viewer.streams += 1;
                // After a viewer's first size, resizes own it; attach retries resend the
                // original one.
                viewer.grid = viewer.grid.or(grid);
            }
            None => {
                let entry = Viewer {
                    streams: 1,
                    grid,
                    answers_queries: false,
                };
                viewers.insert(viewer.to_owned(), entry);
            }
        }
    }

    /// Whether the viewer left, which can grow the shared grid.
    pub fn release(&mut self, key: &str, viewer: &str) -> bool {
        let Some(viewers) = self.0.get_mut(key) else {
            return false;
        };
        let Some(entry) = viewers.get_mut(viewer) else {
            return false;
        };
        entry.streams -= 1;
        if entry.streams > 0 {
            return false;
        }
        viewers.remove(viewer);
        if viewers.is_empty() {
            self.0.remove(key);
        }
        true
    }

    /// `acceptsQueryReply`: the first attached viewer to answer a terminal query keeps answering
    /// until it detaches or falls behind. A reply from another shifts ownership to it.
    pub fn accepts_reply(&mut self, key: &str, viewer: Option<&str>) -> bool {
        self.accepts_reply_while(key, viewer, |_| false)
    }

    pub fn accepts_reply_while(
        &mut self,
        key: &str,
        viewer: Option<&str>,
        behind: impl Fn(&str) -> bool,
    ) -> bool {
        let mut viewers = self.0.get_mut(key);
        let entry = viewer.and_then(|viewer| viewers.as_ref()?.get(viewer));
        if viewer.is_some() && entry.is_none() {
            return false;
        }
        if viewer.is_some_and(&behind) {
            return false;
        }
        if entry.is_some_and(|entry| entry.answers_queries) {
            return true;
        }
        let owned = viewers.as_ref().is_some_and(|viewers| {
            viewers
                .iter()
                .any(|(id, other)| other.answers_queries && !behind(id))
        });
        if owned {
            return false;
        }
        if let Some(viewers) = viewers.as_mut() {
            for other in viewers.values_mut() {
                other.answers_queries = false;
            }
        }
        if let (Some(viewer), Some(viewers)) = (viewer, viewers)
            && let Some(entry) = viewers.get_mut(viewer)
        {
            entry.answers_queries = true;
        }
        true
    }

    /// Sets the size of an attached viewer; `false` when there is no such viewer.
    pub fn resize(&mut self, key: &str, viewer: &str, grid: (u16, u16)) -> bool {
        let entry = self
            .0
            .get_mut(key)
            .and_then(|viewers| viewers.get_mut(viewer));
        entry.map(|entry| entry.grid = Some(grid)).is_some()
    }

    /// The smallest attached viewer bounds each axis, so every viewer can draw the whole grid.
    pub fn shared_grid(&self, key: &str) -> Option<(u16, u16)> {
        let grids = self.0.get(key)?.values().filter_map(|viewer| viewer.grid);
        grids.reduce(|shared, grid| (shared.0.min(grid.0), shared.1.min(grid.1)))
    }
}
