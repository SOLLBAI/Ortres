//! The programs are shell scripts, which Windows does not run as `git`. There
//! `a_checkout_dropped_half_way` in ortresd covers it.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rustix::process::{Pid, test_kill_process};

use super::*;
use crate::test_program::write_program;

struct Program {
    folder: tempfile::TempDir,
    path: PathBuf,
}

/// A `script` that goes on for ever loops while `$0`, its own file, is there: a failed test then
/// leaves nothing running.
fn program(script: &str) -> Program {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("git");
    write_program(&path, format!("#!/bin/sh\n{script}\n"));
    Program { folder, path }
}

impl Program {
    fn file(&self, name: &str) -> PathBuf {
        self.folder.path().join(name)
    }

    async fn run(&self) -> Collect {
        self.collect(true).await
    }

    /// Keeps 1,000 bytes of each stream. More is cut with `keep_first`, and ends the run without.
    async fn collect(&self, keep_first: bool) -> Collect {
        let cwd = self.folder.path().to_str().unwrap();
        let git = self.path.to_str().unwrap();
        collect(git, &[], cwd, &[], None, None, 1_000, keep_first).await
    }
}

async fn until_exists(path: &Path) {
    let waiting = async {
        while !path.exists() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(30), waiting)
        .await
        .expect("the program goes on");
}

/// Runs `work` until `reached` exists, then drops it.
async fn dropped_at(work: impl Future<Output = Collect>, reached: &Path) {
    tokio::select! {
        _ = work => panic!("the program ended by itself"),
        () = until_exists(reached) => {}
    }
}

fn is_running(pid_file: &Path) -> bool {
    let pid = std::fs::read_to_string(pid_file).unwrap();
    test_kill_process(Pid::from_raw(pid.trim().parse().unwrap()).unwrap()).is_ok()
}

#[tokio::test]
async fn a_dropped_run_is_gone_with_what_it_started_before_the_drop_returns() {
    let program = program(
        "(while [ -e \"$0\" ]; do echo x >> written; done) &\necho $! > pid.new; mv pid.new pid; wait",
    );
    dropped_at(ended_on_drop(program.run()), &program.file("pid")).await;
    assert!(!is_running(&program.file("pid")));
}

#[tokio::test]
async fn a_dropped_run_has_time_to_clean_up() {
    let program = program(
        "trap 'rm made; exit 1' TERM\n: > made; : > started\nwhile [ -e \"$0\" ]; do sleep 0.01; done",
    );
    dropped_at(ended_on_drop(program.run()), &program.file("started")).await;
    assert!(!program.file("made").exists());
}

#[tokio::test]
async fn a_run_that_does_not_end_by_itself_is_killed() {
    let program = program("trap '' TERM\n: > started\nwhile [ -e \"$0\" ]; do sleep 0.01; done");
    let mut child = ENDED_ON_DROP.sync_scope((), || {
        let cwd = program.folder.path().to_str().unwrap();
        spawn(program.path.to_str().unwrap(), &[], cwd, &[], false).unwrap()
    });
    until_exists(&program.file("started")).await;
    let leader = child.id().unwrap();
    assert!(end(&mut child, leader, Duration::ZERO));
}

/// A program that is done while something it started goes on, which writes `asked` when it is told
/// to end, and `ended` once `go` is there.
fn leaving_something() -> Program {
    program(
        "(exec > /dev/null 2>&1; trap ': > asked' TERM; : > ready
while [ -e \"$0\" ] && [ ! -e go ]; do sleep 0.01; done; : > ended) &
until [ -e ready ]; do sleep 0.01; done
echo done",
    )
}

#[tokio::test]
async fn a_finished_run_ends_what_it_started_and_waits_without_blocking() {
    let program = leaving_something();
    let (done, ()) = tokio::join!(ended_on_drop(program.run()), async {
        until_exists(&program.file("asked")).await;
        std::fs::write(program.file("go"), "").unwrap();
    });
    assert!(program.file("ended").exists());
    let Collect::Done(done) = done else {
        panic!("the program runs");
    };
    assert_eq!((done.code, done.stdout), (Some(0), b"done\n".to_vec()));
}

#[tokio::test]
async fn a_finished_run_outside_the_scope_leaves_what_it_started() {
    let program = leaving_something();
    assert!(matches!(program.run().await, Collect::Done(_)));
    std::fs::write(program.file("go"), "").unwrap();
    until_exists(&program.file("ended")).await;
    assert!(!program.file("asked").exists());
}

#[tokio::test]
async fn a_run_that_prints_too_much_is_gone_with_what_it_started() {
    let program = program(
        "(exec > /dev/null 2>&1; while [ -e \"$0\" ]; do echo x >> written; done) &
echo $! > pid.new; mv pid.new pid
while [ -e \"$0\" ]; do echo 0123456789; done",
    );
    let run = ended_on_drop(program.collect(false)).await;
    assert!(matches!(run, Collect::OutputExceeded { .. }));
    assert!(!is_running(&program.file("pid")));
}

#[test]
fn a_command_that_hangs_is_given_up() {
    let command = |script: &str| {
        let mut command = std::process::Command::new("sh");
        command.args(["-c", script]);
        command
    };
    let limit = Duration::from_secs(20);
    assert!(succeeds_within(command("exit 0"), limit));
    assert!(!succeeds_within(command("exit 1"), limit));
    let started = Instant::now();
    assert!(!succeeds_within(
        command("exec sleep 60"),
        Duration::from_millis(50)
    ));
    assert!(started.elapsed() < limit);
}

/// Prints to `stream` for ever, a closed pipe or not.
fn printing(stream: &str) -> Program {
    program(&format!(
        "trap '' PIPE\necho $$ > pid.new; mv pid.new pid\nwhile [ -e \"$0\" ]; do echo 0123456789; done >&{stream}"
    ))
}

#[tokio::test]
async fn a_run_that_prints_too_much_is_killed_at_once() {
    for stream in ["1", "2"] {
        let program = printing(stream);
        let run = tokio::time::timeout(Duration::from_secs(20), program.collect(false));
        let Ok(Collect::OutputExceeded { observed }) = run.await else {
            panic!("stream {stream} is over the limit");
        };
        assert!(observed > 1_000, "{observed}");
        let gone = async {
            while is_running(&program.file("pid")) {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        let gone = tokio::time::timeout(Duration::from_secs(20), gone);
        gone.await.expect("the program is killed");
    }
}
