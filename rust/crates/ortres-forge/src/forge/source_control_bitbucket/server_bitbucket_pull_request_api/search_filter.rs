#![allow(clippy::type_complexity)]

//! Port of `packages/source-control-bitbucket/src/server/BitbucketPullRequestApi.ts` lines
//! 313–879: the query builders and `make`. The span annotations are not ported.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use ortres_provider::provider_failure::encode_uri_component;
use ortres_shared::date_parse::date_parse;
use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};
use tokio::sync::OnceCell;
use tokio::time::Instant;

use super::*;
use crate::forge::source_control_bitbucket::server_bitbucket_api::raw_bitbucket_branching_model_schema::{
    BitbucketApiMethod, BitbucketApiRequestInput, BitbucketApiRequestOutput,
};
use crate::forge::source_control_bitbucket::server_bitbucket_api::origin_of::BitbucketApi;
use crate::forge::source_control_bitbucket::server_bitbucket_pull_request_json::decode_page_json;
use crate::forge::source_control_bitbucket::server_bitbucket_pull_request_json::decode_pipeline_json::{
    BitbucketPipeline, BitbucketPipelineStep, decode_pipeline_json, decode_pipeline_steps_json,
};
use crate::forge::source_control_bitbucket::server_bitbucket_pull_request_json::decode_pull_request_json::{
    BitbucketRawComment, build_review_threads, decode_comments_json, decode_commits_json,
    decode_conflicts_json, decode_diffstat_json, decode_pull_request_json,
    decode_repository_permission_json, decode_statuses_json, decode_viewer_json,
    decode_workspace_members_json,
};
use crate::server_diff_file_revisions::parse_diff_file_revisions;
use crate::server_pull_request_checks::sort_checks;
use crate::server_pull_request_provider::provider_diff_file_contents::PullRequestReviewPosition;
use crate::server_pull_request_utils::is_commit_sha;

type Api<T> = Result<T, BitbucketPullRequestApiError>;

fn search_filter(query: &str) -> String {
    let literal = filter_literal(query);
    format!("(title ~ \"{literal}\" OR description ~ \"{literal}\")")
}

fn author_filter(login: &str) -> String {
    let literal = filter_literal(login);
    format!("(author.nickname = \"{literal}\" OR author.display_name = \"{literal}\")")
}

/// The backslash is escaped first, or escaping the quote would only produce a literal backslash
/// followed by a live quote.
fn filter_literal(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Bitbucket keeps microseconds; include the cursor's whole millisecond before excluding seen
/// IDs.
fn updated_before_filter(updated_before: &str) -> String {
    let next = date_parse(updated_before)
        .and_then(|millis| jiff::Timestamp::from_millisecond(millis.checked_add(1)?).ok());
    match next {
        Some(at) => format!("updated_on < {}", at.strftime("%Y-%m-%dT%H:%M:%S%.3fZ")),
        None => format!("updated_on <= {updated_before}"),
    }
}

fn merge_strategy(method: Option<PullRequestMergeMethod>) -> &'static str {
    match method {
        Some(PullRequestMergeMethod::Squash) => "squash",
        Some(PullRequestMergeMethod::Rebase) => "rebase_fast_forward",
        _ => "merge_commit",
    }
}

fn bitbucket_review_position(position: &PullRequestReviewPosition) -> (&'static str, Option<i64>) {
    match position.kind.as_str() {
        "added" => ("to", position.new_line),
        "deleted" => ("from", position.old_line),
        _ if position.side.as_deref() == Some("left") => ("from", position.old_line),
        _ => ("to", position.new_line),
    }
}

/// `Number(commentId)` as `JSON.stringify` writes it: whatever is not a number becomes `null`.
fn comment_number(comment_id: &str) -> Value {
    let text = js_trim(comment_id);
    if text.is_empty() {
        return json!(0);
    }
    text.parse::<i64>().map_or(Value::Null, Value::from)
}

fn unreadable(operation: &str, cause: String) -> BitbucketPullRequestApiError {
    BitbucketPullRequestApiError::BitbucketPullRequestReadError {
        operation: operation.to_owned(),
        cause: Value::String(cause),
    }
}

#[derive(Clone)]
struct RevisionPatch {
    revisions: Vec<(String, String)>,
    truncated: bool,
}

type Looked = Api<RevisionPatch>;
/// The outcome and when it was read.
type Entry = Arc<OnceCell<(Looked, Instant)>>;

/// `make`.
pub struct LiveBitbucketPullRequestApi {
    bitbucket: Arc<BitbucketApi>,
    /// Revisions, not large patch bodies that need reparsing. Least recently used first.
    revision_patches: Mutex<Vec<(String, Entry)>>,
}

impl LiveBitbucketPullRequestApi {
    pub fn make(bitbucket: Arc<BitbucketApi>) -> Self {
        Self {
            bitbucket,
            revision_patches: Mutex::default(),
        }
    }

    async fn send(
        &self,
        context: &BitbucketRequestContext,
        method: BitbucketApiMethod,
        url: String,
        body: Option<Value>,
        max_bytes: Option<usize>,
    ) -> Api<BitbucketApiRequestOutput> {
        let input = BitbucketApiRequestInput {
            method,
            url,
            body: body.map(|body| body.to_string()),
            max_bytes,
        };
        Ok(self.bitbucket.request(context, input).await?)
    }

    async fn write(
        &self,
        context: &BitbucketRequestContext,
        method: BitbucketApiMethod,
        url: String,
        body: Option<Value>,
    ) -> Api<()> {
        self.send(context, method, url, body, None).await.map(drop)
    }

    async fn read_page<A>(
        &self,
        context: &BitbucketRequestContext,
        operation: &str,
        url: String,
        decode: impl FnOnce(&str) -> Result<A, String>,
    ) -> Api<A> {
        let response = self
            .send(context, BitbucketApiMethod::Get, url, None, None)
            .await?;
        decode(&response.body).map_err(|cause| unreadable(operation, cause))
    }

    async fn item_pages<A>(
        &self,
        context: &BitbucketRequestContext,
        operation: &str,
        url: String,
        decode: fn(&str) -> Result<(Vec<A>, Option<String>), String>,
        // Each commit page is oldest-first.
        prepend: bool,
    ) -> Api<Vec<A>> {
        let mut items = Vec::new();
        let mut url = Some(url);
        while let Some(next_url) = url {
            let (mut page, next) = self.read_page(context, operation, next_url, decode).await?;
            if prepend {
                page.append(&mut items);
                items = page;
            } else {
                items.append(&mut page);
            }
            url = next;
        }
        Ok(items)
    }

    async fn pull_request_diff(
        &self,
        context: &BitbucketRequestContext,
        input: GetPullRequestDiffInput,
    ) -> Api<BitbucketPullRequestDiff> {
        if input
            .commit
            .as_deref()
            .is_some_and(|sha| !is_commit_sha(sha))
        {
            return Err(BitbucketPullRequestApiError::BitbucketDiffCommitError);
        }
        let path = repository_path_of(&repository_segments(&input.repository)?);
        let url = match &input.commit {
            None => format!("{path}/pullrequests/{}/diff", input.number),
            Some(commit) => format!("{path}/diff/{commit}"),
        };
        let response = self
            .send(
                context,
                BitbucketApiMethod::Get,
                url,
                None,
                Some(DIFF_MAX_BYTES),
            )
            .await?;
        Ok(BitbucketPullRequestDiff {
            patch: response.body,
            truncated: response.truncated,
        })
    }

    fn revision_entry(&self, key: &str) -> Entry {
        let mut cache = (self.revision_patches.lock()).unwrap_or_else(PoisonError::into_inner);
        let found = (cache.iter().position(|(name, _)| name == key))
            .map(|index| cache.remove(index).1)
            // A read is kept for the TTL and a failure not at all; one in flight is joined.
            .filter(|entry| {
                entry
                    .get()
                    .is_none_or(|(looked, at)| looked.is_ok() && at.elapsed() < REVISION_PATCH_TTL)
            });
        let entry = found.unwrap_or_default();
        cache.push((key.to_owned(), Arc::clone(&entry)));
        if cache.len() > REVISION_PATCH_CAPACITY {
            cache.remove(0);
        }
        entry
    }

    async fn revision_patch(
        &self,
        context: &BitbucketRequestContext,
        repository: &str,
        number: i64,
    ) -> Looked {
        let entry = self.revision_entry(&encode_revision_key(repository, number));
        let (looked, _) = entry
            .get_or_init(|| async {
                let input = GetPullRequestDiffInput {
                    repository: repository.to_owned(),
                    number,
                    commit: None,
                };
                let looked = self.pull_request_diff(context, input).await;
                let looked = looked.map(|diff| RevisionPatch {
                    revisions: parse_diff_file_revisions(&diff.patch),
                    truncated: diff.truncated,
                });
                (looked, Instant::now())
            })
            .await;
        looked.clone()
    }
}

fn pull_request_path(repository: &str, number: i64) -> Api<String> {
    let path = repository_path_of(&repository_segments(repository)?);
    Ok(format!("{path}/pullrequests/{number}"))
}

impl BitbucketPullRequestApi for LiveBitbucketPullRequestApi {
    fn get_viewer<'a>(&'a self, context: &'a BitbucketRequestContext) -> Answer<'a, String> {
        Box::pin(async move {
            let url = "/user".to_owned();
            self.read_page(context, "getViewer", url, decode_viewer_json)
                .await?
                .ok_or(BitbucketPullRequestApiError::BitbucketViewerUnavailableError)
        })
    }

    fn list_pull_requests<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: ListPullRequestsInput,
    ) -> Answer<'a, BitbucketPullRequestBatch> {
        Box::pin(async move {
            let path = repository_path_of(&repository_segments(&input.repository)?);
            let search = input.query.as_deref().map_or("", js_trim);
            // Exclude already-sent IDs in the boundary millisecond before applying the page limit.
            let mut predicates = Vec::new();
            if !search.is_empty() {
                predicates.push(search_filter(search));
            }
            predicates.extend(input.author.as_deref().map(author_filter));
            predicates.extend(input.draft.map(|draft| format!("draft = {draft}")));
            if let Some(cursor) = &input.cursor {
                predicates.push(updated_before_filter(&cursor.updated_before));
                let seen = cursor.seen_at.iter().flatten();
                predicates.extend(seen.map(|number| format!("id != {number}")));
            }
            let states: Vec<String> = (state_params(&input.state).iter())
                .map(|state| format!("state={state}"))
                .collect();
            let query = if predicates.is_empty() {
                String::new()
            } else {
                format!("&q={}", encode_uri_component(&predicates.join(" AND ")))
            };
            // Listings omit reviewers needed by `viewerReviewRequested`.
            let mut url = format!(
                "{path}/pullrequests?{}&pagelen={MAX_PAGE_SIZE}&sort=-updated_on&fields=%2Bvalues.reviewers{query}",
                states.join("&")
            );
            let mut items = Vec::new();
            let mut page = 1;
            loop {
                let (mut found, next) = self
                    .read_page(context, "listPullRequests", url, decode_page_json)
                    .await?;
                items.append(&mut found);
                match next {
                    Some(next) if items.len() < input.limit && page < MAX_LIST_PAGES => {
                        url = next;
                        page += 1;
                    }
                    next => {
                        let truncated = next.is_some() || items.len() > input.limit;
                        items.truncate(input.limit);
                        return Ok(BitbucketPullRequestBatch { items, truncated });
                    }
                }
            }
        })
    }

    fn get_pull_request<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: PullRequestInput,
    ) -> Answer<'a, BitbucketPullRequest> {
        Box::pin(async move {
            // Settlement needs `closed_on`, omitted by default.
            let url = format!(
                "{}?fields=%2Bclosed_on",
                pull_request_path(&input.repository, input.number)?
            );
            self.read_page(context, "getPullRequest", url, decode_pull_request_json)
                .await
        })
    }

    /// Permission endpoints may return 403/404/410 (CHANGE-2770); let writes enforce access.
    fn get_repository_permission<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: RepositoryInput,
    ) -> Answer<'a, bool> {
        Box::pin(async move {
            let segments = repository_segments(&input.repository)?;
            let full_name = format!("{}/{}", segments.workspace, segments.slug);
            let filter = format!("repository.full_name=\"{}\"", filter_literal(&full_name));
            let url = format!(
                "/user/workspaces/{}/permissions/repositories?q={}",
                encode_uri_component(&segments.workspace),
                encode_uri_component(&filter)
            );
            let operation = "getRepositoryPermission";
            match self
                .read_page(context, operation, url, decode_repository_permission_json)
                .await
            {
                Err(error) if is_repository_permission_unavailable_error(&error) => Ok(true),
                answer => answer,
            }
        })
    }

    fn get_pull_request_diff<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: GetPullRequestDiffInput,
    ) -> Answer<'a, BitbucketPullRequestDiff> {
        Box::pin(self.pull_request_diff(context, input))
    }

    fn get_diff_stat<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: PullRequestInput,
    ) -> Answer<'a, BitbucketDiffStat> {
        Box::pin(async move {
            let mut url = Some(format!(
                "{}/diffstat?pagelen={MAX_PAGE_SIZE}",
                pull_request_path(&input.repository, input.number)?
            ));
            let mut totals = BitbucketDiffStat {
                additions: 0,
                deletions: 0,
                changed_files: 0,
            };
            while let Some(next) = url {
                let page = self
                    .read_page(context, "getDiffStat", next, decode_diffstat_json)
                    .await?;
                totals.additions += page.additions;
                totals.deletions += page.deletions;
                totals.changed_files += page.changed_files;
                url = page.next;
            }
            Ok(totals)
        })
    }

    fn get_file_revisions<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: GetFileRevisionsInput,
    ) -> Answer<'a, BitbucketFileRevisions> {
        Box::pin(async move {
            if input.paths.is_empty() {
                return Ok(BitbucketFileRevisions {
                    revisions: HashMap::new(),
                    complete: false,
                });
            }
            let diff = self
                .revision_patch(context, &input.repository, input.number)
                .await?;
            let mut revisions: HashMap<String, String> = diff.revisions.into_iter().collect();
            // A truncated patch cannot identify absent paths as deleted.
            if !diff.truncated {
                for path in input.paths {
                    revisions.entry(path).or_default();
                }
            }
            Ok(BitbucketFileRevisions {
                revisions,
                complete: !diff.truncated,
            })
        })
    }

    fn get_mergeability<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: PullRequestInput,
    ) -> Answer<'a, String> {
        Box::pin(async move {
            let url = format!(
                "{}/conflicts",
                pull_request_path(&input.repository, input.number)?
            );
            self.read_page(context, "getMergeability", url, decode_conflicts_json)
                .await
        })
    }

    /// Replies and parents can span pages; threads are assembled after pagination.
    fn list_comments<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: PullRequestInput,
    ) -> Answer<'a, BitbucketCommentList> {
        Box::pin(async move {
            let mut url = format!(
                "{}/comments?pagelen={CONVERSATION_PAGE_SIZE}",
                pull_request_path(&input.repository, input.number)?
            );
            let mut comments = Vec::new();
            let mut entries: Vec<BitbucketRawComment> = Vec::new();
            let mut page = 1;
            loop {
                let found = self
                    .read_page(context, "listComments", url, decode_comments_json)
                    .await?;
                comments.extend(found.comments);
                entries.extend(found.entries);
                match found.next {
                    Some(next) if page < CONVERSATION_PAGES => {
                        url = next;
                        page += 1;
                    }
                    next => {
                        return Ok(BitbucketCommentList {
                            comments,
                            threads: build_review_threads(&entries),
                            truncated: next.is_some(),
                        });
                    }
                }
            }
        })
    }

    fn list_commits<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: PullRequestInput,
    ) -> Answer<'a, Vec<PullRequestCommit>> {
        Box::pin(async move {
            let url = format!(
                "{}/commits?pagelen={CONVERSATION_PAGE_SIZE}",
                pull_request_path(&input.repository, input.number)?
            );
            self.item_pages(context, "listCommits", url, decode_commits_json, true)
                .await
        })
    }

    fn list_checks<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: PullRequestInput,
    ) -> Answer<'a, Vec<PullRequestCheck>> {
        Box::pin(async move {
            let url = format!(
                "{}/statuses?pagelen={CONVERSATION_PAGE_SIZE}",
                pull_request_path(&input.repository, input.number)?
            );
            self.item_pages(context, "listChecks", url, decode_statuses_json, false)
                .await
                .map(sort_checks)
        })
    }

    fn get_pipeline<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: PipelineInput,
    ) -> Answer<'a, BitbucketPipeline> {
        Box::pin(async move {
            let path = repository_path_of(&repository_segments(&input.repository)?);
            let url = format!("{path}/pipelines/{}", input.build_number);
            self.read_page(context, "getPipeline", url, decode_pipeline_json)
                .await
        })
    }

    fn list_pipeline_steps<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: PipelineUuidInput,
    ) -> Answer<'a, Vec<BitbucketPipelineStep>> {
        Box::pin(async move {
            let path = repository_path_of(&repository_segments(&input.repository)?);
            let url = format!(
                "{path}/pipelines/{}/steps?pagelen={PIPELINE_STEPS_PAGE_SIZE}",
                encode_uri_component(&input.pipeline_uuid)
            );
            self.item_pages(
                context,
                "listPipelineSteps",
                url,
                decode_pipeline_steps_json,
                false,
            )
            .await
        })
    }

    fn read_pipeline_step_log<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: PipelineStepLogInput,
    ) -> Answer<'a, BitbucketStepLog> {
        Box::pin(async move {
            let path = repository_path_of(&repository_segments(&input.repository)?);
            let url = format!(
                "{path}/pipelines/{}/steps/{}/log",
                encode_uri_component(&input.pipeline_uuid),
                encode_uri_component(&input.step_uuid)
            );
            let response = self
                .send(
                    context,
                    BitbucketApiMethod::Get,
                    url,
                    None,
                    Some(CHECK_LOG_MAX_BYTES),
                )
                .await?;
            Ok(BitbucketStepLog {
                body: response.body,
                truncated: response.truncated,
            })
        })
    }

    fn rerun_pipeline<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: PipelineRerunInput,
    ) -> Answer<'a, ()> {
        Box::pin(async move {
            let path = repository_path_of(&repository_segments(&input.repository)?);
            let url = format!("{path}/pipelines/");
            self.send(
                context,
                BitbucketApiMethod::Post,
                url,
                Some(input.body),
                None,
            )
            .await
            .map(drop)
        })
    }

    fn list_reviewer_candidates<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: PullRequestInput,
    ) -> Answer<'a, PullRequestReviewerCandidateList> {
        Box::pin(async move {
            let url = pull_request_path(&input.repository, input.number)?;
            let workspace = repository_segments(&input.repository)?.workspace;
            let members = format!(
                "/workspaces/{}/members?pagelen={MAX_PAGE_SIZE}",
                encode_uri_component(&workspace)
            );
            let (pull_request, (members, next)) = futures::future::try_join(
                self.read_page(context, "getPullRequest", url, decode_pull_request_json),
                self.read_page(
                    context,
                    "listReviewerCandidates",
                    members,
                    decode_workspace_members_json,
                ),
            )
            .await?;
            let author = pull_request.author.map(|author| author.login);
            // Bitbucket forbids requesting a review from the PR author.
            let candidates = members
                .into_iter()
                .filter(|candidate| Some(&candidate.login) != author.as_ref())
                .map(|mut candidate| {
                    candidate.is_requested = pull_request.reviewer_ids.contains(&candidate.id);
                    candidate
                })
                .collect();
            Ok(PullRequestReviewerCandidateList {
                candidates,
                truncated: next.is_some(),
            })
        })
    }

    fn set_reviewer_request<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: SetReviewerRequestInput,
    ) -> Answer<'a, ()> {
        Box::pin(async move {
            let url = pull_request_path(&input.repository, input.number)?;
            let current = self
                .read_page(
                    context,
                    "getPullRequest",
                    url.clone(),
                    decode_pull_request_json,
                )
                .await?;
            // Bitbucket replaces the entire reviewer list.
            let mut uuids: Vec<String> = Vec::new();
            for uuid in current.reviewer_ids {
                if !uuids.contains(&uuid) {
                    uuids.push(uuid);
                }
            }
            for reviewer in input.reviewers {
                if !input.requested {
                    uuids.retain(|uuid| *uuid != reviewer);
                } else if !uuids.contains(&reviewer) {
                    uuids.push(reviewer);
                }
            }
            let reviewers: Vec<Value> = uuids.iter().map(|uuid| json!({ "uuid": uuid })).collect();
            let body = json!({ "reviewers": reviewers });
            self.write(context, BitbucketApiMethod::Put, url, Some(body))
                .await
        })
    }

    fn run_action<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: RunActionInput,
    ) -> Answer<'a, Option<BitbucketPullRequest>> {
        Box::pin(async move {
            let url = pull_request_path(&input.repository, input.number)?;
            let (url, body) = if input.action == PullRequestAction::Merge {
                let strategy = merge_strategy(input.merge_method);
                (
                    format!("{url}/merge"),
                    Some(json!({ "merge_strategy": strategy })),
                )
            } else {
                (format!("{url}/decline"), None)
            };
            // Both reply with the pull request; a merge that runs long replies with a task
            // instead.
            let response = self
                .send(context, BitbucketApiMethod::Post, url, body, None)
                .await?;
            Ok(decode_pull_request_json(&response.body).ok())
        })
    }

    fn update_change_request<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: UpdateChangeRequestInput,
    ) -> Answer<'a, ()> {
        Box::pin(async move {
            let url = pull_request_path(&input.repository, input.number)?;
            // Partial PUTs preserve concurrent edits to unchanged fields.
            let mut body = serde_json::Map::new();
            if let Some(title) = input.title {
                body.insert("title".to_owned(), title.into());
            }
            if let Some(description) = input.body {
                body.insert("description".to_owned(), description.into());
            }
            self.write(context, BitbucketApiMethod::Put, url, Some(body.into()))
                .await
        })
    }

    fn comment<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: CommentInput,
    ) -> Answer<'a, ()> {
        Box::pin(async move {
            let url = format!(
                "{}/comments",
                pull_request_path(&input.repository, input.number)?
            );
            let body = json!({ "content": { "raw": input.body } });
            self.write(context, BitbucketApiMethod::Post, url, Some(body))
                .await
        })
    }

    fn update_comment<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: CommentOnCommentInput,
    ) -> Answer<'a, ()> {
        Box::pin(async move {
            let url = format!(
                "{}/comments/{}",
                pull_request_path(&input.repository, input.number)?,
                encode_uri_component(&input.comment_id)
            );
            let body = json!({ "content": { "raw": input.body } });
            self.write(context, BitbucketApiMethod::Put, url, Some(body))
                .await
        })
    }

    fn submit_review<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: SubmitReviewInput,
    ) -> Answer<'a, ()> {
        Box::pin(async move {
            let url = pull_request_path(&input.repository, input.number)?;
            let comments = format!("{url}/comments");
            // A partially failed review must not leave an approval.
            for comment in input.comments {
                let (side, line) = bitbucket_review_position(&comment.position);
                let mut inline = serde_json::Map::new();
                inline.insert("path".to_owned(), comment.path.into());
                if let Some(line) = line {
                    inline.insert(side.to_owned(), line.into());
                }
                let body = json!({ "content": { "raw": comment.body }, "inline": inline });
                self.write(
                    context,
                    BitbucketApiMethod::Post,
                    comments.clone(),
                    Some(body),
                )
                .await?;
            }
            if !js_trim(&input.body).is_empty() {
                let body = json!({ "content": { "raw": input.body } });
                self.write(context, BitbucketApiMethod::Post, comments, Some(body))
                    .await?;
            }
            let verdict = match input.verdict {
                PullRequestReviewVerdict::Approve => "approve",
                PullRequestReviewVerdict::RequestChanges => "request-changes",
                PullRequestReviewVerdict::Comment => return Ok(()),
            };
            self.write(
                context,
                BitbucketApiMethod::Post,
                format!("{url}/{verdict}"),
                None,
            )
            .await
        })
    }

    fn reply_to_comment<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: CommentOnCommentInput,
    ) -> Answer<'a, ()> {
        Box::pin(async move {
            let url = format!(
                "{}/comments",
                pull_request_path(&input.repository, input.number)?
            );
            let body = json!({
                "content": { "raw": input.body },
                "parent": { "id": comment_number(&input.comment_id) },
            });
            self.write(context, BitbucketApiMethod::Post, url, Some(body))
                .await
        })
    }

    fn set_comment_resolution<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: SetCommentResolutionInput,
    ) -> Answer<'a, ()> {
        Box::pin(async move {
            let url = format!(
                "{}/comments/{}/resolve",
                pull_request_path(&input.repository, input.number)?,
                encode_uri_component(&input.comment_id)
            );
            let method = if input.resolved {
                BitbucketApiMethod::Post
            } else {
                BitbucketApiMethod::Delete
            };
            self.write(context, method, url, None).await
        })
    }
}

#[cfg(test)]
mod tests;
