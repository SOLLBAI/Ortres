//! `ortresd __new-session`, run as the built binary.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::process::{Command, Stdio};

fn launcher() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ortresd"));
    command.arg("__new-session");
    command
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod posix {
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};

    use pretty_assertions::assert_eq;
    use rustix::process::{Pid, getpgid, getsid};

    use super::*;

    #[test]
    fn runs_the_command_under_the_same_pid_in_its_own_session() {
        let mut child = launcher()
            .args([
                "/bin/sh",
                "-c",
                "echo $$; read line; echo \"got:$line\"; exit 7",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        assert_eq!(line.trim(), child.id().to_string());

        // The shell waits for its input, so it is still there to be asked about.
        let pid = Pid::from_raw(i32::try_from(child.id()).unwrap()).unwrap();
        assert_eq!(getpgid(Some(pid)).unwrap(), pid);
        assert_eq!(getsid(Some(pid)).unwrap(), pid);

        child.stdin.take().unwrap().write_all(b"hello\n").unwrap();
        let mut rest = String::new();
        output.read_to_string(&mut rest).unwrap();
        assert_eq!(rest, "got:hello\n");
        assert_eq!(child.wait().unwrap().code(), Some(7));
    }

    #[test]
    fn answers_127_for_a_missing_command_and_126_for_one_it_cannot_run() {
        let folder = tempfile::tempdir().unwrap();
        let missing = folder.path().join("missing");
        let plain = folder.path().join("plain");
        std::fs::write(&plain, "not a program").unwrap();
        for (command, code) in [(missing, 127), (plain, 126)] {
            let output = launcher()
                .arg(&command)
                .stdin(Stdio::null())
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(code));
            assert!(!output.stderr.is_empty());
        }
    }
}

#[cfg(windows)]
#[test]
fn answers_with_an_error_on_windows() {
    let output = launcher()
        .args(["cmd.exe", "/c", "echo ran"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("not supported"));
}
