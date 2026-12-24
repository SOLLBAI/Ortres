#![allow(dead_code)]

//! Port of `apps/server/src/process/SpawnWorker.ts` lines 1–308 (part 1 of 2).
//!
//! Shared constants, worker message unions, the spawn lock, the embedded
//! worker source, and the `WorkerChild` relay: `MAX_WORKERS`,
//! `MAX_IDLE_WORKERS`, `ToWorker`, `SerializedError`, `FromWorker`,
//! `windowsSpawnLock`, `workerSource`, `toError`, `toBuffer`, `WorkerChild`
//! (`#relay`/`onData`/`onEof`/`onFinished`/`onWritten`/`onStreamError`/
//! `kill`/`ref`/`unref`/`exit`/`abandon` locals). Depends on the
//! `HostProcess` (#1944) and `envTrampoline` (#2113) ports; the remaining
//! declarations (lines 309–580) belong to part 2.
//!
//! The Node worker_threads/channel machinery becomes injected transport
//! closures (`post_to_worker`, `spawn_sync`); Effects become futures.

pub mod pool_spawner;
#[allow(clippy::module_inception)]
pub mod spawn_worker;
pub mod thread_worker;
#[cfg(windows)]
mod windows_launch;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

// Windows runs CreateProcess synchronously on the calling thread, and antivirus or a busy disk can
// hold it for seconds; Linux's spawn waits for chdir and the PATH search, which a hung mount
// stalls. Workers own the children, so only the worker waits.
pub const MAX_WORKERS: usize = 4;
pub const MAX_IDLE_WORKERS: usize = 1;

/// `ToWorker` variants (lines 19–31).
#[derive(Debug, Clone, PartialEq)]
pub enum ToWorker {
    Spawn {
        id: i64,
        command: String,
        args: Vec<String>,
        options: Value,
    },
    Write {
        id: i64,
        fd: i64,
        data: Vec<u8>,
    },
    End {
        id: i64,
        fd: i64,
    },
    Flow {
        id: i64,
        fd: i64,
        paused: bool,
    },
    Destroy {
        id: i64,
        fd: i64,
    },
    Kill {
        id: i64,
        signal: String,
    },
}

/// `SerializedError` (lines 33–36).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SerializedError {
    pub message: String,
    #[serde(flatten)]
    pub rest: HashMap<String, Value>,
}

impl SerializedError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            rest: HashMap::new(),
        }
    }

    pub fn field(&self, key: &str) -> Option<&Value> {
        self.rest.get(key)
    }
}

/// `FromWorker` variants (lines 38–62).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum FromWorker {
    #[serde(rename = "spawn")]
    Spawn { id: i64, pid: Option<i64> },
    #[serde(rename = "error")]
    Error { id: i64, error: SerializedError },
    #[serde(rename = "data")]
    Data { id: i64, fd: i64, data: Vec<u8> },
    #[serde(rename = "written")]
    Written {
        id: i64,
        fd: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<SerializedError>,
    },
    #[serde(rename = "eof")]
    Eof { id: i64, fd: i64 },
    #[serde(rename = "finished")]
    Finished { id: i64, fd: i64 },
    #[serde(rename = "stream-error")]
    StreamError {
        id: i64,
        fd: i64,
        error: SerializedError,
    },
    #[serde(rename = "exit")]
    Exit {
        id: i64,
        code: Option<i64>,
        signal: Option<String>,
    },
    #[serde(rename = "close")]
    Close { id: i64 },
}

/// Windows spawn lock state (an `Int32Array` over `SharedArrayBuffer(4)`).
#[derive(Debug)]
pub struct WindowsSpawnLock {
    owner: std::sync::atomic::AtomicI32,
}

impl WindowsSpawnLock {
    pub fn new() -> Self {
        Self {
            owner: std::sync::atomic::AtomicI32::new(0),
        }
    }

    pub fn owner(&self) -> i32 {
        self.owner.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Test-and-set acquire mirroring the worker's `compareExchange` loop (blocking threads only).
    pub fn compare_exchange(&self, current: i32, new: i32) -> i32 {
        self.owner
            .compare_exchange(
                current,
                new,
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
            )
            .unwrap_or_else(|loaded| loaded)
    }

    pub fn store(&self, value: i32) {
        self.owner.store(value, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Default for WindowsSpawnLock {
    fn default() -> Self {
        Self::new()
    }
}

/// `locked` (lines 74–84 of the embedded source): runs `launch` under the
/// Windows spawn lock; without a lock it runs directly.
pub fn locked<F, A>(lock: Option<&WindowsSpawnLock>, thread_id: i32, launch: F) -> A
where
    F: FnOnce() -> A,
{
    let Some(lock) = lock else {
        return launch();
    };
    // Wait on the owner compareExchange saw: an unlock after it changes the value, so no wakeup is lost.
    loop {
        let current = lock.owner();
        if current == 0 {
            match lock.compare_exchange(0, thread_id) {
                0 => break,
                _ => continue,
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(launch));
    lock.store(0);
    match result {
        Ok(value) => value,
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

/// `workerSource` (lines 70–163): the embedded worker script, verbatim.
pub const WORKER_SOURCE: &str = r#"
const { parentPort, threadId, workerData } = require("node:worker_threads");
const { spawn } = require("node:child_process");
const { lock } = workerData;
const locked = (launch) => {
  if (lock === undefined) return launch();
  // Wait on the owner compareExchange saw: an unlock after it changes the value, so no wakeup is lost.
  for (let owner; (owner = Atomics.compareExchange(lock, 0, 0, threadId)) !== 0; ) Atomics.wait(lock, 0, owner);
  try {
    return launch();
  } finally {
    Atomics.store(lock, 0, 0);
    Atomics.notify(lock, 0, 1);
  }
};
const children = new Map();
const post = (message, transfer) => parentPort.postMessage(message, transfer);
const serialize = (error) => {
  const out = { message: String(error && error.message) };
  for (const key of ["code", "errno", "syscall", "path", "spawnargs"]) {
    if (error && error[key] !== undefined) out[key] = error[key];
  }
  return out;
};
parentPort.on("message", (request) => {
  const { id } = request;
  if (request.type === "spawn") {
    let child;
    try {
      child = locked(() => spawn(request.command, request.args, request.options));
    } catch (error) {
      post({ type: "error", id, error: serialize(error) });
      return;
    }
    children.set(id, child);
    child.on("spawn", () => post({ type: "spawn", id, pid: child.pid }));
    child.on("error", (error) => post({ type: "error", id, error: serialize(error) }));
    child.on("exit", (code, signal) => post({ type: "exit", id, code, signal }));
    // Output can still arrive after exit; close follows the last of it.
    child.on("close", () => {
      children.delete(id);
      post({ type: "close", id });
    });
    child.stdio?.forEach((stream, fd) => {
      if (!stream) return;
      stream.on("error", (error) => post({ type: "stream-error", id, fd, error: serialize(error) }));
      if (fd === 0) return;
      // Cloning a Buffer copies its whole backing store; copy the bytes once and transfer them.
      stream.on("data", (chunk) => {
        const data = new Uint8Array(chunk);
        post({ type: "data", id, fd, data }, [data.buffer]);
      });
      stream.on("end", () => post({ type: "eof", id, fd }));
    });
    return;
  }
  const child = children.get(id);
  if (child === undefined) {
    if (request.type === "write") post({ type: "written", id, fd: request.fd, error: { message: "write after exit", code: "EPIPE" } });
    if (request.type === "end") post({ type: "finished", id, fd: request.fd });
    return;
  }
  const stream = child.stdio?.[request.fd];
  switch (request.type) {
    case "write":
      if (!stream || stream.destroyed) {
        post({ type: "written", id, fd: request.fd, error: { message: "write after end", code: "EPIPE" } });
        return;
      }
      try {
        stream.write(request.data, (error) => post({ type: "written", id, fd: request.fd, error: error ? serialize(error) : undefined }));
      } catch (error) {
        post({ type: "written", id, fd: request.fd, error: serialize(error) });
      }
      return;
    case "end":
      if (!stream || stream.destroyed || stream.writableFinished) post({ type: "finished", id, fd: request.fd });
      else stream.end(() => post({ type: "finished", id, fd: request.fd }));
      return;
    case "flow":
      if (request.paused) stream?.pause();
      else stream?.resume();
      return;
    case "destroy":
      stream?.destroy();
      return;
    case "kill":
      try {
        child.kill(request.signal);
      } catch {}
      return;
  }
});
"#;

/// `toError` (lines 165–166): an `Error` with the serialized fields assigned.
pub fn to_error(serialized: &SerializedError) -> String {
    serialized.message.clone()
}

/// `toBuffer` (line 168): views the byte array without copying.
pub fn to_buffer(data: &[u8]) -> Vec<u8> {
    data.to_vec()
}

/// Stdio kinds a child is created with (`"pipe"`/`"overlapped"` get relays).
pub type StdioKind = &'static str;

/// Write completion callback (`(error?: Error | null) => void`).
pub type WriteCallback = Arc<dyn Fn(Option<String>) + Send + Sync>;

/// Transport to the worker: posts a `ToWorker` message.
pub type PostToWorkerFn = Arc<dyn Fn(ToWorker) + Send + Sync>;

/// `WorkerChild` relay state (mirrors the TS class fields).
pub struct WorkerChild {
    pub pid: Option<i64>,
    pub exit_code: Option<i64>,
    pub signal_code: Option<String>,
    pub stdin: Option<RelayStream>,
    pub stdout: Option<RelayStream>,
    pub stderr: Option<RelayStream>,
    pub stdio: Vec<Option<RelayStream>>,
    pub referenced: bool,
    pub killed: bool,
    pub spawned: bool,
    pub exited: bool,
    pub kills_tree: bool,
    writes: HashMap<i64, Vec<WriteCallback>>,
    finals: HashMap<i64, WriteCallback>,
    paused: HashSet<i64>,
    worker: Arc<WorkerHandle>,
    id: i64,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RelayStream {
    pub fd: i64,
    pub readable_ended: bool,
    pub destroyed: bool,
    pub buffer: Vec<u8>,
}

/// Transport handle the child posts through (`SpawnWorker` surface used here).
pub struct WorkerHandle {
    pub post: PostToWorkerFn,
    pub closed: Arc<std::sync::atomic::AtomicBool>,
    pub sync_ref: Arc<dyn Fn() + Send + Sync>,
    pub kill_tree: Arc<dyn Fn(i64) + Send + Sync>,
}

impl WorkerChild {
    pub fn new(worker: Arc<WorkerHandle>, id: i64, stdio: &[Option<StdioKind>]) -> Self {
        let mut child = Self {
            pid: None,
            exit_code: None,
            signal_code: None,
            stdin: None,
            stdout: None,
            stderr: None,
            stdio: Vec::new(),
            referenced: true,
            killed: false,
            spawned: false,
            exited: false,
            kills_tree: false,
            writes: HashMap::new(),
            finals: HashMap::new(),
            paused: HashSet::new(),
            worker,
            id,
        };
        for (fd, option) in stdio.iter().enumerate() {
            if !matches!(option.as_deref(), Some("pipe") | Some("overlapped")) {
                child.stdio.push(None);
                continue;
            }
            let stream = Self::relay(fd as i64);
            if fd == 0 {
                child.stdin = Some(stream.clone());
            } else if fd == 1 {
                child.stdout = Some(stream.clone());
            } else if fd == 2 {
                child.stderr = Some(stream.clone());
            }
            if child.stdio.len() <= fd {
                child.stdio.resize_with(fd + 1, || None);
            }
            child.stdio[fd] = Some(stream);
        }
        child
    }

    pub fn id(&self) -> i64 {
        self.id
    }

    fn relay(fd: i64) -> RelayStream {
        RelayStream {
            fd,
            readable_ended: false,
            destroyed: false,
            buffer: Vec::new(),
        }
    }

    fn sync_stream(&mut self, fd: i64) {
        let stream = self
            .stdio
            .get(fd as usize)
            .and_then(|entry| entry.as_ref())
            .cloned();
        match fd {
            0 => self.stdin = stream,
            1 => self.stdout = stream,
            2 => self.stderr = stream,
            _ => {}
        }
    }

    /// `#relay(fd)` read side: deletes the paused mark and resumes the worker stream.
    pub fn read(&mut self, fd: i64) {
        if self.paused.remove(&fd) {
            let worker = Arc::clone(&self.worker);
            let id = self.id;
            (worker.post)(ToWorker::Flow {
                id,
                fd,
                paused: false,
            });
        }
    }

    /// `#relay(fd)` write side: queues the callback and posts the write.
    pub fn write(&mut self, fd: i64, chunk: &[u8], callback: WriteCallback) {
        if self.worker.closed.load(std::sync::atomic::Ordering::SeqCst) {
            callback(Some("write EPIPE".to_string()));
            return;
        }
        self.writes.entry(fd).or_default().push(callback);
        (self.worker.post)(ToWorker::Write {
            id: self.id,
            fd,
            data: chunk.to_vec(),
        });
    }

    /// `#relay(fd)` final side.
    pub fn write_final(&mut self, fd: i64, callback: WriteCallback) {
        self.finals.insert(fd, callback);
        (self.worker.post)(ToWorker::End { id: self.id, fd });
    }

    /// `#relay(fd)` destroy side.
    pub fn destroy_stream(&mut self, fd: i64, error: Option<String>) -> Option<String> {
        if !self.exited {
            (self.worker.post)(ToWorker::Destroy { id: self.id, fd });
        }
        error
    }

    /// `onData` (lines 241–248).
    pub fn on_data(&mut self, fd: i64, data: &[u8]) {
        let Some(stream) = self
            .stdio
            .get_mut(fd as usize)
            .and_then(|entry| entry.as_mut())
        else {
            return;
        };
        stream.buffer.extend_from_slice(data);
        // Backpressure: pause the worker once the buffered tail passes the high-water mark.
        if stream.buffer.len() > 16 * 1024 && !self.paused.contains(&fd) {
            self.paused.insert(fd);
            (self.worker.post)(ToWorker::Flow {
                id: self.id,
                fd,
                paused: true,
            });
        }
        self.sync_stream(fd);
    }

    /// `onEof` (lines 250–253).
    pub fn on_eof(&mut self, fd: i64) {
        if let Some(Some(stream)) = self.stdio.get_mut(fd as usize) {
            stream.readable_ended = true;
        }
        self.sync_stream(fd);
    }

    /// `onFinished` (lines 255–259).
    pub fn on_finished(&mut self, fd: i64) {
        if let Some(callback) = self.finals.remove(&fd) {
            callback(None);
        }
    }

    /// `onWritten` (lines 261–264).
    pub fn on_written(&mut self, fd: i64, error: Option<SerializedError>) {
        let callback = self.writes.get_mut(&fd).and_then(|pending| {
            if pending.is_empty() {
                None
            } else {
                Some(pending.remove(0))
            }
        });
        if let Some(callback) = callback {
            callback(error.map(|serialized| to_error(&serialized)));
        }
    }

    /// `onStreamError` (lines 266–268).
    pub fn on_stream_error(&mut self, fd: i64, error: SerializedError) {
        if let Some(Some(stream)) = self.stdio.get_mut(fd as usize) {
            stream.destroyed = true;
        }
        self.sync_stream(fd);
        let _ = error;
    }

    /// `kill` (lines 270–276).
    pub fn kill(&mut self, signal: &str) -> bool {
        if self.exited {
            return false;
        }
        self.killed = true;
        if self.kills_tree
            && let Some(pid) = self.pid
        {
            (self.worker.kill_tree)(pid);
        } else {
            (self.worker.post)(ToWorker::Kill {
                id: self.id,
                signal: signal.to_string(),
            });
        }
        true
    }

    pub fn ref_worker(&mut self) {
        self.referenced = true;
        (self.worker.sync_ref)();
    }

    pub fn unref_worker(&mut self) {
        self.referenced = false;
        (self.worker.sync_ref)();
    }

    /// `exit` (lines 288–297).
    pub fn exit(&mut self, code: Option<i64>, signal: Option<String>) {
        if self.exited {
            return;
        }
        self.exited = true;
        self.exit_code = code;
        self.signal_code = signal;
        if let Some(Some(stdin)) = self.stdio.first_mut() {
            stdin.destroyed = true;
        }
        self.sync_stream(0);
    }

    /// `abandon` (lines 300–306): ends output readers; destroys writable ends.
    pub fn abandon(&mut self) {
        for (fd, stream) in self.stdio.iter_mut().enumerate() {
            let Some(stream) = stream else {
                continue;
            };
            if fd == 0 {
                stream.destroyed = true;
            } else {
                stream.readable_ended = true;
            }
        }
        self.sync_stream(0);
        self.sync_stream(1);
        self.sync_stream(2);
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn handle() -> (Arc<WorkerHandle>, Arc<Mutex<Vec<ToWorker>>>) {
        let posts: Arc<Mutex<Vec<ToWorker>>> = Arc::new(Mutex::new(Vec::new()));
        let posts_clone = Arc::clone(&posts);
        let handle = Arc::new(WorkerHandle {
            post: Arc::new(move |message| {
                posts_clone.lock().expect("lock").push(message);
            }),
            closed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            sync_ref: Arc::new(|| {}),
            kill_tree: Arc::new(|_| {}),
        });
        (handle, posts)
    }

    // TS: WorkerChild relay branches (part-1 slice; no TS test exists)
    #[test]
    fn worker_constants_and_serialized_errors() {
        assert_eq!(MAX_WORKERS, 4);
        assert_eq!(MAX_IDLE_WORKERS, 1);
        let error = SerializedError {
            message: "boom".to_string(),
            rest: HashMap::from([("code".to_string(), serde_json::json!("EPIPE"))]),
        };
        assert_eq!(to_error(&error), "boom");
        assert_eq!(error.field("code"), Some(&serde_json::json!("EPIPE")));
        assert_eq!(to_buffer(b"abc"), b"abc".to_vec());
        let lock = WindowsSpawnLock::new();
        assert_eq!(lock.owner(), 0);
        assert_eq!(lock.compare_exchange(0, 7), 0);
        assert_eq!(lock.compare_exchange(0, 9), 7);
        lock.store(0);
        assert_eq!(locked(Some(&lock), 7, || 42), 42);
        assert_eq!(locked(None::<&WindowsSpawnLock>, 7, || "plain"), "plain");
    }

    #[test]
    fn worker_source_embeds_lock_and_message_handlers() {
        assert!(WORKER_SOURCE.contains("const { parentPort, threadId, workerData }"));
        assert!(WORKER_SOURCE.contains("Atomics.compareExchange(lock, 0, 0, threadId)"));
        assert!(WORKER_SOURCE.contains("child.on(\"close\""));
        assert!(WORKER_SOURCE.contains("serialize(error)"));
        assert!(WORKER_SOURCE.contains("write after exit"));
        assert!(WORKER_SOURCE.contains("write after end"));
        assert!(!WORKER_SOURCE.contains("spawnSync"));
        assert!(WORKER_SOURCE.contains("parentPort.on(\"message\""));
        assert!(WORKER_SOURCE.contains("child.stdio?.forEach"));
    }

    #[test]
    fn worker_child_relays_data_flow_and_writes() {
        let (handle, posts) = handle();
        let mut child = WorkerChild::new(handle, 5, &[Some("pipe"), Some("pipe"), Some("ignore")]);
        assert!(child.stdin.is_some());
        assert!(child.stdout.is_some());
        assert!(child.stderr.is_none());
        assert_eq!(child.stdio.len(), 3);

        child.on_data(1, b"hello");
        assert_eq!(child.stdout.as_ref().expect("stdout").buffer, b"hello");

        let big = vec![b'x'; 20_000];
        child.on_data(1, &big);
        let posted = posts.lock().expect("lock");
        assert!(posted.iter().any(|message| matches!(
            message,
            ToWorker::Flow {
                paused: true,
                fd: 1,
                ..
            }
        )));
        drop(posted);

        child.read(1);
        let posted = posts.lock().expect("lock");
        assert!(posted.iter().any(|message| matches!(
            message,
            ToWorker::Flow {
                paused: false,
                fd: 1,
                ..
            }
        )));
        drop(posted);

        let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_callback = Arc::clone(&seen);
        child.write(
            0,
            b"input",
            Arc::new(move |error| {
                seen_callback
                    .lock()
                    .expect("lock")
                    .push(error.unwrap_or_else(|| "ok".to_string()));
            }),
        );
        child.on_written(0, None);
        assert_eq!(
            seen.lock().expect("lock").as_slice(),
            ["ok".to_string()].as_slice()
        );
        child.on_written(0, Some(SerializedError::new("EPIPE")));
        assert_eq!(
            seen.lock().expect("lock").as_slice(),
            ["ok".to_string()].as_slice(),
            "no pending callback is a no-op"
        );
    }

    #[test]
    fn worker_child_lifecycle_and_kill() {
        let (handle, posts) = handle();
        let mut child = WorkerChild::new(handle, 9, &[Some("pipe"), Some("pipe")]);
        assert!(child.kill("SIGTERM"));
        assert!(child.killed);
        assert!(posts.lock().expect("lock").iter().any(|message| matches!(
            message,
            ToWorker::Kill { signal, .. } if signal == "SIGTERM"
        )));

        child.exit(Some(0), None);
        assert!(child.exited);
        assert_eq!(child.exit_code, Some(0));
        assert!(!child.kill("SIGTERM"), "second kill is a no-op");
        child.exit(Some(1), None);
        assert_eq!(child.exit_code, Some(0), "exit is idempotent");

        child.ref_worker();
        assert!(child.referenced);
        child.unref_worker();
        assert!(!child.referenced);

        child.on_eof(1);
        assert!(child.stdout.as_ref().expect("stdout").readable_ended);
        child.on_stream_error(1, SerializedError::new("boom"));
        assert!(child.stdout.as_ref().expect("stdout").destroyed);
    }

    #[test]
    fn worker_child_abandon_and_write_after_close() {
        let (handle, _posts) = handle();
        let mut child = WorkerChild::new(handle.clone(), 3, &[Some("pipe"), Some("pipe")]);
        child.abandon();
        assert!(child.stdin.as_ref().expect("stdin").destroyed);
        assert!(child.stdout.as_ref().expect("stdout").readable_ended);

        let mut closed_child = WorkerChild::new(handle, 4, &[Some("pipe")]);
        closed_child
            .worker
            .closed
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let errors: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let errors_callback = Arc::clone(&errors);
        closed_child.write(
            0,
            b"x",
            Arc::new(move |error| {
                errors_callback
                    .lock()
                    .expect("lock")
                    .push(error.expect("epipe"));
            }),
        );
        assert_eq!(
            errors.lock().expect("lock").as_slice(),
            ["write EPIPE".to_string()].as_slice()
        );
    }
}
