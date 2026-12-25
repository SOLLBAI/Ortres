//! A program that a test writes and then runs, shared by the crates whose tests need one.
//!
//! Tests run on many threads. A child that another test is starting holds a copy of every handle
//! this process has open until it execs, and Linux does not run a file somebody can still write to
//! (`ETXTBSY`, "Text file busy"). So on Unix a child writes the program, and this process never has
//! it open.
#![allow(clippy::expect_used)]

use std::path::Path;

/// Writes `contents` to `path`, executable on Unix. The folder must exist.
pub(crate) fn write_program(path: impl AsRef<Path>, contents: impl AsRef<[u8]>) {
    #[cfg(unix)]
    {
        use std::io::Write as _;
        use std::process::{Command, Stdio};

        let mut shell = Command::new("/bin/sh")
            .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
            .arg(path.as_ref())
            .stdin(Stdio::piped())
            .spawn()
            .expect("start sh");
        let mut stdin = shell.stdin.take().expect("stdin of sh");
        stdin.write_all(contents.as_ref()).expect("send program");
        drop(stdin);
        assert!(shell.wait().expect("wait for sh").success());
    }
    #[cfg(not(unix))]
    std::fs::write(path, contents).expect("write program");
}
