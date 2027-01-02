//! Port of `packages/source-control-gitcafe/src/server/GitCafePullRequestProvider.ts`,
//! lines 814-1396: the listing, the reads and the review writes.
#![allow(dead_code)]
// The error carries the whole TS error value.
#![allow(clippy::result_large_err)]

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use futures::{StreamExt, TryStreamExt, stream};
use ortres_shared::js_text::js_trim;
use regex::Regex;
use reqwest::Method;
use serde_json::json;

use super::super::server_git_cafe_api::{encode_uri_component, search_params};
use super::super::server_git_cafe_pull_request_json::{
    GitCafeActorEntries, GitCafeChecks, GitCafeCommits, GitCafeDiff, GitCafeLabels, GitCafePull,
    GitCafePullDetail, GitCafePulls, GitCafeReactions, GitCafeReviews, Label, ReviewerActor,
};
use super::super::server_git_cafe_pull_request_json_repository_on_host::{
    RepositoryOnHost, checks_state_of, to_activity, to_change_request, to_checks, to_diff,
    to_reviewer_candidates, to_reviewers, to_stack, to_viewer_permissions,
};
use super::read_comments::{
    DiffInput, RunActionInput, ToggledList, explain_reviewer_scopes, is_check_failure,
    is_forbidden, wire_name,
};
use super::{
    AUTHOR_DISCOVERY_PAGES, CHANGES_PAGE_LIMIT, CHECK_LOG_TAIL_BYTES, CheckLog, CommentDetail,
    DIFF_FILES_BATCH, Failed, FilterParams, GitCafePullRequestProvider, LineStats, Listed,
    MERGE_IN_FLIGHT, PAGE_SIZE, Principal, SourceSnapshot, Status, Versioned, Written, author_key,
    date_millis, decode_action_reply, detailable_paths, encode_ids, failure, is_commit_oid, is_id,
    merge_strategy_open, parse_position, pull_path, repository_path, settled_merge, with_details,
};
use crate::server_pull_request_provider::provider_diff_file_contents::{
    ProviderDiffFileContents, ProviderDiffFilePath, ProviderDiffFilePaths, ProviderRepositoryRef,
    PullRequestAction, PullRequestInvolvement, PullRequestListFilters,
    PullRequestReviewCommentDraft, PullRequestReviewVerdict, PullRequestReviewerCandidateList,
};
use crate::server_pull_request_provider::{
    ProviderChangeRequest, ProviderChangeRequestActivity, ProviderChangeRequestDetail,
    ProviderChangeRequestPage, ProviderChangeRequestStack, ProviderChangeRequestSummary,
    ProviderCheckLog, ProviderCheckReference, ProviderCheckRerun, ProviderDiffSlice,
    ProviderListCursor, PullRequestMergeCapabilities, PullRequestProviderError,
    PullRequestViewerPermissions, git_hub_actions_job_id, tail_log_lines,
};

type Provided<T> = Result<T, PullRequestProviderError>;

/// The input of `listChangeRequests`.
#[derive(Debug, Clone)]
pub struct ListChangeRequestsInput {
    pub repository: ProviderRepositoryRef,
    /// `"open"`, `"closed"`, `"merged"` or `"all"`.
    pub state: String,
    pub involvement: Option<PullRequestInvolvement>,
    pub viewer: String,
    pub limit: usize,
    pub query: Option<String>,
    pub cursor: Option<ProviderListCursor>,
    pub filters: Option<PullRequestListFilters>,
}

/// The input of `submitReview`.
#[derive(Debug, Clone)]
pub struct SubmitReviewInput {
    pub repository: ProviderRepositoryRef,
    pub number: i64,
    pub verdict: PullRequestReviewVerdict,
    pub body: String,
    pub comments: Vec<PullRequestReviewCommentDraft>,
    pub expected_head_sha: Option<String>,
}

/// Which file of a diff `getDiffFileContents` reads, and at which commit.
#[derive(Debug, Clone, Copy)]
pub struct DiffFileInput<'a> {
    pub commit: Option<&'a str>,
    /// `"new"` and `"deleted"` have one side only.
    pub change_type: &'a str,
    pub old_path: &'a str,
    pub new_path: &'a str,
}

fn on_host(input: &ProviderRepositoryRef) -> RepositoryOnHost {
    RepositoryOnHost {
        repository: input.repository.clone(),
        host: input.host.clone(),
    }
}

/// The `GitCafePull` fields of a detail.
fn pull_of(detail: &GitCafePullDetail) -> GitCafePull {
    GitCafePull {
        id: detail.id.clone(),
        number: detail.number,
        title: detail.title.clone(),
        state: detail.state.clone(),
        draft: detail.draft,
        source_branch: detail.source_branch.clone(),
        target_branch: detail.target_branch.clone(),
        head_oid: detail.head_oid.clone(),
        author: detail.author.clone(),
        created_at: detail.created_at.clone(),
        updated_at: detail.updated_at.clone(),
        version: detail.version,
        reviewers: detail.reviewers.clone(),
        labels: detail.labels.clone(),
    }
}

fn no_rows(truncated: bool) -> ProviderChangeRequestPage {
    ProviderChangeRequestPage {
        items: Vec::new(),
        truncated,
        cursor_advance: None,
        resume_after: None,
        continues: false,
    }
}

/// A change request without the line totals a pull never carries.
fn summary_of(request: ProviderChangeRequest) -> ProviderChangeRequestSummary {
    ProviderChangeRequestSummary {
        number: request.number,
        title: request.title,
        url: request.url,
        head_branch: request.head_branch,
        base_branch: request.base_branch,
        state: request.state,
        is_draft: Some(request.is_draft),
        closed_at: None,
        merged_at: None,
        updated_at: request.updated_at,
        author: request.author,
        additions: None,
        deletions: None,
        changed_files: None,
        review_decision: None,
        checks_state: None,
        mergeability: Some(request.mergeability),
        rebase_required: None,
        stack: None,
        head_sha: None,
        auto_merge_enabled: None,
        merge_queue: None,
        auto_merge_method: None,
    }
}

/// One listing's filters, as every page of it is asked for.
struct Listing<'a> {
    input: &'a ListChangeRequestsInput,
    base: String,
    params: Vec<(&'static str, String)>,
}

static ACTIONS_RUN: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"/actions/runs/(actwfrun_[A-Za-z0-9]+)").ok());

impl GitCafePullRequestProvider {
    async fn read_listing_page(
        &self,
        listing: &Listing<'_>,
        rows: usize,
        after: Option<&String>,
    ) -> Result<GitCafePulls, Failed> {
        let input = listing.input;
        let mut query = vec![("limit", rows.to_string()), ("sort", "newest".to_string())];
        if input.state != "all" {
            query.push(("state", input.state.clone()));
        }
        let text = js_trim(input.query.as_deref().unwrap_or_default());
        if !text.is_empty() {
            query.push(("q", text.to_string()));
        }
        query.extend(listing.params.iter().cloned());
        query.extend(after.map(|after| ("after", after.clone())));
        let path = format!("{}/pulls?{}", listing.base, search_params(&query));
        let host = &input.repository.host;
        let page: GitCafePulls = self.read("listChangeRequests", host, path).await?;
        self.learn_authors(host, &page.items);
        Ok(page)
    }

    pub async fn list_change_requests(
        &self,
        input: &ListChangeRequestsInput,
    ) -> Provided<ProviderChangeRequestPage> {
        let operation = "listChangeRequests";
        let repository = &input.repository;
        let host = &repository.host;
        let base = repository_path(operation, repository)?;
        let reviewing = input.involvement == Some(PullRequestInvolvement::Reviewing);
        let authored = input.involvement == Some(PullRequestInvolvement::Authored);
        let mut actor_id = None;
        if reviewing || authored {
            // The viewer is the token's principal, whose actor also matches the pull requests
            // GitHub sync authored for its linked profile. When it can't be read, the listing
            // comes back unnarrowed and the page's own involvement filter does the rest. A refused
            // token or a rate limit still fails, since the service acts on those for the whole
            // host.
            let principal = self
                .read::<Principal>(operation, host, "/auth/principal".to_string())
                .await;
            match principal {
                Ok(principal) => {
                    if principal.handle.to_lowercase() != input.viewer.to_lowercase() {
                        return Ok(no_rows(false));
                    }
                    actor_id = Some(principal.actor_id);
                }
                Err(failed) if failed.is_for_the_host() => return Err(failed.into()),
                Err(_) => {}
            }
        }
        let FilterParams {
            mut params,
            unresolved_author,
        } = self
            .list_filter_params(
                repository,
                input.filters.as_ref(),
                actor_id.is_some() && authored,
                &input.viewer,
                &base,
            )
            .await?;
        if let Some(actor_id) = &actor_id {
            let key = if reviewing { "reviewers" } else { "authors" };
            params.push((key, encode_ids(&[actor_id])));
        }
        let mut listing = Listing {
            input,
            base,
            params,
        };
        if let Some(author) = unresolved_author {
            // Rows are only ever handed out narrowed by actor, so a continuation always carries on
            // the same narrowed listing.
            let key = author_key(host, &author);
            let mut after: Option<String> = None;
            let mut found = None;
            for _ in 0..AUTHOR_DISCOVERY_PAGES {
                let page = self
                    .read_listing_page(&listing, PAGE_SIZE, after.as_ref())
                    .await?;
                after = page.next.filter(|_| !page.items.is_empty());
                found = self.known_author(&key);
                if found.is_some() || after.is_none() {
                    break;
                }
            }
            let Some(found) = found else {
                return Ok(no_rows(after.is_some()));
            };
            listing.params.push(("authors", encode_ids(&[&found])));
        }
        let limit = input.limit.max(1);
        let mut items: Vec<GitCafePull> = Vec::new();
        // GitCafe pages by an opaque token and orders by creation, so a continuation reads from the
        // top and keeps only the rows created after the last one delivered. A count of rows would
        // skip one for every row above it that closed in between.
        let resume = parse_position(
            input
                .cursor
                .as_ref()
                .and_then(|cursor| cursor.resume_after.as_deref()),
        );
        let is_new = |pull: &GitCafePull| {
            resume.is_none_or(|(resumed, number)| {
                date_millis(&pull.created_at).is_some_and(|created| {
                    created < resumed || (created == resumed && pull.number < number)
                })
            })
        };
        let mut next: Option<String> = None;
        loop {
            let rows = if resume.is_none() {
                PAGE_SIZE.min(limit - items.len())
            } else {
                PAGE_SIZE
            };
            let page = self
                .read_listing_page(&listing, rows, next.as_ref())
                .await?;
            next = page.next.filter(|_| !page.items.is_empty());
            items.extend(page.items.into_iter().filter(is_new));
            if next.is_none() || items.len() >= limit {
                break;
            }
        }
        let truncated = next.is_some() || items.len() > limit;
        items.truncate(limit);
        let target = on_host(repository);
        Ok(ProviderChangeRequestPage {
            resume_after: items
                .last()
                .map(|last| format!("{}~{}", last.created_at, last.number)),
            items: items
                .iter()
                .map(|pull| {
                    let mut item = to_change_request(pull, &target);
                    if reviewing && actor_id.is_some() {
                        item.review_request_logins.push(input.viewer.clone());
                        let mut seen = HashSet::new();
                        item.review_request_logins
                            .retain(|login| seen.insert(login.clone()));
                    }
                    item
                })
                .collect(),
            truncated,
            cursor_advance: None,
            continues: true,
        })
    }

    pub async fn get_change_request_preview(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Provided<ProviderChangeRequest> {
        let pull = self
            .read_pull("getChangeRequestPreview", input, number)
            .await?;
        let mut request = to_change_request(&pull_of(&pull), &on_host(input));
        if let Some(merged_at) = settled_merge(&pull) {
            request.state = "merged".to_string();
            request.merged_at = Some(merged_at.to_string());
        }
        Ok(request)
    }

    pub async fn get_change_request_summary(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Provided<ProviderChangeRequestSummary> {
        let pull = self
            .read_pull("getChangeRequestSummary", input, number)
            .await?;
        // A count that could not be read is absent rather than zero.
        let changes = self.changes_of(input, number, &pull).await;
        let totals = changes.and_then(|changes| changes.totals);
        let mut summary = ProviderChangeRequestSummary {
            changed_files: changes.map(|changes| changes.changed_files),
            additions: totals.map(|totals| totals.additions),
            deletions: totals.map(|totals| totals.deletions),
            closed_at: pull.closed_at.clone(),
            merged_at: pull.merged_at.clone(),
            ..summary_of(to_change_request(&pull_of(&pull), &on_host(input)))
        };
        if let Some(merged_at) = settled_merge(&pull) {
            summary.state = "merged".to_string();
            summary.merged_at = Some(merged_at.to_string());
        }
        Ok(summary)
    }

    /// The line stats, unless the pull has no head or they could not be read.
    async fn changes_of(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        pull: &GitCafePullDetail,
    ) -> Option<LineStats> {
        pull.head_oid.as_ref()?;
        self.read_line_stats(input, number, pull).await.ok()
    }

    pub async fn get_change_request(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Provided<ProviderChangeRequestDetail> {
        let operation = "getChangeRequest";
        let host = &input.host;
        let pull = self.read_pull(operation, input, number).await?;
        let path = pull_path(operation, input, number)?;
        let base = repository_path(operation, input)?;
        let read_checks = async {
            let Some(head_oid) = &pull.head_oid else {
                return Ok(None);
            };
            let path = format!("{base}/commits/{}/checks", encode_uri_component(head_oid));
            self.read_pages::<GitCafeChecks>(operation, host, &path)
                .await
                .map(Some)
        };
        let read_reviewers = async {
            let path = format!("{path}/reviewers");
            // Reviewers need `pr:review:read`, which a contents-only token lacks.
            match self.read_pages(operation, host, &path).await {
                Err(failed) if is_forbidden(&failed) => Ok(GitCafeActorEntries {
                    items: Vec::new(),
                    next: None,
                }),
                result => result,
            }
        };
        let labels_path = format!("{path}/labels");
        // A single pull request read carries neither its reviewers nor its labels.
        let (status, checks, changes, reviewers, labels) = tokio::try_join!(
            self.read::<Status>(operation, host, format!("{path}/status")),
            read_checks,
            async { Ok::<_, Failed>(self.changes_of(input, number, &pull).await) },
            read_reviewers,
            self.read_pages::<GitCafeLabels>(operation, host, &labels_path),
        )?;
        let listed = GitCafePull {
            reviewers: Some(
                reviewers
                    .items
                    .into_iter()
                    .map(|entry| ReviewerActor { actor: entry.actor })
                    .collect(),
            ),
            labels: Some(
                labels
                    .items
                    .into_iter()
                    .map(|label| Label {
                        name: label.name,
                        color: label.color,
                    })
                    .collect(),
            ),
            ..pull_of(&pull)
        };
        let check_list = checks.as_ref().map(to_checks).unwrap_or_default();
        // GitCafe's own counts include runs a re-run replaced, so the newest runs are the state. A
        // truncated listing may be missing a failure; the counts never call failing checks passing.
        let checks_state = if checks.is_some_and(|checks| checks.next.is_none()) {
            checks_state_of(&check_list)
        } else {
            let state = match &status.checks {
                counts if counts.total == 0 => None,
                counts if counts.failing > 0 => Some("failing"),
                counts if counts.pending > 0 => Some("pending"),
                _ => Some("passing"),
            };
            state.map(str::to_string)
        };
        let mut viewer_permissions = to_viewer_permissions(&pull);
        let merging = status
            .merge
            .reasons
            .iter()
            .flatten()
            .any(|reason| MERGE_IN_FLIGHT.contains(&reason.as_str()));
        if status.merge.permitted == Some(false) || merging {
            viewer_permissions
                .actions
                .retain(|action| action != "merge");
        }
        let request = to_change_request(&listed, &on_host(input));
        let settled = settled_merge(&pull).map(str::to_string);
        let totals = changes.and_then(|changes| changes.totals);
        let filled = |oid: Option<String>| oid.filter(|oid| !oid.is_empty());
        let provider_merge_oid = pull
            .provider_merge
            .as_ref()
            .and_then(|merge| merge.merge_commit_oid.clone());
        Ok(ProviderChangeRequestDetail {
            stack: None,
            number: request.number,
            title: request.title,
            url: request.url,
            author: request.author,
            head_branch: request.head_branch,
            head_repository_name_with_owner: pull
                .source_repo
                .as_ref()
                .map(|repo| format!("{}/{}", repo.owner, repo.name)),
            base_branch: request.base_branch,
            state: if settled.is_some() {
                "merged".to_string()
            } else {
                request.state
            },
            is_draft: request.is_draft,
            mergeability: match status.merge.conflicts.as_str() {
                "conflicting" => "conflicting",
                "none" => "mergeable",
                _ => "unknown",
            }
            .to_string(),
            rebase_required: None,
            additions: totals.map_or(0, |totals| totals.additions),
            deletions: totals.map_or(0, |totals| totals.deletions),
            created_at: request.created_at,
            updated_at: request.updated_at,
            review_request_logins: request.review_request_logins,
            labels: request.labels,
            review_decision: None,
            checks_state,
            visibility: None,
            maintainer_can_modify: None,
            head_sha: pull.head_oid.clone(),
            body: pull.description.clone().unwrap_or_default(),
            changed_files: changes.map_or(0, |changes| changes.changed_files),
            merged_at: settled.or_else(|| pull.merged_at.clone()),
            merge_commit_sha: filled(pull.merge_result_oid.clone())
                .or_else(|| filled(provider_merge_oid)),
            merged_by: None,
            closed_at: pull.closed_at.clone(),
            reviewers: to_reviewers(&listed, host),
            checks: check_list,
            merge_capabilities: PullRequestMergeCapabilities {
                merge: merge_strategy_open(&status, "merge"),
                squash: merge_strategy_open(&status, "squash"),
                rebase: merge_strategy_open(&status, "rebase"),
                fast_forward: None,
                merge_trains_enabled: None,
            },
            viewer_permissions,
            base_comparison: Some(
                match status.merge.fast_forward {
                    None => "unknown",
                    Some(true) => "up-to-date",
                    Some(false) => "behind",
                }
                .to_string(),
            ),
            behind_by: None,
            auto_merge_enabled: Some(merging),
            merge_queue: None,
            auto_merge_method: None,
            unresolved_threads_block_merge: None,
            workflow_approvals_required: None,
            merge_queue_removal: None,
        })
    }

    pub async fn get_change_request_stack(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Provided<Option<ProviderChangeRequestStack>> {
        let stack = self
            .read_stack("getChangeRequestStack", input, number)
            .await?;
        Ok(stack.map(|stack| to_stack(&stack, &on_host(input))))
    }

    pub async fn get_change_request_activity(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Provided<ProviderChangeRequestActivity> {
        let operation = "getChangeRequestActivity";
        let host = &input.host;
        let pull = self.read_pull(operation, input, number).await?;
        let path = pull_path(operation, input, number)?;
        let no_commits = || GitCafeCommits {
            items: Vec::new(),
            truncated: false,
            next: None,
            head_oid: String::new(),
        };
        let read_commits = async {
            if pull.head_oid.is_none() {
                return Ok(no_commits());
            }
            let path = format!("{path}/commits");
            // A closed pull request whose branch is gone keeps its head, but git.cafe answers 404
            // for commits it no longer has; the conversation still stands without them.
            match self.read_pages(operation, host, &path).await {
                Err(failed) if failed.error.reason == "not-found" => Ok(no_commits()),
                result => result,
            }
        };
        let reviews_path = format!("{path}/reviews");
        let reactions_path = format!("{path}/reactions/");
        let (comments, reviews, mut commits, reactions) = tokio::try_join!(
            self.read_comments(operation, input, number),
            self.read_pages::<GitCafeReviews>(operation, host, &reviews_path),
            read_commits,
            async {
                let reactions = self
                    .read_pages::<GitCafeReactions>(operation, host, &reactions_path)
                    .await;
                Ok::<_, Failed>(reactions.ok())
            },
        )?;
        commits.truncated = commits.next.is_some();
        commits.head_oid = pull.head_oid.clone().unwrap_or_default();
        Ok(to_activity(
            &comments,
            &reviews,
            &commits,
            reactions.as_ref(),
            pull.head_oid.as_deref(),
            host,
        ))
    }

    pub async fn get_viewer_permissions(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Provided<PullRequestViewerPermissions> {
        let pull = self
            .read_pull("getViewerPermissions", input, number)
            .await?;
        Ok(to_viewer_permissions(&pull))
    }

    pub async fn get_diff(
        &self,
        repository: &ProviderRepositoryRef,
        number: i64,
        cursor: Option<&str>,
        commit: Option<&str>,
    ) -> Provided<ProviderDiffSlice> {
        let input = DiffInput {
            repository,
            number,
            cursor,
            commit,
        };
        let page = self
            .read_diff_page("getDiff", input, DIFF_FILES_BATCH)
            .await?;
        let paths = detailable_paths(&page.items);
        let details = self
            .read_diff_files(repository, number, &page.revision, &paths)
            .await?;
        Ok(ProviderDiffSlice {
            next_cursor: page.next_cursor,
            ..to_diff(&GitCafeDiff {
                items: with_details(page.items, details),
                truncated: None,
            })
        })
    }

    pub async fn get_diff_file_paths(
        &self,
        repository: &ProviderRepositoryRef,
        number: i64,
        cursor: Option<&str>,
        commit: Option<&str>,
    ) -> Provided<ProviderDiffFilePaths> {
        let input = DiffInput {
            repository,
            number,
            cursor,
            commit,
        };
        let page = self
            .read_diff_page("getDiffFilePaths", input, CHANGES_PAGE_LIMIT)
            .await?;
        Ok(ProviderDiffFilePaths {
            files: page
                .items
                .into_iter()
                .map(|file| ProviderDiffFilePath {
                    old_path: file.old_path.unwrap_or_else(|| file.path.clone()),
                    new_path: file.path,
                })
                .collect(),
            next_cursor: page.next_cursor,
        })
    }

    pub async fn get_diff_file_contents(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        file: DiffFileInput<'_>,
    ) -> Provided<ProviderDiffFileContents> {
        let operation = "getDiffFileContents";
        let refuse =
            |detail: &str| PullRequestProviderError::from(failure(operation, detail, None));
        if file.commit.is_some() {
            return Err(refuse(
                "GitCafe commit diff contents are not supported yet.",
            ));
        }
        let pull = self.read_pull(operation, input, number).await?;
        let Some(head_oid) = pull.head_oid.filter(|oid| is_commit_oid(oid)) else {
            return Err(refuse(
                "GitCafe has not reported an immutable pull request head.",
            ));
        };
        let path = pull_path(operation, input, number)?;
        let query = search_params(&[
            ("expectedVersion", pull.version.to_string()),
            ("limit", "1".to_string()),
        ]);
        // observedBaseOid is the target tip, not necessarily the diff's merge base.
        let snapshot: SourceSnapshot = self
            .read(operation, &input.host, format!("{path}/changes?{query}"))
            .await?;
        if snapshot.version != pull.version || snapshot.head_oid != head_oid {
            return Err(refuse(
                "GitCafe changed the pull request revision. Refresh the diff.",
            ));
        }
        let source = ProviderRepositoryRef {
            repository: pull.source_repo.map_or_else(
                || input.repository.clone(),
                |repo| format!("{}/{}", repo.owner, repo.name),
            ),
            ..input.clone()
        };
        let old_side = async {
            if file.change_type == "new" {
                return Ok(String::new());
            }
            self.read_diff_source(input, &snapshot.comparison_base_oid, file.old_path)
                .await
        };
        let new_side = async {
            if file.change_type == "deleted" {
                return Ok(String::new());
            }
            self.read_diff_source(&source, &snapshot.head_oid, file.new_path)
                .await
        };
        let (old_contents, new_contents) = tokio::try_join!(old_side, new_side)?;
        Ok(ProviderDiffFileContents {
            old_contents,
            new_contents,
        })
    }

    async fn read_check_log(
        &self,
        host: &str,
        base: &str,
        check: &ProviderCheckReference,
        tail_lines: usize,
    ) -> Result<ProviderCheckLog, Failed> {
        let no_log = |detail: String| ProviderCheckLog {
            name: check.name.clone(),
            url: check.url.clone(),
            log: None,
            truncated: false,
            detail: Some(detail),
        };
        // GitCafe reads the log of a check its GitHub mirror ran.
        let Some(check_id) = git_hub_actions_job_id(check.url.as_deref()) else {
            return Ok(no_log(
                "GitCafe holds no log for this check. Open its url.".to_string(),
            ));
        };
        let path =
            format!("{base}/ci/github/checks/{check_id}/log?tailBytes={CHECK_LOG_TAIL_BYTES}");
        match self.read::<CheckLog>("getCheckLogs", host, path).await {
            Ok(log) => {
                let (tail, truncated) = tail_log_lines(&log.content, tail_lines);
                Ok(ProviderCheckLog {
                    name: check.name.clone(),
                    url: check.url.clone(),
                    log: Some(tail),
                    truncated: truncated || log.truncated,
                    detail: None,
                })
            }
            // Sign-in and rate-limit failures fail the call; the rest are this check's.
            Err(failed) if is_check_failure(&failed) => Ok(no_log(failed.error.detail)),
            Err(failed) => Err(failed),
        }
    }

    pub async fn get_check_logs(
        &self,
        input: &ProviderRepositoryRef,
        checks: &[ProviderCheckReference],
        tail_lines: usize,
    ) -> Provided<Vec<ProviderCheckLog>> {
        let base = repository_path("getCheckLogs", input)?;
        let reads: Vec<_> = checks
            .iter()
            .map(|check| self.read_check_log(&input.host, &base, check, tail_lines))
            .collect();
        let logs = stream::iter(reads)
            .buffered(4)
            .try_collect::<Vec<_>>()
            .await?;
        Ok(logs)
    }

    /// What went wrong re-running one GitCafe Actions run, or `None`.
    async fn rerun(&self, host: &str, base: &str, run_id: &str) -> Result<Option<String>, Failed> {
        let path = format!("{base}/actions/runs/{run_id}/rerun");
        match self
            .send("rerunChecks", host, Method::POST, path, None)
            .await
        {
            Ok(_) => Ok(None),
            Err(failed) if is_check_failure(&failed) => Ok(Some(failed.error.detail)),
            Err(failed) => Err(failed),
        }
    }

    pub async fn rerun_checks(
        &self,
        input: &ProviderRepositoryRef,
        checks: &[ProviderCheckReference],
    ) -> Provided<Vec<ProviderCheckRerun>> {
        let base = repository_path("rerunChecks", input)?;
        let run_id_of = |check: &ProviderCheckReference| -> Option<String> {
            let captures = ACTIONS_RUN.as_ref()?.captures(check.url.as_deref()?)?;
            Some(captures.get(1)?.as_str().to_string())
        };
        let mut run_ids: Vec<String> = Vec::new();
        for run_id in checks.iter().filter_map(run_id_of) {
            if !run_ids.contains(&run_id) {
                run_ids.push(run_id);
            }
        }
        let reruns: Vec<_> = run_ids
            .iter()
            .map(|run_id| self.rerun(&input.host, &base, run_id))
            .collect();
        let details: Vec<Option<String>> = stream::iter(reruns).buffered(2).try_collect().await?;
        let outcomes: HashMap<&String, Option<String>> = run_ids.iter().zip(details).collect();
        Ok(checks
            .iter()
            .map(|check| {
                let detail = match run_id_of(check) {
                    Some(run_id) => outcomes.get(&run_id).cloned().flatten(),
                    None if git_hub_actions_job_id(check.url.as_deref()).is_none() => {
                        Some("GitCafe cannot re-run this check.".to_string())
                    }
                    None => Some(
                        "This check ran on the GitHub mirror, so GitCafe cannot re-run it. Re-run it on GitHub.".to_string(),
                    ),
                };
                ProviderCheckRerun {
                    name: check.name.clone(),
                    rerun: detail.is_none(),
                    detail,
                }
            })
            .collect())
    }

    pub async fn run_action(
        &self,
        input: &RunActionInput,
    ) -> Provided<Option<ProviderChangeRequestSummary>> {
        if let Some(stack_number) = input.stack_number {
            self.run_stack_action(input, stack_number).await?;
            return Ok(None);
        }
        let repository = &input.repository;
        let action = wire_name(input.action);
        match input.action {
            PullRequestAction::Merge => {
                self.merge(input).await?;
                Ok(None)
            }
            PullRequestAction::Ready
            | PullRequestAction::Draft
            | PullRequestAction::Close
            | PullRequestAction::Reopen => {
                let pull = self.read_pull(&action, repository, input.number).await?;
                let path = pull_path(&action, repository, input.number)?;
                let reply = self
                    .send(
                        &action,
                        &repository.host,
                        Method::POST,
                        format!("{path}/{action}"),
                        Some(json!({ "expectedVersion": pull.version })),
                    )
                    .await?;
                // The reply carries no line totals or conflict state, so they stay absent.
                Ok(
                    decode_action_reply(&reply).map(|left| ProviderChangeRequestSummary {
                        mergeability: None,
                        head_sha: left.pull.head_oid.clone(),
                        closed_at: left.closed_at,
                        merged_at: left.merged_at,
                        ..summary_of(to_change_request(&left.pull, &on_host(repository)))
                    }),
                )
            }
            _ => Err(failure(
                &action,
                format!("GitCafe cannot {action} from Ortres."),
                None,
            )
            .into()),
        }
    }

    pub async fn update_change_request(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        title: Option<&str>,
        body: Option<&str>,
    ) -> Provided<()> {
        let operation = "updateChangeRequest";
        let pull = self.read_pull(operation, input, number).await?;
        let path = pull_path(operation, input, number)?;
        let mut fields = json!({ "expectedVersion": pull.version });
        if let Some(title) = title {
            fields["title"] = json!(title);
        }
        if let Some(body) = body {
            fields["description"] = json!(body);
        }
        self.write::<Versioned>(operation, &input.host, Method::PATCH, path, Some(fields))
            .await?;
        Ok(())
    }

    pub async fn comment(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        body: &str,
    ) -> Provided<()> {
        let path = format!("{}/comments/", pull_path("comment", input, number)?);
        let body = json!({ "body": body });
        self.write::<Written>("comment", &input.host, Method::POST, path, Some(body))
            .await?;
        Ok(())
    }

    pub async fn update_comment(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        comment_id: &str,
        body: &str,
    ) -> Provided<()> {
        let operation = "updateComment";
        if !is_id(comment_id) {
            return Err(failure(operation, "GitCafe comment ids are opaque slugs.", None).into());
        }
        let path = format!(
            "{}/comments/{comment_id}",
            pull_path(operation, input, number)?
        );
        let detail: CommentDetail = self
            .read(operation, &input.host, format!("{path}/detail"))
            .await?;
        let body = json!({ "body": body, "expectedVersion": detail.version });
        self.write::<Written>(operation, &input.host, Method::PATCH, path, Some(body))
            .await?;
        Ok(())
    }

    pub async fn submit_review(&self, input: &SubmitReviewInput) -> Provided<()> {
        let operation = "submitReview";
        let (repository, number) = (&input.repository, input.number);
        if !input.comments.is_empty() {
            return Err(failure(
                operation,
                "GitCafe line comments are not supported yet.",
                None,
            )
            .into());
        }
        let pull = self.read_pull(operation, repository, number).await?;
        let Some(head_oid) = pull.head_oid else {
            return Err(failure(
                operation,
                "GitCafe has not reported the pull request's head.",
                None,
            )
            .into());
        };
        let path = pull_path(operation, repository, number)?;
        let mut body = json!({
            "verdict": match input.verdict {
                PullRequestReviewVerdict::RequestChanges => "request_changes",
                PullRequestReviewVerdict::Approve => "approve",
                PullRequestReviewVerdict::Comment => "comment",
            },
            "commitOid": input.expected_head_sha.as_ref().unwrap_or(&head_oid),
            "expectedVersion": pull.version,
            "requestId": uuid::Uuid::new_v4().to_string(),
        });
        if !input.body.is_empty() {
            body["body"] = json!(input.body);
        }
        self.write::<Written>(
            operation,
            &repository.host,
            Method::POST,
            format!("{path}/reviews"),
            Some(body),
        )
        .await?;
        Ok(())
    }

    pub async fn list_reviewer_candidates(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Provided<PullRequestReviewerCandidateList> {
        let operation = "listReviewerCandidates";
        let path = pull_path(operation, input, number)?;
        let candidates_path = format!("{path}/reviewer-candidates");
        let reviewers_path = format!("{path}/reviewers");
        let (pull, candidates, reviewers) = tokio::try_join!(
            self.read_pull(operation, input, number),
            async {
                self.read_pages::<GitCafeActorEntries>(operation, &input.host, &candidates_path)
                    .await
                    .map_err(explain_reviewer_scopes(operation))
            },
            async {
                self.read_pages::<Listed>(operation, &input.host, &reviewers_path)
                    .await
                    .map_err(explain_reviewer_scopes(operation))
            },
        )?;
        let requested: HashSet<String> = reviewers
            .items
            .into_iter()
            .map(|reviewer| reviewer.id)
            .collect();
        Ok(PullRequestReviewerCandidateList {
            candidates: to_reviewer_candidates(
                &candidates,
                &requested,
                super::actor_id_of(&pull.author),
                &input.host,
            ),
            truncated: candidates.next.is_some(),
        })
    }

    /// `reviewers` holds the ids.
    pub async fn set_reviewer_request(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        reviewers: &[String],
        requested: bool,
    ) -> Provided<()> {
        let operation = "setReviewerRequest";
        self.toggle_listed(
            operation,
            (input, number),
            ToggledList::Reviewers,
            reviewers,
            requested,
        )
        .await
        .map_err(explain_reviewer_scopes(operation))?;
        Ok(())
    }
}
