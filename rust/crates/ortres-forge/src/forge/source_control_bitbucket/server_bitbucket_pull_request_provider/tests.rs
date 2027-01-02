#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::HashSet;
use std::sync::Mutex;

use pretty_assertions::assert_eq;
use regex::Regex;
use serde_json::{Value, json};

use super::*;
use crate::forge::source_control_bitbucket::server_bitbucket_api::BitbucketApiOperation;
use crate::forge::source_control_bitbucket::server_bitbucket_api::origin_of::BitbucketRequestContext;
use crate::forge::source_control_bitbucket::server_bitbucket_api::origin_of::test_layer::{
    LayerInput, json_reply, make_layer,
};
use crate::forge::source_control_bitbucket::server_bitbucket_pull_request_api::search_filter::LiveBitbucketPullRequestApi;
use crate::forge::source_control_bitbucket::server_bitbucket_pull_request_api::{
    Answer, BitbucketFileRevisions, BitbucketPullRequestBatch, BitbucketPullRequestDiff,
    BitbucketStepLog, PipelineInput, PipelineRerunInput, PipelineStepLogInput, PipelineUuidInput,
};
use crate::forge::source_control_bitbucket::server_bitbucket_pull_request_json::decode_pipeline_json::{
    BitbucketPipeline, BitbucketPipelineStep,
};
use crate::forge::source_control_bitbucket::server_bitbucket_pull_request_json::decode_pull_request_json::{
    BitbucketDiffStat, decode_pull_request_json,
};
use crate::forge::source_control_core::server_source_control_rate_limit::SourceControlRateLimitPausedError;
use crate::server_pull_request_provider::PullRequestCommit;

/// `Layer.mock(BitbucketPullRequestApi)`: the reads a test needs, and one that fails.
struct Mock {
    pull_request: BitbucketPullRequest,
    failing: Mutex<Option<(&'static str, BitbucketApiError)>>,
    pipeline: Mutex<Option<BitbucketPipeline>>,
    pipeline_steps: Mutex<Vec<BitbucketPipelineStep>>,
    step_logs: Mutex<Vec<(String, BitbucketStepLog)>>,
    rerun_bodies: Mutex<Vec<Value>>,
}

impl Mock {
    fn answer<T: Send + 'static>(&self, name: &str, value: T) -> Answer<'static, T> {
        let failing = self.failing.lock().unwrap();
        let answer = match failing.as_ref() {
            Some((operation, error)) if *operation == name => Err(error.clone().into()),
            _ => Ok(value),
        };
        Box::pin(std::future::ready(answer))
    }
}

macro_rules! unexpected {
    ($($name:ident($argument:ty) -> $answer:ty;)*) => {$(
        fn $name<'a>(
            &'a self,
            _context: &'a BitbucketRequestContext,
            _input: $argument,
        ) -> Answer<'a, $answer> {
            panic!(concat!("unexpected ", stringify!($name)))
        }
    )*};
}

impl BitbucketPullRequestApi for Mock {
    fn get_viewer<'a>(&'a self, _context: &'a BitbucketRequestContext) -> Answer<'a, String> {
        panic!("unexpected get_viewer")
    }

    fn get_pull_request<'a>(
        &'a self,
        _context: &'a BitbucketRequestContext,
        _input: PullRequestInput,
    ) -> Answer<'a, BitbucketPullRequest> {
        self.answer("getPullRequest", self.pull_request.clone())
    }

    fn get_repository_permission<'a>(
        &'a self,
        _context: &'a BitbucketRequestContext,
        _input: RepositoryInput,
    ) -> Answer<'a, bool> {
        self.answer("getRepositoryPermission", true)
    }

    fn get_diff_stat<'a>(
        &'a self,
        _context: &'a BitbucketRequestContext,
        _input: PullRequestInput,
    ) -> Answer<'a, BitbucketDiffStat> {
        let empty = BitbucketDiffStat {
            additions: 0,
            deletions: 0,
            changed_files: 0,
        };
        self.answer("getDiffStat", empty)
    }

    fn get_mergeability<'a>(
        &'a self,
        _context: &'a BitbucketRequestContext,
        _input: PullRequestInput,
    ) -> Answer<'a, String> {
        self.answer("getMergeability", "unknown".to_owned())
    }

    fn list_comments<'a>(
        &'a self,
        _context: &'a BitbucketRequestContext,
        _input: PullRequestInput,
    ) -> Answer<'a, BitbucketCommentList> {
        let none = BitbucketCommentList {
            comments: Vec::new(),
            threads: Vec::new(),
            truncated: false,
        };
        self.answer("listComments", none)
    }

    fn list_commits<'a>(
        &'a self,
        _context: &'a BitbucketRequestContext,
        _input: PullRequestInput,
    ) -> Answer<'a, Vec<PullRequestCommit>> {
        self.answer("listCommits", Vec::new())
    }

    fn list_checks<'a>(
        &'a self,
        _context: &'a BitbucketRequestContext,
        _input: PullRequestInput,
    ) -> Answer<'a, Vec<server_pull_request_checks::PullRequestCheck>> {
        let build = server_pull_request_checks::PullRequestCheck {
            name: "build".to_owned(),
            status: "failure".to_owned(),
            description: None,
            url: None,
            native_id: None,
        };
        self.answer("listChecks", vec![build])
    }

    fn get_pipeline<'a>(
        &'a self,
        _context: &'a BitbucketRequestContext,
        _input: PipelineInput,
    ) -> Answer<'a, BitbucketPipeline> {
        let pipeline = self.pipeline.lock().unwrap().clone();
        match pipeline {
            Some(pipeline) => self.answer("getPipeline", pipeline),
            None => panic!("unexpected get_pipeline"),
        }
    }

    fn list_pipeline_steps<'a>(
        &'a self,
        _context: &'a BitbucketRequestContext,
        _input: PipelineUuidInput,
    ) -> Answer<'a, Vec<BitbucketPipelineStep>> {
        let steps = self.pipeline_steps.lock().unwrap().clone();
        self.answer("listPipelineSteps", steps)
    }

    fn read_pipeline_step_log<'a>(
        &'a self,
        _context: &'a BitbucketRequestContext,
        input: PipelineStepLogInput,
    ) -> Answer<'a, BitbucketStepLog> {
        let logs = self.step_logs.lock().unwrap();
        let found = logs
            .iter()
            .find(|(step, _)| *step == input.step_uuid)
            .map(|(_, log)| log.clone());
        let log = found.unwrap_or(BitbucketStepLog {
            body: String::new(),
            truncated: false,
        });
        self.answer("readPipelineStepLog", log)
    }

    fn rerun_pipeline<'a>(
        &'a self,
        _context: &'a BitbucketRequestContext,
        input: PipelineRerunInput,
    ) -> Answer<'a, ()> {
        self.rerun_bodies.lock().unwrap().push(input.body);
        self.answer("rerunPipeline", ())
    }

    unexpected! {
        list_pull_requests(ListPullRequestsInput) -> BitbucketPullRequestBatch;
        get_pull_request_diff(GetPullRequestDiffInput) -> BitbucketPullRequestDiff;
        get_file_revisions(GetFileRevisionsInput) -> BitbucketFileRevisions;
        list_reviewer_candidates(PullRequestInput) -> PullRequestReviewerCandidateList;
        set_reviewer_request(SetReviewerRequestInput) -> ();
        run_action(RunActionInput) -> Option<BitbucketPullRequest>;
        update_change_request(UpdateChangeRequestInput) -> ();
        comment(CommentInput) -> ();
        update_comment(CommentOnCommentInput) -> ();
        submit_review(SubmitReviewInput) -> ();
        reply_to_comment(CommentOnCommentInput) -> ();
        set_comment_resolution(SetCommentResolutionInput) -> ();
    }
}

fn raw_pull_request(number: i64, state: &str, updated_on: &str, closed_on: Value) -> Value {
    json!({
        "id": number,
        "title": format!("Pull request {number}"),
        "state": state,
        "source": { "branch": { "name": format!("feat/{number}") } },
        "destination": { "branch": { "name": "main" } },
        "created_on": "2025-06-16T06:20:58.415108+00:00",
        "updated_on": updated_on,
        "closed_on": closed_on,
        "links": {
            "html": { "href": format!("https://bitbucket.org/acme/web/pull-requests/{number}") },
        },
    })
}

fn mock(raw: &Value) -> Arc<Mock> {
    Arc::new(Mock {
        pull_request: decode_pull_request_json(&raw.to_string()).unwrap(),
        failing: Mutex::default(),
        pipeline: Mutex::default(),
        pipeline_steps: Mutex::default(),
        step_logs: Mutex::default(),
        rerun_bodies: Mutex::default(),
    })
}

fn open_pull_request() -> Arc<Mock> {
    let updated_on = "2025-06-20T10:00:00.000000+00:00";
    mock(&raw_pull_request(1, "OPEN", updated_on, Value::Null))
}

fn provider(
    api: Arc<dyn BitbucketPullRequestApi>,
    environment: &[(&str, &str)],
) -> BitbucketPullRequestProvider {
    let environment = (environment.iter())
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    BitbucketPullRequestProvider::make(api, environment, Arc::new(BitbucketRequestContext::default))
}

fn repository() -> ProviderRepositoryRef {
    ProviderRepositoryRef {
        cwd: "/repo".to_owned(),
        repository: "acme/web".to_owned(),
        host: "bitbucket.org".to_owned(),
    }
}

fn response_error(status: i64, retry_at: Option<f64>) -> BitbucketApiError {
    BitbucketApiError::BitbucketResponseError {
        operation: BitbucketApiOperation::Request,
        status,
        response_body_length: 0,
        retry_at,
        user_facing_detail: None,
    }
}

// BitbucketPullRequestProvider.test.ts:18
#[tokio::test]
async fn reads_pipeline_step_logs_and_reruns_the_pipeline() {
    const COMMIT: &str = "9f3a7c2d8b1e6f045a9c3d7e2b8f1a6c0d4e5f93";
    let api = open_pull_request();
    *api.pipeline.lock().unwrap() = Some(BitbucketPipeline {
        uuid: "{pipe}".to_owned(),
        commit: Some(COMMIT.to_owned()),
        completed: true,
        rerun_body: Some(
            json!({"target": {"type": "pipeline_ref_target", "ref_type": "branch", "ref_name": "main"}})
                .to_string(),
        ),
    });
    *api.pipeline_steps.lock().unwrap() = vec![BitbucketPipelineStep {
        uuid: "s1".to_owned(),
        name: "Test".to_owned(),
        ran: true,
        failed: true,
    }];
    *api.step_logs.lock().unwrap() = vec![(
        "s1".to_owned(),
        BitbucketStepLog {
            body: "line1\nline2\n\n".to_owned(),
            truncated: false,
        },
    )];
    let provider = provider(api.clone(), &[]);
    let input = ProviderRepositoryRef {
        cwd: "/repo".to_owned(),
        repository: "acme/web".to_owned(),
        host: "bitbucket.org".to_owned(),
    };
    let check = ProviderCheckReference {
        name: "build".to_owned(),
        url: Some("https://bitbucket.org/acme/web/pipelines/results/8126".to_owned()),
        native_id: Some(COMMIT.to_owned()),
    };

    let logs = provider
        .get_check_logs(&input, std::slice::from_ref(&check), 1)
        .await
        .unwrap();
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].log.as_deref(), Some("Step: Test\nline2"));
    assert_eq!(logs[0].detail, None);
    assert!(logs[0].truncated);

    let reruns = provider.rerun_checks(&input, &[check]).await.unwrap();
    assert_eq!(reruns.len(), 1);
    assert!(reruns[0].rerun);
    assert_eq!(reruns[0].detail, None);
    assert_eq!(
        api.rerun_bodies.lock().unwrap().as_slice(),
        [
            json!({"target": {"type": "pipeline_ref_target", "ref_type": "branch", "ref_name": "main"}})
        ]
    );
}

#[tokio::test]
async fn reads_the_time_of_each_state_from_closed_on() {
    let closed = "2025-06-16T23:40:46.222Z";
    for (state, merged_at, closed_at) in [
        ("MERGED", Some(closed), None),
        ("DECLINED", None, Some(closed)),
        ("OPEN", None, None),
    ] {
        let closed_on = match state {
            "OPEN" => Value::Null,
            _ => json!("2025-06-16T23:40:46.222238+00:00"),
        };
        // Comments after merging move this timestamp.
        let updated_on = "2025-06-20T10:00:00.000000+00:00";
        let api = mock(&raw_pull_request(52, state, updated_on, closed_on));
        let detail = provider(api, &[])
            .get_change_request(&repository(), 52)
            .await
            .unwrap();
        assert_eq!(
            (detail.merged_at.as_deref(), detail.closed_at.as_deref()),
            (merged_at, closed_at),
            "{state}"
        );
    }
}

// BitbucketPullRequestProvider.test.ts:65
#[tokio::test]
async fn preserves_rate_limits_while_recovering_other_optional_read_failures() {
    for operation in [
        "getMergeability",
        "listChecks",
        "getRepositoryPermission",
        "listComments",
        "listCommits",
    ] {
        for variant in ["response", "body read"] {
            for status in [429, 403] {
                let error = if variant == "response" {
                    response_error(status, Some(120_000.0))
                } else {
                    BitbucketApiError::BitbucketResponseBodyReadError {
                        operation: BitbucketApiOperation::Request,
                        status,
                        retry_at: Some(120_000.0),
                        cause: json!("response stream failed"),
                    }
                };
                let api = open_pull_request();
                *api.failing.lock().unwrap() = Some((operation, error));
                let provider = provider(api, &[]);
                let result = if ["listComments", "listCommits"].contains(&operation) {
                    let read = provider.get_change_request_activity(&repository(), 1).await;
                    read.map(drop)
                } else {
                    provider
                        .get_change_request(&repository(), 1)
                        .await
                        .map(drop)
                };
                let name = format!("{operation}, {variant}, {status}");
                if status == 429 {
                    let error = result.expect_err(&name);
                    assert_eq!(
                        (error.reason.as_str(), error.retry_at),
                        ("rate-limited", Some(120_000.0)),
                        "{name}"
                    );
                } else {
                    result.expect(&name);
                }
            }
        }
    }
}

// BitbucketPullRequestProvider.test.ts:138
#[tokio::test]
async fn reads_checks_and_state_without_other_requests() {
    let api = open_pull_request();
    // Any of these three would fail the read.
    let provider = provider(api.clone(), &[]);
    for unread in ["getDiffStat", "getMergeability", "getRepositoryPermission"] {
        *api.failing.lock().unwrap() = Some((unread, response_error(429, None)));
        let read = provider
            .get_change_request_checks(&repository(), 1)
            .await
            .unwrap();
        assert_eq!(
            (read.state.as_str(), read.checks[0].status.as_str()),
            ("open", "failure")
        );
    }
    *api.failing.lock().unwrap() = Some(("listChecks", response_error(429, Some(120_000.0))));
    let limited = provider
        .get_change_request_checks(&repository(), 1)
        .await
        .unwrap_err();
    assert_eq!(
        (limited.reason.as_str(), limited.retry_at),
        ("rate-limited", Some(120_000.0))
    );
}

// BitbucketPullRequestProvider.test.ts:182
#[test]
fn serves_only_bitbucket_cloud_hosts_unless_an_api_base_url_is_configured() {
    let served = |environment: &[(&str, &str)]| {
        let provider = provider(open_pull_request(), environment);
        [
            "bitbucket.org",
            "altssh.bitbucket.org",
            "bitbucket.example.com",
        ]
        .into_iter()
        .filter(|host| provider.serves_host(host))
        .collect::<Vec<_>>()
    };
    assert_eq!(served(&[]), ["bitbucket.org", "altssh.bitbucket.org"]);
    let base_url = "https://bitbucket.example.com/api";
    assert_eq!(
        served(&[("ORTRES_BITBUCKET_API_BASE_URL", base_url)]),
        [
            "bitbucket.org",
            "altssh.bitbucket.org",
            "bitbucket.example.com",
        ]
    );
}

// BitbucketPullRequestProvider.test.ts:207
#[test]
fn treats_only_an_http_401_as_unusable_credentials() {
    let reason = |status| bitbucket_provider_failure(&response_error(status, None).into()).reason;
    assert_eq!(reason(401), "unauthenticated");
    assert_eq!(reason(403), "failed");
    assert_eq!(reason(404), "not-found");
}

// BitbucketPullRequestProvider.test.ts:219
#[test]
fn reports_a_request_held_back_by_the_host_wide_pause_as_rate_limited() {
    let paused = SourceControlRateLimitPausedError {
        provider: "bitbucket".to_owned(),
        host: "bitbucket.org".to_owned(),
        retry_at: 120_000,
    };
    let failure = bitbucket_provider_failure(
        &BitbucketApiError::SourceControlRateLimitPausedError(paused).into(),
    );
    assert_eq!(
        (failure.reason.as_str(), failure.retry_at),
        ("rate-limited", Some(120_000.0))
    );
}

// BitbucketPullRequestProvider.test.ts:231 and 241
#[test]
fn keeps_merge_from_credentials_that_can_only_read_the_repository() {
    for (can_write, actions) in [(true, json!(["merge", "close"])), (false, json!(["close"]))] {
        assert_eq!(
            serde_json::to_value(bitbucket_viewer_permissions(can_write)).unwrap(),
            json!({
                "actions": actions,
                "comment": true,
                "resolve": true,
                "verdicts": ["comment", "approve", "request-changes"],
                "requestReviewers": true,
            })
        );
    }
}

/// An ISO instant as `YYYY-MM-DDTHH:MM:SS` and six fraction digits, which sort by time.
fn micros(stamp: &str) -> String {
    let fraction: String = (stamp[19..].chars().skip(1))
        .take_while(char::is_ascii_digit)
        .collect();
    format!("{}.{fraction:0<6}", &stamp[..19])
}

// BitbucketPullRequestProvider.listing.test.ts:9
#[tokio::test]
async fn pages_through_rows_that_share_an_update_instant() {
    // Bitbucket stamps to the microsecond; 3 shares 1 and 2's millisecond but sorts after them.
    let updated_on = |number: i64| match number {
        1 | 2 => "2026-10-12T00:00:00.000500+00:00",
        3 => "2026-10-12T00:00:00.000200+00:00",
        _ => "2026-10-11T00:00:00.000000+00:00",
    };
    let filters: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = Arc::clone(&filters);
    let bound = Regex::new(r"updated_on (<=?) (\S+)").unwrap();
    let excluded = Regex::new(r"id != (\d+)").unwrap();
    let layer = make_layer(LayerInput::default(), move |request| {
        let url = reqwest::Url::parse(&request.url).unwrap();
        let filter = url
            .query_pairs()
            .find(|(name, _)| name == "q")
            .map(|(_, value)| value.into_owned())
            .unwrap_or_default();
        let bound = (bound.captures(&filter)).map(|found| (found[1] == *"<", micros(&found[2])));
        let excluded: HashSet<i64> = (excluded.captures_iter(&filter))
            .map(|found| found[1].parse().unwrap())
            .collect();
        let values: Vec<Value> = (1..=5)
            .filter(|number| {
                let updated = micros(updated_on(*number));
                let older = bound.as_ref().is_none_or(|(strictly, bound)| {
                    updated < *bound || (!strictly && updated == *bound)
                });
                older && !excluded.contains(number)
            })
            .map(|number| raw_pull_request(number, "OPEN", updated_on(number), Value::Null))
            .collect();
        seen.lock().unwrap().push(filter);
        json_reply(json!({ "values": values }))
    });
    let api = LiveBitbucketPullRequestApi::make(Arc::clone(&layer.api));
    let provider = provider(Arc::new(api), &[]);
    let list = async |cursor: Option<(&str, i64, &[i64])>| {
        let page = provider
            .list_change_requests(&ListChangeRequestsInput {
                repository: repository(),
                state: "open".to_owned(),
                viewer: "bilal".to_owned(),
                limit: 2,
                query: None,
                cursor: cursor.map(|(updated_before, delivered, seen_at)| ProviderListCursor {
                    updated_before: updated_before.to_owned(),
                    delivered,
                    seen_at: Some(seen_at.to_vec()),
                    resume_after: None,
                }),
                filters: None,
            })
            .await
            .unwrap();
        let numbers: Vec<i64> = page.items.iter().map(|item| item.number).collect();
        (numbers, page.truncated)
    };

    assert_eq!(list(None).await, (vec![1, 2], true));
    // The cursor carries the instant cut to the millisecond, as the app normalizes it.
    let second = list(Some(("2026-10-12T00:00:00.000Z", 2, &[1, 2]))).await;
    assert_eq!(second.0, [3, 4]);
    let filter = filters.lock().unwrap().last().unwrap().clone();
    for part in [
        "updated_on < 2026-10-12T00:00:00.001Z",
        "id != 1",
        "id != 2",
    ] {
        assert!(filter.contains(part), "{filter}");
    }
    let last = list(Some(("2026-10-11T00:00:00.000Z", 4, &[4]))).await;
    assert_eq!(last, (vec![5], false));
}

#[test]
fn a_declined_pull_request_answers_with_what_the_write_told() {
    let raw = raw_pull_request(
        7,
        "DECLINED",
        "2025-06-20T10:00:00.000000+00:00",
        Value::Null,
    );
    let summary = to_action_summary(decode_pull_request_json(&raw.to_string()).unwrap());
    assert_eq!(
        serde_json::to_value(summary).unwrap(),
        json!({
            "number": 7,
            "title": "Pull request 7",
            "url": "https://bitbucket.org/acme/web/pull-requests/7",
            "headBranch": "feat/7",
            "baseBranch": "main",
            "state": "closed",
            "isDraft": false,
            "updatedAt": "2025-06-20T10:00:00.000Z",
        })
    );
}
