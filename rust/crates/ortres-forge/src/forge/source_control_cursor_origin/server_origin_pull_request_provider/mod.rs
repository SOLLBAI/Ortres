//! Port of `packages/source-control-cursor-origin/src/server/OriginPullRequestProvider.ts`,
//! lines 1-463 (part 1 of 2), plus `recover`, which that part calls. `avatar_cache` is part 2.
#![allow(dead_code)]
// The error carries the whole TS error value.
#![allow(clippy::result_large_err, clippy::type_complexity)]

use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::FutureExt;
use ortres_shared::js_text::js_trim;
use serde::de::DeserializeOwned;

use super::server_origin_cli::{
    OriginApiInput, OriginCli, OriginCliError, OriginCliErrorReason, encode_uri_component,
    origin_repository_path,
};
use super::server_origin_pull_requests::{
    OriginActor, OriginAvatars, OriginCheckRunList, OriginComment, OriginFileList, OriginGitRef,
    OriginMergeability, OriginPullRequest, OriginRepository, OriginThread, OriginVersion,
    PullRequestCheck, origin_actor, origin_check, origin_files_patch, origin_state,
    origin_updated_at, prepared_mergeability,
};
use crate::server_pull_request_provider::provider_diff_file_contents::{
    ProviderRepositoryRef, PullRequestAction, PullRequestCapabilities, PullRequestEditCapabilities,
    PullRequestMergeMethod, PullRequestReviewCapabilities, PullRequestReviewVerdict,
    PullRequestReviewerCapabilities,
};
use crate::server_pull_request_provider::{
    ProviderChangeRequest, PullRequestActor, PullRequestLabel, PullRequestProviderError,
    PullRequestReviewThread, PullRequestThreadComment, PullRequestViewerPermissions,
};

mod avatar_cache;
pub mod lookup_cache;

use lookup_cache::{Clock, LookupCache};

const KIND: &str = "cursor-origin";

/// `CAPABILITIES`.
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
        ],
        // Origin merges with a merge commit or a squash; it has no rebase merge.
        merge_methods: vec![
            PullRequestMergeMethod::Merge,
            PullRequestMergeMethod::Squash,
        ],
        search: false,
        reactions: Some(false),
        review: PullRequestReviewCapabilities {
            inline_comment: true,
            range_comment: None,
            reply: true,
            resolve: true,
            verdicts: vec![
                PullRequestReviewVerdict::Comment,
                PullRequestReviewVerdict::Approve,
                PullRequestReviewVerdict::RequestChanges,
            ],
        },
        // Origin can request reviewers, but lists no candidates to pick from.
        reviewers: PullRequestReviewerCapabilities {
            request: false,
            list_candidates: false,
            search_candidates: None,
        },
        edit: Some(PullRequestEditCapabilities {
            change_request: true,
            comment: true,
            maintainer_edits: None,
        }),
        viewed_files: None,
        update_methods: None,
        mentions: None,
        reference_sigils: None,
        labels: None,
        delete_branch: None,
        stacks: None,
        stack_actions: None,
        stack_auto_merge: None,
        checks_always_report: None,
        withheld_file_diff: None,
    }
}

/// `VIEWER_PERMISSIONS`. Origin reports no per-viewer permission on a pull request, so everything
/// the host can do is offered and Origin explains any refusal itself.
pub fn viewer_permissions() -> PullRequestViewerPermissions {
    PullRequestViewerPermissions {
        stack_rebase: None,
        actions: ["merge", "ready", "draft", "close", "reopen"]
            .map(str::to_owned)
            .to_vec(),
        comment: true,
        resolve: true,
        verdicts: ["comment", "approve", "request-changes"]
            .map(str::to_owned)
            .to_vec(),
        request_reviewers: false,
        update_methods: None,
        labels: None,
        edit_change_request: None,
        maintainer_edits: None,
    }
}

const PAGE_SIZE: usize = 100;
const EXPIRED_LIST_POSITION: &str = "listChangeRequests.resume";
/// Bounds each paged read, so one very long pull request cannot stall its detail.
const MAX_PAGES: usize = 10;
const MAX_LAST_SEEN: usize = 1024;

const SECOND_MS: i64 = 1_000;
const MINUTE_MS: i64 = 60 * SECOND_MS;
const HOUR_MS: i64 = 60 * MINUTE_MS;

pub fn unsupported(operation: &str, detail: &str) -> PullRequestProviderError {
    PullRequestProviderError {
        provider: KIND.to_owned(),
        operation: operation.to_owned(),
        reason: "failed".to_owned(),
        detail: detail.to_owned(),
        retry_at: None,
        access_hint: None,
        cause: None,
    }
}

/// `fail(operation)`.
pub fn fail(operation: &str, error: OriginCliError) -> PullRequestProviderError {
    let reason = match error.reason {
        OriginCliErrorReason::InvalidResponse => OriginCliErrorReason::Failed,
        reason => reason,
    };
    PullRequestProviderError {
        reason: reason.as_str().to_owned(),
        retry_at: error.retry_at,
        cause: Some(error.message()),
        ..unsupported(operation, &error.detail)
    }
}

/// `URLSearchParams.toString`.
pub(super) fn search_params(params: &[(&str, &str)]) -> String {
    reqwest::Url::parse_with_params(super::shared_definition::CURSOR_ORIGIN_WEB_BASE_URL, params)
        .ok()
        .and_then(|url| url.query().map(str::to_owned))
        .unwrap_or_default()
}

/// The text, unless it is missing or empty.
fn text(value: &Option<Option<String>>) -> Option<&str> {
    value.as_ref()?.as_deref().filter(|text| !text.is_empty())
}

fn trimmed(value: &Option<Option<String>>) -> Option<String> {
    let trimmed = js_trim(text(value)?);
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn actor(
    actor: &Option<Option<OriginActor>>,
    avatars: Option<&OriginAvatars>,
) -> Option<PullRequestActor> {
    let read = origin_actor(actor.as_ref()?.as_ref(), avatars)?;
    Some(PullRequestActor {
        is_bot: read.is_bot,
        login: read.login,
        name: read.name,
        avatar_url: read.avatar_url,
    })
}

pub fn to_provider_change_request(
    pull_request: &OriginPullRequest,
    avatars: Option<&OriginAvatars>,
) -> ProviderChangeRequest {
    let labels = pull_request.labels.iter().flatten().flatten();
    ProviderChangeRequest {
        stack: None,
        number: pull_request.number,
        title: pull_request.title.clone(),
        url: pull_request.web_url.clone(),
        author: actor(&pull_request.author, avatars),
        head_branch: pull_request.head.r#ref.clone(),
        head_repository_name_with_owner: None,
        base_branch: pull_request.base.r#ref.clone(),
        state: origin_state(pull_request).to_owned(),
        is_draft: pull_request.draft == Some(Some(true)),
        // A listing cannot afford the base comparison the detail makes, so it does not guess.
        mergeability: "unknown".to_owned(),
        rebase_required: None,
        additions: pull_request.additions.unwrap_or(0),
        deletions: pull_request.deletions.unwrap_or(0),
        created_at: trimmed(&pull_request.created_at)
            .unwrap_or_else(|| origin_updated_at(pull_request)),
        closed_at: trimmed(&pull_request.closed_at),
        merged_at: trimmed(&pull_request.merged_at),
        updated_at: origin_updated_at(pull_request),
        review_request_logins: Vec::new(),
        assignees: None,
        labels: labels
            .map(|label| PullRequestLabel {
                name: label.name.clone(),
                color: Some(
                    text(&label.color)
                        .map(|color| color.strip_prefix('#').unwrap_or(color))
                        .filter(|color| !color.is_empty())
                        .unwrap_or("888888")
                        .to_owned(),
                ),
                description: label.description.clone().flatten(),
            })
            .collect(),
        review_decision: None,
        checks_state: None,
        visibility: None,
    }
}

/// The comment's thread and the path it is on, when it is left on a file.
fn file_thread(comment: &OriginComment) -> Option<(&OriginThread, &str)> {
    let thread = comment.thread.as_ref()?.as_ref()?;
    Some((thread, text(&thread.path)?))
}

pub fn is_thread_comment(comment: &OriginComment) -> bool {
    file_thread(comment).is_some()
}

pub fn edited_at(comment: &OriginComment) -> Option<String> {
    text(&comment.updated_at)
        .filter(|updated_at| *updated_at != comment.created_at)
        .map(str::to_owned)
}

pub fn to_threads(
    comments: &[OriginComment],
    avatars: &OriginAvatars,
    head_sha: Option<&str>,
) -> Vec<PullRequestReviewThread> {
    let mut threads: Vec<PullRequestReviewThread> = Vec::new();
    for comment in comments {
        let Some((thread, path)) = file_thread(comment) else {
            continue;
        };
        let read = PullRequestThreadComment {
            id: comment.id.clone(),
            author: actor(&comment.author, Some(avatars)),
            body: comment.body.clone().flatten().unwrap_or_default(),
            created_at: comment.created_at.clone(),
            edited_at: edited_at(comment),
            url: None,
            review_url: None,
            reactions: None,
            can_edit: None,
        };
        if let Some(existing) = threads.iter_mut().find(|known| known.id == thread.id) {
            existing.comments.push(read);
            continue;
        }
        let version = thread.version.iter().flatten().next();
        let left_on = version.and_then(|version| text(&version.head_sha));
        let side = match text(&thread.side) {
            Some("left") => "left",
            _ => "right",
        };
        threads.push(PullRequestReviewThread {
            id: thread.id.clone(),
            path: path.to_owned(),
            line: (thread.end_line.or(thread.start_line)).filter(|line| *line > 0),
            side: side.to_owned(),
            is_resolved: text(&thread.resolved_at).is_some(),
            // Origin anchors a thread to the version it was left on and does not move it forward.
            is_outdated: head_sha
                .filter(|sha| !sha.is_empty())
                .zip(left_on)
                .is_some_and(|(head, left_on)| head != left_on),
            comments: vec![read],
            comment_count: None,
            next_comments_cursor: None,
            can_resolve: None,
        });
    }
    threads
}

/// `fallback` for a failed read, except for one asking again would not answer either.
fn recover<A>(
    read: Result<A, OriginCliError>,
    fallback: A,
    keep_not_found: bool,
) -> Result<A, OriginCliError> {
    use OriginCliErrorReason::{NotFound, RateLimited, Unauthenticated};
    match read {
        Err(error)
            if !matches!(error.reason, RateLimited | Unauthenticated)
                && !(keep_not_found && error.reason == NotFound) =>
        {
            Ok(fallback)
        }
        read => read,
    }
}

fn pull_path(repository: &str, number: i64, suffix: &str) -> String {
    format!(
        "{}/pulls/{number}{suffix}",
        origin_repository_path(repository)
    )
}

fn pull_key(input: &ProviderRepositoryRef, number: i64) -> String {
    format!("{}\n{}\n{number}", input.cwd, input.repository)
}

fn version(pull_request: &OriginPullRequest) -> Option<&OriginVersion> {
    pull_request.version.as_ref()?.as_ref()
}

fn same_basis(seen: &OriginPullRequest, current: &OriginPullRequest) -> bool {
    let basis = |pull_request: &OriginPullRequest| {
        let version = version(pull_request).cloned().unwrap_or_default();
        let merge = version.potential_merge_commit.flatten().unwrap_or_default();
        (
            pull_request.head.sha.clone(),
            pull_request.base.clone(),
            version.head_sha.flatten(),
            version.base_sha.flatten(),
            merge.base_sha.flatten(),
            merge.state.flatten(),
        )
    };
    basis(seen) == basis(current)
        && seen.draft == current.draft
        && origin_state(seen) == origin_state(current)
}

/// `base...head` of the newest version.
fn version_key(pull_request: &OriginPullRequest) -> Option<String> {
    let version = version(pull_request);
    let side = |pinned: Option<&Option<Option<String>>>, tip: &Option<String>| {
        pinned
            .and_then(|sha| sha.clone().flatten())
            .or_else(|| tip.clone())
            .filter(|sha| !sha.is_empty())
    };
    let head = side(version.map(|it| &it.head_sha), &pull_request.head.sha)?;
    let base = side(version.map(|it| &it.base_sha), &pull_request.base.sha)?;
    Some(format!("{base}...{head}"))
}

/// Every item of a paged read, and whether it stopped before the last page.
struct Pages<A> {
    items: Vec<A>,
    truncated: bool,
}

/// What `listChecks` answers.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct OriginChecks {
    pub checks: Vec<PullRequestCheck>,
    pub truncated: bool,
}

/// What `patches` holds; its `nextCursor` is always `null`. `pinned` when the patch is known to be
/// of the commits it was asked for.
#[derive(Debug, Clone, PartialEq)]
pub struct OriginPatch {
    pub patch: String,
    pub truncated: bool,
    pub pinned: bool,
}

/// `PullRequestMergeability`.
type Mergeability = &'static str;
type Read<A> = Result<A, OriginCliError>;

pub struct OriginPullRequestProvider {
    cli: Arc<OriginCli>,
    /// A repository's merge settings change rarely, and every detail read asks for them.
    repository_settings: LookupCache<Read<Option<Arc<OriginRepository>>>>,
    /// The last version of each pull request a listing or a read returned, most recent last. Reads
    /// that hang off its head and base start from it alongside the fresh read of the pull request,
    /// and are redone only when it has moved since.
    last_seen: Mutex<Vec<(String, Arc<OriginPullRequest>)>>,
    /// Opening a pull request reads its detail and its checks at once, and both start from the
    /// pull request itself. Reads within a second share one request; this package's own writes
    /// drop it.
    pulls: LookupCache<Read<Arc<OriginPullRequest>>>,
    /// The detail and the checks tab both list the head commit's check runs, usually together.
    check_runs: LookupCache<Read<Arc<OriginChecks>>>,
    patches: LookupCache<Read<Arc<OriginPatch>>>,
    /// Every pull request into a branch compares against the same tip, so it is read once a moment.
    base_tips: LookupCache<Read<Option<String>>>,
    /// Whether a head merges cleanly into a base never changes, and `/mergeability` counts ten
    /// times against the rate limit, so a definite answer is kept for that pair of commits.
    mergeabilities: LookupCache<Read<Mergeability>>,
    listing: avatar_cache::Listing,
}

/// `make`.
pub fn make(cli: Arc<OriginCli>, now: Clock) -> Arc<OriginPullRequestProvider> {
    Arc::new(OriginPullRequestProvider {
        cli,
        repository_settings: LookupCache::new(64, now.clone(), |read| match read {
            Ok(Some(_)) => 5 * MINUTE_MS,
            _ => 0,
        }),
        last_seen: Mutex::default(),
        pulls: LookupCache::new(256, now.clone(), |read| match read {
            Ok(_) => SECOND_MS,
            Err(_) => 0,
        }),
        check_runs: LookupCache::new(256, now.clone(), |read| match read {
            Ok(_) => SECOND_MS,
            Err(_) => 0,
        }),
        patches: LookupCache::new(64, now.clone(), |read| match read {
            Ok(patch) if patch.pinned => HOUR_MS,
            _ => 0,
        }),
        base_tips: LookupCache::new(64, now.clone(), |read| match read {
            Ok(_) => 2 * SECOND_MS,
            Err(_) => 0,
        }),
        mergeabilities: LookupCache::new(256, now, |read| match read {
            Ok(answer) if *answer != "unknown" => HOUR_MS,
            _ => 0,
        }),
        listing: avatar_cache::Listing::default(),
    })
}

impl OriginPullRequestProvider {
    async fn read<T: DeserializeOwned>(&self, cwd: &str, operation: &str, path: String) -> Read<T> {
        self.cli
            .api(OriginApiInput {
                cwd: cwd.to_owned(),
                operation: operation.to_owned(),
                path,
                ..OriginApiInput::default()
            })
            .await
    }

    pub async fn get_repository_settings(
        self: &Arc<Self>,
        cwd: &str,
        repository: &str,
    ) -> Read<Option<Arc<OriginRepository>>> {
        let (provider, key) = (self.clone(), format!("{cwd}\n{repository}"));
        let (cwd, path) = (cwd.to_owned(), origin_repository_path(repository));
        let lookup = move || {
            async move {
                let read: Read<OriginRepository> = provider.read(&cwd, "getRepository", path).await;
                recover(
                    read.map(|repository| Some(Arc::new(repository))),
                    None,
                    false,
                )
            }
            .boxed()
        };
        self.repository_settings.get(key, lookup).await
    }

    fn last_seen(&self) -> MutexGuard<'_, Vec<(String, Arc<OriginPullRequest>)>> {
        self.last_seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn remember(&self, key: String, pull_request: Arc<OriginPullRequest>) {
        let mut last_seen = self.last_seen();
        last_seen.retain(|(known, _)| *known != key);
        last_seen.push((key, pull_request));
        if last_seen.len() > MAX_LAST_SEEN {
            last_seen.remove(0);
        }
    }

    pub async fn get_pull(
        self: &Arc<Self>,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Read<Arc<OriginPullRequest>> {
        let (provider, key) = (self.clone(), pull_key(input, number));
        let (cwd, path) = (input.cwd.clone(), pull_path(&input.repository, number, ""));
        let seen = key.clone();
        let lookup = move || {
            async move {
                let read = provider.read(&cwd, "getPullRequest", path).await;
                let pull_request: Arc<OriginPullRequest> = Arc::new(read?);
                provider.remember(seen, pull_request.clone());
                Ok(pull_request)
            }
            .boxed()
        };
        self.pulls.get(key, lookup).await
    }

    pub fn forget_pull(&self, input: &ProviderRepositoryRef, number: i64) {
        let key = pull_key(input, number);
        self.pulls.invalidate(&key);
        self.last_seen().retain(|(known, _)| *known != key);
    }

    /// `dependents` of the fresh pull request, started early from the last-seen version.
    pub async fn with_pull<A, F: Future<Output = Read<A>>>(
        self: &Arc<Self>,
        input: &ProviderRepositoryRef,
        number: i64,
        dependents: impl Fn(Arc<OriginPullRequest>) -> F,
    ) -> Read<(Arc<OriginPullRequest>, A)> {
        let key = pull_key(input, number);
        let seen = (self.last_seen().iter())
            .find(|(known, _)| *known == key)
            .map(|(_, seen)| seen.clone());
        let Some(seen) = seen else {
            let pull_request = self.get_pull(input, number).await?;
            let read = dependents(pull_request.clone()).await?;
            return Ok((pull_request, read));
        };
        let early = dependents(seen.clone());
        let early = async { Ok(early.await) };
        let (pull_request, guess) = futures::try_join!(self.get_pull(input, number), early)?;
        // A refused or rate-limited account fails the fresh read too; asking again spends quota.
        // Any other guess that fails, say for a head since force-pushed away, is only a missed
        // head start.
        let refused = guess.as_ref().is_err_and(|error| {
            matches!(
                error.reason,
                OriginCliErrorReason::RateLimited | OriginCliErrorReason::Unauthenticated
            )
        });
        let read = if refused || same_basis(&seen, &pull_request) {
            guess?
        } else {
            dependents(pull_request.clone()).await?
        };
        Ok((pull_request, read))
    }

    /// Reads every page of a list endpoint, up to `MAX_PAGES`. `items` splits a page into its
    /// items and the next page's token.
    async fn read_pages<P: DeserializeOwned, A>(
        &self,
        cwd: &str,
        operation: &str,
        path: &str,
        items: fn(P) -> (Option<Vec<A>>, Option<String>),
    ) -> Read<Pages<A>> {
        let page_size = PAGE_SIZE.to_string();
        let mut all = Vec::new();
        let mut tokens = HashSet::new();
        let mut token: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let mut query = vec![("pageSize", page_size.as_str())];
            query.extend(token.as_deref().map(|token| ("pageToken", token)));
            let path = format!("{path}?{}", search_params(&query));
            let (page, next) = items(self.read(cwd, operation, path).await?);
            all.extend(page.unwrap_or_default());
            let Some(next) = next.filter(|next| !next.is_empty()) else {
                return Ok(Pages {
                    items: all,
                    truncated: false,
                });
            };
            // A page token seen before would only read the same pages again.
            if !tokens.insert(next.clone()) {
                break;
            }
            token = Some(next);
        }
        Ok(Pages {
            items: all,
            truncated: true,
        })
    }

    pub async fn list_checks(
        self: &Arc<Self>,
        input: &ProviderRepositoryRef,
        sha: Option<&str>,
    ) -> Read<Arc<OriginChecks>> {
        let Some(sha) = sha.filter(|sha| !sha.is_empty()) else {
            return Ok(Arc::default());
        };
        let key = format!("{}\n{}\n{sha}", input.cwd, input.repository);
        let (provider, cwd) = (self.clone(), input.cwd.clone());
        let path = format!(
            "{}/commits/{}/check-runs",
            origin_repository_path(&input.repository),
            encode_uri_component(sha)
        );
        let lookup = move || {
            async move {
                let page = provider
                    .read_pages(&cwd, "listChecks", &path, |page: OriginCheckRunList| {
                        (page.check_runs.flatten(), page.next_page_token.flatten())
                    })
                    .await?;
                Ok(Arc::new(OriginChecks {
                    checks: page.items.iter().map(origin_check).collect(),
                    truncated: page.truncated,
                }))
            }
            .boxed()
        };
        self.check_runs.get(key, lookup).await
    }

    async fn read_patch(&self, cwd: &str, path: &str) -> Read<OriginPatch> {
        let page = self
            .read_pages(cwd, "getDiff", path, |page: OriginFileList| {
                (page.files.flatten(), page.next_page_token.flatten())
            })
            .await?;
        let mut patches = page.items.iter().map(|file| file.patch.iter().flatten());
        Ok(OriginPatch {
            // Origin leaves out the hunks of files too large to show.
            truncated: page.truncated || patches.any(|mut patch| patch.next().is_none()),
            patch: origin_files_patch(&page.items),
            pinned: true,
        })
    }

    /// `patches` for one commit.
    pub async fn commit_patch(
        self: &Arc<Self>,
        input: &ProviderRepositoryRef,
        commit: &str,
    ) -> Read<Arc<OriginPatch>> {
        let key = format!("{}\n{}\n\n{commit}", input.cwd, input.repository);
        let (provider, cwd) = (self.clone(), input.cwd.clone());
        let path = format!(
            "{}/commits/{}/files",
            origin_repository_path(&input.repository),
            encode_uri_component(commit)
        );
        let lookup =
            move || async move { provider.read_patch(&cwd, &path).await.map(Arc::new) }.boxed();
        self.patches.get(key, lookup).await
    }

    /// `patches` for a pull request at `version`, its `version_key`.
    pub async fn pull_patch(
        self: &Arc<Self>,
        input: &ProviderRepositoryRef,
        number: i64,
        version: &str,
    ) -> Read<Arc<OriginPatch>> {
        let key = format!("{}\n{version}", pull_key(input, number));
        let (provider, input, version) = (self.clone(), input.clone(), version.to_owned());
        let lookup = move || {
            async move {
                let (cwd, repository) = (&input.cwd, &input.repository);
                let files = pull_path(repository, number, "/files");
                let patch = provider.read_patch(cwd, &files).await?;
                // `/files` always answers for the newest version, so a push during the read must
                // not be kept under the version the key names.
                let current: Read<OriginPullRequest> = provider
                    .read(cwd, "getPullRequest", pull_path(repository, number, ""))
                    .await;
                let current = current.map(|pull_request| version_key(&pull_request));
                let pinned = recover(current, None, false)?.as_ref() == Some(&version);
                Ok(Arc::new(OriginPatch { pinned, ..patch }))
            }
            .boxed()
        };
        self.patches.get(key, lookup).await
    }

    async fn base_tip(
        self: &Arc<Self>,
        input: &ProviderRepositoryRef,
        branch: &str,
    ) -> Read<Option<String>> {
        let key = format!("{}\n{}\n{branch}", input.cwd, input.repository);
        let (provider, cwd) = (self.clone(), input.cwd.clone());
        let path = format!(
            "{}/git/ref/{}",
            origin_repository_path(&input.repository),
            encode_uri_component(&format!("heads/{branch}"))
        );
        let lookup = move || {
            async move {
                let read: OriginGitRef = provider.read(&cwd, "getBaseTip", path).await?;
                let object = read.object.flatten();
                Ok(object.and_then(|object| object.sha.flatten()))
            }
            .boxed()
        };
        self.base_tips.get(key, lookup).await
    }

    /// `mergeabilities` for a head into the `tip` of `branch`.
    async fn read_mergeability(
        self: &Arc<Self>,
        input: &ProviderRepositoryRef,
        number: i64,
        head: &str,
        tip: &str,
        branch: &str,
    ) -> Read<Mergeability> {
        let key = format!("{}\n{head}\n{tip}\n{branch}", pull_key(input, number));
        let (provider, cwd, head) = (self.clone(), input.cwd.clone(), head.to_owned());
        let query = search_params(&[("expectedHeadSha", &head)]);
        let suffix = format!("/mergeability?{query}");
        let path = pull_path(&input.repository, number, &suffix);
        let lookup = move || {
            async move {
                let answer: OriginMergeability =
                    provider.read(&cwd, "getMergeability", path).await?;
                let mut blockers = answer.blockers.iter().flatten().flatten();
                // A head pushed since the key was made answers for other commits.
                Ok(if text(&answer.head_sha).is_some_and(|read| read != head) {
                    "unknown"
                } else if blockers.any(|blocker| text(&blocker.kind) == Some("merge_conflict")) {
                    "conflicting"
                } else if text(&answer.verdict) == Some("mergeable") {
                    "mergeable"
                } else {
                    "unknown"
                })
            }
            .boxed()
        };
        self.mergeabilities.get(key, lookup).await
    }

    /// Origin prepares a merge for every version, against the base as it stood then. While that is
    /// still the base's tip, the prepared merge is the answer, for one ref read; once the base has
    /// moved, only `/mergeability` knows.
    pub async fn mergeability_of(
        self: &Arc<Self>,
        input: &ProviderRepositoryRef,
        number: i64,
        pull_request: &OriginPullRequest,
    ) -> Read<Mergeability> {
        let head = pull_request.head.sha.as_deref().unwrap_or_default();
        if origin_state(pull_request) != "open" || head.is_empty() {
            return Ok("unknown");
        }
        let branch = &pull_request.base.r#ref;
        // Without the base's tip there is nothing to judge a merge against.
        let Some(tip) = recover(self.base_tip(input, branch).await, None, false)? else {
            return Ok("unknown");
        };
        let prepared_on = version(pull_request).and_then(|version| {
            let merge = version.potential_merge_commit.clone().flatten();
            merge
                .and_then(|merge| merge.base_sha.flatten())
                .or_else(|| version.base_sha.clone().flatten())
        });
        if prepared_on.as_ref() == Some(&tip) {
            return Ok(prepared_mergeability(pull_request));
        }
        let read = self
            .read_mergeability(input, number, head, &tip, branch)
            .await;
        recover(read, "unknown", false)
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
