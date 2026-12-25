//! What `ortresd --attach` does when it is asked to stop, run with the built binary.
#![cfg(unix)]
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::process::Stdio;
use std::time::Duration;

use rustix::process::{Pid, Signal, kill_process};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::process::Command;

async fn soon<T>(task: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(60), task)
        .await
        .expect("ortresd goes on in time")
}

#[tokio::test]
async fn sigterm_ends_it_while_the_parent_keeps_stdin_open() {
    let mut ortresd = Command::new(env!("CARGO_BIN_EXE_ortresd"))
        .arg("--attach")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(ortresd.stdout.take().unwrap()).lines();
    let header = soon(lines.next_line()).await.unwrap().unwrap();
    assert!(header.starts_with("ORTRESD_ATTACH "));
    // More than a pipe holds, so ortresd was reading stdin once this is written.
    let mut stdin = ortresd.stdin.take().unwrap();
    let output = "a line of Node\n".repeat(64 * 1024);
    soon(stdin.write_all(output.as_bytes())).await.unwrap();

    let pid = i32::try_from(ortresd.id().unwrap()).unwrap();
    kill_process(Pid::from_raw(pid).unwrap(), Signal::TERM).unwrap();
    let status = soon(ortresd.wait()).await.unwrap();
    assert_eq!(status.code(), Some(0));
    drop(stdin);
}
