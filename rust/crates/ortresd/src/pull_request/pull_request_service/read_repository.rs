#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `apps/server/src/pullRequest/PullRequestService.ts`, part 5: reading a list, whose
//! account an operation uses, and summaries.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::sync::Arc;

use futures::future::BoxFuture;
use indexmap::IndexMap;
use ortres_shared::js_text::{js_trim, locale_compare};
use serde_json::{Value, json};

use super::caller_context::{caller, with_caller};
use super::effect_cache::{Read, lock};
use super::filter_options_limit::{ProjectFilter, for_each};
use super::provider_api::{ProviderMethod, VerifiedCredential};
use super::pull_request_merge_event::{
    DEFAULT_REPOSITORY_LIST_LIMIT, DETAIL_CACHE_CAPACITY, FILTERED_LIST_READS, PullRequestService,
    REPOSITORY_SEARCH_CHUNK, detail_time_to_live,
};
use super::reference_key::{decode_cursors, matches_row_filters, to_entry};
use super::verdict_labels::{
    ListCursor, RepositoryBatch, SupportedProject, copy_fields, flag, is_provider_unusable,
    list_cursor_at, next_list_cursor, operation_error, optional_text, parse_list_cursor, text,
    unavailable_error,
};
use crate::forge::source_control_core::server_source_control_rate_limit::retry_hint;
use crate::server_pull_request_provider::PullRequestProviderError;

fn repository_read_error(repository: &str, error: Option<&PullRequestProviderError>) -> String {
    if let Some(error) = error
        && error.reason == "rate-limited"
        && let Some(retry_at) = error.retry_at
    {
        return format!(
            "Reads of {repository} are paused due to a rate limit. {}",
            retry_hint(retry_at as i64)
        );
    }
    match error.and_then(|error| error.access_hint.as_deref()) {
        Some(hint) => format!("{repository} could not be read. {hint}"),
        None => format!("{repository} could not be read."),
    }
}

/// What every repository of one list is read with.
struct ListRead {
    service: PullRequestService,
    input: Value,
    viewers: IndexMap<String, String>,
    continuation: Option<BTreeMap<String, ListCursor>>,
    limit: i64,
}

fn items_of(page: &Value) -> Vec<Value> {
    page["items"].as_array().cloned().unwrap_or_default()
}

/// The boundary instant was asked for inclusively, so the rows already sent at it come back with
/// the slice. Dropping them here rather than asking for strictly older keeps their neighbours at
/// the same instant from being skipped.
fn not_yet_sent<'a>(fetched: &'a [Value], cursor: Option<&ListCursor>) -> Vec<&'a Value> {
    fetched
        .iter()
        .filter(|item| {
            cursor.is_none_or(|cursor| {
                text(item, "updatedAt") != cursor.updated_before
                    || !item["number"]
                        .as_i64()
                        .is_some_and(|number| cursor.seen_at.contains(&number))
            })
        })
        .collect()
}

impl ListRead {
    fn cursor_of(&self, project: &SupportedProject) -> Option<&ListCursor> {
        self.continuation.as_ref()?.get(&project.cursor_key)
    }

    fn viewer(&self, project: &SupportedProject) -> &str {
        self.viewers.get(&project.host).map_or("", String::as_str)
    }

    /// The part of the provider's input every listing shares.
    fn request(&self, project: &SupportedProject, mut input: Value) -> Value {
        input["state"] = self.input["state"].clone();
        input["involvement"] = json!(optional_text(&self.input, "involvement").unwrap_or("all"));
        input["viewer"] = json!(self.viewer(project));
        input["limit"] = json!(self.limit);
        copy_fields(&self.input, &mut input, &["query", "filters"]);
        input
    }

    fn entries(
        &self,
        project: &SupportedProject,
        items: &[&Value],
        observed_at: i64,
    ) -> Vec<Value> {
        let viewer = self.viewer(project);
        items
            .iter()
            .filter(|item| matches_row_filters(item, self.input.get("filters"), viewer))
            .map(|item| to_entry(project, item, viewer, observed_at))
            .collect()
    }

    /// `readSlice`.
    async fn slice(
        &self,
        project: &SupportedProject,
        cursor: Option<&ListCursor>,
    ) -> RepositoryBatch {
        let mut input = self.request(project, project.repository_ref());
        if let Some(cursor) = cursor {
            input["cursor"] = json!({
                "updatedBefore": cursor.updated_before,
                "delivered": cursor.delivered,
                "seenAt": cursor.seen_at,
            });
            if let Some(token) = &cursor.resume_after {
                input["cursor"]["resumeAfter"] = json!(token);
            }
        }
        let observed_at = self.service.now();
        let page = match project
            .api
            .call(ProviderMethod::ListChangeRequests, input)
            .await
        {
            Ok(page) => page,
            Err(error) => {
                return RepositoryBatch {
                    key: project.cursor_key.clone(),
                    errors: vec![json!({
                        "projectId": project.id(),
                        "projectTitle": project.title(),
                        "message": repository_read_error(&project.repository, Some(&error)),
                    })],
                    ..RepositoryBatch::default()
                };
            }
        };
        let fetched = items_of(&page);
        let items = not_yet_sent(&fetched, cursor);
        let truncated = flag(&page, "truncated");
        let next_cursor = (truncated && flag(&page, "continues"))
            .then(|| {
                let delivered = i64::try_from(items.len()).unwrap_or(i64::MAX);
                next_list_cursor(
                    cursor,
                    &fetched,
                    page["cursorAdvance"].as_i64().unwrap_or(delivered),
                    optional_text(&page, "resumeAfter"),
                )
            })
            .flatten();
        RepositoryBatch {
            key: project.cursor_key.clone(),
            entries: self.entries(project, &items, observed_at),
            errors: Vec::new(),
            truncated,
            next_cursor,
        }
    }

    /// `readRepository`. Filters a host cannot apply thin out the slices it hands over, so a
    /// repository keeps reading until it has a page's worth or runs out. The reads are bounded: a
    /// filter that matches nothing would otherwise walk the whole history in one request.
    async fn repository(&self, project: &SupportedProject) -> RepositoryBatch {
        let mut batch = self.slice(project, self.cursor_of(project)).await;
        let limit = usize::try_from(self.limit).unwrap_or_default();
        for _ in 1..FILTERED_LIST_READS {
            let cursor = batch.next_cursor.as_deref().and_then(parse_list_cursor);
            let Some(cursor) = cursor else {
                break;
            };
            if self.input.get("filters").is_none() || batch.entries.len() >= limit {
                break;
            }
            let mut next = self.slice(project, Some(&cursor)).await;
            // A slice that failed keeps the cursor before it, so the reader can try again.
            if !next.errors.is_empty() {
                break;
            }
            batch.entries.append(&mut next.entries);
            next.entries = batch.entries;
            batch = next;
        }
        batch
    }

    async fn separately(self: &Arc<Self>, chunk: Vec<SupportedProject>) -> Vec<RepositoryBatch> {
        for_each(chunk, |project| {
            let read = Arc::clone(self);
            async move { read.repository(&project).await }
        })
        .await
    }

    /// `readTogether`: one search over the chunk's repositories, which share a host and cursor.
    async fn together(self: &Arc<Self>, chunk: Vec<SupportedProject>) -> Vec<RepositoryBatch> {
        let Some(first) = chunk.first() else {
            return Vec::new();
        };
        let mut input = self.request(
            first,
            json!({
                "cwd": first.workspace_root(),
                "host": first.host,
                "repositories": chunk.iter().map(|project| &project.repository).collect::<Vec<_>>(),
            }),
        );
        if let Some(cursor) = self.cursor_of(first) {
            let seen_at: Vec<Value> = chunk
                .iter()
                .flat_map(|project| {
                    self.cursor_of(project)
                        .map_or(&[][..], |cursor| cursor.seen_at.as_slice())
                        .iter()
                        .map(|number| json!({ "repository": project.repository, "number": number }))
                })
                .collect();
            input["cursor"] = json!({
                "updatedBefore": cursor.updated_before,
                "delivered": cursor.delivered,
                "seenAt": seen_at,
            });
        }
        let observed_at = self.service.now();
        let answer = first
            .api
            .call(ProviderMethod::ListChangeRequestsAcross, input)
            .await;
        let Ok(page) = answer else {
            return self.separately(chunk).await;
        };
        let fetched = items_of(&page);
        let boundary = fetched
            .iter()
            .map(|item| text(item, "updatedAt"))
            .min()
            .map(str::to_owned);
        let mut rows: HashMap<String, Vec<Value>> = HashMap::new();
        for item in fetched {
            let key = js_trim(text(&item, "repository")).to_lowercase();
            rows.entry(key).or_default().push(item);
        }
        let unresolved: HashSet<String> = page["unresolved"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|repository| js_trim(repository).to_lowercase())
            .collect();
        let truncated = flag(&page, "truncated");
        for_each(chunk, |project| {
            let read = Arc::clone(self);
            let key = js_trim(&project.repository).to_lowercase();
            let fetched = rows.get(&key).cloned().unwrap_or_default();
            let unanswered = fetched.is_empty() && unresolved.contains(&key);
            let boundary = boundary.clone().filter(|_| truncated);
            async move {
                if unanswered {
                    return read.repository(&project).await;
                }
                let cursor = read.cursor_of(&project);
                let items = not_yet_sent(&fetched, cursor);
                let delivered = i64::try_from(items.len()).unwrap_or(i64::MAX);
                RepositoryBatch {
                    key: project.cursor_key.clone(),
                    entries: read.entries(&project, &items, observed_at),
                    errors: Vec::new(),
                    truncated,
                    next_cursor: boundary.map(|boundary| {
                        list_cursor_at(cursor, &boundary, &fetched, delivered, None)
                    }),
                }
            }
        })
        .await
    }
}

/// `previewFields`.
pub fn preview_fields(value: &Value) -> Value {
    let mut preview = json!({});
    copy_fields(
        value,
        &mut preview,
        &[
            "projectId",
            "repository",
            "number",
            "title",
            "url",
            "author",
            "state",
            "isDraft",
            "createdAt",
        ],
    );
    preview
}

/// `toSummary`. An action reply may not carry when the change request closed or merged, and null
/// would erase a time a client already holds.
pub fn to_summary(
    project: &SupportedProject,
    change_request: &Value,
    observed_at: i64,
    reply: bool,
) -> Value {
    let mut summary = json!({
        "provider": project.api.kind(),
        "projectId": project.id(),
        "repository": project.repository,
    });
    copy_fields(
        change_request,
        &mut summary,
        &[
            "number",
            "title",
            "url",
            "state",
            "headBranch",
            "baseBranch",
        ],
    );
    for key in ["closedAt", "mergedAt"] {
        match change_request.get(key) {
            Some(at) => summary[key] = at.clone(),
            None if reply => {}
            None => summary[key] = Value::Null,
        }
    }
    copy_fields(change_request, &mut summary, &["updatedAt"]);
    summary["observedAt"] = json!(observed_at);
    copy_fields(
        change_request,
        &mut summary,
        &[
            "isDraft",
            "author",
            "additions",
            "deletions",
            "changedFiles",
            "reviewDecision",
            "checksState",
            "mergeability",
            "rebaseRequired",
            "stack",
        ],
    );
    let head_sha = js_trim(text(change_request, "headSha"));
    if !head_sha.is_empty() {
        summary["headSha"] = json!(head_sha);
    }
    copy_fields(
        change_request,
        &mut summary,
        &["autoMergeEnabled", "autoMergeMethod", "mergeQueue"],
    );
    summary
}

impl PullRequestService {
    /// `listUncached`.
    pub(super) async fn list_uncached(&self, input: Value) -> Read<Value> {
        let epoch_at_start = lock(&self.0.epochs).counter;
        let continuation = decode_cursors(&input)?;
        let workspace = self
            .list_workspace_projects(ProjectFilter::of(&input))
            .await?;
        let projects = &workspace.supported;
        let viewer_results = self
            .resolve_viewers(projects, &workspace.viewer_roots, false)
            .await;
        let viewers: IndexMap<String, String> = viewer_results
            .iter()
            .filter_map(|result| Some((result.host.clone(), result.viewer.clone()?)))
            .collect();
        let refined = |provider: &mut Value, host: &str| {
            if let Some(ids) = workspace.refined_project_ids_by_host.get(host) {
                provider["projectIds"] = json!(ids);
            }
        };
        let mut providers: Vec<Value> = viewer_results
            .iter()
            .map(|result| {
                let on_host = || projects.iter().filter(|project| project.host == result.host);
                let capabilities = on_host().next().map(|project| project.api.capabilities());
                let mut provider = json!({
                    "host": result.host,
                    "kind": result.kind,
                    "searchesOnHost": capabilities.is_some_and(|held| flag(held, "search")),
                    "actions": capabilities.map_or_else(|| json!([]), |held| held["actions"].clone()),
                    "projectCount": on_host().count(),
                });
                refined(&mut provider, &result.host);
                provider["configured"] = json!(result.viewer.is_some());
                provider["detail"] = json!(result.error.as_ref().map(|error| self.detail_of(error)));
                provider
            })
            .collect();
        for (host, kind, project_count) in &workspace.unimplemented {
            let mut provider = json!({
                "host": host,
                "kind": kind,
                "searchesOnHost": false,
                "actions": [],
                "projectCount": project_count,
            });
            refined(&mut provider, host);
            provider["configured"] = json!(false);
            provider["detail"] = json!("This host cannot be browsed here yet.");
            providers.push(provider);
        }

        let selected: Vec<&SupportedProject> = projects
            .iter()
            .filter(|project| {
                continuation
                    .as_ref()
                    .is_none_or(|cursors| cursors.contains_key(&project.cursor_key))
            })
            .collect();
        let (readable, unreadable): (Vec<&SupportedProject>, Vec<&SupportedProject>) = selected
            .iter()
            .partition(|project| viewers.contains_key(&project.host));
        let mut errors = workspace.repository_access.clone();
        errors.extend(unreadable.iter().map(|project| {
            let viewer_error = viewer_results
                .iter()
                .find(|result| result.host == project.host)
                .and_then(|result| result.error.as_ref());
            json!({
                "projectId": project.id(),
                "projectTitle": project.title(),
                "message": repository_read_error(&project.repository, viewer_error),
            })
        }));
        if readable.is_empty() {
            let list_result = json!({
                "viewers": viewers,
                "providers": providers,
                "entries": [],
                "errors": errors,
                "truncated": false,
                "nextCursors": {},
            });
            let failures: Vec<&PullRequestProviderError> = viewer_results
                .iter()
                .filter(|result| selected.iter().any(|project| project.host == result.host))
                .filter_map(|result| result.error.as_ref())
                .collect();
            let blocking = failures
                .iter()
                .find(|error| is_provider_unusable(error))
                .or(failures.first());
            return match blocking {
                Some(blocking) => {
                    // The failure keeps its meaning while a client can still try another server for
                    // these hosts.
                    let mut error = self.failed("list", blocking);
                    error["listResult"] = list_result;
                    Err(error)
                }
                None => Ok(list_result),
            };
        }

        let limit = input["limit"]
            .as_i64()
            .unwrap_or(DEFAULT_REPOSITORY_LIST_LIMIT);
        let read = Arc::new(ListRead {
            service: self.clone(),
            input,
            viewers: viewers.clone(),
            continuation,
            limit,
        });
        let mut together: IndexMap<String, Vec<SupportedProject>> = IndexMap::new();
        let mut chunks: Vec<(bool, Vec<SupportedProject>)> = Vec::new();
        for project in readable {
            if !project
                .api
                .supports(ProviderMethod::ListChangeRequestsAcross)
            {
                chunks.push((false, vec![project.clone()]));
                continue;
            }
            let before = read
                .cursor_of(project)
                .map_or("", |cursor| cursor.updated_before.as_str());
            let key = format!("{}\n{before}", project.host);
            together.entry(key).or_default().push(project.clone());
        }
        for group in together.into_values() {
            for chunk in group.chunks(REPOSITORY_SEARCH_CHUNK) {
                chunks.push((true, chunk.to_vec()));
            }
        }
        let batches: Vec<RepositoryBatch> = for_each(chunks, |(searched, chunk)| {
            let read = Arc::clone(&read);
            async move {
                if searched {
                    read.together(chunk).await
                } else {
                    read.separately(chunk).await
                }
            }
        })
        .await
        .into_iter()
        .flatten()
        .collect();

        let mut next_cursors = json!({});
        for batch in &batches {
            if let Some(cursor) = &batch.next_cursor {
                next_cursors[&batch.key] = json!(cursor);
            }
        }
        let truncated = batches.iter().any(|batch| batch.truncated);
        errors.extend(batches.iter().flat_map(|batch| batch.errors.clone()));
        let mut entries: Vec<Value> = batches
            .into_iter()
            .flat_map(|batch| batch.entries)
            .collect();
        entries.sort_by(|left, right| {
            locale_compare(text(right, "updatedAt"), text(left, "updatedAt"))
        });
        self.seed_previews(&entries, epoch_at_start);
        Ok(json!({
            "viewers": viewers,
            "providers": providers,
            "entries": entries,
            "errors": errors,
            "truncated": truncated,
            "nextCursors": next_cursors,
        }))
    }

    /// Hover cards on listed rows read from here. A pinned account or a mid-read refresh is another
    /// scope; half the cache stays free for previews read directly.
    fn seed_previews(&self, entries: &[Value], epoch_at_start: i64) {
        if caller().routing_credential.is_some() || lock(&self.0.epochs).counter != epoch_at_start {
            return;
        }
        let previews = &self.0.caches.preview;
        let seeds = &entries[..entries.len().min(DETAIL_CACHE_CAPACITY / 2)];
        for entry in seeds.iter().rev() {
            let key = self.ref_cache_key(entry);
            if !previews.has(&key) {
                let time_to_live = detail_time_to_live(optional_text(entry, "state"));
                previews.set(&key, preview_fields(entry), time_to_live);
            }
        }
    }

    /// `viewerOf`.
    pub(super) async fn viewer_of(&self, project: &SupportedProject) -> Option<String> {
        if let Some(credential) = caller().routing_credential {
            return Some(credential.viewer);
        }
        self.resolve_viewers(std::slice::from_ref(project), &BTreeMap::new(), false)
            .await
            .into_iter()
            .next()?
            .viewer
    }

    /// `routingIdentity`.
    pub async fn routing_identity(&self, input: &Value) -> Read<Value> {
        let host = text(input, "host").to_lowercase();
        let workspace = self
            .list_workspace_projects(ProjectFilter::host(&host))
            .await?;
        let project = workspace
            .supported
            .iter()
            .find(|candidate| candidate.api.supports(ProviderMethod::GetRoutingIdentity))
            .ok_or_else(|| unavailable_error("provider-unsupported"))?;
        let request = json!({ "cwd": project.workspace_root(), "host": host });
        let mut identity = self
            .ask(
                project,
                ProviderMethod::GetRoutingIdentity,
                request,
                "routeIdentity",
            )
            .await?;
        identity["host"] = json!(host);
        identity["provider"] = json!(project.api.kind());
        Ok(identity)
    }

    /// Runs `operation` as the host's `withVerifiedCredential` does.
    pub(super) async fn pinned_to<F: Future>(
        credential: VerifiedCredential,
        routes: bool,
        operation: F,
    ) -> F::Output {
        let mut context = caller();
        if routes {
            context.routing_credential = Some(credential.identity.clone());
        }
        context.verified_credential = Some(Arc::new(credential));
        with_caller(context, operation).await
    }

    /// `withRoutingCredential`: `operation` runs as the account `input` expects, or not at all.
    pub async fn with_routing_credential<T, E: From<Value>>(
        &self,
        input: &Value,
        operation: impl Future<Output = Result<T, E>>,
    ) -> Result<T, E> {
        let Some(expected) = optional_text(input, "expectedAccountId") else {
            return operation.await;
        };
        let rejected = || {
            operation_error(
                "routeIdentity",
                "The signed-in account could not be verified before starting the operation.",
            )
        };
        let project = self.require_project(input).await.map_err(|_| rejected())?;
        let same_host = optional_text(input, "host")
            .is_some_and(|host| host.to_lowercase() == project.host.to_lowercase());
        if !project.api.api.verifies_credentials() || !same_host {
            return Err(rejected().into());
        }
        let credential = project
            .api
            .api
            .verify_credential(project.repository_ref())
            .await
            .map_err(|_| rejected())?;
        if credential.identity.account_id != expected {
            return Err(rejected().into());
        }
        Self::pinned_to(credential, true, operation).await
    }

    /// `routing`.
    pub async fn routing(&self, input: &Value) -> Read<Value> {
        let project = self.require_project(input).await?;
        if !project.api.supports(ProviderMethod::GetRoutingIdentity) {
            return Err(unavailable_error("provider-unsupported"));
        }
        let request = json!({ "cwd": project.workspace_root(), "host": project.host });
        let identity = self
            .ask(
                &project,
                ProviderMethod::GetRoutingIdentity,
                request,
                "routeIdentity",
            )
            .await?;
        if js_trim(text(&identity, "viewer")).is_empty()
            || js_trim(text(&identity, "accountId")).is_empty()
        {
            return Err(operation_error(
                "routeIdentity",
                "The signed-in account could not be verified.",
            ));
        }
        let mut routing = json!({ "host": project.host, "provider": project.api.kind() });
        if let Some(fields) = identity.as_object() {
            for (key, value) in fields {
                routing[key] = value.clone();
            }
        }
        routing["projectTitle"] = json!(project.title());
        routing["workspaceRoot"] = json!(project.workspace_root());
        Ok(routing)
    }

    /// `summaryUncached`.
    pub(super) fn summary_uncached(&self, input: Value) -> BoxFuture<'static, Read<Value>> {
        let service = self.clone();
        Box::pin(async move {
            let project = service.require_project(&input).await?;
            let method = if project
                .api
                .supports(ProviderMethod::GetChangeRequestSummary)
            {
                ProviderMethod::GetChangeRequestSummary
            } else {
                ProviderMethod::GetChangeRequest
            };
            let request = project.change_request_ref(&input);
            let (value, observed_at) = service
                .observe_read(service.ask(&project, method, request, "summary"))
                .await?;
            Ok(to_summary(&project, &value, observed_at, false))
        })
    }
}

#[cfg(test)]
#[path = "read_repository_tests.rs"]
mod read_repository_tests;
