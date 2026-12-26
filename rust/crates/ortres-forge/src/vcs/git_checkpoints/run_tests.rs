use std::sync::atomic::{AtomicUsize, Ordering};

use pretty_assertions::assert_eq;

use super::super::test_repository::{TestRepository, error_of};
use super::*;
use crate::vcs_process::git_config_env;

const TEST_OPERATION: &str = "test.git-process";

fn checkpoints() -> GitCheckpoints {
    GitCheckpoints::new("git")
}

async fn execute(run: Run<'_>) -> Result<Output, Value> {
    checkpoints().execute(run).await
}

#[tokio::test]
async fn explains_a_locked_git_index_and_allows_restore_after_the_lock_is_released() {
    let repository = TestRepository::new();
    repository.write("README.md", "before\n");
    repository.commit_all("initial");
    repository.write("README.md", "after\n");
    repository.write(".git/index.lock", "held by another process\n");
    let cwd = repository.cwd();
    let restore = || {
        let args = ["restore", "--source=HEAD", "--worktree", "--staged", "--"];
        let mut run = Run::new(TEST_OPERATION, &cwd, &args);
        run.args.push("README.md".to_owned());
        run
    };

    let error = error_of(execute(restore()).await);
    let stderr_length = error["stderrLength"].clone();
    assert!(stderr_length.as_u64().unwrap() > 0);
    assert_eq!(
        error,
        json!({
            "_tag": "VcsProcessExitError",
            "operation": TEST_OPERATION,
            "command": "git",
            "cwd": cwd,
            "argumentCount": 8,
            "exitCode": 128,
            "detail": "Git's index is locked. Wait for other Git operations to finish, then try again.",
            "failureKind": "command-failed",
            "retryable": true,
            "stderrLength": stderr_length,
            "stderrTruncated": false,
        })
    );
    assert_eq!(repository.read("README.md").as_deref(), Some("after\n"));
    let lock = repository.read(".git/index.lock");
    assert_eq!(lock.as_deref(), Some("held by another process\n"));

    std::fs::remove_file(repository.path().join(".git/index.lock")).unwrap();
    assert_eq!(
        checkpoints()
            .execute(restore())
            .await
            .ok()
            .unwrap()
            .exit_code,
        0
    );
    let restored = repository.read("README.md").unwrap();
    assert_eq!(restored.replace('\r', ""), "before\n");
}

#[tokio::test]
async fn keeps_git_from_opening_a_folder_laid_out_as_a_bare_repository() {
    let folder = tempfile::tempdir().unwrap();
    for path in ["objects/info", "refs/heads"] {
        std::fs::create_dir_all(folder.path().join(path)).unwrap();
    }
    std::fs::write(folder.path().join("HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(
        folder.path().join("config"),
        "[core]\n\trepositoryformatversion = 0\n\tbare = false\n\tworktree = .\n\tfsmonitor = \"echo ran >> fsmonitor-runs; false\"\n",
    )
    .unwrap();
    let cwd = folder.path().to_str().unwrap();
    let result = execute(Run {
        allow_non_zero_exit: true,
        ..Run::new("test.bare-repository", cwd, &["status"])
    });
    assert_ne!(result.await.ok().unwrap().exit_code, 0);
    assert!(!folder.path().join("fsmonitor-runs").exists());
}

#[tokio::test]
async fn retains_spawn_causes_without_exposing_process_arguments_in_the_error() {
    let folder = tempfile::tempdir().unwrap();
    let cwd = folder.path().to_str().unwrap();
    let checkpoints = GitCheckpoints::new("definitely-not-a-t3code-executable");
    let run = Run::new("test.spawn", cwd, &["--token=super-secret-token"]);
    let error = error_of(checkpoints.execute(run).await);
    assert_eq!(error["_tag"], "VcsProcessSpawnError");
    assert_eq!(error["argumentCount"], 3);
    assert!(!error["cause"]["message"].as_str().unwrap().is_empty());
    assert!(!error.to_string().contains("super-secret-token"));
}

/// ortresd boxes and spawns what runs in here.
#[test]
fn a_run_can_move_to_another_thread() {
    fn is_send(_: impl Send) {}
    is_send(checkpoints().execute(Run::new(TEST_OPERATION, "/repo", &[])));
    is_send(checkpoints().capture_repository("/repo"));
}

#[tokio::test]
async fn a_folder_that_is_gone_is_git_s_to_report() {
    let folder = tempfile::tempdir().unwrap();
    let cwd = folder.path().join("gone");
    let run = Run::new(TEST_OPERATION, cwd.to_str().unwrap(), &["status"]);
    let error = error_of(execute(run).await);
    assert_eq!(error["_tag"], "VcsProcessExitError");
    assert_eq!(error["exitCode"], 128);
}

#[tokio::test]
async fn the_config_a_command_adds_stays_beside_the_server_s() {
    let repository = TestRepository::new();
    let cwd = repository.cwd();
    let env: Vec<(String, String)> =
        git_config_env(&host_environment(), "lfs.storage", "/lfs", "linux")
            .into_iter()
            .map(|(name, value)| {
                let text = |text: std::ffi::OsString| text.into_string().unwrap();
                (text(name), text(value))
            })
            .collect();
    for (key, expected) in [
        ("lfs.storage", "/lfs\n"),
        ("safe.bareRepository", "explicit\n"),
        ("maintenance.auto", "false\n"),
        ("gc.auto", "0\n"),
    ] {
        let output = execute(Run {
            env: &env,
            ..Run::new(TEST_OPERATION, &cwd, &["config", key])
        });
        assert_eq!(output.await.ok().unwrap().text(), expected, "{key}");
    }
}

/// `git hash-object` prints 41 bytes per path.
async fn hash_objects<'a>(
    cwd: &'a str,
    max_output: usize,
    truncate: bool,
    on_stdout_chunk: Option<&'a mut (dyn FnMut(&[u8]) + Send)>,
) -> Result<Output, Value> {
    std::fs::write(std::path::Path::new(cwd).join("file.txt"), "file\n").unwrap();
    let output = execute(Run {
        stdin: Some("file.txt\n".repeat(50).into_bytes()),
        max_output,
        truncate,
        on_stdout_chunk,
        ..Run::new(TEST_OPERATION, cwd, &["hash-object", "--stdin-paths"])
    });
    output.await
}

#[tokio::test]
async fn fails_with_measured_byte_counts_when_output_must_not_be_truncated() {
    let repository = TestRepository::new();
    let error = error_of(hash_objects(&repository.cwd(), 128, false, None).await);
    assert_eq!(error["_tag"], "VcsProcessOutputLimitError");
    assert_eq!(error["stream"], "stdout");
    assert_eq!(error["maxBytes"], 128);
    assert!(error["observedBytes"].as_u64().unwrap() > 128);
}

#[tokio::test]
async fn streams_all_stdout_bytes_beyond_the_buffered_output_cap() {
    let repository = TestRepository::new();
    let mut seen = Vec::new();
    let mut on_chunk = |chunk: &[u8]| seen.extend_from_slice(chunk);
    let cwd = repository.cwd();
    let output = hash_objects(&cwd, 8, true, Some(&mut on_chunk)).await;
    let output = output.ok().unwrap();
    assert_eq!(output.stdout.len(), 8);
    assert!(output.stdout_truncated);
    assert!(!output.stderr_truncated);
    assert_eq!(seen.len(), 50 * 41);
    assert!(seen.starts_with(&output.stdout));
}

#[tokio::test]
async fn a_deadline_that_passed_starts_no_git() {
    let repository = TestRepository::new();
    let cwd = repository.cwd();
    let started = AtomicUsize::new(0);
    let on_spawn = || {
        started.fetch_add(1, Ordering::Relaxed);
    };
    let run = |deadline| Run {
        deadline: Some(deadline),
        on_spawn: Some(&on_spawn),
        ..Run::new(TEST_OPERATION, &cwd, &["status"])
    };
    let error = error_of(execute(run(Instant::now())).await);
    assert_eq!(error["_tag"], "VcsProcessTimeoutError");
    assert_eq!(error["timeoutMs"], 30_000);
    assert_eq!(started.load(Ordering::Relaxed), 0);

    let later = Instant::now() + Duration::from_secs(60);
    assert!(execute(run(later)).await.is_ok());
    assert_eq!(started.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn a_deadline_bounds_the_wait_for_a_permit() {
    let repository = TestRepository::new();
    let cwd = repository.cwd();
    let checkpoints = checkpoints();
    let _all = (checkpoints.processes.acquire_many(8)).await.unwrap();
    let run = Run {
        deadline: Some(Instant::now() + Duration::from_millis(20)),
        ..Run::new(TEST_OPERATION, &cwd, &["status"])
    };
    let error = error_of(checkpoints.execute(run).await);
    assert_eq!(error["_tag"], "VcsProcessTimeoutError");
}

/// Programs in place of Git. They are shell scripts, which Windows does not run as `git`.
#[cfg(unix)]
mod programs {
    use std::path::PathBuf;

    use futures::StreamExt as _;
    use futures::stream::FuturesUnordered;
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::test_program::write_program;

    struct Program {
        folder: tempfile::TempDir,
        checkpoints: GitCheckpoints,
    }

    /// `script` finds its folder in `$dir` and what Node passed after `-C <cwd>` in `$@`.
    fn program(script: &str) -> Program {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("git");
        write_program(
            &path,
            format!("#!/bin/sh\ndir=${{0%/*}}\nshift 2\n{script}\n"),
        );
        Program {
            checkpoints: GitCheckpoints::new(path.to_str().unwrap()),
            folder,
        }
    }

    impl Program {
        fn file(&self, name: &str) -> PathBuf {
            self.folder.path().join(name)
        }

        fn lines(&self, name: &str) -> Vec<String> {
            let text = std::fs::read_to_string(self.file(name)).unwrap_or_default();
            text.lines().map(str::to_owned).collect()
        }
    }

    const LOCKED: &str = "fatal: Unable to create '/private/repo/.git/index.lock': File exists.";

    #[tokio::test]
    async fn reads_git_failures_in_english_when_git_would_follow_the_system_language() {
        let script = format!(
            "echo run >> $dir/runs
if [ $(wc -l < $dir/runs) -gt 1 ]; then exit 0; fi
if [ \"$LANGUAGE\" = C ]; then echo \"{LOCKED}\" >&2; else echo '致命錯誤' >&2; fi
exit 128"
        );
        let capture = program(&script);
        let run = Run::new(CAPTURE_OPERATION, "/repo", &["add", "--all"]);
        assert!(capture.checkpoints.execute(run).await.is_ok());
        assert_eq!(capture.lines("runs").len(), 2);

        let other = program(&script);
        let run = Run::new(TEST_OPERATION, "/repo", &["add", "--all"]);
        let error = error_of(other.checkpoints.execute(run).await);
        assert_eq!(
            error["detail"],
            "Git's index is locked. Wait for other Git operations to finish, then try again."
        );
        assert!(!error.to_string().contains("private"));
        assert_eq!(other.lines("runs").len(), 1);
    }

    #[tokio::test]
    async fn a_capture_command_runs_three_times_at_most() {
        let script = format!("echo run >> $dir/runs\necho \"{LOCKED}\" >&2\nexit 128");
        let program = program(&script);
        let run = || Run::new(CAPTURE_OPERATION, "/repo", &["add"]);
        let error = error_of(program.checkpoints.execute(run()).await);
        assert_eq!(error["retryable"], true);
        assert_eq!(program.lines("runs").len(), 3);

        let mut on_chunk = |_: &[u8]| {};
        let streamed = Run {
            on_stdout_chunk: Some(&mut on_chunk),
            ..run()
        };
        error_of(program.checkpoints.execute(streamed).await);
        assert_eq!(program.lines("runs").len(), 4);

        let short = Run {
            deadline: Some(Instant::now() + Duration::from_millis(40)),
            ..run()
        };
        let error = error_of(program.checkpoints.execute(short).await);
        assert_eq!(error["_tag"], "VcsProcessTimeoutError");
        assert!(program.lines("runs").len() <= 5);
    }

    #[tokio::test]
    async fn falls_back_to_writeout_only_only_for_unsupported_flushes_on_macos() {
        const FSYNC: &str =
            "fatal: fsync error on '.git/objects/a5/tmp_obj_Pseg66': Operation not supported";
        const BULK: &str =
            "fatal: fsync error on '.git/objects/bulk_fsync_Pseg66': Operation not supported";
        const REF: &str = "fatal: update_ref failed for ref 'refs/t3/checkpoints/x': cannot update ref 'refs/t3/checkpoints/x': couldn't write '/Volumes/share/.git/refs/t3/checkpoints/x.lock'";
        let ref_error = format!("{REF}: Input/output error");
        let capture = CAPTURE_OPERATION;
        for (platform, operation, stderr, methods, fallback_fails) in [
            (
                "darwin",
                capture,
                FSYNC,
                &["fsync", "writeout-only"][..],
                false,
            ),
            ("darwin", capture, REF, &["fsync", "writeout-only"], false),
            (
                "darwin",
                capture,
                "fatal: Operation not supported",
                &["fsync"],
                false,
            ),
            ("darwin", capture, &ref_error, &["fsync"], false),
            ("darwin", capture, FSYNC, &["fsync", "writeout-only"], true),
            ("linux", capture, FSYNC, &["fsync"], false),
            ("darwin", TEST_OPERATION, FSYNC, &["fsync"], false),
            ("darwin", capture, BULK, &["batch", "writeout-only"], false),
            ("darwin", capture, REF, &["batch", "writeout-only"], false),
        ] {
            let case = format!("{platform}, {operation}, {methods:?}: {stderr}");
            let failing = if fallback_fails { "*" } else { methods[0] };
            let mut program = program(&format!(
                "echo \"$*\" >> $dir/runs
case \"$*\" in *core.fsyncMethod={failing}*) echo \"{stderr}\" >&2; exit 128;; esac"
            ));
            program.checkpoints.platform = platform;
            let is_batch = methods[0] == "batch";
            let args_of = |method: &str| {
                let mut args = vec!["-c", "core.fsync=objects,reference", "-c"];
                let first = match method {
                    "batch" => "core.fsyncMethod=fsync".to_owned(),
                    method => format!("core.fsyncMethod={method}"),
                };
                if is_batch {
                    args.extend([first.as_str(), "-c"]);
                }
                let last = format!("core.fsyncMethod={method}");
                args.extend([last.as_str(), "add"]);
                args.join(" ")
            };
            let args = args_of(methods[0]);
            let args: Vec<&str> = args.split(' ').collect();
            let result = program
                .checkpoints
                .execute(Run::new(operation, "/repo", &args));
            let result = result.await;
            let expected: Vec<String> = methods.iter().map(|method| args_of(method)).collect();
            assert_eq!(program.lines("runs"), expected, "{case}");
            let succeeds = methods.len() == 2 && !fallback_fails;
            assert_eq!(result.is_ok(), succeeds, "{case}");
            if let Err(error) = result {
                assert_eq!(error["_tag"], "VcsProcessExitError", "{case}");
                assert_eq!(error["exitCode"], 128, "{case}");
            }
        }
    }

    #[tokio::test]
    async fn runs_eight_git_processes_at_once() {
        let program = program("while [ ! -e $dir/go ]; do sleep 0.01; done");
        let (sent, mut started) = tokio::sync::mpsc::unbounded_channel();
        let on_spawn = || sent.send(()).unwrap();
        let mut runs: FuturesUnordered<_> = (0..9)
            .map(|_| {
                program.checkpoints.execute(Run {
                    on_spawn: Some(&on_spawn),
                    ..Run::new(TEST_OPERATION, "/repo", &["status"])
                })
            })
            .collect();
        for _ in 0..8 {
            tokio::select! {
                _ = runs.next() => panic!("every program waits"),
                _ = started.recv() => {}
            }
        }
        assert!(futures::poll!(runs.next()).is_pending());
        assert!(started.try_recv().is_err());
        std::fs::write(program.file("go"), "").unwrap();
        while let Some(done) = runs.next().await {
            assert!(done.is_ok());
        }
        assert!(started.try_recv().is_ok());
        assert_eq!(program.checkpoints.processes.available_permits(), 8);
    }

    #[tokio::test]
    async fn a_run_that_takes_too_long_is_over_with_a_timeout_error() {
        let program = program("while [ -e \"$0\" ]; do sleep 0.01; done");
        let run = Run {
            timeout: Duration::from_millis(50),
            ..Run::new(CAPTURE_OPERATION, "/repo", &["add"])
        };
        let error = error_of(program.checkpoints.execute(run).await);
        assert_eq!(error["_tag"], "VcsProcessTimeoutError");
        assert_eq!(error["timeoutMs"], 50);
    }

    #[tokio::test]
    async fn git_s_own_failure_is_told_before_the_input_it_did_not_read() {
        for (script, tag) in [
            ("exec < /dev/null; exit 0", "VcsProcessStdinWriteError"),
            ("exec < /dev/null; exit 3", "VcsProcessExitError"),
            ("kill -9 $$", "VcsProcessOutputReadError"),
        ] {
            let program = program(script);
            let run = Run {
                stdin: Some(vec![b'x'; 1024 * 1024]),
                ..Run::new(TEST_OPERATION, "/repo", &["update-index"])
            };
            let error = error_of(program.checkpoints.execute(run).await);
            assert_eq!(error["_tag"], tag, "{script}");
            if tag == "VcsProcessStdinWriteError" {
                assert_eq!(error["stdinBytes"], 1024 * 1024);
            }
        }
    }
}
