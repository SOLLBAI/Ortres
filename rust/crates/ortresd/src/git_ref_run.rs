#![allow(dead_code)]

use std::time::Duration;

use serde_json::{Value, json};

use crate::git::{Collect, collect};
use crate::git_command_error::option_like_ref_error;
use crate::git_execute::{GitFailure, GitRun, execute_git};
use crate::git_switch_ref::create_ref_args;

/// `createRef` without `switchRef`: `{"refName": ref_name}` or the error.
pub async fn create_ref(
    git: &str,
    cwd: &str,
    ref_name: &str,
    start_point: Option<&str>,
) -> Result<Value, GitFailure> {
    let args = match create_ref_args(ref_name, start_point) {
        Ok(args) => args,
        Err(_) => {
            return Err(GitFailure::Error(option_like_ref_error(
                "GitVcsDriver.createRef",
                cwd,
            )));
        }
    };
    let mut run = GitRun::new("GitVcsDriver.createRef", cwd, args);
    run.timeout = Some(Duration::from_millis(10_000));
    run.fallback_error_detail = Some("git branch create failed");
    execute_git(git, &run).await?;
    Ok(json!({ "refName": ref_name }))
}

/// `initRepository`: `Value::Null` when `git -C <cwd> init` exits 0, else `HandBack`.
pub async fn init_repo(git: &str, cwd: &str) -> Result<Value, GitFailure> {
    // Spawn from the process cwd so a relative `cwd` reaches Git once, through `-C`.
    let collected = collect(
        git,
        &["-C", cwd, "init"],
        ".",
        &[],
        None,
        Some(Duration::from_millis(10_000)),
        64 * 1024,
        false,
    )
    .await;
    match collected {
        Collect::Done(done) if done.code == Some(0) => Ok(Value::Null),
        _ => Err(GitFailure::HandBack),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use std::path::Path;
    use std::process::Command;

    use super::*;
    use crate::git_command_error::utf16_len;

    fn run_git(cwd: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args(args)
            .current_dir(cwd)
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?} failed");
    }

    fn git_output(cwd: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(cwd)
            .output()
            .expect("run git");
        assert!(output.status.success(), "git {args:?} failed");
        String::from_utf8(output.stdout).expect("utf-8 git output")
    }

    fn make_repo() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path();
        run_git(path, &["init", "-q", "-b", "main"]);
        run_git(path, &["config", "user.name", "T"]);
        run_git(path, &["config", "user.email", "t@example.test"]);
        run_git(path, &["config", "commit.gpgsign", "false"]);
        std::fs::write(path.join("a.txt"), "a\n").expect("write a.txt");
        run_git(path, &["add", "."]);
        run_git(path, &["commit", "-q", "-m", "init"]);
        let cwd = path.to_string_lossy().into_owned();
        (dir, cwd)
    }

    fn error_of(result: Result<Value, GitFailure>) -> Value {
        let error = result.expect_err("expected GitFailure");
        assert!(
            matches!(error, GitFailure::Error(_)),
            "expected GitFailure::Error"
        );
        match error {
            GitFailure::Error(value) => value,
            GitFailure::HandBack => Value::Null,
        }
    }

    fn without_stderr_length(error: &Value) -> String {
        let Some(object) = error.as_object() else {
            return String::new();
        };
        let mut copy = serde_json::Map::new();
        for (key, value) in object {
            if key != "stderrLength" {
                copy.insert(key.clone(), value.clone());
            }
        }
        serde_json::to_string(&Value::Object(copy)).expect("serialize error")
    }

    fn assert_exit_error(result: Result<Value, GitFailure>, expected: Value) {
        let error = error_of(result);
        let stderr_length = error.get("stderrLength").and_then(Value::as_u64);
        assert!(
            stderr_length.is_some_and(|length| length > 0),
            "stderrLength should be a positive number, got {error}"
        );
        assert_eq!(
            without_stderr_length(&error),
            serde_json::to_string(&expected).expect("serialize expected")
        );
    }

    fn branch_listed(path: &Path, name: &str) -> bool {
        git_output(path, &["branch", "--list", name])
            .lines()
            .any(|line| line.trim().trim_start_matches("* ").trim() == name)
    }

    fn branch_stderr_utf16_len(path: &Path, branch: &str) -> usize {
        let output = Command::new("git")
            .args(["branch", "--", branch])
            .current_dir(path)
            .env("LANGUAGE", "C")
            .output()
            .expect("run git branch");
        assert!(!output.status.success(), "git branch should fail");
        utf16_len(&String::from_utf8_lossy(&output.stderr))
    }

    #[tokio::test]
    async fn creates_a_branch_without_start_point() {
        let (dir, cwd) = make_repo();
        let result = create_ref("git", &cwd, "feature", None).await.expect("ok");
        assert_eq!(result, json!({"refName": "feature"}));
        assert!(branch_listed(dir.path(), "feature"));
    }

    #[tokio::test]
    async fn existing_branch_reports_branch_already_exists() {
        let (_dir, cwd) = make_repo();
        create_ref("git", &cwd, "feature", None).await.expect("ok");
        assert_exit_error(
            create_ref("git", &cwd, "feature", None).await,
            json!({
                "_tag": "GitCommandError",
                "operation": "GitVcsDriver.createRef",
                "command": "git",
                "cwd": cwd,
                "argumentCount": 3,
                "exitCode": 128,
                "stdoutLength": 0,
                "reason": "branch_already_exists",
                "detail": "git branch create failed",
            }),
        );
    }

    #[tokio::test]
    async fn missing_start_point_reports_ref_not_found() {
        let (_dir, cwd) = make_repo();
        assert_exit_error(
            create_ref("git", &cwd, "x", Some("nope")).await,
            json!({
                "_tag": "GitCommandError",
                "operation": "GitVcsDriver.createRef",
                "command": "git",
                "cwd": cwd,
                "argumentCount": 4,
                "exitCode": 128,
                "stdoutLength": 0,
                "reason": "ref_not_found",
                "detail": "git branch create failed",
            }),
        );
    }

    #[tokio::test]
    async fn option_like_start_point_is_refused_before_running_git() {
        let (dir, cwd) = make_repo();
        let error = error_of(create_ref("git", &cwd, "y", Some("-f")).await);
        let expected = json!({
            "_tag": "GitCommandError",
            "operation": "GitVcsDriver.createRef",
            "command": "git",
            "cwd": cwd,
            "detail": "Ref names cannot start with '-'.",
        });
        assert_eq!(
            serde_json::to_string(&error).expect("serialize error"),
            serde_json::to_string(&expected).expect("serialize expected")
        );
        assert!(!branch_listed(dir.path(), "y"));
    }

    #[tokio::test]
    async fn non_ascii_branch_stderr_length_is_utf16() {
        let (dir, cwd) = make_repo();
        let result = create_ref("git", &cwd, "café", None).await.expect("ok");
        assert_eq!(result, json!({"refName": "café"}));
        let error = error_of(create_ref("git", &cwd, "café", None).await);
        let stderr_length = error.get("stderrLength").and_then(Value::as_u64);
        assert!(stderr_length.is_some_and(|length| length > 0));
        assert_eq!(
            stderr_length,
            Some(branch_stderr_utf16_len(dir.path(), "café") as u64)
        );
        let expected = json!({
            "_tag": "GitCommandError",
            "operation": "GitVcsDriver.createRef",
            "command": "git",
            "cwd": cwd,
            "argumentCount": 3,
            "exitCode": 128,
            "stdoutLength": 0,
            "reason": "branch_already_exists",
            "detail": "git branch create failed",
        });
        assert_eq!(
            without_stderr_length(&error),
            serde_json::to_string(&expected).expect("serialize expected")
        );
    }

    #[tokio::test]
    async fn initializes_an_empty_folder_and_is_idempotent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cwd = dir.path().to_string_lossy().into_owned();
        let first = init_repo("git", &cwd).await.expect("ok");
        assert_eq!(first, Value::Null);
        assert!(dir.path().join(".git").join("HEAD").exists());
        let second = init_repo("git", &cwd).await.expect("ok");
        assert_eq!(second, Value::Null);
    }

    #[tokio::test]
    async fn init_failure_hands_back() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("missing").join("x");
        let cwd = missing.to_string_lossy().into_owned();
        assert_eq!(init_repo("git", &cwd).await, Err(GitFailure::HandBack));
    }

    #[tokio::test]
    async fn relative_cwd_initializes_only_that_directory() {
        let process_cwd = std::env::current_dir().expect("current dir");
        let dir = tempfile::Builder::new()
            .prefix("git-ref-run-")
            .tempdir_in(&process_cwd)
            .expect("tempdir");
        let name = dir
            .path()
            .file_name()
            .expect("dir name")
            .to_string_lossy()
            .into_owned();
        std::fs::create_dir(dir.path().join(&name)).expect("nested dir");
        let result = init_repo("git", &name).await.expect("ok");
        assert_eq!(result, Value::Null);
        assert!(dir.path().join(".git").join("HEAD").exists());
        assert!(!dir.path().join(&name).join(".git").exists());
    }
}
