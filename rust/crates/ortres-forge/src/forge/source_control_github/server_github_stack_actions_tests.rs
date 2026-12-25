//! `packages/source-control-github/src/server/githubStackActions.test.ts`. GitHub and git are both
//! fakes: every request and command is recorded, and nothing leaves the process.

use std::collections::HashMap;
use std::sync::Mutex;

use futures::StreamExt;
use pretty_assertions::assert_eq;

use super::*;
use crate::forge::source_control_core::server_source_control_rate_limit;
use crate::forge::source_control_github::server_git_hub_app_sign_in::{
    Dependencies, GitHubAppSignIn,
};
use crate::forge::source_control_github::server_git_hub_credentials::{
    BoxFuture, GitHubCredentials, HostSettings,
};
use crate::forge::source_control_github::server_git_hub_quota;
use crate::forge::source_control_github::server_git_hub_request_policy::GitHubRequestPolicy;
use crate::forge::source_control_github::server_git_hub_rest::{HttpClient, HttpResponse};
use crate::server_git_hub_pull_request_api::PullRequestInput;
use crate::server_pull_request_provider::provider_diff_file_contents::PullRequestStackHead;
use crate::server_source_control_host::SourceControlProcessOutput;

type Call = Vec<String>;

struct NoSettings;

impl HostSettings for NoSettings {
    fn get(&self) -> BoxFuture<'_, Result<Value, Value>> {
        Box::pin(async { Ok(json!({})) })
    }
    fn get_with_secrets(&self, _kind: String) -> BoxFuture<'_, Result<Value, Value>> {
        self.get()
    }
    fn update(&self, _patch: Value) -> BoxFuture<'_, Result<Value, Value>> {
        self.get()
    }
}

fn words(head: &str, fields: &Value) -> Call {
    let fields = fields.as_object().into_iter().flatten();
    std::iter::once(head.to_owned())
        .chain(fields.map(|(key, value)| match value {
            Value::String(value) => format!("{key}={value}"),
            value => format!("{key}={value}"),
        }))
        .collect()
}

struct Fake {
    services: StackActionServices,
    calls: Arc<Mutex<Vec<Call>>>,
    git_calls: Arc<Mutex<Vec<Call>>>,
    /// Every wait, which takes no time but moves the clock.
    waits: Arc<Mutex<Vec<Duration>>>,
}

/// `fake`: GitHub gives these answers in order, and fails the test when asked for more.
fn fake(responses: Vec<Value>) -> Fake {
    let calls: Arc<Mutex<Vec<Call>>> = Arc::default();
    let seen = Arc::clone(&calls);
    let http: HttpClient = Arc::new(move |request| {
        let path = request.url.strip_prefix("https://api.github.com/");
        let path = path.expect("only the fake GitHub is asked");
        let body = request.body.as_deref().unwrap_or(b"null");
        let body: Value = serde_json::from_slice(body).unwrap();
        let graphql = path == "graphql";
        let call = if graphql {
            words(body["query"].as_str().unwrap(), &body["variables"])
        } else {
            words(path, &body)
        };
        let mut calls = seen.lock().unwrap();
        calls.push(call);
        let answer = responses.get(calls.len() - 1);
        let answer = answer.expect("Unexpected GitHub request").clone();
        let answer = if graphql {
            json!({ "data": answer })
        } else {
            answer
        };
        Box::pin(async move {
            Ok(HttpResponse {
                status: 200,
                headers: HashMap::from([(
                    "content-type".to_owned(),
                    "application/json".to_owned(),
                )]),
                body: futures::stream::iter([Ok(answer.to_string().into_bytes())]).boxed(),
            })
        })
    });
    let git_calls: Arc<Mutex<Vec<Call>>> = Arc::default();
    let seen = Arc::clone(&git_calls);
    let process: ProcessRun = Arc::new(move |input| {
        assert_eq!(input.command, "git");
        let answers_sha = ["rev-parse", "merge-base"].contains(&input.args[0].as_str());
        seen.lock().unwrap().push(input.args);
        Box::pin(async move {
            Ok(SourceControlProcessOutput {
                exit_code: json!(0),
                stdout: if answers_sha { "new-sha\n" } else { "" }.to_owned(),
                stderr: String::new(),
                stdout_truncated: false,
                stderr_truncated: false,
                stdout_invalid_utf8: None,
                stderr_invalid_utf8: None,
            })
        })
    });
    let sign_in = Arc::new(GitHubAppSignIn::make(Dependencies {
        settings: Arc::new(NoSettings),
        http_client: Arc::new(|_| Box::pin(async { Err("no network".to_owned()) })),
        client_id: None,
        now: Arc::new(|| 0.0),
        sleep: Arc::new(|_| Box::pin(async {})),
    }));
    let waits: Arc<Mutex<Vec<Duration>>> = Arc::default();
    let (waited, started) = (Arc::clone(&waits), Instant::now());
    let slept = Arc::clone(&waits);
    let clock = Clock {
        now: Arc::new(move || started + waited.lock().unwrap().iter().sum::<Duration>()),
        sleep: Arc::new(move |duration| {
            slept.lock().unwrap().push(duration);
            Box::pin(std::future::ready(()))
        }),
    };
    let policy = Arc::new(GitHubRequestPolicy::make(
        Arc::new(GitHubCredentials::make(
            Arc::new(NoSettings),
            Arc::new(|_| Box::pin(async { Err(json!({})) })),
            HashMap::from([("GH_TOKEN".to_owned(), "placeholder".to_owned())]),
            "/".to_owned(),
        )),
        Arc::clone(&sign_in),
        Arc::new(server_git_hub_quota::layer()),
        Arc::new(server_source_control_rate_limit::layer()),
    ));
    let api = Arc::new(GitHubRest::make(Arc::clone(&http), Arc::clone(&policy)));
    Fake {
        services: StackActionServices {
            client: Arc::new(GitHubGraphQlClient::layer(http, policy)),
            app_access: Arc::new(GitHubAppAccess::make(Arc::clone(&api), sign_in)),
            api,
            process,
            clock,
        },
        calls,
        git_calls,
        waits,
    }
}

impl Fake {
    async fn run(&self, input: &RunPullRequestActionInput) -> Result<(), RunStackActionError> {
        run_git_hub_stack_action(&self.services, &GitHubRequestContext::default(), input).await
    }

    async fn refusal(&self, input: &RunPullRequestActionInput) -> StackError {
        match self.run(input).await {
            Err(RunStackActionError::Stack(error)) => error,
            other => panic!("expected a stack error, got {other:?}"),
        }
    }

    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }

    /// The git commands that start with `name`.
    fn git(&self, name: &str) -> Vec<Call> {
        let calls = self.git_calls.lock().unwrap();
        calls
            .iter()
            .filter(|args| args[0] == name)
            .cloned()
            .collect()
    }
}

fn stack() -> Value {
    json!([{
        "number": 50,
        "url": "https://api.github.com/repos/acme/web/stacks/50",
        "base": { "ref": "main" },
        "pull_requests": [
            {
                "number": 1,
                "title": "Base",
                "head": { "ref": "base", "sha": "aaa" },
                "state": "closed",
                "merged_at": "2026-01-01T00:00:00Z",
            },
            {
                "number": 2,
                "title": "Middle",
                "head": { "ref": "middle", "sha": "bbb" },
                "state": "open",
                "draft": false,
            },
            {
                "number": 3,
                "title": "Top",
                "head": { "ref": "top", "sha": "ccc" },
                "state": "open",
                "draft": false,
            },
        ],
    }])
}

fn heads(heads: &[(i64, &str)]) -> Option<Vec<PullRequestStackHead>> {
    let heads = heads.iter().map(|(number, sha)| PullRequestStackHead {
        number: *number,
        head_sha: (*sha).to_owned(),
    });
    Some(heads.collect())
}

fn input(action: PullRequestAction) -> RunPullRequestActionInput {
    RunPullRequestActionInput {
        pull_request: PullRequestInput {
            cwd: "/repo".to_owned(),
            repository: "acme/web".to_owned(),
            host: "github.com".to_owned(),
            number: 3,
        },
        action,
        stack_number: Some(50),
        expected_stack_heads: heads(&[(2, "bbb"), (3, "ccc")]),
        expected_head_sha: None,
        remove_agent_credits_on_merge: None,
        merge_method: None,
        update_method: None,
    }
}

fn merge_of(number: u64, expected: &[(i64, &str)]) -> RunPullRequestActionInput {
    let mut input = input(PullRequestAction::Merge);
    input.pull_request.number = number;
    input.expected_stack_heads = heads(expected);
    input
}

fn pull_request(permission: Value, maintainer_can_modify: bool) -> Value {
    json!({
        "headRepository": { "viewerPermission": permission },
        "maintainerCanModify": maintainer_can_modify,
    })
}

fn access_of(first: Value, second: Value) -> Value {
    json!({
        "_0_repository": { "pullRequest": first },
        "_1_repository": { "pullRequest": second },
    })
}

fn writable() -> Value {
    pull_request(json!("WRITE"), false)
}

fn assert_contains(call: &Call, parts: &[&str]) {
    for part in parts {
        assert!(call.iter().any(|word| word == part), "{part} in {call:?}");
    }
}

// githubStackActions.test.ts:196
#[tokio::test]
async fn submits_one_atomic_merge_with_the_reviewed_head_and_respects_the_merge_queue() {
    let api = fake(vec![
        stack(),
        json!({ "status": "enqueued", "details": {} }),
    ]);
    let mut input = input(PullRequestAction::Merge);
    input.merge_method = Some(PullRequestMergeMethod::Squash);
    api.run(&input).await.unwrap();
    let calls = api.calls();
    assert_eq!(calls.len(), 2);
    assert_contains(
        &calls[1],
        &[
            "repos/acme/web/pulls/3/merge-async",
            "sha=ccc",
            "merge_action=default",
            "merge_method=squash",
        ],
    );
}

// githubStackActions.test.ts:208
#[tokio::test]
async fn merges_through_the_selected_layer_without_including_later_draft_layers() {
    let mut five_layers = stack();
    let layers = (1..=5).map(|number| {
        json!({
            "number": number,
            "head": { "ref": format!("layer-{number}"), "sha": format!("sha-{number}") },
            "state": "open",
            "draft": number > 3,
        })
    });
    five_layers[0]["pull_requests"] = layers.collect();
    let api = fake(vec![
        five_layers,
        json!({ "status": "merged", "details": {} }),
    ]);
    api.run(&merge_of(3, &[(1, "sha-1"), (2, "sha-2"), (3, "sha-3")]))
        .await
        .unwrap();
    let calls = api.calls();
    assert_eq!(calls.len(), 2);
    assert_contains(
        &calls[1],
        &[
            "repos/acme/web/pulls/3/merge-async",
            "sha=sha-3",
            "merge_action=default",
        ],
    );
}

// githubStackActions.test.ts:234
#[tokio::test]
async fn rejects_stale_reviewed_heads_below_a_selected_middle_layer() {
    let api = fake(vec![stack()]);
    let error = api.refusal(&merge_of(2, &[(2, "old-head")])).await;
    assert_eq!(error.tag(), "GitHubStackChangedError");
    assert_eq!(api.calls().len(), 1);
}

// githubStackActions.test.ts:247
#[tokio::test]
async fn does_not_merge_from_an_already_merged_layer() {
    let api = fake(vec![stack()]);
    let error = api.refusal(&merge_of(1, &[])).await;
    assert_eq!(error.tag(), "GitHubStackUnsupportedError");
    assert_eq!(api.calls().len(), 1);
}

// githubStackActions.test.ts:263
#[tokio::test]
async fn retains_stack_identity_and_a_rejection_response_without_a_message() {
    let rejection = json!({ "status": "failed", "details": {} });
    let api = fake(vec![stack(), rejection.clone()]);
    let error = api.refusal(&input(PullRequestAction::Merge)).await;
    assert_eq!(error.tag(), "GitHubStackMergeRejectedError");
    assert_eq!(
        error,
        StackError {
            identity: StackIdentity {
                repository: "acme/web".to_owned(),
                number: 3,
                stack_number: Some(50),
            },
            failure: StackFailure::MergeRejected { cause: rejection },
        }
    );
}

// githubStackActions.test.ts:281
#[tokio::test]
async fn refuses_the_entire_rebase_before_mutation_when_a_later_fork_denies_write_access() {
    let access = access_of(writable(), pull_request(json!("READ"), false));
    let api = fake(vec![stack(), access]);
    let error = api.refusal(&input(PullRequestAction::UpdateBranch)).await;
    assert_eq!(error.tag(), "GitHubStackPermissionError");
    assert_eq!(api.calls().len(), 2);
    assert!(api.git_calls.lock().unwrap().is_empty());
}

// githubStackActions.test.ts:302
#[tokio::test]
async fn allows_a_fork_that_explicitly_permits_maintainer_updates() {
    let access = access_of(writable(), pull_request(json!("READ"), true));
    let api = fake(vec![stack(), access]);
    api.run(&input(PullRequestAction::UpdateBranch))
        .await
        .unwrap();
    assert_eq!(api.git("push").len(), 2);
}

// githubStackActions.test.ts:317
#[tokio::test]
async fn rebases_for_a_github_app_which_github_gives_no_permission_to_read() {
    let unknown = || pull_request(Value::Null, false);
    let api = fake(vec![stack(), access_of(unknown(), unknown())]);
    api.run(&input(PullRequestAction::UpdateBranch))
        .await
        .unwrap();
    assert_eq!(api.git("push").len(), 2);
}

// githubStackActions.test.ts:333
#[tokio::test]
async fn rebases_the_open_layers_bottom_to_top_in_a_scratch_clone_each_onto_the_one_below() {
    let api = fake(vec![stack(), access_of(writable(), writable())]);
    api.run(&input(PullRequestAction::UpdateBranch))
        .await
        .unwrap();
    let calls = api.calls();
    assert_contains(
        &calls[1],
        &["_0_number=2", "_1_number=3", "_0_owner=acme", "_0_name=web"],
    );
    assert!(!calls.iter().any(|call| call[0].starts_with("mutation")));
    assert_eq!(
        api.git("rebase"),
        [
            ["rebase", "--quiet", "--onto", "origin/main", "aaa"],
            ["rebase", "--quiet", "--onto", "new-sha", "bbb"],
        ]
    );
    assert_eq!(
        api.git("push"),
        [
            [
                "push",
                "--quiet",
                "--force-with-lease=refs/heads/middle:bbb",
                "origin",
                "new-sha:refs/heads/middle",
            ],
            [
                "push",
                "--quiet",
                "--force-with-lease=refs/heads/top:ccc",
                "origin",
                "new-sha:refs/heads/top",
            ],
        ]
    );
}

#[tokio::test]
async fn polls_a_pending_merge_until_github_answers() {
    let pending = json!({ "status": "pending", "details": { "uuid": "a/b" } });
    let merged = json!({ "status": "merged", "details": {} });
    let api = fake(vec![stack(), pending.clone(), pending, merged]);
    api.run(&input(PullRequestAction::Merge)).await.unwrap();
    let polled = "repos/acme/web/pulls/3/merge-async/a%2Fb";
    assert_eq!(api.calls()[2..], [[polled], [polled]]);
    let seconds: Vec<u64> = (api.waits.lock().unwrap().iter())
        .map(Duration::as_secs)
        .collect();
    assert_eq!(seconds, [1, 2]);
}

#[tokio::test]
async fn stops_waiting_for_a_merge_after_five_minutes() {
    let pending = json!({ "status": "pending", "details": { "uuid": "a" } });
    let mut answers = vec![pending; 60];
    answers.insert(0, stack());
    let api = fake(answers);
    let error = api.refusal(&input(PullRequestAction::Merge)).await;
    assert_eq!(error.tag(), "GitHubStackMergePendingError");
    let waits = api.waits.lock().unwrap();
    assert!(waits.iter().all(|wait| *wait <= Duration::from_secs(10)));
    let waited: Duration = waits.iter().sum();
    assert!(waited >= MERGE_DEADLINE && waited < MERGE_DEADLINE + Duration::from_secs(10));
}

#[tokio::test]
async fn auto_merge_only_checks_the_layers_and_other_actions_ask_nothing() {
    let api = fake(vec![stack()]);
    api.run(&input(PullRequestAction::EnableAutoMerge))
        .await
        .unwrap();
    assert_eq!(api.calls().len(), 1);

    let api = fake(Vec::new());
    let runner = make_runner(api.services.clone());
    let context = GitHubRequestContext::default();
    let error = runner(context, input(PullRequestAction::Close)).await;
    let error = error.unwrap_err();
    assert_eq!(error.tag(), "GitHubStackUnsupportedError");
    assert_eq!(
        error.message(),
        "This operation is not supported for this stack."
    );
    assert!(api.calls().is_empty());
}
