//! The `preparePullRequestThread` cases of `apps/server/src/git/GitManager.test.ts`, over real
//! repositories.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pretty_assertions::assert_eq;
use tokio::sync::Notify;

use super::*;
use crate::forge::source_control_core::server_discovery::is_vcs_process_spawn_error::HostServices;
use crate::forge::source_control_core::server_discovery::{
    SourceControlApiDiscoverySpec, SourceControlProviderDiscoverySpec,
};
use crate::forge::source_control_definitions::registry::built_in_source_control_definitions;
use crate::project::project_service::test_fixture::{git, temp_directory};
use crate::server_source_control_provider::{
    CreateChangeRequestInput, CreateRepositoryInput, GetDefaultBranchInput,
    ListChangeRequestsInput, SourceControlProvider, SourceControlRepositoryCloneUrls,
};
use crate::source_control::source_control_provider_registry::{
    SourceControlProviderRegistration, SourceControlProviderRegistryServices,
};
use crate::source_control::test_host::ProbeHost;

type Answer<T> = BoxFuture<'static, Result<T, SourceControlProviderError>>;

#[derive(Clone, Default)]
struct Scenario {
    kind: &'static str,
    pull_request: ChangeRequest,
    clone_urls: HashMap<String, String>,
    sync_checkout_with_pull_head: bool,
    /// Holds the host's checkout: it says it was reached and waits to be released.
    gate: Option<(Arc<Notify>, Arc<Notify>)>,
}

type Calls = Arc<Mutex<Vec<String>>>;

/// `createFakeSourceControlProvider`, as far as these cases use it.
struct Fake {
    scenario: Scenario,
    calls: Calls,
}

fn run_git(cwd: &str, args: &[&str]) -> (bool, String) {
    let output = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .output()
        .unwrap();
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
    )
}

impl Fake {
    fn failed(&self, operation: &str, cwd: &str, detail: String) -> SourceControlProviderError {
        SourceControlProviderError {
            provider: self.scenario.kind.to_owned(),
            operation: operation.to_owned(),
            cwd: cwd.to_owned(),
            command: None,
            repository: None,
            reference: None,
            detail,
            cause: None,
        }
    }

    /// The host's checkout, from the pull ref or the branch that is there.
    fn checkout(scenario: &Scenario, cwd: &str, force: bool) -> bool {
        let head = scenario.pull_request.head_ref_name.as_str();
        let existing = run_git(
            cwd,
            &[
                "show-ref",
                "--verify",
                "--quiet",
                &format!("refs/heads/{head}"),
            ],
        )
        .0;
        if scenario.sync_checkout_with_pull_head {
            let pull_ref = format!("refs/pull/{}/head", scenario.pull_request.number);
            if !run_git(cwd, &["fetch", "origin", &pull_ref]).0 {
                return false;
            }
            if !existing {
                return run_git(cwd, &["checkout", "-b", head, "FETCH_HEAD"]).0;
            }
            let moved: &[&str] = if force {
                &["reset", "--hard", "FETCH_HEAD"]
            } else {
                &["merge", "--ff-only", "FETCH_HEAD"]
            };
            return run_git(cwd, &["checkout", head]).0 && run_git(cwd, moved).0;
        }
        if existing {
            run_git(cwd, &["checkout", head]).0
        } else {
            run_git(cwd, &["checkout", "-b", head]).0
        }
    }
}

impl SourceControlProvider for Fake {
    fn kind(&self) -> &str {
        self.scenario.kind
    }

    fn list_change_requests(&self, _: ListChangeRequestsInput) -> Answer<Vec<ChangeRequest>> {
        Box::pin(std::future::pending())
    }

    fn get_change_request(&self, input: GetChangeRequestInput) -> Answer<ChangeRequest> {
        let mut calls = self.calls.lock().unwrap();
        calls.push(format!("getChangeRequest {}", input.reference));
        let found = self.scenario.pull_request.clone();
        Box::pin(std::future::ready(Ok(found)))
    }

    fn create_change_request(&self, _: CreateChangeRequestInput) -> Answer<()> {
        Box::pin(std::future::pending())
    }

    fn get_repository_clone_urls(
        &self,
        input: GetRepositoryCloneUrlsInput,
    ) -> Answer<SourceControlRepositoryCloneUrls> {
        let on_host = input.host.as_ref().map_or_else(
            || input.repository.clone(),
            |host| format!("{host}/{}", input.repository),
        );
        let url = self.scenario.clone_urls.get(&on_host).or_else(|| {
            (input.host.as_deref() == Some("github.com"))
                .then(|| self.scenario.clone_urls.get(&input.repository))
                .flatten()
        });
        let answer = match url {
            Some(url) => Ok(SourceControlRepositoryCloneUrls {
                name_with_owner: input.repository.clone(),
                url: url.clone(),
                ssh_url: url.clone(),
            }),
            None => Err(self.failed(
                "getRepositoryCloneUrls",
                &input.cwd,
                format!("Unexpected repository lookup: {}", input.repository),
            )),
        };
        Box::pin(std::future::ready(answer))
    }

    fn create_repository(
        &self,
        _: CreateRepositoryInput,
    ) -> Answer<SourceControlRepositoryCloneUrls> {
        Box::pin(std::future::pending())
    }

    fn get_default_branch(&self, _: GetDefaultBranchInput) -> Answer<Option<String>> {
        Box::pin(std::future::pending())
    }

    fn checkout_change_request(&self, input: CheckoutChangeRequestInput) -> Answer<()> {
        let force = input.force.unwrap_or(false);
        let mut calls = self.calls.lock().unwrap();
        calls.push(format!("checkoutChangeRequest {} {force}", input.reference));
        let answer = if Self::checkout(&self.scenario, &input.cwd, force) {
            Ok(())
        } else {
            Err(self.failed(
                "checkoutChangeRequest",
                &input.cwd,
                "Host checkout failed.".to_owned(),
            ))
        };
        let gate = self.scenario.gate.clone();
        Box::pin(async move {
            if let Some((reached, release)) = gate {
                reached.notify_one();
                release.notified().await;
            }
            answer
        })
    }
}

/// Says when it is dropped, and is gone once `lost`.
struct Held {
    released: Option<Arc<Notify>>,
    lost: Arc<AtomicBool>,
}

impl Lease for Held {
    fn check(&self) -> LeaseCheck {
        let lost = Arc::clone(&self.lost);
        Arc::new(move || Box::pin(std::future::ready(!lost.load(Ordering::SeqCst))))
    }

    fn release(self: Box<Self>) -> BoxFuture<'static, ()> {
        Box::pin(async move { drop(self) })
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        if let Some(released) = &self.released {
            released.notify_one();
        }
    }
}

/// The settings and the parts Node still owns.
#[derive(Default)]
struct Inputs {
    worktrees: String,
    setup_fails: bool,
    setups: Calls,
    told: Calls,
    busy: bool,
    released: Arc<Notify>,
    lost: Arc<AtomicBool>,
}

impl Inputs {
    fn lease<'a>(&self) -> BoxFuture<'a, Result<Box<dyn Lease>, Failure>> {
        let lease: Box<dyn Lease> = Box::new(Held {
            released: Some(Arc::clone(&self.released)),
            lost: Arc::clone(&self.lost),
        });
        Box::pin(std::future::ready(Ok(lease)))
    }
}

impl PreparePullRequestInputs for Inputs {
    fn assert_checkout_idle<'a>(
        &'a self,
        operation: &'a str,
        _: &'a str,
    ) -> BoxFuture<'a, Result<(), Failure>> {
        Box::pin(async move {
            if self.busy {
                return Err(Failure::Fail(json!({ "operation": operation })));
            }
            Ok(())
        })
    }

    fn with_checkout_lease<'a>(
        &'a self,
        _: &'a str,
    ) -> BoxFuture<'a, Result<Box<dyn Lease>, Failure>> {
        self.lease()
    }

    fn with_ref_writes<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Box<dyn Lease>, Failure>> {
        self.lease()
    }

    fn refresh_status_upstream<'a>(&'a self, _: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(std::future::ready(()))
    }

    fn worktree_creation_options<'a>(
        &'a self,
        _: &'a str,
        _: Option<&'a str>,
    ) -> BoxFuture<'a, Result<PullRequestWorktreePlan, Failure>> {
        Box::pin(std::future::ready(Ok(PullRequestWorktreePlan {
            worktrees_directory: String::new(),
            default_worktrees_dir: self.worktrees.clone(),
            home: self.worktrees.clone(),
            submodules: None,
            fast_checkout: false,
        })))
    }

    fn run_for_thread<'a>(
        &'a self,
        thread_id: &'a str,
        _: &'a str,
        worktree_path: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        let mut setups = self.setups.lock().unwrap();
        setups.push(format!("{thread_id} {worktree_path}"));
        let ran = match self.setup_fails {
            true => Err("terminal start failed".to_owned()),
            false => Ok(()),
        };
        Box::pin(std::future::ready(ran))
    }

    fn invalidate_status(&self, _: &str) {
        self.told.lock().unwrap().push("invalidate".to_owned());
    }

    fn refresh_git_status<'a>(&'a self, _: &'a str) -> BoxFuture<'a, ()> {
        self.told.lock().unwrap().push("refresh".to_owned());
        Box::pin(std::future::ready(()))
    }
}

/// A repository with a commit on `main`, and the folders that live as long as the test.
struct Repo {
    dir: String,
    folders: Vec<tempfile::TempDir>,
    worktrees: String,
}

impl Repo {
    fn new() -> Self {
        let mut folders = Vec::new();
        let (folder, dir) = temp_directory("t3code-git-manager-");
        folders.push(folder);
        init(&dir);
        let (folder, worktrees) = temp_directory("t3code-git-worktrees-");
        folders.push(folder);
        Self {
            dir,
            folders,
            worktrees,
        }
    }

    fn temp(&mut self, prefix: &str) -> String {
        let (folder, path) = temp_directory(prefix);
        self.folders.push(folder);
        path
    }

    fn bare(&mut self) -> String {
        let path = self.temp("t3code-git-remote-");
        git(&path, &["init", "--bare", "--initial-branch=main"]);
        path
    }

    /// `origin`, a bare repository with `main` pushed.
    fn with_origin(&mut self) -> String {
        let remote = self.bare();
        self.git(&["remote", "add", "origin", &remote]);
        self.git(&["push", "-u", "origin", "main"]);
        remote
    }

    fn git(&self, args: &[&str]) -> String {
        git(&self.dir, args)
    }

    fn commit(&self, file: &str, text: &str, message: &str) -> String {
        commit_in(&self.dir, file, text, message)
    }

    /// A worktree beside the test's other folders.
    fn sibling(&mut self, name: &str) -> String {
        let parent = self.temp("t3code-git-sibling-");
        Path::new(&parent).join(name).to_string_lossy().into_owned()
    }
}

fn init(dir: &str) {
    git(dir, &["init", "--initial-branch=main", "--template="]);
    git(dir, &["config", "user.email", "test@example.com"]);
    git(dir, &["config", "user.name", "Test User"]);
    git(dir, &["config", "core.autocrlf", "false"]);
    commit_in(dir, "README.md", "hello\n", "Initial commit");
}

fn commit_in(dir: &str, file: &str, text: &str, message: &str) -> String {
    std::fs::write(Path::new(dir).join(file), text).unwrap();
    git(dir, &["add", file]);
    git(dir, &["commit", "-m", message]);
    git(dir, &["rev-parse", "HEAD"])
}

fn read(dir: &str, file: &str) -> String {
    std::fs::read_to_string(Path::new(dir).join(file))
        .unwrap()
        .replace("\r\n", "\n")
}

fn real(path: &str) -> PathBuf {
    std::fs::canonicalize(path).unwrap()
}

fn pull_request(number: u64, head: &str) -> ChangeRequest {
    ChangeRequest {
        provider: "github".to_owned(),
        number,
        title: "Pull request".to_owned(),
        url: format!("https://github.com/pingdotgg/codething-mvp/pull/{number}"),
        base_ref_name: "main".to_owned(),
        head_ref_name: head.to_owned(),
        state: "open".to_owned(),
        ..Default::default()
    }
}

fn scenario(pull_request: ChangeRequest) -> Scenario {
    Scenario {
        kind: "github",
        pull_request,
        ..Default::default()
    }
}

fn from_fork(mut pull_request: ChangeRequest, repository: &str) -> ChangeRequest {
    pull_request.is_cross_repository = Some(true);
    of_repository(&mut pull_request, repository);
    pull_request
}

fn of_repository(pull_request: &mut ChangeRequest, repository: &str) {
    let owner = repository.split('/').next().unwrap().to_owned();
    pull_request.head_repository_name_with_owner = Some(Some(repository.to_owned()));
    pull_request.head_repository_owner_login = Some(Some(owner));
}

/// The method over a fake host.
struct Manager {
    services: PreparePullRequestServices,
    calls: Calls,
    setups: Calls,
    told: Calls,
}

impl Manager {
    fn new(repo: &Repo, scenario: Scenario) -> Self {
        Self::with(repo, scenario, Inputs::default(), "git".to_owned())
    }

    fn with(repo: &Repo, scenario: Scenario, mut inputs: Inputs, executable: String) -> Self {
        inputs.worktrees.clone_from(&repo.worktrees);
        let (setups, told) = (Arc::clone(&inputs.setups), Arc::clone(&inputs.told));
        let calls = Calls::default();
        let kind = scenario.kind;
        let definitions = Arc::new(built_in_source_control_definitions().unwrap());
        // The host is told by the remote; the repositories themselves are local folders.
        let remote = match kind {
            "gitlab" => "https://gitlab.com/pingdotgg/codething-mvp.git",
            _ => "https://github.com/pingdotgg/codething-mvp.git",
        };
        let mut host = ProbeHost::versions(|_| None);
        host.remotes = json!({ "remotes": [{ "name": "origin", "url": remote }] });
        let registration = SourceControlProviderRegistration {
            kind: kind.to_owned(),
            provider: Arc::new(Fake {
                scenario,
                calls: Arc::clone(&calls),
            }),
            discovery: SourceControlProviderDiscoverySpec::Api(SourceControlApiDiscoverySpec {
                kind: kind.to_owned(),
                label: kind.to_owned(),
                install_hint: "unused".to_owned(),
                probe_auth: Arc::new(|| Box::pin(std::future::pending())),
            }),
        };
        let start = Instant::now();
        let providers = SourceControlProviderRegistry::with_providers(
            SourceControlProviderRegistryServices {
                cwd: "/server".to_owned(),
                host: Arc::new(host),
                definitions: Arc::clone(&definitions),
                host_services: Arc::new(|| HostServices {
                    platform: "linux".to_owned(),
                    architecture: "x64".to_owned(),
                    environment: HashMap::new(),
                    resolve_executable: Arc::new(|_, _, _| None),
                }),
                clock: Arc::new(move || start + Duration::ZERO),
            },
            vec![registration],
        );
        let services = PreparePullRequestServices {
            vcs: Arc::new(crate::vcs_driver_registry::layer()),
            providers: Arc::new(providers),
            git: Arc::new(HostGit::new(executable, Arc::clone(&definitions))),
            definitions,
            inputs: Arc::new(inputs),
        };
        Self {
            services,
            calls,
            setups,
            told,
        }
    }

    async fn run(&self, repo: &Repo, number: u64, mode: &str) -> Result<Value, Failure> {
        self.run_thread(repo, number, mode, None).await
    }

    async fn run_thread(
        &self,
        repo: &Repo,
        number: u64,
        mode: &str,
        thread_id: Option<&str>,
    ) -> Result<Value, Failure> {
        let mut payload = json!({
            "cwd": repo.dir,
            "reference": number.to_string(),
            "mode": mode,
        });
        if let Some(thread_id) = thread_id {
            payload["threadId"] = json!(thread_id);
        }
        let input = PreparePullRequestThreadInput::read(&payload).unwrap();
        prepare_pull_request_thread(&self.services, input).await
    }
}

fn failure_of(result: Result<Value, Failure>) -> Value {
    match result {
        Err(Failure::Fail(error)) => error,
        other => panic!("expected a failure, got {other:?}"),
    }
}

fn path_of(result: &Value) -> String {
    result["worktreePath"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn checks_out_pull_requests_with_an_enterprise_host_using_that_host() {
    for (mode, cross) in [
        ("local", false),
        ("local", true),
        ("worktree", false),
        ("worktree", true),
    ] {
        let mut repo = Repo::new();
        let enterprise = repo.bare();
        let default_host = repo.bare();
        let host = "github.enterprise.test";
        let repository = if cross { "fork/repo" } else { "owner/base" };
        let clone_url = format!("https://{host}/{repository}.git");
        repo.git(&["remote", "add", "origin", &default_host]);
        repo.git(&["push", "origin", "main", "main:feature/host"]);
        repo.git(&["push", &enterprise, "main"]);
        repo.git(&["checkout", "-b", "feature/host"]);
        let head = repo.commit("host.txt", "enterprise head\n", "Enterprise head");
        repo.git(&["push", &enterprise, "feature/host"]);
        repo.git(&["checkout", "main"]);
        if mode == "worktree" {
            repo.git(&["branch", "-D", "feature/host"]);
        }
        let visible = "https://github.com/owner/base.git";
        repo.git(&["config", "remote.origin.url", visible]);
        repo.git(&["config", &format!("url.{default_host}.insteadOf"), visible]);
        repo.git(&["config", &format!("url.{enterprise}.insteadOf"), &clone_url]);
        let default_clone = format!("https://github.com/{repository}.git");
        repo.git(&[
            "config",
            "--add",
            &format!("url.{default_host}.insteadOf"),
            &default_clone,
        ]);
        let mut pull = pull_request(42, "feature/host");
        pull.url = format!("https://{host}/owner/base/pull/42");
        pull.is_cross_repository = Some(cross);
        of_repository(&mut pull, repository);
        if !cross {
            pull.head_repository_owner_login = Some(Some("owner".to_owned()));
        }
        let mut told = scenario(pull);
        told.clone_urls = HashMap::from([
            (repository.to_owned(), default_clone),
            (format!("{host}/{repository}"), clone_url.clone()),
        ]);
        let result = Manager::new(&repo, told)
            .run(&repo, 42, mode)
            .await
            .unwrap();
        let checkout = result["worktreePath"]
            .as_str()
            .unwrap_or(&repo.dir)
            .to_owned();
        let branch = result["branch"].as_str().unwrap();
        let remote = git(&checkout, &["config", &format!("branch.{branch}.remote")]);
        let url = git(&checkout, &["config", &format!("remote.{remote}.url")]);
        assert_eq!(
            (url, git(&checkout, &["rev-parse", "HEAD"])),
            (clone_url, head),
            "{mode} {cross}"
        );
        assert_eq!(read(&checkout, "host.txt"), "enterprise head\n");
    }
}

#[tokio::test]
async fn checks_out_pull_requests_with_hostless_urls_using_the_default_host() {
    for (mode, url) in [
        ("local", "malformed pull request URL"),
        ("worktree", "malformed pull request URL"),
        ("local", "file:///owner/base/pull/42"),
        ("worktree", "file:///owner/base/pull/42"),
    ] {
        let mut repo = Repo::new();
        let origin = repo.bare();
        let fork = repo.bare();
        let clone_url = "https://github.com/fork/repo.git";
        repo.git(&["remote", "add", "origin", &origin]);
        repo.git(&["push", "origin", "main"]);
        repo.git(&["checkout", "-b", "feature/malformed-url"]);
        let head = repo.commit("fork.txt", "fork head\n", "Fork head");
        repo.git(&["push", &fork, "feature/malformed-url"]);
        repo.git(&["checkout", "main"]);
        if mode == "worktree" {
            repo.git(&["branch", "-D", "feature/malformed-url"]);
        }
        repo.git(&["config", &format!("url.{fork}.insteadOf"), clone_url]);
        let mut pull = from_fork(pull_request(42, "feature/malformed-url"), "fork/repo");
        pull.url = url.to_owned();
        let mut told = scenario(pull);
        told.clone_urls = HashMap::from([("fork/repo".to_owned(), clone_url.to_owned())]);
        let result = Manager::new(&repo, told)
            .run(&repo, 42, mode)
            .await
            .unwrap();
        let checkout = result["worktreePath"]
            .as_str()
            .unwrap_or(&repo.dir)
            .to_owned();
        let branch = result["branch"].as_str().unwrap();
        let remote = git(&checkout, &["config", &format!("branch.{branch}.remote")]);
        let upstream = git(&checkout, &["config", &format!("remote.{remote}.url")]);
        assert_eq!(
            (upstream.as_str(), git(&checkout, &["rev-parse", "HEAD"])),
            (clone_url, head),
            "{mode} {url}"
        );
        assert_eq!(read(&checkout, "fork.txt"), "fork head\n");
    }
}

struct LocalPullRequest {
    repo: Repo,
    manager: Manager,
    first_commit: String,
    pull_head: String,
}

fn local_pull_request(
    reported_head: fn(&str) -> Option<String>,
    sync_checkout_with_pull_head: bool,
) -> LocalPullRequest {
    let mut repo = Repo::new();
    repo.with_origin();
    repo.git(&["checkout", "-b", "feature/pr-safe"]);
    let first_commit = repo.commit("pr.txt", "first\n", "PR first");
    let pull_head = repo.commit("pr.txt", "second\n", "PR second");
    repo.git(&["push", "origin", "HEAD:refs/pull/91/head"]);
    repo.git(&["reset", "--hard", &first_commit]);
    let mut pull = pull_request(91, "feature/pr-safe");
    pull.head_sha = reported_head(&pull_head);
    let mut told = scenario(pull);
    told.sync_checkout_with_pull_head = sync_checkout_with_pull_head;
    let manager = Manager::new(&repo, told);
    LocalPullRequest {
        repo,
        manager,
        first_commit,
        pull_head,
    }
}

#[tokio::test]
async fn local_pr_checkout_refuses_and_preserves_tracked_edits() {
    for staged in [false, true] {
        let set = local_pull_request(|head| Some(head.to_owned()), true);
        let repo = &set.repo;
        std::fs::write(Path::new(&repo.dir).join("README.md"), "my unsaved edit\n").unwrap();
        if staged {
            repo.git(&["add", "README.md"]);
        }
        let status = repo.git(&["status", "--porcelain"]);

        let error = failure_of(set.manager.run(repo, 91, "local").await);

        assert_eq!(
            error,
            json!({
                "_tag": "GitManagerError",
                "operation": "preparePullRequestThread",
                "cwd": repo.dir,
                "detail": "This repository has uncommitted changes. Commit or stash them before checking out pull request #91 here, or check it out in its own folder.",
            })
        );
        assert_eq!(read(&repo.dir, "README.md"), "my unsaved edit\n");
        assert_eq!(repo.git(&["status", "--porcelain"]), status);
        assert_eq!(repo.git(&["rev-parse", "HEAD"]), set.first_commit);
        assert_eq!(
            *set.manager.calls.lock().unwrap(),
            ["getChangeRequest 91"],
            "staged: {staged}"
        );
        assert_eq!(*set.manager.told.lock().unwrap(), ["invalidate"]);
    }
}

#[tokio::test]
async fn local_pr_checkout_refuses_a_diverged_branch_and_keeps_its_extra_commit() {
    let set = local_pull_request(|head| Some(head.to_owned()), true);
    let repo = &set.repo;
    let local = repo.commit("mine.txt", "mine\n", "My unpublished commit");
    repo.git(&["checkout", "main"]);

    let error = failure_of(set.manager.run(repo, 91, "local").await);

    assert_eq!(error["detail"], "Host checkout failed.");
    assert!(
        set.manager
            .calls
            .lock()
            .unwrap()
            .contains(&"checkoutChangeRequest 91 false".to_owned())
    );
    assert_eq!(repo.git(&["rev-parse", "feature/pr-safe"]), local);
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), local);
    assert_eq!(read(&repo.dir, "mine.txt"), "mine\n");
}

#[tokio::test]
async fn local_pr_checkout_lands_cleanly() {
    for existing in [false, true] {
        let set = local_pull_request(|head| Some(head.to_owned()), true);
        let repo = &set.repo;
        repo.git(&["checkout", "main"]);
        if !existing {
            repo.git(&["branch", "-D", "feature/pr-safe"]);
        }
        std::fs::write(Path::new(&repo.dir).join("untracked.txt"), "keep me\n").unwrap();

        let result = set.manager.run(repo, 91, "local").await.unwrap();

        assert_eq!(
            result,
            json!({
                "pullRequest": {
                    "number": 91,
                    "title": "Pull request",
                    "url": "https://github.com/pingdotgg/codething-mvp/pull/91",
                    "baseBranch": "main",
                    "headBranch": "feature/pr-safe",
                    "state": "open",
                },
                "branch": "feature/pr-safe",
                "worktreePath": null,
                "isOnPullRequestHead": true,
            }),
            "existing: {existing}"
        );
        assert_eq!(repo.git(&["rev-parse", "HEAD"]), set.pull_head);
        assert_eq!(read(&repo.dir, "untracked.txt"), "keep me\n");
        assert_eq!(
            repo.git(&["config", "branch.feature/pr-safe.t3-pull-request"]),
            "https://github.com/pingdotgg/codething-mvp/pull/91"
        );
        assert_eq!(*set.manager.told.lock().unwrap(), ["invalidate", "refresh"]);
    }
}

#[tokio::test]
async fn local_pr_checkout_fast_forwards_a_branch_the_hosts_checkout_only_switched_to() {
    let set = local_pull_request(|head| Some(head[..12].to_owned()), false);
    let repo = &set.repo;
    repo.git(&["checkout", "main"]);
    assert_eq!(
        repo.git(&["rev-parse", "feature/pr-safe"]),
        set.first_commit
    );

    let result = set.manager.run(repo, 91, "local").await.unwrap();

    assert_eq!(result["branch"], "feature/pr-safe");
    assert_eq!(result["isOnPullRequestHead"], true);
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), set.pull_head);
}

#[tokio::test]
async fn local_pr_checkout_keeps_a_branch_that_is_ahead_and_reports_it_is_not_on_the_head() {
    let set = local_pull_request(|head| Some(head.to_owned()), true);
    let repo = &set.repo;
    repo.git(&["reset", "--hard", &set.pull_head]);
    let local = repo.commit("mine.txt", "mine\n", "My unpublished commit");
    repo.git(&["checkout", "main"]);

    let result = set.manager.run(repo, 91, "local").await.unwrap();

    assert_eq!(result["isOnPullRequestHead"], false);
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), local);
    assert_eq!(read(&repo.dir, "mine.txt"), "mine\n");
}

#[tokio::test]
async fn local_pr_checkout_cannot_confirm_an_unavailable_provider_head() {
    let unavailable: [fn(&str) -> Option<String>; 2] = [|_| None, |_| Some("0".repeat(40))];
    for reported in unavailable {
        let set = local_pull_request(reported, true);
        let repo = &set.repo;
        repo.git(&["checkout", "main"]);

        let result = set.manager.run(repo, 91, "local").await.unwrap();

        assert_eq!(repo.git(&["rev-parse", "HEAD"]), set.pull_head);
        assert_eq!(result["isOnPullRequestHead"], false);
    }
}

/// A branch pushed to `origin` and then gone from the clone, with its tracking ref.
fn pushed_and_forgotten(repo: &Repo, branch: &str, file: &str) {
    repo.git(&["checkout", "-b", branch]);
    repo.commit(file, "upstream\n", "Local upstream PR branch");
    repo.git(&["push", "-u", "origin", branch]);
    repo.git(&["checkout", "main"]);
    repo.git(&["branch", "-D", branch]);
    repo.git(&["update-ref", "-d", &format!("refs/remotes/origin/{branch}")]);
}

#[tokio::test]
async fn restores_same_repository_upstream_tracking_after_local_pr_checkout_without_a_remote_ref() {
    let mut repo = Repo::new();
    let remote = repo.with_origin();
    let branch = "feature/pr-local-upstream";
    pushed_and_forgotten(&repo, branch, "upstream.txt");
    let mut pull = pull_request(65, branch);
    pull.is_cross_repository = Some(false);
    of_repository(&mut pull, "pingdotgg/codething-mvp");
    let mut told = scenario(pull);
    told.clone_urls = HashMap::from([("pingdotgg/codething-mvp".to_owned(), remote)]);

    let result = Manager::new(&repo, told)
        .run(&repo, 65, "local")
        .await
        .unwrap();

    assert_eq!(result["worktreePath"], Value::Null);
    assert_eq!(result["branch"], branch);
    assert_eq!(
        repo.git(&["rev-parse", "--abbrev-ref", "@{upstream}"]),
        format!("origin/{branch}")
    );
}

#[tokio::test]
async fn restores_same_repository_upstream_tracking_when_provider_omits_head_repository_metadata() {
    let mut repo = Repo::new();
    repo.with_origin();
    let branch = "feature/pr-local-no-head-repo";
    pushed_and_forgotten(&repo, branch, "no-head-repo.txt");

    let result = Manager::new(&repo, scenario(pull_request(66, branch)))
        .run(&repo, 66, "local")
        .await
        .unwrap();

    assert_eq!(result["worktreePath"], Value::Null);
    assert_eq!(result["branch"], branch);
    assert_eq!(
        repo.git(&["rev-parse", "--abbrev-ref", "@{upstream}"]),
        format!("origin/{branch}")
    );
}

#[tokio::test]
async fn prepares_a_worktree_from_the_head_branch_when_the_host_has_no_pull_ref() {
    let mut repo = Repo::new();
    let remote = repo.with_origin();
    repo.git(&["checkout", "-b", "feature/no-pull-ref"]);
    let head = repo.commit("head.txt", "head\n", "Head without a pull ref");
    repo.git(&["push", "origin", "feature/no-pull-ref"]);
    repo.git(&["checkout", "main"]);
    repo.git(&["branch", "-D", "feature/no-pull-ref"]);
    let visible = "https://dev.azure.com/org/project/_git/repo";
    repo.git(&["remote", "set-url", "origin", visible]);
    repo.git(&["config", &format!("url.{remote}.insteadOf"), visible]);
    let pull = |number: u64, url: &str, state: &str| {
        let mut pull = pull_request(number, "feature/no-pull-ref");
        pull.url = url.to_owned();
        pull.state = state.to_owned();
        pull.is_cross_repository = Some(false);
        scenario(pull)
    };
    let other = pull(
        79,
        "https://dev.azure.com/org/project/_git/other/pullrequest/79",
        "open",
    );
    let error = failure_of(Manager::new(&repo, other).run(&repo, 79, "worktree").await);
    assert_eq!(error["_tag"], "GitPullRequestMaterializationError");
    assert_eq!(error["cause"]["name"], "AggregateError");
    assert_eq!(
        error["cause"]["message"],
        "Repository-head and pull-request-ref fetches both failed for pull request #79."
    );
    let merged = pull(77, &format!("{visible}/pullrequest/77"), "merged");
    failure_of(Manager::new(&repo, merged).run(&repo, 77, "worktree").await);
    assert!(
        !repo
            .git(&["branch", "--list"])
            .contains("feature/no-pull-ref")
    );

    let open = pull(78, &format!("{visible}/pullrequest/78"), "open");
    let result = Manager::new(&repo, open)
        .run(&repo, 78, "worktree")
        .await
        .unwrap();

    assert_eq!(result["branch"], "feature/no-pull-ref");
    let worktree = path_of(&result);
    assert_eq!(git(&worktree, &["rev-parse", "HEAD"]), head);
    assert_eq!(
        git(&worktree, &["rev-parse", "--abbrev-ref", "@{upstream}"]),
        "origin/feature/no-pull-ref"
    );
}

#[tokio::test]
async fn preserves_fork_upstream_tracking_when_preparing_a_worktree_pr_thread() {
    for blocker in [None, Some("ortres"), Some("ortres/pr-81")] {
        let mut repo = Repo::new();
        repo.with_origin();
        let fork = repo.bare();
        repo.git(&["remote", "add", "fork-seed", &fork]);
        repo.git(&["checkout", "-b", "feature/pr-fork"]);
        repo.commit("fork.txt", "fork\n", "Fork PR branch");
        repo.git(&["push", "-u", "fork-seed", "feature/pr-fork"]);
        repo.git(&["checkout", "main"]);
        let main = repo.git(&["rev-parse", "main"]);
        if let Some(blocker) = blocker {
            repo.git(&["branch", blocker]);
        }
        let pull = from_fork(pull_request(81, "feature/pr-fork"), "octocat/codething-mvp");
        let mut told = scenario(pull);
        told.clone_urls = HashMap::from([("octocat/codething-mvp".to_owned(), fork.clone())]);

        let result = Manager::new(&repo, told)
            .run(&repo, 81, "worktree")
            .await
            .unwrap();

        let worktree = path_of(&result);
        let upstream = git(&worktree, &["rev-parse", "--abbrev-ref", "@{upstream}"]);
        assert_eq!(upstream, "fork-seed/feature/pr-fork", "{blocker:?}");
        assert_eq!(
            git(&worktree, &["config", "--get", "remote.fork-seed.url"]),
            fork
        );
        assert_eq!(
            git(&worktree, &["rev-parse", "HEAD"]),
            repo.git(&["rev-parse", "fork-seed/feature/pr-fork"])
        );
        if let Some(blocker) = blocker {
            assert_eq!(
                repo.git(&["rev-parse", &format!("refs/heads/{blocker}")]),
                main
            );
        }
    }
}

/// An existing branch of the pull request in one of the states it can be in beside the head.
/// Returns the branch's head, the pull request's head and the scenario.
fn existing_branch(repo: &mut Repo, state: &str) -> (String, String, Scenario) {
    let remote = repo.with_origin();
    let branch = "feature/pr-existing";
    repo.git(&["checkout", "-b", branch]);
    let pushed = repo.commit("existing.txt", "pushed\n", "Pushed PR commit");
    repo.git(&["push", "-u", "origin", branch]);
    if state == "ahead" {
        repo.commit("mine.txt", "mine\n", "My unpublished commit");
    } else if !state.starts_with("rewritten") {
        repo.git(&["checkout", "-b", "author-push"]);
        repo.commit("authored.txt", "authored\n", "New PR head commit");
        repo.git(&["push", "origin", &format!("author-push:{branch}")]);
    } else {
        repo.git(&["checkout", "-b", "author-rewrite"]);
        std::fs::write(Path::new(&repo.dir).join("existing.txt"), "rewritten\n").unwrap();
        repo.git(&["add", "existing.txt"]);
        repo.git(&["commit", "--amend", "-m", "Rewritten PR head"]);
        repo.git(&[
            "push",
            "--force",
            "origin",
            &format!("author-rewrite:{branch}"),
        ]);
        if state == "rewritten" {
            repo.git(&[
                "update-ref",
                &format!("refs/remotes/origin/{branch}"),
                &pushed,
            ]);
        }
    }
    let local = repo.git(&["rev-parse", branch]);
    let listed = repo.git(&["ls-remote", "origin", &format!("refs/heads/{branch}")]);
    let pull_head = listed.split('\t').next().unwrap().to_owned();
    repo.git(&["checkout", "main"]);
    if state == "wrong-ref" {
        repo.git(&["push", "origin", "main:refs/pull/88/head"]);
    }
    let mut pull = pull_request(88, branch);
    pull.head_sha = Some(if state == "stale-head" {
        local.clone()
    } else {
        pull_head.clone()
    });
    pull.is_cross_repository = Some(false);
    of_repository(&mut pull, "pingdotgg/codething-mvp");
    let mut told = scenario(pull);
    told.clone_urls = HashMap::from([("pingdotgg/codething-mvp".to_owned(), remote)]);
    (local, pull_head, told)
}

/// A `git` that runs `before` in a shell and then the real one.
#[cfg(unix)]
fn wrapped_git(repo: &mut Repo, before: &str) -> String {
    use std::os::unix::fs::PermissionsExt;
    let script = Path::new(&repo.temp("t3code-git-wrapper-")).join("git");
    std::fs::write(&script, format!("#!/bin/sh\n{before}\nexec git \"$@\"\n")).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    script.to_string_lossy().into_owned()
}

#[tokio::test]
async fn moves_an_existing_pr_branch_into_a_new_worktree_only_when_nothing_is_lost() {
    for (state, keeps_local, on_head) in [
        ("ahead", true, false),
        ("behind", false, true),
        ("rewritten", false, true),
        ("rewritten-fetched", false, true),
        ("wrong-ref", false, true),
        ("stale-head", true, false),
    ] {
        let mut repo = Repo::new();
        let (local, pull_head, told) = existing_branch(&mut repo, state);

        let result = Manager::new(&repo, told)
            .run(&repo, 88, "worktree")
            .await
            .unwrap();

        let head = if keeps_local { local } else { pull_head };
        assert_eq!(
            repo.git(&["rev-parse", "feature/pr-existing"]),
            head,
            "{state}"
        );
        assert_eq!(
            git(path_of(&result), &["rev-parse", "HEAD"]),
            head,
            "{state}"
        );
        assert_eq!(result["branch"], "feature/pr-existing");
        assert_eq!(result["isOnPullRequestHead"], on_head, "{state}");
    }
}

/// The `checkout-race` row: a fetch after the worktree is added is when another checkout of the
/// branch would slip in. Unix: the pause is a shell script in place of `git`.
#[cfg(unix)]
#[tokio::test]
async fn claims_an_existing_branch_before_it_refreshes_it() {
    let mut repo = Repo::new();
    let (_, pull_head, told) = existing_branch(&mut repo, "checkout-race");
    let marker = Path::new(&repo.temp("t3code-git-marker-")).join("checkout");
    let racing = format!(
        "case \"$*\" in *'fetch '*'+refs/heads/feature/pr-existing:'*) git -C '{}' checkout feature/pr-existing; echo $? > '{}';; esac",
        repo.dir,
        marker.display()
    );
    let executable = wrapped_git(&mut repo, &racing);

    let result = Manager::with(&repo, told, Inputs::default(), executable)
        .run(&repo, 88, "worktree")
        .await
        .unwrap();

    assert_ne!(std::fs::read_to_string(&marker).unwrap().trim(), "0");
    assert_eq!(repo.git(&["branch", "--show-current"]), "main");
    assert_eq!(git(path_of(&result), &["rev-parse", "HEAD"]), pull_head);
    assert_eq!(result["isOnPullRequestHead"], true);
}

#[cfg(unix)]
#[tokio::test]
async fn keeps_a_branch_that_appears_while_the_head_is_looked_at() {
    let mut repo = Repo::new();
    let (local, _, told) = existing_branch(&mut repo, "ahead");
    repo.git(&["branch", "-D", "feature/pr-existing"]);
    let appears = format!(
        "case \"$*\" in *'fetch '*'refs/pull/88/head'*) git -C '{}' branch feature/pr-existing {local} 2>/dev/null;; esac",
        repo.dir
    );
    let executable = wrapped_git(&mut repo, &appears);

    let result = Manager::with(&repo, told, Inputs::default(), executable)
        .run(&repo, 88, "worktree")
        .await
        .unwrap();

    assert_eq!(repo.git(&["rev-parse", "feature/pr-existing"]), local);
    assert_eq!(git(path_of(&result), &["rev-parse", "HEAD"]), local);
    assert_eq!(result["isOnPullRequestHead"], false);
}

/// Unix: Git takes `file:` submodules only from the environment, which a script sets here.
#[cfg(unix)]
#[tokio::test]
async fn checks_out_the_submodules_of_the_head_an_existing_pr_branch_moves_onto() {
    for adds in [true, false] {
        let mut repo = Repo::new();
        let submodule = repo.temp("t3code-git-submodule-");
        init(&submodule);
        let remote = repo.with_origin();
        let branch = "feature/pr-existing";
        repo.git(&["checkout", "-b", branch]);
        let add_shared = [
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            &submodule,
            "shared",
        ];
        if !adds {
            repo.git(&add_shared);
            repo.git(&["commit", "-m", "Add shared submodule"]);
        }
        repo.git(&["push", "-u", "origin", branch]);
        repo.git(&["checkout", "-b", "author-push"]);
        if adds {
            repo.git(&add_shared);
            repo.git(&["commit", "-m", "Add shared submodule"]);
        } else {
            repo.git(&["rm", "shared"]);
            repo.git(&["commit", "-m", "Remove shared submodule"]);
        }
        repo.git(&["push", "origin", &format!("author-push:{branch}")]);
        let pull_head = repo.git(&["rev-parse", "author-push"]);
        repo.git(&["checkout", "main"]);
        let mut pull = pull_request(89, branch);
        pull.head_sha = Some(pull_head.clone());
        pull.is_cross_repository = Some(false);
        of_repository(&mut pull, "pingdotgg/codething-mvp");
        let mut told = scenario(pull);
        told.clone_urls = HashMap::from([("pingdotgg/codething-mvp".to_owned(), remote)]);
        let executable = wrapped_git(&mut repo, "export GIT_ALLOW_PROTOCOL=file");

        let result = Manager::with(&repo, told, Inputs::default(), executable)
            .run(&repo, 89, "worktree")
            .await
            .unwrap();

        let worktree = path_of(&result);
        assert_eq!(git(&worktree, &["rev-parse", "HEAD"]), pull_head);
        assert_eq!(Path::new(&worktree).join("shared/README.md").exists(), adds);
        assert_eq!(git(&worktree, &["status", "--porcelain"]), "");
        assert_eq!(result["isOnPullRequestHead"], true);
    }
}

#[tokio::test]
async fn refreshes_a_reused_pr_worktree_onto_the_updated_pull_request_head() {
    let mut repo = Repo::new();
    repo.with_origin();
    let branch = "feature/pr-reused-stale";
    repo.git(&["checkout", "-b", branch]);
    repo.commit("stale.txt", "stale\n", "Reused stale PR branch");
    repo.git(&["push", "-u", "origin", branch]);
    repo.git(&["checkout", "main"]);
    let worktree = repo.sibling("pr-reused-stale");
    repo.git(&["worktree", "add", &worktree, branch]);
    repo.git(&["checkout", "-b", "author-push", &format!("origin/{branch}")]);
    let updated = repo.commit("authored.txt", "authored\n", "New PR head commit");
    repo.git(&["push", "origin", &format!("author-push:{branch}")]);
    repo.git(&["checkout", "main"]);

    let result = Manager::new(&repo, scenario(pull_request(84, branch)))
        .run(&repo, 84, "worktree")
        .await
        .unwrap();

    assert_eq!(real(&path_of(&result)), real(&worktree));
    assert_eq!(result["branch"], branch);
    assert_eq!(git(&worktree, &["rev-parse", "HEAD"]), updated);
}

/// A pushed branch in a worktree of its own, then rewritten on the remote while the tracking ref
/// stays stale. Returns the worktree, its head and the rewritten head.
fn rewritten_under_a_worktree(
    repo: &mut Repo,
    branch: &str,
    file: &str,
) -> (String, String, String) {
    repo.with_origin();
    repo.git(&["checkout", "-b", branch]);
    repo.commit(file, "first\n", "PR branch");
    repo.git(&["push", "-u", "origin", branch]);
    repo.git(&["checkout", "main"]);
    let worktree = repo.sibling("pr-worktree");
    repo.git(&["worktree", "add", &worktree, branch]);
    let stale = git(&worktree, &["rev-parse", "HEAD"]);
    repo.git(&["checkout", "-b", "author-rewrite", branch]);
    std::fs::write(Path::new(&repo.dir).join(file), "rewritten\n").unwrap();
    repo.git(&["add", file]);
    repo.git(&["commit", "--amend", "-m", "Rewritten PR head"]);
    repo.git(&[
        "push",
        "--force",
        "origin",
        &format!("author-rewrite:{branch}"),
    ]);
    let rewritten = repo.git(&["rev-parse", "author-rewrite"]);
    repo.git(&[
        "update-ref",
        &format!("refs/remotes/origin/{branch}"),
        &stale,
    ]);
    repo.git(&["checkout", "main"]);
    (worktree, stale, rewritten)
}

#[tokio::test]
async fn resets_a_clean_reused_pr_worktree_onto_a_force_pushed_pull_request_head() {
    let mut repo = Repo::new();
    let branch = "feature/pr-force-pushed";
    let (worktree, stale, rewritten) =
        rewritten_under_a_worktree(&mut repo, branch, "force-pushed.txt");

    let result = Manager::new(&repo, scenario(pull_request(86, branch)))
        .run(&repo, 86, "worktree")
        .await
        .unwrap();

    assert_eq!(real(&path_of(&result)), real(&worktree));
    assert_eq!(result["isOnPullRequestHead"], true);
    assert_eq!(git(&worktree, &["rev-parse", "HEAD"]), rewritten);
    assert_eq!(read(&worktree, "force-pushed.txt"), "rewritten\n");
    assert_eq!(repo.git(&["rev-parse", "refs/t3code/pre-refresh"]), stale);
}

#[tokio::test]
async fn keeps_a_reused_pr_worktree_off_a_head_that_tracks_an_ignored_local_file() {
    let mut repo = Repo::new();
    repo.with_origin();
    let branch = "feature/pr-ignored-local";
    repo.git(&["checkout", "-b", branch]);
    repo.commit("tracked.txt", "tracked\n", "Reused ignored-file PR branch");
    repo.git(&["push", "-u", "origin", branch]);
    repo.git(&["checkout", "main"]);
    let worktree = repo.sibling("pr-ignored-local");
    repo.git(&["worktree", "add", &worktree, branch]);
    let exclude = Path::new(&repo.dir).join(".git/info/exclude");
    std::fs::create_dir_all(exclude.parent().unwrap()).unwrap();
    std::fs::write(&exclude, ".env\n").unwrap();
    std::fs::write(Path::new(&worktree).join(".env"), "API_KEY=mine\n").unwrap();
    repo.git(&["checkout", "-b", "author-env", &format!("origin/{branch}")]);
    std::fs::write(Path::new(&repo.dir).join(".env"), "API_KEY=theirs\n").unwrap();
    repo.git(&["add", "-f", ".env"]);
    repo.git(&["commit", "-m", "Track .env"]);
    repo.git(&["push", "origin", &format!("author-env:{branch}")]);
    repo.git(&["checkout", "main"]);
    let stale = git(&worktree, &["rev-parse", "HEAD"]);

    let result = Manager::new(&repo, scenario(pull_request(91, branch)))
        .run(&repo, 91, "worktree")
        .await
        .unwrap();

    assert_eq!(real(&path_of(&result)), real(&worktree));
    assert_eq!(result["isOnPullRequestHead"], false);
    assert_eq!(git(&worktree, &["rev-parse", "HEAD"]), stale);
    assert_eq!(read(&worktree, ".env"), "API_KEY=mine\n");
}

#[tokio::test]
async fn keeps_a_reused_pr_worktree_that_carries_its_own_commit_off_the_rewritten_head() {
    let mut repo = Repo::new();
    let branch = "feature/pr-local-commit";
    let (worktree, _, _) = rewritten_under_a_worktree(&mut repo, branch, "local-commit.txt");
    let own = commit_in(
        &worktree,
        "thread-work.txt",
        "thread work\n",
        "Work done in the reused worktree",
    );
    let manager = Manager::new(&repo, scenario(pull_request(87, branch)));

    let result = manager
        .run_thread(&repo, 87, "worktree", Some("thread-pr-local-commit"))
        .await
        .unwrap();

    assert_eq!(result["isOnPullRequestHead"], false);
    assert_eq!(git(&worktree, &["rev-parse", "HEAD"]), own);
    assert!(Path::new(&worktree).join("thread-work.txt").exists());
    assert!(manager.setups.lock().unwrap().is_empty());
}

#[tokio::test]
async fn keeps_a_dirty_reused_pr_worktree_off_the_rewritten_pull_request_head() {
    let mut repo = Repo::new();
    let branch = "feature/pr-dirty-worktree";
    let (worktree, stale, _) = rewritten_under_a_worktree(&mut repo, branch, "dirty.txt");
    std::fs::write(Path::new(&worktree).join("dirty.txt"), "uncommitted edit\n").unwrap();
    let manager = Manager::new(&repo, scenario(pull_request(89, branch)));

    let result = manager
        .run_thread(&repo, 89, "worktree", Some("thread-pr-dirty-worktree"))
        .await
        .unwrap();

    assert_eq!(result["isOnPullRequestHead"], false);
    assert_eq!(git(&worktree, &["rev-parse", "HEAD"]), stale);
    assert_eq!(read(&worktree, "dirty.txt"), "uncommitted edit\n");
    assert!(manager.setups.lock().unwrap().is_empty());
}

#[tokio::test]
async fn reuses_an_existing_pr_worktree_with_preceding_matching_branches() {
    for (cross, padding) in [(false, 0), (false, 110), (true, 0), (true, 110)] {
        let mut repo = Repo::new();
        repo.with_origin();
        let fork = cross.then(|| repo.bare());
        if let Some(fork) = &fork {
            repo.git(&["remote", "add", "fork-seed", fork]);
            repo.git(&["push", "fork-seed", "main:pr-pagination"]);
        }
        let head = "pr-pagination";
        let local = if cross {
            "ortres/pr-78/pr-pagination"
        } else {
            head
        };
        repo.git(&["branch", local]);
        repo.git(&["push", "origin", &format!("{local}:refs/pull/78/head")]);
        let worktree = Path::new(&repo.dir)
            .join("existing-pr")
            .to_string_lossy()
            .into_owned();
        repo.git(&["worktree", "add", &worktree, local]);
        for index in 0..padding {
            repo.git(&["branch", &format!("a-padding-{index:03}/{local}")]);
        }
        let mut pull = pull_request(78, head);
        pull.is_cross_repository = Some(cross);
        if cross {
            of_repository(&mut pull, "contributor/codething-mvp");
        }
        let mut told = scenario(pull);
        if let Some(fork) = fork {
            told.clone_urls = HashMap::from([("contributor/codething-mvp".to_owned(), fork)]);
        }

        // Fetching into this checked-out branch would fail.
        let result = Manager::new(&repo, told)
            .run(&repo, 78, "worktree")
            .await
            .unwrap();

        assert_eq!(
            real(&path_of(&result)),
            real(&worktree),
            "{cross} {padding}"
        );
        assert_eq!(result["branch"], local);
        assert_eq!(result["isOnPullRequestHead"], true);
        assert_eq!(git(&worktree, &["branch", "--show-current"]), local);
    }
}

#[tokio::test]
async fn refreshes_a_reused_pr_worktree_that_has_no_upstream_from_the_pull_request_ref() {
    let mut repo = Repo::new();
    repo.with_origin();
    repo.git(&["checkout", "-b", "feature/pr-ref-only"]);
    repo.commit("ref-only.txt", "ref only\n", "Pull ref only PR branch");
    repo.git(&["push", "origin", "HEAD:refs/pull/90/head"]);
    repo.git(&["checkout", "main"]);
    repo.git(&["branch", "-D", "feature/pr-ref-only"]);
    let manager = Manager::new(&repo, scenario(pull_request(90, "feature/pr-ref-only")));

    let created = manager.run(&repo, 90, "worktree").await.unwrap();
    let worktree = path_of(&created);
    assert!(!run_git(&worktree, &["rev-parse", "--abbrev-ref", "@{upstream}"]).0);

    repo.git(&["fetch", "origin", "refs/pull/90/head"]);
    repo.git(&["checkout", "-b", "ref-only-author", "FETCH_HEAD"]);
    let updated = repo.commit("ref-only.txt", "ref only again\n", "New pull ref head");
    repo.git(&["push", "origin", "ref-only-author:refs/pull/90/head"]);
    repo.git(&["checkout", "main"]);

    let result = manager.run(&repo, 90, "worktree").await.unwrap();

    assert_eq!(real(&path_of(&result)), real(&worktree));
    assert_eq!(result["isOnPullRequestHead"], true);
    assert_eq!(git(&worktree, &["rev-parse", "HEAD"]), updated);
}

#[tokio::test]
async fn creates_a_merge_request_worktree_from_the_hosts_own_head_ref() {
    let mut repo = Repo::new();
    repo.with_origin();
    repo.git(&["checkout", "-b", "feature/mr-ref-only"]);
    let head = repo.commit("mr.txt", "merge request\n", "Merge request ref only");
    repo.git(&["push", "origin", "HEAD:refs/merge-requests/93/head"]);
    repo.git(&["checkout", "main"]);
    repo.git(&["branch", "-D", "feature/mr-ref-only"]);
    let mut pull = pull_request(93, "feature/mr-ref-only");
    pull.provider = "gitlab".to_owned();
    pull.url = "https://gitlab.com/pingdotgg/codething-mvp/-/merge_requests/93".to_owned();
    let mut told = scenario(pull);
    told.kind = "gitlab";

    let result = Manager::new(&repo, told)
        .run(&repo, 93, "worktree")
        .await
        .unwrap();

    assert_eq!(result["isOnPullRequestHead"], true);
    assert_eq!(git(path_of(&result), &["rev-parse", "HEAD"]), head);
}

#[tokio::test]
async fn starts_a_closed_fork_request_worktree_at_its_recorded_head() {
    let mut repo = Repo::new();
    repo.with_origin();
    let fork = repo.bare();
    repo.git(&["remote", "add", "fork-seed", &fork]);
    repo.git(&["checkout", "-b", "feature/pr-closed"]);
    repo.commit("closed.txt", "closed\n", "Head at closure");
    let head = repo.git(&["rev-parse", "HEAD"]);
    repo.commit("closed.txt", "later\n", "Pushed after closure");
    repo.git(&["push", "-u", "fork-seed", "feature/pr-closed"]);
    repo.git(&["checkout", "-b", "feature/root-work", "main"]);
    let mut pull = from_fork(
        pull_request(82, "feature/pr-closed"),
        "octocat/codething-mvp",
    );
    pull.state = "closed".to_owned();
    pull.head_sha = Some(head.clone());
    let mut told = scenario(pull);
    told.clone_urls = HashMap::from([("octocat/codething-mvp".to_owned(), fork)]);
    let manager = Manager::new(&repo, told);

    let result = manager
        .run_thread(&repo, 82, "worktree", Some("thread-pr-closed"))
        .await
        .unwrap();

    let worktree = path_of(&result);
    assert_eq!(git(&worktree, &["rev-parse", "HEAD"]), head);
    assert_eq!(result["isOnPullRequestHead"], true);
}

#[tokio::test]
async fn opens_a_fork_pull_request_in_its_own_worktree_when_another_worktree_holds_its_head_name() {
    let mut repo = Repo::new();
    repo.with_origin();
    let fork = repo.bare();
    repo.git(&["remote", "add", "fork-seed", &fork]);
    repo.git(&["checkout", "-b", "fork-main-collision"]);
    repo.commit(
        "contributor.txt",
        "contributor\n",
        "Contributor commit on the fork main",
    );
    let contributor = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["push", "-u", "fork-seed", "fork-main-collision:main"]);
    repo.git(&["checkout", "-b", "feature/root-work", "main"]);
    let main_worktree = repo.sibling("local-main");
    repo.git(&["worktree", "add", &main_worktree, "main"]);
    let main_before = repo.git(&["rev-parse", "main"]);
    let pull = from_fork(pull_request(94, "main"), "octocat/codething-mvp");
    let mut told = scenario(pull);
    told.clone_urls = HashMap::from([("octocat/codething-mvp".to_owned(), fork)]);
    let manager = Manager::new(&repo, told);

    let result = manager
        .run_thread(&repo, 94, "worktree", Some("thread-pr-fork-main-collision"))
        .await
        .unwrap();

    assert_eq!(repo.git(&["rev-parse", "main"]), main_before);
    assert_eq!(git(&main_worktree, &["rev-parse", "HEAD"]), main_before);
    assert!(!Path::new(&main_worktree).join("contributor.txt").exists());
    assert_eq!(
        git(
            &main_worktree,
            &["rev-parse", "--abbrev-ref", "@{upstream}"]
        ),
        "origin/main"
    );
    assert_eq!(git(&main_worktree, &["branch", "--show-current"]), "main");
    assert_eq!(result["branch"], "ortres/pr-94/main");
    let pr_worktree = path_of(&result);
    assert_ne!(real(&pr_worktree), real(&main_worktree));
    assert_eq!(git(&pr_worktree, &["rev-parse", "HEAD"]), contributor);
    assert_eq!(result["isOnPullRequestHead"], true);
    assert_eq!(manager.setups.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn opens_a_fork_pull_request_in_its_own_worktree_when_another_worktree_holds_patch_1() {
    let mut repo = Repo::new();
    repo.with_origin();
    let fork = repo.bare();
    repo.git(&["remote", "add", "fork-seed", &fork]);
    repo.git(&["checkout", "-b", "patch-1"]);
    repo.commit("patch.txt", "patch\n", "Fork patch");
    let contributor = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["push", "-u", "fork-seed", "patch-1:patch-1"]);
    repo.git(&["checkout", "-b", "feature/root-work", "main"]);
    let unrelated = repo.sibling("local-patch-1");
    repo.git(&["worktree", "add", &unrelated, "patch-1"]);
    let unrelated_before = repo.git(&["rev-parse", "patch-1"]);
    let pull = from_fork(pull_request(95, "patch-1"), "octocat/codething-mvp");
    let mut told = scenario(pull);
    told.clone_urls = HashMap::from([("octocat/codething-mvp".to_owned(), fork)]);
    let manager = Manager::new(&repo, told);

    let result = manager
        .run_thread(&repo, 95, "worktree", Some("thread-pr-fork-patch-1"))
        .await
        .unwrap();

    assert_eq!(result["branch"], "ortres/pr-95/patch-1");
    let pr_worktree = path_of(&result);
    assert_ne!(real(&pr_worktree), real(&unrelated));
    assert_eq!(git(&pr_worktree, &["rev-parse", "HEAD"]), contributor);
    assert_eq!(git(&unrelated, &["branch", "--show-current"]), "patch-1");
    assert_eq!(git(&unrelated, &["rev-parse", "HEAD"]), unrelated_before);
    assert_eq!(result["isOnPullRequestHead"], true);
}

#[tokio::test]
async fn reuses_an_existing_pr_worktree_and_restores_fork_upstream_tracking() {
    let mut repo = Repo::new();
    repo.with_origin();
    let fork = repo.bare();
    repo.git(&["remote", "add", "fork-seed", &fork]);
    repo.git(&["checkout", "-b", "feature/pr-reused-fork"]);
    repo.commit("reused-fork.txt", "reused fork\n", "Reused fork PR branch");
    repo.git(&["push", "-u", "fork-seed", "feature/pr-reused-fork"]);
    repo.git(&["checkout", "main"]);
    let worktree = repo.sibling("pr-reused-fork");
    let branch = "ortres/pr-83/feature/pr-reused-fork";
    repo.git(&[
        "worktree",
        "add",
        "-b",
        branch,
        &worktree,
        "feature/pr-reused-fork",
    ]);
    run_git(&worktree, &["branch", "--unset-upstream"]);
    let pull = from_fork(
        pull_request(83, "feature/pr-reused-fork"),
        "octocat/codething-mvp",
    );
    let mut told = scenario(pull);
    told.clone_urls = HashMap::from([("octocat/codething-mvp".to_owned(), fork)]);

    let result = Manager::new(&repo, told)
        .run(&repo, 83, "worktree")
        .await
        .unwrap();

    assert_eq!(real(&path_of(&result)), real(&worktree));
    assert_eq!(result["branch"], branch);
    assert_eq!(git(&worktree, &["branch", "--show-current"]), branch);
    assert_eq!(
        git(&worktree, &["rev-parse", "--abbrev-ref", "@{upstream}"]),
        "fork-seed/feature/pr-reused-fork"
    );
}

#[tokio::test]
async fn does_not_fail_pr_worktree_prep_when_setup_terminal_startup_fails() {
    let mut repo = Repo::new();
    repo.with_origin();
    repo.git(&["checkout", "-b", "feature/pr-setup-failure"]);
    repo.commit(
        "setup-failure.txt",
        "setup failure\n",
        "PR setup failure branch",
    );
    repo.git(&["push", "-u", "origin", "feature/pr-setup-failure"]);
    repo.git(&["push", "origin", "HEAD:refs/pull/184/head"]);
    repo.git(&["checkout", "main"]);
    let inputs = Inputs {
        setup_fails: true,
        ..Default::default()
    };
    let told = scenario(pull_request(184, "feature/pr-setup-failure"));
    let manager = Manager::with(&repo, told, inputs, "git".to_owned());

    let result = manager
        .run_thread(&repo, 184, "worktree", Some("thread-pr-setup-failure"))
        .await
        .unwrap();

    assert_eq!(result["branch"], "feature/pr-setup-failure");
    assert!(Path::new(&path_of(&result)).exists());
    assert_eq!(manager.setups.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn rejects_worktree_prep_when_the_pr_head_branch_is_checked_out_in_the_main_repo() {
    let repo = Repo::new();
    repo.git(&["checkout", "-b", "feature/pr-root-only"]);
    let manager = Manager::new(&repo, scenario(pull_request(79, "feature/pr-root-only")));

    let error = failure_of(manager.run(&repo, 79, "worktree").await);

    assert_eq!(
        error["detail"],
        "This PR branch is already checked out in the main repo. Use Local, or switch the main repo off that branch before creating a worktree thread."
    );
}

#[tokio::test]
async fn a_busy_checkout_is_refused_before_git_runs() {
    let set = local_pull_request(|head| Some(head.to_owned()), true);
    let inputs = Inputs {
        busy: true,
        ..Default::default()
    };
    let told = scenario(pull_request(91, "feature/pr-safe"));
    let manager = Manager::with(&set.repo, told, inputs, "git".to_owned());

    let error = failure_of(manager.run(&set.repo, 91, "local").await);

    assert_eq!(
        error["operation"],
        "GitWorkflowService.preparePullRequestThread"
    );
    assert!(manager.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_dropped_local_request_still_moves_the_checkout_and_keeps_the_lease_until_then() {
    let set = local_pull_request(|head| Some(head.to_owned()), false);
    let repo = &set.repo;
    repo.git(&["checkout", "main"]);
    let (reached, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let mut pull = pull_request(91, "feature/pr-safe");
    pull.head_sha = Some(set.pull_head.clone());
    let mut told = scenario(pull);
    told.gate = Some((Arc::clone(&reached), Arc::clone(&release)));
    let inputs = Inputs::default();
    let released = Arc::clone(&inputs.released);
    let manager = Manager::with(repo, told, inputs, "git".to_owned());

    {
        let request = std::pin::pin!(manager.run(repo, 91, "local"));
        tokio::select! {
            done = request => panic!("finished behind the gate: {done:?}"),
            () = reached.notified() => {}
        }
    }
    assert!(futures::poll!(std::pin::pin!(released.notified())).is_pending());
    release.notify_one();
    released.notified().await;

    assert_eq!(repo.git(&["branch", "--show-current"]), "feature/pr-safe");
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), set.pull_head);
    assert!(!Path::new(&repo.dir).join(".git/index.lock").exists());
}

#[tokio::test]
async fn a_dropped_worktree_request_still_leaves_a_whole_worktree() {
    let mut repo = Repo::new();
    let (_, pull_head, told) = existing_branch(&mut repo, "behind");
    let inputs = Inputs::default();
    let released = Arc::clone(&inputs.released);
    let manager = Manager::with(&repo, told, inputs, "git".to_owned());
    // Git has begun to write the worktree.
    let begun = async {
        let deadline = Instant::now() + Duration::from_secs(60);
        while std::fs::read_dir(&repo.worktrees).unwrap().next().is_none() {
            assert!(Instant::now() < deadline, "no worktree was begun");
            tokio::task::yield_now().await;
        }
    };

    {
        let request = std::pin::pin!(manager.run_thread(&repo, 88, "worktree", Some("thread-1")));
        tokio::select! {
            done = request => panic!("finished before it was dropped: {done:?}"),
            () = begun => {}
        }
    }
    released.notified().await;

    let setup = manager.setups.lock().unwrap().join("");
    let worktree = setup.strip_prefix("thread-1 ").unwrap();
    assert_eq!(git(worktree, &["rev-parse", "HEAD"]), pull_head);
    assert_eq!(git(worktree, &["status", "--porcelain"]), "");
    assert!(
        !repo
            .git(&["worktree", "list", "--porcelain"])
            .contains("locked")
    );
}

#[tokio::test]
async fn a_request_dropped_before_its_first_write_changes_nothing() {
    for mode in ["local", "worktree"] {
        let set = local_pull_request(|head| Some(head.to_owned()), false);
        let repo = &set.repo;
        repo.git(&["checkout", "main"]);
        let before = repo.git(&["for-each-ref"]);
        let inputs = Inputs::default();
        let released = Arc::clone(&inputs.released);
        let told = scenario(pull_request(91, "feature/pr-safe"));
        let manager = Manager::with(repo, told, inputs, "git".to_owned());

        {
            let request = std::pin::pin!(manager.run(repo, 91, mode));
            assert!(futures::poll!(request).is_pending());
        }
        released.notified().await;

        assert_eq!(repo.git(&["branch", "--show-current"]), "main", "{mode}");
        assert_eq!(repo.git(&["for-each-ref"]), before, "{mode}");
        assert!(manager.setups.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn a_lost_checkout_lease_stops_the_writes_that_follow() {
    let set = local_pull_request(|head| Some(head.to_owned()), false);
    let repo = &set.repo;
    repo.git(&["checkout", "main"]);
    let (reached, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let mut pull = pull_request(91, "feature/pr-safe");
    pull.head_sha = Some(set.pull_head.clone());
    let mut told = scenario(pull);
    told.gate = Some((Arc::clone(&reached), Arc::clone(&release)));
    let inputs = Inputs::default();
    let lost = Arc::clone(&inputs.lost);
    let manager = Manager::with(repo, told, inputs, "git".to_owned());

    let request = manager.run(repo, 91, "local");
    let lose = async {
        reached.notified().await;
        lost.store(true, Ordering::SeqCst);
        release.notify_one();
    };
    let (result, ()) = tokio::join!(request, lose);

    assert_eq!(
        failure_of(result)["detail"],
        "The server's lock on this checkout was lost."
    );
    // The host's checkout had run; nothing marks the branch after it.
    let marked = run_git(
        &repo.dir,
        &["config", "branch.feature/pr-safe.t3-pull-request"],
    );
    assert!(!marked.0);
}

#[tokio::test]
async fn a_config_lock_node_does_not_give_writes_nothing() {
    let repo = Repo::new();
    let definitions = Arc::new(built_in_source_control_definitions().unwrap());
    let host = HostGit::new("git".to_owned(), definitions).locked_by(Arc::default());

    let written = host
        .write_config_value(&repo.dir, "branch.main.t3-pull-request", "x")
        .await;

    assert_eq!(
        written.unwrap_err()["detail"],
        "The server did not give the repository's config lock."
    );
    assert!(!run_git(&repo.dir, &["config", "branch.main.t3-pull-request"]).0);
}

#[test]
fn reads_the_input_as_node_does() {
    let payload = json!({ "cwd": " /r ", "reference": " #4 ", "mode": "local" });
    assert_eq!(
        PreparePullRequestThreadInput::read(&payload),
        Some(PreparePullRequestThreadInput {
            cwd: "/r".to_owned(),
            reference: "#4".to_owned(),
            local: true,
            thread_id: None,
        })
    );
    for refused in [
        json!({ "cwd": "/r", "reference": "4", "mode": "other" }),
        json!({ "cwd": "/r", "reference": "  ", "mode": "local" }),
        json!({ "cwd": "/r", "reference": "4", "mode": "local", "threadId": "" }),
        json!({ "cwd": "/r", "reference": "4", "mode": "local", "threadId": null }),
    ] {
        assert_eq!(PreparePullRequestThreadInput::read(&refused), None);
    }
}

#[cfg(unix)]
#[path = "git_prepare_pull_request_golden_tests.rs"]
mod golden;
