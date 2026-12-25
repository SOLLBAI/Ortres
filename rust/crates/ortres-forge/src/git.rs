//! Runs git the way `VcsProcess` in apps/server/src/vcs/VcsProcess.ts does, so its
//! output matches Node's: the same executable (Node resolves it, see sidecar.ts),
//! inherited repository selectors removed, `LANGUAGE=C`, and the server's git config.

use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

/// Removed so git finds the repository from its working directory.
const REPOSITORY_SELECTORS: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
];

/// `SERVER_GIT_CONFIG` in VcsProcess.ts.
const SERVER_GIT_CONFIG: &[(&str, &str)] = &[
    ("safe.bareRepository", "explicit"),
    ("maintenance.auto", "false"),
    ("gc.auto", "0"),
];

pub enum GitRun {
    Output(String),
    /// Node answers its empty result: git failed, timed out or was killed.
    Failed,
    /// Node answers: git could not start, or its output is not text Rust can match.
    Defer,
}

/// Runs `git <args>` in `cwd`, stopping it after `timeout` or `max_output` bytes.
pub async fn run(
    git: &str,
    args: &[&str],
    cwd: &str,
    timeout: Duration,
    max_output: usize,
) -> GitRun {
    // Node appends to an inherited GIT_CONFIG_COUNT, or adds nothing when it is invalid.
    if std::env::vars_os().any(|(key, _)| {
        key.to_str()
            .is_some_and(|key| key.eq_ignore_ascii_case("GIT_CONFIG_COUNT"))
    }) {
        return GitRun::Defer;
    }
    let mut command = Command::new(git);
    command
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .env("LANGUAGE", "C")
        .env("GIT_CONFIG_COUNT", SERVER_GIT_CONFIG.len().to_string());
    for name in REPOSITORY_SELECTORS {
        command.env_remove(name);
    }
    for (index, (key, value)) in SERVER_GIT_CONFIG.iter().enumerate() {
        command
            .env(format!("GIT_CONFIG_KEY_{index}"), key)
            .env(format!("GIT_CONFIG_VALUE_{index}"), value);
    }
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let Ok(mut child) = command.spawn() else {
        return GitRun::Defer;
    };
    let Some(stdout) = child.stdout.take() else {
        return GitRun::Defer;
    };
    let finished = tokio::time::timeout(timeout, async move {
        let mut output = Vec::new();
        let limit = u64::try_from(max_output)
            .unwrap_or(u64::MAX)
            .saturating_add(1);
        if stdout.take(limit).read_to_end(&mut output).await.is_err() {
            return GitRun::Defer;
        }
        // Node keeps the first bytes of a longer output, cut mid-entry.
        if output.len() > max_output {
            return GitRun::Defer;
        }
        match child.wait().await {
            Ok(status) if status.success() => match String::from_utf8(output) {
                Ok(text) => GitRun::Output(text),
                Err(_) => GitRun::Defer,
            },
            Ok(_) => GitRun::Failed,
            Err(_) => GitRun::Defer,
        }
    })
    .await;
    finished.unwrap_or(GitRun::Failed)
}

/// What a finished git run printed, for callers that read failures too.
pub struct GitOutput {
    pub success: bool,
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// Like `run`, but keeps the exit status and stderr. `None` means Node answers:
/// git could not start, timed out, printed too much or printed non-UTF-8 text.
pub async fn capture(
    git: &str,
    args: &[&str],
    cwd: &str,
    env: &[(&str, &str)],
    timeout: Duration,
    max_output: usize,
) -> Option<GitOutput> {
    capture_input(git, args, cwd, env, None, timeout, max_output).await
}

/// `capture` with `stdin` written to git first.
pub async fn capture_input(
    git: &str,
    args: &[&str],
    cwd: &str,
    env: &[(&str, &str)],
    stdin: Option<Vec<u8>>,
    timeout: Duration,
    max_output: usize,
) -> Option<GitOutput> {
    let mut child = spawn(git, args, cwd, env, stdin.is_some())?;
    let input = child.stdin.take();
    let stdout = child.stdout.take()?;
    let stderr = child.stderr.take()?;
    let limit = u64::try_from(max_output)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    let finished = tokio::time::timeout(timeout, async move {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let mut stdout = stdout.take(limit);
        let mut stderr = stderr.take(limit);
        let write = async {
            if let (Some(mut pipe), Some(bytes)) = (input, stdin) {
                use tokio::io::AsyncWriteExt;
                // git may exit before reading its input; Node ignores that too.
                let _ = pipe.write_all(&bytes).await;
            }
        };
        let (_, read_out, read_err) = tokio::join!(
            write,
            stdout.read_to_end(&mut out),
            stderr.read_to_end(&mut err),
        );
        if read_out.is_err()
            || read_err.is_err()
            || out.len() > max_output
            || err.len() > max_output
        {
            return None;
        }
        let status = child.wait().await.ok()?;
        Some(GitOutput {
            success: status.success(),
            code: status.code(),
            stdout: String::from_utf8(out).ok()?,
            stderr: String::from_utf8_lossy(&err).into_owned(),
        })
    })
    .await;
    finished.ok().flatten()
}

/// What a run with `appendTruncationMarker` kept: the first `max_output` bytes of stdout.
pub struct TruncatedOutput {
    pub success: bool,
    pub stdout: Vec<u8>,
    pub truncated: bool,
}

/// Like `capture`, but as Node's `appendTruncationMarker` reads: it keeps the
/// first `max_output` bytes of stdout and drains the rest, so git still exits
/// normally. Stdout is raw bytes for the caller to decode.
pub async fn capture_truncating(
    git: &str,
    args: &[&str],
    cwd: &str,
    timeout: Duration,
    max_output: usize,
) -> Option<TruncatedOutput> {
    let mut child = spawn(git, args, cwd, &[], false)?;
    let mut stdout = child.stdout.take()?;
    let stderr = child.stderr.take()?;
    let finished = tokio::time::timeout(timeout, async move {
        let mut kept = Vec::new();
        let mut truncated = false;
        let mut buffer = vec![0u8; 64 * 1024];
        let read_out = async {
            loop {
                let read = stdout.read(&mut buffer).await?;
                if read == 0 {
                    return Ok::<(), std::io::Error>(());
                }
                let room = max_output.saturating_sub(kept.len());
                let chunk = buffer.get(..read).unwrap_or_default();
                if chunk.len() > room {
                    truncated = true;
                }
                kept.extend_from_slice(chunk.get(..room.min(chunk.len())).unwrap_or_default());
            }
        };
        let mut sink = tokio::io::sink();
        let mut stderr = stderr;
        let (read_out, read_err) = tokio::join!(read_out, tokio::io::copy(&mut stderr, &mut sink));
        if read_out.is_err() || read_err.is_err() {
            return None;
        }
        let status = child.wait().await.ok()?;
        Some(TruncatedOutput {
            success: status.success(),
            stdout: kept,
            truncated,
        })
    })
    .await;
    finished.ok().flatten()
}

/// A run as `VcsProcess.run` reports it with `allowNonZeroExit` and the default
/// `truncate` output mode: the exit code and the first `max_output` bytes of stdout.
pub struct Exited {
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stdout_truncated: bool,
}

/// Runs git with `stdin` written to it. `None` is the run Node reports as an error:
/// git could not start or outlived `timeout`.
pub async fn exited(
    git: &str,
    args: &[&str],
    cwd: &str,
    stdin: Option<Vec<u8>>,
    timeout: Duration,
    max_output: usize,
) -> Option<Exited> {
    let mut child = spawn(git, args, cwd, &[], stdin.is_some())?;
    let input = child.stdin.take();
    let mut stdout = child.stdout.take()?;
    let mut stderr = child.stderr.take()?;
    let finished = tokio::time::timeout(timeout, async move {
        let write = async {
            if let (Some(mut pipe), Some(bytes)) = (input, stdin) {
                use tokio::io::AsyncWriteExt;
                // git may exit before reading its input; Node ignores that too.
                let _ = pipe.write_all(&bytes).await;
            }
        };
        let mut kept = Vec::new();
        let mut truncated = false;
        let read_out = async {
            let mut buffer = vec![0u8; 64 * 1024];
            loop {
                let read = stdout.read(&mut buffer).await?;
                if read == 0 {
                    return Ok::<(), std::io::Error>(());
                }
                let room = max_output.saturating_sub(kept.len());
                let chunk = buffer.get(..read).unwrap_or_default();
                if chunk.len() > room {
                    truncated = true;
                }
                kept.extend_from_slice(chunk.get(..room.min(chunk.len())).unwrap_or_default());
            }
        };
        let mut sink = tokio::io::sink();
        let (_, read_out, read_err) =
            tokio::join!(write, read_out, tokio::io::copy(&mut stderr, &mut sink));
        if read_out.is_err() || read_err.is_err() {
            return None;
        }
        let status = child.wait().await.ok()?;
        Some(Exited {
            code: status.code(),
            stdout: kept,
            stdout_truncated: truncated,
        })
    })
    .await;
    finished.ok().flatten()
}

fn spawn(
    git: &str,
    args: &[&str],
    cwd: &str,
    env: &[(&str, &str)],
    piped_stdin: bool,
) -> Option<tokio::process::Child> {
    if std::env::vars_os().any(|(key, _)| {
        key.to_str()
            .is_some_and(|key| key.eq_ignore_ascii_case("GIT_CONFIG_COUNT"))
    }) {
        return None;
    }
    let mut command = Command::new(git);
    command
        .args(args)
        .current_dir(cwd)
        .stdin(if piped_stdin {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env("LANGUAGE", "C")
        .env("GIT_CONFIG_COUNT", SERVER_GIT_CONFIG.len().to_string());
    // Removed before the command's own env, which may set them, as Node spreads it.
    for name in REPOSITORY_SELECTORS {
        command.env_remove(name);
    }
    for (key, value) in env {
        command.env(key, value);
    }
    for (index, (key, value)) in SERVER_GIT_CONFIG.iter().enumerate() {
        command
            .env(format!("GIT_CONFIG_KEY_{index}"), key)
            .env(format!("GIT_CONFIG_VALUE_{index}"), value);
    }
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command.spawn().ok()
}

/// A finished run, as `collectOutput` keeps it: at most `max_output` bytes of each stream.
pub struct Collected {
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
}

pub enum Collect {
    Done(Collected),
    /// git could not start.
    SpawnFailed,
    /// The deadline passed; the child was killed.
    TimedOut,
    /// `keep_first` was false and one stream went over `max_output`; the child was killed.
    /// `observed` = bytes read from that stream so far.
    OutputExceeded {
        observed: usize,
    },
    /// Reading a pipe failed.
    ReadFailed,
}

enum StreamRead {
    Done { bytes: Vec<u8>, truncated: bool },
    Exceeded { observed: usize },
    Failed,
}

async fn read_stream<R: tokio::io::AsyncRead + Unpin>(
    mut pipe: R,
    max_output: usize,
    keep_first: bool,
) -> StreamRead {
    let mut buffer = vec![0u8; 64 * 1024];
    let mut kept: Vec<u8> = Vec::new();
    let mut truncated = false;
    loop {
        let read = match pipe.read(&mut buffer).await {
            Ok(0) => {
                return StreamRead::Done {
                    bytes: kept,
                    truncated,
                };
            }
            Ok(read) => read,
            Err(_) => return StreamRead::Failed,
        };
        let chunk = buffer.get(..read).unwrap_or(&[]);
        let next = kept.len().saturating_add(chunk.len());
        if !keep_first && next > max_output {
            return StreamRead::Exceeded { observed: next };
        }
        if keep_first {
            if next > max_output {
                truncated = true;
                let room = max_output.saturating_sub(kept.len());
                let take = room.min(chunk.len());
                if let Some(part) = chunk.get(..take) {
                    kept.extend_from_slice(part);
                }
            } else {
                kept.extend_from_slice(chunk);
            }
        } else {
            kept.extend_from_slice(chunk);
        }
    }
}

/// Runs `git <args>` in `cwd` with `env` (see `spawn`), writing `stdin` first when given.
/// `timeout` `None` = no deadline. `keep_first` = Node's `appendTruncationMarker`.
#[allow(clippy::too_many_arguments)]
pub async fn collect(
    git: &str,
    args: &[&str],
    cwd: &str,
    env: &[(&str, &str)],
    stdin: Option<Vec<u8>>,
    timeout: Option<Duration>,
    max_output: usize,
    keep_first: bool,
) -> Collect {
    let Some(mut child) = spawn(git, args, cwd, env, stdin.is_some()) else {
        return Collect::SpawnFailed;
    };
    let input = child.stdin.take();
    let Some(stdout) = child.stdout.take() else {
        return Collect::SpawnFailed;
    };
    let Some(stderr) = child.stderr.take() else {
        return Collect::SpawnFailed;
    };
    let work = async move {
        let write = async {
            if let (Some(mut pipe), Some(bytes)) = (input, stdin) {
                use tokio::io::AsyncWriteExt;
                // git may exit before reading its input; Node ignores that too.
                let _ = pipe.write_all(&bytes).await;
            }
        };
        let (_, out, err) = tokio::join!(
            write,
            read_stream(stdout, max_output, keep_first),
            read_stream(stderr, max_output, keep_first),
        );
        match (out, err) {
            (StreamRead::Failed, _) | (_, StreamRead::Failed) => Collect::ReadFailed,
            (StreamRead::Exceeded { observed }, _) | (_, StreamRead::Exceeded { observed }) => {
                Collect::OutputExceeded { observed }
            }
            (
                StreamRead::Done {
                    bytes: stdout,
                    truncated: stdout_truncated,
                },
                StreamRead::Done {
                    bytes: stderr,
                    truncated: stderr_truncated,
                },
            ) => match child.wait().await {
                Ok(status) => Collect::Done(Collected {
                    code: status.code(),
                    stdout,
                    stderr,
                    stdout_truncated,
                    stderr_truncated,
                }),
                Err(_) => Collect::ReadFailed,
            },
        }
    };
    match timeout {
        // A zero deadline expires before the work is polled (Node kills on
        // timeoutMs: 0 immediately); racing it lets fast commands win.
        Some(duration) if duration.is_zero() => Collect::TimedOut,
        Some(duration) => match tokio::time::timeout(duration, work).await {
            Ok(collected) => collected,
            Err(_) => Collect::TimedOut,
        },
        None => work.await,
    }
}
