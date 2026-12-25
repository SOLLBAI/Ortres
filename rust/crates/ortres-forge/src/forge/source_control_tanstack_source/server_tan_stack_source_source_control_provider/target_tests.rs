#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::HashMap;
use std::sync::Mutex;

use futures::{StreamExt, stream};
use pretty_assertions::assert_eq;

use super::*;
use crate::forge::source_control_github::server_git_hub_rest::{HttpClient, HttpResponse};
use crate::forge::source_control_tanstack_source::server_tan_stack_source_api::TanStackSourceApi;
use crate::forge::source_control_tanstack_source::server_tan_stack_source_api::testing::credentials;
use crate::server_source_control_host::{
    SourceControlGitOutput, SourceControlProcessInput, SourceControlProcessOutput,
};
use crate::server_source_control_provider::{
    SourceControlProviderContext, SourceControlProviderInfo,
};

const REMOTE: &str = "https://source.tanstack.com/@acme/web.git";
const OWNER_KEY: &str = "branch.pr-42.t3TanstackSourcePull";

/// Records the git a checkout runs; `main` and `pr-42` exist unless `branches` says otherwise.
struct Git {
    calls: Mutex<Vec<String>>,
    config: Mutex<HashMap<String, String>>,
    is_ancestor: bool,
    branches: Vec<String>,
}

impl Git {
    fn done<T: Send + 'static>(
        &self,
        call: String,
        answer: T,
    ) -> BoxFuture<'static, Result<T, Value>> {
        self.calls.lock().unwrap().push(call);
        Box::pin(std::future::ready(Ok(answer)))
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn config(&self, key: &str) -> Option<String> {
        self.config.lock().unwrap().get(key).cloned()
    }

    fn ran(&self, command: &str) -> bool {
        self.calls().iter().any(|call| call.starts_with(command))
    }
}

macro_rules! unexpected {
    ($($name:ident($($argument:ty),*) -> $answer:ty;)*) => {$(
        fn $name(&self, $(_: $argument),*) -> BoxFuture<'_, Result<$answer, Value>> {
            panic!(concat!("unexpected ", stringify!($name)))
        }
    )*};
}

impl SourceControlHost for Git {
    fn execute(
        &self,
        operation: String,
        cwd: String,
        args: Vec<String>,
        _max_output_bytes: Option<usize>,
        _append_truncation_marker: Option<bool>,
    ) -> BoxFuture<'_, Result<SourceControlGitOutput, Value>> {
        if args[0] == "merge-base" && !self.is_ancestor {
            let refused = json!({
                "_tag": "GitCommandError",
                "operation": operation,
                "cwd": cwd,
                "exitCode": 1,
                "detail": "not an ancestor",
            });
            return Box::pin(std::future::ready(Err(refused)));
        }
        let output = SourceControlGitOutput {
            exit_code: json!(0),
            stdout: String::new(),
            stderr: String::new(),
            stdout_truncated: false,
            stderr_truncated: false,
        };
        self.done(args.join(" "), output)
    }

    fn resolve_primary_remote_name(&self, _cwd: String) -> BoxFuture<'_, Result<String, Value>> {
        Box::pin(std::future::ready(Ok("origin".to_owned())))
    }

    fn ensure_remote(
        &self,
        _cwd: String,
        preferred_name: String,
        url: String,
    ) -> BoxFuture<'_, Result<String, Value>> {
        let name = if url == REMOTE {
            "origin".to_owned()
        } else {
            preferred_name.clone()
        };
        self.done(format!("remote {preferred_name} {url}"), name)
    }

    fn list_local_branch_names(&self, _cwd: String) -> BoxFuture<'_, Result<Vec<String>, Value>> {
        Box::pin(std::future::ready(Ok(self.branches.clone())))
    }

    fn fetch_remote_branch(
        &self,
        input: SourceControlGitRemoteBranch,
        local_branch: String,
    ) -> BoxFuture<'_, Result<(), Value>> {
        let (remote, branch) = (input.remote_name, input.remote_branch);
        self.done(format!("fetch {remote} {branch}:{local_branch}"), ())
    }

    fn fetch_remote_tracking_branch(
        &self,
        _input: SourceControlGitRemoteBranch,
    ) -> BoxFuture<'_, Result<(), Value>> {
        Box::pin(std::future::ready(Ok(())))
    }

    fn set_branch_upstream(
        &self,
        input: SourceControlGitRemoteBranch,
        branch: String,
    ) -> BoxFuture<'_, Result<(), Value>> {
        let (remote, remote_branch) = (input.remote_name, input.remote_branch);
        self.done(format!("upstream {branch} {remote}/{remote_branch}"), ())
    }

    fn create_branch(
        &self,
        _cwd: String,
        branch: String,
        _start_point: String,
    ) -> BoxFuture<'_, Result<(), Value>> {
        self.done(format!("create {branch}"), ())
    }

    fn read_config_value(
        &self,
        _cwd: String,
        key: String,
    ) -> BoxFuture<'_, Result<Option<String>, Value>> {
        let value = if key == "remote.origin.url" {
            Some(REMOTE.to_owned())
        } else {
            self.config(&key)
        };
        Box::pin(std::future::ready(Ok(value)))
    }

    fn write_config_value(
        &self,
        _cwd: String,
        key: String,
        value: String,
    ) -> BoxFuture<'_, Result<(), Value>> {
        self.config.lock().unwrap().insert(key, value);
        Box::pin(std::future::ready(Ok(())))
    }

    fn switch_ref(&self, input: Value) -> BoxFuture<'_, Result<Value, Value>> {
        let name = input["refName"].as_str().unwrap().to_owned();
        self.done(format!("switch {name}"), json!({ "refName": name }))
    }

    unexpected! {
        get() -> Value;
        get_with_secrets(String) -> Value;
        update(Value) -> Value;
        run(SourceControlProcessInput) -> SourceControlProcessOutput;
        resolve_commit(String, String) -> String;
        remotes(String) -> BoxFuture<'static, Result<Value, Value>>;
    }
}

type Seen = Arc<Mutex<Vec<(String, String, Option<Value>)>>>;

/// Answers the one path, and records every request as method, path and body.
fn answering(path: &'static str, answer: Value) -> (Arc<TanStackSourceApi>, Seen) {
    let seen: Seen = Arc::default();
    let recorded = Arc::clone(&seen);
    let client: HttpClient = Arc::new(move |request| {
        let (_, asked) = request.url.split_once("/api/v1").unwrap();
        assert_eq!(asked, path);
        let body = request.body.as_deref();
        recorded.lock().unwrap().push((
            request.method.to_string(),
            asked.to_owned(),
            body.map(|body| serde_json::from_slice(body).unwrap()),
        ));
        let text = answer.to_string();
        Box::pin(async move {
            Ok(HttpResponse {
                status: 200,
                headers: HashMap::new(),
                body: stream::iter([Ok(text.into_bytes())]).boxed(),
            })
        })
    });
    (
        Arc::new(TanStackSourceApi::make(client, credentials())),
        seen,
    )
}

/// Pull request #42 of acme/web, opened from a fork, so it checks out as `pr-42`.
fn pull(over: &Value) -> Value {
    let mut pull = json!({
        "number": 42,
        "title": "Fix the thing",
        "state": "open",
        "draft": false,
        "author": "bob",
        "head": "fix-thing",
        "createdAt": 1_000,
        "body": null,
        "base": "main",
        "headRepo": "bob/web",
        "headSha": "c".repeat(40),
        "baseSha": "b".repeat(40),
        "mergeCommitSha": null,
        "mergedAt": null,
        "mergedBy": null,
        "mergeable": null,
        "changedFiles": null,
    });
    for (name, value) in over.as_object().unwrap() {
        pull[name] = value.clone();
    }
    pull
}

struct Case {
    recorded_owner: Option<&'static str>,
    is_ancestor: bool,
    pull: Value,
    force: Option<bool>,
    context: Option<SourceControlProviderContext>,
    branches: &'static [&'static str],
}

impl Default for Case {
    fn default() -> Self {
        Self {
            recorded_owner: None,
            is_ancestor: true,
            pull: json!({}),
            force: None,
            context: None,
            branches: &["main", "pr-42"],
        }
    }
}

async fn checkout(case: Case) -> (Provided<()>, Arc<Git>) {
    let config = case.recorded_owner;
    let git = Arc::new(Git {
        calls: Mutex::default(),
        config: Mutex::new(
            config
                .map(|owner| (OWNER_KEY.to_owned(), owner.to_owned()))
                .into_iter()
                .collect(),
        ),
        is_ancestor: case.is_ancestor,
        branches: case
            .branches
            .iter()
            .map(|name| (*name).to_owned())
            .collect(),
    });
    let (api, _) = answering("/repos/acme/web/pulls/42", pull(&case.pull));
    let provider = TanStackSourceSourceControlProvider::make(api, git.clone());
    let done = provider
        .checkout_change_request(CheckoutChangeRequestInput {
            cwd: "/repo".to_owned(),
            context: case.context,
            reference: "42".to_owned(),
            force: case.force,
        })
        .await;
    (done, git)
}

// TanStackSourceSourceControlProvider.test.ts:122
#[tokio::test]
async fn refuses_a_pr_branch_not_made_for_this_pull_request_and_leaves_it_alone() {
    // An unrelated branch at the pull request's base is an ancestor of its head.
    let (done, git) = checkout(Case::default()).await;
    let detail = done.unwrap_err().detail;
    assert!(
        detail.contains("pr-42 was not made for pull request #42"),
        "{detail}"
    );
    assert!(!git.ran("checkout") && !git.ran("switch"));
    assert_eq!(git.config(OWNER_KEY), None);
}

// TanStackSourceSourceControlProvider.test.ts:138
#[tokio::test]
async fn moves_the_branch_it_made_for_the_pull_request_up_to_the_new_head() {
    let (done, git) = checkout(Case {
        recorded_owner: Some("acme/web#42"),
        ..Case::default()
    })
    .await;
    done.unwrap();
    let moves: Vec<String> = (git.calls().into_iter())
        .filter(|call| {
            ["checkout ", "switch ", "create "]
                .iter()
                .any(|command| call.starts_with(command))
        })
        .collect();
    assert_eq!(
        moves,
        [
            "checkout --no-track -B pr-42 refs/remotes/origin/pull/42 --",
            "switch pr-42",
        ]
    );
}

// TanStackSourceSourceControlProvider.test.ts:149
#[tokio::test]
async fn keeps_local_commits_on_its_own_branch_rather_than_moving_it() {
    let (done, git) = checkout(Case {
        recorded_owner: Some("acme/web#42"),
        is_ancestor: false,
        ..Case::default()
    })
    .await;
    let detail = done.unwrap_err().detail;
    assert!(
        detail.contains("has commits pull request #42 does not"),
        "{detail}"
    );
    assert!(!git.ran("checkout"));
}

// TanStackSourceSourceControlProvider.test.ts:159
// Source publishes no `refs/pull/<n>/head` for a private pull request, on either repository.
#[tokio::test]
async fn takes_a_private_pull_requests_branch_from_the_companion_repository() {
    let private = || json!({ "head": "acme:fix-thing", "headRepo": "acme/web.private" });
    let (done, forced) = checkout(Case {
        pull: private(),
        force: Some(true),
        ..Case::default()
    })
    .await;
    done.unwrap();
    assert!(forced.ran("checkout --no-track -B fix-thing refs/remotes/acme/fix-thing --"));
    let (done, git) = checkout(Case {
        pull: private(),
        ..Case::default()
    })
    .await;
    done.unwrap();
    assert_eq!(
        git.config("branch.fix-thing.pushRemote").as_deref(),
        Some("acme")
    );
    assert_eq!(
        git.calls(),
        [
            &format!("remote source {REMOTE}"),
            "remote acme https://source.tanstack.com/@acme/web.private.git",
            "fetch acme fix-thing:fix-thing",
            "upstream fix-thing acme/fix-thing",
            "switch fix-thing",
        ]
    );
}

#[tokio::test]
async fn fetches_a_new_fork_branch_through_the_selected_remote() {
    let (done, git) = checkout(Case {
        context: Some(SourceControlProviderContext {
            provider: SourceControlProviderInfo {
                kind: KIND.to_owned(),
                name: "TanStack Source".to_owned(),
                base_url: "https://source.tanstack.com".to_owned(),
            },
            remote_name: "upstream".to_owned(),
            remote_url: REMOTE.to_owned(),
            requested_host: None,
        }),
        branches: &["main"],
        ..Case::default()
    })
    .await;
    done.unwrap();
    assert_eq!(
        git.calls(),
        [
            "fetch --no-tags upstream +refs/pull/42/head:refs/remotes/upstream/pull/42",
            "create pr-42",
            "switch pr-42",
        ]
    );
    assert_eq!(git.config(OWNER_KEY).as_deref(), Some("acme/web#42"));
}

#[tokio::test]
async fn reads_and_creates_repositories() {
    let git = || {
        Arc::new(Git {
            calls: Mutex::default(),
            config: Mutex::default(),
            is_ancestor: true,
            branches: Vec::new(),
        })
    };
    let repository = json!({
        "owner": "Acme",
        "name": "Web",
        "defaultBranch": "trunk",
        "cloneUrl": "https://source.tanstack.com/@Acme/Web.git",
    });
    let expected = SourceControlRepositoryCloneUrls {
        name_with_owner: "Acme/Web".to_owned(),
        url: "https://source.tanstack.com/@Acme/Web.git".to_owned(),
        ssh_url: "https://source.tanstack.com/@Acme/Web.git".to_owned(),
    };
    let (api, seen) = answering("/repos/acme/web", repository.clone());
    let provider: Arc<dyn SourceControlProvider> =
        Arc::new(TanStackSourceSourceControlProvider::make(api, git()));
    let urls = provider
        .get_repository_clone_urls(GetRepositoryCloneUrlsInput {
            cwd: "/repo".to_owned(),
            repository: "acme/web".to_owned(),
            ..Default::default()
        })
        .await;
    assert_eq!(urls.unwrap(), expected);
    let branch = provider
        .get_default_branch(GetDefaultBranchInput {
            cwd: "/repo".to_owned(),
            context: None,
        })
        .await;
    assert_eq!(branch.unwrap().as_deref(), Some("trunk"));
    assert_eq!(seen.lock().unwrap().len(), 2);

    let (api, seen) = answering("/repos", repository);
    let provider = TanStackSourceSourceControlProvider::make(api, git());
    let created = provider
        .create_repository(CreateRepositoryInput {
            cwd: "/repo".to_owned(),
            repository: "acme/web".to_owned(),
            visibility: "private".to_owned(),
        })
        .await;
    assert_eq!(created.unwrap(), expected);
    assert_eq!(
        *seen.lock().unwrap(),
        [(
            "POST".to_owned(),
            "/repos".to_owned(),
            Some(json!({ "name": "web", "owner": "acme", "visibility": "private" }))
        )]
    );
}
