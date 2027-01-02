#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
//! Ports of `GitLabPullRequestCli.test.ts` and `GitLabPullRequestCli.legacy.test.ts`.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::execute_mr::SubmitReviewInput;
use super::git_lab_unknown_label_error::{
    Execute, GitLabMergeRequestListBatch, GitLabPullRequestCli, GitLabPullRequestCliError,
};
use super::query::{ListPageInput, MergeRequestInput};
use super::section::ListMergeRequestsInput;
use super::stages::{ActionInput, DiffFileContentsInput, DiffInput};
use crate::forge::source_control_gitlab::server_git_lab_cli::git_lab_cli::ExecuteInput;
use crate::forge::source_control_gitlab::server_git_lab_cli::{
    ExecutionContext, GitLabCliCommandError, GitLabCliError,
};
use crate::server_pull_request_provider::ProviderListCursor;
use crate::server_pull_request_provider::provider_diff_file_contents::{
    PullRequestAction, PullRequestInvolvement, PullRequestListFilters, PullRequestMergeMethod,
    PullRequestReviewCommentDraft, PullRequestReviewPosition, PullRequestReviewVerdict,
};
use crate::server_source_control_host::SourceControlProcessOutput;

type Answer = Result<SourceControlProcessOutput, GitLabCliError>;

#[derive(Clone)]
struct Mock {
    calls: Arc<Mutex<Vec<ExecuteInput>>>,
    cli: GitLabPullRequestCli,
}

impl Mock {
    fn of(answer: impl Fn(&ExecuteInput) -> Answer + Send + Sync + 'static) -> Self {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        let execute: Execute = Arc::new(move |input| {
            let answered = answer(&input);
            seen.lock().unwrap().push(input);
            Box::pin(async move { answered })
        });
        Self {
            calls,
            cli: GitLabPullRequestCli::make(execute),
        }
    }

    /// `mockReturnValueOnce` in order.
    fn seq(answers: Vec<Answer>) -> Self {
        let queue = Mutex::new(VecDeque::from(answers));
        Self::of(move |_| {
            queue
                .lock()
                .unwrap()
                .pop_front()
                .expect("an unexpected call")
        })
    }

    fn count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }

    fn call(&self, index: usize) -> ExecuteInput {
        self.calls.lock().unwrap()[index].clone()
    }

    fn args(&self, index: usize) -> Vec<String> {
        self.call(index).args
    }

    fn path(&self, index: usize) -> String {
        self.args(index)[1].clone()
    }

    fn paths(&self) -> Vec<String> {
        (0..self.count()).map(|index| self.path(index)).collect()
    }

    fn body(&self, index: usize) -> Value {
        serde_json::from_str(self.call(index).stdin.as_deref().unwrap_or("{}")).unwrap()
    }

    fn method(&self, index: usize) -> Option<String> {
        let args = self.args(index);
        let at = args.iter().position(|arg| arg == "--method")?;
        args.get(at + 1).cloned()
    }

    fn param(&self, index: usize, name: &str) -> Option<String> {
        let path = self.path(index);
        let url = reqwest::Url::parse(&format!("https://gitlab.invalid/{path}")).unwrap();
        url.query_pairs()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
    }
}

fn output(stdout: impl Into<String>) -> SourceControlProcessOutput {
    SourceControlProcessOutput {
        exit_code: json!(0),
        stdout: stdout.into(),
        stderr: String::new(),
        stdout_truncated: false,
        stderr_truncated: false,
        stdout_invalid_utf8: Some(false),
        stderr_invalid_utf8: None,
    }
}

fn ok(stdout: impl Into<String>) -> Answer {
    Ok(output(stdout))
}

fn reply(value: Value) -> Answer {
    ok(value.to_string())
}

fn command_failure(cause: &str) -> Answer {
    Err(GitLabCliError::Command(GitLabCliCommandError {
        context: ExecutionContext {
            operation: "execute",
            command: "glab",
            cwd: "/w".to_string(),
            cause: Some(cause.to_string()),
        },
        user_facing_detail: None,
    }))
}

fn not_found() -> Answer {
    command_failure(
        &json!({ "_tag": "VcsProcessExitError", "failureKind": "not-found" }).to_string(),
    )
}

fn row(number: i64) -> Value {
    json!({
        "iid": number,
        "title": format!("Merge request {number}"),
        "web_url": format!("https://gitlab.com/acme/web/-/merge_requests/{number}"),
        "source_branch": "feat/page",
        "target_branch": "main",
        "created_at": "2026-07-01T00:00:00Z",
        "updated_at": "2026-07-02T00:00:00Z",
    })
}

fn merge_requests(count: i64, first: i64) -> Answer {
    reply(Value::Array((first..first + count).map(row).collect()))
}

const MR: MergeRequestInput<'static> = MergeRequestInput {
    cwd: "/w",
    host: None,
    repository: "acme/web",
    number: 7,
};

fn list(limit: usize) -> ListPageInput<'static> {
    ListPageInput {
        cwd: "/w",
        host: None,
        repository: "acme/web",
        state: "open",
        involvement: PullRequestInvolvement::All,
        viewer: "bilal",
        limit,
        query: None,
        cursor: None,
        filters: None,
    }
}

async fn listed(
    mock: &Mock,
    page: ListPageInput<'_>,
    graphql: bool,
) -> Result<GitLabMergeRequestListBatch, GitLabPullRequestCliError> {
    mock.cli
        .list_merge_requests(ListMergeRequestsInput { page, graphql })
        .await
}

fn numbers(batch: &GitLabMergeRequestListBatch) -> Vec<i64> {
    batch.items.iter().map(|item| item.number).collect()
}

fn cursor(delivered: i64, resume_after: Option<&str>) -> ProviderListCursor {
    ProviderListCursor {
        updated_before: "2026-07-03T00:00:00Z".to_string(),
        delivered,
        seen_at: None,
        resume_after: resume_after.map(str::to_string),
    }
}

fn graphql_list_page(numbers: &[i64], has_next_page: bool, end_cursor: Option<&str>) -> Answer {
    let nodes: Vec<Value> = numbers
        .iter()
        .map(|number| {
            json!({
                "iid": number.to_string(),
                "title": format!("Merge request {number}"),
                "webUrl": format!("https://gitlab.com/acme/web/-/merge_requests/{number}"),
                "createdAt": "2026-07-01T00:00:00Z",
                "updatedAt": "2026-07-02T00:00:00Z",
                "sourceBranch": "feat/page",
                "targetBranch": "main",
                "approved": true,
                "approvedBy": { "nodes": [{ "username": "julius" }] },
            })
        })
        .collect();
    reply(json!({ "data": {
        "metadata": { "enterprise": true },
        "project": { "mergeRequests": {
            "pageInfo": { "hasNextPage": has_next_page, "endCursor": end_cursor },
            "nodes": nodes,
        } },
    } }))
}

#[tokio::test]
async fn batches_approval_reads_at_gitlabs_page_limit_and_skips_an_empty_list() {
    let mock = Mock::of(|input| {
        let body: Value = serde_json::from_str(input.stdin.as_deref().unwrap()).unwrap();
        let nodes: Vec<Value> = body["variables"]["iids"]
            .as_array()
            .unwrap()
            .iter()
            .map(|iid| {
                json!({ "iid": iid, "approved": true,
                    "approvedBy": { "nodes": [{ "username": "reviewer" }] } })
            })
            .collect();
        reply(json!({ "data": {
            "metadata": { "enterprise": true },
            "project": { "mergeRequests": { "nodes": nodes } },
        } }))
    });
    let host = Some("gitlab.internal");
    assert!(
        mock.cli
            .get_list_states("/w", host, "acme/web", &[])
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(mock.count(), 0);
    let numbers: Vec<i64> = (1..=101).collect();
    let decisions = mock
        .cli
        .get_list_states("/w", host, "acme/web", &numbers)
        .await
        .unwrap();
    assert_eq!(mock.call(0).host.as_deref(), host);
    assert_eq!(mock.call(1).host.as_deref(), host);
    assert_eq!(decisions.len(), 101);
    assert!(decisions[&101].review_decision.is_some());
    assert_eq!(mock.count(), 2);
    let sizes: Vec<usize> = (0..2)
        .map(|index| {
            mock.body(index)["variables"]["iids"]
                .as_array()
                .unwrap()
                .len()
        })
        .collect();
    assert_eq!(sizes, [100, 1]);
    assert_eq!(
        mock.args(0),
        [
            "api",
            "graphql",
            "--method",
            "POST",
            "--input",
            "-",
            "--header",
            "Content-Type: application/json"
        ]
    );
}

#[tokio::test]
async fn asks_gitlab_for_one_row_more_than_the_page_to_probe_for_a_next_page() {
    let mock = Mock::seq(vec![merge_requests(3, 1)]);
    let batch = listed(&mock, list(10), false).await.unwrap();
    assert_eq!(batch.items.len(), 3);
    assert!(!batch.truncated);
    assert_eq!(batch.cursor_advance, 3);
    let path = mock.path(0);
    assert!(path.contains("projects/acme%2Fweb/merge_requests"));
    assert!(path.contains("per_page=11"));
    assert!(path.contains("state=opened"));
}

#[tokio::test]
async fn walks_pages_at_a_fixed_size_because_gitlab_pages_by_offset() {
    let mock = Mock::seq(vec![merge_requests(100, 1), merge_requests(100, 101)]);
    let batch = listed(&mock, list(150), false).await.unwrap();
    assert_eq!(batch.items.len(), 150);
    assert!(batch.truncated);
    for index in [0, 1] {
        assert!(mock.path(index).contains("per_page=100"));
    }
    assert!(mock.path(0).contains("page=1"));
    assert!(mock.path(1).contains("page=2"));
}

#[tokio::test]
async fn asks_gitlab_for_the_labels_author_and_draft_state_it_can_filter_on() {
    let mock = Mock::seq(vec![merge_requests(1, 1)]);
    let group = |names: &[&str]| {
        names
            .iter()
            .map(|name| name.to_string())
            .collect::<Vec<_>>()
    };
    let filters = PullRequestListFilters {
        labels: Some(vec![
            group(&["bug"]),
            group(&["size:S", "size:XS"]),
            group(&["a,b"]),
            group(&["None"]),
        ]),
        excluded_labels: Some(group(&["wontfix", "stale", "any"])),
        author: Some("@me".to_string()),
        draft: Some("only".to_string()),
        review: Some("approved".to_string()),
        ..Default::default()
    };
    let page = ListPageInput {
        filters: Some(&filters),
        ..list(10)
    };
    listed(&mock, page, false).await.unwrap();
    let param = |name| mock.param(0, name);
    assert_eq!(param("labels").as_deref(), Some("bug"));
    assert_eq!(param("not[labels]").as_deref(), Some("wontfix,stale"));
    assert_eq!(param("author_username").as_deref(), Some("bilal"));
    assert_eq!(param("wip").as_deref(), Some("yes"));
    assert_eq!(param("approved_by_usernames[]").as_deref(), Some("Any"));
}

#[tokio::test]
async fn narrows_by_approval_only_where_gitlab_returns_every_row_the_decision_keeps() {
    let mock = Mock::of(|_| merge_requests(1, 1));
    for review in ["none", "review-required", "changes-requested"] {
        let filters = PullRequestListFilters {
            review: Some(review.to_string()),
            ..Default::default()
        };
        let page = ListPageInput {
            filters: Some(&filters),
            ..list(10)
        };
        listed(&mock, page, false).await.unwrap();
    }
    let sent: Vec<_> = (0..3)
        .map(|call| {
            (
                mock.param(call, "approved_by_ids[]"),
                mock.param(call, "approved_by_usernames[]"),
            )
        })
        .collect();
    assert_eq!(
        sent,
        [(Some("None".to_string()), None), (None, None), (None, None)]
    );
}

#[tokio::test]
async fn lists_through_graphql_with_the_filters_gitlab_narrows_there_declaring_only_those() {
    let mock = Mock::of(|_| graphql_list_page(&[1], false, None));
    let filters = PullRequestListFilters {
        labels: Some(vec![
            vec!["bug".to_string()],
            vec!["size:S".to_string(), "size:XS".to_string()],
        ]),
        excluded_labels: Some(vec!["wontfix".to_string()]),
        author: Some("octocat".to_string()),
        draft: Some("hide".to_string()),
        review: Some("changes-requested".to_string()),
        ..Default::default()
    };
    let resume = cursor(10, Some("eyJpZCI6IjEifQ"));
    let page = ListPageInput {
        query: Some(" page "),
        cursor: Some(&resume),
        filters: Some(&filters),
        ..list(10)
    };
    listed(&mock, page, true).await.unwrap();
    let body = mock.body(0);
    assert_eq!(
        body["variables"],
        json!({
            "fullPath": "acme/web",
            "first": 10,
            "after": "eyJpZCI6IjEifQ",
            "state": "opened",
            "authorUsername": "octocat",
            "search": "page",
            "labels": ["bug"],
            "draft": false,
            "reviewStates": ["REQUESTED_CHANGES"],
            "notLabels": ["wontfix"],
        })
    );
    let query = body["query"].as_str().unwrap();
    assert!(query.contains("reviewStates: $reviewStates"));
    assert!(query.contains("not: { labels: $notLabels }"));
    assert!(!query.contains("$approvedBy"));

    // Beside a reviewer, GitLab would match only that reviewer's own state.
    let filters = PullRequestListFilters {
        review: Some("changes-requested".to_string()),
        ..Default::default()
    };
    let page = ListPageInput {
        involvement: PullRequestInvolvement::Reviewing,
        filters: Some(&filters),
        ..list(10)
    };
    listed(&mock, page, true).await.unwrap();
    let variables = &mock.body(1)["variables"];
    assert_eq!(variables["reviewerUsername"], "bilal");
    assert!(variables.get("reviewStates").is_none());
}

#[tokio::test]
async fn walks_graphql_pages_by_gitlabs_cursor_and_hands_the_last_one_back() {
    let mock = Mock::seq(vec![
        graphql_list_page(&[1, 2], true, Some("c1")),
        graphql_list_page(&[3], true, Some("c2")),
    ]);
    let filters = PullRequestListFilters {
        review: Some("approved".to_string()),
        ..Default::default()
    };
    let page = ListPageInput {
        filters: Some(&filters),
        ..list(3)
    };
    let batch = listed(&mock, page, true).await.unwrap();
    assert!(batch.truncated);
    assert_eq!(batch.cursor_advance, 3);
    assert_eq!(batch.resume_after.as_deref(), Some("c2"));
    assert_eq!(numbers(&batch), [1, 2, 3]);
    assert!(batch.list_states.as_ref().unwrap().contains_key(&3));
    let first = &mock.body(0)["variables"];
    assert_eq!(
        (&first["first"], &first["after"], &first["approvedBy"]),
        (&json!(3), &Value::Null, &json!(["Any"]))
    );
    let second = &mock.body(1)["variables"];
    assert_eq!(
        (&second["first"], &second["after"]),
        (&json!(1), &json!("c1"))
    );
}

#[tokio::test]
async fn reads_rest_for_a_rest_cursor_and_when_a_first_graphql_read_or_command_fails() {
    let mock = Mock::seq(vec![
        merge_requests(1, 1),
        reply(json!({ "errors": [{ "message": "Field 'search' doesn't exist" }] })),
        merge_requests(1, 1),
        reply(json!({ "errors": [] })),
        command_failure("502 Bad Gateway"),
        merge_requests(1, 2),
    ]);
    let rest = cursor(10, None);
    let resumed_cursor = cursor(10, Some("c1"));
    let page = ListPageInput {
        cursor: Some(&rest),
        ..list(10)
    };
    listed(&mock, page, true).await.unwrap();
    let fell_back = listed(&mock, list(10), true).await.unwrap();
    // A resumed GraphQL read stays on GraphQL and fails, since REST would read `delivered` as an offset.
    let page = ListPageInput {
        cursor: Some(&resumed_cursor),
        ..list(10)
    };
    let resumed = listed(&mock, page, false).await;
    let command_failed = listed(&mock, list(10), true).await.unwrap();

    assert_eq!(numbers(&fell_back), [1]);
    assert_eq!(fell_back.resume_after, None);
    let paths: Vec<String> = mock
        .paths()
        .iter()
        .map(|path| path.split('?').next().unwrap().to_string())
        .collect();
    let rest_path = "projects/acme%2Fweb/merge_requests";
    assert_eq!(
        paths,
        [
            rest_path, "graphql", rest_path, "graphql", "graphql", rest_path
        ]
    );
    assert_eq!(numbers(&command_failed), [2]);
    assert!(matches!(resumed, Err(GitLabPullRequestCliError::Read(_))));
}

#[tokio::test]
async fn carries_on_from_the_number_of_rows_already_delivered() {
    let mock = Mock::seq(vec![merge_requests(3, 1)]);
    let delivered = cursor(10, None);
    let page = ListPageInput {
        cursor: Some(&delivered),
        ..list(10)
    };
    listed(&mock, page, false).await.unwrap();
    let path = mock.path(0);
    assert!(!path.contains("updated_before="));
    for part in [
        "order_by=updated_at",
        "with_labels_details=true",
        "per_page=11",
        "page=1",
    ] {
        assert!(path.contains(part), "{part}");
    }
}

#[tokio::test]
async fn advances_beyond_several_pages_sharing_the_cursor_timestamp() {
    let mock = Mock::seq(vec![merge_requests(11, 144), merge_requests(11, 155)]);
    let delivered = cursor(150, None);
    let page = ListPageInput {
        cursor: Some(&delivered),
        ..list(10)
    };
    let batch = listed(&mock, page, false).await.unwrap();
    assert!(mock.path(0).contains("per_page=11"));
    assert!(mock.path(0).contains("page=14"));
    assert!(mock.path(1).contains("page=15"));
    assert_eq!(numbers(&batch), (151..=160).collect::<Vec<_>>());
    assert!(batch.truncated);
}

#[tokio::test]
async fn advances_the_cursor_through_malformed_raw_rows() {
    let mock = Mock::seq(vec![reply(json!([{ "iid": "malformed" }, row(1), row(2)]))]);
    let batch = listed(&mock, list(2), false).await.unwrap();
    assert_eq!(numbers(&batch), [1, 2]);
    assert_eq!(batch.cursor_advance, 3);
    assert!(batch.truncated);
}

#[tokio::test]
async fn url_encodes_a_search_so_it_cannot_add_a_parameter_of_its_own() {
    let mock = Mock::seq(vec![ok("[]")]);
    let page = ListPageInput {
        query: Some("-a&per_page=1 \"b\""),
        ..list(10)
    };
    listed(&mock, page, false).await.unwrap();
    let path = mock.path(0);
    assert!(path.contains("search=-a%26per_page%3D1%20%22b%22"));
    assert_eq!(path.matches("per_page=").count(), 1);
}

#[tokio::test]
async fn stops_walking_on_a_short_page() {
    let mock = Mock::seq(vec![merge_requests(40, 1)]);
    let batch = listed(&mock, list(150), false).await.unwrap();
    assert_eq!(batch.items.len(), 40);
    assert!(!batch.truncated);
    assert_eq!(mock.count(), 1);
}

#[tokio::test]
async fn reads_a_page_of_merge_requests_larger_than_the_vcs_default_output_limit() {
    const DEFAULT: usize = 1_000_000;
    let rows: Vec<Value> = (1..=100)
        .map(|number| {
            let mut entry = row(number);
            entry["description"] = json!("x".repeat(20_000));
            entry
        })
        .collect();
    let response = Value::Array(rows).to_string();
    assert!(response.len() > DEFAULT);
    let mock = Mock::of(move |input| {
        let limit = input.max_output_bytes.unwrap_or(DEFAULT);
        if limit >= response.len() {
            ok(response.clone())
        } else {
            let mut cut = output(&response[..limit]);
            cut.stdout_truncated = true;
            Ok(cut)
        }
    });
    let batch = listed(&mock, list(99), false).await.unwrap();
    assert_eq!(batch.items.len(), 99);
    assert!(batch.truncated);
}

#[tokio::test]
async fn stops_walking_when_every_row_on_a_page_fails_to_decode() {
    let mock = Mock::of(|_| reply(Value::Array(vec![json!({ "iid": "nope" }); 100])));
    let batch = listed(&mock, list(150), false).await.unwrap();
    assert!(batch.items.is_empty());
    assert_eq!(mock.count(), 2);
}

fn merge_request_json(overrides: Value) -> Value {
    let mut body = row(7);
    body["author"] = json!({ "id": 1, "username": "bilal" });
    for (key, value) in overrides.as_object().unwrap() {
        body[key] = value.clone();
    }
    body
}

fn diff_refs(head: &str) -> Value {
    merge_request_json(json!({
        "diff_refs": { "base_sha": "base", "head_sha": head, "start_sha": "start" }
    }))
}

fn action(
    action: PullRequestAction,
    merge_method: Option<PullRequestMergeMethod>,
) -> ActionInput<'static> {
    ActionInput {
        target: MR,
        action,
        merge_method,
        merge_trains_enabled: false,
        expected_head_sha: None,
        remove_agent_credits_on_merge: false,
    }
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| arg.to_string()).collect()
}

/// `$action with $mergeMethod succeeds on a project requiring the current source SHA`.
async fn current_source_sha(
    kind: PullRequestAction,
    auto_merge: &str,
    method: PullRequestMergeMethod,
) {
    let rebase = method == PullRequestMergeMethod::Rebase;
    for head in ["first-head", "updated-head"] {
        let current = Arc::new(Mutex::new(head.to_string()));
        let rebased = format!("{head}-rebased");
        let after = rebased.clone();
        let mock = Mock::of(move |input| {
            let args = &input.args;
            if args[0] == "mr" && args[1] == "rebase" {
                *current.lock().unwrap() = after.clone();
                return ok("");
            }
            let now = current.lock().unwrap().clone();
            if args[0] == "api" {
                return reply(diff_refs(&now));
            }
            let sha = args.iter().position(|arg| arg == "--sha");
            if args.iter().any(|arg| arg == "--rebase")
                || sha.and_then(|at| args.get(at + 1)) != Some(&now)
            {
                return command_failure("SHA must match the current source branch HEAD");
            }
            ok("")
        });
        mock.cli
            .run_merge_request_action(action(kind, Some(method)))
            .await
            .unwrap();
        let mut expected = Vec::new();
        if rebase {
            expected.push(strings(&["mr", "rebase", "7", "--repo", "acme/web"]));
        }
        expected.push(strings(&["api", "projects/acme%2Fweb/merge_requests/7"]));
        let mut merge = strings(&["mr", "merge", "7", "--repo", "acme/web"]);
        merge.extend([format!("--auto-merge={auto_merge}"), "--yes".to_string()]);
        if method == PullRequestMergeMethod::Squash {
            merge.push("--squash".to_string());
        }
        let sha = if rebase { rebased.as_str() } else { head };
        merge.extend(strings(&["--sha", sha]));
        expected.push(merge);
        let calls: Vec<Vec<String>> = (0..mock.count()).map(|index| mock.args(index)).collect();
        assert_eq!(calls, expected);
    }
}

#[tokio::test]
async fn merge_with_squash_succeeds_on_a_project_requiring_the_current_source_sha() {
    current_source_sha(
        PullRequestAction::Merge,
        "false",
        PullRequestMergeMethod::Squash,
    )
    .await;
}

#[tokio::test]
async fn enable_auto_merge_with_squash_succeeds_on_a_project_requiring_the_current_source_sha() {
    current_source_sha(
        PullRequestAction::EnableAutoMerge,
        "true",
        PullRequestMergeMethod::Squash,
    )
    .await;
}

#[tokio::test]
async fn merge_with_rebase_succeeds_on_a_project_requiring_the_current_source_sha() {
    current_source_sha(
        PullRequestAction::Merge,
        "false",
        PullRequestMergeMethod::Rebase,
    )
    .await;
}

#[tokio::test]
async fn merges_pinned_to_the_head_the_caller_reviewed_not_the_one_it_reads() {
    let answer = |input: &ExecuteInput| {
        if input.args[0] == "api" {
            reply(diff_refs("pushed-head"))
        } else {
            ok("")
        }
    };
    let mock = Mock::of(answer);
    let mut merge = action(
        PullRequestAction::Merge,
        Some(PullRequestMergeMethod::Squash),
    );
    merge.expected_head_sha = Some("reviewed-head");
    mock.cli.run_merge_request_action(merge).await.unwrap();
    let args = mock.args(mock.count() - 1);
    let at = args.iter().position(|arg| arg == "--sha").unwrap();
    assert_eq!(args[at + 1], "reviewed-head");

    // A rebase cannot be pinned, so a head that moved refuses it before rebasing.
    let mock = Mock::of(answer);
    merge.merge_method = Some(PullRequestMergeMethod::Rebase);
    let refused = mock.cli.run_merge_request_action(merge).await;
    assert!(matches!(
        refused,
        Err(GitLabPullRequestCliError::MutationRefused(_))
    ));
    assert!((0..mock.count()).all(|index| mock.args(index)[1] != "rebase"));
}

#[tokio::test]
async fn explains_a_refused_merge_with_the_rule_gitlab_reports() {
    let api_calls = Arc::new(Mutex::new(0usize));
    let seen = api_calls.clone();
    let mock = Mock::of(move |input| {
        if input.args[0] == "api" {
            let mut calls = seen.lock().unwrap();
            *calls += 1;
            return if *calls == 1 {
                reply(diff_refs("head"))
            } else {
                reply(merge_request_json(json!({
                    "merge_status": "can_be_merged",
                    "detailed_merge_status": "discussions_not_resolved",
                    "has_conflicts": false,
                })))
            };
        }
        command_failure(&json!({ "_tag": "VcsProcessExitError" }).to_string())
    });

    let error = mock
        .cli
        .run_merge_request_action(action(PullRequestAction::Merge, None))
        .await
        .expect_err("GitLab refuses the merge");

    assert!(matches!(
        &error,
        GitLabPullRequestCliError::MutationRefused(_)
    ));
    assert_eq!(
        error.detail(),
        "GitLab refused it: all threads must be resolved first"
    );
    assert_eq!(mock.count(), 3);
    assert_eq!(mock.path(2), "projects/acme%2Fweb/merge_requests/7");
}

#[tokio::test]
async fn does_not_explain_a_merge_that_failed_without_an_exit() {
    let mock = Mock::of(|input| {
        if input.args[0] == "api" {
            reply(diff_refs("head"))
        } else {
            command_failure("timeout")
        }
    });
    let error = mock
        .cli
        .run_merge_request_action(action(PullRequestAction::Merge, None))
        .await
        .expect_err("the merge fails");
    assert!(!matches!(
        error,
        GitLabPullRequestCliError::MutationRefused(_)
    ));
    assert_eq!(mock.count(), 2);
}

const MERGE_CREDITS: &str =
    "Co-authored-by: Ada <ada@example.com>\nCo-authored-by: Claude <noreply@anthropic.com>";
const CLEAN_MERGE: &str =
    "Merge branch 'feature' into 'main'\n\nAdd thing\n\nCo-authored-by: Ada <ada@example.com>";
const CODEX_SQUASH: &str = "Add thing\n\nCo-authored-by: Codex <noreply@openai.com>";

fn messages_mock(merge_request: Value) -> Mock {
    Mock::of(move |input| {
        if input.args[1] == "graphql" {
            reply(json!({ "data": { "project": { "mergeRequest": merge_request } } }))
        } else if input.args[0] == "api" {
            reply(diff_refs("head"))
        } else {
            ok("")
        }
    })
}

/// `removes agent credits from GitLab's default messages`.
async fn removes_credits(
    method: PullRequestMergeMethod,
    squash_on_merge: bool,
    squash: &str,
    flags: &[&str],
) {
    let mock = messages_mock(json!({
        "title": "Add thing",
        "squashOnMerge": squash_on_merge,
        "defaultMergeCommitMessage":
            format!("Merge branch 'feature' into 'main'\n\nAdd thing\n\n{MERGE_CREDITS}"),
        "defaultSquashCommitMessage": squash,
    }));
    let mut merge = action(PullRequestAction::Merge, Some(method));
    merge.remove_agent_credits_on_merge = true;
    mock.cli.run_merge_request_action(merge).await.unwrap();
    let mut expected = strings(&[
        "mr",
        "merge",
        "7",
        "--repo",
        "acme/web",
        "--auto-merge=false",
        "--yes",
    ]);
    expected.extend(strings(flags));
    assert_eq!(mock.args(mock.count() - 1), expected);
}

#[tokio::test]
async fn removes_agent_credits_for_a_squash_without_squash_on_merge() {
    removes_credits(
        PullRequestMergeMethod::Squash,
        false,
        CODEX_SQUASH,
        &[
            "--squash",
            "--sha",
            "head",
            "--message",
            CLEAN_MERGE,
            "--squash-message",
            "Add thing",
        ],
    )
    .await;
}

#[tokio::test]
async fn removes_agent_credits_for_a_merge_without_squash_on_merge() {
    removes_credits(
        PullRequestMergeMethod::Merge,
        false,
        CODEX_SQUASH,
        &["--sha", "head", "--message", CLEAN_MERGE],
    )
    .await;
}

#[tokio::test]
async fn removes_agent_credits_for_a_merge_with_squash_on_merge() {
    removes_credits(
        PullRequestMergeMethod::Merge,
        true,
        CODEX_SQUASH,
        &[
            "--sha",
            "head",
            "--message",
            CLEAN_MERGE,
            "--squash",
            "--squash-message",
            "Add thing",
        ],
    )
    .await;
}

#[tokio::test]
async fn removes_agent_credits_from_a_squash_message_that_is_only_a_credit() {
    removes_credits(
        PullRequestMergeMethod::Squash,
        false,
        "Co-authored-by: Codex <noreply@openai.com>",
        &[
            "--squash",
            "--sha",
            "head",
            "--message",
            CLEAN_MERGE,
            "--squash-message",
            "Add thing",
        ],
    )
    .await;
}

#[tokio::test]
async fn keeps_gitlabs_merge_messages_when_they_carry_no_agent_credits() {
    let mock = messages_mock(json!({
        "defaultMergeCommitMessage": "Merge branch 'feature' into 'main'",
        "defaultSquashCommitMessage": "Add thing",
    }));
    let mut merge = action(
        PullRequestAction::EnableAutoMerge,
        Some(PullRequestMergeMethod::Squash),
    );
    merge.remove_agent_credits_on_merge = true;
    mock.cli.run_merge_request_action(merge).await.unwrap();
    assert_eq!(
        mock.args(mock.count() - 1),
        strings(&[
            "mr",
            "merge",
            "7",
            "--repo",
            "acme/web",
            "--auto-merge=true",
            "--yes",
            "--squash",
            "--sha",
            "head"
        ])
    );
}

async fn no_diff_revisions(kind: PullRequestAction) {
    let mock = Mock::of(|_| reply(merge_request_json(json!({ "diff_refs": null }))));
    let result = mock
        .cli
        .run_merge_request_action(action(kind, Some(PullRequestMergeMethod::Squash)))
        .await;
    assert_eq!(mock.count(), 1);
    assert_eq!(
        mock.args(0),
        ["api", "projects/acme%2Fweb/merge_requests/7"]
    );
    assert!(matches!(
        result,
        Err(GitLabPullRequestCliError::DiffRefsUnavailable(_))
    ));
}

#[tokio::test]
async fn does_not_run_merge_when_gitlab_has_no_diff_revisions() {
    no_diff_revisions(PullRequestAction::Merge).await;
}

#[tokio::test]
async fn does_not_run_enable_auto_merge_when_gitlab_has_no_diff_revisions() {
    no_diff_revisions(PullRequestAction::EnableAutoMerge).await;
}

#[tokio::test]
async fn reverts_a_merged_merge_request_onto_a_new_branch_and_opens_a_merge_request() {
    let merge_commit = "dac72fa101758a44b0068a23666559920a74478f";
    let mock = Mock::of(move |input| {
        if input.stdin.is_none() {
            reply(merge_request_json(json!({
                "state": "merged",
                "merge_commit_sha": merge_commit,
                "squash_commit_sha": "cb2d9f660ebe946e5056ae98993db5ea72b9bad1",
            })))
        } else {
            ok("{}")
        }
    });
    mock.cli
        .run_merge_request_action(action(PullRequestAction::Revert, None))
        .await
        .unwrap();
    let calls: Vec<(String, Value)> = (0..mock.count())
        .map(|index| (mock.path(index), mock.body(index)))
        .collect();
    let branch = "revert-dac72fa1";
    assert_eq!(
        calls,
        [
            (
                "projects/acme%2Fweb/merge_requests/7".to_string(),
                json!({})
            ),
            (
                "projects/acme%2Fweb/repository/branches".to_string(),
                json!({ "branch": branch, "ref": "main" })
            ),
            (
                format!("projects/acme%2Fweb/repository/commits/{merge_commit}/revert"),
                json!({ "branch": branch })
            ),
            (
                "projects/acme%2Fweb/merge_requests".to_string(),
                json!({
                    "source_branch": branch,
                    "target_branch": "main",
                    "title": "Revert \"Merge request 7\"",
                    "description": "This reverts merge request !7",
                    "remove_source_branch": true,
                })
            ),
        ]
    );
}

fn merged_without_sha(input: &ExecuteInput, failing: &str) -> Answer {
    if input.args[1].ends_with(failing) && input.args.iter().any(|arg| arg == "POST") {
        return command_failure("GitLab rejected the write");
    }
    reply(merge_request_json(json!({
        "state": "merged", "merge_commit_sha": null, "squash_commit_sha": "abc12345ff"
    })))
}

async fn deletes_the_revert_branch(failing: &'static str) {
    let mock = Mock::of(move |input| merged_without_sha(input, failing));
    let result = mock
        .cli
        .run_merge_request_action(action(PullRequestAction::Revert, None))
        .await;
    assert!(result.is_err());
    assert_eq!(
        mock.args(mock.count() - 1)[1..4],
        [
            "projects/acme%2Fweb/repository/branches/revert-abc12345",
            "--method",
            "DELETE"
        ]
    );
}

#[tokio::test]
async fn deletes_the_revert_branch_when_the_revert_conflicts() {
    deletes_the_revert_branch("/revert").await;
}

#[tokio::test]
async fn deletes_the_revert_branch_when_the_request_is_interrupted() {
    let calls = Arc::new(Mutex::new(Vec::<ExecuteInput>::new()));
    let seen = calls.clone();
    let execute: Execute = Arc::new(move |input| {
        let interrupted =
            input.args[1].ends_with("/revert") && input.args.iter().any(|arg| arg == "POST");
        let answered = merged_without_sha(&input, "no write fails");
        seen.lock().unwrap().push(input);
        Box::pin(async move {
            if interrupted {
                std::future::pending::<()>().await;
            }
            answered
        })
    });
    let cli = GitLabPullRequestCli::make(execute);
    let mut revert =
        Box::pin(cli.run_merge_request_action(action(PullRequestAction::Revert, None)));
    assert!(futures::poll!(revert.as_mut()).is_pending());
    drop(revert);
    tokio::task::yield_now().await;
    let last = calls.lock().unwrap().last().unwrap().args.clone();
    assert_eq!(
        last[1..4],
        [
            "projects/acme%2Fweb/repository/branches/revert-abc12345",
            "--method",
            "DELETE"
        ]
    );
}

#[tokio::test]
async fn deletes_the_revert_branch_when_opening_the_merge_request_fails() {
    deletes_the_revert_branch("/merge_requests").await;
}

fn commit_json(id: &str) -> Value {
    json!({ "id": id, "title": "Commit", "committed_date": "2026-07-01T00:00:00Z" })
}

fn unsquashed(state: &str) -> Value {
    merge_request_json(json!({
        "state": state, "merge_commit_sha": null, "squash_commit_sha": null
    }))
}

#[tokio::test]
async fn reverts_the_sole_commit_of_a_fast_forward_merge_without_squash() {
    let mock = Mock::seq(vec![
        reply(unsquashed("merged")),
        reply(json!([commit_json("1111111122")])),
        ok("{}"),
        ok("{}"),
        ok("{}"),
    ]);
    mock.cli
        .run_merge_request_action(action(PullRequestAction::Revert, None))
        .await
        .unwrap();
    assert_eq!(
        mock.path(1),
        "projects/acme%2Fweb/merge_requests/7/commits?per_page=2"
    );
    assert_eq!(
        mock.body(2),
        json!({ "branch": "revert-11111111", "ref": "main" })
    );
}

#[tokio::test]
async fn refuses_to_revert_several_commits_of_a_fast_forward_merge_without_squash() {
    let mock = Mock::seq(vec![
        reply(unsquashed("merged")),
        reply(json!([
            commit_json("1111111122"),
            commit_json("2222222233")
        ])),
    ]);
    let result = mock
        .cli
        .run_merge_request_action(action(PullRequestAction::Revert, None))
        .await;
    assert_eq!(
        mock.path(1),
        "projects/acme%2Fweb/merge_requests/7/commits?per_page=2"
    );
    assert!(matches!(
        result,
        Err(GitLabPullRequestCliError::RevertUnavailable(_))
    ));
}

#[tokio::test]
async fn refuses_to_revert_a_merge_request_that_is_not_merged_before_any_write() {
    let mock = Mock::seq(vec![reply(unsquashed("opened"))]);
    let result = mock
        .cli
        .run_merge_request_action(action(PullRequestAction::Revert, None))
        .await;
    assert!(matches!(
        result,
        Err(GitLabPullRequestCliError::RevertUnavailable(error))
            if error.reason == super::GitLabRevertUnavailableReason::NotMerged
    ));
    assert_eq!(mock.count(), 1);
}

#[tokio::test]
async fn sends_a_comment_body_over_stdin_never_in_argv() {
    let mock = Mock::seq(vec![ok("")]);
    mock.cli.comment_on_merge_request(MR, "true").await.unwrap();
    assert_eq!(
        mock.args(0),
        [
            "api",
            "projects/acme%2Fweb/merge_requests/7/notes",
            "--method",
            "POST",
            "--input",
            "-",
            "--header",
            "Content-Type: application/json"
        ]
    );
    assert_eq!(mock.call(0).stdin.as_deref(), Some("{\"body\":\"true\"}"));
}

fn diff_page(first: i64, count: i64) -> Answer {
    reply(Value::Array(
        (first..first + count)
            .map(|index| {
                json!({
                    "old_path": format!("src/{index}.ts"),
                    "new_path": format!("src/{index}.ts"),
                    "diff": "@@ -1 +1 @@\n-a\n+b\n",
                })
            })
            .collect(),
    ))
}

fn diff(cursor: Option<&'static str>) -> DiffInput<'static> {
    DiffInput {
        target: MR,
        commit: None,
        cursor,
        path: None,
    }
}

#[tokio::test]
async fn reads_one_diff_page_and_hands_back_the_cursor_for_the_next() {
    let mock = Mock::seq(vec![diff_page(0, 100)]);
    let slice = mock.cli.get_merge_request_diff(diff(None)).await.unwrap();
    assert_eq!(mock.count(), 1);
    assert!(slice.next_cursor.is_some());
    assert!(!slice.truncated);
    assert!(
        mock.path(0)
            .contains("merge_requests/7/diffs?per_page=30&page=1")
    );
}

#[tokio::test]
async fn counts_a_file_gitlab_withheld_as_too_large_and_offers_to_read_it_alone() {
    let mock = Mock::seq(vec![
        reply(json!([
            { "old_path": "src/a.ts", "new_path": "src/a.ts", "diff": "@@ -1 +1 @@\n-a\n+b\n" },
            { "old_path": "src/huge.txt", "new_path": "src/huge.txt", "diff": "", "too_large": true },
        ])),
        reply(json!({ "data": { "project": { "mergeRequest": {
            "diffStatsSummary": { "fileCount": 2 },
            "diffStats": [
                { "path": "src/a.ts", "additions": 1, "deletions": 1 },
                { "path": "src/huge.txt", "additions": 20000, "deletions": 0 },
            ],
        } } } })),
    ]);
    let slice = mock.cli.get_merge_request_diff(diff(None)).await.unwrap();
    let omitted = slice.omitted_file_stats.unwrap();
    assert_eq!(omitted.len(), 1);
    assert_eq!(
        (
            omitted[0].path.as_str(),
            omitted[0].additions,
            omitted[0].deletions
        ),
        ("src/huge.txt", 20000, 0)
    );
    assert_eq!(slice.withheld_files_readable, Some(true));
}

#[tokio::test]
async fn reads_one_withheld_files_section_from_the_merge_requests_raw_diff() {
    let raw = [
        "diff --git a/src/a.ts b/src/a.ts",
        "--- a/src/a.ts",
        "+++ b/src/a.ts",
        "@@ -1 +1 @@",
        "-a",
        "+b",
        "diff --git a/src/huge.txt b/src/huge.txt",
        "new file mode 100644",
        "--- /dev/null",
        "+++ b/src/huge.txt",
        "@@ -0,0 +1,2 @@",
        "+one",
        "+two",
        "",
    ]
    .join("\n");
    let mock = Mock::seq(vec![ok(raw)]);
    let input = DiffInput {
        path: Some("src/huge.txt"),
        ..diff(None)
    };
    let slice = mock.cli.get_merge_request_diff(input).await.unwrap();
    assert_eq!(
        mock.path(0),
        "projects/acme%2Fweb/merge_requests/7/raw_diffs"
    );
    assert_eq!(
        slice.patch,
        "diff --git a/src/huge.txt b/src/huge.txt\nnew file mode 100644\n--- /dev/null\n+++ b/src/huge.txt\n@@ -0,0 +1,2 @@\n+one\n+two\n"
    );
}

#[tokio::test]
async fn pages_a_merge_request_diff_30_files_at_a_time_which_gitlab_157_to_1710_accept() {
    let mock = Mock::seq(vec![diff_page(0, 30), diff_page(30, 30), diff_page(60, 5)]);
    let mut patch = String::new();
    let mut cursor: Option<String> = None;
    loop {
        let input = DiffInput {
            cursor: cursor.as_deref(),
            ..diff(None)
        };
        let slice = mock.cli.get_merge_request_diff(input).await.unwrap();
        patch.push_str(&slice.patch);
        cursor = slice.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    let expected: Vec<String> = (1..=3)
        .map(|page| format!("projects/acme%2Fweb/merge_requests/7/diffs?per_page=30&page={page}"))
        .collect();
    assert_eq!(mock.paths(), expected);
    let files = patch
        .lines()
        .filter(|line| line.starts_with("diff --git "))
        .count();
    assert_eq!(files, 65);
    assert!(patch.contains("diff --git a/src/64.ts b/src/64.ts"));
}

#[tokio::test]
async fn refuses_a_cursor_it_never_handed_out_rather_than_reading_it_into_a_query() {
    let mock = Mock::seq(Vec::new());
    let error = mock
        .cli
        .get_merge_request_diff(diff(Some("1&per_page=1")))
        .await
        .unwrap_err();
    assert!(matches!(error, GitLabPullRequestCliError::DiffCursor(_)));
    assert_eq!(mock.count(), 0);
}

#[tokio::test]
async fn reads_a_named_commit_from_its_own_diff_and_pages_inside_it() {
    let mock = Mock::seq(vec![diff_page(0, 100), diff_page(100, 3)]);
    let commit = "a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6e7f8a9b0";
    let input = DiffInput {
        commit: Some(commit),
        ..diff(None)
    };
    let first = mock.cli.get_merge_request_diff(input).await.unwrap();
    let next = first.next_cursor.unwrap();
    let input = DiffInput {
        commit: Some(commit),
        cursor: Some(&next),
        ..diff(None)
    };
    let second = mock.cli.get_merge_request_diff(input).await.unwrap();
    let path = format!("projects/acme%2Fweb/repository/commits/{commit}/diff");
    assert_eq!(mock.path(0), format!("{path}?per_page=100&page=1"));
    assert_eq!(mock.path(1), format!("{path}?per_page=100&page=2"));
    assert!(second.next_cursor.is_none());
}

#[tokio::test]
async fn refuses_a_commit_that_is_not_a_sha_rather_than_reading_it_into_a_path() {
    let mock = Mock::seq(Vec::new());
    let input = DiffInput {
        commit: Some("../../merge_requests/8/diffs"),
        ..diff(None)
    };
    let error = mock.cli.get_merge_request_diff(input).await.unwrap_err();
    assert!(matches!(error, GitLabPullRequestCliError::DiffCommit(_)));
    assert_eq!(mock.count(), 0);
}

fn contents(
    commit: Option<&'static str>,
    change_type: &'static str,
    path: &'static str,
) -> DiffFileContentsInput<'static> {
    DiffFileContentsInput {
        target: MR,
        commit,
        change_type,
        old_path: path,
        new_path: path,
    }
}

#[tokio::test]
async fn reports_a_commit_with_no_parent_as_a_structured_error() {
    let mock = Mock::seq(vec![reply(json!({ "id": "a1b2c3d", "parent_ids": [] }))]);
    let error = mock
        .cli
        .get_merge_request_diff_file_contents(contents(Some("a1b2c3d"), "change", "src/a.ts"))
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        GitLabPullRequestCliError::DiffCommitParentUnavailable(error) if error.commit == "a1b2c3d"
    ));
}

#[tokio::test]
async fn expands_a_new_file_from_a_root_commit_without_requiring_a_parent() {
    let mock = Mock::seq(vec![
        reply(json!({ "id": "a1b2c3d", "parent_ids": [] })),
        ok("first contents\n"),
    ]);
    let read = mock
        .cli
        .get_merge_request_diff_file_contents(contents(Some("a1b2c3d"), "new", "src/first.ts"))
        .await
        .unwrap();
    assert_eq!(
        (read.old_contents.as_str(), read.new_contents.as_str()),
        ("", "first contents\n")
    );
    assert!(mock.path(1).contains("raw?ref=a1b2c3d"));
}

fn refs_only() -> Answer {
    reply(json!({ "diff_refs": {
        "base_sha": "a1b2c3d", "head_sha": "b1c2d3e", "start_sha": "a1b2c3d"
    } }))
}

#[tokio::test]
async fn reports_undecodable_diff_file_contents_as_binary() {
    let mut binary = output("binary\u{FFFD}contents");
    binary.stdout_invalid_utf8 = Some(true);
    let mock = Mock::seq(vec![refs_only(), Ok(binary)]);
    let error = mock
        .cli
        .get_merge_request_diff_file_contents(contents(None, "deleted", "assets/logo.png"))
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        GitLabPullRequestCliError::DiffFileContentsUnavailable(error)
            if error.path == "assets/logo.png"
                && error.reason == super::GitLabDiffFileContentsUnavailableReason::Binary
    ));
}

#[tokio::test]
async fn returns_valid_text_containing_a_literal_replacement_character() {
    let mock = Mock::seq(vec![refs_only(), ok("before\u{FFFD}after")]);
    let read = mock
        .cli
        .get_merge_request_diff_file_contents(contents(None, "deleted", "docs/encoding.md"))
        .await
        .unwrap();
    assert_eq!(read.old_contents, "before\u{FFFD}after");
}

#[tokio::test]
async fn ends_the_diff_on_a_page_with_no_files_rather_than_asking_for_it_again() {
    let mock = Mock::seq(vec![ok("[]")]);
    let slice = mock
        .cli
        .get_merge_request_diff(diff(Some("4")))
        .await
        .unwrap();
    assert_eq!(slice.patch, "");
    assert!(slice.next_cursor.is_none());
}

#[tokio::test]
async fn fails_a_diff_page_cut_off_mid_json_rather_than_calling_the_diff_whole() {
    let mut cut = output("[{\"old_path\":\"src/x.ts\",\"new_p");
    cut.stdout_truncated = true;
    let mock = Mock::seq(vec![Ok(cut)]);
    let error = mock
        .cli
        .get_merge_request_diff(diff(None))
        .await
        .unwrap_err();
    assert!(matches!(error, GitLabPullRequestCliError::Read(_)));
}

async fn capabilities(settings: Value) -> (bool, bool, bool) {
    let mock = Mock::seq(vec![reply(settings)]);
    let read = mock
        .cli
        .get_project_merge_capabilities("/w", None, "acme/web")
        .await
        .unwrap();
    (read.merge, read.squash, read.rebase)
}

#[tokio::test]
async fn offers_no_squash_when_the_project_does_not_say_it_allows_one() {
    assert_eq!(
        capabilities(json!({ "merge_method": "merge" })).await,
        (true, false, false)
    );
}

#[tokio::test]
async fn reads_the_projects_merge_settings_as_its_merge_capabilities() {
    assert_eq!(
        capabilities(json!({ "merge_method": "ff", "squash_option": "never" })).await,
        (false, false, true)
    );
}

#[tokio::test]
async fn fails_when_the_authenticated_account_has_no_username() {
    let mock = Mock::seq(vec![reply(json!({ "username": "" }))]);
    let error = mock.cli.get_viewer_username("/w", None).await.unwrap_err();
    assert!(matches!(
        error,
        GitLabPullRequestCliError::ViewerUnavailable(_)
    ));
}

fn notes(count: i64, first: i64) -> Answer {
    reply(Value::Array(
        (first..first + count)
            .map(|id| {
                json!({ "id": id, "body": format!("note {id}"), "author": { "username": "bilal" },
                    "created_at": "2026-07-01T00:00:00Z" })
            })
            .collect(),
    ))
}

#[tokio::test]
async fn walks_the_notes_until_gitlab_answers_with_a_short_page() {
    let mock = Mock::seq(vec![notes(100, 1), notes(2, 101)]);
    let read = mock.cli.list_notes(MR).await.unwrap();
    assert!(mock.args(0).join(" ").contains("page=1"));
    assert!(mock.args(1).join(" ").contains("page=2"));
    assert_eq!(read.comments.len(), 102);
    assert!(!read.truncated);
}

#[tokio::test]
async fn stops_the_note_walk_at_its_bound_and_says_the_conversation_was_cut_short() {
    let mock = Mock::of(|_| notes(100, 1));
    let read = mock.cli.list_notes(MR).await.unwrap();
    assert_eq!(mock.count(), 10);
    assert!(read.truncated);
}

#[tokio::test]
async fn reads_a_positioned_discussion_at_its_line_and_an_overview_discussion_as_a_thread_and_a_finding()
 {
    let at = |kind: &str, path: &str| {
        json!({ "position_type": kind, "new_path": path, "old_path": path,
            "new_line": null, "old_line": null })
    };
    let mock = Mock::seq(vec![reply(json!([
        { "id": "abc123", "notes": [
            { "id": 1, "body": "rename this",
              "author": { "username": "bilal", "avatar_url": "https://avatars/b.png" },
              "created_at": "2026-07-01T00:00:00Z", "resolvable": true, "resolved": true,
              "position": { "position_type": "text", "new_path": "src/a.ts",
                  "old_path": "src/a.ts", "new_line": 12, "old_line": null,
                  "base_sha": "base", "start_sha": "start", "head_sha": "head" } },
            { "id": 2, "body": "done", "author": { "username": "julius" },
              "created_at": "2026-07-01T01:00:00Z" },
        ] },
        { "id": "def456", "notes": [{ "id": 3, "body": "ship it", "created_at": "2026-07-01Z" }] },
        { "id": "ghi789", "notes": [
            { "id": 4, "body": "mention the new flag in the README",
              "created_at": "2026-07-01T02:00:00Z", "resolvable": true, "resolved": false },
            { "id": 5, "body": "will do", "created_at": "2026-07-01T03:00:00Z",
              "resolvable": true, "resolved": false },
        ] },
        { "id": "jkl012", "notes": [
            { "id": 6, "body": "already addressed", "created_at": "2026-07-01T04:00:00Z",
              "resolvable": true, "resolved": true },
        ] },
        { "id": "file789", "notes": [
            { "id": 7, "body": "split this file", "created_at": "2026-07-01Z",
              "position": at("file", "src/b.ts") },
        ] },
        { "id": "img012", "notes": [
            { "id": 8, "body": "logo is blurry", "created_at": "2026-07-01Z",
              "position": at("image", "logo.png") },
        ] },
    ]))]);
    let read = mock.cli.list_discussions(MR).await.unwrap();
    assert_eq!(read.overview_finding_ids, ["4"]);
    use crate::forge::source_control_gitlab::server_git_lab_merge_request_json_pull_request_conversation_thread::PullRequestConversationThread as Thread;
    let threads: Vec<Value> = read
        .threads
        .iter()
        .map(|thread| match thread {
            Thread::Review(thread) => serde_json::to_value(thread).unwrap(),
            Thread::Overview(thread) => serde_json::to_value(thread).unwrap(),
        })
        .collect();
    let shape: Vec<Value> = threads
        .iter()
        .map(|thread| json!([thread["id"], thread["path"], thread["line"], thread["side"]]))
        .collect();
    assert_eq!(
        shape,
        [
            json!(["abc123", "src/a.ts", 12, "right"]),
            json!(["ghi789", null, null, "right"]),
            json!(["jkl012", null, null, "right"]),
            json!(["file789", "src/b.ts", null, "right"]),
            json!(["img012", "logo.png", null, "right"]),
        ]
    );
    assert_eq!(threads[1]["isResolved"], false);
    let ids: Vec<&Value> = threads[1]["comments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|comment| &comment["id"])
        .collect();
    assert_eq!(ids, ["4", "5"]);
    assert_eq!(threads[2]["isResolved"], true);
    assert_eq!(read.diff_refs_by_thread_id.len(), 1);
    let refs = &read.diff_refs_by_thread_id["abc123"];
    assert_eq!(
        (
            refs.base_sha.as_str(),
            refs.start_sha.as_str(),
            refs.head_sha.as_str()
        ),
        ("base", "start", "head")
    );
    assert_eq!(threads[0]["isResolved"], true);
    assert_eq!(threads[0]["comments"].as_array().unwrap().len(), 2);
}

fn position(kind: &str, old_line: Option<i64>, new_line: Option<i64>) -> PullRequestReviewPosition {
    PullRequestReviewPosition {
        kind: kind.to_string(),
        new_line,
        old_line,
        side: None,
    }
}

fn draft(
    path: &str,
    old_path: Option<&str>,
    start: Option<PullRequestReviewPosition>,
    at: PullRequestReviewPosition,
    body: &str,
) -> PullRequestReviewCommentDraft {
    PullRequestReviewCommentDraft {
        path: path.to_string(),
        old_path: old_path.map(str::to_string),
        position: at,
        start_position: start,
        body: body.to_string(),
    }
}

fn review<'a>(
    verdict: PullRequestReviewVerdict,
    body: &'a str,
    comments: &'a [PullRequestReviewCommentDraft],
    expected_head_sha: Option<&'a str>,
) -> SubmitReviewInput<'a> {
    SubmitReviewInput {
        target: MR,
        verdict,
        body,
        comments,
        expected_head_sha,
    }
}

#[tokio::test]
async fn sends_a_review_as_its_comments_then_its_summary_then_the_verdict() {
    // Line 12 is added after a removed line, so GitLab's old counter there is 11, not 0.
    let mock = Mock::seq(vec![
        reply(diff_refs("head")),
        reply(
            json!([{ "old_path": "src/a.ts", "new_path": "src/b.ts", "renamed_file": true,
            "diff": "@@ -8,4 +9,4 @@\n a\n b\n-c\n+d\n+e\n f\n-g\n" }]),
        ),
        ok("{}"),
        ok("{}"),
        ok("{}"),
        ok("{}"),
        ok("{}"),
    ]);
    let mut start = position("context", Some(9), Some(10));
    start.side = Some("right".to_string());
    let comments = [
        draft(
            "src/b.ts",
            Some("src/a.ts"),
            None,
            position("deleted", Some(4), None),
            "why remove?",
        ),
        draft(
            "src/b.ts",
            Some("src/a.ts"),
            Some(start),
            position("added", None, Some(12)),
            "this block",
        ),
        draft(
            "src/b.ts",
            None,
            Some(position("added", None, Some(12))),
            position("added", None, Some(12)),
            "one line",
        ),
    ];
    mock.cli
        .submit_review(review(
            PullRequestReviewVerdict::Approve,
            "Looks right.",
            &comments,
            None,
        ))
        .await
        .unwrap();
    assert!(mock.path(0).contains("merge_requests/7"));
    assert!(mock.path(1).contains("merge_requests/7/diffs"));
    assert!(mock.path(2).contains("/discussions"));
    assert_eq!(
        mock.body(2),
        json!({ "body": "why remove?", "position": {
            "base_sha": "base", "head_sha": "head", "start_sha": "start",
            "position_type": "text", "old_path": "src/a.ts", "new_path": "src/b.ts", "old_line": 4,
        } })
    );
    // sha1("src/b.ts")
    let hash = "e55a8d6c5dd26e72538fd71fb7695dd829c8dab5";
    let ranged = &mock.body(3)["position"];
    assert_eq!(ranged["new_line"], 12);
    assert_eq!(
        ranged["line_range"],
        json!({
            "start": { "line_code": format!("{hash}_9_10"), "type": null,
                "old_line": 9, "new_line": 10 },
            "end": { "line_code": format!("{hash}_11_12"), "type": "new", "new_line": 12 },
        })
    );
    assert!(mock.body(4)["position"].get("line_range").is_none());
    assert!(mock.path(5).contains("/notes"));
    assert!(mock.path(6).contains("/approve"));
}

#[tokio::test]
async fn approves_at_the_head_the_caller_reviewed() {
    let mock = Mock::of(|_| ok("{}"));
    let approve = PullRequestReviewVerdict::Approve;
    mock.cli
        .submit_review(review(approve, "", &[], Some("0a1b2c3d4e5f")))
        .await
        .unwrap();
    assert!(mock.path(0).contains("merge_requests/7/approve"));
    assert_eq!(mock.body(0), json!({ "sha": "0a1b2c3d4e5f" }));
    mock.cli
        .submit_review(review(approve, "", &[], None))
        .await
        .unwrap();
    assert!(mock.path(1).contains("merge_requests/7/approve"));
    assert_eq!(mock.call(1).stdin, None);
}

#[tokio::test]
async fn posts_no_line_comment_when_the_head_is_no_longer_the_one_the_caller_reviewed() {
    let mock = Mock::seq(vec![reply(diff_refs("newer-head"))]);
    let comments = [draft(
        "src/b.ts",
        None,
        None,
        position("added", None, Some(12)),
        "nit",
    )];
    let refused = mock
        .cli
        .submit_review(review(
            PullRequestReviewVerdict::Approve,
            "Looks right.",
            &comments,
            Some("reviewed-head"),
        ))
        .await
        .unwrap_err();
    assert!(
        refused
            .message()
            .contains("the head is now newer-head, not reviewed-head")
    );
    assert_eq!(mock.count(), 1);
    assert!(mock.path(0).contains("merge_requests/7"));
}

#[tokio::test]
async fn requests_changes_as_a_reviewer_and_reports_what_gitlab_refused() {
    let mock = Mock::seq(vec![
        reply(json!({ "username": "bilal" })),
        reply(json!({ "data": { "mergeRequestSetReviewers": { "errors": [] } } })),
        reply(json!({ "data": { "mergeRequestRequestChanges": {
            "errors": ["Merge request is locked"] } } })),
    ]);
    let comments = [draft(
        "src/a.ts",
        None,
        None,
        position("added", None, Some(4)),
        "nit",
    )];
    let error = mock
        .cli
        .submit_review(review(
            PullRequestReviewVerdict::RequestChanges,
            "Needs work",
            &comments,
            None,
        ))
        .await
        .unwrap_err();
    assert_eq!(mock.count(), 3);
    let target = json!({ "projectPath": "acme/web", "iid": "7" });
    let set = mock.body(1);
    assert!(
        set["query"]
            .as_str()
            .unwrap()
            .contains("operationMode: APPEND")
    );
    assert_eq!(
        set["variables"],
        json!({ "projectPath": "acme/web", "iid": "7", "reviewers": ["bilal"] })
    );
    let changes = mock.body(2);
    assert!(
        changes["query"]
            .as_str()
            .unwrap()
            .contains("mergeRequestRequestChanges")
    );
    assert_eq!(changes["variables"], target);
    assert!(matches!(
        error,
        GitLabPullRequestCliError::MutationRefused(_)
    ));
    assert_eq!(error.detail(), "GitLab refused it: Merge request is locked");
}

#[tokio::test]
async fn removes_the_readers_own_award_from_a_later_page_and_stops_at_an_empty_page() {
    let others: Vec<Value> = (0..100)
        .map(|index| {
            if index == 0 {
                Value::Null
            } else {
                json!({ "id": index, "name": "thumbsup", "user": { "username": "julius" } })
            }
        })
        .collect();
    let user = json!({ "username": "bilal" });
    let mock = Mock::seq(vec![
        reply(user.clone()),
        reply(Value::Array(others.clone())),
        reply(json!([{ "id": 500, "name": "thumbsup", "user": { "username": "bilal" } }])),
        ok("{}"),
        reply(user),
        reply(Value::Array(others)),
        ok("[]"),
    ]);
    let content = crate::forge::source_control_gitlab::server_git_lab_merge_request_json_pull_request_checks_state::PullRequestReactionContent::ThumbsUp;
    for _ in 0..2 {
        mock.cli
            .set_reaction(MR, None, content, false)
            .await
            .unwrap();
    }
    let awards = "projects/acme%2Fweb/merge_requests/7/award_emoji";
    let first = format!("{awards}?per_page=100&page=1");
    let second = format!("{awards}?per_page=100&page=2");
    assert_eq!(
        mock.paths(),
        [
            "user",
            &first,
            &second,
            &format!("{awards}/500"),
            "user",
            &first,
            &second
        ]
    );
    assert!(mock.args(3).contains(&"DELETE".to_string()));
}

#[tokio::test]
async fn names_a_merge_request_with_no_diff_revisions_rather_than_calling_it_unreadable() {
    let mock = Mock::seq(vec![reply(merge_request_json(
        json!({ "diff_refs": null }),
    ))]);
    let comments = [draft(
        "src/a.ts",
        None,
        None,
        position("added", None, Some(4)),
        "nit",
    )];
    let error = mock
        .cli
        .submit_review(review(
            PullRequestReviewVerdict::Comment,
            "",
            &comments,
            None,
        ))
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        GitLabPullRequestCliError::DiffRefsUnavailable(_)
    ));
}

fn checks(checks: &[Value], keys: &[&str]) -> Vec<Vec<Value>> {
    checks
        .iter()
        .map(|check| keys.iter().map(|key| check[*key].clone()).collect())
        .collect()
}

#[tokio::test]
async fn shows_a_failed_child_pipeline_that_left_the_head_pipeline_green() {
    let mock = Mock::of(|input| match input.args[1].as_str() {
        "graphql" => ok("{}"),
        "projects/12/pipelines/31/bridges?per_page=100" => reply(json!([
            { "name": "deploy", "status": "success", "downstream_pipeline": {
                "status": "failed", "web_url": "https://gitlab.com/bilal/web/-/pipelines/32" } },
            { "name": "docs", "status": "created", "downstream_pipeline": null },
        ])),
        // A fork's pipeline runs in the source project, so its id is not the target's.
        _ => reply(merge_request_json(json!({ "head_pipeline": {
            "id": 31, "project_id": 12, "status": "success",
            "web_url": "https://gitlab.com/bilal/web/-/pipelines/31" } }))),
    });
    let detail = mock
        .cli
        .get_merge_request_detail(MR, true, true)
        .await
        .unwrap();
    assert_eq!(
        checks(&detail.checks, &["name", "status", "url"]),
        [
            [
                json!("Pipeline"),
                json!("success"),
                json!("https://gitlab.com/bilal/web/-/pipelines/31")
            ],
            [
                json!("deploy"),
                json!("failure"),
                json!("https://gitlab.com/bilal/web/-/pipelines/32")
            ],
        ]
    );
}

#[tokio::test]
async fn keeps_the_one_pipeline_check_when_the_trigger_jobs_cannot_be_read_whole() {
    let failed_child = json!({ "name": "deploy", "downstream_pipeline": { "status": "failed" } });
    for full_page in [false, true] {
        let child = failed_child.clone();
        let mock = Mock::of(move |input| {
            if input.args[1] == "graphql" {
                ok("{}")
            } else if input.args[1].contains("/bridges") {
                if full_page {
                    reply(Value::Array(vec![child.clone(); 100]))
                } else {
                    command_failure("403 Forbidden")
                }
            } else {
                reply(merge_request_json(json!({ "head_pipeline": {
                    "id": 31, "project_id": 12, "status": "success" } })))
            }
        });
        let detail = mock
            .cli
            .get_merge_request_detail(MR, true, true)
            .await
            .unwrap();
        assert_eq!(
            checks(&detail.checks, &["name", "status"]),
            [[json!("Pipeline"), json!("success")]],
            "full page: {full_page}"
        );
    }
}

async fn permissions(answer: Value, expected: bool) {
    let mock = Mock::of(move |input| {
        if input.args[1] == "graphql" {
            reply(answer.clone())
        } else {
            reply(merge_request_json(json!({
                "head_pipeline": { "id": 31, "project_id": 12, "status": "success" },
                "user": { "can_merge": false },
                "source_project_id": 12, "target_project_id": 12,
                "allow_collaboration": null,
            })))
        }
    });
    let detail = mock
        .cli
        .get_merge_request_detail(MR, false, true)
        .await
        .unwrap();
    assert!(!detail.viewer_can_merge);
    assert_eq!(detail.maintainer_can_modify, None);
    assert_eq!(detail.viewer_can_edit_labels, Some(expected));
    assert_eq!(mock.count(), 2);
}

#[tokio::test]
async fn reads_merge_and_label_permissions_without_reading_the_trigger_jobs_or_fork_settings() {
    permissions(
        json!({ "data": { "project": { "mergeRequest": {
            "userPermissions": { "adminMergeRequest": true } } } } }),
        true,
    )
    .await;
    permissions(json!({ "errors": [{ "message": "Field unknown" }] }), false).await;
}

#[tokio::test]
async fn offers_the_projects_and_its_groups_labels_marking_those_already_applied_and_keeps_an_applied_label_past_the_page()
 {
    let mock = Mock::of(|input| {
        if input.args[1].contains("/labels?") {
            reply(json!([
                { "name": "bug", "color": "#d9534f", "description": "Something is broken" },
                { "name": "docs", "color": null, "description": null },
                { "name": "legacy", "color": null, "description": null, "archived": true },
                { "name": "wontfix", "color": null, "description": null, "archived": true },
            ]))
        } else {
            reply(merge_request_json(
                json!({ "labels": ["bug", "wontfix", "stale"] }),
            ))
        }
    });
    let read = mock.cli.list_label_candidates(MR).await.unwrap();
    assert!(mock.paths().contains(
        &"projects/acme%2Fweb/labels?per_page=100&include_ancestor_groups=true".to_string()
    ));
    let rows: Vec<_> = read
        .candidates
        .iter()
        .map(|label| {
            (
                label.name.as_str(),
                label.color.as_deref(),
                label.description.as_deref(),
                label.is_applied,
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            ("stale", None, None, true),
            ("bug", Some("#d9534f"), Some("Something is broken"), true),
            ("docs", None, None, false),
            ("wontfix", None, None, true),
        ]
    );
    assert!(!read.truncated);
}

fn labels(names: &[&str]) -> Vec<String> {
    strings(names)
}

#[tokio::test]
async fn adds_labels_the_project_has_in_one_write() {
    let mock = Mock::of(|input| {
        if input.args.iter().any(|arg| arg == "PUT") {
            return ok("{}");
        }
        let name = input.args[1]
            .split("/labels/")
            .nth(1)
            .and_then(|rest| rest.split('?').next());
        reply(json!({ "name": name, "color": null }))
    });
    mock.cli
        .set_labels(MR, &labels(&["bug", "docs"]), true)
        .await
        .unwrap();
    let write = (0..mock.count())
        .find(|&index| mock.method(index).as_deref() == Some("PUT"))
        .unwrap();
    assert_eq!(mock.path(write), "projects/acme%2Fweb/merge_requests/7");
    assert_eq!(mock.body(write), json!({ "add_labels": "bug,docs" }));
    assert_eq!(
        mock.path(0),
        "projects/acme%2Fweb/labels/bug?include_ancestor_groups=true"
    );
}

#[tokio::test]
async fn refuses_to_add_a_label_the_project_lacks_since_gitlab_would_create_it() {
    let mock = Mock::of(|_| not_found());
    let error = mock
        .cli
        .set_labels(MR, &labels(&["bug"]), true)
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        GitLabPullRequestCliError::UnknownLabel(error) if error.labels == ["bug"]
    ));
    assert_eq!(
        mock.path(0),
        "projects/acme%2Fweb/labels/bug?include_ancestor_groups=true"
    );
    assert!((0..mock.count()).all(|index| mock.method(index).is_none()));
}

#[tokio::test]
async fn removes_labels_without_looking_them_up() {
    let mock = Mock::seq(vec![ok("{}")]);
    mock.cli
        .set_labels(MR, &labels(&["bug"]), false)
        .await
        .unwrap();
    assert_eq!(mock.count(), 1);
    assert_eq!(mock.body(0), json!({ "remove_labels": "bug" }));
}

fn source_branch(overrides: Value) -> Value {
    let mut merge_request = json!({
        "state": "merged",
        "sourceBranch": "feat/page",
        "diffHeadSha": "head",
        "sourceProject": { "fullPath": "acme/web" },
        "userPermissions": { "removeSourceBranch": true },
    });
    for (key, value) in overrides.as_object().unwrap() {
        merge_request[key] = value.clone();
    }
    json!({ "data": { "project": { "mergeRequest": merge_request } } })
}

fn label_permission() -> Answer {
    reply(json!({ "data": { "project": { "mergeRequest": {
        "userPermissions": { "adminMergeRequest": false } } } } }))
}

#[tokio::test]
async fn asks_gitlab_whether_a_merged_merge_requests_branch_can_be_deleted() {
    for (answer, expected) in [
        (source_branch(json!({})).to_string(), true),
        ("not json".to_string(), false),
    ] {
        let mock = Mock::seq(vec![
            reply(merge_request_json(json!({ "state": "merged" }))),
            label_permission(),
            ok(answer),
        ]);
        let detail = mock
            .cli
            .get_merge_request_detail(MR, true, true)
            .await
            .unwrap();
        assert_eq!(detail.viewer_can_delete_branch, Some(expected));
        assert!(mock.args(2).contains(&"graphql".to_string()));
    }
}

#[tokio::test]
async fn deletes_the_source_branch_in_the_source_project_once_its_head_is_the_merged_one() {
    let mock = Mock::seq(vec![
        reply(source_branch(
            json!({ "sourceProject": { "fullPath": "fork/web" } }),
        )),
        reply(json!({ "default": false,
            "commit": { "id": "head", "authored_date": "2026-11-03T20:29:40.000-07:00" } })),
        ok(""),
    ]);
    mock.cli
        .run_merge_request_action(action(PullRequestAction::DeleteBranch, None))
        .await
        .unwrap();
    let path = "projects/fork%2Fweb/repository/branches/feat%2Fpage";
    assert_eq!(mock.args(1), ["api", path]);
    assert_eq!(
        mock.args(2),
        [
            "api",
            path,
            "--method",
            "DELETE",
            "--header",
            "If-Unmodified-Since: Wed, 04 Nov 2026 03:29:40 GMT"
        ]
    );
}

#[tokio::test]
async fn refuses_to_delete_the_source_branch_when_it_is_not_allowed_to() {
    use super::GitLabBranchDeletionRefusedReason as Reason;
    let cases = [
        (Reason::Open, json!({ "state": "opened" }), None),
        (Reason::Open, json!({ "state": "locked" }), None),
        (
            Reason::NotAllowed,
            json!({ "userPermissions": { "removeSourceBranch": false } }),
            None,
        ),
        (
            Reason::DefaultBranch,
            json!({}),
            Some(json!({ "default": true, "commit": { "id": "head" } })),
        ),
        (
            Reason::HeadChanged,
            json!({}),
            Some(json!({ "default": false, "commit": { "id": "newer" } })),
        ),
    ];
    for (reason, source, branch) in cases {
        let mut answers = vec![reply(source_branch(source))];
        let reads = 1 + usize::from(branch.is_some());
        answers.extend(branch.map(reply));
        let mock = Mock::seq(answers);
        let error = mock
            .cli
            .run_merge_request_action(action(PullRequestAction::DeleteBranch, None))
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            GitLabPullRequestCliError::BranchDeletionRefused(error) if error.reason == reason
        ));
        assert_eq!(mock.count(), reads);
    }
}

#[tokio::test]
async fn reads_a_forks_maintainer_edits_and_lets_each_viewer_change_them() {
    // (viewer, answer overrides, allow_collaboration, allowed)
    let cases: [(&str, Value, bool, bool); 8] = [
        ("bilal", json!({}), true, true),
        ("bilal", json!({}), false, true),
        ("octocat", json!({}), true, false),
        ("bilal", json!({ "push": false }), true, false),
        ("bilal", json!({ "rejected": true }), true, false),
        ("bilal", json!({ "protected": true }), true, false),
        ("bilal", json!({ "source": "private" }), true, false),
        ("bilal", json!({ "target": "private" }), true, false),
    ];
    for (username, row, allow, allowed) in cases {
        let visibility = |key: &str| row[key].as_str().unwrap_or("public").to_string();
        let answer = if row["rejected"] == true {
            json!({ "errors": [{ "message": "Field 'pushToSourceBranch' doesn't exist" }] })
        } else {
            json!({ "data": {
                "currentUser": { "username": username },
                "project": {
                    "visibility": visibility("target"),
                    "mergeRequest": {
                        "author": { "username": "bilal" },
                        "userPermissions": { "pushToSourceBranch": row["push"] != false },
                        "sourceBranchProtected": row["protected"] == true,
                        "sourceProject": { "visibility": visibility("source") },
                    },
                },
            } })
        };
        let mock = Mock::of(move |input| {
            if input.args[1] == "graphql" {
                reply(answer.clone())
            } else {
                reply(merge_request_json(json!({
                    "source_project_id": 40, "target_project_id": 12,
                    "allow_collaboration": allow,
                })))
            }
        });
        let detail = mock
            .cli
            .get_merge_request_detail(MR, false, true)
            .await
            .unwrap();
        assert_eq!(detail.maintainer_can_modify, Some(allow));
        assert_eq!(
            detail.viewer_can_edit_maintainer_edits,
            Some(allowed),
            "{username} {row}"
        );
    }
}

#[tokio::test]
async fn asks_graphql_for_merge_request_label_colours_the_single_rest_get_cannot_return() {
    let mut rest = vec!["bug".to_string()];
    rest.extend((0..100).map(|index| format!("extra-{index}")));
    let mut nodes =
        vec![json!({ "title": "bug", "color": "#E24329", "description": "Something is broken" })];
    nodes.extend(
        (0..99).map(|index| json!({ "title": format!("extra-{index}"), "color": "#FFFFFF" })),
    );
    let mock = Mock::of(move |input| {
        if input.args[1] == "graphql" {
            reply(json!({ "data": { "project": { "mergeRequest": {
                "userPermissions": { "adminMergeRequest": false },
                "labels": { "nodes": nodes } } } } }))
        } else {
            reply(merge_request_json(json!({ "labels": rest })))
        }
    });
    let detail = mock
        .cli
        .get_merge_request_detail(MR, false, false)
        .await
        .unwrap();
    let graphql = (0..mock.count())
        .find(|&index| mock.path(index) == "graphql")
        .unwrap();
    assert!(
        mock.body(graphql)["query"]
            .as_str()
            .unwrap()
            .contains("labels(first: 100) { nodes { title color description } }")
    );
    assert!(
        !mock
            .paths()
            .iter()
            .any(|path| path.contains("with_labels_details"))
    );
    let labels = &detail.list_item.labels;
    assert_eq!(labels.len(), 101);
    let shape = |at: usize| {
        (
            labels[at].name.as_str(),
            labels[at].color.as_deref(),
            labels[at].description.clone().flatten(),
        )
    };
    assert_eq!(
        shape(0),
        (
            "bug",
            Some("#E24329"),
            Some("Something is broken".to_owned())
        )
    );
    assert_eq!(shape(1), ("extra-0", Some("#FFFFFF"), None));
    assert_eq!(shape(100), ("extra-99", None, None));
}

fn author_row() -> Value {
    json!({ "id": 1, "username": "bilal" })
}

fn reviewer() -> Value {
    json!({ "id": 5, "username": "octocat" })
}

fn with_reviewers(reviewers: Value) -> Answer {
    reply(merge_request_json(json!({ "reviewers": reviewers })))
}

#[tokio::test]
async fn skips_a_forks_maintainer_edits_permission_read_when_the_caller_opts_out() {
    let mock = Mock::seq(vec![
        reply(merge_request_json(json!({
            "source_project_id": 40, "target_project_id": 12, "allow_collaboration": true
        }))),
        label_permission(),
    ]);
    let detail = mock
        .cli
        .get_merge_request_detail(MR, false, false)
        .await
        .unwrap();
    assert_eq!(detail.maintainer_can_modify, Some(true));
    assert_eq!(detail.viewer_can_edit_maintainer_edits, None);
    assert_eq!(mock.count(), 2);
}

#[tokio::test]
async fn sends_maintainer_edits_as_allow_collaboration() {
    let mock = Mock::seq(vec![ok("{}")]);
    mock.cli
        .update_merge_request(MR, None, None, Some(false))
        .await
        .unwrap();
    assert!(mock.args(0).contains(&"PUT".to_string()));
    assert_eq!(mock.body(0), json!({ "allow_collaboration": false }));
}

#[tokio::test]
async fn searches_project_users_only_from_three_characters() {
    for (search, path) in [
        ("th", "projects/acme%2Fweb/users?per_page=100"),
        ("tho", "projects/acme%2Fweb/users?per_page=100&search=tho"),
    ] {
        let mock = Mock::seq(vec![reply(json!([author_row()]))]);
        mock.cli
            .list_project_users("/w", None, "acme/web", Some(search))
            .await
            .unwrap();
        assert_eq!(mock.path(0), path);
    }
}

async fn reviewers(
    reviewers: Value,
    users: Value,
    search: Option<&str>,
) -> (Mock, Vec<(String, String, bool)>, bool) {
    let mock = Mock::seq(vec![with_reviewers(reviewers), reply(users)]);
    let read = mock.cli.list_reviewer_candidates(MR, search).await.unwrap();
    let rows = read
        .candidates
        .into_iter()
        .map(|candidate| (candidate.login, candidate.id, candidate.is_requested))
        .collect();
    (mock, rows, read.truncated)
}

fn candidate(login: &str, id: &str, requested: bool) -> (String, String, bool) {
    (login.to_string(), id.to_string(), requested)
}

#[tokio::test]
async fn reads_who_has_access_to_the_project_and_who_is_already_on_the_merge_request() {
    let users = json!([author_row(), reviewer(), { "id": 9, "username": "hubot" }]);
    let (mock, rows, truncated) = reviewers(json!([reviewer()]), users, None).await;
    assert_eq!(mock.path(1), "projects/acme%2Fweb/users?per_page=100");
    assert_eq!(
        rows,
        [
            candidate("octocat", "5", true),
            candidate("hubot", "9", false)
        ]
    );
    assert!(!truncated);
}

#[tokio::test]
async fn lists_the_requested_reviewers_first_even_when_the_users_page_does_not_reach_them() {
    let (_, rows, _) = reviewers(
        json!([{ "id": 42, "username": "late" }]),
        json!([author_row(), reviewer()]),
        None,
    )
    .await;
    assert_eq!(
        rows,
        [
            candidate("late", "42", true),
            candidate("octocat", "5", false)
        ]
    );
}

#[tokio::test]
async fn marks_a_reviewer_gitlab_sent_without_a_username_as_requested_on_the_users_page() {
    let (_, rows, _) = reviewers(
        json!([{ "id": 5, "username": "" }]),
        json!([author_row(), reviewer()]),
        None,
    )
    .await;
    assert_eq!(rows, [candidate("octocat", "5", true)]);
}

#[tokio::test]
async fn asks_gitlab_to_search_the_projects_users_when_the_menu_has_a_query() {
    let (mock, rows, _) = reviewers(
        json!([reviewer(), { "id": 42, "username": "unrelated" }]),
        json!([reviewer()]),
        Some("octo cat"),
    )
    .await;
    assert_eq!(rows, [candidate("octocat", "5", true)]);
    assert_eq!(
        mock.path(1),
        "projects/acme%2Fweb/users?per_page=100&search=octo%20cat"
    );
}

async fn written_reviewers(current: Value, id: &str, requested: bool) -> (Mock, Value) {
    let mock = Mock::seq(vec![with_reviewers(current), ok("{}")]);
    mock.cli
        .set_reviewer_request(MR, &[id], requested)
        .await
        .unwrap();
    let body = mock.body(1);
    (mock, body)
}

#[tokio::test]
async fn writes_the_reviewer_set_back_with_the_one_being_asked_added_to_it() {
    let (mock, body) = written_reviewers(json!([reviewer()]), "9", true).await;
    assert!(mock.args(1).contains(&"PUT".to_string()));
    assert_eq!(body, json!({ "reviewer_ids": [5, 9] }));
}

#[tokio::test]
async fn keeps_a_reviewer_it_cannot_show_when_writing_the_set_back() {
    let (_, body) = written_reviewers(json!([{ "id": 3, "username": "" }]), "9", true).await;
    assert_eq!(body, json!({ "reviewer_ids": [3, 9] }));
}

#[tokio::test]
async fn takes_a_reviewer_out_of_the_set_rather_than_clearing_it() {
    let current = json!([reviewer(), { "id": 9, "username": "hubot" }]);
    let (_, body) = written_reviewers(current, "9", false).await;
    assert_eq!(body, json!({ "reviewer_ids": [5] }));
}

#[tokio::test]
async fn ignores_an_id_gitlab_could_not_have_handed_out_which_names_nobody() {
    let (_, body) = written_reviewers(json!([reviewer()]), "octocat", true).await;
    assert_eq!(body, json!({ "reviewer_ids": [5] }));
}

fn blobs(nodes: Vec<Value>) -> Answer {
    reply(json!({ "data": { "project": { "repository": { "blobs": { "nodes": nodes } } } } }))
}

#[tokio::test]
async fn reads_blob_ids_for_the_marked_paths_at_the_merge_requests_head() {
    let mock = Mock::seq(vec![
        reply(diff_refs("head")),
        blobs(vec![json!({ "path": "src/a.ts", "oid": "aaa" })]),
    ]);
    let paths = strings(&["src/a.ts", "src/gone.ts"]);
    let revisions = mock.cli.get_file_revisions(MR, &paths).await.unwrap();
    let rows: Vec<(&str, &str)> = revisions
        .iter()
        .map(|(path, oid)| (path.as_str(), oid.as_str()))
        .collect();
    assert_eq!(rows, [("src/a.ts", "aaa"), ("src/gone.ts", "")]);
    assert_eq!(
        mock.body(1)["variables"],
        json!({ "fullPath": "acme/web", "ref": "head", "paths": paths })
    );
}

#[tokio::test]
async fn leaves_the_paths_out_when_gitlab_did_not_answer_the_blobs_query() {
    let mock = Mock::seq(vec![
        reply(diff_refs("head")),
        reply(json!({ "data": { "project": null } })),
    ]);
    let paths = strings(&["src/a.ts", "src/b.ts"]);
    let revisions = mock.cli.get_file_revisions(MR, &paths).await.unwrap();
    assert!(revisions.is_empty());
}

#[tokio::test]
async fn splits_the_paths_across_requests_because_gitlab_charges_the_query_by_how_many() {
    let paths: Vec<String> = (0..150).map(|index| format!("src/{index}.ts")).collect();
    let mock = Mock::of(|input| {
        let Some(stdin) = &input.stdin else {
            return reply(diff_refs("head"));
        };
        let body: Value = serde_json::from_str(stdin).unwrap();
        blobs(
            body["variables"]["paths"]
                .as_array()
                .unwrap()
                .iter()
                .map(|path| {
                    json!({ "path": path, "oid": format!("oid-{}", path.as_str().unwrap()) })
                })
                .collect(),
        )
    });
    let revisions = mock.cli.get_file_revisions(MR, &paths).await.unwrap();
    assert_eq!(revisions.len(), 150);
    assert_eq!(revisions["src/149.ts"], "oid-src/149.ts");
    assert_eq!(mock.count(), 3);
}

#[tokio::test]
async fn reads_line_counts_a_hundred_at_a_time_per_project_keeping_the_reads_that_answered() {
    let mock = Mock::of(|input| {
        let body: Value = serde_json::from_str(input.stdin.as_deref().unwrap()).unwrap();
        if body["variables"]["fullPath"] == "acme/api" {
            return reply(json!({ "errors": [{ "message": "Query timed out" }] }));
        }
        // GitLab answers only what it has (iid 3 is missing).
        let nodes: Vec<Value> = body["variables"]["iids"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|iid| *iid != "3")
            .map(|iid| {
                let additions: i64 = iid.as_str().unwrap().parse().unwrap();
                json!({ "iid": iid, "diffStatsSummary": { "additions": additions, "deletions": 1 } })
            })
            .collect();
        reply(json!({ "data": { "project": { "mergeRequests": { "nodes": nodes } } } }))
    });
    let mut requests: Vec<(String, i64)> = (1..=150)
        .map(|number| ("acme/web".to_string(), number))
        .collect();
    requests.push(("acme/api".to_string(), 9));
    let stats = mock
        .cli
        .list_merge_request_stats("/w", None, &requests)
        .await
        .unwrap();
    assert_eq!(stats.len(), 149);
    assert!(stats.iter().any(|stat| stat.repository == "acme/web"
        && stat.number == 150
        && stat.additions == 150
        && stat.deletions == 1));
    assert!(
        !stats
            .iter()
            .any(|stat| stat.number == 3 || stat.repository == "acme/api")
    );
    let sent: Vec<(Value, usize)> = (0..mock.count())
        .map(|index| {
            let variables = mock.body(index)["variables"].clone();
            (
                variables["fullPath"].clone(),
                variables["iids"].as_array().unwrap().len(),
            )
        })
        .collect();
    assert_eq!(
        sent,
        [
            (json!("acme/web"), 100),
            (json!("acme/web"), 50),
            (json!("acme/api"), 1)
        ]
    );
}

#[tokio::test]
async fn propagates_unusable_cli_and_account_failures_from_stats() {
    let context = || ExecutionContext {
        operation: "execute",
        command: "glab",
        cwd: "/w".to_string(),
        cause: None,
    };
    use crate::forge::source_control_gitlab::server_git_lab_cli::{
        GitLabCliAuthenticationError, GitLabCliRateLimitError, GitLabCliUnavailableError,
    };
    for error in [
        GitLabCliError::Unavailable(GitLabCliUnavailableError { context: context() }),
        GitLabCliError::Authentication(GitLabCliAuthenticationError { context: context() }),
        GitLabCliError::RateLimit(GitLabCliRateLimitError { context: context() }),
    ] {
        let mock = Mock::seq(vec![Err(error.clone())]);
        let result = mock
            .cli
            .list_merge_request_stats("/w", None, &[("acme/web".to_string(), 7)])
            .await;
        assert_eq!(result, Err(GitLabPullRequestCliError::Cli(error)));
    }
}

#[tokio::test]
async fn keeps_merge_request_references_when_the_issue_search_fails() {
    let mock = Mock::of(|input| {
        if input.args[1].contains("/issues?") {
            command_failure("null")
        } else {
            reply(json!([{ "iid": 5, "title": "Ship it", "state": "opened" }]))
        }
    });
    let read = mock
        .cli
        .search_project_references("/w", None, "acme/web", None, None)
        .await
        .unwrap();
    let references: Vec<&str> = read
        .items
        .iter()
        .map(|item| item.reference.as_str())
        .collect();
    assert_eq!(references, ["!5"]);
}

/// `describe("the head pipeline's stages")`.
mod head_pipeline_stages {
    use pretty_assertions::assert_eq;

    use super::*;

    fn stages() -> Value {
        json!({ "data": { "project": { "mergeRequest": { "headPipeline": {
            "path": "/acme/web/-/pipelines/9",
            "stages": { "nodes": [
                { "name": "build", "status": "success", "detailedStatus": { "label": "passed" } },
                { "name": "test", "status": "failed", "jobs": { "nodes": [
                    { "name": "unit", "status": "FAILED", "webPath": "/acme/web/-/jobs/3" },
                ] } },
                { "name": "deploy", "status": "success", "jobs": { "nodes": [
                    // A trigger job without `strategy: depend` succeeds whatever its child does.
                    { "name": "child-pipeline", "status": "SUCCESS", "webPath": null,
                      "downstreamPipeline": {
                          "status": "FAILED", "path": "/acme/child/-/pipelines/10" } },
                ] } },
            ] },
        } } } } })
    }

    fn answer(graphql: Answer) -> Mock {
        Mock::of(move |input| {
            if input.args[1] == "graphql" {
                if input
                    .stdin
                    .as_deref()
                    .is_some_and(|stdin| stdin.contains("adminMergeRequest"))
                {
                    label_permission()
                } else {
                    graphql.clone()
                }
            } else if input.args[1].contains("/bridges") {
                reply(json!([{ "name": "child-pipeline", "status": "success",
                    "downstream_pipeline": { "status": "failed",
                        "web_url": "https://gitlab.com/acme/child/-/pipelines/10" } }]))
            } else {
                reply(merge_request_json(json!({ "head_pipeline": {
                    "id": 9, "project_id": 12, "status": "failed",
                    "web_url": "https://gitlab.com/acme/web/-/pipelines/9",
                    "source": "merge_request_event" } })))
            }
        })
    }

    async fn read(mock: &Mock, downstream_checks: bool) -> Vec<Value> {
        let target = MergeRequestInput {
            repository: "group/acme/web",
            ..MR
        };
        mock.cli
            .get_merge_request_detail(target, downstream_checks, true)
            .await
            .unwrap()
            .checks
    }

    fn asked_for_stages(mock: &Mock) -> Vec<usize> {
        (0..mock.count())
            .filter(|&index| {
                mock.call(index)
                    .stdin
                    .is_some_and(|stdin| stdin.contains("stages"))
            })
            .collect()
    }

    const KEYS: [&str; 4] = ["name", "status", "description", "url"];
    const CHILD: &str = "https://gitlab.com/acme/child/-/pipelines/10";

    #[tokio::test]
    async fn shows_the_stage_jobs_and_a_stage_gitlab_listed_no_jobs_for() {
        let mock = answer(reply(stages()));
        let read = read(&mock, true).await;
        let graphql = asked_for_stages(&mock)[0];
        assert_eq!(
            mock.body(graphql)["variables"],
            json!({ "fullPath": "group/acme/web", "iid": "7" })
        );
        assert_eq!(
            json!(checks(&read, &KEYS)),
            json!([
                [
                    "build",
                    "success",
                    "passed",
                    "https://gitlab.com/acme/web/-/pipelines/9"
                ],
                [
                    "test / unit",
                    "failure",
                    null,
                    "https://gitlab.com/acme/web/-/jobs/3"
                ],
                [
                    "deploy / child-pipeline",
                    "failure",
                    "Downstream pipeline",
                    CHILD
                ],
            ])
        );
    }

    #[tokio::test]
    async fn keeps_the_pipeline_check_where_the_stages_cannot_be_read() {
        let mock = answer(command_failure("graphql unavailable"));
        assert_eq!(
            json!(checks(&read(&mock, true).await, &KEYS)),
            json!([
                [
                    "Pipeline",
                    "failure",
                    "merge_request_event",
                    "https://gitlab.com/acme/web/-/pipelines/9"
                ],
                ["child-pipeline", "failure", "Downstream pipeline", CHILD],
            ])
        );
    }

    #[tokio::test]
    async fn asks_for_no_stages_when_the_caller_only_needs_the_merge_request() {
        let mock = answer(reply(stages()));
        let read = read(&mock, false).await;
        assert!(asked_for_stages(&mock).is_empty());
        assert_eq!(checks(&read, &["name"]), [[json!("Pipeline")]]);
    }
}

/// `GitLabPullRequestCli.legacy.test.ts`: the older `/changes` endpoint, through `GitLabCli`.
mod legacy {
    use pretty_assertions::assert_eq;

    use super::*;

    fn file() -> Value {
        json!({ "old_path": "src/old.ts", "new_path": "src/new.ts", "renamed_file": true,
            "new_file": false, "deleted_file": false, "a_mode": "100644", "b_mode": "100644",
            "diff": "@@ -1 +1 @@\n-before\n+after\n" })
    }

    fn failure(kind: &str) -> Answer {
        command_failure(&json!({ "_tag": "VcsProcessExitError", "failureKind": kind }).to_string())
    }

    fn input() -> DiffInput<'static> {
        DiffInput {
            target: MergeRequestInput {
                cwd: "/repo",
                repository: "acme/nested/web",
                ..MR
            },
            ..diff(None)
        }
    }

    const PATCHED: &str = "@@ -1 +1 @@\n-before\n+after\n";

    fn files(patch: &str) -> usize {
        patch
            .lines()
            .filter(|line| line.starts_with("diff --git "))
            .count()
    }

    #[tokio::test]
    async fn accepts_an_unavailable_legacy_count() {
        for overflow in [false, true] {
            let mock = Mock::seq(vec![
                failure("not-found"),
                reply(json!({ "changes": [file()], "changes_count": null, "overflow": overflow })),
            ]);
            let slice = mock.cli.get_merge_request_diff(input()).await.unwrap();
            assert_eq!(slice.truncated, overflow);
            assert_eq!(slice.next_cursor, None);
            assert!(slice.patch.contains(PATCHED));
        }
    }

    #[tokio::test]
    async fn marks_legacy_limits_truncated() {
        for (key, value) in [("overflow", json!(true)), ("changes_count", json!("247+"))] {
            let mut body = json!({ "changes": [file()] });
            body[key] = value;
            let mock = Mock::seq(vec![failure("not-found"), reply(body)]);
            let slice = mock.cli.get_merge_request_diff(input()).await.unwrap();
            assert!(slice.truncated, "{key}");
            assert_eq!(slice.next_cursor, None);
        }
    }

    #[tokio::test]
    async fn marks_skipped_file_entries_truncated() {
        for legacy in [false, true] {
            let entries = json!([file(), { "new_path": "missing-old-path.ts" }]);
            let answers = if legacy {
                vec![failure("not-found"), reply(json!({ "changes": entries }))]
            } else {
                vec![reply(entries)]
            };
            let mock = Mock::seq(answers);
            let slice = mock.cli.get_merge_request_diff(input()).await.unwrap();
            assert!(slice.truncated);
            assert_eq!(slice.next_cursor, None);
            assert_eq!(files(&slice.patch), 1);
            assert!(slice.patch.contains(PATCHED));
        }
    }

    #[tokio::test]
    async fn rejects_a_byte_truncated_legacy_response() {
        let mut cut = output(json!({ "changes": [file()] }).to_string());
        cut.stdout_truncated = true;
        let mock = Mock::seq(vec![failure("not-found"), Ok(cut)]);
        let error = mock.cli.get_merge_request_diff(input()).await.unwrap_err();
        assert!(matches!(error, GitLabPullRequestCliError::Read(_)));
    }

    #[tokio::test]
    async fn does_not_fall_back_on_other_failures() {
        for kind in ["authentication", "rate-limited", "command-failed"] {
            let mock = Mock::seq(vec![failure(kind)]);
            assert!(mock.cli.get_merge_request_diff(input()).await.is_err());
            assert_eq!(mock.count(), 1);
        }
    }

    #[tokio::test]
    async fn does_not_fall_back_for_a_missing_commit_or_later_mr_page() {
        let mock = Mock::of(|_| failure("not-found"));
        for target in [
            DiffInput {
                commit: Some("abc1234"),
                ..input()
            },
            DiffInput {
                cursor: Some("2"),
                ..input()
            },
        ] {
            assert!(mock.cli.get_merge_request_diff(target).await.is_err());
        }
        assert_eq!(mock.count(), 2);
    }

    // regression: #15886 the older-GitLab fallback still surfaces its own failure
    #[tokio::test]
    async fn propagates_failure_of_the_legacy_endpoint() {
        let mock = Mock::seq(vec![failure("not-found"), failure("not-found")]);
        let error = mock.cli.get_merge_request_diff(input()).await.unwrap_err();
        assert!(matches!(
            error,
            GitLabPullRequestCliError::Cli(GitLabCliError::Command(_))
        ));
        assert_eq!(mock.count(), 2);
    }

    #[tokio::test]
    async fn does_not_fall_back_on_an_unreadable_successful_modern_response() {
        let mock = Mock::seq(vec![reply(json!({ "changes": [file()] }))]);
        let error = mock.cli.get_merge_request_diff(input()).await.unwrap_err();
        assert!(matches!(error, GitLabPullRequestCliError::Read(_)));
        assert_eq!(mock.count(), 1);
    }

    #[tokio::test]
    async fn keeps_modern_pagination_without_requesting_legacy_changes() {
        let mock = Mock::seq(vec![
            reply(Value::Array(vec![file(); 30])),
            reply(json!([file()])),
        ]);
        let first = mock.cli.get_merge_request_diff(input()).await.unwrap();
        assert_eq!(first.next_cursor.as_deref(), Some("2"));
        let next = DiffInput {
            cursor: Some("2"),
            ..input()
        };
        let second = mock.cli.get_merge_request_diff(next).await.unwrap();
        assert_eq!(second.next_cursor, None);
        assert_eq!(mock.count(), 2);
        assert!(mock.args(1).contains(
            &"projects/acme%2Fnested%2Fweb/merge_requests/7/diffs?per_page=30&page=2".to_string()
        ));
    }
}
