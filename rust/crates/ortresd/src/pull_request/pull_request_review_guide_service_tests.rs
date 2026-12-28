#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

//! The cases of `apps/server/src/pullRequest/PullRequestReviewGuideService.test.ts`, over real Git
//! repositories in a temporary folder. The model is always a closure of the test.

use std::fs;

use ortres_store::pull_request_review_guides::PullRequestReviewGuideRepository;
use pretty_assertions::assert_eq;
use rusqlite::Connection;

use super::super::pull_request_service::caller_context::{CallerContext, caller, with_caller};
use super::super::pull_request_service::provider_api::VerifiedCredential;
use super::*;
use crate::forge::source_control_definitions::registry::built_in_source_control_definitions;
use crate::server_pull_request_provider::provider_diff_file_contents::VerifiedCredentialIdentity;

async fn git(cwd: &str, args: &[&str]) -> String {
    let call = GitCall::new("test.git", cwd, args);
    let stdout = GitDriver("git".to_owned())
        .execute(call)
        .await
        .unwrap_or_else(|error| panic!("git {args:?}: {error}"));
    stdout.trim().to_owned()
}

/// `makeRepositories`.
struct Repositories {
    _folder: TempDir,
    root: String,
    remote: String,
    workspace: String,
    head_sha: String,
    lower_sha: String,
    upper_sha: String,
}

async fn commit(remote: &str, path: &str, message: &str, contents: &str) -> String {
    fs::write(format!("{remote}/{path}"), contents).unwrap();
    git(remote, &["add", path]).await;
    git(remote, &["commit", "--quiet", "-m", message]).await;
    git(remote, &["rev-parse", "HEAD"]).await
}

async fn make_repositories() -> Repositories {
    let folder = tempfile::Builder::new()
        .prefix("t3-review-guide-")
        .tempdir()
        .unwrap();
    // Git reports paths with forward slashes on every platform.
    let root = folder.path().to_str().unwrap().replace('\\', "/");
    let remote = format!("{root}/remote");
    let workspace = format!("{root}/workspace");
    fs::create_dir(&remote).unwrap();
    fs::create_dir(format!("{root}/worktrees")).unwrap();
    git(&remote, &["init", "--quiet", "--initial-branch=main"]).await;
    git(&remote, &["config", "user.email", "test@example.com"]).await;
    git(&remote, &["config", "user.name", "Test"]).await;
    git(&remote, &["config", "commit.gpgsign", "false"]).await;
    commit(&remote, "base.txt", "base", "base").await;
    git(&remote, &["checkout", "--quiet", "-b", "stack-base"]).await;
    let lower_sha = commit(&remote, "lower.txt", "lower layer", "lower layer").await;
    git(&remote, &["checkout", "--quiet", "-b", "feature"]).await;
    let lines: String = (1..=10).map(|line| format!("line {line}\n")).collect();
    let head_sha = commit(&remote, "feature.txt", "the change", &lines).await;
    git(&remote, &["checkout", "--quiet", "-b", "upper"]).await;
    let upper_sha = commit(&remote, "upper.txt", "upper layer", "upper layer").await;
    git(&remote, &["checkout", "--quiet", "main"]).await;
    commit(&remote, "unrelated.txt", "main moved on", "main moved on").await;
    git(&root, &["clone", "--quiet", &remote, &workspace]).await;
    Repositories {
        _folder: folder,
        root,
        remote,
        workspace,
        head_sha,
        lower_sha,
        upper_sha,
    }
}

fn reference() -> Value {
    json!({ "projectId": "project-1", "host": "github.com", "repository": "acme/app", "number": 7 })
}

fn acme_app(remote_url: &str) -> Value {
    json!({
        "canonicalKey": "github.com/acme/app",
        "locator": { "source": "git-remote", "remoteName": "origin", "remoteUrl": remote_url },
        "provider": "github",
        "displayName": "acme/app",
        "owner": "acme",
        "name": "app",
    })
}

struct PullRequests {
    head_sha: String,
    stack: Value,
    /// The account each read of a run was pinned to.
    accounts: Arc<Mutex<Vec<Option<String>>>>,
}

fn account() -> Option<String> {
    caller()
        .verified_credential
        .map(|credential| credential.identity.account_id.clone())
}

impl ReviewGuidePullRequests for PullRequests {
    fn detail<'a>(&'a self, _: &'a Value) -> BoxFuture<'a, Read<Value>> {
        let detail = json!({
            "provider": "github",
            "number": 7,
            "title": "Add the feature",
            "body": "Adds the feature.",
            "baseBranch": "stack-base",
            "headBranch": "feature",
            "headSha": self.head_sha,
        });
        Box::pin(async move { Ok(detail) })
    }

    fn activity<'a>(&'a self, _: &'a Value) -> BoxFuture<'a, Read<Value>> {
        Box::pin(async move {
            lock(&self.accounts).push(account());
            Ok(json!({
                "comments": [],
                "commentCount": 0,
                "commentsTruncated": false,
                "reviewThreads": [],
                "commits": [],
            }))
        })
    }

    fn stack<'a>(&'a self, _: &'a Value) -> BoxFuture<'a, Read<Value>> {
        Box::pin(async move { Ok(self.stack.clone()) })
    }

    fn invalidate<'a>(&'a self, _: &'a Value) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

struct Shells(Value);

impl ProjectShells for Shells {
    fn list_shells(&self, _: Option<Vec<String>>) -> BoxFuture<'static, Result<Vec<Value>, Value>> {
        let shell = self.0.clone();
        Box::pin(async move { Ok(vec![shell]) })
    }

    fn get_shell(&self, _: String) -> BoxFuture<'static, Result<Option<Value>, Value>> {
        let shell = self.0.clone();
        Box::pin(async move { Ok(Some(shell)) })
    }
}

/// The real driver, keeping what each fetch asked for.
struct RecordingGit {
    driver: GitDriver,
    fetched: Arc<Mutex<Vec<String>>>,
}

impl ReviewGuideGit for RecordingGit {
    fn execute(&self, call: GitCall) -> BoxFuture<'_, Result<String, Value>> {
        if call.args[0] == "fetch" {
            lock(&self.fetched).push(call.args.last().unwrap().clone());
        }
        self.driver.execute(call)
    }

    fn remove_worktree<'a>(
        &'a self,
        cwd: &'a str,
        path: &'a str,
    ) -> BoxFuture<'a, Result<(), Value>> {
        self.driver.remove_worktree(cwd, path)
    }
}

pub struct SqliteReviewGuides(pub Mutex<Connection>);

impl ReviewGuideStore for SqliteReviewGuides {
    fn get(&self, key: &ThreadPullRequestKey) -> BoxFuture<'_, Stored<Option<Value>>> {
        let found = PullRequestReviewGuideRepository::new(&lock(&self.0)).get(key);
        Box::pin(std::future::ready(found))
    }

    fn put(&self, key: &ThreadPullRequestKey, guide: &Value) -> BoxFuture<'_, Stored<()>> {
        let stored = PullRequestReviewGuideRepository::new(&lock(&self.0)).put(key, guide);
        Box::pin(std::future::ready(stored))
    }
}

struct Setup {
    workspace: String,
    head_sha: String,
    identity: Value,
    enabled: bool,
}

struct Harness {
    service: PullRequestReviewGuideService,
    fetched: Arc<Mutex<Vec<String>>>,
    accounts: Arc<Mutex<Vec<Option<String>>>>,
}

impl Harness {
    /// `watchRuns.settled`.
    async fn settled(&self, input: &Value) -> Value {
        self.service.settle().await;
        self.service.get(input).await.unwrap()
    }
}

impl Repositories {
    fn setup(&self) -> Setup {
        Setup {
            workspace: self.workspace.clone(),
            head_sha: self.head_sha.clone(),
            identity: acme_app(&self.remote),
            enabled: true,
        }
    }

    fn stack(&self, head_sha: &str) -> Value {
        json!({
            "id": "stack",
            "number": 1,
            "url": "https://example.com/stack/1",
            "base": "main",
            "layers": [
                { "number": 6, "title": "Lower", "headSha": self.lower_sha,
                  "headBranch": "stack-base", "state": "open" },
                { "number": 7, "title": "Add the feature", "headSha": head_sha,
                  "headBranch": "feature", "state": "open" },
                { "number": 8, "title": "Upper", "headSha": &self.upper_sha[..12],
                  "headBranch": "upper", "state": "open" },
                { "number": 9, "title": "Unpushed", "headSha": "f".repeat(40),
                  "headBranch": "gone", "state": "open" },
            ],
        })
    }

    /// `makeLayer`.
    fn build(&self, setup: Setup, generate: GenerateReviewGuide) -> Harness {
        let connection = Connection::open_in_memory().unwrap();
        // Migration 061_PullRequestReviewGuides.ts.
        connection
            .execute_batch(
                "CREATE TABLE pull_request_review_guides (
                    host TEXT NOT NULL,
                    repository TEXT NOT NULL,
                    number INTEGER NOT NULL,
                    guide_json TEXT NOT NULL,
                    PRIMARY KEY (host, repository, number)
                ) WITHOUT ROWID",
            )
            .unwrap();
        let fetched = Arc::new(Mutex::default());
        let accounts = Arc::new(Mutex::default());
        let plan = ReviewGuidePlan {
            enabled: setup.enabled,
            instructions: String::new(),
            model_selection: ModelSelection {
                instance_id: "codex".to_owned(),
                model: "gpt-6-luna".to_owned(),
                options: None,
            },
        };
        let service = make(PullRequestReviewGuideDependencies {
            pull_requests: Arc::new(PullRequests {
                stack: self.stack(&setup.head_sha),
                head_sha: setup.head_sha,
                accounts: Arc::clone(&accounts),
            }),
            guides: Arc::new(SqliteReviewGuides(Mutex::new(connection))),
            projects: Arc::new(Shells(json!({
                "id": "project-1",
                "workspaceRoot": setup.workspace,
                "repositoryIdentity": setup.identity,
            }))),
            definitions: Arc::new(built_in_source_control_definitions().unwrap()),
            get_plan: Arc::new(move |_| Box::pin(std::future::ready(Ok(plan.clone())))),
            generate_review_guide: generate,
            git: Arc::new(RecordingGit {
                driver: GitDriver("git".to_owned()),
                fetched: Arc::clone(&fetched),
            }),
            worktrees_dir: format!("{}/worktrees", self.root),
            clock: Arc::new(|| 1_767_225_600_000),
        });
        Harness {
            service,
            fetched,
            accounts,
        }
    }

    /// Nothing of a run stays in the workspace or the worktrees folder.
    async fn assert_released(&self) {
        let refs = git(&self.workspace, &["for-each-ref", "refs/t3"]).await;
        assert_eq!(refs, "");
        let worktrees = git(&self.workspace, &["worktree", "list", "--porcelain"]).await;
        assert_eq!(worktrees.matches("worktree ").count(), 1, "{worktrees}");
        let left = fs::read_dir(format!("{}/worktrees", self.root)).unwrap();
        assert_eq!(left.count(), 0);
    }
}

fn answers(answer: Value) -> GenerateReviewGuide {
    Arc::new(move |_| Box::pin(std::future::ready(Ok(answer.clone()))))
}

/// A model that notes each request it gets.
fn observes(seen: &Arc<Mutex<Vec<ReviewGuideGeneration>>>) -> GenerateReviewGuide {
    let seen = Arc::clone(seen);
    Arc::new(move |generation| {
        lock(&seen).push(generation);
        Box::pin(std::future::ready(Ok(json!({ "stops": [] }))))
    })
}

#[derive(Clone, Copy)]
enum Shadow {
    Branch,
    Tag,
    None,
}

/// `refuses to write a guide for $name`, through `startSingleBranchRun`.
async fn refuses(
    reported_head: impl Fn(&Repositories) -> String,
    shadow: Shadow,
    expected: &[&str],
) {
    let repositories = make_repositories().await;
    let workspace = format!("{}/single-branch", repositories.root);
    git(
        &repositories.root,
        &[
            "clone",
            "--quiet",
            "--no-local",
            "--single-branch",
            "--branch",
            "main",
            &repositories.remote,
            &workspace,
        ],
    )
    .await;
    git(&workspace, &["fetch", "--quiet", "origin", "feature"]).await;
    let short = &repositories.head_sha[..12];
    match shadow {
        Shadow::Branch => git(&workspace, &["branch", short, "HEAD"]).await,
        Shadow::Tag => git(&workspace, &["tag", short, "HEAD"]).await,
        Shadow::None => String::new(),
    };
    let mut identity = acme_app(&repositories.remote);
    identity["canonicalKey"] = json!("github.com/acme/refused-head");
    identity["displayName"] = json!("acme/refused-head");
    identity["name"] = json!("refused-head");
    let seen = Arc::new(Mutex::default());
    let harness = repositories.build(
        Setup {
            workspace,
            head_sha: reported_head(&repositories),
            identity,
            enabled: true,
        },
        observes(&seen),
    );
    let mut input = reference();
    input["repository"] = json!("acme/refused-head");
    harness.service.generate(&input).await.unwrap();
    let result = harness.settled(&input).await;
    assert_eq!(result["guide"], Value::Null, "a guide was written");
    assert_eq!(result["run"]["_tag"], "Failed");
    let detail = result["run"]["detail"].as_str().unwrap();
    for part in expected {
        assert!(detail.contains(part), "{detail}");
    }
    // Only the host's own head ref is tried.
    assert!(!detail.contains("refs/merge-requests/"), "{detail}");
    assert!(lock(&seen).is_empty());
    assert!(
        !lock(&harness.fetched)
            .iter()
            .any(|refspec| refspec.starts_with('-'))
    );
    assert!(!Path::new(&format!("{}/injected", repositories.root)).exists());
}

// PullRequestReviewGuideService.test.ts:357
#[tokio::test]
async fn refuses_a_branch_named_like_the_short_head() {
    let head = |repositories: &Repositories| repositories.head_sha[..12].to_owned();
    refuses(
        head,
        Shadow::Branch,
        &["a branch or tag rather than the commit"],
    )
    .await;
}

// PullRequestReviewGuideService.test.ts:357
#[tokio::test]
async fn refuses_a_tag_named_like_the_short_head() {
    let head = |repositories: &Repositories| repositories.head_sha[..12].to_owned();
    refuses(
        head,
        Shadow::Tag,
        &["a branch or tag rather than the commit"],
    )
    .await;
}

// PullRequestReviewGuideService.test.ts:357
#[tokio::test]
async fn refuses_a_head_that_is_not_a_commit_hash() {
    let head =
        |repositories: &Repositories| format!("--upload-pack=touch {}/injected", repositories.root);
    refuses(head, Shadow::None, &["not a commit hash"]).await;
}

// PullRequestReviewGuideService.test.ts:357
#[tokio::test]
async fn refuses_a_head_no_source_has() {
    refuses(
        |_| "e".repeat(40),
        Shadow::None,
        &[
            "local objects:",
            "the commit:",
            "branch feature:",
            "refs/pull/7/head:",
        ],
    )
    .await;
}

async fn measures_through_the_renamed_remote(configured: bool) {
    let repositories = make_repositories().await;
    let workspace = repositories.workspace.as_str();
    let fork = format!("{}/fork", repositories.root);
    git(
        &repositories.root,
        &["clone", "--quiet", &repositories.remote, &fork],
    )
    .await;
    git(&fork, &["branch", "stack-base", "main~1"]).await;
    // The cached identity still names origin, which now belongs to the stale fork.
    git(workspace, &["remote", "rename", "origin", "upstream"]).await;
    git(workspace, &["remote", "add", "origin", &fork]).await;
    let rewrite = format!("url.{}.insteadOf", repositories.remote);
    git(workspace, &["config", &rewrite, "review-upstream:"]).await;
    git(
        workspace,
        &["remote", "set-url", "upstream", "review-upstream:"],
    )
    .await;
    let mut setup = repositories.setup();
    if configured {
        setup.identity = acme_app("review-upstream:");
    }
    let changed = Arc::new(Mutex::new(String::new()));
    let generate: GenerateReviewGuide = {
        let changed = Arc::clone(&changed);
        Arc::new(move |generation| {
            let changed = Arc::clone(&changed);
            Box::pin(async move {
                let range = format!("{}...HEAD", generation.prompt.base_commit);
                let names = git(&generation.cwd, &["diff", "--name-only", &range]).await;
                *lock(&changed) = names;
                Ok(json!({ "stops": [] }))
            })
        })
    };
    let harness = repositories.build(setup, generate);
    harness.service.generate(&reference()).await.unwrap();
    let result = harness.settled(&reference()).await;
    assert_eq!(*lock(&changed), "feature.txt", "{result}");
    assert_eq!(result["guide"]["headSha"], repositories.head_sha.as_str());
    assert_eq!(
        result["guide"]["stops"][0]["files"],
        json!([{ "path": "feature.txt" }])
    );
}

// PullRequestReviewGuideService.test.ts:411
#[tokio::test]
async fn measures_through_the_renamed_remote_matched_by_its_rewritten_url() {
    measures_through_the_renamed_remote(false).await;
}

// PullRequestReviewGuideService.test.ts:411
#[tokio::test]
async fn measures_through_the_renamed_remote_matched_by_its_configured_url() {
    measures_through_the_renamed_remote(true).await;
}

// PullRequestReviewGuideService.test.ts:463
#[tokio::test]
async fn keeps_excerpts_despite_the_checkouts_diff_driver_and_a_failing_hook() {
    let repositories = make_repositories().await;
    let workspace = repositories.workspace.as_str();
    fs::create_dir_all(format!("{workspace}/.git/info")).unwrap();
    fs::write(
        format!("{workspace}/.git/info/attributes"),
        "feature.txt diff=blank\n",
    )
    .unwrap();
    git(workspace, &["config", "diff.blank.textconv", "true"]).await;
    fs::create_dir_all(format!("{workspace}/.git/hooks")).unwrap();
    let hook = format!("{workspace}/.git/hooks/post-checkout");
    fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let excerpt =
        json!({ "path": "feature.txt", "side": "new", "start": 1, "end": 3, "caption": "" });
    let harness = repositories.build(
        repositories.setup(),
        answers(json!({ "stops": [{
            "title": "The feature",
            "summary": "The change.",
            "attention": null,
            "excerpts": [excerpt],
            "files": [],
            "notes": [],
            "questions": [],
        }] })),
    );
    harness.service.generate(&reference()).await.unwrap();
    let result = harness.settled(&reference()).await;
    assert_eq!(result["run"], Value::Null);
    assert_eq!(result["guide"]["stops"][0]["excerpts"], json!([excerpt]));
}

// PullRequestReviewGuideService.test.ts:511
#[tokio::test]
async fn refuses_generation_when_the_verified_remote_disappeared() {
    let repositories = make_repositories().await;
    let fork = format!("{}/fork", repositories.root);
    git(
        &repositories.root,
        &["clone", "--quiet", &repositories.remote, &fork],
    )
    .await;
    git(&fork, &["branch", "stack-base", &repositories.lower_sha]).await;
    git(
        &repositories.workspace,
        &["remote", "set-url", "origin", &fork],
    )
    .await;
    let seen = Arc::new(Mutex::default());
    let harness = repositories.build(repositories.setup(), observes(&seen));
    let before = harness.service.get(&reference()).await.unwrap();
    harness.service.generate(&reference()).await.unwrap();
    let result = harness.settled(&reference()).await;
    assert_eq!(result["run"]["_tag"], "Failed");
    let detail = result["run"]["detail"].as_str().unwrap();
    assert!(
        detail.contains("no longer has a remote for the pull request's repository"),
        "{detail}"
    );
    assert_eq!(result["guide"], before["guide"]);
    assert_eq!(result["guide"], Value::Null);
    assert!(lock(&seen).is_empty());
}

// PullRequestReviewGuideService.test.ts:563
#[tokio::test]
async fn writes_a_guide_on_a_fork_whose_canonical_key_is_its_upstream() {
    let repositories = make_repositories().await;
    let parent = format!("{}/parent", repositories.root);
    git(
        &repositories.root,
        &["clone", "--quiet", "--bare", &repositories.remote, &parent],
    )
    .await;
    git(
        &repositories.workspace,
        &["remote", "add", "upstream", &parent],
    )
    .await;
    let mut setup = repositories.setup();
    setup.identity = json!({
        "canonicalKey": "github.com/parent/app",
        "locator": { "source": "git-remote", "remoteName": "upstream", "remoteUrl": parent },
        "provider": "github",
        "displayName": "parent/app",
        "owner": "parent",
        "name": "app",
        "origin": { "canonicalKey": "github.com/acme/app", "remoteUrl": repositories.remote },
    });
    let harness = repositories.build(setup, answers(json!({ "stops": [] })));
    harness.service.generate(&reference()).await.unwrap();
    let result = harness.settled(&reference()).await;
    assert_eq!(result["run"], Value::Null);
    assert_eq!(result["guide"]["headSha"], repositories.head_sha.as_str());
}

// PullRequestReviewGuideService.test.ts:598
#[tokio::test]
async fn refuses_a_repository_the_project_is_not_a_checkout_of() {
    let repositories = make_repositories().await;
    let mut setup = repositories.setup();
    setup.identity["canonicalKey"] = json!("github.com/acme/other");
    setup.identity["displayName"] = json!("acme/other");
    setup.identity["name"] = json!("other");
    let harness = repositories.build(
        setup,
        Arc::new(|_| panic!("a guide must not be written from another repository's checkout")),
    );
    let error = harness.service.generate(&reference()).await.unwrap_err();
    assert_eq!(error["_tag"], "PullRequestOperationError");
    assert_eq!(error["operation"], "generateReviewGuide");
    assert!(
        error["detail"]
            .as_str()
            .unwrap()
            .contains("in another repository")
    );
}

#[tokio::test]
async fn refuses_while_guides_are_off() {
    let repositories = make_repositories().await;
    let mut setup = repositories.setup();
    setup.enabled = false;
    let harness = repositories.build(setup, answers(json!({ "stops": [] })));
    let error = harness.service.generate(&reference()).await.unwrap_err();
    assert_eq!(
        error,
        json!({
            "_tag": "PullRequestOperationError",
            "operation": "generateReviewGuide",
            "detail": "Review guides are off. Turn them on in Settings → Source control & issues.",
        })
    );
}

#[tokio::test]
async fn describes_the_stack_and_leaves_nothing_behind() {
    let repositories = make_repositories().await;
    let seen = Arc::new(Mutex::default());
    let harness = repositories.build(repositories.setup(), observes(&seen));
    harness.service.generate(&reference()).await.unwrap();
    let result = harness.settled(&reference()).await;
    assert_eq!(result["run"], Value::Null);
    let layer = |number, title: &str, head_sha: Option<&String>| ReviewGuideStackLayer {
        number,
        title: Some(title.to_owned()),
        head_sha: head_sha.cloned(),
        state: "open".to_owned(),
    };
    {
        let seen = lock(&seen);
        assert_eq!(
            seen[0].prompt.stack,
            Some(vec![
                layer(6, "Lower", Some(&repositories.lower_sha)),
                layer(7, "Add the feature", Some(&repositories.head_sha)),
                layer(8, "Upper", Some(&repositories.upper_sha)),
                layer(9, "Unpushed", None),
            ])
        );
        assert_eq!(seen[0].prompt.base_commit, repositories.lower_sha);
        assert_eq!(seen[0].project_cwd, repositories.workspace);
    }
    repositories.assert_released().await;
}

#[tokio::test]
async fn a_second_request_for_the_same_head_joins_the_run_and_closing_interrupts_it() {
    let repositories = make_repositories().await;
    let asked = Arc::new(tokio::sync::Notify::new());
    let generate: GenerateReviewGuide = {
        let asked = Arc::clone(&asked);
        Arc::new(move |_| {
            asked.notify_one();
            Box::pin(std::future::pending())
        })
    };
    let harness = repositories.build(repositories.setup(), generate);
    let first = harness.service.generate(&reference()).await.unwrap();
    assert_eq!(first["started"], true);
    assert_eq!(
        first["run"],
        json!({
            "_tag": "Running",
            "headSha": repositories.head_sha,
            "startedAt": "2026-01-01T00:00:00.000Z",
        })
    );
    let second = harness.service.generate(&reference()).await.unwrap();
    assert_eq!(second["started"], false);
    assert_eq!(second["run"], first["run"]);
    asked.notified().await;
    harness.service.close().await;
    let result = harness.service.get(&reference()).await.unwrap();
    assert_eq!(result["run"], Value::Null);
    assert_eq!(result["guide"], Value::Null);
    repositories.assert_released().await;
}

#[tokio::test]
async fn a_model_failure_or_panic_is_the_runs_detail() {
    let repositories = make_repositories().await;
    let fails: GenerateReviewGuide = Arc::new(|_| {
        Box::pin(std::future::ready(Err(TextGenerationError {
            operation: "generateReviewGuide".to_owned(),
            detail: "No model is ready.".to_owned(),
            cause: None,
        })))
    });
    let panics: GenerateReviewGuide = Arc::new(|_| Box::pin(async { panic!("defect") }));
    for (generate, detail) in [(fails, "No model is ready."), (panics, UNWRITTEN)] {
        let harness = repositories.build(repositories.setup(), generate);
        harness.service.generate(&reference()).await.unwrap();
        let result = harness.settled(&reference()).await;
        assert_eq!(
            result["run"],
            json!({
                "_tag": "Failed",
                "headSha": repositories.head_sha,
                "failedAt": "2026-01-01T00:00:00.000Z",
                "detail": detail,
            })
        );
        repositories.assert_released().await;
    }
}

#[tokio::test]
async fn a_run_keeps_the_verified_account_of_its_request() {
    let repositories = make_repositories().await;
    let harness = repositories.build(repositories.setup(), answers(json!({ "stops": [] })));
    let context = CallerContext {
        verified_credential: Some(Arc::new(VerifiedCredential {
            identity: VerifiedCredentialIdentity {
                account_id: "42".to_owned(),
                viewer: "ann".to_owned(),
                credential_fingerprint: "fingerprint".to_owned(),
            },
            credential_scope: "fingerprint".to_owned(),
            context: None,
        })),
        ..CallerContext::default()
    };
    with_caller(context, harness.service.generate(&reference()))
        .await
        .unwrap();
    harness.service.settle().await;
    assert_eq!(*lock(&harness.accounts), [Some("42".to_owned())]);
}
