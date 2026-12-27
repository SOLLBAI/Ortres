//! `AzureDevOpsSourceControlProvider.test.ts` and `AzureDevOpsSourceControlProvider.git.test.ts`.

use std::future::ready;
use std::path::Path;
use std::pin::Pin;
use std::process::{Command, Stdio};
use std::sync::Mutex;

use super::*;
use crate::forge::source_control_azure_devops::server_azure_dev_ops_cli::normalize_default_branch::{
    AzureCliInvocation, RunProcess,
};
use crate::server_source_control_host::{
    SourceControlGitOutput, SourceControlProcessInput, SourceControlProcessOutput,
};
use crate::server_source_control_provider::SourceControlProviderInfo;

type HostFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, Value>> + Send + 'a>>;

fn unused<'a, T: Send + 'a>() -> HostFuture<'a, T> {
    Box::pin(async { panic!("not part of this case") })
}

/// Runs the git a case asks for, and records the branch operations of a checkout.
#[derive(Default)]
struct TestHost {
    local_branches: Vec<String>,
    calls: Mutex<Vec<String>>,
}

impl TestHost {
    fn record(&self, call: String) {
        self.calls.lock().unwrap().push(call);
    }
}

fn run_git(
    cwd: &str,
    args: &[String],
    max_output_bytes: Option<usize>,
) -> Result<SourceControlGitOutput, Value> {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env(
            "GIT_CONFIG_GLOBAL",
            Path::new(cwd).join("no-global-git-config"),
        )
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if !output.status.success() {
        return Err(json!({ "_tag": "GitCommandError", "command": "git", "detail": stderr }));
    }
    let limit = max_output_bytes.unwrap_or(usize::MAX);
    let stdout = &output.stdout[..output.stdout.len().min(limit)];
    Ok(SourceControlGitOutput {
        exit_code: json!(0),
        stdout: String::from_utf8_lossy(stdout).into_owned(),
        stderr,
        stdout_truncated: output.stdout.len() > limit,
        stderr_truncated: false,
    })
}

impl SourceControlHost for TestHost {
    fn get(&self) -> HostFuture<'_, Value> {
        unused()
    }
    fn get_with_secrets(&self, _: String) -> HostFuture<'_, Value> {
        unused()
    }
    fn update(&self, _: Value) -> HostFuture<'_, Value> {
        unused()
    }
    fn run(&self, _: SourceControlProcessInput) -> HostFuture<'_, SourceControlProcessOutput> {
        unused()
    }
    fn execute(
        &self,
        _: String,
        cwd: String,
        args: Vec<String>,
        max_output_bytes: Option<usize>,
        _: Option<bool>,
    ) -> HostFuture<'_, SourceControlGitOutput> {
        Box::pin(ready(run_git(&cwd, &args, max_output_bytes)))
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
        Box::pin(ready(Ok("origin".to_owned())))
    }
    fn ensure_remote(&self, _: String, _: String, _: String) -> HostFuture<'_, String> {
        unused()
    }
    fn list_local_branch_names(&self, _: String) -> HostFuture<'_, Vec<String>> {
        Box::pin(ready(Ok(self.local_branches.clone())))
    }
    fn fetch_remote_branch(
        &self,
        input: SourceControlGitRemoteBranch,
        local_branch: String,
    ) -> HostFuture<'_, ()> {
        self.record(format!(
            "fetchRemoteBranch:{}/{}->{local_branch}",
            input.remote_name, input.remote_branch
        ));
        Box::pin(ready(Ok(())))
    }
    fn fetch_remote_tracking_branch(&self, _: SourceControlGitRemoteBranch) -> HostFuture<'_, ()> {
        self.record("fetchRemoteTrackingBranch".to_owned());
        Box::pin(ready(Ok(())))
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
    fn switch_ref(&self, input: Value) -> HostFuture<'_, Value> {
        self.record(format!("switchRef:{}", input["refName"].as_str().unwrap()));
        Box::pin(ready(Ok(json!({ "refName": input["refName"] }))))
    }
}

type Calls = Arc<Mutex<Vec<SourceControlProcessInput>>>;

fn output(stdout: &str, stderr: &str, exit_code: i64) -> SourceControlProcessOutput {
    SourceControlProcessOutput {
        exit_code: json!(exit_code),
        stdout: stdout.to_owned(),
        stderr: stderr.to_owned(),
        stdout_truncated: false,
        stderr_truncated: false,
        stdout_invalid_utf8: None,
        stderr_invalid_utf8: None,
    }
}

fn cli(answer: Result<Value, Value>) -> (Arc<AzureDevOpsCli>, Calls) {
    let calls = Calls::default();
    let seen = calls.clone();
    let run: RunProcess = Arc::new(move |input| {
        seen.lock().unwrap().push(input);
        let answer = answer
            .clone()
            .map(|value| output(&value.to_string(), "", 0));
        Box::pin(ready(answer))
    });
    let invocation = AzureCliInvocation {
        command: "az".to_owned(),
        args: Vec::new(),
        env: None,
    };
    (Arc::new(AzureDevOpsCli::make(run, invocation)), calls)
}

fn context(remote_name: &str, remote_url: &str) -> Option<SourceControlProviderContext> {
    Some(SourceControlProviderContext {
        provider: SourceControlProviderInfo {
            kind: KIND.to_owned(),
            name: "Azure DevOps".to_owned(),
            base_url: "https://dev.azure.com".to_owned(),
        },
        remote_name: remote_name.to_owned(),
        remote_url: remote_url.to_owned(),
        requested_host: None,
    })
}

fn pull_request(fork: bool) -> Value {
    let mut value = json!({
        "pullRequestId": 42,
        "title": "Change",
        "sourceRefName": "refs/heads/feature/x",
        "targetRefName": "refs/heads/main",
        "status": "active",
        "creationDate": "2026-01-02T00:00:00.000Z",
        "_links": { "web": {
            "href": "https://dev.azure.com/acme/project/_git/repo/pullrequest/42",
        } },
    });
    if fork {
        value["forkSource"] = json!({ "repository": { "name": "fork" } });
    }
    value
}

#[test]
fn reads_the_signed_in_azure_account_and_says_when_az_is_signed_out() {
    let parse = |stdout: &str, stderr: &str, exit_code: i64| {
        (discovery().parse_auth)(&output(stdout, stderr, exit_code).into())
    };
    let auth = parse("azure-user@example.com\n", "", 0);
    assert_eq!(auth.status, SourceControlProviderAuthStatus::Authenticated);
    assert_eq!(auth.account.as_deref(), Some("azure-user@example.com"));
    assert_eq!(auth.host.as_deref(), Some("dev.azure.com"));
    assert_eq!(auth.detail, None);
    assert_eq!(
        parse("", "Please run 'az login' to setup account.\n", 1).status,
        SourceControlProviderAuthStatus::Unauthenticated
    );
    assert_eq!(
        parse("\n", "", 0).status,
        SourceControlProviderAuthStatus::Unknown
    );
}

#[tokio::test]
async fn names_the_remotes_repository_when_reading_the_default_branch() {
    let (azure, calls) = cli(Ok(json!({
        "name": "My Repo",
        "webUrl": "https://dev.azure.com/acme/project/_git/My%20Repo",
        "remoteUrl": "https://dev.azure.com/acme/project/_git/My%20Repo",
        "sshUrl": "git@ssh.dev.azure.com:v3/acme/project/My%20Repo",
        "defaultBranch": "refs/heads/master",
    })));
    let provider = make(azure, Arc::new(TestHost::default()));
    for (remote_url, repository, scoped) in [
        (
            "https://acme@dev.azure.com/acme/project/_git/My%20Repo",
            Some("My Repo"),
            true,
        ),
        (
            "https://dev.azure.com/acme/project/_git/My%20Repo?view=x#readme",
            Some("My Repo"),
            false,
        ),
        (
            "https://acme.visualstudio.com/DefaultCollection/project/_git/My%20Repo/",
            Some("My Repo"),
            false,
        ),
        (
            "git@ssh.dev.azure.com:v3/acme/project/My%20Repo",
            Some("My Repo"),
            true,
        ),
        (
            "ssh://git@ssh.dev.azure.com/v3/acme/project/My%20Repo",
            Some("My Repo"),
            true,
        ),
        (
            "https://dev.azure.com/acme/project/_git/service.git",
            Some("service.git"),
            true,
        ),
        (
            "https://dev.azure.com/acme/project/_git/-repo",
            Some("-repo"),
            true,
        ),
        (
            "https://dev.azure.com/acme/project/_git/%40.env",
            None,
            false,
        ),
    ] {
        calls.lock().unwrap().clear();
        let branch = provider
            .get_default_branch(GetDefaultBranchInput {
                cwd: "/repo".to_owned(),
                context: context("origin", remote_url),
            })
            .await
            .unwrap();
        let calls = calls.lock().unwrap();
        let Some(repository) = repository else {
            assert_eq!(branch, None, "{remote_url}");
            assert!(calls.is_empty(), "{remote_url}");
            continue;
        };
        assert_eq!(branch.as_deref(), Some("master"), "{remote_url}");
        let args = &calls
            .iter()
            .find(|call| call.command != "git")
            .unwrap()
            .args;
        assert!(
            args.contains(&format!("--repository={repository}")),
            "{remote_url}"
        );
        // The selected remote names the project, not the checkout's primary remote.
        if scoped {
            assert!(
                args.contains(&"--project=project".to_owned()),
                "{remote_url}"
            );
        }
    }
}

#[test]
fn looks_up_a_branchs_pull_requests_a_full_page_at_a_time_past_forks_same_named_branches() {
    let provider = make(cli(Ok(Value::Null)).0, Arc::new(TestHost::default()));
    assert_eq!(
        provider.head_branch_probe(HeadBranchProbeInput {
            head_selectors: vec!["octocat:feature".to_owned(), "feature".to_owned()],
            state: "open".to_owned(),
            owner_head_selector: None,
        }),
        Some(HeadBranchProbeResult {
            head_selectors: vec!["feature".to_owned()],
            limit: 100,
        })
    );
}

fn checkout() -> CheckoutChangeRequestInput {
    CheckoutChangeRequestInput {
        cwd: "/repo".to_owned(),
        context: context("upstream", "https://dev.azure.com/acme/project/_git/repo"),
        reference: "42".to_owned(),
        force: None,
    }
}

#[tokio::test]
async fn checks_a_pull_request_out_with_git() {
    for (local_branches, fetch) in [
        // Creates a missing branch from the fetched head.
        (vec![], "fetchRemoteBranch:upstream/feature/x->feature/x"),
        // Fetches without resetting an existing branch.
        (vec!["feature/x".to_owned()], "fetchRemoteTrackingBranch"),
    ] {
        let host = Arc::new(TestHost {
            local_branches,
            ..TestHost::default()
        });
        make(cli(Ok(pull_request(false))).0, host.clone())
            .checkout_change_request(checkout())
            .await
            .unwrap();
        assert_eq!(*host.calls.lock().unwrap(), [fetch, "switchRef:feature/x"]);
    }
}

#[tokio::test]
async fn refuses_to_check_out_a_pull_request_from_a_fork() {
    let host = Arc::new(TestHost::default());
    let error = make(cli(Ok(pull_request(true))).0, host.clone())
        .checkout_change_request(checkout())
        .await
        .unwrap_err();
    assert_eq!(
        error.detail,
        "Checking out an Azure DevOps pull request from a fork is not supported."
    );
    assert_eq!(error.reference.as_deref(), Some("42"));
    assert_eq!(error.command, None);
    assert!(host.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn names_the_failed_operation_and_its_subject_without_the_urls_credentials() {
    let failure = json!({ "_tag": "VcsProcessExitError", "failureKind": "authentication" });
    let provider = make(cli(Err(failure.clone())).0, Arc::new(TestHost::default()));
    let error = provider
        .get_change_request(GetChangeRequestInput {
            cwd: "/repo".to_owned(),
            context: None,
            reference: "https://user:hidden@dev.azure.com/acme/project/_git/repo/pullrequest/42"
                .to_owned(),
        })
        .await
        .unwrap_err();
    assert_eq!(error.provider, "azure-devops");
    assert_eq!(error.operation, "getChangeRequest");
    assert_eq!(error.command.as_deref(), Some("az"));
    assert_eq!(
        error.reference.as_deref(),
        Some("https://dev.azure.com/acme/project/_git/repo/pullrequest/42")
    );
    let cause: Value = serde_json::from_str(&error.cause.unwrap()).unwrap();
    assert_eq!(
        cause,
        json!({
            "_tag": "AzureDevOpsCliAuthenticationError",
            "message": "Azure DevOps CLI failed in execute: Azure DevOps CLI is not authenticated. Run `az devops login` and retry.",
            "cause": failure.to_string(),
        })
    );
}

struct Repository {
    directory: tempfile::TempDir,
    provider: AzureDevOpsSourceControlProvider,
}

impl Repository {
    fn new() -> Self {
        let repository = Self {
            directory: tempfile::Builder::new()
                .prefix("t3-azure-template-")
                .tempdir()
                .unwrap(),
            provider: make(cli(Ok(Value::Null)).0, Arc::new(TestHost::default())),
        };
        repository.git(&["init", "--initial-branch=main"]);
        repository.git(&["config", "user.email", "test@example.com"]);
        repository.git(&["config", "user.name", "Test User"]);
        repository.git(&["config", "core.autocrlf", "false"]);
        let cwd = repository.cwd();
        repository.git(&["remote", "add", "origin", &cwd]);
        repository
    }

    fn cwd(&self) -> String {
        self.directory.path().to_str().unwrap().to_owned()
    }

    fn git(&self, args: &[&str]) -> String {
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let result = run_git(&self.cwd(), &args, None).unwrap();
        result.stdout.trim().to_owned()
    }

    fn write(&self, path: &str, contents: &str) {
        let path = self.directory.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap_or(Path::new("."))).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    fn commit(&self) {
        self.git(&["add", "-A"]);
        self.git(&[
            "commit",
            "--allow-empty",
            "-m",
            "Add pull request templates",
        ]);
    }

    fn publish_main(&self) {
        self.git(&["update-ref", "refs/remotes/origin/main", "main"]);
        self.git(&[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ]);
    }

    async fn read_template(&self, treeish: &str) -> Option<String> {
        self.provider
            .read_change_request_template(ReadChangeRequestTemplateInput {
                cwd: self.cwd(),
                treeish: treeish.to_owned(),
            })
            .unwrap()
            .await
    }
}

#[tokio::test]
async fn reads_the_default_branch_template_whatever_branch_the_pull_request_targets() {
    let repository = Repository::new();
    let path = ".azuredevops/pull_request_template.md";
    repository.write(path, "Default branch template");
    repository.commit();
    repository.publish_main();
    repository.git(&["checkout", "-b", "release"]);
    repository.write(path, "Release branch template");
    repository.commit();
    repository.write(path, "Uncommitted template");
    assert_eq!(
        repository.read_template("release").await.as_deref(),
        Some("Default branch template")
    );
}

// Microsoft searches these locations in order, ignoring case; extension must not override folder.
#[tokio::test]
async fn prefers_an_earlier_template_folder_whatever_its_case_or_extension() {
    for (preferred, fallback) in [
        (
            ".AzureDevOps/PULL_REQUEST_TEMPLATE.txt",
            ".vsts/pull_request_template.md",
        ),
        (
            ".VSTS/pull_request_template.TXT",
            "docs/pull_request_template.md",
        ),
        ("Docs/Pull_Request_Template.txt", "pull_request_template.md"),
    ] {
        let repository = Repository::new();
        repository.write(preferred, "Preferred template");
        repository.write(fallback, "Fallback template");
        repository.commit();
        repository.publish_main();
        assert_eq!(
            repository.read_template("main").await.as_deref(),
            Some("Preferred template"),
            "{preferred}"
        );
    }
}

#[tokio::test]
async fn ignores_missing_blank_symlinked_and_nested_templates() {
    let repository = Repository::new();
    let path = ".azuredevops/pull_request_template.md";
    repository.commit();
    repository.publish_main();
    assert_eq!(repository.read_template("main").await, None);

    repository.write(path, " \n\t ");
    repository.commit();
    repository.publish_main();
    assert_eq!(repository.read_template("main").await, None);

    repository.git(&["rm", "-q", path]);
    repository.write("template.md", "Not a default template");
    repository.write("docs/nested/pull_request_template.md", "Nested template");
    repository.commit();
    // An index mode commits a symlink even on hosts without symlink support.
    let blob = repository.git(&["rev-parse", "HEAD:template.md"]);
    repository.git(&[
        "update-index",
        "--add",
        "--cacheinfo",
        &format!("120000,{blob},{path}"),
    ]);
    repository.git(&["commit", "-m", "Add a symlinked template"]);
    repository.publish_main();
    assert_eq!(repository.read_template("main").await, None);
}

#[tokio::test]
async fn bounds_template_content_and_marks_truncation() {
    let repository = Repository::new();
    let prefix = "x".repeat(8_000);
    repository.write(
        "pull_request_template.md",
        &format!("{prefix}EXCLUDED_SUFFIX"),
    );
    repository.commit();
    repository.publish_main();
    assert_eq!(
        repository.read_template("main").await,
        Some(format!("{prefix}\n\n[truncated]"))
    );
}

#[tokio::test]
async fn returns_no_template_when_the_local_remote_default_branch_is_unknown() {
    let repository = Repository::new();
    repository.write("pull_request_template.md", "Target branch template");
    repository.commit();
    assert_eq!(repository.read_template("main").await, None);
}
