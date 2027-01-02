#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::HashMap;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
#[cfg(unix)]
use std::time::Duration;

use futures::FutureExt as _;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use super::git::HostGit;
use super::process::{VcsProcess, environment_of, exit_error, in_background};
use super::{ServerSourceControlHost, ServerSourceControlHostServices};
use crate::forge::source_control_core::server_discovery::is_vcs_process_spawn_error::is_missing_executable;
use crate::forge::source_control_definitions::registry::built_in_source_control_definitions;
#[cfg(unix)]
use crate::git_execute::GitRun;
use crate::server_source_control_host::{
    SourceControlGitRemoteBranch, SourceControlHost, SourceControlProcessInput,
};
use crate::source_control::source_control_host_secrets::{
    SourceControlHostSecretSlot, source_control_host_secret_name,
};

const PLATFORM: &str = if cfg!(windows) { "win32" } else { "linux" };

fn processes() -> VcsProcess {
    VcsProcess::new(PLATFORM, std::env::vars().collect())
}

fn host_with(
    settings: Option<Value>,
    secrets: Result<HashMap<String, Vec<u8>>, String>,
    updates: Arc<Mutex<Vec<Value>>>,
) -> ServerSourceControlHost {
    ServerSourceControlHost::new(ServerSourceControlHostServices {
        read_settings: Arc::new(move || settings.clone()),
        update_settings: Arc::new(move |patch: Value| {
            updates.lock().expect("lock").push(patch.clone());
            futures::future::ready(Ok(patch)).boxed()
        }),
        read_secret: Arc::new(move |name: &str| {
            secrets
                .as_ref()
                .map(|stored| stored.get(name).cloned())
                .map_err(Clone::clone)
        }),
        secrets: Arc::new(crate::server_secret_resolver::make(
            Vec::new(),
            HashMap::new,
        )),
        definitions: Arc::new(built_in_source_control_definitions().expect("definitions")),
        processes: Arc::new(processes()),
        vcs: Arc::new(crate::vcs_driver_registry::layer()),
        git: "git".to_string(),
    })
}

fn host() -> ServerSourceControlHost {
    host_with(None, Ok(HashMap::new()), Arc::default())
}

fn input(command: &str, args: &[&str], cwd: &str) -> SourceControlProcessInput {
    SourceControlProcessInput {
        operation: "test.run".to_string(),
        command: command.to_string(),
        args: args.iter().map(|arg| (*arg).to_string()).collect(),
        cwd: cwd.to_string(),
        spawn_cwd: None,
        stdin: None,
        on_stdout_chunk: None,
        env: None,
        allow_non_zero_exit: None,
        timeout_ms: None,
        max_output_bytes: None,
        output_mode: None,
        append_truncation_marker: None,
        classify_failure: None,
        concurrency: None,
        not_found_detail: None,
    }
}

fn git(cwd: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("run git");
    assert!(output.status.success(), "git {args:?} failed");
    String::from_utf8(output.stdout)
        .expect("utf-8")
        .trim()
        .to_string()
}

fn repository() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    git(dir.path(), &["init", "-b", "main"]);
    git(dir.path(), &["commit", "--allow-empty", "-m", "initial"]);
    let cwd = dir.path().to_string_lossy().into_owned();
    (dir, cwd)
}

/// A repository whose `origin` is another one with a `feature` branch.
fn cloned() -> (tempfile::TempDir, tempfile::TempDir, String) {
    let (source, source_path) = repository();
    git(source.path(), &["branch", "feature"]);
    let (clone, cwd) = repository();
    git(clone.path(), &["remote", "add", "origin", &source_path]);
    (source, clone, cwd)
}

fn remote_branch(cwd: &str, branch: &str) -> SourceControlGitRemoteBranch {
    SourceControlGitRemoteBranch {
        cwd: cwd.to_string(),
        remote_name: "origin".to_string(),
        remote_branch: branch.to_string(),
    }
}

#[tokio::test]
async fn refresh_leaves_an_ignored_local_file_the_new_head_tracks() {
    let (dir, cwd) = repository();
    git(dir.path(), &["checkout", "-b", "topic"]);
    std::fs::write(dir.path().join(".env"), "API_KEY=theirs\n").expect("env");
    git(dir.path(), &["add", "-f", ".env"]);
    git(dir.path(), &["commit", "-m", "track env"]);
    let target = git(dir.path(), &["rev-parse", "HEAD"]);
    git(dir.path(), &["checkout", "main"]);
    std::fs::write(dir.path().join(".env"), "API_KEY=mine\n").expect("env");
    let exclude = dir.path().join(".git/info/exclude");
    std::fs::create_dir_all(exclude.parent().unwrap()).expect("exclude dir");
    std::fs::write(&exclude, ".env\n").expect("exclude");
    let head = git(dir.path(), &["rev-parse", "HEAD"]);
    let host = HostGit::new(
        "git".to_string(),
        Arc::new(built_in_source_control_definitions().expect("definitions")),
    );

    let error = host
        .refresh_checked_out_branch(&cwd, &target, None)
        .await
        .expect_err("an ignored file blocks the move");

    assert!(
        error["detail"]
            .as_str()
            .unwrap_or_default()
            .contains(".env"),
        "{error}"
    );
    assert_eq!(git(dir.path(), &["rev-parse", "HEAD"]), head);
    assert_eq!(
        std::fs::read_to_string(dir.path().join(".env")).unwrap(),
        "API_KEY=mine\n"
    );
}

#[tokio::test]
async fn resolves_commits_and_lists_branches() {
    let (dir, cwd) = repository();
    let host = host();
    let head = git(dir.path(), &["rev-parse", "HEAD"]);
    assert_eq!(
        host.resolve_commit(cwd.clone(), "HEAD".into()).await,
        Ok(head)
    );
    host.create_branch(cwd.clone(), "topic".into(), "main".into())
        .await
        .expect("create");
    assert_eq!(
        host.list_local_branch_names(cwd.clone()).await,
        Ok(vec!["main".to_string(), "topic".to_string()])
    );
    let refused = host
        .create_branch(cwd.clone(), "other".into(), "--force".into())
        .await
        .expect_err("option-like start point");
    assert_eq!(refused["detail"], "Ref names cannot start with '-'.");
    host.switch_ref(json!({ "cwd": cwd, "refName": "topic" }))
        .await
        .expect("switch");
    assert_eq!(git(dir.path(), &["branch", "--show-current"]), "topic");
}

#[tokio::test]
async fn reads_and_writes_config_values() {
    let (_dir, cwd) = repository();
    let host = host();
    let key = || "ortres.test".to_string();
    assert_eq!(host.read_config_value(cwd.clone(), key()).await, Ok(None));
    host.write_config_value(cwd.clone(), key(), "a value".into())
        .await
        .expect("write");
    assert_eq!(
        host.read_config_value(cwd, key()).await,
        Ok(Some("a value".to_string()))
    );
}

#[tokio::test]
async fn prefers_origin_as_the_primary_remote() {
    let (dir, cwd) = repository();
    let host = host();
    let missing = host
        .resolve_primary_remote_name(cwd.clone())
        .await
        .expect_err("no remote");
    assert_eq!(
        missing["detail"],
        "No git remote is configured for this repository."
    );
    git(
        dir.path(),
        &["remote", "add", "upstream", "https://example.com/a/b"],
    );
    assert_eq!(
        host.resolve_primary_remote_name(cwd.clone()).await,
        Ok("upstream".to_string())
    );
    git(
        dir.path(),
        &["remote", "add", "origin", "https://example.com/c/d"],
    );
    assert_eq!(
        host.resolve_primary_remote_name(cwd).await,
        Ok("origin".to_string())
    );
}

#[tokio::test]
async fn reuses_a_remote_for_the_same_repository_and_suffixes_taken_names() {
    let (dir, cwd) = repository();
    git(
        dir.path(),
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/acme/widgets.git",
        ],
    );
    let host = host();
    let ensure =
        |name: &str, url: &str| host.ensure_remote(cwd.clone(), name.to_string(), url.to_string());
    assert_eq!(
        ensure("acme", "git@github.com:acme/widgets.git").await,
        Ok("origin".to_string())
    );
    assert_eq!(
        ensure(" Fork Owner! ", "https://github.com/fork/widgets.git").await,
        Ok("Fork-Owner".to_string())
    );
    assert_eq!(
        ensure("Fork Owner", "https://github.com/other/widgets.git").await,
        Ok("Fork-Owner-1".to_string())
    );
    assert_eq!(
        ensure("///", "https://github.com/third/widgets.git").await,
        Ok("fork".to_string())
    );
}

#[tokio::test]
async fn lists_remotes_of_a_repository_only() {
    let (dir, cwd) = repository();
    git(
        dir.path(),
        &["remote", "add", "origin", "https://example.com/a/b"],
    );
    git(
        dir.path(),
        &[
            "remote",
            "set-url",
            "--push",
            "origin",
            "https://example.com/a/push",
        ],
    );
    let host = host();
    let listing = host.remotes(cwd).await.expect("resolved");
    let listing = listing.await.expect("listed");
    assert_eq!(
        listing["remotes"],
        json!([{
            "name": "origin",
            "url": "https://example.com/a/b",
            "pushUrl": { "_tag": "Some", "value": "https://example.com/a/push" },
            "isPrimary": true,
        }])
    );
    let plain = tempfile::tempdir().expect("tempdir");
    let error = host
        .remotes(plain.path().to_string_lossy().into_owned())
        .await
        .err()
        .expect("not a repository");
    assert_eq!(error["_tag"], "VcsUnsupportedOperationError");
}

#[tokio::test]
async fn fetches_a_remote_branch_into_a_new_or_existing_local_branch() {
    let (source, clone, cwd) = cloned();
    let host = host();
    let tips_match = || {
        assert_eq!(
            git(clone.path(), &["rev-parse", "review"]),
            git(source.path(), &["rev-parse", "feature"])
        );
    };
    host.fetch_remote_branch(remote_branch(&cwd, "feature"), "review".into())
        .await
        .expect("fetch");
    tips_match();
    git(source.path(), &["checkout", "feature"]);
    git(source.path(), &["commit", "--allow-empty", "-m", "more"]);
    host.fetch_remote_branch(remote_branch(&cwd, "feature"), "review".into())
        .await
        .expect("fetch again");
    tips_match();
}

#[tokio::test]
async fn reports_a_missing_remote_branch() {
    let (_source, _clone, cwd) = cloned();
    let error = host()
        .fetch_remote_tracking_branch(remote_branch(&cwd, "absent"))
        .await
        .expect_err("no such branch");
    assert_eq!(error["_tag"], "GitCommandError");
    assert_eq!(error["operation"], "GitVcsDriver.fetchRemoteTrackingBranch");
}

#[tokio::test]
async fn adds_the_fetch_mapping_an_upstream_needs() {
    let (_source, clone, cwd) = cloned();
    git(
        clone.path(),
        &[
            "config",
            "remote.origin.fetch",
            "+refs/heads/main:refs/remotes/origin/main",
        ],
    );
    let host = host();
    host.fetch_remote_tracking_branch(remote_branch(&cwd, "feature"))
        .await
        .expect("fetch");
    git(
        clone.path(),
        &["branch", "--no-track", "feature", "origin/feature"],
    );
    host.set_branch_upstream(remote_branch(&cwd, "feature"), "feature".into())
        .await
        .expect("upstream");
    assert_eq!(
        git(clone.path(), &["config", "branch.feature.merge"]),
        "refs/heads/feature"
    );
    assert!(
        git(
            clone.path(),
            &["config", "--get-all", "remote.origin.fetch"]
        )
        .contains("+refs/heads/feature*:refs/remotes/origin/feature*")
    );
}

#[tokio::test]
async fn executes_git_with_an_output_limit() {
    let (_dir, cwd) = repository();
    let output = host()
        .execute(
            "test.execute".into(),
            cwd,
            vec!["rev-parse".into(), "HEAD".into()],
            Some(8),
            Some(true),
        )
        .await
        .expect("run");
    assert_eq!(output.exit_code, json!(0));
    assert!(output.stdout_truncated);
}

#[tokio::test]
async fn explains_a_locked_index() {
    let (dir, cwd) = repository();
    std::fs::write(dir.path().join(".git/index.lock"), "held").expect("lock");
    std::fs::write(dir.path().join("a"), "a").expect("file");
    let error = processes()
        .run(input("git", &["add", "a"], &cwd))
        .await
        .expect_err("locked");
    assert_eq!(error["_tag"], "VcsProcessExitError");
    assert_eq!(error["exitCode"], 128);
    assert_eq!(error["failureKind"], "command-failed");
    assert_eq!(
        error["detail"],
        "Git's index is locked. Wait for other Git operations to finish, then try again."
    );
}

#[test]
fn classifies_git_exit_retryability_without_keeping_stderr() {
    const LOCKED: &str =
        "Git's index is locked. Wait for other Git operations to finish, then try again.";
    const PLAIN: &str = "Process exited with a non-zero status.";
    for (stderr, retryable, detail) in [
        (
            "fatal: Unable to create '/private/repo/index.lock': File exists",
            true,
            LOCKED,
        ),
        (
            "fatal: Unable to create 'C:\\private\\repo\\.git\\index.lock': File exists.",
            true,
            LOCKED,
        ),
        (
            "fatal: Unable to create '/private/repo/.git/config.lock': File exists.",
            true,
            PLAIN,
        ),
        (
            "fatal: Unable to create '/private/repo/index.lock': Permission denied",
            false,
            PLAIN,
        ),
        (
            "error: open(\"/private/repo/file\"): No such file or directory",
            true,
            PLAIN,
        ),
        (
            "fatal: unable to stat '/private/repo/file': No such file or directory",
            true,
            PLAIN,
        ),
        (
            "error: open(\"/private/repo/file\"): Permission denied",
            false,
            PLAIN,
        ),
        (
            "error: '/private/repo/child/' does not have a commit checked out",
            false,
            PLAIN,
        ),
        ("fatal: index file corrupt", false, PLAIN),
    ] {
        let error = exit_error(&input("git", &["add"], "/repo"), 128, stderr, false);
        assert_eq!(error["retryable"] == json!(true), retryable, "{stderr}");
        assert_eq!(error["detail"], detail, "{stderr}");
        assert!(!error.to_string().contains("private"), "{stderr}");
    }
}

#[test]
fn classifies_authentication_rate_limits_and_the_commands_own_kind() {
    let run = input("glab", &["api"], "/repo");
    for (stderr, kind, detail) in [
        (
            "authentication failed for token test-token",
            "authentication",
            "Authentication failed.",
        ),
        (
            "GraphQL: API rate limit already exceeded for user",
            "rate-limited",
            "API rate limit exceeded.",
        ),
        (
            "HTTP 404: 404 Not Found",
            "command-failed",
            "Process exited with a non-zero status.",
        ),
    ] {
        let error = exit_error(&run, 1, stderr, false);
        assert_eq!(error["failureKind"], kind);
        assert_eq!(error["detail"], detail);
        assert_eq!(error["stderrLength"], stderr.len());
        assert!(!error.to_string().contains("test-token"));
    }
    let mut classified = input("glab", &["api"], "/repo");
    classified.classify_failure = Some(Arc::new(|stderr: &str| {
        stderr.contains("404").then(|| "not-found".to_string())
    }));
    classified.not_found_detail = Some("Merge request not found.".to_string());
    let error = exit_error(&classified, 1, "HTTP 404", false);
    assert_eq!(error["failureKind"], "not-found");
    assert_eq!(error["detail"], "Merge request not found.");
}

#[test]
fn git_runs_in_english_without_inherited_repository_selectors() {
    let inherited = HashMap::from([
        ("GIT_DIR".to_string(), "/elsewhere".to_string()),
        ("LANG".to_string(), "zh_TW.UTF-8".to_string()),
    ]);
    let own = HashMap::from([("LANG".to_string(), None)]);
    let environment = environment_of(&inherited, "linux", "git", Some(&own));
    let mut unset = environment.unset;
    unset.sort();
    assert_eq!(unset, ["GIT_DIR", "LANG"]);
    assert_eq!(environment.set["LANGUAGE"], "C");
    assert_eq!(environment.set["GIT_CONFIG_COUNT"], "3");
    assert_eq!(environment.set["GIT_CONFIG_KEY_0"], "safe.bareRepository");
    assert_eq!(environment.set["GIT_CONFIG_VALUE_2"], "0");
    let other = environment_of(&inherited, "linux", "gh", None);
    assert!(other.unset.is_empty());
    assert!(!other.set.contains_key("LANGUAGE"));
}

#[tokio::test]
async fn keeps_git_from_opening_a_folder_laid_out_as_a_bare_repository() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(dir.path().join("objects/info")).expect("objects");
    std::fs::create_dir_all(dir.path().join("refs/heads")).expect("refs");
    std::fs::write(dir.path().join("HEAD"), "ref: refs/heads/main\n").expect("head");
    std::fs::write(
        dir.path().join("config"),
        "[core]\n\trepositoryformatversion = 0\n\tbare = false\n\tworktree = .\n\tfsmonitor = \"echo ran >> fsmonitor-runs; false\"\n",
    )
    .expect("config");
    let mut run = input("git", &["status"], &dir.path().to_string_lossy());
    run.allow_non_zero_exit = Some(true);
    let output = processes().run(run).await.expect("run");
    assert!(output.exit_code != json!(0));
    assert!(!dir.path().join("fsmonitor-runs").exists());
}

#[tokio::test]
async fn gives_a_child_the_servers_environment_and_not_only_this_processs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut environment: HashMap<String, String> = std::env::vars().collect();
    environment.insert("ORTRES_TEST_INHERITED".to_string(), "server".to_string());
    let processes = VcsProcess::new(PLATFORM, environment);
    // A shell alias prints what git's own environment holds, on every platform.
    let probe = input(
        "git",
        &[
            "-c",
            "alias.probe=!echo \"[$ORTRES_TEST_INHERITED]\"",
            "probe",
        ],
        &dir.path().to_string_lossy(),
    );
    let output = processes.run(probe.clone()).await.expect("run");
    assert_eq!(output.stdout.trim(), "[server]");

    let mut removed = probe;
    removed.env = Some(HashMap::from([("ORTRES_TEST_INHERITED".to_string(), None)]));
    let output = processes.run(removed).await.expect("run");
    assert_eq!(output.stdout.trim(), "[]");
}

#[tokio::test]
async fn retains_spawn_causes_without_the_arguments() {
    let dir = tempfile::tempdir().expect("tempdir");
    let error = processes()
        .run(input(
            "definitely-not-an-ortres-executable",
            &["--token=test-token"],
            &dir.path().to_string_lossy(),
        ))
        .await
        .expect_err("no such program");
    assert_eq!(error["_tag"], "VcsProcessSpawnError");
    assert_eq!(error["argumentCount"], 1);
    let reason = &error["cause"]["reason"];
    assert_eq!(reason["_tag"], "NotFound");
    assert_eq!(reason["module"], "ChildProcess");
    assert!(is_missing_executable(&error));
    assert!(!error.to_string().contains("test-token"));
}

#[tokio::test]
async fn tells_a_deleted_folder_from_a_missing_program() {
    let dir = tempfile::tempdir().expect("tempdir");
    let gone = dir.path().to_string_lossy().into_owned();
    dir.close().expect("deleted");
    let error = processes()
        .run(input("definitely-not-an-ortres-executable", &[], &gone))
        .await
        .expect_err("no such folder");
    assert_eq!(error["_tag"], "VcsProcessSpawnError");
    let reason = &error["cause"]["reason"];
    assert_eq!(reason["_tag"], "NotFound");
    assert_eq!(reason["module"], "FileSystem");
    assert_eq!(reason["pathOrDescriptor"], gone);
    assert!(!is_missing_executable(&error));
}

#[tokio::test]
async fn bounds_output_by_truncating_or_failing_and_streams_every_byte() {
    let (_dir, cwd) = repository();
    let chunks = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&chunks);
    let mut run = input("git", &["--version"], &cwd);
    run.max_output_bytes = Some(3);
    run.append_truncation_marker = Some(true);
    run.on_stdout_chunk = Some(Arc::new(move |chunk: &[u8]| {
        seen.lock().expect("lock").extend_from_slice(chunk);
    }));
    let processes = processes();
    let output = processes.run(run).await.expect("run");
    assert_eq!(output.stdout, "git\n\n[truncated]");
    assert!(output.stdout_truncated);
    assert!(!output.stderr_truncated);
    assert!(chunks.lock().expect("lock").starts_with(b"git version"));

    let mut run = input("git", &["--version"], &cwd);
    run.max_output_bytes = Some(3);
    run.output_mode = Some("error".to_string());
    let error = processes.run(run).await.expect_err("too long");
    assert_eq!(error["_tag"], "VcsProcessOutputLimitError");
    assert_eq!(error["stream"], "stdout");
    assert_eq!(error["maxBytes"], 3);
}

#[tokio::test]
async fn writes_stdin_to_the_process() {
    let (_dir, cwd) = repository();
    let mut run = input("git", &["hash-object", "--stdin"], &cwd);
    run.stdin = Some("hello\n".to_string());
    let output = processes().run(run).await.expect("run");
    assert_eq!(
        output.stdout.trim(),
        "ce013625030ba8dba906f756967f9e9ca394464a"
    );
}

#[tokio::test]
async fn holds_back_runs_that_share_a_key_and_leaves_git_a_slot() {
    let (_dir, cwd) = repository();
    let processes = processes();
    let key = Arc::new(Semaphore::new(0));
    processes
        .keyed
        .lock()
        .expect("lock")
        .insert("host-cli".to_string(), Arc::clone(&key));
    let mut keyed = input("git", &["--version"], &cwd);
    keyed.concurrency = Some(("host-cli".to_string(), 4));
    assert!(processes.run(keyed).now_or_never().is_none());

    let forge = processes.non_git.acquire_many(4).await.expect("permits");
    let mut waiting = Box::pin(processes.run(input("tea", &["pulls"], &cwd)));
    assert!((&mut waiting).now_or_never().is_none());
    assert_eq!(processes.processes.available_permits(), 8);
    processes
        .run(input("git", &["--version"], &cwd))
        .await
        .expect("git has its own slots");
    drop(forge);
}

fn stored_settings() -> Value {
    json!({ "sourceControlHosts": {
        "gitcafe": { "token": crate::server_settings::SECRET_REDACTED },
        "github": {
            "tokens": { "github.com": crate::server_settings::SECRET_REDACTED },
        },
    } })
}

#[tokio::test]
async fn fills_in_stored_secrets_and_passes_updates_on() {
    let name = |kind: &str, field: &str, server_host: Option<&str>| {
        source_control_host_secret_name(&SourceControlHostSecretSlot {
            kind: kind.to_string(),
            field: field.to_string(),
            server_host: server_host.map(str::to_string),
        })
    };
    let stored = HashMap::from([(
        name("github", "tokens", Some("github.com")),
        b"test-token".to_vec(),
    )]);
    let updates = Arc::new(Mutex::new(Vec::new()));
    let host = host_with(Some(stored_settings()), Ok(stored), Arc::clone(&updates));
    let settings = host.get().await.expect("settings");
    assert_eq!(
        settings["sourceControlHosts"],
        json!({
            "gitcafe": { "token": "" },
            "github": { "tokens": { "github.com": "test-token" } },
        })
    );
    assert_eq!(
        host.get_with_secrets("github".into()).await,
        Ok(settings.clone())
    );
    host.update(json!({ "a": 1 })).await.expect("update");
    assert_eq!(*updates.lock().expect("lock"), [json!({ "a": 1 })]);
}

#[tokio::test]
async fn fails_when_the_settings_or_a_secret_cannot_be_read() {
    let error = host().get().await.expect_err("unreadable settings");
    assert_eq!(error["_tag"], "ServerSettingsError");
    assert_eq!(error["operation"], "read-file");
    let host = host_with(
        Some(stored_settings()),
        Err("denied".to_string()),
        Arc::default(),
    );
    let error = host.get().await.expect_err("unreadable secret");
    assert_eq!(error["operation"], "read-secret");
}

#[tokio::test]
async fn background_runs_leave_a_slot_for_the_rest() {
    let (_dir, cwd) = repository();
    let processes = processes();
    let held = processes.background.acquire_many(3).await.expect("permits");
    assert_eq!(processes.background.available_permits(), 0);
    let mut waiting = Box::pin(in_background(processes.run(input("tea", &["pulls"], &cwd))));
    assert!((&mut waiting).now_or_never().is_none());
    assert_eq!(processes.non_git.available_permits(), 4);
    assert_eq!(processes.processes.available_permits(), 8);
    // A user's call and background git do not wait for it.
    let user = processes.run(input("git", &["--version"], &cwd));
    user.await.expect("a user's git");
    let background_git = in_background(processes.run(input("git", &["--version"], &cwd)));
    background_git.await.expect("background git");
    let users_forge = processes.run(input("t3-no-such-forge", &[], &cwd));
    assert!(users_forge.await.is_err(), "it got as far as the spawn");
    drop(held);
}

#[cfg(unix)]
#[tokio::test]
async fn a_merge_that_times_out_leaves_no_index_lock() {
    let (_dir, repo) = repository();
    let path = Path::new(&repo);
    git(path, &["config", "filter.slow.smudge", "sleep 3; cat"]);
    git(path, &["config", "filter.slow.clean", "cat"]);
    // Committed first: the slow file is then all the merge writes, so a stopped one leaves nothing.
    std::fs::write(path.join(".gitattributes"), "*.slow filter=slow\n").expect("attributes");
    git(path, &["add", ".gitattributes"]);
    git(path, &["commit", "-q", "-m", "filter"]);
    git(path, &["checkout", "-q", "-b", "topic"]);
    std::fs::write(path.join("x.slow"), "x\n").expect("x.slow");
    git(path, &["add", "."]);
    git(path, &["commit", "-q", "-m", "slow"]);
    git(path, &["checkout", "-q", "main"]);
    let definitions = Arc::new(built_in_source_control_definitions().expect("definitions"));
    let host = HostGit::new("git".to_string(), definitions);
    let merge = || {
        let args = vec!["merge".into(), "--ff-only".into(), "topic".into()];
        GitRun::new("test.merge", &repo, args)
    };

    let mut timed_out = merge();
    timed_out.timeout = Some(Duration::from_secs(1));
    let error = host.run(timed_out).await.expect_err("timed out");

    assert!(error.to_string().contains("timed out"), "{error}");
    assert!(!path.join(".git/index.lock").exists());
    host.run(merge()).await.expect("the next merge");
}

#[cfg(unix)]
#[tokio::test]
async fn a_timed_out_program_has_no_living_child_when_the_call_returns() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cwd = dir.path().to_string_lossy().into_owned();
    let mut slow = input("sh", &["-c", "sleep 30 & echo $! > child; wait"], &cwd);
    slow.timeout_ms = Some(2000);

    let error = processes().run(slow).await.expect_err("timed out");

    assert_eq!(error["_tag"], "VcsProcessTimeoutError");
    let child = std::fs::read_to_string(dir.path().join("child")).expect("child");
    let alive = Command::new("kill")
        .args(["-0", child.trim()])
        .status()
        .expect("kill");
    assert!(!alive.success(), "the program's child is still running");
}
