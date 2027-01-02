#![allow(dead_code)]

//! Port of `packages/effect-codex-app-server/src/_internal/stdio.ts`. `appendStderrTail` and
//! `stderrExcerpt` are in `codex_stderr`.

use std::future::ready;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use futures::{FutureExt as _, StreamExt as _, stream};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite};
use tokio::sync::watch;
use tokio::task::AbortHandle;

use super::errors::{CodexAppServerError, CodexAppServerTransportOperation};
use super::protocol::CodexAppServerStdio;
use crate::claude_process::Utf8Chunks;
use crate::codex_stderr::{append_stderr_tail, stderr_excerpt};
use crate::node_child_process::{Exit, chunks};

const STDERR_DRAIN_GRACE: Duration = Duration::from_millis(250);

/// `makeChildStdio` for a child's pipes. `stderr_drained` runs once `stdout` has ended, separately
/// from the protocol's exit-status deadline.
pub fn make_child_stdio(
    stdout: Option<impl AsyncRead + Send + Unpin + 'static>,
    stdin: Option<impl AsyncWrite + Send + Unpin + 'static>,
    stderr_drained: impl Future<Output = ()> + Send + 'static,
) -> CodexAppServerStdio {
    CodexAppServerStdio {
        stdin: read_chunks(stdout)
            .chain(
                stderr_drained
                    .into_stream()
                    .filter_map(|()| ready(None))
                    .boxed(),
            )
            .boxed(),
        stdout: match stdin {
            Some(stdin) => Box::new(stdin),
            None => Box::new(tokio::io::sink()),
        },
    }
}

fn read_chunks<R>(reader: Option<R>) -> BoxStream<'static, Result<Vec<u8>, String>>
where
    R: AsyncRead + Send + Unpin + 'static,
{
    stream::unfold(reader, |reader| async move {
        let mut reader = reader?;
        let mut chunk = vec![0; 64 * 1024];
        match reader.read(&mut chunk).await {
            Ok(0) => None,
            Ok(length) => {
                chunk.truncate(length);
                Some((Ok(chunk), Some(reader)))
            }
            Err(error) => Some((Err(error.to_string()), None)),
        }
    })
    .boxed()
}

/// What `makeStderrTail` returns. Dropping it stops the reading.
pub struct StderrTail {
    tail: Arc<Mutex<String>>,
    drained: watch::Receiver<bool>,
    drain: AbortHandle,
}

/// `makeStderrTail`. Must run inside a tokio runtime.
pub fn make_stderr_tail(stderr: Option<impl AsyncRead + Send + Unpin + 'static>) -> StderrTail {
    let tail = Arc::new(Mutex::new(String::new()));
    let (drained_sender, drained) = watch::channel(false);
    let drain = tokio::spawn({
        let tail = Arc::clone(&tail);
        async move {
            let append = |text: &str| {
                let mut tail = tail.lock().unwrap_or_else(PoisonError::into_inner);
                *tail = append_stderr_tail(&tail, text);
            };
            let mut decoder = Utf8Chunks::default();
            let mut stderr = chunks(stderr);
            while let Some(chunk) = stderr.next().await {
                append(&decoder.push(&chunk));
            }
            append(&decoder.finish());
            drained_sender.send_replace(true);
        }
    });
    StderrTail {
        tail,
        drained,
        drain: drain.abort_handle(),
    }
}

impl StderrTail {
    /// `read`.
    pub fn read(&self) -> impl Fn() -> String + Send + Sync + 'static {
        let tail = Arc::clone(&self.tail);
        move || tail.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// `awaitDrained`.
    pub fn await_drained(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut drained = self.drained.clone();
        async move {
            let _ = tokio::time::timeout(STDERR_DRAIN_GRACE, drained.wait_for(|drained| *drained))
                .await;
        }
    }
}

impl Drop for StderrTail {
    fn drop(&mut self) {
        self.drain.abort();
    }
}

/// `makeTerminationError`.
pub fn make_termination_error(
    pid: Option<u32>,
    exit_code: impl Future<Output = Exit> + Send + 'static,
    stderr_tail: impl Fn() -> String + Send + 'static,
) -> BoxFuture<'static, CodexAppServerError> {
    async move {
        match exit_code.await {
            Ok(code) => CodexAppServerError::ProcessExited {
                code: Some(code),
                signal: None,
                pid,
                stderr: stderr_excerpt(&stderr_tail()).filter(|stderr| !stderr.is_empty()),
            },
            Err(cause) => {
                if let Some(signal) = signal_from_exit_cause(&cause) {
                    return CodexAppServerError::ProcessExited {
                        code: None,
                        signal: Some(signal),
                        pid,
                        stderr: stderr_excerpt(&stderr_tail()).filter(|stderr| !stderr.is_empty()),
                    };
                }
                CodexAppServerError::Transport {
                    operation: CodexAppServerTransportOperation::ReadProcessExitStatus,
                    pid,
                    cause,
                }
            }
        }
    }
    .boxed()
}

/// The Node spawner reports a signal exit as an error message naming the signal.
fn signal_from_exit_cause(cause: &str) -> Option<String> {
    let rest = cause.strip_prefix("Process interrupted due to receipt of signal: '")?;
    let end = rest.find('\'')?;
    let signal = &rest[..end];
    let name = signal.strip_prefix("SIG")?;
    (!name.is_empty()
        && name
            .chars()
            .all(|character| character.is_ascii_uppercase() || character.is_ascii_digit()))
    .then(|| signal.to_owned())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
    use tokio::sync::oneshot;

    use super::super::protocol::{
        CodexAppServerPatchedProtocolOptions, make_codex_app_server_patched_protocol,
    };
    use super::*;

    // packages/effect-codex-app-server/src/_internal/stdio.test.ts:24
    #[tokio::test]
    async fn retains_exit_diagnostics_when_stderr_stays_open_after_stdout_ends() {
        let (stdout, mut peer_stdout) = tokio::io::duplex(1024);
        let (stdin, peer_stdin) = tokio::io::duplex(1024);
        let (stderr, mut peer_stderr) = tokio::io::duplex(1024);
        let tail = make_stderr_tail(Some(stderr));
        let (exit, exited) = oneshot::channel();
        let mut options = CodexAppServerPatchedProtocolOptions::new(
            make_child_stdio(Some(stdout), Some(stdin), tail.await_drained()),
            Arc::new(|_, _| {}),
        );
        options.termination_error = Some(make_termination_error(
            Some(55),
            async { exited.await.unwrap() },
            tail.read(),
        ));
        let transport = make_codex_app_server_patched_protocol(options);
        peer_stderr
            .write_all(b"Error: invalid config\n")
            .await
            .unwrap();
        let read = tail.read();
        let (response, ()) = tokio::join!(transport.request("thread/read", None), async {
            let mut line = String::new();
            BufReader::new(peer_stdin)
                .read_line(&mut line)
                .await
                .unwrap();
            while read().is_empty() {
                tokio::task::yield_now().await;
            }
            peer_stdout.shutdown().await.unwrap();
            drop(peer_stdout);
            exit.send(Ok(1)).unwrap();
        });
        assert_eq!(
            response.unwrap_err().to_string(),
            "Codex App Server process exited with code 1: Error: invalid config"
        );
    }

    #[tokio::test]
    async fn a_signal_exit_reports_the_signal_and_the_last_stderr_line() {
        let error = make_termination_error(
            Some(52),
            ready(Err(
                "Process interrupted due to receipt of signal: 'SIGKILL'".to_owned(),
            )),
            || "Starting\nError: crashed hard\n".to_owned(),
        )
        .await;
        assert_eq!(
            error,
            CodexAppServerError::ProcessExited {
                code: None,
                signal: Some("SIGKILL".to_owned()),
                pid: Some(52),
                stderr: Some("Error: crashed hard".to_owned()),
            }
        );
        assert_eq!(
            error.to_string(),
            "Codex App Server process exited after signal SIGKILL: Error: crashed hard"
        );
    }

    // packages/effect-codex-app-server/src/_internal/stdio.test.ts:71
    #[tokio::test]
    async fn retains_the_process_identifier_and_exact_exit_status_cause() {
        let error = make_termination_error(
            Some(52),
            ready(Err("private process diagnostics".to_owned())),
            String::new,
        )
        .await;
        assert_eq!(
            error,
            CodexAppServerError::Transport {
                operation: CodexAppServerTransportOperation::ReadProcessExitStatus,
                pid: Some(52),
                cause: "private process diagnostics".to_owned(),
            }
        );
        assert_eq!(
            error.to_string(),
            "Codex App Server transport operation 'read-process-exit-status' failed."
        );
    }

    // packages/effect-codex-app-server/src/_internal/stdio.test.ts:100
    #[tokio::test]
    async fn names_the_stderr_error_line_when_the_process_exits() {
        let error = make_termination_error(Some(53), ready(Ok(1)), || {
            "Error: Missing optional dependency @openai/codex-darwin-arm64.\n".to_owned()
        })
        .await;
        assert_eq!(
            error.to_string(),
            "Codex App Server process exited with code 1: Error: Missing optional dependency @openai/codex-darwin-arm64."
        );
    }

    // packages/effect-codex-app-server/src/_internal/stdio.test.ts:119
    #[tokio::test]
    async fn keeps_the_bare_exit_message_when_stderr_is_empty() {
        let error = make_termination_error(Some(54), ready(Ok(1)), || " \n\n".to_owned()).await;
        assert_eq!(
            error,
            CodexAppServerError::ProcessExited {
                code: Some(1),
                signal: None,
                pid: Some(54),
                stderr: None,
            }
        );
        assert_eq!(
            error.to_string(),
            "Codex App Server process exited with code 1"
        );
    }

    #[tokio::test]
    async fn waits_for_the_last_stderr_and_joins_split_characters() {
        let (stderr, mut peer) = tokio::io::duplex(1);
        let tail = make_stderr_tail(Some(stderr));
        peer.write_all("fatal: hé".as_bytes()).await.unwrap();
        drop(peer);
        tail.await_drained().await;
        assert_eq!(tail.read()(), "fatal: hé");
    }

    #[tokio::test]
    async fn child_stdout_ends_after_stderr_has_drained() {
        let (drained, wait) = oneshot::channel::<()>();
        let mut stdio = make_child_stdio(Some(&b"{}"[..]), None::<tokio::io::Sink>, async {
            wait.await.unwrap()
        });
        assert_eq!(stdio.stdin.next().await, Some(Ok(b"{}".to_vec())));
        assert_eq!(stdio.stdin.next().now_or_never(), None);
        drained.send(()).unwrap();
        assert_eq!(stdio.stdin.next().await, None);
    }
}
