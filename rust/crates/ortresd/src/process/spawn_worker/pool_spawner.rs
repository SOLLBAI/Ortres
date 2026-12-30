#![allow(dead_code)]
//! `layer` and `layerServer`: the server's `ChildProcessSpawner` over the launcher threads.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::future::BoxFuture;
use futures::stream::{self, BoxStream, StreamExt as _};
use ortres_shared::env_trampoline::supports_env_chdir;
use serde_json::{Value, json};

use super::spawn_worker::{
    PooledChild, ServerSpawner, SpawnOptions, SpawnWorkerPool, layer_server,
};
use crate::process::node_child_process_spawner::{
    NodeChildProcessSpawner, Signal, await_group_exit, check_working_directory, end_left_behind,
    signal_group,
};
use crate::process_runner::{ChildProcessHandle, ChildProcessSpawner};

/// `layer`. Dropping it closes its pool.
pub struct PoolSpawner {
    pool: Arc<SpawnWorkerPool>,
}

impl PoolSpawner {
    pub fn new(platform: &str) -> Self {
        Self {
            pool: SpawnWorkerPool::live(platform),
        }
    }
}

impl Drop for PoolSpawner {
    fn drop(&mut self) {
        self.pool.close();
    }
}

/// `layerServer`.
pub fn server_spawner(platform: &str) -> Arc<dyn ChildProcessSpawner> {
    match layer_server(platform, supports_env_chdir) {
        ServerSpawner::Workers => Arc::new(PoolSpawner::new(platform)),
        ServerSpawner::Native => Arc::new(NodeChildProcessSpawner::default()),
    }
}

fn to_platform_error(method: &str, message: &str, invocation: &str) -> Value {
    let tag = if message.ends_with("ENOENT") {
        "NotFound"
    } else if message.ends_with("EACCES") {
        "PermissionDenied"
    } else {
        "Unknown"
    };
    json!({
        "_tag": "PlatformError",
        "reason": {
            "_tag": tag,
            "module": "ChildProcess",
            "method": method,
            "pathOrDescriptor": invocation,
            "description": message,
        },
        "message": format!("{tag}: ChildProcess.{method} ({invocation}): {message}"),
    })
}

impl ChildProcessSpawner for PoolSpawner {
    fn spawn(
        &self,
        command: String,
        args: Vec<String>,
        cwd: Option<String>,
        env: Option<HashMap<String, String>>,
        extend_env: bool,
        shell: bool,
        force_kill_after_ms: u64,
    ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, Value>> {
        let pool = Arc::clone(&self.pool);
        Box::pin(async move {
            check_working_directory(cwd.as_deref()).await?;
            let mut rest = serde_json::Map::from_iter([
                ("detached".to_owned(), json!(!cfg!(windows))),
                ("shell".to_owned(), json!(shell)),
                ("windowsHide".to_owned(), json!(true)),
            ]);
            if let Some(cwd) = cwd {
                rest.insert("cwd".to_owned(), json!(cwd));
            }
            if let Some(env) = env {
                let mut merged: HashMap<String, String> = HashMap::new();
                if extend_env {
                    merged.extend(std::env::vars_os().map(|(name, value)| {
                        (
                            name.to_string_lossy().into_owned(),
                            value.to_string_lossy().into_owned(),
                        )
                    }));
                    if cfg!(windows) {
                        merged.retain(|name, _| {
                            !env.keys().any(|key| key.eq_ignore_ascii_case(name))
                        });
                    }
                }
                merged.extend(env);
                rest.insert("env".to_owned(), json!(merged));
            }
            let child = pool.spawn(&command, &args, SpawnOptions { rest, signal: None });
            let invocation = std::iter::once(command.as_str())
                .chain(args.iter().map(String::as_str))
                .collect::<Vec<_>>()
                .join(" ");
            // Owned before the wait, so an abandoned launch is ended too.
            let handle = PooledHandle {
                child: Arc::clone(&child),
                pool,
                invocation: Arc::from(invocation.as_str()),
                force_kill_after: Duration::from_millis(force_kill_after_ms),
                runtime: tokio::runtime::Handle::current(),
                stdin: Mutex::new(true),
            };
            child
                .spawned()
                .await
                .map_err(|message| to_platform_error("spawn", &message, &invocation))?;
            Ok(Arc::new(handle) as Arc<dyn ChildProcessHandle>)
        })
    }
}

struct PooledHandle {
    child: Arc<PooledChild>,
    pool: Arc<SpawnWorkerPool>,
    invocation: Arc<str>,
    force_kill_after: Duration,
    runtime: tokio::runtime::Handle,
    /// Whether stdin is still open.
    stdin: Mutex<bool>,
}

impl Drop for PooledHandle {
    fn drop(&mut self) {
        self.runtime.spawn(end(
            Arc::clone(&self.child),
            Arc::clone(&self.pool),
            self.force_kill_after,
        ));
    }
}

/// What closing the scope of a native child does.
async fn end(child: Arc<PooledChild>, pool: Arc<SpawnWorkerPool>, force_kill_after: Duration) {
    terminate(&child, &pool, force_kill_after).await;
    // Output nobody reads would keep the worker waiting for the child's `close`. The worker and
    // this task hold the other two references.
    if Arc::strong_count(&child) <= 2 {
        let drain = async {
            for fd in 1..child.with(|child| child.stdio.len()) {
                while child.next(fd).await.is_some() {}
            }
        };
        let _ = tokio::time::timeout(force_kill_after, drain).await;
    }
}

async fn terminate(child: &PooledChild, pool: &SpawnWorkerPool, force_kill_after: Duration) {
    if child.spawned().await.is_err() {
        return;
    }
    let pid = child.pid().and_then(|pid| u32::try_from(pid).ok());
    if child.with(|child| child.exited) {
        end_left_behind(pid, force_kill_after).await;
        return;
    }
    if cfg!(windows) {
        if let Some(pid) = pid {
            pool.kill_tree(i64::from(pid), Box::new(|| {}));
        }
        return;
    }
    if !signal_group(pid, Signal::Term).await {
        child.kill();
    }
    let leader_and_group = async {
        let _ = child.exited().await;
        await_group_exit(pid).await;
    };
    if tokio::time::timeout(force_kill_after, leader_and_group)
        .await
        .is_err()
    {
        signal_group(pid, Signal::Kill).await;
        child.with(|child| child.kill("SIGKILL"));
    }
}

impl PooledHandle {
    fn output(&self, fd: usize) -> BoxStream<'static, Result<Vec<u8>, Value>> {
        stream::unfold(Arc::clone(&self.child), move |child| async move {
            let chunk = child.next(fd).await?;
            Some((Ok(chunk), child))
        })
        .boxed()
    }
}

impl ChildProcessHandle for PooledHandle {
    fn stdout(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
        self.output(1)
    }

    fn stderr(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
        self.output(2)
    }

    /// Writes `input` and ends stdin.
    fn write_stdin(&self, input: Vec<u8>) -> BoxFuture<'static, Result<(), Value>> {
        let open = std::mem::take(&mut *self.stdin.lock().unwrap_or_else(PoisonError::into_inner));
        let child = Arc::clone(&self.child);
        let invocation = Arc::clone(&self.invocation);
        Box::pin(async move {
            if !open {
                return Ok(());
            }
            let written = child.write_all(0, &input).await;
            child.end(0).await;
            written
                .map_err(|message| to_platform_error("fromWritable(stdin)", &message, &invocation))
        })
    }

    fn exit_code(&self) -> BoxFuture<'static, Result<i32, Value>> {
        let child = Arc::clone(&self.child);
        let invocation = Arc::clone(&self.invocation);
        Box::pin(async move {
            let reason = match child.exited().await {
                Ok((Some(code), _)) => match i32::try_from(code) {
                    Ok(code) => return Ok(code),
                    Err(error) => error.to_string(),
                },
                Ok((None, signal)) => format!(
                    "Process interrupted due to receipt of signal: '{}'",
                    signal.unwrap_or_default()
                ),
                Err(message) => message,
            };
            Err(to_platform_error("exitCode", &reason, &invocation))
        })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::io::{BufRead as _, Read as _, Write as _};

    use pretty_assertions::assert_eq;
    use tokio::sync::watch;

    use super::super::spawn_worker::{ChildEvent, spawn_piped};
    use super::*;

    const FIXTURE_ENV: &str = "ORTRES_SPAWN_WORKER_FIXTURE";
    /// Ends what the test harness prints before the fixture runs.
    const START: &str = "\u{1}fixture\u{1}";

    /// The test binary runs itself with only this test, as TS runs `node -e`.
    #[test]
    fn child_fixture() {
        let Ok(mode) = std::env::var(FIXTURE_ENV) else {
            return;
        };
        let mut out = std::io::stdout();
        let mut write = |text: &str| {
            out.write_all(text.as_bytes()).unwrap();
            out.flush().unwrap();
        };
        write(START);
        let mut input = String::new();
        let mut code = 0;
        match mode.as_str() {
            "large" => {
                std::io::stdin().read_to_string(&mut input).unwrap();
                let cwd = std::env::current_dir().unwrap();
                let value = std::env::var("SPAWN_WORKER_TEST").unwrap();
                let literal = std::env::args().next_back().unwrap();
                write(&json!([input, cwd, value, literal]).to_string());
                write("\n");
                write(&"a".repeat(1024 * 1024));
                std::io::stderr()
                    .write_all("b".repeat(1024 * 1024).as_bytes())
                    .unwrap();
            }
            "late" => write(&std::env::var("SPAWN_WORKER_LATE").unwrap_or_default()),
            "upper" => {
                std::io::stdin().read_to_string(&mut input).unwrap();
                write(&input.to_uppercase());
            }
            "eof" => {
                std::io::stdin().read_to_string(&mut input).unwrap();
                write("eof");
            }
            "exit23" => code = 23,
            "ok" => write("ok"),
            "until-stdin" => {
                write("ready");
                std::io::stdin().lock().read_line(&mut input).unwrap();
            }
            "pid" => {
                write(&format!("{}\n", std::process::id()));
                std::io::stdin().read_to_string(&mut input).unwrap();
            }
            "detached-grandchild" => {
                let mut command = std::process::Command::new(std::env::current_exe().unwrap());
                command
                    .args(fixture_args(&[]))
                    .env(FIXTURE_ENV, "sleep")
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null());
                #[cfg(windows)]
                std::os::windows::process::CommandExt::creation_flags(&mut command, 0x208);
                write(&format!("{}\n", command.spawn().unwrap().id()));
                std::io::stdin().read_to_string(&mut input).unwrap();
            }
            "sleep" => std::thread::sleep(Duration::from_secs(600)),
            other => panic!("unknown fixture {other}"),
        }
        std::process::exit(code);
    }

    fn fixture_args(extra: &[&str]) -> Vec<String> {
        let module = module_path!().split_once("::").unwrap().1;
        let test = format!("{module}::child_fixture");
        ["--exact", "--nocapture", "--test-threads=1", &test]
            .iter()
            .chain(extra)
            .map(|arg| (*arg).to_owned())
            .collect()
    }

    fn fixture_command() -> String {
        std::env::current_exe()
            .unwrap()
            .to_string_lossy()
            .into_owned()
    }

    async fn start(
        spawner: &PoolSpawner,
        mode: &str,
        extra: &[&str],
        cwd: Option<String>,
    ) -> Arc<dyn ChildProcessHandle> {
        let env = HashMap::from([
            (FIXTURE_ENV.to_owned(), mode.to_owned()),
            ("SPAWN_WORKER_TEST".to_owned(), "inherited value".to_owned()),
        ]);
        spawner
            .spawn(
                fixture_command(),
                fixture_args(extra),
                cwd,
                Some(env),
                true,
                false,
                1_000,
            )
            .await
            .unwrap()
    }

    fn spawner() -> PoolSpawner {
        PoolSpawner::new(if cfg!(windows) { "win32" } else { "linux" })
    }

    /// Everything the fixture wrote, or up to `until`.
    async fn text_until(child: &Arc<dyn ChildProcessHandle>, until: Option<&str>) -> String {
        let mut stdout = child.stdout();
        let mut bytes = Vec::new();
        while let Some(chunk) = stdout.next().await {
            bytes.extend(chunk.unwrap());
            if let Some(until) = until
                && let Some((_, text)) = String::from_utf8_lossy(&bytes).split_once(START)
                && text.ends_with(until)
            {
                break;
            }
        }
        let output = String::from_utf8(bytes).unwrap();
        output.split_once(START).unwrap().1.to_owned()
    }

    async fn text(child: &Arc<dyn ChildProcessHandle>) -> String {
        text_until(child, None).await
    }

    // TS: "preserves stdin, large output, env, cwd, literal args and additional descriptors"
    #[tokio::test]
    async fn preserves_stdin_large_output_env_cwd_and_literal_args() {
        let spawner = spawner();
        let literal = "quote' \" $HOME; * & %PATH%";
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().canonicalize().unwrap();
        for _ in 0..3 {
            let cwd_text = cwd.to_string_lossy().into_owned();
            let child = start(&spawner, "large", &[literal], Some(cwd_text)).await;
            let stderr = async {
                let chunks: Vec<_> = child.stderr().collect().await;
                chunks
                    .into_iter()
                    .flat_map(Result::unwrap)
                    .collect::<Vec<u8>>()
            };
            let (written, stdout, stderr, code) = tokio::join!(
                child.write_stdin(b"stdin value".to_vec()),
                text(&child),
                stderr,
                child.exit_code()
            );
            written.unwrap();
            let (line, rest) = stdout.split_once('\n').unwrap();
            let line: Value = serde_json::from_str(line).unwrap();
            assert_eq!(line[0], "stdin value");
            let child_cwd = std::path::Path::new(line[1].as_str().unwrap());
            assert_eq!(child_cwd.canonicalize().unwrap(), cwd);
            assert_eq!(line[2], "inherited value");
            assert_eq!(line[3], literal);
            assert!(rest == "a".repeat(1024 * 1024));
            assert!(stderr == "b".repeat(1024 * 1024).into_bytes());
            assert_eq!(code, Ok(0));
        }

        let reader = start(&spawner, "eof", &[], None).await;
        reader.write_stdin(Vec::new()).await.unwrap();
        assert_eq!(text(&reader).await, "eof");

        let source = start(&spawner, "ok", &[], None).await;
        let piped = text(&source).await;
        let sink = start(&spawner, "upper", &[], None).await;
        sink.write_stdin(piped.into_bytes()).await.unwrap();
        assert_eq!(text(&sink).await, "OK");
        assert_eq!(sink.exit_code().await, Ok(0));
    }

    fn spawn_with_fd3(
        spawner: &PoolSpawner,
        kind: &str,
        command: &str,
        args: &[String],
    ) -> Arc<PooledChild> {
        let rest = json!({ "stdio": ["ignore", "ignore", "ignore", kind] });
        spawner.pool.spawn(
            command,
            args,
            SpawnOptions {
                rest: rest.as_object().unwrap().clone(),
                signal: None,
            },
        )
    }

    // TS: "preserves stdin, large output, env, cwd, literal args and additional descriptors", the
    // fd 3 part.
    #[cfg(unix)]
    #[tokio::test]
    async fn additional_descriptors_carry_both_directions() {
        let spawner = spawner();
        let shell = |script: &str| {
            spawn_with_fd3(&spawner, "pipe", "/bin/sh", &["-c".into(), script.into()])
        };
        let read_all = async |child: &PooledChild| {
            let mut bytes = Vec::new();
            while let Some(chunk) = child.next(3).await {
                bytes.extend(chunk);
            }
            String::from_utf8(bytes).unwrap()
        };
        let both = async {
            let extra = shell("printf 'fd3 value' >&3");
            let (fd3, exit) = tokio::join!(read_all(&extra), extra.exited());
            assert_eq!(fd3, "fd3 value");
            assert_eq!(exit, Ok((Some(0), None)));

            let echo = shell("cat <&3 >&3");
            echo.write_all(3, b"both ways").await.unwrap();
            echo.end(3).await;
            assert_eq!(read_all(&echo).await, "both ways");
            assert_eq!(echo.exited().await, Ok((Some(0), None)));
        };
        tokio::time::timeout(Duration::from_secs(60), both)
            .await
            .unwrap();
    }

    // TS: "preserves stdin, large output, env, cwd, literal args and additional descriptors", the
    // fd 3 part.
    #[cfg(windows)]
    #[tokio::test]
    async fn additional_descriptors_carry_both_directions() {
        const LARGE: usize = 1024 * 1024;
        let spawner = spawner();
        let node = |kind: &str, script: &str| {
            spawn_with_fd3(&spawner, kind, "node", &["-e".into(), script.into()])
        };
        let read_all = async |child: &PooledChild| {
            let mut bytes = Vec::new();
            while let Some(chunk) = child.next(3).await {
                bytes.extend(chunk);
            }
            bytes
        };
        let both = async {
            let extra = node("pipe", "require('node:fs').writeSync(3, 'fd3 value')");
            let (fd3, exit) = tokio::join!(read_all(&extra), extra.exited());
            assert_eq!(fd3, b"fd3 value");
            assert_eq!(exit, Ok((Some(0), None)));

            // The child's end of "pipe" does one thing at a time, so there a script that reads
            // and writes at once hangs under Node's own spawn too.
            for (kind, script) in [
                (
                    "pipe",
                    "const fs = require('node:fs');
                     const all = Buffer.alloc(1024 * 1024);
                     for (let at = 0; at < all.length;)
                       at += fs.readSync(3, all, at, all.length - at, null);
                     for (let at = 0; at < all.length;) at += fs.writeSync(3, all, at);
                     process.exit(fs.readSync(3, all) === 0 ? 7 : 8);",
                ),
                (
                    "overlapped",
                    "const socket = new (require('node:net').Socket)({ fd: 3 });
                     socket.on('data', (chunk) => socket.write(chunk));
                     socket.on('end', () => process.exit(7));",
                ),
            ] {
                // Sends everything back, then reports the end through its exit code.
                let echo = node(kind, script);
                let sent: Vec<u8> = (0..LARGE).map(|index| (index % 251) as u8).collect();
                let receive = async {
                    let mut received = Vec::new();
                    while received.len() < LARGE {
                        received.extend(echo.next(3).await.unwrap());
                    }
                    received
                };
                let (written, received) = tokio::join!(echo.write_all(3, &sent), receive);
                written.unwrap();
                assert!(received == sent);
                echo.end(3).await;
                assert_eq!(read_all(&echo).await, b"");
                assert_eq!(echo.exited().await, Ok((Some(7), None)));
            }

            let killed = node("pipe", "require('node:fs').readSync(3, Buffer.alloc(1))");
            killed.spawned().await.unwrap();
            assert!(killed.kill());
            let (code, signal) = killed.exited().await.unwrap();
            assert_eq!((code, signal.as_deref()), (None, Some("SIGTERM")));
            assert_eq!(read_all(&killed).await, b"");
        };
        tokio::time::timeout(Duration::from_secs(60), both)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn refuses_descriptors_it_cannot_pass_on() {
        let spawner = spawner();
        let child = spawn_with_fd3(&spawner, "inherit", &fixture_command(), &fixture_args(&[]));
        assert!(child.spawned().await.unwrap_err().contains("ENOTSUP"));
    }

    // TS: "reports launch errors and exit codes, and keeps launching after either"
    #[tokio::test]
    async fn reports_launch_errors_and_exit_codes_and_keeps_launching_after_either() {
        let spawner = spawner();
        let missing = spawner.spawn(
            "t3-missing-command-25245".to_owned(),
            Vec::new(),
            None,
            None,
            false,
            false,
            1_000,
        );
        let error = missing.await.err().unwrap();
        assert_eq!(error["reason"]["_tag"], "NotFound");
        assert_eq!(
            error["reason"]["description"],
            "spawn t3-missing-command-25245 ENOENT"
        );
        let failed = start(&spawner, "exit23", &[], None).await;
        assert_eq!(failed.exit_code().await, Ok(23));
        let healthy = start(&spawner, "ok", &[], None).await;
        assert_eq!(text(&healthy).await, "ok");
        assert_eq!(healthy.exit_code().await, Ok(0));
    }

    #[tokio::test]
    async fn names_a_deleted_folder_before_it_looks_for_the_program_and_keeps_launching() {
        let spawner = spawner();
        let dir = tempfile::tempdir().unwrap();
        let gone = dir.path().to_str().unwrap().to_owned();
        dir.close().unwrap();
        let refused = spawner.spawn(
            "t3-missing-command-25245".to_owned(),
            Vec::new(),
            Some(gone.clone()),
            None,
            false,
            false,
            1_000,
        );
        let error = refused.await.err().unwrap();
        assert_eq!(error["reason"]["_tag"], "NotFound");
        assert_eq!(error["reason"]["module"], "FileSystem");
        assert_eq!(error["reason"]["pathOrDescriptor"], gone);
        let healthy = start(&spawner, "ok", &[], None).await;
        assert_eq!(text(&healthy).await, "ok");
    }

    // TS: "a short child's output ends while a sibling launched beside it still runs"
    #[tokio::test]
    async fn a_short_childs_output_ends_while_a_sibling_launched_beside_it_still_runs() {
        let spawner = spawner();
        // Workers that own a child stay alive, so each round's two launches land on warm workers.
        let holders =
            futures::future::join_all((0..4).map(|_| start(&spawner, "until-stdin", &[], None)))
                .await;
        for holder in &holders {
            assert_eq!(text_until(holder, Some("ready")).await, "ready");
        }
        for _ in 0..20 {
            let (sibling, output) =
                tokio::join!(start(&spawner, "until-stdin", &[], None), async {
                    text(&start(&spawner, "ok", &[], None).await).await
                });
            assert_eq!(output, "ok");
            let exited = sibling.exit_code();
            assert!(futures::FutureExt::now_or_never(exited).is_none());
        }
    }

    fn piped(mode: &str, signal: Option<watch::Receiver<bool>>) -> Arc<PooledChild> {
        let mut env: serde_json::Map<String, Value> = std::env::vars()
            .map(|(name, value)| (name, json!(value)))
            .collect();
        env.insert(FIXTURE_ENV.to_owned(), json!(mode));
        spawn_piped(
            &fixture_command(),
            &fixture_args(&[]),
            SpawnOptions {
                rest: serde_json::Map::from_iter([("env".to_owned(), Value::Object(env))]),
                signal,
            },
        )
    }

    // TS: "kills running commands, detached or not, and on scope interruption"
    #[tokio::test]
    async fn kills_running_commands_detached_or_not_and_on_scope_interruption() {
        let spawner = spawner();
        for detached in [true, false] {
            let mut env: serde_json::Map<String, Value> = std::env::vars()
                .map(|(name, value)| (name, json!(value)))
                .collect();
            env.insert(FIXTURE_ENV.to_owned(), json!("pid"));
            let child = spawner.pool.spawn(
                &fixture_command(),
                &fixture_args(&[]),
                SpawnOptions {
                    rest: serde_json::Map::from_iter([
                        ("env".to_owned(), Value::Object(env)),
                        ("detached".to_owned(), json!(detached)),
                    ]),
                    signal: None,
                },
            );
            let pid = read_pid(&child).await;
            assert_eq!(child.pid(), Some(pid));
            assert!(child.kill());
            let (code, signal) = child.exited().await.unwrap();
            assert_eq!((code, signal.as_deref()), (None, Some("SIGTERM")));
        }

        let scoped = start(&spawner, "pid", &[], None).await;
        let exited = scoped.exit_code();
        drop(scoped);
        assert_ne!(exited.await, Ok(0));

        // Direct callers such as the Claude adapter pass an AbortSignal.
        let (_abort, signal) = watch::channel(true);
        let direct = piped("pid", Some(signal));
        direct.exited().await.unwrap();
        assert!(direct.with(|child| child.killed));
    }

    // TS: the Windows part of "kills running commands, detached or not, and on scope interruption"
    #[cfg(windows)]
    #[tokio::test]
    async fn a_piped_kill_ends_a_detached_grandchild() {
        let cli = piped("detached-grandchild", None);
        let grandchild = read_pid(&cli).await;
        assert!(is_alive(grandchild));
        cli.kill();
        cli.exited().await.unwrap();
        let survived = is_alive(grandchild);
        if survived {
            super::super::thread_worker::kill_pid(grandchild);
        }
        assert!(!survived);
    }

    #[cfg(windows)]
    fn is_alive(pid: i64) -> bool {
        let output = std::process::Command::new("tasklist")
            .args(["/NH", "/FI", &format!("PID eq {pid}")])
            .output()
            .unwrap();
        String::from_utf8_lossy(&output.stdout).contains(&format!(" {pid} "))
    }

    async fn read_pid(child: &PooledChild) -> i64 {
        let mut bytes = Vec::new();
        loop {
            bytes.extend(child.next(1).await.unwrap());
            if let Some((_, text)) = String::from_utf8_lossy(&bytes).split_once(START)
                && let Some(pid) = text.strip_suffix('\n')
            {
                return pid.trim().parse().unwrap();
            }
        }
    }

    // TS: "runs children on a launcher thread where the server thread would wait on them"
    #[tokio::test]
    async fn a_launcher_thread_owns_the_child() {
        let child = piped("until-stdin", None);
        child.spawned().await.unwrap();
        let (sender, thread) = watch::channel(None);
        child.on(Arc::new(move |event| {
            if matches!(event, ChildEvent::Exit(..)) {
                sender.send_replace(std::thread::current().name().map(str::to_owned));
            }
        }));
        child.write_all(0, b"\n").await.unwrap();
        child.exited().await.unwrap();
        let mut thread = thread;
        let name = thread.wait_for(Option::is_some).await.unwrap().clone();
        assert_eq!(name.as_deref(), Some("ortres-spawn-worker"));
    }
}
