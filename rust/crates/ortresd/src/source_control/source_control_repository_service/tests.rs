//! `SourceControlRepositoryService.test.ts`.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::HashMap;

use ortres_protocol::Failure;
use pretty_assertions::assert_eq;
use serde_json::json;
use tokio::sync::Notify;

use super::remote_url::PublishInput;
use super::*;
use crate::forge::source_control_gitlab::server_git_lab_cli::git_lab_cli::{GitLabCli, ProcessRun};
use crate::forge::source_control_gitlab::server_git_lab_source_control_provider as git_lab;
use crate::git_execute::{GitFailure, GitRun, execute_git};
use crate::server_source_control_provider::{
    ChangeRequest, CheckoutChangeRequestInput, CreateChangeRequestInput, CreateRepositoryInput,
    GetChangeRequestInput, GetDefaultBranchInput, ListChangeRequestsInput,
};
use crate::source_control::source_control_rpc;
use crate::source_control::test_host::ProbeHost;

const URL: &str = "https://github.com/octocat/t3code";
const SSH_URL: &str = "git@github.com:octocat/t3code.git";
const PLAIN_HTTPS: &str = "https://github.com/octocat/t3code.git";

fn clone_urls() -> SourceControlRepositoryCloneUrls {
    SourceControlRepositoryCloneUrls {
        name_with_owner: "octocat/t3code".to_owned(),
        url: URL.to_owned(),
        ssh_url: SSH_URL.to_owned(),
    }
}

type Answer<T> = BoxFuture<'static, Result<T, SourceControlProviderError>>;

/// Answers lookups and creations; with a cause, lookups fail with it.
struct Provider {
    lookup_failure: Option<(&'static str, Option<Value>)>,
}

fn unexpected<T>() -> Answer<T> {
    panic!("unexpected provider operation")
}

impl SourceControlProvider for Provider {
    fn kind(&self) -> &str {
        "github"
    }
    fn list_change_requests(&self, _: ListChangeRequestsInput) -> Answer<Vec<ChangeRequest>> {
        unexpected()
    }
    fn get_change_request(&self, _: GetChangeRequestInput) -> Answer<ChangeRequest> {
        unexpected()
    }
    fn create_change_request(&self, _: CreateChangeRequestInput) -> Answer<()> {
        unexpected()
    }
    fn get_repository_clone_urls(
        &self,
        input: GetRepositoryCloneUrlsInput,
    ) -> Answer<SourceControlRepositoryCloneUrls> {
        let answer = match &self.lookup_failure {
            None => Ok(clone_urls()),
            Some((detail, cause)) => Err(SourceControlProviderError {
                provider: "bitbucket".to_owned(),
                operation: "getRepositoryCloneUrls".to_owned(),
                cwd: input.cwd,
                command: None,
                repository: None,
                reference: None,
                detail: (*detail).to_owned(),
                cause: cause.as_ref().map(Value::to_string),
            }),
        };
        Box::pin(async move { answer })
    }
    fn create_repository(
        &self,
        _: CreateRepositoryInput,
    ) -> Answer<SourceControlRepositoryCloneUrls> {
        Box::pin(async { Ok(clone_urls()) })
    }
    fn get_default_branch(&self, _: GetDefaultBranchInput) -> Answer<Option<String>> {
        Box::pin(async { Ok(None) })
    }
    fn checkout_change_request(&self, _: CheckoutChangeRequestInput) -> Answer<()> {
        unexpected()
    }
}

type Execute =
    Box<dyn Fn(GitCommand) -> BoxFuture<'static, Result<(), Value>> + Send + Sync + 'static>;

struct Git {
    execute: Execute,
    remote_name: &'static str,
    /// The reason of each push that fails, in order; the pushes after them work.
    push_failures: Mutex<VecDeque<Option<&'static str>>>,
    calls: Mutex<Vec<String>>,
}

impl Git {
    fn new(execute: impl Fn(GitCommand) -> Result<(), Value> + Send + Sync + 'static) -> Self {
        Self::deferred(move |command| {
            let answer = execute(command);
            Box::pin(async move { answer })
        })
    }

    fn deferred(
        execute: impl Fn(GitCommand) -> BoxFuture<'static, Result<(), Value>> + Send + Sync + 'static,
    ) -> Self {
        Self {
            execute: Box::new(execute),
            remote_name: "origin",
            push_failures: Mutex::default(),
            calls: Mutex::default(),
        }
    }

    fn working() -> Self {
        Self::new(|_| Ok(()))
    }

    fn record(&self, call: String) {
        self.calls.lock().unwrap().push(call);
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

fn git_error(reason: Option<&str>) -> Value {
    let mut error = json!({ "_tag": "GitCommandError" });
    if let Some(reason) = reason {
        error["reason"] = json!(reason);
    }
    error
}

impl RepositoryGit for Git {
    fn execute(&self, command: GitCommand) -> BoxFuture<'static, Result<(), Value>> {
        self.record(command.args.join(" "));
        (self.execute)(command)
    }
    fn invalidate_refs(&self, cwd: String) -> BoxFuture<'static, ()> {
        self.record(format!("invalidateRefs {cwd}"));
        Box::pin(async {})
    }
    fn ensure_remote(
        &self,
        _: String,
        _: String,
        _: String,
    ) -> BoxFuture<'static, Result<String, Value>> {
        let name = self.remote_name.to_owned();
        Box::pin(async move { Ok(name) })
    }
    fn push_current_branch(
        &self,
        cwd: String,
        remote_name: String,
    ) -> BoxFuture<'static, Result<String, Value>> {
        self.record(format!("push {cwd} {remote_name}"));
        let failure = self.push_failures.lock().unwrap().pop_front();
        Box::pin(async move {
            match failure {
                Some(reason) => Err(git_error(reason)),
                None => Ok("feature/remote-v1".to_owned()),
            }
        })
    }
    fn status_branch(&self, _: String) -> BoxFuture<'static, Result<Option<String>, Value>> {
        Box::pin(async { Ok(Some("main".to_owned())) })
    }
}

fn service_with(
    provider: impl SourceControlProvider + 'static,
    git: Arc<dyn RepositoryGit>,
) -> SourceControlRepositoryService {
    let provider: Arc<dyn SourceControlProvider> = Arc::new(provider);
    SourceControlRepositoryService {
        cwd: text_of(&std::env::current_dir().unwrap()),
        home: text_of(&std::env::temp_dir()),
        git,
        providers: Arc::new(move |_| Arc::clone(&provider)),
        lfs_poll_interval: Duration::from_millis(5),
    }
}

fn service(git: Arc<Git>) -> SourceControlRepositoryService {
    service_with(
        Provider {
            lookup_failure: None,
        },
        git,
    )
}

fn remote(url: &str, destination: &Path) -> CloneInput {
    CloneInput {
        remote_url: Some(url.to_owned()),
        destination_path: text_of(destination),
        ..CloneInput::default()
    }
}

fn say(command: &GitCommand, line: &str) {
    (command.on_stderr_line.as_ref().unwrap())(line);
}

#[tokio::test]
async fn tells_only_a_hosts_fixed_explanation_of_a_failed_lookup() {
    let explained = "Repositories are named workspace/repository.";
    let cases = [
        (
            explained,
            Some(json!({ "userFacingDetail": explained })),
            explained,
        ),
        ("<html>internal token=abc</html>", None, GENERIC_DETAIL),
    ];
    for (detail, cause, expected) in cases {
        let provider = Provider {
            lookup_failure: Some((detail, cause)),
        };
        let error = service_with(provider, Arc::new(Git::working()))
            .lookup_repository(&LookupInput {
                provider: "bitbucket".to_owned(),
                repository: "x".to_owned(),
                cwd: None,
            })
            .await
            .unwrap_err();
        assert_eq!(error.error.detail, expected);
    }
}

#[tokio::test]
async fn names_the_gitlab_project_that_was_not_found_without_its_credentials() {
    let missing: ProcessRun = Arc::new(|input| {
        Box::pin(async move {
            Err(json!({
                "_tag": "VcsProcessExitError",
                "operation": input.operation,
                "command": input.command,
                "cwd": input.cwd,
                "exitCode": 1,
                "detail": "VCS resource not found.",
                "failureKind": "not-found",
            }))
        })
    });
    for (repository, named) in [
        ("missing/project", "missing/project"),
        (
            "https://me:s3cret@gitlab.com/missing/project?private_token=s3cret#s3cret",
            "https://gitlab.com/missing/project",
        ),
    ] {
        let provider = git_lab::make(
            Arc::new(GitLabCli::layer(Arc::clone(&missing), HashMap::new())),
            Arc::new(ProbeHost::versions(|_| None)),
        );
        let service = service_with(provider, Arc::new(Git::working()));
        let lookup = LookupInput {
            provider: "gitlab".to_owned(),
            repository: repository.to_owned(),
            cwd: None,
        };
        let failure = service.lookup_repository(&lookup).await.unwrap_err();
        // The whole answer: nothing of what the user typed is anywhere else in it.
        assert_eq!(
            source_control_rpc::repository_failure(failure),
            Failure::Fail(json!({
                "_tag": "SourceControlRepositoryError",
                "provider": "gitlab",
                "operation": "lookupRepository",
                "detail": format!(
                    "Repository {named} was not found. Check the owner and name and try again."
                ),
                "cause": {
                    "name": "SourceControlProviderError",
                    "message": "Source control provider gitlab failed in getRepositoryCloneUrls: GitLab CLI command failed.",
                },
            }))
        );
    }
}

#[tokio::test]
async fn refuses_an_unknown_provider() {
    let error = service(Arc::new(Git::working()))
        .lookup_repository(&LookupInput {
            provider: "unknown".to_owned(),
            repository: "x".to_owned(),
            cwd: None,
        })
        .await
        .unwrap_err();
    assert_eq!(
        error.error.detail,
        "Choose a source control provider before continuing."
    );
}

#[tokio::test]
async fn clones_a_looked_up_repository_after_creating_parents() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().join("missing").join("nested");
    let destination = parent.join("t3code");
    let expected_cwd = text_of(&parent);
    let git = Arc::new(Git::new(move |command| {
        assert!(Path::new(&command.cwd).exists());
        assert_eq!(command.cwd, expected_cwd);
        Ok(())
    }));
    let result = service(Arc::clone(&git))
        .clone_repository(
            &CloneInput {
                provider: Some("github".to_owned()),
                repository: Some("octocat/t3code".to_owned()),
                destination_path: text_of(&destination),
                protocol: Some(SourceControlCloneProtocol::Https),
                ..CloneInput::default()
            },
            &CloneOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(
        result,
        CloneRepositoryResult {
            cwd: text_of(&destination),
            remote_url: URL.to_owned(),
            repository: Some(to_repository_info("github", clone_urls())),
        }
    );
    assert_eq!(
        git.calls(),
        [
            format!("clone --progress -- {URL} t3code"),
            format!("invalidateRefs {}", text_of(&destination)),
        ]
    );
}

fn run_git(cwd: &str, args: Vec<String>) -> BoxFuture<'static, Result<(), Value>> {
    let cwd = cwd.to_owned();
    Box::pin(async move {
        let run = GitRun {
            operation: "test.git",
            cwd: &cwd,
            args,
            env: Vec::new(),
            stdin: None,
            timeout: None,
            max_output: 1_000_000,
            append_truncation_marker: false,
            allow_non_zero_exit: false,
            fallback_error_detail: None,
        };
        match execute_git("git", &run).await {
            Ok(_) => Ok(()),
            Err(GitFailure::Error(error)) => Err(error),
            Err(GitFailure::HandBack) => Err(Value::Null),
        }
    })
}

#[tokio::test]
async fn clones_a_local_repository_named_like_an_option_as_a_working_tree() {
    for name in ["--bare", "source.git"] {
        let temp = tempfile::tempdir().unwrap();
        let source = text_of(&temp.path().join(name));
        run_git(
            &text_of(temp.path()),
            vec!["init".to_owned(), "--bare".to_owned(), source],
        )
        .await
        .unwrap();
        let destination = temp.path().join("checkout");
        let git = Arc::new(Git::deferred(|command| run_git(&command.cwd, command.args)));
        let result = service(git)
            .clone_repository(&remote(name, &destination), &CloneOptions::default())
            .await
            .unwrap();
        assert_eq!(result.cwd, text_of(&destination));
        assert!(destination.join(".git").exists(), "{name}");
    }
}

fn owned(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_owned()).collect()
}

/// The names `vcs.listRefs` answers for `cwd`.
async fn ref_names(cwd: &str) -> Vec<String> {
    let listed = crate::list_refs::answer("git", &json!({ "cwd": cwd }))
        .await
        .expect("ortresd lists it")
        .expect("sortable");
    listed["refs"]
        .as_array()
        .expect("refs")
        .iter()
        .map(|item| item["name"].as_str().expect("name").to_owned())
        .collect()
}

// SourceControlRepositoryService.test.ts:241
#[tokio::test]
async fn lists_the_cloned_branches_after_a_ref_list_was_read_during_the_clone() {
    for read_before_init in [true, false] {
        let temp = tempfile::tempdir().unwrap();
        let parent = text_of(temp.path());
        let source = text_of(&temp.path().join("source"));
        let destination = text_of(&temp.path().join("checkout"));
        run_git(
            &parent,
            owned(&["init", "--initial-branch=staging", &source]),
        )
        .await
        .unwrap();
        run_git(
            &source,
            owned(&[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--allow-empty",
                "-m",
                "init",
            ]),
        )
        .await
        .unwrap();

        // Stands in for git clone so the read lands at a chosen point inside it.
        let during = Arc::new(std::sync::Mutex::new(None));
        let seen = Arc::clone(&during);
        let (from, into) = (source.clone(), destination.clone());
        let git = Arc::new(Git::deferred(move |command| {
            if command.args.first().map(String::as_str) != Some("clone") {
                return run_git(&command.cwd, command.args);
            }
            let (from, into, seen) = (from.clone(), into.clone(), Arc::clone(&seen));
            Box::pin(async move {
                std::fs::create_dir(&into).unwrap();
                if read_before_init {
                    let names = ref_names(&into).await;
                    *seen.lock().unwrap() = Some(names);
                }
                let init = owned(&["init", "--initial-branch=staging", &into]);
                run_git(&command.cwd, init).await?;
                if !read_before_init {
                    let names = ref_names(&into).await;
                    *seen.lock().unwrap() = Some(names);
                }
                run_git(&into, owned(&["pull", &from, "staging"])).await
            })
        }));
        service(Arc::clone(&git))
            .clone_repository(
                &remote(&source, Path::new(&destination)),
                &CloneOptions::default(),
            )
            .await
            .unwrap();

        assert_eq!(*during.lock().unwrap(), Some(Vec::new()));
        assert_eq!(ref_names(&destination).await, ["staging"]);
        // What drops the ref list Node cached while the clone was running.
        assert_eq!(
            git.calls().last(),
            Some(&format!("invalidateRefs {destination}"))
        );
    }
}

#[tokio::test]
async fn reports_progress_from_stderr_and_keeps_the_error_text() {
    let temp = tempfile::tempdir().unwrap();
    let git = Arc::new(Git::new(|command| {
        for line in [
            "Cloning into 't3code'...",
            "remote: Enumerating objects: 10, done.",
            "Receiving objects:  40% (4/10), 1.00 MiB | 2.00 MiB/s",
            "Receiving objects: 100% (10/10), 2.50 MiB | 2.00 MiB/s, done.",
            "fatal: early EOF",
            "fatal: unable to access 'https://user:s3c@ret@github.com/octocat/t3code.git/': could not resolve host",
        ] {
            say(&command, line);
        }
        Err(git_error(None))
    }));
    let progress = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&progress);
    let options = CloneOptions {
        on_progress: Some(Arc::new(move |line| {
            seen.lock()
                .unwrap()
                .push((line.stage, line.percent, line.detail));
        })),
        ..CloneOptions::default()
    };
    let error = service(git)
        .clone_repository(&remote(SSH_URL, &temp.path().join("t3code")), &options)
        .await
        .unwrap_err();
    // The SSH URL has an HTTPS form, but git gave no reason to use it.
    assert_eq!(
        error.error.detail,
        "fatal: early EOF fatal: unable to access 'https://github.com/octocat/t3code.git/': could not resolve host"
    );
    let line = |stage: &str, percent: Option<f64>, detail: Option<&str>| {
        (stage.to_owned(), percent, detail.map(str::to_owned))
    };
    assert_eq!(
        *progress.lock().unwrap(),
        [
            line("counting", None, None),
            line("receiving", Some(40.0), Some("1.00 MiB | 2.00 MiB/s")),
            line("receiving", Some(100.0), Some("2.50 MiB | 2.00 MiB/s")),
        ]
    );
}

#[tokio::test]
async fn reports_an_lfs_download_only_while_its_partial_files_change() {
    let temp = tempfile::tempdir().unwrap();
    let destination = temp.path().join("t3code");
    let incomplete = destination.join(".git").join("lfs").join("incomplete");
    let staged = temp.path().join("staged");
    let downloading = Arc::new(Notify::new());
    let git = {
        let downloading = Arc::clone(&downloading);
        Arc::new(Git::deferred(move |command| {
            let (incomplete, staged) = (incomplete.clone(), staged.clone());
            let downloading = Arc::clone(&downloading);
            Box::pin(async move {
                // A part appears whole, so no poll sees it half written.
                let add = |name: &str, size: usize| {
                    std::fs::write(&staged, vec![0; size]).unwrap();
                    std::fs::rename(&staged, incomplete.join(name)).unwrap();
                };
                say(&command, "Updating files: 100% (3/3), done.");
                std::fs::create_dir_all(&incomplete).unwrap();
                add("a.part", 1536 * 1024);
                downloading.notified().await;
                std::fs::remove_file(incomplete.join("a.part")).unwrap();
                say(
                    &command,
                    "Filtering content:  50% (1/2), 1.50 MiB | 1.00 MiB/s",
                );
                add("b.part", 512 * 1024);
                downloading.notified().await;
                std::fs::remove_file(incomplete.join("b.part")).unwrap();
                Ok(())
            })
        }))
    };
    let progress = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&progress);
    let options = CloneOptions {
        on_progress: Some(Arc::new(move |line| {
            let detail = line.detail.unwrap_or_default();
            if detail.starts_with("Downloading") {
                downloading.notify_one();
            }
            seen.lock().unwrap().push((line.percent, detail));
        })),
        timeout: None,
    };
    service(git)
        .clone_repository(&remote(URL, &destination), &options)
        .await
        .unwrap();
    assert_eq!(
        *progress.lock().unwrap(),
        [
            (Some(100.0), String::new()),
            (
                None,
                "Downloading Git LFS objects: 1.5 MiB in progress".to_owned()
            ),
            (Some(50.0), "1.50 MiB | 1.00 MiB/s".to_owned()),
            (
                Some(50.0),
                "Downloading Git LFS objects: 0.5 MiB in progress".to_owned()
            ),
        ]
    );
}

#[tokio::test]
async fn says_a_clone_that_ran_out_of_time_timed_out() {
    let temp = tempfile::tempdir().unwrap();
    let git = Arc::new(Git::deferred(|command| {
        say(
            &command,
            "remote: Total 4 (delta 0), reused 0 (delta 0), pack-reused 0",
        );
        assert!(!command.default_timeout);
        Box::pin(std::future::pending())
    }));
    let options = CloneOptions {
        on_progress: None,
        timeout: Some(Duration::from_millis(20)),
    };
    let error = service(git)
        .clone_repository(&remote(URL, &temp.path().join("t3code")), &options)
        .await
        .unwrap_err();
    assert_eq!(error.error.detail, "The clone timed out after 20ms.");
    assert_eq!(CloneOptions::default().timeout, Some(CLONE_TIMEOUT));
    assert_eq!(format_duration(CLONE_TIMEOUT), "2m");
}

fn rejecting_ssh(https_fails: bool, reason: &'static str) -> Arc<Git> {
    Arc::new(Git::new(move |command| {
        let url = command.args[command.args.len() - 2].clone();
        if url.starts_with("https://") && !https_fails {
            return Ok(());
        }
        say(
            &command,
            if url.starts_with("https://") {
                "fatal: could not read Username for 'https://github.com': terminal prompts disabled"
            } else {
                "git@github.com: Permission denied (publickey)."
            },
        );
        Err(git_error(Some(reason)))
    }))
}

/// The URLs git was asked to clone.
fn cloned(git: &Git) -> Vec<String> {
    git.calls()
        .iter()
        .filter_map(|call| {
            let rest = call.strip_prefix("clone --progress -- ")?;
            Some(rest.strip_suffix(" t3code")?.to_owned())
        })
        .collect()
}

async fn clone_into_temp(
    git: Arc<Git>,
    url: &str,
    protocol: Option<SourceControlCloneProtocol>,
) -> Result<CloneRepositoryResult, RepositoryFailure> {
    let temp = tempfile::tempdir().unwrap();
    let mut input = remote(url, &temp.path().join("t3code"));
    input.protocol = protocol;
    service(git)
        .clone_repository(&input, &CloneOptions::default())
        .await
}

#[tokio::test]
async fn retries_over_https_when_the_ssh_login_is_refused() {
    let azure = "https://dev.azure.com/Fabrikam/Project1/_git/fab_repo";
    for (url, https) in [
        (SSH_URL, PLAIN_HTTPS),
        ("git@ssh.dev.azure.com:v3/Fabrikam/Project1/fab_repo", azure),
        (
            "ssh://user:pa@rt@ssh.dev.azure.com/v3/Fabrikam/Project1/fab_repo",
            azure,
        ),
        (
            "ssh://us%40er:pa%40ss@ssh.dev.azure.com/v3/Fabrikam/Project1/fab_repo",
            azure,
        ),
    ] {
        let git = rejecting_ssh(false, "authentication_failed");
        let result = clone_into_temp(Arc::clone(&git), url, None).await.unwrap();
        assert_eq!(cloned(&git), [url, https]);
        assert_eq!(result.remote_url, https);
    }
}

#[tokio::test]
async fn reports_both_failures_when_the_https_retry_fails_too() {
    let git = rejecting_ssh(true, "authentication_failed");
    let error = clone_into_temp(Arc::clone(&git), SSH_URL, None)
        .await
        .unwrap_err();
    assert_eq!(cloned(&git).len(), 2);
    assert_eq!(
        error.error.detail,
        "git@github.com: Permission denied (publickey). Cloning over HTTPS instead also failed: fatal: could not read Username for 'https://github.com': terminal prompts disabled"
    );
}

#[tokio::test]
async fn keeps_ssh_when_asked_or_when_git_failed_otherwise() {
    for (protocol, reason) in [
        (
            Some(SourceControlCloneProtocol::Ssh),
            "authentication_failed",
        ),
        (None, "remote_unreachable"),
    ] {
        let git = rejecting_ssh(false, reason);
        clone_into_temp(Arc::clone(&git), SSH_URL, protocol)
            .await
            .unwrap_err();
        assert_eq!(cloned(&git), [SSH_URL]);
    }
}

#[tokio::test]
async fn keeps_a_query_token_out_of_a_failed_clones_text() {
    for (token, unquoted) in [
        ("s3cret", false),
        ("s3'cret", false),
        ("s3\"cret", false),
        ("abc@secret", false),
        ("s3'cret", true),
        ("s3\"cret", true),
        ("path-token", true),
    ] {
        let base = match token {
            "abc@secret" => "https://github.com",
            "path-token" => "https://github.com/octocat/t3code's.git",
            _ => PLAIN_HTTPS,
        };
        let git = Arc::new(Git::new(move |command| {
            let url = &command.args[command.args.len() - 2];
            // Git treats @ in a pathless URL's query as userinfo, losing the query delimiter.
            let shown = if url == "https://github.com?access_token=abc@secret" {
                "https://secret"
            } else {
                url
            };
            say(
                &command,
                &if unquoted {
                    format!("fatal: {shown}/info/refs not valid: is this a git repository?")
                } else {
                    format!(
                        "fatal: unable to access '{shown}/': Could not resolve host: github.com"
                    )
                },
            );
            Err(git_error(None))
        }));
        let url = format!("{base}?access_token={token}");
        let error = clone_into_temp(git, &url, None).await.unwrap_err();
        let expected = if unquoted {
            format!("fatal: {base} not valid: is this a git repository?")
        } else {
            let slash = if token == "abc@secret" { "/" } else { "" };
            format!("fatal: unable to access '{base}{slash}': Could not resolve host: github.com")
        };
        assert_eq!(error.error.detail, expected, "{token} {unquoted}");
    }
}

/// The expected texts are what `redactUrlCredentials` returns.
#[test]
fn hides_logins_right_after_a_letter_that_is_not_ascii() {
    for (text, shown) in [
        (
            "remote: 仓库https://octocat:s3cret@host/a.git",
            "remote: 仓库https://host/a.git",
        ),
        (
            "remote: dépôtéhttps://host/a.git?token=s3cret",
            "remote: dépôtéhttps://host/a.git",
        ),
        (
            "fatal: 'https://octocat:s3cret@host/a.git' not found",
            "fatal: 'https://host/a.git' not found",
        ),
    ] {
        assert_eq!(redact_url_credentials(text), shown);
    }
}

#[tokio::test]
async fn strips_credentials_from_the_remote_url_it_reports() {
    let temp = tempfile::tempdir().unwrap();
    let git = Arc::new(Git::working());
    let service = service(Arc::clone(&git));
    for (url, name) in [
        ("https://user:s3cret@github.com/octocat/t3code.git", "a"),
        (
            "https://github.com/octocat/t3code.git?access_token=s3cret",
            "b",
        ),
        ("https://user:pa@rt@github.com/octocat/t3code.git", "c"),
    ] {
        let prepared = service
            .prepare_clone(&remote(url, &temp.path().join(name)))
            .await
            .unwrap();
        assert_eq!(prepared.remote_url, PLAIN_HTTPS);
        assert_eq!(prepared.clone_url, url);
    }
    assert_eq!(git.calls(), Vec::<String>::new());
}

#[tokio::test]
async fn discards_only_a_directory_git_wrote_to() {
    let temp = tempfile::tempdir().unwrap();
    let partial = temp.path().join("partial");
    std::fs::create_dir_all(partial.join(".git")).unwrap();
    std::fs::write(partial.join("README.md"), "half").unwrap();
    let foreign = temp.path().join("foreign");
    std::fs::create_dir(&foreign).unwrap();
    std::fs::write(foreign.join("notes.txt"), "mine").unwrap();
    let replaced = temp.path().join("replaced");
    std::fs::write(&replaced, "not a directory").unwrap();

    let service = service(Arc::new(Git::working()));
    service.discard_clone(&text_of(&partial)).await.unwrap();
    let error = service.discard_clone(&text_of(&foreign)).await.unwrap_err();
    assert!(error.error.detail.contains("not from the clone"));
    let error = service
        .discard_clone(&text_of(&replaced))
        .await
        .unwrap_err();
    assert!(error.error.detail.contains("could not be inspected"));
    service
        .discard_clone(&text_of(&temp.path().join("missing")))
        .await
        .unwrap();

    assert_eq!(std::fs::read_dir(&partial).unwrap().count(), 0);
    assert!(foreign.join("notes.txt").exists());
    assert_eq!(
        std::fs::read_to_string(&replaced).unwrap(),
        "not a directory"
    );
}

#[tokio::test]
async fn does_not_treat_a_failed_destination_probe_as_a_missing_path() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("file");
    std::fs::write(&file, "x").unwrap();
    let git = Arc::new(Git::working());
    let error = service(Arc::clone(&git))
        .clone_repository(
            &remote(SSH_URL, &file.join("sub").join("t3code")),
            &CloneOptions::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.error.provider, "unknown");
    assert_eq!(error.error.operation, "cloneRepository");
    assert!(error.cause.is_some());
    assert_eq!(git.calls(), Vec::<String>::new());
}

fn publish(protocol: Option<SourceControlCloneProtocol>) -> PublishInput {
    PublishInput {
        cwd: "/workspace".to_owned(),
        provider: "github".to_owned(),
        repository: "octocat/t3code".to_owned(),
        visibility: "private".to_owned(),
        remote_name: None,
        protocol,
    }
}

fn failing_push(reasons: &[Option<&'static str>]) -> Git {
    let git = Git::working();
    git.push_failures.lock().unwrap().extend(reasons);
    git
}

#[tokio::test]
async fn publishes_to_the_remote_name_returned_by_ensure_remote() {
    let git = Arc::new(Git {
        remote_name: "origin-1",
        ..Git::working()
    });
    let result = service(Arc::clone(&git))
        .publish_repository(&publish(Some(SourceControlCloneProtocol::Ssh)))
        .await
        .unwrap();
    assert_eq!(result.remote_name, "origin-1");
    assert_eq!(
        git.calls(),
        ["rev-parse --verify HEAD", "push /workspace origin-1"]
    );
}

#[tokio::test]
async fn explains_a_rejected_ssh_push_after_creating_the_repository() {
    let git = Arc::new(failing_push(&[Some("authentication_failed")]));
    let error = service(git)
        .publish_repository(&publish(Some(SourceControlCloneProtocol::Ssh)))
        .await
        .unwrap_err();
    assert_eq!(error.error.operation, "publishRepository");
    assert_eq!(
        error.error.detail,
        "Created octocat/t3code and added it as remote \"origin\", but the push failed because SSH authentication was rejected. Add an SSH key to your account, or switch the remote to HTTPS with \"git remote set-url origin https://github.com/octocat/t3code\", then push again."
    );
    assert_eq!(error.cause.unwrap()["_tag"], "GitCommandError");
}

// An auto-selected SSH remote kept failing every later fetch after a refused push.
#[tokio::test]
async fn switches_an_auto_selected_remote_to_https_when_ssh_is_refused() {
    let git = Arc::new(failing_push(&[Some("authentication_failed")]));
    let result = service(Arc::clone(&git))
        .publish_repository(&publish(None))
        .await
        .unwrap();
    assert_eq!(result.status, "pushed");
    assert_eq!(result.remote_url, URL);
    assert_eq!(
        git.calls(),
        [
            "rev-parse --verify HEAD".to_owned(),
            "push /workspace origin".to_owned(),
            format!("remote set-url origin {URL}"),
            "push /workspace origin".to_owned(),
        ]
    );
}

#[tokio::test]
async fn says_the_repository_exists_when_an_unclassified_push_fails() {
    let git = Arc::new(failing_push(&[None]));
    let error = service(git)
        .publish_repository(&publish(Some(SourceControlCloneProtocol::Https)))
        .await
        .unwrap_err();
    assert_eq!(
        error.error.detail,
        "Created octocat/t3code and added it as remote \"origin\", but the push failed. Fix the problem, then push again."
    );
}

#[tokio::test]
async fn adds_only_the_remote_when_there_are_no_commits() {
    let git = Arc::new(Git::new(|_| Err(git_error(None))));
    let result = service(Arc::clone(&git))
        .publish_repository(&publish(Some(SourceControlCloneProtocol::Ssh)))
        .await
        .unwrap();
    assert_eq!(
        result,
        super::remote_url::PublishResult {
            repository: to_repository_info("github", clone_urls()),
            remote_name: "origin".to_owned(),
            remote_url: SSH_URL.to_owned(),
            branch: "main".to_owned(),
            status: "remote_added",
        }
    );
    assert_eq!(git.calls(), ["rev-parse --verify HEAD"]);
}
