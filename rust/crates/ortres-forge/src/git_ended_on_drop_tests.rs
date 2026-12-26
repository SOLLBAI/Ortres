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
        let cwd = self.folder.path().to_str().unwrap();
        collect(
            self.path.to_str().unwrap(),
            &[],
            cwd,
            &[],
            None,
            None,
            1_000,
            true,
        )
        .await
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
    let program =
        program("(while :; do echo x >> written; done) &\necho $! > pid.new; mv pid.new pid; wait");
    dropped_at(ended_on_drop(program.run()), &program.file("pid")).await;
    assert!(!is_running(&program.file("pid")));
}

#[tokio::test]
async fn a_dropped_run_has_time_to_clean_up() {
    let program =
        program("trap 'rm made; exit 1' TERM\n: > made; : > started\nwhile :; do sleep 0.01; done");
    dropped_at(ended_on_drop(program.run()), &program.file("started")).await;
    assert!(!program.file("made").exists());
}

#[tokio::test]
async fn a_run_that_does_not_end_by_itself_is_killed() {
    let program = program("trap '' TERM\n: > started\nwhile :; do sleep 0.01; done");
    let mut child = ENDED_ON_DROP.sync_scope((), || {
        let cwd = program.folder.path().to_str().unwrap();
        spawn(program.path.to_str().unwrap(), &[], cwd, &[], false).unwrap()
    });
    until_exists(&program.file("started")).await;
    let leader = child.id().unwrap();
    assert!(end(&mut child, leader, Duration::ZERO));
}

#[tokio::test]
async fn a_finished_run_leaves_what_it_started() {
    let program = program(
        "(exec > /dev/null 2>&1; while [ ! -e stop ]; do sleep 0.01; done; : > stopped) &\necho done",
    );
    let Collect::Done(done) = ended_on_drop(program.run()).await else {
        panic!("the program runs");
    };
    assert_eq!(done.stdout, b"done\n");
    std::fs::write(program.file("stop"), "").unwrap();
    until_exists(&program.file("stopped")).await;
}
