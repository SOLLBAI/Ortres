#![allow(dead_code)]
// The error carries the whole TS error value.
#![allow(clippy::result_large_err)]

//! Port of `packages/source-control-tanstack-source/src/server/TanStackSourcePullRequestProvider.ts`,
//! lines 1-460 (part 1), plus `merge`, which that range declares. `make` is
//! `TanStackSourcePullRequestProvider::make`. As for the other hosts, `PullRequestProviderApi` in
//! Rust is synchronous, so the operations are inherent methods. The span annotations are not
//! ported.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use futures::stream::{self, BoxStream, StreamExt, TryStreamExt};
use ortres_shared::js_text::js_trim;
use regex::Regex;
use reqwest::{Method, Url};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::forge::source_control_tanstack_source::server_tan_stack_source_api::{
    TanStackSourceApi, TanStackSourceApiError, TanStackSourceApiRequest,
    TanStackSourceApiResponse,
};
use crate::forge::source_control_tanstack_source::server_tan_stack_source_events::PullRequestEventsInput;
use crate::forge::source_control_tanstack_source::server_tan_stack_source_hosts::{
    TANSTACK_SOURCE_HOSTS, tan_stack_source_host, tan_stack_source_repository_path,
};
use crate::forge::source_control_tanstack_source::server_tan_stack_source_json::completed_status::{
    checks_state_of, head_branch_name, iso, pull_url, to_actor, to_checks,
};
use crate::forge::source_control_tanstack_source::server_tan_stack_source_json::{
    SourceCheckRuns, SourceCiJob, SourceCiRun, SourceCiRunDetail, SourceCiRuns, SourceFiles,
    SourceMergeChecks, SourcePull, SourcePullDetail, SourcePullState, SourcePulls, SourceStack,
};
use crate::forge::source_control_tanstack_source::server_tan_stack_source_listing::{
    ListedRow, Listed, read_merged,
};
use crate::forge::source_control_tanstack_source::shared_definition::{
    KIND, TANSTACK_SOURCE_HOST,
};
use crate::server_pull_request_provider::provider_diff_file_contents::{
    ProviderRepositoryRef, PullRequestAction, PullRequestCapabilities, PullRequestChecks, PullRequestEditCapabilities,
    PullRequestInvolvement, PullRequestListFilters, PullRequestMergeMethod,
    PullRequestReviewCapabilities, PullRequestReviewVerdict, PullRequestReviewerCapabilities,
    PullRequestUpdateMethod,
};
use crate::server_pull_request_provider::{
    ProviderChangeRequest, ProviderChangeRequestDetail, ProviderChangeRequestPage,
    ProviderChangeRequestSummary, ProviderListCursor, PullRequestCheck, PullRequestLabel,
    PullRequestMergeCapabilities, PullRequestProviderError, PullRequestStackMembership,
    PullRequestViewerPermissions,
};

pub(super) type Provided<A> = Result<A, PullRequestProviderError>;
pub(super) type Events =
    Arc<dyn Fn(&PullRequestEventsInput) -> BoxStream<'static, ()> + Send + Sync>;

const PAGE_LIMIT: usize = 5;
const VIEWER_TTL: Duration = Duration::from_secs(5 * 60);
const VIEWER_CAPACITY: usize = 4;
/// Runs of a pull request are listed newest first, a page at a time.
const CI_RUNS_LIMIT: usize = 30;
const CI_RUN_PAGES: usize = 3;
/// Runs at one head whose jobs are read, re-runs included.
const MAX_CI_RUNS: usize = 12;
/// Strips the terminal colour codes CI logs keep.
pub(super) static ANSI: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]").ok());

/// `unavailableRequirement.missing`.
pub const UNAVAILABLE_MISSING: &str = "Install the src CLI and run `src auth login --web`, save a TanStack Source token in Settings, or set SRC_TOKEN on the server.";
/// `unavailableRequirement.unauthenticated`.
pub const UNAVAILABLE_UNAUTHENTICATED: &str = "TanStack Source refused the server's credential. Run `src auth login --web` again, or replace the token saved in Settings.";
pub const READS_PUBLIC_HOST_WITHOUT_CHECKOUT: bool = true;

pub fn serves_host(host: &str) -> bool {
    tan_stack_source_host(host).is_some()
}

/// `CAPABILITIES`. The actions are the definition's `changeRequestActions`, in its order.
pub fn capabilities() -> PullRequestCapabilities {
    PullRequestCapabilities {
        diff: true,
        comment: true,
        actions: vec![
            PullRequestAction::Merge,
            PullRequestAction::Ready,
            PullRequestAction::Draft,
            PullRequestAction::Close,
            PullRequestAction::Reopen,
            PullRequestAction::UpdateBranch,
            PullRequestAction::EnableAutoMerge,
            PullRequestAction::DisableAutoMerge,
            PullRequestAction::Revert,
        ],
        merge_methods: vec![
            PullRequestMergeMethod::Merge,
            PullRequestMergeMethod::Squash,
        ],
        delete_branch: None,
        update_methods: Some(vec![
            PullRequestUpdateMethod::Merge,
            PullRequestUpdateMethod::Rebase,
        ]),
        search: true,
        reactions: Some(false),
        viewed_files: None,
        review: PullRequestReviewCapabilities {
            inline_comment: true,
            range_comment: Some(true),
            reply: true,
            resolve: true,
            verdicts: vec![
                PullRequestReviewVerdict::Approve,
                PullRequestReviewVerdict::RequestChanges,
                PullRequestReviewVerdict::Comment,
            ],
        },
        // Source lists no collaborators to pick from; reviewers are requested by username.
        reviewers: PullRequestReviewerCapabilities {
            request: true,
            list_candidates: false,
            search_candidates: None,
        },
        edit: Some(PullRequestEditCapabilities {
            change_request: true,
            comment: true,
            maintainer_edits: None,
        }),
        stacks: Some(true),
        // A merge lands every layer below it on its own; there is no separate stack action.
        stack_actions: Some(false),
        stack_auto_merge: None,
        labels: Some(true),
        mentions: None,
        reference_sigils: None,
        checks_always_report: None,
        withheld_file_diff: None,
    }
}

/// A pull request within a repository (`PullRef`).
#[derive(Clone, Copy)]
pub(super) struct PullRef<'a> {
    pub input: &'a ProviderRepositoryRef,
    pub number: i64,
}

pub(super) fn failure(
    operation: &str,
    detail: &str,
    cause: Option<String>,
) -> PullRequestProviderError {
    PullRequestProviderError {
        provider: KIND.to_owned(),
        operation: operation.to_owned(),
        reason: "failed".to_owned(),
        detail: detail.to_owned(),
        retry_at: None,
        access_hint: None,
        cause,
    }
}

pub(super) fn to_provider_error(
    operation: &str,
    error: TanStackSourceApiError,
) -> PullRequestProviderError {
    let reason = serde_json::to_value(error.reason).ok();
    let cause = serde_json::to_string(&error).ok();
    PullRequestProviderError {
        provider: KIND.to_owned(),
        operation: operation.to_owned(),
        reason: (reason.as_ref().and_then(Value::as_str))
            .unwrap_or("failed")
            .to_owned(),
        detail: error.detail,
        retry_at: error.retry_at,
        access_hint: None,
        cause,
    }
}

/// `new URLSearchParams(params)`.
pub(super) fn search_params(params: &[(&str, &str)]) -> String {
    let url = Url::parse_with_params("https://localhost/", params);
    url.ok()
        .and_then(|url| url.query().map(str::to_owned))
        .unwrap_or_default()
}

pub(super) fn repository_path(operation: &str, input: &ProviderRepositoryRef) -> Provided<String> {
    tan_stack_source_host(&input.host)
        .and_then(|_| tan_stack_source_repository_path(&input.repository))
        .map(|repository| format!("/repos/{repository}"))
        .ok_or_else(|| {
            let hosts = TANSTACK_SOURCE_HOSTS.join(" and ");
            let detail = format!("TanStack Source serves owner/name repositories on {hosts}.");
            failure(operation, &detail, None)
        })
}

pub(super) fn pull_path(operation: &str, pull: PullRef<'_>) -> Provided<String> {
    let base = repository_path(operation, pull.input)?;
    Ok(format!("{base}/pulls/{}", pull.number))
}

/// `resolvePullRequestAuthorFilter` of `@ortres/contracts`.
fn resolve_pull_request_author_filter(author: &str, viewer: &str) -> String {
    let trimmed = js_trim(author);
    let me = trimmed.strip_prefix('@').unwrap_or(trimmed);
    if me.eq_ignore_ascii_case("me") && !js_trim(viewer).is_empty() {
        viewer.to_owned()
    } else {
        trimmed.to_owned()
    }
}

pub(super) fn permissions_of(
    pull: &SourcePullDetail,
    viewer: Option<&str>,
) -> PullRequestViewerPermissions {
    let open = pull.state == SourcePullState::Open;
    let authored = viewer.is_some_and(|viewer| {
        (pull.author.as_deref())
            .is_some_and(|author| author.to_lowercase() == viewer.to_lowercase())
    });
    let actions: Vec<&str> = if open {
        let mut actions = vec![if pull.draft { "ready" } else { "draft" }, "close"];
        actions.extend((!pull.draft).then_some("merge"));
        actions.push("update-branch");
        actions.push(if pull.auto_merge.is_none() {
            "enable-auto-merge"
        } else {
            "disable-auto-merge"
        });
        actions
    } else if pull.state == SourcePullState::Closed {
        vec!["reopen"]
    } else {
        Vec::new()
    };
    let owned = |values: &[&str]| values.iter().map(|value| (*value).to_owned()).collect();
    PullRequestViewerPermissions {
        stack_rebase: None,
        actions: owned(&actions),
        comment: pull.locked != Some(true),
        resolve: true,
        // Source refuses an author's approval and request for changes, as GitHub does.
        verdicts: if authored {
            owned(&["comment"])
        } else {
            owned(&["approve", "request-changes", "comment"])
        },
        request_reviewers: open,
        update_methods: Some(if open {
            owned(&["merge", "rebase"])
        } else {
            Vec::new()
        }),
        labels: Some(true),
        edit_change_request: Some(true),
        maintainer_edits: None,
    }
}

fn state_name(state: SourcePullState) -> &'static str {
    match state {
        SourcePullState::Open => "open",
        SourcePullState::Closed => "closed",
        SourcePullState::Merged => "merged",
    }
}

fn date(operation: &str, millis: f64) -> Provided<String> {
    iso(millis).ok_or_else(|| unreadable(operation, format!("invalid time {millis}")))
}

fn unreadable(operation: &str, cause: String) -> PullRequestProviderError {
    failure(
        operation,
        "TanStack Source returned an unreadable response.",
        Some(cause),
    )
}

/// `toChangeRequest` and `toSummary` of `tanStackSourceJson.ts` and this file, for a detail row.
pub(super) struct Summary {
    pub row: ProviderChangeRequest,
    pub head_sha: Option<String>,
    pub auto_merge_enabled: bool,
    pub auto_merge_method: Option<String>,
}

pub(super) fn to_summary(
    operation: &str,
    pull: &SourcePullDetail,
    input: &ProviderRepositoryRef,
) -> Provided<Summary> {
    let created_at = date(operation, pull.created_at)?;
    let merged_at = (pull.merged_at)
        .map(|millis| date(operation, millis))
        .transpose()?;
    let mergeability = match pull.mergeable {
        Some(true) => "mergeable",
        Some(false) => "conflicting",
        None => "unknown",
    };
    let visibility = (pull.visibility.clone())
        .filter(|visibility| visibility == "private" || visibility == "public");
    let method = (pull.auto_merge.as_ref())
        .and_then(|auto| auto.method.clone())
        .filter(|method| method == "merge" || method == "squash");
    Ok(Summary {
        row: ProviderChangeRequest {
            stack: None,
            number: pull.number,
            title: pull.title.clone(),
            url: pull_url(&input.host, &input.repository, pull.number),
            author: to_actor(pull.author.as_deref(), &input.host),
            head_branch: head_branch_name(&pull.head),
            head_repository_name_with_owner: None,
            base_branch: pull.base.clone(),
            state: state_name(pull.state).to_owned(),
            is_draft: pull.draft,
            mergeability: mergeability.to_owned(),
            rebase_required: None,
            additions: 0,
            deletions: 0,
            // Source reports no update time; creation is the latest it can vouch for.
            updated_at: created_at.clone(),
            created_at,
            closed_at: None,
            merged_at,
            review_request_logins: pull.review_requests.clone().unwrap_or_default(),
            assignees: None,
            labels: (pull.labels.iter().flatten())
                .map(|name| PullRequestLabel {
                    name: name.clone(),
                    color: None,
                    description: None,
                })
                .collect(),
            review_decision: None,
            checks_state: None,
            visibility,
        },
        head_sha: pull.head_sha.clone(),
        auto_merge_enabled: pull.auto_merge.is_some(),
        auto_merge_method: method,
    })
}

impl Listed for SourcePull {
    fn listed(&self) -> ListedRow {
        ListedRow {
            created_at: self.created_at as u64,
            number: u64::try_from(self.number).unwrap_or_default(),
        }
    }
}

/// The merge checks are absent for a head Source has not reported.
pub(super) struct Checks {
    pub checks: Vec<PullRequestCheck>,
    pub merge: Option<SourceMergeChecks>,
}

#[derive(Deserialize)]
struct SourceUser {
    username: String,
}

struct Viewer {
    host: String,
    username: String,
    read_at: Instant,
}

pub struct TanStackSourcePullRequestProvider {
    api: Arc<TanStackSourceApi>,
    pub(super) events: Events,
    /// Held while a viewer is read, so that callers share one read.
    viewers: tokio::sync::Mutex<Vec<Viewer>>,
}

impl TanStackSourcePullRequestProvider {
    pub fn make(api: Arc<TanStackSourceApi>, events: Events) -> Self {
        Self {
            api,
            events,
            viewers: tokio::sync::Mutex::default(),
        }
    }

    pub(super) async fn send(
        &self,
        operation: &str,
        host: &str,
        method: Option<Method>,
        path: String,
        body: Option<Value>,
    ) -> Provided<String> {
        let request = TanStackSourceApiRequest {
            host: host.to_owned(),
            operation: operation.to_owned(),
            method,
            path,
            body,
            accept: None,
        };
        let answer = self.api.request(request).await;
        answer.map_err(|error| to_provider_error(operation, error))
    }

    pub(super) async fn read<T: DeserializeOwned>(
        &self,
        operation: &str,
        host: &str,
        path: String,
    ) -> Provided<T> {
        let raw = self.send(operation, host, None, path, None).await?;
        serde_json::from_str(&raw).map_err(|cause| unreadable(operation, cause.to_string()))
    }

    pub(super) async fn read_pull(
        &self,
        operation: &str,
        pull: PullRef<'_>,
    ) -> Provided<SourcePullDetail> {
        let path = pull_path(operation, pull)?;
        self.read(operation, &pull.input.host, path).await
    }

    pub(super) async fn viewer_of(&self, host: &str) -> Provided<String> {
        let host = host.to_lowercase();
        let mut viewers = self.viewers.lock().await;
        viewers.retain(|viewer| viewer.read_at.elapsed() < VIEWER_TTL);
        if let Some(viewer) = viewers.iter().find(|viewer| viewer.host == host) {
            return Ok(viewer.username.clone());
        }
        let user: SourceUser = self.read("getViewer", &host, "/user".to_owned()).await?;
        if viewers.len() >= VIEWER_CAPACITY {
            viewers.remove(0);
        }
        viewers.push(Viewer {
            host,
            username: user.username.clone(),
            read_at: Instant::now(),
        });
        Ok(user.username)
    }

    /// The Source CI jobs of every run at `head_sha`, by job id, so each check links to its run
    /// and log and a re-run's jobs group with the ones they replace. Runs come newest first.
    async fn read_ci_jobs(
        &self,
        operation: &str,
        pull: PullRef<'_>,
        head_sha: &str,
    ) -> Provided<HashMap<String, SourceCiJob>> {
        let base = repository_path(operation, pull.input)?;
        let host = &pull.input.host;
        let mut runs: Vec<SourceCiRun> = Vec::new();
        let mut cursor: Option<String> = None;
        let number = pull.number.to_string();
        let limit = CI_RUNS_LIMIT.to_string();
        for _ in 0..CI_RUN_PAGES {
            let mut query = vec![("pull", number.as_str()), ("limit", limit.as_str())];
            query.extend(cursor.as_deref().map(|cursor| ("cursor", cursor)));
            let path = format!("{base}/ci/runs?{}", search_params(&query));
            let listed: SourceCiRuns = self.read(operation, host, path).await?;
            let before = runs.len();
            runs.extend((listed.items.into_iter()).filter(|run| run.head_sha == head_sha));
            // Runs of older heads follow the head's own, so a page past them ends the search.
            let past = runs.len() == before && !runs.is_empty();
            cursor = listed.next;
            if cursor.is_none() || past {
                break;
            }
        }
        runs.truncate(MAX_CI_RUNS);
        let reads: Vec<_> = runs
            .into_iter()
            .map(|run| {
                let path = format!("{base}/ci/runs/{}", run.id);
                async move {
                    let detail: SourceCiRunDetail = self.read(operation, host, path).await?;
                    Ok::<_, PullRequestProviderError>((run, detail))
                }
            })
            .collect();
        let details: Vec<_> = stream::iter(reads).buffered(4).try_collect().await?;
        let mut jobs = HashMap::new();
        for (run, detail) in details {
            for job in detail.jobs {
                let Some(id) = job.job_id else {
                    continue;
                };
                jobs.insert(
                    id,
                    SourceCiJob {
                        run_id: run.id.clone(),
                        workflow: run.workflow.clone(),
                        key: job.key,
                        run_url: run.html_url.clone(),
                    },
                );
            }
        }
        Ok(jobs)
    }

    pub(super) async fn read_checks(
        &self,
        operation: &str,
        pull: PullRef<'_>,
        head_sha: Option<&str>,
    ) -> Provided<Checks> {
        let Some(head_sha) = head_sha else {
            return Ok(Checks {
                checks: Vec::new(),
                merge: None,
            });
        };
        let base = repository_path(operation, pull.input)?;
        let path = pull_path(operation, pull)?;
        let host = &pull.input.host;
        let runs = format!("{base}/check-runs?{}", search_params(&[("sha", head_sha)]));
        let (runs, jobs, merge) = futures::try_join!(
            self.read::<SourceCheckRuns>(operation, host, runs),
            // Without its run a job still shows; it just links to no log.
            async {
                let jobs = self.read_ci_jobs(operation, pull, head_sha).await;
                Ok(jobs.unwrap_or_default())
            },
            self.read::<SourceMergeChecks>(operation, host, format!("{path}/checks")),
        )?;
        let required: HashSet<String> = (merge.checks.iter())
            .map(|check| check.name.clone())
            .collect();
        Ok(Checks {
            checks: to_checks(&runs, &jobs, &required),
            merge: Some(merge),
        })
    }

    pub(super) async fn read_stack(
        &self,
        operation: &str,
        pull: PullRef<'_>,
    ) -> Provided<SourceStack> {
        let path = pull_path(operation, pull)?;
        let path = format!("{path}/stack");
        self.read(operation, &pull.input.host, path).await
    }

    pub(super) async fn merge(
        &self,
        pull: PullRef<'_>,
        merge_method: Option<PullRequestMergeMethod>,
        expected_head_sha: Option<&str>,
    ) -> Provided<()> {
        const OPERATION: &str = "merge";
        let read = self.read_pull(OPERATION, pull).await?;
        if read.state == SourcePullState::Merged {
            return Ok(());
        }
        let Some(sha) = expected_head_sha.or(read.head_sha.as_deref()) else {
            return Err(failure(
                OPERATION,
                "TanStack Source has not reported the pull request's head yet.",
                None,
            ));
        };
        let path = format!("{}/merge", pull_path(OPERATION, pull)?);
        let method = if merge_method == Some(PullRequestMergeMethod::Squash) {
            "squash"
        } else {
            "merge"
        };
        let body = json!({ "merge_method": method, "sha": sha });
        let host = &pull.input.host;
        self.send(OPERATION, host, Some(Method::PUT), path, Some(body))
            .await
            .map(drop)
    }

    pub async fn get_viewer(&self, host: Option<&str>) -> Provided<String> {
        self.viewer_of(host.unwrap_or(TANSTACK_SOURCE_HOST)).await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn list_change_requests(
        &self,
        input: &ProviderRepositoryRef,
        state: &str,
        involvement: PullRequestInvolvement,
        viewer: &str,
        limit: u32,
        query: Option<&str>,
        cursor: Option<&ProviderListCursor>,
        filters: Option<&PullRequestListFilters>,
    ) -> Provided<ProviderChangeRequestPage> {
        const OPERATION: &str = "listChangeRequests";
        let base = repository_path(OPERATION, input)?;
        let mut fixed: Vec<(&str, String)> = Vec::new();
        let words = query.map_or("", js_trim);
        if !words.is_empty() {
            fixed.push(("query", words.to_owned()));
        }
        if involvement == PullRequestInvolvement::Authored {
            fixed.push(("author", "@me".to_owned()));
        }
        if involvement == PullRequestInvolvement::Reviewing {
            fixed.push(("reviewRequested", "@me".to_owned()));
        }
        let author = filters.and_then(|filters| filters.author.as_deref());
        if let Some(author) = author
            && involvement != PullRequestInvolvement::Authored
        {
            fixed.push(("author", resolve_pull_request_author_filter(author, viewer)));
        }
        let label =
            (filters.and_then(|filters| filters.labels.as_ref())).and_then(|labels| labels.first());
        if let Some([label]) = label.map(Vec::as_slice) {
            fixed.push(("label", label.clone()));
        }
        if let Some(draft) = filters.and_then(|filters| filters.draft.as_deref()) {
            fixed.push(("draft", (draft == "only").to_string()));
        }
        let limit = usize::try_from(limit).unwrap_or(usize::MAX).max(1);
        // Source lists open or closed rows; closed ones include the merged.
        let states: &[&str] = match state {
            "all" => &["open", "closed"],
            "open" => &["open"],
            _ => &["closed"],
        };
        let read_page = |row_state: String, page: Option<String>| {
            let mut params: Vec<(&str, &str)> = (fixed.iter())
                .map(|(name, value)| (*name, value.as_str()))
                .collect();
            params.push(("state", &row_state));
            params.extend(page.as_deref().map(|page| ("cursor", page)));
            let path = format!("{base}/pulls?{}", search_params(&params));
            async move {
                let rows: SourcePulls = self.read(OPERATION, &input.host, path).await?;
                Ok::<_, PullRequestProviderError>((rows.items, rows.next))
            }
        };
        let keep = |pull: &SourcePull| state != "merged" || pull.state == SourcePullState::Merged;
        // The service ends a listing at a page without rows, so a page a filter emptied reads on.
        let mut resume = cursor.and_then(|cursor| cursor.resume_after.clone());
        let mut listings = 1;
        let (items, next) = loop {
            let after = resume.as_deref();
            let (items, next) =
                read_merged(states, after, limit, PAGE_LIMIT, &read_page, keep).await?;
            if !items.is_empty() || next.is_none() || listings == PAGE_LIMIT {
                break (items, next);
            }
            resume = next;
            listings += 1;
        };
        // List rows name no base, which the list shows, so each delivered row is read in full.
        let reads: Vec<_> = items
            .iter()
            .map(|pull| {
                let pull = PullRef {
                    input,
                    number: pull.number,
                };
                self.read_pull(OPERATION, pull)
            })
            .collect();
        let details: Vec<_> = stream::iter(reads).buffered(8).try_collect().await?;
        let items = details
            .iter()
            .map(|pull| Ok(to_summary(OPERATION, pull, input)?.row))
            .collect::<Provided<_>>()?;
        Ok(ProviderChangeRequestPage {
            items,
            truncated: next.is_some(),
            continues: next.is_some(),
            cursor_advance: None,
            resume_after: next,
        })
    }

    pub async fn get_change_request_summary(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Provided<ProviderChangeRequestSummary> {
        const OPERATION: &str = "getChangeRequestSummary";
        let pull = PullRef { input, number };
        let read = self.read_pull(OPERATION, pull).await?;
        let checks = self
            .read_checks(OPERATION, pull, read.head_sha.as_deref())
            .await
            .map_or_else(|_| Vec::new(), |read| read.checks);
        let summary = to_summary(OPERATION, &read, input)?;
        let row = summary.row;
        Ok(ProviderChangeRequestSummary {
            number: row.number,
            title: row.title,
            url: row.url,
            head_branch: row.head_branch,
            base_branch: row.base_branch,
            state: row.state,
            is_draft: Some(row.is_draft),
            closed_at: None,
            merged_at: row.merged_at,
            updated_at: row.updated_at,
            author: row.author,
            additions: None,
            deletions: None,
            changed_files: read.changed_files,
            review_decision: None,
            checks_state: checks_state_of(&checks).map(str::to_owned),
            mergeability: Some(row.mergeability),
            rebase_required: None,
            stack: None,
            head_sha: summary.head_sha,
            auto_merge_enabled: Some(summary.auto_merge_enabled),
            merge_queue: None,
            auto_merge_method: summary.auto_merge_method,
        })
    }

    pub async fn get_change_request_checks(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Provided<PullRequestChecks> {
        const OPERATION: &str = "getChangeRequestChecks";
        let pull = PullRef { input, number };
        let read = self.read_pull(OPERATION, pull).await?;
        let checked = self
            .read_checks(OPERATION, pull, read.head_sha.as_deref())
            .await?;
        Ok(PullRequestChecks {
            observed_at: None,
            state: state_name(read.state).to_owned(),
            checks: checked.checks,
        })
    }

    pub async fn get_change_request(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Provided<ProviderChangeRequestDetail> {
        const OPERATION: &str = "getChangeRequest";
        let pull = PullRef { input, number };
        let read = self.read_pull(OPERATION, pull).await?;
        let path = pull_path(OPERATION, pull)?;
        let (checked, files, viewer, stack) = futures::try_join!(
            self.read_checks(OPERATION, pull, read.head_sha.as_deref()),
            async {
                let path = format!("{path}/files");
                let files = self.read::<SourceFiles>(OPERATION, &input.host, path);
                Ok(files.await.ok())
            },
            async { Ok(self.viewer_of(&input.host).await.ok()) },
            async { Ok(self.read_stack(OPERATION, pull).await.ok()) },
        )?;
        let counted = files.and_then(|files| files.files);
        let mut permissions = permissions_of(&read, viewer.as_deref());
        let may_merge = checked.merge.as_ref().is_none_or(|merge| merge.may_merge);
        if !may_merge {
            permissions.actions.retain(|action| action != "merge");
        }
        let checks_state = checks_state_of(&checked.checks).map(str::to_owned);
        let membership = stack.and_then(|stack| {
            let index = (stack.members.iter()).position(|member| member.number == read.number)?;
            let first = stack.members.first().filter(|_| stack.members.len() > 1)?;
            Some(PullRequestStackMembership {
                number: first.number,
                position: i64::try_from(index).ok()? + 1,
                size: i64::try_from(stack.members.len()).ok()?,
                base: first.base_ref.clone(),
            })
        });
        let total = |of: fn(&Option<i64>, &Option<i64>) -> Option<i64>| {
            (counted.iter().flatten())
                .map(|file| of(&file.additions, &file.deletions).unwrap_or(0))
                .sum::<i64>()
        };
        let additions = total(|additions, _| *additions);
        let deletions = total(|_, deletions| *deletions);
        let changed_files = (read.changed_files)
            .or_else(|| {
                counted
                    .as_ref()
                    .and_then(|files| i64::try_from(files.len()).ok())
            })
            .unwrap_or(0);
        let summary = to_summary(OPERATION, &read, input)?;
        let row = summary.row;
        let base_comparison = match checked.merge.as_ref().and_then(|merge| merge.up_to_date) {
            Some(true) => "up-to-date",
            Some(false) => "behind",
            None => "unknown",
        };
        Ok(ProviderChangeRequestDetail {
            stack: membership,
            number: row.number,
            title: row.title,
            url: row.url,
            author: row.author,
            head_branch: row.head_branch,
            head_repository_name_with_owner: read.head_repo.clone(),
            base_branch: read.base.clone(),
            state: row.state,
            is_draft: row.is_draft,
            mergeability: row.mergeability,
            rebase_required: None,
            additions,
            deletions,
            created_at: row.created_at,
            updated_at: row.updated_at,
            review_request_logins: row.review_request_logins,
            labels: row.labels,
            review_decision: None,
            checks_state,
            visibility: row.visibility,
            maintainer_can_modify: None,
            head_sha: summary.head_sha,
            body: read.body.clone().unwrap_or_default(),
            changed_files,
            merged_at: row.merged_at,
            merge_commit_sha: read.merge_commit_sha.clone(),
            merged_by: to_actor(read.merged_by.as_deref(), &input.host),
            closed_at: None,
            reviewers: Vec::new(),
            checks: checked.checks,
            merge_capabilities: PullRequestMergeCapabilities {
                merge: may_merge,
                squash: may_merge,
                rebase: false,
                fast_forward: None,
                merge_trains_enabled: None,
            },
            viewer_permissions: permissions,
            base_comparison: Some(base_comparison.to_owned()),
            behind_by: None,
            auto_merge_enabled: Some(summary.auto_merge_enabled),
            merge_queue: None,
            auto_merge_method: summary.auto_merge_method,
            unresolved_threads_block_merge: None,
            workflow_approvals_required: None,
            merge_queue_removal: None,
        })
    }
}

mod pull;

#[cfg(test)]
mod tests;
