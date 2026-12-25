#![allow(dead_code)]

//! `findBinary`, `runCommandAsync`, `appendLogLines` and the HTTP requests to engines.

use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use futures::future::BoxFuture;
use ortres_provider::node_child_process::{ChildCommand, SpawnedChild, spawn_child_in_group};
use tokio::io::{AsyncRead, AsyncReadExt};

use super::{MAX_LOG_LINES, locked};
use crate::usage_opencode::node_join;

const MAX_OUTPUT: usize = 256_000;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct CommandOutput {
    pub(super) exit_code: i32,
    pub(super) stdout: String,
    pub(super) stderr: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Command {
    pub(super) command: String,
    pub(super) args: Vec<String>,
    pub(super) timeout: Duration,
    /// Goes over this process's environment.
    pub(super) env: Vec<(String, String)>,
}

pub(super) type RunCommand =
    Arc<dyn Fn(Command) -> BoxFuture<'static, CommandOutput> + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct HttpRequest {
    pub(super) url: String,
    /// JSON to POST; without it the request is a GET whose answer is read.
    pub(super) body: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct HttpReply {
    pub(super) status: u16,
    pub(super) body: String,
}

/// Sends a request; `None` when no answer came.
pub(super) type HttpSend =
    Arc<dyn Fn(HttpRequest) -> BoxFuture<'static, Option<HttpReply>> + Send + Sync>;

pub(super) fn http_send() -> HttpSend {
    let client = reqwest::Client::builder().no_proxy().build().ok();
    Arc::new(move |request| {
        let client = client.clone();
        Box::pin(async move {
            let client = client?;
            let posts = request.body.is_some();
            let sent = match request.body {
                Some(body) => (client.post(request.url))
                    .header("content-type", "application/json")
                    .body(body),
                None => client.get(request.url),
            };
            let response = sent.send().await.ok()?;
            let status = response.status().as_u16();
            let body = if posts || !(200..300).contains(&status) {
                String::new()
            } else {
                String::from_utf8_lossy(&response.bytes().await.ok()?).into_owned()
            };
            Some(HttpReply { status, body })
        })
    })
}

fn is_executable_file(path: &str) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    if std::os::unix::fs::PermissionsExt::mode(&metadata.permissions()) & 0o111 == 0 {
        return false;
    }
    metadata.is_file()
}

/// `extraSearchDirs`.
pub(super) fn extra_search_dirs(home: &str) -> Vec<String> {
    let in_home = |parts: &[&str]| {
        let home = home.to_owned();
        (parts.iter()).fold(home, |directory, part| node_join(&directory, part))
    };
    vec![
        in_home(&[".local", "bin"]),
        in_home(&[".local", "opt", "q36"]),
        in_home(&[".lmstudio", "bin"]),
        "/opt/homebrew/bin".to_owned(),
        "/usr/local/bin".to_owned(),
        "/usr/bin".to_owned(),
    ]
}

/// `findBinary` in the `PATH` of `env`, then in `extra_dirs`.
pub(super) fn find_binary(
    candidates: &[String],
    env: &[(String, String)],
    extra_dirs: &[String],
) -> Option<String> {
    let path = match env.iter().find(|(name, _)| name == "PATH") {
        Some((_, path)) => path.clone(),
        None => std::env::var("PATH").unwrap_or_default(),
    };
    let separator = if cfg!(windows) { ';' } else { ':' };
    let path_dirs = path
        .split(separator)
        .filter(|directory| !directory.is_empty());
    let dirs: Vec<_> = (path_dirs.map(str::to_owned))
        .chain(extra_dirs.iter().cloned())
        .collect();
    candidates.iter().find_map(|name| {
        if Path::new(name).is_absolute() && is_executable_file(name) {
            return Some(name.clone());
        }
        (dirs.iter())
            .map(|directory| node_join(directory, name))
            .find(|full| is_executable_file(full))
    })
}

/// The message of the `error` event of a child that could not start.
fn spawn_error(command: &str, error: &io::Error) -> String {
    let code = match error.kind() {
        io::ErrorKind::NotFound => "ENOENT",
        io::ErrorKind::PermissionDenied => "EACCES",
        _ => return format!("spawn {command} {error}"),
    };
    format!("spawn {command} {code}")
}

/// Starts a child that reads no input and leads no process group.
pub(super) fn spawn(
    command: &str,
    args: &[String],
    env: Vec<(String, String)>,
) -> io::Result<SpawnedChild> {
    let input = ChildCommand {
        command: command.to_owned(),
        args: args.to_vec(),
        env: Some(env),
        extend_env: true,
        ..ChildCommand::default()
    };
    let child = spawn_child_in_group(&input, false)?;
    drop(child.scope.take_stdin());
    Ok(child)
}

/// What the stream gives, each chunk decoded on its own as `chunk.toString()` does.
pub(super) fn text_chunks(
    stream: Option<impl AsyncRead + Unpin>,
) -> impl futures::Stream<Item = String> {
    futures::stream::unfold(stream, |stream| async move {
        let mut stream = stream?;
        let mut buffer = vec![0; 65_536];
        let length = stream.read(&mut buffer).await.ok()?;
        let chunk = String::from_utf8_lossy(buffer.get(..length)?).into_owned();
        (length > 0).then_some((chunk, Some(stream)))
    })
}

async fn collect(stream: Option<impl AsyncRead + Unpin>, output: &Mutex<String>) {
    let mut chunks = std::pin::pin!(text_chunks(stream));
    // JavaScript's length: a character outside the first plane counts twice.
    let mut length = 0;
    while let Some(chunk) = chunks.next().await {
        if length < MAX_OUTPUT {
            length += chunk.encode_utf16().count();
            locked(output).push_str(&chunk);
        }
    }
}

/// `runCommandAsync`.
pub(super) fn run_command_async() -> RunCommand {
    Arc::new(|command| Box::pin(run(command)))
}

async fn run(command: Command) -> CommandOutput {
    let mut child = match spawn(&command.command, &command.args, command.env) {
        Ok(child) => child,
        Err(error) => {
            return CommandOutput {
                exit_code: 1,
                stdout: String::new(),
                stderr: spawn_error(&command.command, &error),
            };
        }
    };
    let (stdout, stderr) = (Mutex::default(), Mutex::default());
    let finished = tokio::time::timeout(command.timeout, async {
        let (exit, (), ()) = tokio::join!(
            child.scope.exit_code(),
            collect(child.stdout.take(), &stdout),
            collect(child.stderr.take(), &stderr),
        );
        exit.unwrap_or(1)
    });
    // Dropping the scope of a child that did not finish sends it SIGTERM.
    let finished = finished.await.ok();
    let mut output = CommandOutput {
        exit_code: finished.unwrap_or(124),
        stdout: std::mem::take(&mut *locked(&stdout)),
        stderr: std::mem::take(&mut *locked(&stderr)),
    };
    if finished.is_none() {
        // `Math.round`.
        let seconds = (command.timeout.as_millis() + 500) / 1000;
        (output.stderr).push_str(&format!("\nTimed out after {seconds}s."));
    }
    output
}

/// `appendLogLines`.
pub(super) fn append_log_lines(buffer: &mut Vec<String>, chunk: &str) {
    for line in chunk.split_inclusive('\n') {
        let line = match line.strip_suffix('\n') {
            Some(line) => line.strip_suffix('\r').unwrap_or(line),
            None => line,
        };
        if !line.is_empty() {
            buffer.push(line.to_owned());
        }
    }
    buffer.drain(..buffer.len().saturating_sub(MAX_LOG_LINES));
}

#[cfg(test)]
#[path = "command_tests.rs"]
mod command_tests;
