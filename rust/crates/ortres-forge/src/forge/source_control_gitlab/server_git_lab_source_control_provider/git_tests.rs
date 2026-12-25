//! `packages/source-control-gitlab/src/server/GitLabSourceControlProvider.git.test.ts`.

use std::collections::HashMap;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Mutex;

use pretty_assertions::assert_eq;
use serde_json::Value;

use super::tests::{make_provider, process, process_output};
use super::*;
use crate::server_source_control_host::{
    SourceControlGitOutput, SourceControlGitRemoteBranch, SourceControlProcessInput,
    SourceControlProcessOutput,
};

const DEFAULT_TEMPLATE: &str = ".gitlab/merge_request_templates/Default.md";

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

/// Runs git, and panics on anything else.
pub(super) struct GitHost;

macro_rules! unexpected {
    ($($name:ident($($argument:ty),*) -> $answer:ty;)*) => {$(
        fn $name(&self, $(_: $argument),*) -> BoxFuture<'_, Result<$answer, Value>> {
            panic!(concat!("unexpected ", stringify!($name)))
        }
    )*};
}

impl SourceControlHost for GitHost {
    fn execute(
        &self,
        _operation: String,
        cwd: String,
        args: Vec<String>,
        max_output_bytes: Option<usize>,
        _append_truncation_marker: Option<bool>,
    ) -> BoxFuture<'_, Result<SourceControlGitOutput, Value>> {
        Box::pin(std::future::ready(run_git(&cwd, &args, max_output_bytes)))
    }

    unexpected! {
        get() -> Value;
        get_with_secrets(String) -> Value;
        update(Value) -> Value;
        run(SourceControlProcessInput) -> SourceControlProcessOutput;
        resolve_commit(String, String) -> String;
        remotes(String) -> BoxFuture<'static, Result<Value, Value>>;
        read_config_value(String, String) -> Option<String>;
        resolve_primary_remote_name(String) -> String;
        ensure_remote(String, String, String) -> String;
        list_local_branch_names(String) -> Vec<String>;
        fetch_remote_branch(SourceControlGitRemoteBranch, String) -> ();
        fetch_remote_tracking_branch(SourceControlGitRemoteBranch) -> ();
        set_branch_upstream(SourceControlGitRemoteBranch, String) -> ();
        create_branch(String, String, String) -> ();
        write_config_value(String, String, String) -> ();
        switch_ref(Value) -> Value;
    }
}

fn list_input(head_selector: &str, state: &str) -> ListChangeRequestsInput {
    ListChangeRequestsInput {
        cwd: "/repo".to_owned(),
        head_selector: head_selector.to_owned(),
        state: state.to_owned(),
        limit: Some(20),
        ..ListChangeRequestsInput::default()
    }
}

/// The number, whether it comes from a fork, and the fork.
fn heads(change_requests: &[ChangeRequest]) -> Vec<(u64, Option<bool>, Option<&str>)> {
    (change_requests.iter())
        .map(|item| {
            let repository = item.head_repository_name_with_owner.as_ref();
            (
                item.number,
                item.is_cross_repository,
                repository.and_then(|name| name.as_deref()),
            )
        })
        .collect()
}

// GitLabSourceControlProvider.git.test.ts:19
#[tokio::test]
async fn lists_a_nested_group_forks_merge_requests_by_branch_and_names_its_project() {
    let branch = "feature/NestedGroups";
    let merge_request = |iid: i64, project: i64, fork: &str| {
        json!({
            "iid": iid,
            "title": format!("Fork {iid}"),
            "web_url": format!("https://gitlab.com/Group/Upstream/Repository/-/merge_requests/{iid}"),
            "target_branch": "main",
            "source_branch": branch,
            "state": "opened",
            "updated_at": format!("2026-04-0{}T15:00:00Z", iid + 6),
            "source_project_id": project,
            "target_project_id": 100,
            "source_project": { "path_with_namespace": fork },
        })
    };
    let output = json!([
        merge_request(2, 102, "Group/Other/Fork"),
        merge_request(1, 101, "Group/Subgroup/Fork"),
    ])
    .to_string();
    let calls: Arc<Mutex<Vec<SourceControlProcessInput>>> = Arc::default();
    let seen = Arc::clone(&calls);
    let provider = make_provider(process(move |input| {
        seen.lock().unwrap().push(input.clone());
        Ok(process_output(&output, 0))
    }));

    for head_selector in [branch.to_owned(), format!("Group/Subgroup:{branch}")] {
        let listed = provider
            .list_change_requests(list_input(&head_selector, "all"))
            .await
            .unwrap();
        assert_eq!(
            heads(&listed),
            [
                (2, Some(true), Some("Group/Other/Fork")),
                (1, Some(true), Some("Group/Subgroup/Fork")),
            ]
        );
        assert!(listed.iter().all(|item| item.head_ref_name == branch));
        assert_eq!(
            listed[1].url,
            "https://gitlab.com/Group/Upstream/Repository/-/merge_requests/1"
        );
    }
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    for call in calls.iter() {
        assert_eq!(call.command, "glab");
        assert_eq!(
            call.args,
            [
                "mr",
                "list",
                "--source-branch",
                branch,
                "--all",
                "--per-page",
                "20",
                "--output",
                "json",
            ]
        );
    }
}

// GitLabSourceControlProvider.git.test.ts:111
// Real `glab mr list --output json` names a fork's source project only by `source_project_id`.
#[tokio::test]
async fn names_a_fork_merge_requests_source_project_from_real_glab_list_output() {
    let branch = "feature/fork-work";
    let merge_request = |iid: i64, source_project_id: i64| {
        json!({
            "id": 9000 + iid,
            "iid": iid,
            "project_id": 100,
            "title": format!("Work {iid}"),
            "state": "opened",
            "target_branch": "main",
            "source_branch": branch,
            "source_project_id": source_project_id,
            "target_project_id": 100,
            "draft": false,
            "sha": "0123456789abcdef0123456789abcdef01234567",
            "updated_at": "2026-04-07T15:00:00.000Z",
            "references": {
                "short": format!("!{iid}"),
                "relative": format!("!{iid}"),
                "full": format!("group/upstream!{iid}"),
            },
            "web_url": format!("https://gitlab.com/group/upstream/-/merge_requests/{iid}"),
        })
    };
    let output = json!([
        merge_request(1, 101),
        merge_request(2, 101),
        merge_request(3, 100),
        merge_request(4, 102),
    ])
    .to_string();
    let api_calls: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
    let seen = Arc::clone(&api_calls);
    let provider = make_provider(process(move |input| {
        if input.args[0] != "api" {
            return Ok(process_output(&output, 0));
        }
        seen.lock().unwrap().push(input.args.clone());
        let project = json!({ "id": 101, "path_with_namespace": "alice/upstream" }).to_string();
        let known = input.args[1] == "projects/101";
        Ok(process_output(if known { &project } else { "not json" }, 0))
    }));

    let upstream_head = provider
        .list_change_requests(list_input(branch, "open"))
        .await
        .unwrap();
    assert_eq!(upstream_head[0].head_repository_name_with_owner, None);
    assert!(api_calls.lock().unwrap().is_empty());

    let listed = provider
        .list_change_requests(list_input(&format!("alice:{branch}"), "open"))
        .await
        .unwrap();
    // GitManager drops a cross-repository MR whose head project is unnamed.
    assert_eq!(
        heads(&listed),
        [
            (1, Some(true), Some("alice/upstream")),
            (2, Some(true), Some("alice/upstream")),
            (3, Some(false), None),
            (4, Some(true), None),
        ]
    );
    assert_eq!(
        serde_json::to_value(&listed[0].head_repository_owner_login).unwrap(),
        json!("alice")
    );
    assert_eq!(listed[2].head_repository_name_with_owner, None);
    assert_eq!(listed[3].head_repository_name_with_owner, None);
    let mut api_calls = api_calls.lock().unwrap().clone();
    api_calls.sort();
    assert_eq!(
        api_calls,
        [["api", "projects/101"], ["api", "projects/102"]]
    );
}

struct Repository {
    directory: tempfile::TempDir,
    provider: GitLabSourceControlProvider,
}

impl Repository {
    fn new() -> Self {
        let gitlab = GitLabCli::layer(process(|_| panic!("no process expected")), HashMap::new());
        let repository = Self {
            directory: tempfile::Builder::new()
                .prefix("t3-gitlab-template-")
                .tempdir()
                .unwrap(),
            provider: make(Arc::new(gitlab), Arc::new(GitHost)),
        };
        repository.git(&["init", "--initial-branch=main"]);
        repository.git(&["config", "user.email", "test@example.com"]);
        repository.git(&["config", "user.name", "Test User"]);
        repository.git(&["config", "core.autocrlf", "false"]);
        repository.write("README.md", "hello\n");
        repository.git(&["add", "README.md"]);
        repository.git(&["commit", "-m", "Initial commit"]);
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
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    fn commit_templates(&self) {
        self.git(&["add", ".gitlab"]);
        self.git(&["commit", "-m", "Change the templates"]);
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

// GitLabSourceControlProvider.git.test.ts:240
#[tokio::test]
async fn ignores_unavailable_or_non_regular_gitlab_default_templates() {
    let repository = Repository::new();
    assert_eq!(repository.read_template("HEAD").await, None);

    repository.write(
        ".gitlab/merge_request_templates/Bugfix.md",
        "Not the default",
    );
    repository.commit_templates();
    assert_eq!(repository.read_template("HEAD").await, None);

    repository.write(DEFAULT_TEMPLATE, " \n\n");
    repository.commit_templates();
    assert_eq!(repository.read_template("HEAD").await, None);

    // Index modes exercise committed symlinks and submodules even on hosts without symlinks.
    for (mode, revision) in [("120000", "HEAD:README.md"), ("160000", "HEAD")] {
        let object = repository.git(&["rev-parse", revision]);
        repository.git(&[
            "update-index",
            "--cacheinfo",
            mode,
            &object,
            DEFAULT_TEMPLATE,
        ]);
        repository.git(&["commit", "-m", "Replace the default"]);
        assert_eq!(repository.read_template("HEAD").await, None, "{mode}");
    }
    assert_eq!(repository.read_template("missing-base").await, None);
}

// GitLabSourceControlProvider.git.test.ts:270
#[tokio::test]
async fn bounds_gitlab_template_content_and_marks_truncation() {
    let repository = Repository::new();
    let prefix = "a".repeat(8_000);
    repository.write(DEFAULT_TEMPLATE, &format!("{prefix}EXCLUDED_SUFFIX"));
    repository.commit_templates();
    assert_eq!(
        repository.read_template("HEAD").await,
        Some(format!("{prefix}\n\n[truncated]"))
    );
}
