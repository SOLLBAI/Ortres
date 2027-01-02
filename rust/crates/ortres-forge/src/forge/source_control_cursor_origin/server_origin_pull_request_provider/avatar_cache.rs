//! Lines 471–1016 of `OriginPullRequestProvider.ts`: the avatars, the list positions and the
//! provider's operations. As for the other hosts, `PullRequestProviderApi` in Rust is synchronous
//! and `OriginCli` is not, so the operations are inherent methods.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::FutureExt;
use futures::future::{BoxFuture, Shared};
use ortres_shared::js_text::locale_compare;
use serde::de::IgnoredAny;
use serde_json::{Map, Value, json};

use super::*;
use crate::forge::source_control_cursor_origin::server_origin_pull_requests::{
    OriginCommentList, OriginCommitList, OriginCommitPerson, OriginPullRequestList,
    OriginReviewList, UNKNOWN_TIME, checks_state, origin_actor_id, origin_avatars,
};
use crate::server_pull_request_provider::provider_diff_file_contents::{
    PullRequestChecks, PullRequestInvolvement, PullRequestListFilters,
    PullRequestReviewCommentDraft, PullRequestReviewerCandidateList,
};
use crate::server_pull_request_provider::{
    ProviderChangeRequestActivity, ProviderChangeRequestDetail, ProviderChangeRequestPage,
    ProviderChangeRequestSummary, ProviderDiffSlice, ProviderListCursor,
    PullRequestCheck as ProviderCheck, PullRequestComment, PullRequestCommit,
    PullRequestMergeCapabilities,
};
use crate::server_source_control_host::SourceControlHost;

type Provided<A> = Result<A, PullRequestProviderError>;
type AvatarRead = Shared<BoxFuture<'static, ()>>;

const MAX_PAGE_TOKENS: usize = 256;

/// The provider's `avatarCache`, `avatarRead` and `pageTokens`.
#[derive(Default)]
pub(super) struct Listing {
    avatar_cache: Mutex<OriginAvatars>,
    avatar_read: Mutex<Option<AvatarRead>>,
    /// Least recently named first.
    page_tokens: Mutex<Vec<(String, String)>>,
}

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `Hash.string(token) >>> 0` of the `effect` package.
fn hash_string(text: &str) -> u32 {
    let units: Vec<u16> = text.encode_utf16().collect();
    let hash = units.iter().rev().fold(5381_u32, |hash, unit| {
        hash.wrapping_mul(33) ^ u32::from(*unit)
    });
    (hash & 0xbfff_ffff) | ((hash >> 1) & 0x4000_0000)
}

fn base36(mut value: u32) -> String {
    let mut digits = Vec::new();
    loop {
        digits.extend(char::from_digit(value % 36, 36));
        value /= 36;
        if value == 0 {
            return digits.iter().rev().collect();
        }
    }
}

/// `viewArgs`: `origin pr view` arguments that print `fields` for one pull request.
fn view_args(repository: &str, number: i64, fields: &str) -> Vec<String> {
    let number = number.to_string();
    ["pr", "view", &number, "-R", repository, "--json", fields]
        .map(str::to_owned)
        .to_vec()
}

fn check(check: &PullRequestCheck) -> ProviderCheck {
    ProviderCheck {
        name: check.name.clone(),
        status: check.status.clone(),
        description: check.description.clone(),
        url: check.url.clone(),
        native_id: check.native_id.clone(),
        required: check.required,
        placeholder: check.placeholder,
    }
}

/// Drops what a write made stale once it is over, however it ended.
struct Forget<'a> {
    provider: &'a OriginPullRequestProvider,
    repository: &'a ProviderRepositoryRef,
    number: i64,
    base_tips: bool,
}

impl Drop for Forget<'_> {
    fn drop(&mut self) {
        self.provider.forget_pull(self.repository, self.number);
        if self.base_tips {
            self.provider.base_tips.invalidate_all();
        }
    }
}

impl OriginPullRequestProvider {
    fn avatars(&self) -> OriginAvatars {
        lock(&self.listing.avatar_cache).clone()
    }

    async fn read_avatars(&self, cwd: &str, args: &[String], ids: &[String]) -> OriginAvatars {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let read = self.cli.execute(cwd, "readAvatars", &args).await;
        // A picture is decoration: a failed read leaves initials rather than failing the page.
        let decoded = read
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok());
        if let Some(decoded) = decoded {
            let mut cache = lock(&self.listing.avatar_cache);
            cache.extend(origin_avatars(&decoded));
            for id in ids {
                cache.entry(id.clone()).or_default();
            }
        }
        self.avatars()
    }

    async fn avatars_for(
        &self,
        cwd: &str,
        actors: &[Option<&OriginActor>],
        args: &[String],
    ) -> OriginAvatars {
        let missing = || -> Vec<String> {
            let cache = lock(&self.listing.avatar_cache);
            (actors.iter())
                .filter_map(|actor| origin_actor_id(*actor))
                .filter(|id| !cache.contains_key(id))
                .collect()
        };
        if missing().is_empty() {
            return self.avatars();
        }
        let pending = lock(&self.listing.avatar_read).clone();
        if let Some(pending) = pending {
            pending.await;
        }
        let missing = missing();
        if missing.is_empty() {
            self.avatars()
        } else {
            self.read_avatars(cwd, args, &missing).await
        }
    }

    async fn initial_avatars(self: &Arc<Self>, cwd: &str, args: Vec<String>) -> OriginAvatars {
        let pending = {
            // Held until the read is stored, so that it cannot finish and clear it before that.
            let mut avatar_read = lock(&self.listing.avatar_read);
            if !lock(&self.listing.avatar_cache).is_empty() {
                None
            } else if let Some(pending) = avatar_read.as_ref() {
                Some(pending.clone())
            } else {
                let (provider, cwd) = (self.clone(), cwd.to_owned());
                let read = tokio::spawn(async move {
                    provider.read_avatars(&cwd, &args, &[]).await;
                    *lock(&provider.listing.avatar_read) = None;
                });
                let pending = async move {
                    // Only a head start: a read that died leaves initials.
                    let _ = read.await;
                }
                .boxed()
                .shared();
                *avatar_read = Some(pending.clone());
                Some(pending)
            }
        };
        if let Some(pending) = pending {
            pending.await;
        }
        self.avatars()
    }

    /// Nothing reads a write's answer, so it is not decoded: a body this version cannot read must
    /// not turn a write that landed into a failure the user retries.
    async fn write(
        &self,
        cwd: &str,
        operation: &str,
        method: &str,
        path: String,
        body: Value,
    ) -> Provided<()> {
        let written: Read<IgnoredAny> = self
            .cli
            .api(OriginApiInput {
                cwd: cwd.to_owned(),
                operation: operation.to_owned(),
                path,
                method: Some(method.to_owned()),
                body: Some(body),
            })
            .await;
        written.map(drop).map_err(|error| fail(operation, error))
    }

    fn page_token_key(&self, token: String) -> String {
        let key = format!(
            "{}-{}",
            base36(hash_string(&token)),
            token.encode_utf16().count()
        );
        let mut page_tokens = lock(&self.listing.page_tokens);
        page_tokens.retain(|(known, _)| *known != key);
        page_tokens.push((key.clone(), token));
        if page_tokens.len() > MAX_PAGE_TOKENS {
            page_tokens.remove(0);
        }
        key
    }

    /// Origin merges a stacked pull request together with every open one below it, which the panel
    /// does not show, so those merges are left to Origin.
    async fn refuse_stacked_merge(
        self: &Arc<Self>,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Provided<()> {
        let read = |number: i64| async move {
            let pull_request = self.get_pull(input, number).await;
            pull_request.map_err(|error| fail("runAction", error))
        };
        let pull_request = read(number).await?;
        let parent = (pull_request.stack.clone().flatten())
            .and_then(|stack| stack.parent_pull_request.flatten());
        let Some(parent) = parent.map(|parent| parent.number) else {
            return Ok(());
        };
        if origin_state(&*read(parent).await?) != "open" {
            return Ok(());
        }
        Err(unsupported(
            "runAction",
            &format!(
                "This pull request is stacked on #{parent}. Merge #{parent} first, or merge the stack on Cursor Origin."
            ),
        ))
    }

    /// `source_control` is where `resolveRepository` reads the checkout's remote.
    pub async fn get_viewer(
        self: &Arc<Self>,
        cwd: &str,
        source_control: Arc<dyn SourceControlHost>,
    ) -> Provided<String> {
        let unread = lock(&self.listing.avatar_cache).is_empty()
            && lock(&self.listing.avatar_read).is_none();
        if unread {
            // The first list follows sign-in, so its pictures can be read while sign-in is
            // checked.
            let (provider, cwd) = (self.clone(), cwd.to_owned());
            tokio::spawn(async move {
                let repository = provider
                    .cli
                    .resolve_repository(source_control.as_ref(), &cwd, None)
                    .await;
                let Ok(repository) = repository else {
                    return;
                };
                let size = PAGE_SIZE.to_string();
                let args = [
                    "pr",
                    "list",
                    "-R",
                    &repository,
                    "-s",
                    "all",
                    "-L",
                    &size,
                    "--json",
                    "author",
                ]
                .map(str::to_owned)
                .to_vec();
                provider.initial_avatars(&cwd, args).await;
            });
        }
        self.cli
            .viewer(cwd)
            .await
            .map_err(|error| fail("getViewer", error))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn list_change_requests(
        self: &Arc<Self>,
        input: &ProviderRepositoryRef,
        state: &str,
        involvement: PullRequestInvolvement,
        viewer: &str,
        limit: u32,
        _query: Option<&str>,
        cursor: Option<&ProviderListCursor>,
        _filters: Option<&PullRequestListFilters>,
    ) -> Provided<ProviderChangeRequestPage> {
        let limit = usize::try_from(limit).map_or(PAGE_SIZE, |limit| limit.clamp(1, PAGE_SIZE));
        let resume = cursor.and_then(|cursor| cursor.resume_after.as_deref());
        let page_token = resume.and_then(|resume| {
            (lock(&self.listing.page_tokens).iter())
                .find(|(key, _)| key == resume)
                .map(|(_, token)| token.clone())
        });
        if resume.is_some() && page_token.is_none() {
            let detail =
                "This list position has expired. Refresh the list to load more pull requests.";
            let error = OriginCliError::new(
                EXPIRED_LIST_POSITION,
                &input.cwd,
                OriginCliErrorReason::Failed,
                detail,
            );
            // The list shows only a failure's access hint, and this one needs its refresh advice.
            return Err(PullRequestProviderError {
                access_hint: Some(detail.to_owned()),
                cause: Some(error.message()),
                ..unsupported("listChangeRequests", detail)
            });
        }
        let limit = limit.to_string();
        let mut query = vec![
            ("state", state),
            ("pageSize", limit.as_str()),
            ("sortBy", "updated"),
        ];
        if involvement == PullRequestInvolvement::Authored {
            query.push(("author", viewer));
        }
        query.extend(page_token.as_deref().map(|token| ("pageToken", token)));
        let avatar_args = [
            "pr",
            "list",
            "-R",
            &input.repository,
            "-s",
            state,
            "-L",
            &limit,
            "--json",
            "author",
        ]
        .map(str::to_owned)
        .to_vec();
        let path = format!(
            "{}/pulls?{}",
            origin_repository_path(&input.repository),
            search_params(&query)
        );
        // Share a sign-in's read, or start the pictures alongside the first list.
        let (page, _) = futures::try_join!(
            self.read::<OriginPullRequestList>(&input.cwd, "listChangeRequests", path),
            async { Ok(self.initial_avatars(&input.cwd, avatar_args.clone()).await) },
        )
        .map_err(|error| fail("listChangeRequests", error))?;
        let pull_requests: Vec<Arc<OriginPullRequest>> = (page.pull_requests.flatten())
            .unwrap_or_default()
            .into_iter()
            .map(Arc::new)
            .collect();
        for pull_request in &pull_requests {
            self.remember(pull_key(input, pull_request.number), pull_request.clone());
        }
        // `origin pr list` only reads the first page, so later pages use the pictures already read.
        let avatars = if cursor.is_none() {
            let authors: Vec<Option<&OriginActor>> = (pull_requests.iter())
                .map(|pull_request| pull_request.author.as_ref().and_then(Option::as_ref))
                .collect();
            self.avatars_for(&input.cwd, &authors, &avatar_args).await
        } else {
            self.avatars()
        };
        let next = page
            .next_page_token
            .flatten()
            .filter(|next| !next.is_empty());
        Ok(ProviderChangeRequestPage {
            items: (pull_requests.iter())
                .map(|pull_request| to_provider_change_request(pull_request, Some(&avatars)))
                .collect(),
            truncated: next.is_some(),
            continues: next.is_some(),
            cursor_advance: None,
            resume_after: next.map(|next| self.page_token_key(next)),
        })
    }

    /// One read: linked threads poll this, and the full detail costs four.
    pub async fn get_change_request_summary(
        self: &Arc<Self>,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Provided<ProviderChangeRequestSummary> {
        let pull_request = self
            .get_pull(input, number)
            .await
            .map_err(|error| fail("getChangeRequestSummary", error))?;
        let summary = to_provider_change_request(&pull_request, Some(&self.avatars()));
        Ok(ProviderChangeRequestSummary {
            number: summary.number,
            title: summary.title,
            url: summary.url,
            head_branch: summary.head_branch,
            base_branch: summary.base_branch,
            state: summary.state,
            is_draft: Some(summary.is_draft),
            closed_at: summary.closed_at,
            merged_at: summary.merged_at,
            updated_at: summary.updated_at,
            author: summary.author,
            additions: Some(summary.additions),
            deletions: Some(summary.deletions),
            changed_files: Some(pull_request.changed_files.unwrap_or(0)),
            review_decision: None,
            checks_state: None,
            mergeability: None,
            rebase_required: None,
            stack: None,
            head_sha: None,
            auto_merge_enabled: None,
            merge_queue: None,
            auto_merge_method: None,
        })
    }

    pub async fn get_change_request_checks(
        self: &Arc<Self>,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Provided<PullRequestChecks> {
        let dependents = |pull_request: Arc<OriginPullRequest>| async move {
            self.list_checks(input, pull_request.head.sha.as_deref())
                .await
        };
        let (pull_request, read) = self
            .with_pull(input, number, dependents)
            .await
            .map_err(|error| fail("getChangeRequestChecks", error))?;
        Ok(PullRequestChecks {
            observed_at: None,
            state: origin_state(&pull_request).to_owned(),
            checks: read.checks.iter().map(check).collect(),
        })
    }

    pub async fn get_change_request(
        self: &Arc<Self>,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Provided<ProviderChangeRequestDetail> {
        let dependents = |pull_request: Arc<OriginPullRequest>| async move {
            let checks = async {
                let read = self
                    .list_checks(input, pull_request.head.sha.as_deref())
                    .await;
                recover(read, Arc::default(), false)
            };
            let avatars = async {
                let author = pull_request.author.as_ref().and_then(Option::as_ref);
                let args = view_args(&input.repository, number, "author");
                Ok(self.avatars_for(&input.cwd, &[author], &args).await)
            };
            futures::try_join!(
                checks,
                avatars,
                self.mergeability_of(input, number, &pull_request)
            )
        };
        let ((pull_request, (check_read, avatars, mergeability)), repository) = futures::try_join!(
            self.with_pull(input, number, dependents),
            self.get_repository_settings(&input.cwd, &input.repository),
        )
        .map_err(|error| fail("getChangeRequest", error))?;
        let rollup = checks_state(&check_read.checks);
        let row = to_provider_change_request(&pull_request, Some(&avatars));
        let allowed = |setting: fn(&OriginRepository) -> Option<Option<bool>>| {
            (repository.as_deref())
                .and_then(|repository| setting(repository).flatten())
                .unwrap_or(true)
        };
        Ok(ProviderChangeRequestDetail {
            stack: row.stack,
            number: row.number,
            title: row.title,
            url: row.url,
            author: row.author,
            head_branch: row.head_branch,
            head_repository_name_with_owner: row.head_repository_name_with_owner,
            base_branch: row.base_branch,
            state: row.state,
            is_draft: row.is_draft,
            mergeability: mergeability.to_owned(),
            rebase_required: row.rebase_required,
            additions: row.additions,
            deletions: row.deletions,
            created_at: row.created_at,
            updated_at: row.updated_at,
            review_request_logins: row.review_request_logins,
            labels: row.labels,
            review_decision: row.review_decision,
            // Checks past the last page read are unknown, so all-green ones read are not a pass.
            checks_state: if check_read.truncated && rollup == Some("passing") {
                Some("pending".to_owned())
            } else {
                rollup.map(str::to_owned)
            },
            visibility: row.visibility,
            maintainer_can_modify: None,
            head_sha: pull_request.head.sha.clone(),
            body: pull_request.body.clone().flatten().unwrap_or_default(),
            changed_files: pull_request.changed_files.unwrap_or(0),
            merged_at: row.merged_at,
            merge_commit_sha: None,
            merged_by: None,
            closed_at: row.closed_at,
            reviewers: Vec::new(),
            checks: check_read.checks.iter().map(check).collect(),
            merge_capabilities: PullRequestMergeCapabilities {
                merge: allowed(|repository| repository.allow_merge_commit),
                squash: allowed(|repository| repository.allow_squash_merge),
                rebase: false,
                fast_forward: None,
                merge_trains_enabled: None,
            },
            viewer_permissions: viewer_permissions(),
            base_comparison: None,
            behind_by: None,
            auto_merge_enabled: None,
            merge_queue: None,
            auto_merge_method: None,
            unresolved_threads_block_merge: None,
            workflow_approvals_required: None,
            merge_queue_removal: None,
        })
    }

    /// A part that cannot be read shows as empty and truncated rather than failing the rest.
    async fn part<P: DeserializeOwned, A>(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        operation: &str,
        suffix: &str,
        items: fn(P) -> (Option<Vec<A>>, Option<String>),
    ) -> Read<Pages<A>> {
        let path = pull_path(&input.repository, number, suffix);
        let read = self.read_pages(&input.cwd, operation, &path, items).await;
        let unread = Pages {
            items: Vec::new(),
            truncated: true,
        };
        recover(read, unread, true)
    }

    pub async fn get_change_request_activity(
        self: &Arc<Self>,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Provided<ProviderChangeRequestActivity> {
        let (comments, reviews, commits, pull_request) = futures::try_join!(
            self.part(
                input,
                number,
                "listComments",
                "/comments",
                |page: OriginCommentList| {
                    (page.comments.flatten(), page.next_page_token.flatten())
                }
            ),
            self.part(
                input,
                number,
                "listReviews",
                "/reviews",
                |page: OriginReviewList| {
                    (page.reviews.flatten(), page.next_page_token.flatten())
                }
            ),
            self.part(
                input,
                number,
                "listCommits",
                "/commits",
                |page: OriginCommitList| {
                    (page.commits.flatten(), page.next_page_token.flatten())
                }
            ),
            // The detail is read alongside, so this is usually its cached answer.
            async { recover(self.get_pull(input, number).await.map(Some), None, false) },
        )
        .map_err(|error| fail("getChangeRequestActivity", error))?;
        let authors: Vec<Option<&OriginActor>> = (comments.items.iter())
            .map(|comment| comment.author.as_ref().and_then(Option::as_ref))
            .chain(
                (reviews.items.iter())
                    .map(|review| review.author.as_ref().and_then(Option::as_ref)),
            )
            .collect();
        let args = view_args(&input.repository, number, "author,reviews,comments");
        let avatars = self.avatars_for(&input.cwd, &authors, &args).await;
        let head_sha = pull_request.and_then(|pull_request| pull_request.head.sha.clone());

        let discussion = (comments.items.iter())
            .filter(|comment| !is_thread_comment(comment))
            .map(|comment| PullRequestComment {
                id: comment.id.clone(),
                kind: "issue-comment".to_owned(),
                author: actor(&comment.author, Some(&avatars)),
                body: comment.body.clone().flatten().unwrap_or_default(),
                created_at: comment.created_at.clone(),
                edited_at: edited_at(comment),
                url: None,
                path: None,
                review_state: None,
                reactions: None,
                can_edit: None,
            });
        let review_comments = reviews.items.iter().map(|review| {
            let dismissed = (review.dismissal.as_ref())
                .and_then(Option::as_ref)
                .is_some_and(|dismissal| text(&dismissal.dismissed_at).is_some());
            let review_state = if dismissed {
                "DISMISSED"
            } else {
                match text(&review.verdict) {
                    Some("approve") => "APPROVED",
                    Some("request_changes") => "CHANGES_REQUESTED",
                    _ => "COMMENTED",
                }
            };
            PullRequestComment {
                id: review.id.clone(),
                kind: "review".to_owned(),
                author: actor(&review.author, Some(&avatars)),
                body: review.body.clone().flatten().unwrap_or_default(),
                created_at: review.submitted_at.clone(),
                edited_at: None,
                url: None,
                path: None,
                review_state: Some(review_state.to_owned()),
                reactions: None,
                can_edit: None,
            }
        });
        let mut all: Vec<PullRequestComment> = discussion.chain(review_comments).collect();
        all.sort_by(|left, right| locale_compare(&left.created_at, &right.created_at));

        let date = |person: &Option<Option<OriginCommitPerson>>| {
            (person.as_ref())
                .and_then(Option::as_ref)
                .and_then(|person| person.date.clone().flatten())
        };
        Ok(ProviderChangeRequestActivity {
            author: None,
            reviewers: None,
            comment_count: i64::try_from(all.len()).unwrap_or(i64::MAX),
            comments: all,
            comments_truncated: comments.truncated || reviews.truncated,
            review_threads_truncated: Some(comments.truncated),
            review_threads: to_threads(&comments.items, &avatars, head_sha.as_deref()),
            overview_threads: None,
            commits: (commits.items.iter())
                .map(|commit| {
                    let stats = commit.stats.as_ref().and_then(Option::as_ref);
                    PullRequestCommit {
                        oid: commit.sha.clone(),
                        message_headline: (commit.commit.message.split('\n'))
                            .next()
                            .unwrap_or_default()
                            .to_owned(),
                        committed_date: date(&commit.commit.committer)
                            .or_else(|| date(&commit.commit.author))
                            .unwrap_or_else(|| UNKNOWN_TIME.to_owned()),
                        additions: stats.and_then(|stats| stats.additions),
                        deletions: stats.and_then(|stats| stats.deletions),
                        authors: None,
                    }
                })
                .collect(),
            reactions: None,
        })
    }

    pub fn get_viewer_permissions(&self) -> PullRequestViewerPermissions {
        viewer_permissions()
    }

    /// A version's patch never changes, and the files read counts five times against the rate
    /// limit, so a patch is kept by the commits it compares; the pull request read that names them
    /// is the one the detail is already making.
    pub async fn get_diff(
        self: &Arc<Self>,
        input: &ProviderRepositoryRef,
        number: i64,
        commit: Option<&str>,
    ) -> Provided<ProviderDiffSlice> {
        let read = async {
            if let Some(commit) = commit {
                return self.commit_patch(input, commit).await;
            }
            let pull_request = self.get_pull(input, number).await?;
            match version_key(&pull_request) {
                Some(version) => self.pull_patch(input, number, &version).await,
                None => {
                    let path = pull_path(&input.repository, number, "/files");
                    self.read_patch(&input.cwd, &path).await.map(Arc::new)
                }
            }
        };
        let patch = read.await.map_err(|error| fail("getDiff", error))?;
        Ok(ProviderDiffSlice {
            patch: patch.patch.clone(),
            truncated: patch.truncated,
            next_cursor: None,
            omitted_file_stats: None,
            withheld_files_readable: None,
        })
    }

    pub fn list_reviewer_candidates(&self) -> Provided<PullRequestReviewerCandidateList> {
        Err(unsupported(
            "listReviewerCandidates",
            "Cursor Origin does not list reviewer candidates.",
        ))
    }

    pub fn set_reviewer_request(&self) -> Provided<()> {
        Err(unsupported(
            "setReviewerRequest",
            "Requesting reviewers is not supported for Cursor Origin yet.",
        ))
    }

    pub fn set_reaction(&self) -> Provided<()> {
        Err(unsupported(
            "setReaction",
            "Reactions are not supported for Cursor Origin yet.",
        ))
    }

    pub async fn run_action(
        self: &Arc<Self>,
        input: &ProviderRepositoryRef,
        number: i64,
        action: PullRequestAction,
        merge_method: Option<PullRequestMergeMethod>,
    ) -> Provided<()> {
        let change = match action {
            PullRequestAction::Merge => None,
            PullRequestAction::Close => Some(json!({ "state": "closed" })),
            PullRequestAction::Reopen => Some(json!({ "state": "open" })),
            PullRequestAction::Ready => Some(json!({ "draft": false })),
            PullRequestAction::Draft => Some(json!({ "draft": true })),
            _ => {
                let name = serde_json::to_value(action).unwrap_or_default();
                return Err(unsupported(
                    "runAction",
                    &format!(
                        "Cursor Origin does not support {}.",
                        name.as_str().unwrap_or_default()
                    ),
                ));
            }
        };
        // A merge moves its base, which every other pull request into it compares against.
        let _forget = Forget {
            provider: self,
            repository: input,
            number,
            base_tips: change.is_none(),
        };
        let path = pull_path(&input.repository, number, "");
        match change {
            Some(change) => {
                self.write(&input.cwd, "runAction", "PATCH", path, change)
                    .await
            }
            None => {
                self.refuse_stacked_merge(input, number).await?;
                let method = if merge_method == Some(PullRequestMergeMethod::Squash) {
                    "squash"
                } else {
                    "merge"
                };
                self.write(
                    &input.cwd,
                    "runAction",
                    "POST",
                    format!("{path}/merge"),
                    json!({ "mergeMethod": method }),
                )
                .await
            }
        }
    }

    /// A write about one pull request, which forgets what was read of it.
    async fn write_to_pull(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        operation: &str,
        method: &str,
        path: String,
        body: Value,
    ) -> Provided<()> {
        let _forget = Forget {
            provider: self,
            repository: input,
            number,
            base_tips: false,
        };
        self.write(&input.cwd, operation, method, path, body).await
    }

    pub async fn update_change_request(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        title: Option<&str>,
        body: Option<&str>,
    ) -> Provided<()> {
        let mut change = Map::new();
        change.extend(title.map(|title| ("title".to_owned(), title.into())));
        change.extend(body.map(|body| ("body".to_owned(), body.into())));
        let path = pull_path(&input.repository, number, "");
        self.write_to_pull(
            input,
            number,
            "updateChangeRequest",
            "PATCH",
            path,
            change.into(),
        )
        .await
    }

    pub async fn comment(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        body: &str,
    ) -> Provided<()> {
        let path = pull_path(&input.repository, number, "/comments");
        let body = json!({ "body": body });
        self.write_to_pull(input, number, "comment", "POST", path, body)
            .await
    }

    pub async fn update_comment(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        comment_id: &str,
        body: &str,
    ) -> Provided<()> {
        let path = format!(
            "{}/pulls/comments/{}",
            origin_repository_path(&input.repository),
            encode_uri_component(comment_id)
        );
        let body = json!({ "body": body });
        self.write_to_pull(input, number, "updateComment", "PATCH", path, body)
            .await
    }

    pub async fn submit_review(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        verdict: PullRequestReviewVerdict,
        body: &str,
        comments: &[PullRequestReviewCommentDraft],
    ) -> Provided<()> {
        let comments: Vec<Value> = comments
            .iter()
            .map(|comment| {
                let position = &comment.position;
                let side = match position.kind.as_str() {
                    "deleted" => Some("left"),
                    "added" => Some("right"),
                    _ => position.side.as_deref(),
                };
                let line = match position.kind.as_str() {
                    "deleted" => position.old_line,
                    "added" => position.new_line,
                    _ if side == Some("left") => position.old_line,
                    _ => position.new_line,
                };
                let mut inline = Map::new();
                inline.insert("path".to_owned(), comment.path.as_str().into());
                inline.extend(side.map(|side| ("side".to_owned(), side.into())));
                inline.extend(line.map(|line| ("startLine".to_owned(), line.into())));
                inline.extend(line.map(|line| ("endLine".to_owned(), line.into())));
                json!({ "body": comment.body, "inline": inline })
            })
            .collect();
        let verdict = match verdict {
            PullRequestReviewVerdict::Comment => "comment",
            PullRequestReviewVerdict::Approve => "approve",
            PullRequestReviewVerdict::RequestChanges => "request_changes",
        };
        let path = pull_path(&input.repository, number, "/reviews");
        let review = json!({ "verdict": verdict, "body": body, "comments": comments });
        self.write_to_pull(input, number, "submitReview", "POST", path, review)
            .await
    }

    pub async fn reply_to_thread(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        thread_id: &str,
        body: &str,
    ) -> Provided<()> {
        let path = pull_path(&input.repository, number, "/comments");
        let body = json!({ "body": body, "threadId": thread_id });
        self.write_to_pull(input, number, "replyToThread", "POST", path, body)
            .await
    }

    pub async fn set_thread_resolution(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        thread_id: &str,
        resolved: bool,
    ) -> Provided<()> {
        let path = format!(
            "{}/pulls/threads/{}",
            origin_repository_path(&input.repository),
            encode_uri_component(thread_id)
        );
        let body = json!({ "resolved": resolved });
        self.write_to_pull(input, number, "setThreadResolution", "PATCH", path, body)
            .await
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::forge::source_control_cursor_origin::server_origin_source_control_provider::tests::Origin;
    use crate::server_pull_request_provider::provider_diff_file_contents::PullRequestReviewPosition;

    fn provider(origin: &Arc<Origin>) -> Arc<OriginPullRequestProvider> {
        make(origin.cli(Arc::new(|| 0)), Arc::new(|| 0))
    }

    fn repository() -> ProviderRepositoryRef {
        ProviderRepositoryRef {
            cwd: "/repo".to_owned(),
            repository: "acme/shop".to_owned(),
            host: "origin.cursor.com".to_owned(),
        }
    }

    fn pull(number: i64) -> Value {
        json!({
            "number": number.to_string(), "title": "Fix", "webUrl": "https://cursor.com/x",
            "head": { "ref": "fix" }, "base": { "ref": "main" },
        })
    }

    async fn list(
        provider: &Arc<OriginPullRequestProvider>,
        limit: u32,
        resume_after: Option<String>,
    ) -> Provided<ProviderChangeRequestPage> {
        let cursor = resume_after.map(|resume_after| ProviderListCursor {
            updated_before: String::new(),
            delivered: 0,
            seen_at: None,
            resume_after: Some(resume_after),
        });
        provider
            .list_change_requests(
                &repository(),
                "open",
                PullRequestInvolvement::Authored,
                "me@example.com",
                limit,
                None,
                cursor.as_ref(),
                None,
            )
            .await
    }

    #[tokio::test]
    async fn names_the_next_page_by_a_hash_of_its_token() {
        let page = json!({ "pullRequests": [pull(7)], "nextPageToken": "abc" });
        let origin = Origin::answering([(200, page), (200, json!({}))]);
        let provider = provider(&origin);
        let first = list(&provider, 500, None).await.unwrap();
        assert!(first.truncated && first.continues);
        assert_eq!(first.items.len(), 1);
        let resume = first.resume_after.unwrap();
        assert_eq!(resume, format!("{}-3", base36(hash_string("abc"))));
        let second = list(&provider, 0, Some(resume)).await.unwrap();
        assert!(!second.truncated && second.resume_after.is_none());
        assert_eq!(
            origin.asked(),
            [
                "GET repos/acme/shop/pulls?state=open&pageSize=100&sortBy=updated&author=me%40example.com",
                "GET repos/acme/shop/pulls?state=open&pageSize=1&sortBy=updated&author=me%40example.com&pageToken=abc",
            ]
        );
    }

    #[tokio::test]
    async fn asks_for_a_refresh_once_a_list_position_is_forgotten() {
        let origin = Origin::answering([]);
        let error = list(&provider(&origin), 10, Some("gone".to_owned()))
            .await
            .unwrap_err();
        let detail = "This list position has expired. Refresh the list to load more pull requests.";
        assert_eq!(error.operation, "listChangeRequests");
        assert_eq!(error.detail, detail);
        assert_eq!(error.access_hint.as_deref(), Some(detail));
        assert!(origin.asked().is_empty());
    }

    #[test]
    fn keeps_the_newest_page_positions() {
        let origin = Origin::answering([]);
        let provider = provider(&origin);
        let first = provider.page_token_key("token 0".to_owned());
        for index in 1..=MAX_PAGE_TOKENS {
            provider.page_token_key(format!("token {index}"));
        }
        let page_tokens = lock(&provider.listing.page_tokens);
        assert_eq!(page_tokens.len(), MAX_PAGE_TOKENS);
        assert!(page_tokens.iter().all(|(key, _)| *key != first));
    }

    #[tokio::test]
    async fn shows_parts_it_cannot_read_as_empty_and_truncated() {
        let origin = Origin::answering(std::iter::repeat_n((500, json!({})), 4));
        let activity = provider(&origin)
            .get_change_request_activity(&repository(), 7)
            .await
            .unwrap();
        assert!(activity.comments.is_empty() && activity.commits.is_empty());
        assert!(activity.comments_truncated);
        assert_eq!(activity.review_threads_truncated, Some(true));
    }

    #[tokio::test]
    async fn fails_the_activity_of_a_rate_limited_account() {
        let origin = Origin::answering(std::iter::repeat_n((429, json!({})), 4));
        let error = provider(&origin)
            .get_change_request_activity(&repository(), 7)
            .await
            .unwrap_err();
        assert_eq!(error.reason, "rate-limited");
    }

    #[tokio::test]
    async fn refuses_what_origin_cannot_do() {
        let origin = Origin::answering([]);
        let provider = provider(&origin);
        let refused = provider
            .run_action(&repository(), 7, PullRequestAction::UpdateBranch, None)
            .await
            .unwrap_err();
        assert_eq!(
            refused.detail,
            "Cursor Origin does not support update-branch."
        );
        for (error, detail) in [
            (
                provider.list_reviewer_candidates().unwrap_err(),
                "Cursor Origin does not list reviewer candidates.",
            ),
            (
                provider.set_reviewer_request().unwrap_err(),
                "Requesting reviewers is not supported for Cursor Origin yet.",
            ),
            (
                provider.set_reaction().unwrap_err(),
                "Reactions are not supported for Cursor Origin yet.",
            ),
        ] {
            assert_eq!(error.detail, detail);
        }
        assert!(origin.asked().is_empty());
    }

    #[tokio::test]
    async fn leaves_a_merge_on_an_open_parent_to_origin() {
        let mut stacked = pull(7);
        stacked["stack"] = json!({ "parentPullRequest": { "number": "6" } });
        let origin = Origin::answering([(200, stacked), (200, pull(6))]);
        let error = provider(&origin)
            .run_action(&repository(), 7, PullRequestAction::Merge, None)
            .await
            .unwrap_err();
        assert_eq!(
            error.detail,
            "This pull request is stacked on #6. Merge #6 first, or merge the stack on Cursor Origin."
        );
        assert_eq!(origin.asked().len(), 2);
    }

    #[tokio::test]
    async fn merges_and_forgets_what_was_read() {
        let origin = Origin::answering([(200, pull(7)), (200, json!({}))]);
        let provider = provider(&origin);
        provider
            .run_action(
                &repository(),
                7,
                PullRequestAction::Merge,
                Some(PullRequestMergeMethod::Squash),
            )
            .await
            .unwrap();
        assert!(provider.last_seen().is_empty());
        let requests = origin.requests.lock().unwrap().clone();
        assert_eq!(
            requests[1],
            (
                "POST repos/acme/shop/pulls/7/merge".to_owned(),
                Some(json!({ "mergeMethod": "squash" }))
            )
        );
    }

    #[tokio::test]
    async fn sends_each_write_to_its_route() {
        let origin = Origin::answering(std::iter::repeat_n((200, json!({})), 6));
        let provider = provider(&origin);
        let input = repository();
        let at = |kind: &str, side: Option<&str>| PullRequestReviewCommentDraft {
            path: "a.rs".to_owned(),
            old_path: None,
            position: PullRequestReviewPosition {
                kind: kind.to_owned(),
                new_line: Some(2),
                old_line: Some(1),
                side: side.map(str::to_owned),
            },
            start_position: None,
            body: "b".to_owned(),
        };
        provider
            .submit_review(
                &input,
                7,
                PullRequestReviewVerdict::RequestChanges,
                "no",
                &[
                    at("deleted", None),
                    at("added", None),
                    at("context", Some("left")),
                ],
            )
            .await
            .unwrap();
        provider
            .run_action(&input, 7, PullRequestAction::Close, None)
            .await
            .unwrap();
        provider
            .update_change_request(&input, 7, Some("T"), None)
            .await
            .unwrap();
        provider
            .update_comment(&input, 7, "c 1", "b")
            .await
            .unwrap();
        provider
            .reply_to_thread(&input, 7, "t1", "b")
            .await
            .unwrap();
        provider
            .set_thread_resolution(&input, 7, "t/1", true)
            .await
            .unwrap();
        let inline = |side: &str, line: i64| {
            json!({ "body": "b", "inline": {
                "path": "a.rs", "side": side, "startLine": line, "endLine": line,
            } })
        };
        let requests = origin.requests.lock().unwrap().clone();
        let expected = [
            (
                "POST repos/acme/shop/pulls/7/reviews",
                json!({ "verdict": "request_changes", "body": "no", "comments": [
                    inline("left", 1), inline("right", 2), inline("left", 1),
                ] }),
            ),
            (
                "PATCH repos/acme/shop/pulls/7",
                json!({ "state": "closed" }),
            ),
            ("PATCH repos/acme/shop/pulls/7", json!({ "title": "T" })),
            (
                "PATCH repos/acme/shop/pulls/comments/c%201",
                json!({ "body": "b" }),
            ),
            (
                "POST repos/acme/shop/pulls/7/comments",
                json!({ "body": "b", "threadId": "t1" }),
            ),
            (
                "PATCH repos/acme/shop/pulls/threads/t%2F1",
                json!({ "resolved": true }),
            ),
        ]
        .map(|(line, body)| (line.to_owned(), Some(body)));
        assert_eq!(requests, expected);
    }
}
