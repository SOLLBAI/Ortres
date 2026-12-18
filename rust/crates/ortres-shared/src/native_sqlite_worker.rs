//! `packages/shared/src/nativeSqliteWorker.ts`: native SQLite worker thread loader and wrapper.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use serde_json::Value;

pub trait NativeHandle: Send + Sync {
    fn post_message(&self, message: Value);
    fn r#ref(&self);
    fn unref(&self);
    fn terminate(&self);
}

pub type OnReply = Box<dyn Fn(Value) + Send + Sync>;

pub trait NativeModule: Send + Sync {
    fn sqlite_worker(
        &self,
        options: SqliteThreadOptions,
        on_reply: OnReply,
    ) -> Arc<dyn NativeHandle>;

    fn checkpoint_worker(
        &self,
        filename: &str,
        frames: u64,
        idle_ms: u64,
        on_reply: OnReply,
    ) -> Arc<dyn NativeHandle>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqliteThreadOptions {
    pub filename: String,
    pub read_only: bool,
    pub require_wal: bool,
    pub prepare_cache_size: i64,
}

pub trait SqliteThread: Send + Sync {
    fn post_message(&self, message: Value);
    fn r#ref(&self);
    fn unref(&self);
    fn terminate(&self) -> i64;
}

pub const LIBRARY: &str = "ortres_sqlite_worker.node";

/// What cargo names the library in `native/sqlite-worker/target/release`.
pub fn cargo_output(platform: &str) -> &'static str {
    if platform == "win32" {
        "ortres_sqlite_worker.dll"
    } else if platform == "darwin" {
        "libortres_sqlite_worker.dylib"
    } else {
        "libortres_sqlite_worker.so"
    }
}

fn node_platform() -> &'static str {
    match std::env::consts::OS {
        "windows" => "win32",
        "macos" => "darwin",
        other => other,
    }
}

fn node_arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "ia32",
        other => other,
    }
}

fn candidates_for(
    override_value: Option<&str>,
    here: &Path,
    exec_path: &Path,
    platform: &str,
    arch: &str,
) -> Vec<String> {
    if let Some(value) = override_value
        && !value.is_empty()
        && value != "1"
    {
        return vec![value.to_owned()];
    }
    let staged = PathBuf::from("sqlite-worker")
        .join(format!("{platform}-{arch}"))
        .join(LIBRARY);
    let exec_dir = exec_path.parent().unwrap_or_else(|| Path::new(""));
    vec![
        here.join(&staged).to_string_lossy().into_owned(),
        exec_dir.join(&staged).to_string_lossy().into_owned(),
        here.join("../../../native/sqlite-worker/target/release")
            .join(cargo_output(platform))
            .to_string_lossy()
            .into_owned(),
    ]
}

pub fn candidates() -> Vec<String> {
    let override_value = std::env::var("ORTRES_SQLITE_WORKER").ok();
    let exec_path = std::env::current_exe().unwrap_or_default();
    let here = exec_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    candidates_for(
        override_value.as_deref(),
        &here,
        &exec_path,
        node_platform(),
        node_arch(),
    )
}

/// Loads the native SQLite worker once, or returns `None` so callers keep the fallback.
///
/// The Node build dlopens the N-API addon here. The Rust workspace forbids `unsafe`, so a
/// N-API addon cannot be loaded from this crate; the kill switch and candidate search are
/// still evaluated.
pub fn load_native_sqlite_worker() -> Option<Arc<dyn NativeModule>> {
    if std::env::var("ORTRES_SQLITE_WORKER").ok().as_deref() == Some("0") {
        return None;
    }
    let _candidate = candidates()
        .into_iter()
        .find(|path| Path::new(path).exists());
    None
}

struct NativeThreadState {
    handle: Mutex<Option<Arc<dyn NativeHandle>>>,
    terminated: AtomicBool,
    exit_code: Mutex<Option<i64>>,
    messages: Mutex<Vec<Value>>,
    replies_on_exit: bool,
}

impl NativeThreadState {
    fn new(replies_on_exit: bool) -> Self {
        Self {
            handle: Mutex::new(None),
            terminated: AtomicBool::new(false),
            exit_code: Mutex::new(None),
            messages: Mutex::new(Vec::new()),
            replies_on_exit,
        }
    }

    fn set_handle(&self, handle: Arc<dyn NativeHandle>) {
        let mut slot = self
            .handle
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        *slot = Some(handle);
    }

    fn with_handle(&self, action: impl FnOnce(&Arc<dyn NativeHandle>)) {
        let slot = self
            .handle
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(handle) = slot.as_ref() {
            action(handle);
        }
    }

    fn reply(&self, reply: Value) {
        let reply_type = reply.get("type").and_then(Value::as_str);
        if reply_type == Some("exit") {
            self.with_handle(|handle| handle.unref());
            let code = if self.terminated.load(Ordering::SeqCst) {
                1
            } else {
                reply.get("code").and_then(Value::as_i64).unwrap_or(1)
            };
            let mut exit_code = self
                .exit_code
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            *exit_code = Some(code);
            return;
        }
        if !self.terminated.load(Ordering::SeqCst) {
            let mut messages = self
                .messages
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            messages.push(reply);
        }
    }

    fn terminate(&self) -> i64 {
        if !self.terminated.swap(true, Ordering::SeqCst) {
            self.with_handle(|handle| handle.terminate());
            if !self.replies_on_exit {
                self.with_handle(|handle| handle.unref());
                let mut exit_code = self
                    .exit_code
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                *exit_code = Some(1);
            }
        }
        let exit_code = self
            .exit_code
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        exit_code.unwrap_or(1)
    }

    #[cfg(test)]
    fn exit_code(&self) -> Option<i64> {
        *self
            .exit_code
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    #[cfg(test)]
    fn drain_messages(&self) -> Vec<Value> {
        let mut messages = self
            .messages
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        std::mem::take(&mut *messages)
    }
}

pub struct NativeThread {
    state: Arc<NativeThreadState>,
}

impl NativeThread {
    fn from_parts(
        replies_on_exit: bool,
        make: impl FnOnce(OnReply) -> Arc<dyn NativeHandle>,
    ) -> Self {
        let state = Arc::new(NativeThreadState::new(replies_on_exit));
        let weak = Arc::downgrade(&state);
        let on_reply: OnReply = Box::new(move |reply| {
            if let Some(state) = Weak::upgrade(&weak) {
                state.reply(reply);
            }
        });
        let handle = make(on_reply);
        state.set_handle(handle);
        Self { state }
    }
}

impl SqliteThread for NativeThread {
    fn post_message(&self, message: Value) {
        if !self.state.terminated.load(Ordering::SeqCst) {
            self.state
                .with_handle(|handle| handle.post_message(message));
        }
    }

    fn r#ref(&self) {
        self.state.with_handle(|handle| handle.r#ref());
    }

    fn unref(&self) {
        self.state.with_handle(|handle| handle.unref());
    }

    fn terminate(&self) -> i64 {
        self.state.terminate()
    }
}

pub fn start_native_sqlite_thread(
    native: Arc<dyn NativeModule>,
    options: SqliteThreadOptions,
) -> NativeThread {
    NativeThread::from_parts(true, |on_reply| native.sqlite_worker(options, on_reply))
}

pub fn start_native_checkpoint_thread(
    native: Arc<dyn NativeModule>,
    filename: &str,
    frames: u64,
    idle_ms: u64,
) -> NativeThread {
    NativeThread::from_parts(false, |on_reply| {
        native.checkpoint_worker(filename, frames, idle_ms, on_reply)
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use serde_json::json;

    use super::*;

    struct FakeHandle {
        posted: Mutex<Vec<Value>>,
        refs: AtomicUsize,
        unrefs: AtomicUsize,
        terminated: AtomicBool,
    }

    impl FakeHandle {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                posted: Mutex::new(Vec::new()),
                refs: AtomicUsize::new(0),
                unrefs: AtomicUsize::new(0),
                terminated: AtomicBool::new(false),
            })
        }
    }

    impl NativeHandle for FakeHandle {
        fn post_message(&self, message: Value) {
            self.posted.lock().unwrap().push(message);
        }

        fn r#ref(&self) {
            self.refs.fetch_add(1, Ordering::SeqCst);
        }

        fn unref(&self) {
            self.unrefs.fetch_add(1, Ordering::SeqCst);
        }

        fn terminate(&self) {
            self.terminated.store(true, Ordering::SeqCst);
        }
    }

    fn state_with_handle(replies_on_exit: bool) -> (Arc<NativeThreadState>, Arc<FakeHandle>) {
        let handle = FakeHandle::new();
        let state = Arc::new(NativeThreadState::new(replies_on_exit));
        state.set_handle(handle.clone());
        (state, handle)
    }

    #[test]
    fn cargo_output_names_match_each_platform() {
        assert_eq!(LIBRARY, "ortres_sqlite_worker.node");
        assert_eq!(cargo_output("win32"), "ortres_sqlite_worker.dll");
        assert_eq!(cargo_output("darwin"), "libortres_sqlite_worker.dylib");
        assert_eq!(cargo_output("linux"), "libortres_sqlite_worker.so");
    }

    #[test]
    fn candidates_use_override_or_staged_and_dev_paths() {
        assert_eq!(
            candidates_for(
                Some("custom.node"),
                Path::new("/here"),
                Path::new("/bin/node"),
                "linux",
                "x64"
            ),
            vec!["custom.node".to_owned()]
        );
        let fallback = candidates_for(
            Some(""),
            Path::new("/here"),
            Path::new("/bin/node"),
            "linux",
            "x64",
        );
        assert_eq!(fallback.len(), 3);
        assert!(fallback[0].contains("sqlite-worker"));
        assert!(fallback[0].contains("linux-x64"));
        assert!(fallback[0].ends_with("ortres_sqlite_worker.node"));
        assert!(fallback[1].starts_with("/bin"));
        assert!(fallback[2].ends_with("libortres_sqlite_worker.so"));
        let one = candidates_for(
            Some("1"),
            Path::new("/here"),
            Path::new("/bin/node"),
            "linux",
            "x64",
        );
        assert_eq!(one, fallback);
        let windows = candidates_for(
            None,
            Path::new("/here"),
            Path::new("/bin/node"),
            "win32",
            "x64",
        );
        assert!(windows[2].ends_with("ortres_sqlite_worker.dll"));
    }

    #[test]
    fn messages_flow_until_terminated() {
        let (state, handle) = state_with_handle(true);
        let thread = NativeThread {
            state: state.clone(),
        };
        state.reply(json!({"id": 1}));
        assert_eq!(state.drain_messages(), vec![json!({"id": 1})]);
        thread.post_message(json!({"id": 2}));
        assert_eq!(handle.posted.lock().unwrap().len(), 1);
        assert_eq!(thread.terminate(), 1);
        assert!(handle.terminated.load(Ordering::SeqCst));
        thread.post_message(json!({"id": 3}));
        assert_eq!(handle.posted.lock().unwrap().len(), 1);
        state.reply(json!({"id": 4}));
        assert!(state.drain_messages().is_empty());
    }

    #[test]
    fn exit_reply_unrefs_and_reports_its_code() {
        let (state, handle) = state_with_handle(true);
        state.reply(json!({"type": "exit", "code": 7}));
        assert_eq!(handle.unrefs.load(Ordering::SeqCst), 1);
        assert_eq!(state.exit_code(), Some(7));
        let (state, handle) = state_with_handle(true);
        state.reply(json!({"type": "exit"}));
        assert_eq!(handle.unrefs.load(Ordering::SeqCst), 1);
        assert_eq!(state.exit_code(), Some(1));
        let (state, handle) = state_with_handle(true);
        state.terminate();
        state.reply(json!({"type": "exit", "code": 7}));
        assert_eq!(handle.unrefs.load(Ordering::SeqCst), 1);
        assert_eq!(state.exit_code(), Some(1));
    }

    #[test]
    fn checkpoint_thread_terminates_without_an_exit_reply() {
        let (state, handle) = state_with_handle(false);
        let thread = NativeThread {
            state: state.clone(),
        };
        assert_eq!(thread.terminate(), 1);
        assert_eq!(state.exit_code(), Some(1));
        assert_eq!(handle.unrefs.load(Ordering::SeqCst), 1);
        assert!(handle.terminated.load(Ordering::SeqCst));
        thread.r#ref();
        thread.unref();
        assert_eq!(handle.refs.load(Ordering::SeqCst), 1);
        assert_eq!(handle.unrefs.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn start_helpers_pass_options_and_route_replies() {
        struct FakeModule {
            options: Mutex<Option<SqliteThreadOptions>>,
            checkpoint: Mutex<Option<(String, u64, u64)>>,
            handle: Arc<FakeHandle>,
        }

        impl NativeModule for FakeModule {
            fn sqlite_worker(
                &self,
                options: SqliteThreadOptions,
                on_reply: OnReply,
            ) -> Arc<dyn NativeHandle> {
                *self.options.lock().unwrap() = Some(options);
                on_reply(json!({"type": "ready"}));
                self.handle.clone()
            }

            fn checkpoint_worker(
                &self,
                filename: &str,
                frames: u64,
                idle_ms: u64,
                _on_reply: OnReply,
            ) -> Arc<dyn NativeHandle> {
                *self.checkpoint.lock().unwrap() = Some((filename.to_owned(), frames, idle_ms));
                self.handle.clone()
            }
        }

        let module = Arc::new(FakeModule {
            options: Mutex::new(None),
            checkpoint: Mutex::new(None),
            handle: FakeHandle::new(),
        });
        let options = SqliteThreadOptions {
            filename: "data.sqlite".to_owned(),
            read_only: true,
            require_wal: true,
            prepare_cache_size: 200,
        };
        let thread = start_native_sqlite_thread(module.clone(), options.clone());
        assert_eq!(module.options.lock().unwrap().as_ref(), Some(&options));
        let state = thread.state.clone();
        assert_eq!(state.drain_messages(), vec![json!({"type": "ready"})]);
        let checkpoint = start_native_checkpoint_thread(module.clone(), "wal.sqlite", 5, 20);
        assert_eq!(
            module.checkpoint.lock().unwrap().as_ref(),
            Some(&("wal.sqlite".to_owned(), 5, 20))
        );
        assert_eq!(checkpoint.terminate(), 1);
        assert_eq!(module.handle.unrefs.load(Ordering::SeqCst), 1);
    }
}
