//! Port of `packages/source-control-azure-devops/src/server/AzureDevOpsPullRequestProvider.ts`.
//!
//! `PullRequestProviderApi` in Rust is synchronous and the CLI is not, so, as for the other
//! hosts, the operations are inherent methods.

// The error carries the whole TS error value.
#![allow(clippy::result_large_err)]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::{StreamExt, TryStreamExt};
use indexmap::IndexMap;
use ortres_shared::js_text::js_trim;
use tokio::sync::{Semaphore, watch};

use super::{
    AzureDevOpsIterationChanges, AzureDevOpsPullRequestCli, AzureDevOpsPullRequestCliError,
    ListPullRequestsInput, LocatedPullRequestInput, PullRequestListState, ReadBlobsInput,
    ReadItemContentInput, RunPullRequestActionInput, SetPullRequestReviewersInput,
    UpdatePullRequestInput,
};
use crate::forge::source_control_azure_devops::server_azure_dev_ops_cli::AzureDevOpsCliError;
use crate::forge::source_control_azure_devops::server_azure_dev_ops_pull_request_json::decode_pull_request_list_json::{
    AzureDevOpsChangeEntry, AzureDevOpsItemContent, AzureDevOpsIteration,
    AzureDevOpsPolicyChecks, WAITING_FOR_APPROVAL,
};
use crate::forge::source_control_azure_devops::server_azure_dev_ops_pull_request_json::{
    self as azure_json, AzureDevOpsPullRequest, AzureDevOpsRepositoryLocation,
};
use crate::server_azure_dev_ops_diff::{
    self as diff, AzureDevOpsDiffCursor, AzureDevOpsFileTexts, MAX_DIFF_SLICE_BYTES,
    MAX_DIFF_SLICE_EDITS, MAX_DIFF_SLICE_FILES, MAX_FILE_DIFF_EDITS, azure_dev_ops_file_patch,
    azure_dev_ops_unreadable_file_patch, byte_length, format_azure_dev_ops_diff_cursor,
    parse_azure_dev_ops_diff_cursor,
};
use crate::server_pull_request_checks::rollup_check_statuses;
use crate::server_pull_request_provider::provider_diff_file_contents::{
    ProviderDiffFileContents, ProviderFileRevisions, ProviderRepositoryRef, PullRequestAction,
    PullRequestCapabilities, PullRequestChecks, PullRequestEditCapabilities,
    PullRequestInvolvement, PullRequestListFilters, PullRequestMergeMethod, PullRequestPreview,
    PullRequestReferenceSigil, PullRequestReviewCapabilities, PullRequestReviewerCapabilities,
    UnavailableRequirement,
};
use crate::server_pull_request_provider::{
    ProviderChangeRequest, ProviderChangeRequestActivity, ProviderChangeRequestDetail,
    ProviderChangeRequestPage, ProviderChangeRequestSummary, ProviderDiffSlice,
    ProviderListCursor, PullRequestActor, PullRequestLabel,
    PullRequestMergeCapabilities, PullRequestProviderError, PullRequestViewerPermissions,
};

const KIND: &str = "azure-devops";
/// A file the blob batch missed pays for two Python startups.
const DIFF_FILE_CONCURRENCY: usize = 4;
/// Readers share a spawn budget across requests.
pub const MAX_DIFF_SPAWNS: usize = 2 * DIFF_FILE_CONCURRENCY;
pub const LOCATION_CACHE_CAPACITY: usize = 128;
/// A version's change list can run to thousands of paths.
const CHANGES_CACHE_CAPACITY: usize = 32;
/// Files whose contents one `az` run fetches. The run costs about the same for 10 blobs as for
/// 100, and a slice rarely spends this many before its budgets close it.
pub const BLOB_BATCH_FILES: usize = 100;

type Outcome<A> = Result<A, PullRequestProviderError>;
type CliOutcome<A> = Result<A, AzureDevOpsPullRequestCliError>;

/// Least recently used goes first.
fn remember<V: Clone>(cache: &mut IndexMap<String, V>, capacity: usize, key: &str, value: V) -> V {
    cache.shift_remove(key);
    if cache.len() >= capacity {
        cache.shift_remove_index(0);
    }
    cache.insert(key.to_owned(), value.clone());
    value
}

fn recall<V: Clone>(cache: &mut IndexMap<String, V>, key: &str) -> Option<V> {
    let held = cache.shift_remove(key)?;
    cache.insert(key.to_owned(), held.clone());
    Some(held)
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The blobs a file's two sides need, as the change list names them.
fn blob_ids_of(change: &AzureDevOpsChangeEntry) -> Vec<String> {
    let mut ids = Vec::new();
    if change.change_kind != "new" {
        ids.extend(change.original_object_id.clone());
    }
    if change.change_kind != "deleted" {
        ids.extend(change.object_id.clone());
    }
    ids
}

/// `CAPABILITIES`; the actions are `definition.changeRequestActions`, in its order.
pub fn capabilities() -> PullRequestCapabilities {
    use PullRequestAction::*;
    PullRequestCapabilities {
        diff: true,
        comment: false,
        actions: vec![
            Merge,
            Ready,
            Draft,
            Close,
            Reopen,
            EnableAutoMerge,
            DisableAutoMerge,
        ],
        // Azure has no rebase strategy.
        merge_methods: vec![
            PullRequestMergeMethod::Merge,
            PullRequestMergeMethod::Squash,
        ],
        delete_branch: None,
        update_methods: None,
        // `az repos pr list` has no text filter.
        search: false,
        reactions: Some(false),
        // Azure's viewed marks use an undocumented endpoint and are invalidated by each push.
        viewed_files: Some("environment".to_owned()),
        review: PullRequestReviewCapabilities {
            inline_comment: false,
            range_comment: None,
            reply: false,
            resolve: false,
            verdicts: Vec::new(),
        },
        // Reviewer candidates require separate identity/graph APIs and permissions.
        reviewers: PullRequestReviewerCapabilities {
            request: true,
            list_candidates: false,
            search_candidates: Some(false),
        },
        edit: Some(PullRequestEditCapabilities {
            change_request: true,
            comment: false,
            maintainer_edits: None,
        }),
        stacks: None,
        stack_actions: None,
        stack_auto_merge: None,
        labels: None,
        mentions: Some(false),
        reference_sigils: Some(Vec::<PullRequestReferenceSigil>::new()),
        checks_always_report: None,
        withheld_file_diff: None,
    }
}

/// `UNAVAILABLE_REQUIREMENT`.
pub fn unavailable_requirement() -> UnavailableRequirement {
    UnavailableRequirement {
        missing: Some("Azure CLI (`az`) with the Azure DevOps extension is required. Install `az`, then run `az extension add --name azure-devops`.".to_owned()),
        unauthenticated: Some("Azure CLI is not signed in. Run `az login` and retry.".to_owned()),
    }
}

/// `AZURE_DEVOPS_VIEWER_PERMISSIONS`. Azure states no permission anywhere `az repos pr show` or
/// `az repos pr list` reach, so everything it can do is offered.
pub fn viewer_permissions() -> PullRequestViewerPermissions {
    let actions = [
        "merge",
        "ready",
        "draft",
        "close",
        "reopen",
        "enable-auto-merge",
        "disable-auto-merge",
    ];
    PullRequestViewerPermissions {
        stack_rebase: None,
        actions: actions.map(str::to_owned).to_vec(),
        comment: false,
        resolve: false,
        verdicts: Vec::new(),
        request_reviewers: true,
        update_methods: None,
        labels: None,
        edit_change_request: None,
        maintainer_edits: None,
    }
}

fn provider_error(operation: &str, reason: &str, detail: String) -> PullRequestProviderError {
    PullRequestProviderError {
        provider: KIND.to_owned(),
        operation: operation.to_owned(),
        reason: reason.to_owned(),
        detail,
        retry_at: None,
        access_hint: None,
        cause: None,
    }
}

fn fail(operation: &str) -> impl Fn(AzureDevOpsPullRequestCliError) -> PullRequestProviderError {
    move |error| {
        use AzureDevOpsPullRequestCliError::Cli;
        let reason = match &error {
            Cli(AzureDevOpsCliError::Unavailable(_)) => "missing-tool",
            Cli(AzureDevOpsCliError::Authentication(_)) => "unauthenticated",
            Cli(AzureDevOpsCliError::RateLimit(_)) => "rate-limited",
            Cli(AzureDevOpsCliError::NotFound(_)) => "not-found",
            _ => "failed",
        };
        PullRequestProviderError {
            cause: Some(error.message()),
            ..provider_error(operation, reason, error.detail())
        }
    }
}

fn unsupported<A>(operation: &str) -> Outcome<A> {
    Err(provider_error(
        operation,
        "failed",
        "Azure DevOps reviews cannot be written from here yet.".to_owned(),
    ))
}

/// The failures that are about one file or one batch; auth, rate-limit and other CLI failures
/// must reach the caller.
fn skippable(error: &AzureDevOpsPullRequestCliError) -> bool {
    use AzureDevOpsPullRequestCliError::{Cli, Read};
    matches!(
        error,
        Cli(AzureDevOpsCliError::NotFound(_) | AzureDevOpsCliError::CommandFailed(_)) | Read { .. }
    )
}

fn actor(actor: azure_json::PullRequestActor) -> PullRequestActor {
    PullRequestActor {
        is_bot: None,
        login: actor.login,
        name: actor.name,
        avatar_url: actor.avatar_url,
    }
}

fn label(label: azure_json::PullRequestLabel) -> PullRequestLabel {
    PullRequestLabel {
        name: label.name,
        color: label.color,
        description: None,
    }
}

fn when(state: &str, wanted: &str, closed_at: &Option<String>) -> Option<String> {
    closed_at.clone().filter(|_| state == wanted)
}

fn change_request(pr: &AzureDevOpsPullRequest) -> ProviderChangeRequest {
    ProviderChangeRequest {
        stack: None,
        number: pr.number,
        title: pr.title.clone(),
        url: pr.url.clone(),
        author: pr.author.clone().map(actor),
        head_branch: pr.head_branch.clone(),
        head_repository_name_with_owner: None,
        base_branch: pr.base_branch.clone(),
        state: pr.state.clone(),
        is_draft: pr.is_draft,
        mergeability: pr.mergeability.clone(),
        rebase_required: None,
        // Azure omits line counts; computing them requires both sides of every file.
        additions: 0,
        deletions: 0,
        created_at: pr.created_at.clone(),
        closed_at: when(&pr.state, "closed", &pr.closed_at),
        merged_at: when(&pr.state, "merged", &pr.closed_at),
        updated_at: pr.updated_at.clone(),
        review_request_logins: pr.review_request_logins.clone(),
        assignees: None,
        labels: pr.labels.iter().cloned().map(label).collect(),
        review_decision: None,
        checks_state: None,
        visibility: None,
    }
}

fn summary(pr: &AzureDevOpsPullRequest) -> ProviderChangeRequestSummary {
    ProviderChangeRequestSummary {
        number: pr.number,
        title: pr.title.clone(),
        url: pr.url.clone(),
        head_branch: pr.head_branch.clone(),
        base_branch: pr.base_branch.clone(),
        state: pr.state.clone(),
        is_draft: Some(pr.is_draft),
        closed_at: when(&pr.state, "closed", &pr.closed_at),
        merged_at: when(&pr.state, "merged", &pr.closed_at),
        updated_at: pr.updated_at.clone(),
        author: pr.author.clone().map(actor),
        additions: None,
        deletions: None,
        changed_files: None,
        review_decision: None,
        checks_state: None,
        mergeability: Some(pr.mergeability.clone()),
        rebase_required: None,
        stack: None,
        head_sha: None,
        auto_merge_enabled: None,
        merge_queue: None,
        auto_merge_method: None,
    }
}

/// `resolvePullRequestAuthorFilter` from the contracts, which `ortres-types` does not carry.
fn resolve_pull_request_author_filter(author: &str, viewer: &str) -> String {
    let trimmed = js_trim(author);
    let is_me = trimmed.eq_ignore_ascii_case("me") || trimmed.eq_ignore_ascii_case("@me");
    if !is_me || js_trim(viewer).is_empty() {
        trimmed.to_owned()
    } else {
        viewer.to_owned()
    }
}

/// The input of `listChangeRequests`.
#[derive(Debug, Clone)]
pub struct ListChangeRequestsInput {
    pub repository: ProviderRepositoryRef,
    pub state: PullRequestListState,
    pub involvement: PullRequestInvolvement,
    pub viewer: String,
    pub limit: usize,
    pub cursor: Option<ProviderListCursor>,
    pub filters: Option<PullRequestListFilters>,
}

type Location = Option<AzureDevOpsRepositoryLocation>;
/// Unset while the read runs; then its location, or `Err` where it failed.
type Pending = watch::Receiver<Option<Result<Location, ()>>>;

/// Takes a finished, failed or abandoned read off the list of running ones.
struct Running<'a> {
    pending: &'a Mutex<HashMap<String, Pending>>,
    key: String,
    own: Pending,
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        let mut pending = locked(self.pending);
        if pending
            .get(&self.key)
            .is_some_and(|held| held.same_channel(&self.own))
        {
            pending.remove(&self.key);
        }
    }
}

struct DiffScope {
    location: AzureDevOpsRepositoryLocation,
    iterations: Arc<Vec<AzureDevOpsIteration>>,
}

pub struct AzureDevOpsPullRequestProvider {
    cli: Arc<dyn AzureDevOpsPullRequestCli>,
    diff_spawns: Semaphore,
    /// PR locations are immutable; every pull request read records one.
    locations: Mutex<IndexMap<String, AzureDevOpsRepositoryLocation>>,
    /// A pushed iteration never changes, so neither do its commits nor its change list.
    known_iterations: Mutex<IndexMap<String, Arc<Vec<AzureDevOpsIteration>>>>,
    iteration_changes: Mutex<IndexMap<String, Arc<AzureDevOpsIterationChanges>>>,
    /// Reads still running, so a location lookup joins one instead of spawning its own `az`.
    pending_locations: Mutex<HashMap<String, Pending>>,
}

fn empty_item() -> AzureDevOpsItemContent {
    AzureDevOpsItemContent {
        contents: String::new(),
        is_binary: false,
    }
}

fn texts_of(old: &AzureDevOpsItemContent, new: &AzureDevOpsItemContent) -> AzureDevOpsFileTexts {
    AzureDevOpsFileTexts {
        old_contents: old.contents.clone(),
        new_contents: new.contents.clone(),
        // Encoded bytes cannot identify binaries; trust Azure's metadata.
        binary: old.is_binary || new.is_binary,
    }
}

fn from_blobs(
    blobs: &IndexMap<String, AzureDevOpsItemContent>,
    change: &AzureDevOpsChangeEntry,
) -> Option<AzureDevOpsFileTexts> {
    let side = |id: &Option<String>| blobs.get(&id.as_ref()?.to_lowercase()).cloned();
    let old = if change.change_kind == "new" {
        empty_item()
    } else {
        side(&change.original_object_id)?
    };
    let new = if change.change_kind == "deleted" {
        empty_item()
    } else {
        side(&change.object_id)?
    };
    Some(texts_of(&old, &new))
}

/// A file's two sides as `readTexts` needs them named.
struct Sides<'a> {
    kind: &'a str,
    path: &'a str,
    old_path: &'a str,
}

impl AzureDevOpsPullRequestProvider {
    /// `make`.
    pub fn make(cli: Arc<dyn AzureDevOpsPullRequestCli>) -> Self {
        Self {
            cli,
            diff_spawns: Semaphore::new(MAX_DIFF_SPAWNS),
            locations: Mutex::default(),
            known_iterations: Mutex::default(),
            iteration_changes: Mutex::default(),
            pending_locations: Mutex::default(),
        }
    }

    /// The bare repository name repeats across an organization; the project path does not.
    pub fn repository_key(&self, canonical_key: &str) -> String {
        canonical_key.to_owned()
    }

    async fn item_content(
        &self,
        input: ReadItemContentInput,
    ) -> CliOutcome<AzureDevOpsItemContent> {
        // The semaphore is never closed.
        let _permit = self.diff_spawns.acquire().await.ok();
        self.cli.read_item_content(input).await
    }

    async fn blobs(
        &self,
        input: ReadBlobsInput,
    ) -> CliOutcome<IndexMap<String, AzureDevOpsItemContent>> {
        let _permit = self.diff_spawns.acquire().await.ok();
        self.cli.read_blobs(input).await
    }

    async fn read_pull_request(
        &self,
        cwd: &str,
        number: i64,
    ) -> CliOutcome<AzureDevOpsPullRequest> {
        let key = format!("{cwd} {number}");
        let (done, waiting) = watch::channel(None);
        locked(&self.pending_locations).insert(key.clone(), waiting.clone());
        let running = Running {
            pending: &self.pending_locations,
            key: key.clone(),
            own: waiting,
        };
        let read = self.cli.get_pull_request(cwd.to_owned(), number).await;
        if let Ok(AzureDevOpsPullRequest {
            location: Some(location),
            ..
        }) = &read
        {
            remember(
                &mut locked(&self.locations),
                LOCATION_CACHE_CAPACITY,
                &key,
                location.clone(),
            );
        }
        drop(running);
        done.send_replace(Some(
            read.as_ref().map(|pr| pr.location.clone()).map_err(drop),
        ));
        read
    }

    async fn location_of(&self, cwd: &str, number: i64) -> CliOutcome<Location> {
        let key = format!("{cwd} {number}");
        if let Some(held) = recall(&mut locked(&self.locations), &key) {
            return Ok(Some(held));
        }
        let pending = locked(&self.pending_locations).get(&key).cloned();
        if let Some(mut pending) = pending
            && let Ok(done) = pending.wait_for(Option::is_some).await
            && let Some(Ok(location)) = done.as_ref()
        {
            return Ok(location.clone());
        }
        // A read that failed or was interrupted under another request is retried here.
        Ok(self.read_pull_request(cwd, number).await?.location)
    }

    async fn read_checks(
        &self,
        cwd: &str,
        pr: &AzureDevOpsPullRequest,
    ) -> CliOutcome<AzureDevOpsPolicyChecks> {
        self.cli
            .list_policy_checks(cwd.to_owned(), pr.number, pr.is_draft)
            .await
    }

    /// A later slice names its iteration, which the list it was cut from already holds.
    async fn diff_scope(
        &self,
        cwd: &str,
        number: i64,
        iteration_id: Option<i64>,
    ) -> CliOutcome<Option<DiffScope>> {
        let Some(location) = self.location_of(cwd, number).await? else {
            return Ok(None);
        };
        let key = format!("{cwd} {number}");
        let held = recall(&mut locked(&self.known_iterations), &key);
        if let (Some(wanted), Some(iterations)) = (iteration_id, held)
            && iterations.iter().any(|iteration| iteration.id == wanted)
        {
            return Ok(Some(DiffScope {
                location,
                iterations,
            }));
        }
        let listed = self
            .cli
            .list_iterations(LocatedPullRequestInput {
                cwd: cwd.to_owned(),
                location: location.clone(),
                number,
            })
            .await?;
        let iterations = remember(
            &mut locked(&self.known_iterations),
            LOCATION_CACHE_CAPACITY,
            &key,
            Arc::new(listed),
        );
        Ok(Some(DiffScope {
            location,
            iterations,
        }))
    }

    async fn changes_of(
        &self,
        input: LocatedPullRequestInput,
        iteration_id: i64,
    ) -> CliOutcome<Arc<AzureDevOpsIterationChanges>> {
        let key = format!("{} {} {iteration_id}", input.cwd, input.number);
        if let Some(held) = recall(&mut locked(&self.iteration_changes), &key) {
            return Ok(held);
        }
        let listed = self.cli.list_iteration_changes(input, iteration_id).await?;
        Ok(remember(
            &mut locked(&self.iteration_changes),
            CHANGES_CACHE_CAPACITY,
            &key,
            Arc::new(listed),
        ))
    }

    async fn latest_changes(
        &self,
        cwd: &str,
        location: &AzureDevOpsRepositoryLocation,
        number: i64,
        iterations: &[AzureDevOpsIteration],
    ) -> CliOutcome<Arc<AzureDevOpsIterationChanges>> {
        let Some(latest) = iterations.last() else {
            return Ok(Arc::new(AzureDevOpsIterationChanges {
                changes: Vec::new(),
                truncated: false,
            }));
        };
        let input = LocatedPullRequestInput {
            cwd: cwd.to_owned(),
            location: location.clone(),
            number,
        };
        self.changes_of(input, latest.id).await
    }

    /// Azure fails reads of absent files.
    async fn read_texts(
        &self,
        cwd: &str,
        location: &AzureDevOpsRepositoryLocation,
        iteration: &AzureDevOpsIteration,
        sides: Sides<'_>,
    ) -> CliOutcome<AzureDevOpsFileTexts> {
        let side = |absent: bool, path: &str, commit: &str| {
            let input = (!absent).then(|| ReadItemContentInput {
                cwd: cwd.to_owned(),
                location: location.clone(),
                path: path.to_owned(),
                commit: commit.to_owned(),
            });
            async move {
                match input {
                    None => Ok(empty_item()),
                    Some(input) => self.item_content(input).await,
                }
            }
        };
        let (old, new) = futures::try_join!(
            side(
                sides.kind == "new",
                sides.old_path,
                &iteration.merge_base_commit
            ),
            side(sides.kind == "deleted", sides.path, &iteration.head_commit),
        )?;
        Ok(texts_of(&old, &new))
    }

    /// One file of a slice: `None` where the host would not hand it over.
    async fn file_texts(
        &self,
        cwd: &str,
        scope: &DiffScope,
        iteration: &AzureDevOpsIteration,
        blobs: &IndexMap<String, AzureDevOpsItemContent>,
        change: &AzureDevOpsChangeEntry,
    ) -> CliOutcome<Option<AzureDevOpsFileTexts>> {
        if let Some(held) = from_blobs(blobs, change) {
            return Ok(Some(held));
        }
        let sides = Sides {
            kind: change.change_kind,
            path: &change.path,
            old_path: &change.old_path,
        };
        match self
            .read_texts(cwd, &scope.location, iteration, sides)
            .await
        {
            Ok(texts) => Ok(Some(texts)),
            Err(error) if skippable(&error) => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub async fn get_viewer(&self, cwd: &str) -> Outcome<String> {
        self.cli
            .get_viewer(cwd.to_owned())
            .await
            .map_err(fail("getViewer"))
    }

    pub async fn list_change_requests(
        &self,
        input: &ListChangeRequestsInput,
    ) -> Outcome<ProviderChangeRequestPage> {
        let author = input
            .filters
            .as_ref()
            .and_then(|filters| filters.author.as_deref())
            .map(|author| resolve_pull_request_author_filter(author, &input.viewer));
        let batch = self
            .cli
            .list_pull_requests(ListPullRequestsInput {
                cwd: input.repository.cwd.clone(),
                repository: input.repository.repository.clone(),
                state: input.state,
                involvement: input.involvement,
                viewer: input.viewer.clone(),
                limit: input.limit,
                author,
                cursor: input.cursor.clone(),
            })
            .await
            .map_err(fail("listChangeRequests"))?;
        Ok(ProviderChangeRequestPage {
            items: batch.items.iter().map(change_request).collect(),
            truncated: batch.truncated,
            cursor_advance: Some(i64::try_from(batch.cursor_advance).unwrap_or(i64::MAX)),
            resume_after: None,
            // Azure's ordering is stable across offset-based pages.
            continues: true,
        })
    }

    /// The preview's `projectId` and `repository` are the service's to fill in.
    pub async fn get_change_request_preview(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Outcome<PullRequestPreview> {
        let pr = self
            .read_pull_request(&input.cwd, number)
            .await
            .map_err(fail("getChangeRequestPreview"))?;
        Ok(PullRequestPreview {
            project_id: String::new(),
            repository: input.repository.clone(),
            number: pr.number,
            title: pr.title,
            url: pr.url,
            author: pr.author.map(actor),
            state: pr.state,
            is_draft: pr.is_draft,
            created_at: pr.created_at,
            updated_at: None,
            observed_at: None,
        })
    }

    pub async fn get_change_request_checks(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Outcome<PullRequestChecks> {
        let failed = fail("getChangeRequestChecks");
        let pr = self
            .read_pull_request(&input.cwd, number)
            .await
            .map_err(&failed)?;
        let checks = self.read_checks(&input.cwd, &pr).await.map_err(&failed)?;
        Ok(PullRequestChecks {
            observed_at: None,
            state: pr.state,
            checks: checks.checks,
        })
    }

    /// The second value is `checksState` as TS states it, which the shared summary cannot:
    /// `None` keeps the last known state, `Some(None)` says no checks exist.
    pub async fn get_change_request_summary(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Outcome<(ProviderChangeRequestSummary, Option<Option<String>>)> {
        let pr = self
            .read_pull_request(&input.cwd, number)
            .await
            .map_err(fail("getChangeRequestSummary"))?;
        let read = self.read_checks(&input.cwd, &pr).await.ok();
        let checks_state = read.as_ref().map(|read| {
            let statuses: Vec<String> = read
                .checks
                .iter()
                .map(|check| check.status.clone())
                .collect();
            rollup_check_statuses(&statuses)
        });
        let mut summary = summary(&pr);
        if read.as_ref().is_some_and(|read| read.waiting_for_approval)
            && summary.mergeability.as_deref() != Some("conflicting")
        {
            summary.mergeability = Some(WAITING_FOR_APPROVAL.to_owned());
        }
        let summary = ProviderChangeRequestSummary {
            checks_state: checks_state.clone().flatten(),
            ..summary
        };
        Ok((summary, checks_state))
    }

    pub async fn get_change_request(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Outcome<ProviderChangeRequestDetail> {
        let cwd = input.cwd.as_str();
        let pr = self
            .read_pull_request(cwd, number)
            .await
            .map_err(fail("getChangeRequest"))?;
        let located = pr.location.clone().map(|location| LocatedPullRequestInput {
            cwd: cwd.to_owned(),
            location,
            number,
        });
        let iterations = match &located {
            None => Vec::new(),
            Some(located) => self
                .cli
                .list_iterations(located.clone())
                .await
                .unwrap_or_default(),
        };
        // The trial merge's lastMergeSourceCommit can lag behind a new source push.
        let head_sha = iterations.last().map(|latest| latest.head_commit.clone());
        let changed_files = match &pr.location {
            None => 0,
            Some(location) => self
                .latest_changes(cwd, location, number, &iterations)
                .await
                .map_or(0, |listed| listed.changes.len()),
        };
        let read = self.read_checks(cwd, &pr).await.unwrap_or_default();
        let base = change_request(&pr);
        let mergeability = if read.waiting_for_approval && base.mergeability != "conflicting" {
            WAITING_FOR_APPROVAL.to_owned()
        } else {
            base.mergeability
        };
        let labels = match located {
            None => base.labels,
            Some(located) => match self.cli.list_labels(located).await {
                Ok(labels) => labels.into_iter().map(label).collect(),
                Err(_) => base.labels,
            },
        };
        Ok(ProviderChangeRequestDetail {
            stack: None,
            number: base.number,
            title: base.title,
            url: base.url,
            author: base.author,
            head_branch: base.head_branch,
            head_repository_name_with_owner: None,
            base_branch: base.base_branch,
            state: base.state,
            is_draft: base.is_draft,
            mergeability,
            rebase_required: None,
            additions: 0,
            deletions: 0,
            created_at: base.created_at,
            updated_at: base.updated_at,
            review_request_logins: base.review_request_logins,
            labels,
            review_decision: None,
            checks_state: None,
            visibility: None,
            maintainer_can_modify: None,
            head_sha,
            body: pr.body.clone(),
            changed_files: i64::try_from(changed_files).unwrap_or(i64::MAX),
            merged_at: base.merged_at,
            merge_commit_sha: None,
            merged_by: None,
            closed_at: base.closed_at,
            reviewers: pr.reviewers.iter().cloned().map(actor).collect(),
            checks: read.checks,
            merge_capabilities: PullRequestMergeCapabilities {
                merge: true,
                squash: true,
                rebase: false,
                fast_forward: None,
                merge_trains_enabled: None,
            },
            viewer_permissions: viewer_permissions(),
            base_comparison: None,
            behind_by: None,
            auto_merge_enabled: Some(pr.auto_merge_enabled),
            merge_queue: None,
            auto_merge_method: pr.auto_merge_method.clone(),
            unresolved_threads_block_merge: None,
            workflow_approvals_required: None,
            merge_queue_removal: None,
        })
    }

    pub async fn get_change_request_activity(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Outcome<ProviderChangeRequestActivity> {
        let location = self
            .location_of(&input.cwd, number)
            .await
            .map_err(fail("getChangeRequestActivity"))?;
        let (comments, truncated) = match location {
            None => (Vec::new(), true),
            Some(location) => {
                let located = LocatedPullRequestInput {
                    cwd: input.cwd.clone(),
                    location,
                    number,
                };
                match self.cli.list_threads(located).await {
                    Ok(comments) => (comments, false),
                    Err(_) => (Vec::new(), true),
                }
            }
        };
        Ok(ProviderChangeRequestActivity {
            author: None,
            reviewers: None,
            comment_count: i64::try_from(comments.len()).unwrap_or(i64::MAX),
            comments,
            comments_truncated: truncated,
            review_threads_truncated: None,
            review_threads: Vec::new(),
            overview_threads: None,
            commits: Vec::new(),
            reactions: None,
        })
    }

    pub fn get_viewer_permissions(&self) -> PullRequestViewerPermissions {
        viewer_permissions()
    }

    /// `getDiff`. There is no `commit`: Azure states no commit list on a pull request, so the
    /// Code tab always asks for the whole change.
    pub async fn get_diff(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        cursor: Option<&str>,
    ) -> Outcome<ProviderDiffSlice> {
        self.diff_slice(&input.cwd, number, cursor)
            .await
            .map_err(fail("getDiff"))
    }

    async fn diff_slice(
        &self,
        cwd: &str,
        number: i64,
        cursor: Option<&str>,
    ) -> CliOutcome<ProviderDiffSlice> {
        let empty = ProviderDiffSlice {
            patch: String::new(),
            truncated: false,
            next_cursor: None,
            omitted_file_stats: None,
            withheld_files_readable: None,
        };
        let cursor = parse_azure_dev_ops_diff_cursor(cursor);
        let wanted = cursor.map(|cursor| cursor.iteration_id);
        let Some(scope) = self.diff_scope(cwd, number, wanted).await? else {
            return Ok(empty);
        };
        let iteration = match wanted {
            None => scope.iterations.last(),
            Some(wanted) => scope.iterations.iter().find(|it| it.id == wanted),
        };
        let Some(iteration) = iteration else {
            return Ok(empty);
        };
        let located = LocatedPullRequestInput {
            cwd: cwd.to_owned(),
            location: scope.location.clone(),
            number,
        };
        let listed = self.changes_of(located, iteration.id).await?;
        let changes = &listed.changes;

        let mut sections: Vec<String> = Vec::new();
        let mut truncated = listed.truncated;
        let mut bytes = 0_usize;
        let mut edits = 0_usize;
        let mut index = cursor.map_or(0, |cursor| usize::try_from(cursor.file_index).unwrap_or(0));
        let mut full = false;
        let mut blobs = IndexMap::new();
        let mut blobs_until = index;
        while !full && index < changes.len() {
            if index >= blobs_until {
                blobs_until = index + BLOB_BATCH_FILES;
                let object_ids = changes[index..blobs_until.min(changes.len())]
                    .iter()
                    .flat_map(blob_ids_of)
                    .collect();
                blobs = match self
                    .blobs(ReadBlobsInput {
                        cwd: cwd.to_owned(),
                        location: scope.location.clone(),
                        object_ids,
                    })
                    .await
                {
                    Ok(blobs) => blobs,
                    // Per-file reads then answer, or fail, for each file.
                    Err(error) if skippable(&error) => IndexMap::new(),
                    Err(error) => return Err(error),
                };
            }
            // Prefetched files beyond the slice must be read again.
            let width = if sections.is_empty() {
                DIFF_FILE_CONCURRENCY
            } else {
                let admits = |left: usize, spent: usize| {
                    let each = (spent as f64 / sections.len() as f64).max(1.0);
                    (left as f64 / each).ceil() as usize
                };
                DIFF_FILE_CONCURRENCY
                    .min(MAX_DIFF_SLICE_FILES.saturating_sub(sections.len()))
                    .min(admits(MAX_DIFF_SLICE_BYTES.saturating_sub(bytes), bytes))
                    .min(admits(
                        MAX_DIFF_SLICE_EDITS.saturating_sub(MAX_FILE_DIFF_EDITS + edits),
                        edits,
                    ))
                    .max(1)
            };
            let end = (index + width).min(blobs_until).min(changes.len());
            let reads = changes[index..end]
                .iter()
                .map(|change| self.file_texts(cwd, &scope, iteration, &blobs, change))
                .collect::<Vec<_>>();
            let read = in_order(reads, DIFF_FILE_CONCURRENCY).await?;
            for (change, texts) in changes[index..end].iter().zip(read) {
                // Synchronous diffs need yields to let other server work run.
                tokio::task::yield_now().await;
                let entry = diff::AzureDevOpsChangeEntry {
                    path: change.path.clone(),
                    old_path: change.old_path.clone(),
                    change_kind: change.change_kind.to_owned(),
                };
                let file = match texts {
                    None => azure_dev_ops_unreadable_file_patch(&entry),
                    Some(texts) => azure_dev_ops_file_patch(&entry, &texts),
                };
                bytes += byte_length(&file.section);
                sections.push(file.section);
                edits += file.edits;
                truncated = truncated || file.truncated;
                index += 1;
                // Add a file before checking budgets so oversized files cannot stall the cursor.
                if bytes >= MAX_DIFF_SLICE_BYTES
                    || edits + MAX_FILE_DIFF_EDITS > MAX_DIFF_SLICE_EDITS
                    || sections.len() >= MAX_DIFF_SLICE_FILES
                    || file.abandoned
                {
                    full = true;
                    break;
                }
            }
        }
        let next_cursor = (index < changes.len()).then(|| {
            format_azure_dev_ops_diff_cursor(&AzureDevOpsDiffCursor {
                iteration_id: iteration.id,
                file_index: i64::try_from(index).unwrap_or(i64::MAX),
            })
        });
        Ok(ProviderDiffSlice {
            patch: sections.concat(),
            truncated,
            next_cursor,
            ..empty
        })
    }

    pub async fn get_diff_file_contents(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        change_type: &str,
        old_path: &str,
        new_path: &str,
    ) -> Outcome<ProviderDiffFileContents> {
        let failed = fail("getDiffFileContents");
        let scope = self
            .diff_scope(&input.cwd, number, None)
            .await
            .map_err(&failed)?;
        let found = scope
            .as_ref()
            .and_then(|scope| Some((scope, scope.iterations.last()?)));
        let Some((scope, iteration)) = found else {
            return Ok(ProviderDiffFileContents {
                old_contents: String::new(),
                new_contents: String::new(),
            });
        };
        let sides = Sides {
            kind: change_type,
            path: new_path,
            old_path,
        };
        let texts = self
            .read_texts(&input.cwd, &scope.location, iteration, sides)
            .await
            .map_err(&failed)?;
        Ok(ProviderDiffFileContents {
            old_contents: texts.old_contents,
            new_contents: texts.new_contents,
        })
    }

    /// A path the change does not carry is at the empty revision, which is where a file the pull
    /// request deletes sits. When the change was too long to follow to its end, those paths are
    /// left out instead: reporting them as deleted would clear a file nobody has read.
    pub async fn get_file_revisions(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        paths: &[String],
    ) -> Outcome<ProviderFileRevisions> {
        let failed = fail("getFileRevisions");
        let mut revisions = BTreeMap::new();
        let answer = |revisions| ProviderFileRevisions {
            revisions,
            complete: None,
        };
        if paths.is_empty() {
            return Ok(answer(revisions));
        }
        let scope = self
            .diff_scope(&input.cwd, number, None)
            .await
            .map_err(&failed)?;
        let Some(scope) = scope else {
            return Ok(answer(revisions));
        };
        let listed = self
            .latest_changes(&input.cwd, &scope.location, number, &scope.iterations)
            .await
            .map_err(&failed)?;
        let marked: HashSet<&str> = paths.iter().map(String::as_str).collect();
        for change in &listed.changes {
            if marked.contains(change.path.as_str())
                && let Some(object_id) = &change.object_id
            {
                revisions.insert(change.path.clone(), object_id.clone());
            }
        }
        if !listed.truncated {
            for path in paths {
                revisions.entry(path.clone()).or_default();
            }
        }
        Ok(answer(revisions))
    }

    pub async fn run_action(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        action: PullRequestAction,
        merge_method: Option<PullRequestMergeMethod>,
    ) -> Outcome<Option<ProviderChangeRequestSummary>> {
        let left = self
            .cli
            .run_pull_request_action(RunPullRequestActionInput {
                cwd: input.cwd.clone(),
                number,
                action,
                merge_method,
            })
            .await
            .map_err(fail("runAction"))?;
        Ok(left.map(|pr| ProviderChangeRequestSummary {
            auto_merge_enabled: Some(pr.auto_merge_enabled),
            merge_queue: None,
            auto_merge_method: pr.auto_merge_method.clone(),
            ..summary(&pr)
        }))
    }

    pub async fn update_change_request(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        title: Option<&str>,
        body: Option<&str>,
    ) -> Outcome<()> {
        self.cli
            .update_pull_request(UpdatePullRequestInput {
                cwd: input.cwd.clone(),
                number,
                title: title.map(str::to_owned),
                body: body.map(str::to_owned),
            })
            .await
            .map_err(fail("updateChangeRequest"))
    }

    pub fn list_reviewer_candidates<A>(&self) -> Outcome<A> {
        Err(provider_error(
            "listReviewerCandidates",
            "failed",
            "Azure DevOps cannot say who may review a pull request.".to_owned(),
        ))
    }

    /// `reviewers` are the ids of the reviewers named.
    pub async fn set_reviewer_request(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        reviewers: Vec<String>,
        requested: bool,
    ) -> Outcome<()> {
        self.cli
            .set_pull_request_reviewers(SetPullRequestReviewersInput {
                cwd: input.cwd.clone(),
                number,
                reviewers,
                requested,
            })
            .await
            .map_err(fail("setReviewerRequest"))
    }

    pub fn comment(&self) -> Outcome<()> {
        unsupported("comment")
    }

    pub fn submit_review(&self) -> Outcome<()> {
        unsupported("submitReview")
    }

    pub fn reply_to_thread(&self) -> Outcome<()> {
        unsupported("replyToThread")
    }

    pub fn set_thread_resolution(&self) -> Outcome<()> {
        unsupported("setThreadResolution")
    }

    pub fn set_reaction(&self) -> Outcome<()> {
        unsupported("setReaction")
    }
}

/// `Effect.forEach` with a concurrency: answers in order, the first failure ends the rest.
async fn in_order<A, F: Future<Output = CliOutcome<A>>>(
    reads: Vec<F>,
    concurrency: usize,
) -> CliOutcome<Vec<A>> {
    // Gathered first: a closure inside the stream hides that the whole is `Send`.
    let numbered: Vec<_> = reads
        .into_iter()
        .enumerate()
        .map(|(index, read)| async move { read.await.map(|value| (index, value)) })
        .collect();
    let mut answers: Vec<(usize, A)> = futures::stream::iter(numbered)
        .buffer_unordered(concurrency)
        .try_collect()
        .await?;
    answers.sort_by_key(|(index, _)| *index);
    Ok(answers.into_iter().map(|(_, value)| value).collect())
}

#[cfg(test)]
#[path = "provider_tests.rs"]
mod tests;
