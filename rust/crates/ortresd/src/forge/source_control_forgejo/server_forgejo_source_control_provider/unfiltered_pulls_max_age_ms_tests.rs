#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

use futures::future::ready;
use pretty_assertions::assert_eq;

use super::*;
use crate::forge::source_control_forgejo::server_forgejo_cli::ForgejoKeysConfig;
use crate::server_source_control_host::{SourceControlGitOutput, SourceControlGitRemoteBranch};
use crate::server_source_control_provider::{
    RepositoryIdentityLocator, SourceControlProviderInfo, SourceControlRefSelector,
    user_facing_source_control_detail,
};

pub(in crate::forge::source_control_forgejo) fn output(
    stdout: impl Into<String>,
) -> SourceControlProcessOutput {
    exited(stdout, 0)
}

fn exited(stdout: impl Into<String>, exit_code: i64) -> SourceControlProcessOutput {
    SourceControlProcessOutput {
        exit_code: json!(exit_code),
        stdout: stdout.into(),
        stderr: String::new(),
        stdout_truncated: false,
        stderr_truncated: false,
        stdout_invalid_utf8: None,
        stderr_invalid_utf8: None,
    }
}

type Answer = Result<Value, ForgejoCliError>;

/// `Layer.mock(ForgejoCli)`: every API answer comes from `api`.
struct MockCli {
    repo: ForgejoRepository,
    api: Box<dyn Fn(&ForgejoApiInput) -> Answer + Send + Sync>,
    executed: Mutex<Vec<Vec<String>>>,
}

fn repo(command: Option<&str>) -> ForgejoRepository {
    ForgejoRepository {
        command: command.map(str::to_string),
        login: "work".to_string(),
        user: None,
        repository: "maria/project".to_string(),
        base_url: "https://forgejo.test".to_string(),
    }
}

fn mock(api: impl Fn(&ForgejoApiInput) -> Answer + Send + Sync + 'static) -> Arc<MockCli> {
    mock_as(repo(None), api)
}

fn mock_as(
    repo: ForgejoRepository,
    api: impl Fn(&ForgejoApiInput) -> Answer + Send + Sync + 'static,
) -> Arc<MockCli> {
    Arc::new(MockCli {
        repo,
        api: Box::new(api),
        executed: Mutex::default(),
    })
}

impl ForgejoCliService for MockCli {
    fn resolve_repository(&self, _target: ForgejoTarget) -> CliFuture<ForgejoRepository> {
        Box::pin(ready(Ok(self.repo.clone())))
    }

    fn api(
        &self,
        input: ForgejoApiInput,
        _context: Option<SourceControlProviderContext>,
    ) -> CliFuture<SourceControlProcessOutput> {
        Box::pin(ready(
            (self.api)(&input).map(|value| output(value.to_string())),
        ))
    }

    fn execute(&self, input: ForgejoExecuteInput) -> CliFuture<SourceControlProcessOutput> {
        self.executed.lock().unwrap().push(input.args);
        Box::pin(ready(Ok(output(""))))
    }
}

fn no_process() -> ProcessRun {
    Arc::new(|input| panic!("unexpected process {}", input.command))
}

fn provider_at(cli: Arc<dyn ForgejoCliService>, clock: Clock) -> ForgejoSourceControlProvider {
    make_with(
        cli,
        Arc::new(|operation, _, _, _, _| panic!("unexpected git {operation}")),
        no_process(),
        clock,
    )
}

fn provider(cli: Arc<dyn ForgejoCliService>) -> ForgejoSourceControlProvider {
    provider_at(cli, Arc::new(|| 0))
}

fn not_found() -> ForgejoCliError {
    ForgejoCliError::new(
        "gt",
        "/repo",
        "Forgejo API request failed (HTTP 404): Not Found",
    )
    .with_http_status(404)
}

fn page_of(path: &str) -> usize {
    let (_, page) = path.rsplit_once("page=").unwrap();
    page.parse().unwrap()
}

fn list(head_selector: &str, state: &str) -> ListChangeRequestsInput {
    ListChangeRequestsInput {
        cwd: "/repo".to_string(),
        head_selector: head_selector.to_string(),
        state: state.to_string(),
        ..Default::default()
    }
}

fn context(remote_url: &str, kind: &str, base_url: &str) -> SourceControlProviderContext {
    SourceControlProviderContext {
        provider: SourceControlProviderInfo {
            kind: kind.to_string(),
            name: "Forgejo / Gitea".to_string(),
            base_url: base_url.to_string(),
        },
        remote_name: "origin".to_string(),
        remote_url: remote_url.to_string(),
        requested_host: None,
    }
}

pub(in crate::forge::source_control_forgejo) type RunProcess =
    dyn Fn(SourceControlProcessInput) -> SourceControlProcessOutput + Send + Sync;

/// A host that runs processes and nothing else.
pub(in crate::forge::source_control_forgejo) struct ProcessHost(
    pub(in crate::forge::source_control_forgejo) Box<RunProcess>,
);

type HostFuture<'a, T> = std::pin::Pin<Box<dyn Future<Output = Result<T, Value>> + Send + 'a>>;

fn unused<T: Send + 'static>() -> HostFuture<'static, T> {
    Box::pin(ready(Err(json!("not provided by this test"))))
}

impl SourceControlHost for ProcessHost {
    fn get(&self) -> HostFuture<'_, Value> {
        unused()
    }
    fn get_with_secrets(&self, _: String) -> HostFuture<'_, Value> {
        unused()
    }
    fn update(&self, _: Value) -> HostFuture<'_, Value> {
        unused()
    }
    fn run(&self, input: SourceControlProcessInput) -> HostFuture<'_, SourceControlProcessOutput> {
        Box::pin(ready(Ok((self.0)(input))))
    }
    fn execute(
        &self,
        _: String,
        _: String,
        _: Vec<String>,
        _: Option<usize>,
        _: Option<bool>,
    ) -> HostFuture<'_, SourceControlGitOutput> {
        unused()
    }
    fn resolve_commit(&self, _: String, _: String) -> HostFuture<'_, String> {
        unused()
    }
    fn remotes(&self, _: String) -> HostFuture<'_, HostFuture<'static, Value>> {
        unused()
    }
    fn read_config_value(&self, _: String, _: String) -> HostFuture<'_, Option<String>> {
        unused()
    }
    fn resolve_primary_remote_name(&self, _: String) -> HostFuture<'_, String> {
        unused()
    }
    fn ensure_remote(&self, _: String, _: String, _: String) -> HostFuture<'_, String> {
        unused()
    }
    fn list_local_branch_names(&self, _: String) -> HostFuture<'_, Vec<String>> {
        unused()
    }
    fn fetch_remote_branch(
        &self,
        _: SourceControlGitRemoteBranch,
        _: String,
    ) -> HostFuture<'_, ()> {
        unused()
    }
    fn fetch_remote_tracking_branch(&self, _: SourceControlGitRemoteBranch) -> HostFuture<'_, ()> {
        unused()
    }
    fn set_branch_upstream(
        &self,
        _: SourceControlGitRemoteBranch,
        _: String,
    ) -> HostFuture<'_, ()> {
        unused()
    }
    fn create_branch(&self, _: String, _: String, _: String) -> HostFuture<'_, ()> {
        unused()
    }
    fn write_config_value(&self, _: String, _: String, _: String) -> HostFuture<'_, ()> {
        unused()
    }
    fn switch_ref(&self, _: Value) -> HostFuture<'_, Value> {
        unused()
    }
}

/// The real CLI over a fake process, reading its keys below `folder` on every platform.
pub(in crate::forge::source_control_forgejo) fn live_cli(
    folder: &std::path::Path,
    run: Box<RunProcess>,
) -> LiveForgejoCli {
    let mut cli = ForgejoCli::make(
        Arc::new(ProcessHost(run)),
        ForgejoKeysConfig {
            data_home: Some(folder.to_str().unwrap().to_string()),
            app_data: None,
        },
    );
    cli.platform = "linux".to_string();
    cli.home = folder.to_str().unwrap().to_string();
    LiveForgejoCli {
        cli: Arc::new(cli),
        auth_lock: Arc::default(),
    }
}

/// `fj` requests go out over HTTPS, so this answers them after the real CLI picked the server.
struct AnsweredCli {
    live: LiveForgejoCli,
    urls: Arc<Mutex<Vec<String>>>,
    answer: Value,
}

impl ForgejoCliService for AnsweredCli {
    fn resolve_repository(&self, target: ForgejoTarget) -> CliFuture<ForgejoRepository> {
        self.live.resolve_repository(target)
    }

    fn api(
        &self,
        input: ForgejoApiInput,
        context: Option<SourceControlProviderContext>,
    ) -> CliFuture<SourceControlProcessOutput> {
        let resolved = self.live.resolve_repository(ForgejoTarget {
            repository: input.base,
            context,
        });
        let (urls, answer) = (Arc::clone(&self.urls), self.answer.to_string());
        Box::pin(async move {
            let base_url = resolved.await?.base_url;
            let url = format!("{base_url}/api/v1/{}", input.path);
            urls.lock().unwrap().push(url);
            Ok(output(answer))
        })
    }

    fn execute(&self, input: ForgejoExecuteInput) -> CliFuture<SourceControlProcessOutput> {
        self.live.execute(input)
    }
}

#[tokio::test]
async fn reads_clone_urls_on_the_given_host_rather_than_the_checkouts() {
    let folder = tempfile::tempdir().unwrap();
    std::fs::create_dir(folder.path().join("forgejo-cli")).unwrap();
    std::fs::write(
        folder.path().join("forgejo-cli").join("keys.json"),
        json!({ "hosts": {
            "forgejo.test": { "type": "Application", "token": "test-token" },
            "code.example": { "type": "Application", "token": "other-token" },
        } })
        .to_string(),
    )
    .unwrap();
    let live = live_cli(
        folder.path(),
        Box::new(|input| {
            if input.command == "git" {
                assert_eq!(input.args, ["remote", "-v"]);
                // The checkout is on another Forgejo server with a same-named repository.
                return output("origin\thttps://code.example/maria/project.git (fetch)");
            }
            assert_eq!(input.command, "fj");
            assert_eq!(input.args, ["--host", "https://forgejo.test", "whoami"]);
            output("")
        }),
    );
    let urls = Arc::default();
    let cli = AnsweredCli {
        live,
        urls: Arc::clone(&urls),
        answer: json!({
            "full_name": "maria/project",
            "clone_url": "https://forgejo.test/maria/project.git",
            "ssh_url": "git@forgejo.test:maria/project.git",
        }),
    };
    let clone_urls = provider(Arc::new(cli))
        .get_repository_clone_urls(GetRepositoryCloneUrlsInput {
            cwd: "/repo".to_string(),
            repository: "maria/project".to_string(),
            host: Some("forgejo.test".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(clone_urls.url, "https://forgejo.test/maria/project.git");
    assert_eq!(
        *urls.lock().unwrap(),
        ["https://forgejo.test/api/v1/repos/maria/project"]
    );
}

fn unasked_cli() -> Arc<MockCli> {
    mock(|input| panic!("unexpected request {}", input.path))
}

fn served(base_url: &str) -> Arc<ResolveContext> {
    let served = context("", "forgejo", base_url);
    Arc::new(move |_, _| Box::pin(ready(Ok(Some(served.clone())))))
}

fn identity(remote_url: &str, provider: Option<&str>) -> RepositoryIdentity {
    RepositoryIdentity {
        canonical_key: "forge.test/team/repo".to_string(),
        locator: RepositoryIdentityLocator {
            source: "git-remote".to_string(),
            remote_name: "origin".to_string(),
            remote_url: remote_url.to_string(),
        },
        root_path: Some("/repo".to_string()),
        provider: provider.map(str::to_string),
        ..Default::default()
    }
}

#[tokio::test]
async fn gives_forgejo_identities_the_browser_url_of_the_login_that_serves_them() {
    let provider = provider(unasked_cli());
    let mounted = identity("http://forge.test:3000/git/team/repo.git", None);
    assert_eq!(
        provider
            .refine_repository_identity(mounted.clone(), served("http://forge.test:3000/git/"))
            .await
            .unwrap(),
        RepositoryIdentity {
            provider: Some("forgejo".to_string()),
            web_url: Some("http://forge.test:3000/git/team/repo".to_string()),
            ..mounted
        }
    );
    assert_eq!(
        provider
            .refine_repository_identity(
                identity("ssh://git@ssh.forge.test/team/repo.git", None),
                served("http://forge.test:3000/git"),
            )
            .await
            .unwrap()
            .web_url
            .as_deref(),
        Some("http://forge.test:3000/git/team/repo")
    );
    let github = identity("https://github.com/team/repo.git", Some("github"));
    assert_eq!(
        provider
            .refine_repository_identity(github.clone(), Arc::new(|_, _| panic!("not asked")))
            .await
            .unwrap(),
        github
    );
    let unserved = identity("http://forge.test:3000/team/repo.git", None);
    let asked: Arc<Mutex<Vec<SourceControlProviderInfo>>> = Arc::default();
    let recorded = Arc::clone(&asked);
    assert_eq!(
        provider
            .refine_repository_identity(
                unserved.clone(),
                Arc::new(move |_, context| {
                    recorded.lock().unwrap().push(context.provider.clone());
                    Box::pin(ready(Ok(None)))
                }),
            )
            .await
            .unwrap(),
        unserved
    );
    // Other callers name the host, so the registry caches one verdict per remote.
    assert_eq!(
        *asked.lock().unwrap(),
        [SourceControlProviderInfo {
            kind: "unknown".to_string(),
            name: "forge.test:3000".to_string(),
            base_url: "https://forge.test:3000".to_string(),
        }]
    );
}

#[tokio::test]
async fn names_the_web_server_behind_an_ssh_alias_from_the_login_that_serves_it() {
    let provider = provider(unasked_cli());
    let asking = |remote_url: &str| SourceControlProviderContext {
        requested_host: Some("forge.test:3000".to_string()),
        ..context(remote_url, "forgejo", "https://ssh.forge.test")
    };
    let asked: Arc<Mutex<Vec<Option<String>>>> = Arc::default();
    let recorded = Arc::clone(&asked);
    let host = provider
        .resolve_remote_web_host(
            "/repo".to_string(),
            asking("git@ssh.forge.test:team/repo.git"),
            Arc::new(move |_, asked| {
                recorded.lock().unwrap().push(asked.requested_host.clone());
                assert_eq!(asked.provider.kind, "unknown");
                let served = context("", "forgejo", "http://forge.test:3000/git");
                Box::pin(ready(Ok(Some(served))))
            }),
        )
        .await;
    assert_eq!(host, Ok(Some("forge.test:3000".to_string())));
    assert_eq!(
        *asked.lock().unwrap(),
        [Some("forge.test:3000".to_string())]
    );
    let host = provider
        .resolve_remote_web_host(
            "/repo".to_string(),
            asking("https://forge.test:3000/team/repo.git"),
            Arc::new(|_, _| panic!("an HTTP remote names its own web host")),
        )
        .await;
    assert_eq!(host, Ok(None));
    let host = provider
        .resolve_remote_web_host(
            "/repo".to_string(),
            asking("git@ssh.forge.test:team/repo.git"),
            Arc::new(|_, _| Box::pin(ready(Ok(None)))),
        )
        .await;
    assert_eq!(host, Ok(None));
}

fn view_reference(number: i64, sha: &str) -> Value {
    json!({
        "number": number,
        "title": "Forgejo view reference",
        "html_url": "https://forgejo.test/maria/project/pulls/42",
        "state": "open",
        "merged": false,
        "base": { "ref": "main", "sha": "base", "repo": null },
        "head": { "ref": "feature", "sha": sha, "repo": null },
    })
}

#[tokio::test]
async fn loads_pull_request_references_from_files_and_commits_views() {
    let provider = provider(mock(|input| {
        assert_eq!(input.path, "repos/maria/project/pulls/42");
        Ok(view_reference(42, "head"))
    }));
    let get = |reference: &str| {
        provider.get_change_request(GetChangeRequestInput {
            cwd: "/repo".to_string(),
            context: None,
            reference: reference.to_string(),
        })
    };
    for reference in [
        "42",
        "#42",
        "https://forgejo.test/maria/project/pulls/42",
        "https://forgejo.test/maria/project/pulls/42/",
        "https://forgejo.test/maria/project/pulls/42/files?w=1#diff-1",
        "http://forgejo.test:3000/git/maria/project/pulls/42/commits",
    ] {
        let result = get(reference).await.unwrap();
        assert_eq!(result.number, 42);
        assert_eq!(result.title, "Forgejo view reference");
        assert_eq!(result.head_sha.as_deref(), Some("head"));
    }
    let error = get("https://forgejo.test/maria/project/pulls/42invalid/files")
        .await
        .unwrap_err();
    assert_eq!(error.operation, "getChangeRequest");
    assert_eq!(error.command.as_deref(), Some("gt"));
    assert_eq!(
        error.detail,
        "Specify a pull request number or Forgejo pull request URL."
    );
}

// Gitea ignores `head=` on the pull request list, so each page holds every branch's pull requests.
// The second lookup still asks for the front of the list: a pull request may have been opened.
#[tokio::test]
async fn reads_a_gitea_pull_request_list_at_most_once_for_branches_that_have_none() {
    let list_pages = Arc::new(AtomicUsize::new(0));
    let pages = Arc::clone(&list_pages);
    let provider = provider(mock(move |input| {
        if !input.path.starts_with("repos/maria/project/pulls?") {
            return Err(not_found());
        }
        pages.fetch_add(1, Ordering::SeqCst);
        let repo = json!({ "full_name": "maria/project", "owner": { "login": "maria" } });
        let page = page_of(&input.path);
        if page > 3 {
            return Ok(json!([]));
        }
        let first = 200 - (page - 1) * 50;
        Ok((0..50)
            .map(|index| {
                let number = first - index;
                json!({
                    "number": number,
                    "title": format!("PR {number}"),
                    "html_url": format!("https://forgejo.test/maria/project/pulls/{number}"),
                    "state": "open",
                    "merged": false,
                    "updated_at": format!("2026-10-12T00:0{}:{:02}Z", number / 60, number % 60),
                    "base": { "ref": "main", "label": "main", "sha": "base", "repo": repo },
                    "head": {
                        "ref": format!("feature-{number}"),
                        "label": format!("feature-{number}"),
                        "sha": "h",
                        "repo": repo,
                    },
                })
            })
            .collect())
    }));
    for head_selector in ["first-without-pr", "second-without-pr"] {
        let found = provider
            .list_change_requests(list(head_selector, "all"))
            .await;
        assert_eq!(found, Ok(vec![]));
    }
    assert!(list_pages.load(Ordering::SeqCst) <= 5);
}

fn numbered_pull(number: usize, updated_second: usize, head: &str, state: &str) -> Value {
    let repo = json!({ "full_name": "maria/project", "owner": { "login": "maria" } });
    let fork = json!({ "full_name": "alice/renamed", "owner": { "login": "alice" } });
    let (base, head_repo) = if number == 5 {
        ("release", &fork)
    } else {
        ("main", &repo)
    };
    json!({
        "number": number,
        "title": format!("PR {number}"),
        "html_url": format!("https://forgejo.test/maria/project/pulls/{number}"),
        "state": state,
        "merged": false,
        "updated_at": format!("2026-10-12T00:0{}:{:02}Z", updated_second / 60, updated_second % 60),
        "base": { "ref": base, "label": "main", "sha": "base", "repo": repo },
        "head": { "ref": head, "label": head, "sha": "h", "repo": head_repo },
    })
}

#[tokio::test]
async fn reads_only_the_changed_front_of_a_gitea_pull_request_list_it_has_read_before() {
    // Newest update first, as `sort=recentupdate` returns them. PR 5 sits on the last page.
    let pulls: Vec<Value> = (1..=120)
        .rev()
        .map(|number| match number {
            5 => numbered_pull(5, 5, "feature", "open"),
            _ => numbered_pull(number, number, &format!("other-{number}"), "open"),
        })
        .collect();
    let pulls = Arc::new(Mutex::new(pulls));
    // List pages read; a match is also read once by number before it is returned.
    let requests = Arc::new(AtomicUsize::new(0));
    let now = Arc::new(AtomicI64::new(0));
    let (listed, counted) = (Arc::clone(&pulls), Arc::clone(&requests));
    let cli = mock(move |input| {
        let pulls = listed.lock().unwrap();
        if let Some((_, number)) = input.path.rsplit_once("/pulls/") {
            let number: usize = number.parse().unwrap();
            let found = pulls.iter().find(|entry| entry["number"] == number);
            return found.cloned().ok_or_else(not_found);
        }
        counted.fetch_add(1, Ordering::SeqCst);
        let skipped = (page_of(&input.path) - 1) * 50;
        Ok(pulls.iter().skip(skipped).take(50).cloned().collect())
    });
    let clock = Arc::clone(&now);
    let provider = provider_at(cli, Arc::new(move || clock.load(Ordering::SeqCst)));
    let find = async |head_selector: &str| -> Vec<(u64, String)> {
        provider
            .list_change_requests(list(head_selector, "all"))
            .await
            .unwrap()
            .into_iter()
            .map(|found| (found.number, found.state))
            .collect()
    };
    let requests = || requests.load(Ordering::SeqCst);

    assert_eq!(find("alice:feature").await, [(5, "open".to_string())]);
    assert_eq!(requests(), 4);

    {
        let mut pulls = pulls.lock().unwrap();
        pulls.retain(|entry| entry["number"] != 5);
        pulls.insert(0, numbered_pull(5, 201, "feature", "closed"));
        pulls.insert(0, numbered_pull(121, 202, "later", "open"));
    }
    assert_eq!(find("later").await, [(121, "open".to_string())]);
    assert_eq!(find("alice:feature").await, [(5, "closed".to_string())]);
    assert_eq!(requests(), 6);

    // Deleting a pull request moves nothing in the list.
    pulls.lock().unwrap().retain(|entry| entry["number"] != 121);
    assert_eq!(find("later").await, []);
    assert_eq!(requests(), 7);

    pulls.lock().unwrap().retain(|entry| entry["number"] != 120);
    now.fetch_add(60 * 60_000, Ordering::SeqCst);
    assert_eq!(find("other-120").await, []);
    assert_eq!(requests(), 11);
}

#[tokio::test]
async fn finds_a_branchs_pull_request_on_gitea_when_a_page_of_the_full_list_exceeds_1_mb() {
    let folder = tempfile::tempdir().unwrap();
    let pull = |number: i64, head: &str, body: &str| {
        let repo = json!({ "full_name": "maria/project", "owner": { "login": "maria" } });
        json!({
            "number": number,
            "title": format!("PR {number}"),
            "body": body,
            "html_url": format!("http://forgejo.local:3000/maria/project/pulls/{number}"),
            "state": "closed",
            "merged": true,
            "updated_at": format!("2026-10-12T00:00:0{number}Z"),
            "base": { "ref": "main", "label": "main", "sha": "base", "repo": repo },
            "head": { "ref": head, "label": head, "sha": "h", "repo": repo },
        })
    };
    let pulls = [
        pull(2, "renovate", &"x".repeat(999_993)),
        pull(1, "feature", "small"),
    ];
    let cli = live_cli(
        folder.path(),
        Box::new(move |input| {
            if input.args[0] == "auth" {
                return output(
                    json!([{
                        "host": "http://forgejo.local:3000",
                        "user": "maria",
                        "active": true,
                        "credential_available": true,
                    }])
                    .to_string(),
                );
            }
            let url = input.args.last().unwrap();
            // Gitea ignores `head=`, so every list page holds every pull request.
            let stdout = match url.rsplit_once("/pulls/") {
                Some((_, number)) => pulls
                    .iter()
                    .find(|item| item["number"].as_u64() == number.parse().ok())
                    .unwrap()
                    .to_string(),
                None if page_of(url) == 1 => json!(pulls).to_string(),
                None => "[]".to_string(),
            };
            // VcsProcess truncates at 1,000,000 bytes unless a caller raises the cap.
            let max_bytes = input.max_output_bytes.unwrap_or(1_000_000);
            SourceControlProcessOutput {
                stderr: "HTTP/1.1 200 OK\n".to_string(),
                stdout_truncated: stdout.len() > max_bytes,
                ..output(&stdout[..stdout.len().min(max_bytes)])
            }
        }),
    );
    let found = provider(Arc::new(cli))
        .list_change_requests(ListChangeRequestsInput {
            context: Some(context(
                "http://forgejo.local:3000/maria/project.git",
                "forgejo",
                "http://forgejo.local:3000",
            )),
            ..list("feature", "all")
        })
        .await
        .unwrap();
    let numbers: Vec<u64> = found.iter().map(|item| item.number).collect();
    assert_eq!(numbers, [1]);
}

#[tokio::test]
async fn finds_a_merged_pull_request_whose_head_branch_was_deleted() {
    let provider = provider(mock(|input| {
        assert!(input.path.contains("?state=closed&head=feature&"));
        if page_of(&input.path) != 1 {
            return Ok(json!([]));
        }
        let repo = json!({ "full_name": "maria/project", "owner": { "login": "maria" } });
        let pull = |number: i64, title: &str, sha: &str, head_repo: &Value| {
            json!({
                "number": number,
                "title": title,
                "html_url": format!("https://forgejo.test/maria/project/pulls/{number}"),
                "state": "closed",
                "merged": true,
                "merged_at": "2026-10-12T00:00:00Z",
                "base": { "ref": "main", "label": "main", "sha": "base", "repo": repo },
                "head": {
                    "ref": format!("refs/pull/{number}/head"),
                    "label": "feature",
                    "sha": sha,
                    "repo": head_repo,
                },
            })
        };
        let mut agit = pull(9, "AGit topic", "topic", &repo);
        agit["flow"] = json!(1);
        Ok(json!([
            pull(7, "Merged feature", "head", &repo),
            pull(8, "Merged from a deleted fork", "fork", &Value::Null),
            agit,
        ]))
    }));
    let found = provider
        .list_change_requests(list("feature", "merged"))
        .await
        .unwrap();
    let found: Vec<_> = found
        .iter()
        .map(|item| (item.number, item.head_ref_name.as_str()))
        .collect();
    assert_eq!(found, [(7, "feature")]);
}

#[tokio::test]
async fn exposes_fixed_not_found_details_only_for_repository_lookup() {
    for (repository, reason, expected) in [
        (
            "me/vouch",
            "not-found",
            Some("Repository me/vouch was not found. Check the owner and name and try again."),
        ),
        ("me/private", "forbidden", None),
    ] {
        let resolved = ForgejoRepository {
            repository: repository.to_string(),
            ..repo(None)
        };
        let provider = provider(mock_as(resolved, move |_| {
            Err(
                ForgejoCliError::new("fj", "/repo", "raw upstream response must not be shown")
                    .with_reason(reason),
            )
        }));
        let error = provider
            .get_repository_clone_urls(GetRepositoryCloneUrlsInput {
                cwd: "/repo".to_string(),
                repository: repository.to_string(),
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert_eq!(error.command.as_deref(), Some("fj"));
        let cause: Value = serde_json::from_str(error.cause.as_deref().unwrap()).unwrap();
        assert_eq!(
            user_facing_source_control_detail(&cause).as_deref(),
            expected
        );
    }
}

type Written = Arc<Mutex<Vec<(String, Option<String>, Option<Value>)>>>;

fn repository_answer() -> Value {
    json!({
        "full_name": "maria/project",
        "clone_url": "https://forgejo.test/maria/project.git",
        "ssh_url": "git@forgejo.test:maria/project.git",
        "default_branch": "trunk",
    })
}

#[tokio::test]
async fn opens_a_pull_request_from_the_fork_that_holds_the_branch() {
    let folder = tempfile::tempdir().unwrap();
    let body_file = folder.path().join("body.md");
    std::fs::write(&body_file, "\u{feff}Body").unwrap();
    let written: Written = Arc::default();
    let requests = Arc::clone(&written);
    let provider = provider(mock(move |input| {
        requests.lock().unwrap().push((
            input.path.clone(),
            input.method.clone(),
            input.body.clone(),
        ));
        Ok(json!({}))
    }));
    let selector = |repository: Option<&str>, ref_name: &str| SourceControlRefSelector {
        ref_name: ref_name.to_string(),
        owner: None,
        repository: repository.map(str::to_string),
    };
    let input = CreateChangeRequestInput {
        cwd: "/repo".to_string(),
        base_ref_name: "main".to_string(),
        head_selector: "feature".to_string(),
        title: "Title".to_string(),
        body_file: body_file.to_str().unwrap().to_string(),
        ..Default::default()
    };
    let from_fork = CreateChangeRequestInput {
        source: Some(selector(Some("alice/project"), "topic")),
        target: Some(selector(Some("team/project"), "release")),
        ..input.clone()
    };
    provider.create_change_request(input.clone()).await.unwrap();
    provider.create_change_request(from_fork).await.unwrap();
    let post = |path: &str, base: &str, head: &str| {
        (
            path.to_string(),
            Some("POST".to_string()),
            Some(json!({ "base": base, "head": head, "title": "Title", "body": "Body" })),
        )
    };
    assert_eq!(
        *written.lock().unwrap(),
        [
            post("repos/maria/project/pulls", "main", "feature"),
            post("repos/team/project/pulls", "release", "alice:topic"),
        ]
    );
    let error = provider
        .create_change_request(CreateChangeRequestInput {
            body_file: folder.path().join("missing").to_str().unwrap().to_string(),
            ..input
        })
        .await
        .unwrap_err();
    assert_eq!(error.detail, "Forgejo operation failed.");
    assert_eq!(error.command, None);
    assert_eq!(written.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn creates_a_repository_for_the_user_or_an_organization() {
    for (login, path) in [("maria", "user/repos"), ("someone", "orgs/maria/repos")] {
        let provider = provider(mock(move |input| {
            if input.path == "user" {
                return Ok(json!({ "login": login }));
            }
            assert_eq!(input.path, path);
            assert_eq!(input.method.as_deref(), Some("POST"));
            assert_eq!(
                input.body,
                Some(json!({ "name": "project", "private": true, "auto_init": false }))
            );
            Ok(repository_answer())
        }));
        let urls = provider
            .create_repository(CreateRepositoryInput {
                cwd: "/repo".to_string(),
                repository: "maria/project".to_string(),
                visibility: "private".to_string(),
            })
            .await
            .unwrap();
        assert_eq!(urls.ssh_url, "git@forgejo.test:maria/project.git");
    }
}

#[tokio::test]
async fn reads_the_default_branch_and_refuses_an_unreadable_answer() {
    let input = || GetDefaultBranchInput {
        cwd: "/repo".to_string(),
        context: None,
    };
    let branch = provider(mock(|_| Ok(repository_answer())))
        .get_default_branch(input())
        .await;
    assert_eq!(branch, Ok(Some("trunk".to_string())));
    let error = provider(mock(|_| Ok(json!([]))))
        .get_default_branch(input())
        .await
        .unwrap_err();
    assert_eq!(error.detail, "Forgejo API returned an invalid response.");
}

const SHA: &str = "0a1b2c3d4e";

async fn check_out(
    cli: Arc<MockCli>,
    context: Option<SourceControlProviderContext>,
    branch_exists: bool,
    force: bool,
) -> (Vec<Vec<String>>, Result<(), SourceControlProviderError>) {
    let runs: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
    let recorded = Arc::clone(&runs);
    let provider = make_with(
        cli,
        Arc::new(|operation, _, _, _, _| panic!("unexpected git {operation}")),
        Arc::new(move |input| {
            assert_eq!(input.command, "git");
            let probe = input.args[0] == "show-ref";
            assert_eq!(input.allow_non_zero_exit, probe.then_some(true));
            recorded.lock().unwrap().push(input.args);
            let missing = probe && !branch_exists;
            Box::pin(ready(Ok(exited("", i64::from(missing)))))
        }),
        Arc::new(|| 0),
    );
    let result = provider
        .checkout_change_request(CheckoutChangeRequestInput {
            cwd: "/repo".to_string(),
            context,
            reference: "42".to_string(),
            force: force.then_some(true),
        })
        .await;
    let runs = runs.lock().unwrap().clone();
    (runs, result)
}

fn checkout_cli(command: Option<&str>, sha: &'static str) -> Arc<MockCli> {
    mock_as(repo(command), move |input| {
        Ok(match input.path.as_str() {
            "repos/maria/project" => repository_answer(),
            _ => view_reference(42, sha),
        })
    })
}

#[tokio::test]
async fn checks_out_an_fj_pull_request_with_git() {
    let probe = ["show-ref", "--verify", "--quiet", "refs/heads/pulls/42"];
    let (runs, result) = check_out(checkout_cli(Some("fj"), SHA), None, false, false).await;
    assert_eq!(result, Ok(()));
    assert_eq!(
        runs,
        [
            &[
                "fetch",
                "--",
                "https://forgejo.test/maria/project.git",
                "refs/pull/42/head"
            ][..],
            &probe,
            &["checkout", "-b", "pulls/42", "FETCH_HEAD"],
        ]
    );
    let ssh = context("git@forgejo.test:maria/project.git", "forgejo", "");
    let (runs, result) = check_out(checkout_cli(Some("fj"), SHA), Some(ssh), true, true).await;
    assert_eq!(result, Ok(()));
    assert_eq!(
        runs,
        [
            &[
                "fetch",
                "--",
                "git@forgejo.test:maria/project.git",
                "refs/pull/42/head"
            ][..],
            &probe,
            &["checkout", "pulls/42"],
            &["reset", "--keep", SHA],
        ]
    );
}

#[tokio::test]
async fn checks_out_a_gt_pull_request_and_never_resets_to_text_that_is_not_a_commit() {
    let cli = checkout_cli(None, "--hard");
    let (runs, result) = check_out(Arc::clone(&cli), None, false, true).await;
    assert_eq!(runs, [] as [Vec<String>; 0]);
    assert_eq!(
        *cli.executed.lock().unwrap(),
        [[
            "pr",
            "checkout",
            "--host",
            "https://forgejo.test",
            "--repo",
            "maria/project",
            "42"
        ]]
    );
    assert_eq!(
        result.unwrap_err().detail,
        "Forgejo reported a pull request head that is not a commit."
    );
}

#[tokio::test]
async fn reads_the_template_through_the_hosts_git() {
    let object_id = "a".repeat(40);
    let provider = make_with(
        unasked_cli(),
        Arc::new(move |_, cwd, args, _, _| {
            assert_eq!(cwd, "/repo");
            let stdout = if args[0] == "ls-tree" {
                format!("100644 blob {object_id}\t.gitea/pull_request_template.md\0")
            } else {
                "## Template\n".to_string()
            };
            Box::pin(ready(Ok((stdout, false))))
        }),
        no_process(),
        Arc::new(|| 0),
    );
    let template = provider
        .read_change_request_template(ReadChangeRequestTemplateInput {
            cwd: "/repo".to_string(),
            treeish: "main".to_string(),
        })
        .unwrap()
        .await;
    assert_eq!(template.as_deref(), Some("## Template"));
}
