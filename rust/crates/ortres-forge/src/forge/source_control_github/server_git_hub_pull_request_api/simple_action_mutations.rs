#![allow(clippy::result_large_err)]

//! `GitHubPullRequestApi.ts` lines 1821–2270: the aliased batches, the listings and the reads
//! that are batched across callers.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use futures::future::join_all;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::sync::oneshot;

use super::check_log_max_bytes::{
    SearchQueryInput, Target, graphql_merge_method, lock, matches_unsorted_listing,
    parse_repository_selector, search_query,
};
use super::pull_request_graphql::{self as documents, Template};
use super::subject_belongs_to_pull_request::typed;
use super::*;
use crate::forge::source_control_github::server_git_hub_credentials::GitHubCredentialSource;
use crate::forge::source_control_github::server_git_hub_graph_ql_client::{
    ExecutionResult, GitHubGraphQlClient, GitHubGraphQlError, GitHubGraphQlTarget,
    GraphQlClientError, GraphQlErrorReason, GraphQlRequest, batch_key, decode_strict,
    describe_errors, is_not_found_only,
};
use crate::forge::source_control_github::server_git_hub_request_policy::{
    GitHubApiError, GitHubApiNotFoundError, GitHubRequestContext, PinnedGitHubCredential,
};
use crate::server_git_hub_pull_request_json::rollup_states::{
    GitHubPullRequestSummary, GitHubPullRequestWatchFingerprint, LenientRows, PullRequestLookup,
    RawStack, RawStackEntry, SummarizedPullRequest, WatchedPullRequest, pull_request_lookup,
    to_pull_request_rows, to_pull_request_summary, to_pull_request_watch_fingerprint,
    to_stack_membership,
};
use crate::server_git_hub_pull_request_json::{
    GitHubPullRequestPreview, PULL_REQUEST_SEARCH_MAX_ROWS, PreviewPullRequest, RepositoryResult,
    page_rows, to_pull_request_preview,
};
use crate::server_git_hub_pull_request_json_review_events::{
    ActorFields, AutoMergeRequest, ProviderChangeRequestSummary, PullRequestActionSummary,
    to_pull_request_action_summary,
};
use crate::server_git_hub_pull_request_json_unset_timestamp::GitHubPullRequestListItem;
use crate::server_pull_request_provider::provider_diff_file_contents::PullRequestAction;
use crate::server_pull_request_utils::normalize_host;

pub type SliceResult = Result<Value, GitHubGraphQlError>;

/// `GraphQLResolver.aliased` for one batch: the operation repeated under `_0_`, `_1_`, … in one
/// request. Equal lookups are sent once, and a missing one fails only its own slice.
async fn send_aliased(
    client: &GitHubGraphQlClient,
    template: &Template,
    context: &GitHubRequestContext,
    target: &GitHubGraphQlTarget,
    lookups: &[Value],
) -> Vec<SliceResult> {
    let mut slices: Vec<&Value> = Vec::new();
    let slice_of: Vec<usize> = lookups
        .iter()
        .map(|lookup| {
            slices
                .iter()
                .position(|slice| *slice == lookup)
                .unwrap_or_else(|| {
                    slices.push(lookup);
                    slices.len() - 1
                })
        })
        .collect();
    let prefixes: Vec<String> = (0..slices.len())
        .map(|index| format!("_{index}_"))
        .collect();
    let mut variables = Map::new();
    for (prefix, slice) in prefixes.iter().zip(&slices) {
        for (name, value) in slice.as_object().into_iter().flatten() {
            variables.insert(format!("{prefix}{name}"), value.clone());
        }
    }
    let request = GraphQlRequest {
        query: template.render(&prefixes),
        operation_name: template.name.to_string(),
        variables: Value::Object(variables),
    };
    let answers = match client.execute(context, target, &request).await {
        Ok(result) => split_slices(template, &prefixes, result),
        Err(error) => vec![Err(error); slices.len()],
    };
    slice_of
        .into_iter()
        .map(|slice| answers[slice].clone())
        .collect()
}

/// `splitSlices`, and `decodeStrict` of each part. An error that matches no slice, or no data at
/// all, fails the whole batch.
fn split_slices(
    template: &Template,
    prefixes: &[String],
    result: ExecutionResult,
) -> Vec<SliceResult> {
    let failed = |reason: GraphQlErrorReason| {
        GitHubGraphQlError::Client(GraphQlClientError {
            operation: template.name.to_string(),
            reason,
        })
    };
    let mut errors: Vec<Vec<Value>> = vec![Vec::new(); prefixes.len()];
    let mut unmatched = false;
    for error in &result.errors {
        let key = error["path"][0].as_str();
        let index = key.and_then(|key| prefixes.iter().position(|prefix| key.starts_with(prefix)));
        match (index, key) {
            (Some(index), Some(key)) => {
                let mut error = error.clone();
                error["path"][0] = Value::String(key[prefixes[index].len()..].to_string());
                errors[index].push(error);
            }
            _ => unmatched = true,
        }
    }
    let data = result.data.as_ref().filter(|data| !data.is_null());
    let Some(data) = data.filter(|_| !unmatched) else {
        let error = match decode_strict::<Value>(result) {
            Err(reason) => failed(reason),
            Ok(_) => failed(GraphQlErrorReason::DecodeError {
                description: "The batch could not be split.".to_string(),
            }),
        };
        return vec![Err(error); prefixes.len()];
    };
    prefixes
        .iter()
        .zip(errors)
        .map(|(prefix, errors)| {
            let mut slice = Map::new();
            for selection in template.selections {
                let key = selection.alias.unwrap_or(selection.name);
                if let Some(value) = data.get(format!("{prefix}{key}")) {
                    slice.insert(key.to_string(), value.clone());
                }
            }
            decode_strict(ExecutionResult {
                data: Some(Value::Object(slice)),
                errors,
                status: result.status,
                headers: result.headers.clone(),
            })
            .map_err(failed)
        })
        .collect()
}

/// Lookups known together, in requests of at most `size` aliases, sent at once.
pub async fn aliased_in_chunks(
    client: &GitHubGraphQlClient,
    template: &Template,
    context: &GitHubRequestContext,
    target: &GitHubGraphQlTarget,
    lookups: &[Value],
    size: usize,
) -> Vec<SliceResult> {
    join_all(
        lookups
            .chunks(size)
            .map(|chunk| send_aliased(client, template, context, target, chunk)),
    )
    .await
    .into_iter()
    .flatten()
    .collect()
}

struct Waiting {
    context: GitHubRequestContext,
    target: GitHubGraphQlTarget,
    variables: Value,
    reply: oneshot::Sender<SliceResult>,
}

/// The lookups of separate callers that arrive within `SUMMARY_BATCH_WINDOW`, batched by host and
/// credential.
pub struct AliasBatcher {
    client: Arc<GitHubGraphQlClient>,
    template: &'static Template,
    waiting: Mutex<HashMap<String, Vec<Waiting>>>,
}

impl AliasBatcher {
    pub(super) fn new(client: Arc<GitHubGraphQlClient>, template: &'static Template) -> Self {
        Self {
            client,
            template,
            waiting: Mutex::default(),
        }
    }

    async fn load(
        self: &Arc<Self>,
        context: &GitHubRequestContext,
        target: GitHubGraphQlTarget,
        variables: Value,
    ) -> SliceResult {
        let key = json!([normalize_host(&target.host), batch_key(context)]).to_string();
        let (reply, answer) = oneshot::channel();
        let operation = self.template.name.to_string();
        let first = {
            let mut waiting = lock(&self.waiting);
            let batch = waiting.entry(key.clone()).or_default();
            batch.push(Waiting {
                context: context.clone(),
                target,
                variables,
                reply,
            });
            batch.len() == 1
        };
        if first {
            // A task of its own, so a caller that goes away does not strand the others.
            let batcher = Arc::clone(self);
            tokio::spawn(async move { batcher.flush(&key).await });
        }
        answer.await.unwrap_or_else(|_| {
            Err(GitHubGraphQlError::Client(GraphQlClientError {
                operation,
                reason: GraphQlErrorReason::TransportError {
                    description: "The batch ended without an answer.".to_string(),
                    status: None,
                    headers: HashMap::new(),
                    body: None,
                },
            }))
        })
    }

    async fn flush(&self, key: &str) {
        tokio::time::sleep(SUMMARY_BATCH_WINDOW).await;
        let mut batch = lock(&self.waiting).remove(key).unwrap_or_default();
        let mut chunks = Vec::new();
        while !batch.is_empty() {
            let rest = batch.split_off(batch.len().min(STAT_ALIASES_PER_REQUEST));
            chunks.push(std::mem::replace(&mut batch, rest));
        }
        join_all(chunks.into_iter().map(|chunk| async move {
            let lookups: Vec<Value> = chunk.iter().map(|one| one.variables.clone()).collect();
            let Some(first) = chunk.first() else { return };
            let answers = send_aliased(
                &self.client,
                self.template,
                &first.context,
                &first.target,
                &lookups,
            )
            .await;
            for (one, answer) in chunk.into_iter().zip(answers) {
                // The caller may have gone.
                let _ = one.reply.send(answer);
            }
        }))
        .await;
    }
}

/// `batchedRead`. Preserve policy errors; map not-found per lookup and other failures to read
/// errors.
fn batched_error(target: Target<'_>, error: GitHubGraphQlError) -> GitHubPullRequestApiError {
    match error {
        GitHubGraphQlError::Api(error) => error.into(),
        GitHubGraphQlError::Client(error) if is_not_found_only(&error) => {
            GitHubApiError::NotFound(GitHubApiNotFoundError {
                host: target.host.to_string(),
                operation: target.operation.to_string(),
                github_errors: Some(describe_errors(&error)),
                credential: None,
            })
            .into()
        }
        GitHubGraphQlError::Client(error) => target.read_error(error.message()),
    }
}

fn is_not_found(error: &GitHubGraphQlError) -> bool {
    matches!(error, GitHubGraphQlError::Client(error) if is_not_found_only(error))
}

fn lookup_variables(lookup: &PullRequestLookup) -> Value {
    json!({ "owner": lookup.owner, "name": lookup.name, "number": lookup.number })
}

#[derive(Deserialize)]
struct LineCounts {
    additions: i64,
    deletions: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StackedPullRequest {
    stack: Option<RawStack>,
    stack_entry: Option<RawStackEntry>,
}

#[derive(Deserialize)]
struct SearchResult {
    search: LenientRows,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListedRepository {
    pull_requests: LenientRows,
}

#[derive(Deserialize)]
struct ListResult {
    repository: Option<ListedRepository>,
}

/// The mutation of each action in `simpleActionMutations`, and the field its answer comes under.
pub(super) fn simple_action_mutation(
    action: PullRequestAction,
) -> Option<(&'static Template, &'static str)> {
    match action {
        PullRequestAction::DisableAutoMerge => Some((
            &documents::DISABLE_PULL_REQUEST_AUTO_MERGE,
            "disablePullRequestAutoMerge",
        )),
        PullRequestAction::Ready => Some((
            &documents::MARK_PULL_REQUEST_READY_FOR_REVIEW,
            "markPullRequestReadyForReview",
        )),
        PullRequestAction::Draft => Some((
            &documents::CONVERT_PULL_REQUEST_TO_DRAFT,
            "convertPullRequestToDraft",
        )),
        PullRequestAction::Close => Some((&documents::CLOSE_PULL_REQUEST, "closePullRequest")),
        PullRequestAction::Reopen => Some((&documents::REOPEN_PULL_REQUEST, "reopenPullRequest")),
        _ => None,
    }
}

/// `PullRequestActionSummary` as the mutation replies spell it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActionReply {
    number: u64,
    title: String,
    url: String,
    head_ref_name: String,
    base_ref_name: String,
    #[serde(default)]
    state: Option<String>,
    is_draft: bool,
    updated_at: String,
    #[serde(default)]
    merged_at: Option<String>,
    #[serde(default)]
    closed_at: Option<String>,
    #[serde(default)]
    author: Option<ReplyActor>,
    head_ref_oid: String,
    #[serde(default)]
    auto_merge_request: Option<ReplyAutoMerge>,
    #[serde(default)]
    is_in_merge_queue: Option<bool>,
    #[serde(default)]
    merge_queue_entry: Option<crate::server_git_hub_pull_request_json::MergeQueueEntryFields>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReplyActor {
    #[serde(default)]
    login: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    avatar_url: Option<String>,
    #[serde(default, rename = "__typename")]
    typename: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReplyAutoMerge {
    #[serde(default)]
    merge_method: Option<String>,
}

impl From<ActionReply> for PullRequestActionSummary {
    fn from(reply: ActionReply) -> Self {
        Self {
            number: reply.number,
            title: reply.title,
            url: reply.url,
            head_ref_name: reply.head_ref_name,
            base_ref_name: reply.base_ref_name,
            state: reply.state,
            is_draft: reply.is_draft,
            updated_at: reply.updated_at,
            merged_at: reply.merged_at,
            closed_at: reply.closed_at,
            author: reply.author.map(|author| ActorFields {
                login: author.login,
                name: author.name,
                avatar_url: author.avatar_url,
                typename: author.typename,
            }),
            head_ref_oid: reply.head_ref_oid,
            auto_merge_request: reply.auto_merge_request.map(|request| AutoMergeRequest {
                merge_method: request.merge_method,
            }),
            is_in_merge_queue: reply.is_in_merge_queue,
            merge_queue_entry: reply.merge_queue_entry,
        }
    }
}

impl GitHubPullRequestApi {
    /// `actionSummary`, of one mutation. The mutation already landed, so a reply that does not
    /// decode only loses the summary.
    pub(super) async fn action_summary(
        &self,
        context: &GitHubRequestContext,
        target: Target<'_>,
        template: &Template,
        variables: Value,
        root: &str,
    ) -> Result<Option<ProviderChangeRequestSummary>, GitHubPullRequestApiError> {
        let mut data = match self
            .call::<Value>(context, target, template, variables)
            .await
        {
            Ok(data) => data,
            Err(GitHubGraphQlError::Client(GraphQlClientError {
                reason: GraphQlErrorReason::DecodeError { .. },
                ..
            })) => return Ok(None),
            Err(error) => return Err(target.settle(error)),
        };
        let summary = serde_json::from_value::<ActionReply>(data[root]["pullRequest"].take())
            .ok()
            .map(PullRequestActionSummary::from);
        Ok(to_pull_request_action_summary(summary.as_ref()))
    }

    /// `enable-auto-merge` and `merge`, with the method as GraphQL names it.
    pub(super) fn merge_input(
        &self,
        pull_request_id: &str,
        input: &RunPullRequestActionInput,
        expected_head_oid: Option<&str>,
    ) -> Value {
        let mut merge = json!({
            "pullRequestId": pull_request_id,
            "mergeMethod": graphql_merge_method(input.merge_method),
        });
        if let Some(expected) = expected_head_oid {
            merge["expectedHeadOid"] = json!(expected);
        }
        merge
    }

    /// `listPullRequests`.
    pub async fn list_pull_requests(
        &self,
        context: &GitHubRequestContext,
        input: &ListPullRequestsInput,
    ) -> Result<GitHubPullRequestListBatch, GitHubPullRequestApiError> {
        const OPERATION: &str = "listPullRequests";
        let (owner, name) = parse_repository_selector(&input.repository);
        let repositories = [input.repository.clone()];
        let query = search_query(&SearchQueryInput {
            repositories: &repositories,
            state: &input.state,
            involvement: input.involvement,
            viewer: &input.viewer,
            query: input.query.as_deref(),
            updated_before: input
                .cursor
                .as_ref()
                .map(|cursor| cursor.updated_before.as_str()),
            filters: input.filters.as_ref(),
        });
        let Some(query) = query else {
            return Err(GitHubRepositorySelectorError {
                cwd: input.cwd.clone(),
                operation: OPERATION.to_string(),
            }
            .into());
        };
        let target = Target {
            cwd: &input.cwd,
            host: &input.host,
            operation: OPERATION,
            allow_reserve: false,
        };
        let stacks = input.host.to_lowercase() == "github.com";
        // Search cannot exclude numbers, so the rows already delivered at the boundary come back
        // first; read past them so they do not use up the limit.
        let seen_at: HashSet<i64> = input
            .cursor
            .iter()
            .flat_map(|cursor| cursor.seen_at.iter().flatten().copied())
            .collect();
        let is_seen = |item: &GitHubPullRequestListItem| {
            input
                .cursor
                .as_ref()
                .is_some_and(|cursor| cursor.updated_before == item.updated_at)
                && seen_at.contains(&(item.number as i64))
        };
        let fallback_max_rows = (input.limit + 1).max(PULL_REQUEST_FALLBACK_MAX_ROWS);
        let query = query.as_str();
        let read = |context: GitHubRequestContext, continues: bool| {
            let is_seen = &is_seen;
            let seen_at = &seen_at;
            async move {
                let context = &context;
                let mut requested_rows =
                    input.limit + 1 + if continues { seen_at.len() } else { 0 };
                loop {
                    let collected = collect(requested_rows, |after, rows| async move {
                        let first = page_rows(rows as f64);
                        let page = if continues {
                            // Stack badges come from their own batched read below, for the rows
                            // that stay.
                            let result: SearchResult = self
                                .graphql(
                                    context,
                                    target,
                                    &documents::PULL_REQUEST_SEARCH,
                                    json!({
                                        "q": query,
                                        "first": first,
                                        "after": after,
                                        "stacks": false,
                                        "stats": true,
                                    }),
                                )
                                .await?;
                            to_pull_request_rows(Some(&result.search))
                        } else {
                            let result: ListResult = self
                                .graphql(
                                    context,
                                    target,
                                    &documents::PULL_REQUEST_LIST,
                                    json!({
                                        "owner": owner,
                                        "name": name,
                                        "states": list_states(&input.state),
                                        "first": first,
                                        "after": after,
                                        "stacks": false,
                                        "stats": true,
                                    }),
                                )
                                .await?;
                            let rows = result.repository.map(|one| one.pull_requests);
                            to_pull_request_rows(rows.as_ref())
                        };
                        Ok::<_, GitHubPullRequestApiError>(GitHubPullRequestListPage {
                            items: page.rows.into_iter().map(|row| row.item).collect(),
                            raw_count: page.raw_count,
                            end_cursor: page.end_cursor,
                        })
                    })
                    .await?;
                    let raw_items = collected.items.len();
                    let mut items = collected.items;
                    if continues {
                        items.retain(|item| !is_seen(item));
                    } else {
                        items.retain(|item| matches_unsorted_listing(item, input));
                    }
                    let raw_count = collected.raw_count;
                    if !continues
                        && items.len() < input.limit
                        && raw_count >= requested_rows
                        && requested_rows < fallback_max_rows
                    {
                        let next_rows = (requested_rows * 2).min(fallback_max_rows);
                        if next_rows > requested_rows {
                            requested_rows = next_rows;
                            continue;
                        }
                    }
                    // Probe one raw row past the limit; malformed rows must not prematurely end
                    // paging.
                    let more = if continues {
                        raw_count.saturating_sub(raw_items - items.len()) > input.limit
                    } else {
                        items.len() > input.limit || raw_count >= requested_rows
                    };
                    let truncated = collected.truncated || more;
                    items.truncate(input.limit);
                    return Ok::<_, GitHubPullRequestApiError>(GitHubPullRequestListBatch {
                        items,
                        truncated,
                        continues,
                    });
                }
            }
        };
        // Unindexed repositories silently return no search rows, and search can fail while the
        // listing answers. The listing cannot apply a text query or an `updated:<=` cursor.
        let listing_serves = input.cursor.is_none()
            && input
                .query
                .as_deref()
                .is_none_or(|query| query.trim().is_empty());

        // GitHub answers a private repository the token cannot see as missing, and its error names
        // the credential that request carried. A personal credential is pinned for the whole
        // read, so a token changed mid-read does not split it; the app keeps the policy's
        // fallback.
        let host = normalize_host(&input.host);
        let held = self.api.credential(context, &host, false).await?;
        let context = match held.source {
            None | Some(GitHubCredentialSource::App) => context.clone(),
            source => GitHubRequestContext {
                pinned: Some(PinnedGitHubCredential {
                    host,
                    token: held.token,
                    credential_fingerprint: held.fingerprint,
                    source,
                }),
                ..context.clone()
            },
        };

        let mut batch = match read(context.clone(), true).await {
            Ok(batch) if !batch.items.is_empty() || !listing_serves => batch,
            Ok(_) => read(context.clone(), false).await?,
            Err(error) if listing_serves && is_git_hub_server_error(&error) => {
                read(context.clone(), false).await?
            }
            Err(error) => return Err(error),
        };
        if !stacks || batch.items.is_empty() {
            return Ok(batch);
        }
        let lookups: Vec<(usize, Value)> = batch
            .items
            .iter()
            .enumerate()
            .filter_map(|(index, item)| {
                let lookup = pull_request_lookup(&input.repository, item.number as f64)?;
                Some((index, lookup_variables(&lookup)))
            })
            .collect();
        let variables: Vec<Value> = lookups.iter().map(|(_, lookup)| lookup.clone()).collect();
        let stack_target = GitHubGraphQlTarget {
            host: input.host.clone(),
            operation: "listPullRequestStackMemberships".to_string(),
            ..GitHubGraphQlTarget::default()
        };
        let answers = aliased_in_chunks(
            &self.client,
            &documents::PULL_REQUEST_STACK_MEMBERSHIP,
            &context,
            &stack_target,
            &variables,
            STAT_ALIASES_PER_REQUEST,
        )
        .await;
        for ((index, _), answer) in lookups.iter().zip(answers) {
            let tag = match answer {
                Ok(mut data) => {
                    let stacked: Option<StackedPullRequest> =
                        serde_json::from_value(data["repository"]["pullRequest"].take())
                            .unwrap_or(None);
                    if let Some(stack) = stacked.and_then(|stacked| {
                        to_stack_membership(stacked.stack.as_ref(), stacked.stack_entry.as_ref())
                    }) {
                        batch.items[*index].stack = Some(stack);
                    }
                    continue;
                }
                Err(error) => error.tag(),
            };
            tracing::warn!(
                operation = "listPullRequestStackMemberships",
                host = input.host.as_str(),
                error = tag,
                "Pull request stack membership enrichment failed"
            );
        }
        Ok(batch)
    }

    /// `searchPullRequests`.
    pub async fn search_pull_requests(
        &self,
        context: &GitHubRequestContext,
        input: &SearchPullRequestsInput,
    ) -> Result<GitHubPullRequestSearchBatch, GitHubPullRequestApiError> {
        const OPERATION: &str = "searchPullRequests";
        let query = search_query(&SearchQueryInput {
            repositories: &input.repositories,
            state: &input.state,
            involvement: input.involvement,
            viewer: &input.viewer,
            query: input.query.as_deref(),
            updated_before: input
                .cursor
                .as_ref()
                .map(|cursor| cursor.updated_before.as_str()),
            filters: input.filters.as_ref(),
        });
        let Some(query) = query else {
            return Err(GitHubRepositorySelectorError {
                cwd: input.cwd.clone(),
                operation: OPERATION.to_string(),
            }
            .into());
        };
        let key = |repository: &str, number: i64| {
            format!("{}#{number}", repository.trim().to_lowercase())
        };
        // Search cannot exclude numbers, so the rows already delivered at the boundary come back
        // first; read past them so they do not use up the limit.
        let seen_at: HashSet<String> = input
            .cursor
            .iter()
            .flat_map(|cursor| cursor.seen_at.iter().flatten())
            .map(|seen| key(&seen.repository, seen.number))
            .collect();
        let stacks = input.host.to_lowercase() == "github.com";
        let ended_short = AtomicBool::new(false);
        let target = Target {
            cwd: &input.cwd,
            host: &input.host,
            operation: OPERATION,
            allow_reserve: false,
        };
        let query = query.as_str();
        let short_read = &ended_short;
        let wanted = (input.limit + 1).min(PULL_REQUEST_SEARCH_MAX_ROWS as usize) + seen_at.len();
        let collected = collect(wanted, |after, rows| async move {
            let first = page_rows(rows as f64);
            let result: SearchResult = self
                .graphql(
                    context,
                    target,
                    &documents::PULL_REQUEST_SEARCH,
                    json!({
                        "q": query,
                        "first": first,
                        "after": after,
                        "stacks": stacks,
                        "stats": false,
                    }),
                )
                .await?;
            let page = to_pull_request_rows(Some(&result.search));
            // A short page that says it has more is where this read stops, not a gap to read past.
            let short = page.end_cursor.is_some() && page.raw_count < first as usize;
            if short {
                short_read.store(true, Ordering::Relaxed);
            }
            Ok::<_, GitHubPullRequestApiError>(GitHubPullRequestListPage {
                items: page
                    .rows
                    .into_iter()
                    .filter_map(|row| {
                        let repository = row.repository?;
                        Some(GitHubPullRequestSearchItem {
                            item: row.item,
                            repository,
                        })
                    })
                    .collect(),
                raw_count: page.raw_count,
                end_cursor: if short { None } else { page.end_cursor },
            })
        })
        .await?;
        let raw_items = collected.items.len();
        let mut items = collected.items;
        items.retain(|row| {
            input
                .cursor
                .as_ref()
                .is_none_or(|cursor| row.item.updated_at != cursor.updated_before)
                || !seen_at.contains(&key(&row.repository, row.item.number as i64))
        });
        let truncated = collected.truncated
            || ended_short.load(Ordering::Relaxed)
            || collected.raw_count.saturating_sub(raw_items - items.len()) > input.limit;
        items.truncate(input.limit);
        Ok(GitHubPullRequestSearchBatch { items, truncated })
    }

    /// `listPullRequestStats`.
    pub async fn list_pull_request_stats(
        &self,
        context: &GitHubRequestContext,
        cwd: &str,
        host: &str,
        change_requests: &[ChangeRequestKey],
    ) -> Result<Vec<GitHubPullRequestStat>, GitHubPullRequestApiError> {
        const OPERATION: &str = "listPullRequestStats";
        let target = Target {
            cwd,
            host,
            operation: OPERATION,
            allow_reserve: false,
        };
        let mut lookups = Vec::new();
        for change_request in change_requests {
            let number = change_request.number as f64;
            let Some(lookup) = pull_request_lookup(&change_request.repository, number) else {
                return Err(GitHubRepositorySelectorError {
                    cwd: cwd.to_string(),
                    operation: OPERATION.to_string(),
                }
                .into());
            };
            lookups.push(lookup_variables(&lookup));
        }
        let answers = aliased_in_chunks(
            &self.client,
            &documents::PULL_REQUEST_STATS,
            context,
            &target.graph_ql(),
            &lookups,
            STAT_ALIASES_PER_REQUEST,
        )
        .await;
        let mut stats = Vec::new();
        for (change_request, answer) in change_requests.iter().zip(answers) {
            let mut data = match answer {
                Ok(data) => data,
                Err(error) if is_not_found(&error) => continue,
                Err(error) => return Err(batched_error(target, error)),
            };
            let counts: Option<LineCounts> =
                typed(target, data["repository"]["pullRequest"].take())?;
            if let Some(counts) = counts {
                stats.push(GitHubPullRequestStat {
                    repository: change_request.repository.clone(),
                    number: change_request.number,
                    additions: counts.additions,
                    deletions: counts.deletions,
                });
            }
        }
        Ok(stats)
    }

    /// `getPullRequestSummary`.
    pub async fn get_pull_request_summary(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
    ) -> Result<GitHubPullRequestSummary, GitHubPullRequestApiError> {
        const OPERATION: &str = "getPullRequestSummary";
        let target = Target::of(input, OPERATION);
        let Some(lookup) = pull_request_lookup(&input.repository, input.number as f64) else {
            return Err(GitHubRepositorySelectorError {
                cwd: input.cwd.clone(),
                operation: OPERATION.to_string(),
            }
            .into());
        };
        let mut variables = lookup_variables(&lookup);
        variables["stacks"] = json!(input.host.to_lowercase() == "github.com");
        let mut data = self
            .summaries
            .load(context, target.graph_ql(), variables)
            .await
            .map_err(|error| batched_error(target, error))?;
        let pull_request: Option<SummarizedPullRequest> =
            typed(target, data["repository"]["pullRequest"].take())?;
        match pull_request {
            Some(pull_request) => Ok(to_pull_request_summary(&pull_request)),
            None => Err(GitHubApiError::NotFound(GitHubApiNotFoundError {
                host: input.host.clone(),
                operation: OPERATION.to_string(),
                github_errors: None,
                credential: None,
            })
            .into()),
        }
    }

    /// `getPullRequestWatchFingerprint`. A missing fingerprint triggers a full watch read; a
    /// failed request fails the whole batch.
    pub async fn get_pull_request_watch_fingerprint(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
    ) -> Result<Option<GitHubPullRequestWatchFingerprint>, GitHubPullRequestApiError> {
        let target = Target::of(input, "getPullRequestWatchFingerprint");
        let Some(lookup) = pull_request_lookup(&input.repository, input.number as f64) else {
            return Ok(None);
        };
        let mut variables = lookup_variables(&lookup);
        variables["mergeQueue"] = json!(input.host.to_lowercase() == "github.com");
        let mut data = match self
            .watch_fingerprints
            .load(context, target.graph_ql(), variables)
            .await
        {
            Ok(data) => data,
            Err(error) if is_not_found(&error) => return Ok(None),
            Err(error) => return Err(batched_error(target, error)),
        };
        let pull_request: Option<WatchedPullRequest> =
            typed(target, data["repository"]["pullRequest"].take())?;
        Ok(pull_request.as_ref().map(to_pull_request_watch_fingerprint))
    }

    /// `getPullRequestPreview`.
    pub async fn get_pull_request_preview(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
    ) -> Result<GitHubPullRequestPreview, GitHubPullRequestApiError> {
        let (owner, name) = parse_repository_selector(&input.repository);
        let target = Target::of(input, "getPullRequestPreview");
        let result: RepositoryResult<PreviewPullRequest> = self
            .graphql(
                context,
                target,
                &documents::PULL_REQUEST_PREVIEW,
                json!({ "owner": owner, "name": name, "number": input.number }),
            )
            .await?;
        target.found(to_pull_request_preview(&result))
    }
}

#[cfg(test)]
#[path = "simple_action_mutations_tests.rs"]
mod tests;
