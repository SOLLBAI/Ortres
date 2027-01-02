//! Port of `packages/source-control-forgejo/src/server/ForgejoPullRequestProvider.ts`,
//! lines 1-462, plus the rest of `getChangeRequestActivity`, which starts inside that range.
//!
//! `PullRequestProviderApi` in Rust is synchronous and `ForgejoCli.api` is not, so the reads
//! are inherent methods.
#![allow(dead_code)]
// The error carries the whole TS error value.
#![allow(clippy::result_large_err)]

use futures::{StreamExt, TryStreamExt};
use ortres_shared::js_text::js_trim;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::server_forgejo_issue_tracker::{
    Api, encode_uri_component, repo_path, search_params, set_param,
};
use crate::forge::source_control_forgejo::server_forgejo_cli::{
    ForgejoApiInput, ForgejoCliError, ForgejoRepositoryInput,
};
use crate::forge::source_control_forgejo::server_forgejo_required_checks::{
    ForgejoBranchStatusChecks, mark_required_forgejo_checks,
};
use crate::server_forgejo_pull_request_json::{
    self as forgejo_json, ForgejoComment, ForgejoCommit, ForgejoLabel, ForgejoPullRequest,
    ForgejoReaction, ForgejoRepository, ForgejoReview, ForgejoReviewComment, ForgejoStatus,
    ForgejoTimelineEvent, ForgejoUser, forgejo_actions_run_id, forgejo_actor,
    forgejo_auto_merge_scheduled, forgejo_change_request, forgejo_checks, forgejo_comment,
    forgejo_commit, forgejo_reactions, forgejo_review, forgejo_review_thread, forgejo_team_actor,
};
use crate::server_pull_request_provider::provider_diff_file_contents::{
    ProviderRepositoryRef, PullRequestAction, PullRequestCapabilities, PullRequestEditCapabilities,
    PullRequestListFilters, PullRequestMergeMethod, PullRequestReviewCapabilities,
    PullRequestReviewVerdict, PullRequestReviewerCapabilities, PullRequestUpdateMethod,
    UnavailableRequirement,
};
use crate::server_pull_request_provider::{
    ProviderChangeRequest, ProviderChangeRequestActivity, ProviderChangeRequestDetail,
    ProviderChangeRequestPage, ProviderChangeRequestSummary, ProviderCheckLog,
    ProviderCheckReference, ProviderCheckRerun, ProviderListCursor, PullRequestActor,
    PullRequestCheck, PullRequestComment, PullRequestCommit, PullRequestLabel,
    PullRequestMergeCapabilities, PullRequestProviderError, PullRequestReaction,
    PullRequestReviewThread, PullRequestThreadComment, PullRequestViewerPermissions,
    tail_log_lines,
};
use crate::server_source_control_host::SourceControlProcessOutput;

const KIND: &str = "forgejo";
mod by_id;

const USER_SEARCH_LIMIT: usize = 50;

/// `ForgejoUserSearch`.
#[derive(Debug, Clone, Deserialize)]
pub struct ForgejoUserSearch {
    pub data: Option<Vec<ForgejoUser>>,
}

/// `CAPABILITIES`.
pub fn capabilities() -> PullRequestCapabilities {
    PullRequestCapabilities {
        diff: true,
        viewed_files: Some("environment".to_string()),
        comment: true,
        actions: vec![
            PullRequestAction::Merge,
            PullRequestAction::EnableAutoMerge,
            PullRequestAction::DisableAutoMerge,
            PullRequestAction::Close,
            PullRequestAction::Reopen,
            PullRequestAction::UpdateBranch,
        ],
        merge_methods: vec![
            PullRequestMergeMethod::Merge,
            PullRequestMergeMethod::Squash,
            PullRequestMergeMethod::Rebase,
            PullRequestMergeMethod::FastForward,
        ],
        update_methods: Some(vec![
            PullRequestUpdateMethod::Merge,
            PullRequestUpdateMethod::Rebase,
        ]),
        search: false,
        reactions: Some(true),
        mentions: Some(true),
        reference_sigils: Some(Vec::new()),
        labels: Some(true),
        // Forgejo's public API has no thread replies/resolution or draft conversion endpoint.
        review: PullRequestReviewCapabilities {
            inline_comment: true,
            range_comment: None,
            reply: false,
            resolve: false,
            verdicts: vec![
                PullRequestReviewVerdict::Comment,
                PullRequestReviewVerdict::Approve,
                PullRequestReviewVerdict::RequestChanges,
            ],
        },
        reviewers: PullRequestReviewerCapabilities {
            request: true,
            list_candidates: true,
            search_candidates: Some(false),
        },
        edit: Some(PullRequestEditCapabilities {
            change_request: true,
            comment: true,
            maintainer_edits: None,
        }),
        delete_branch: None,
        stacks: None,
        stack_actions: None,
        stack_auto_merge: None,
        checks_always_report: None,
        withheld_file_diff: None,
    }
}

/// `UNAVAILABLE_REQUIREMENT`.
pub fn unavailable_requirement() -> UnavailableRequirement {
    UnavailableRequirement {
        missing: Some("Install Forgejo CLI (`fj` 0.6 or later) from https://codeberg.org/forgejo-contrib/forgejo-cli or Gitea CLI (`gt`) from https://gitea.com/gitea/cli to browse Forgejo pull requests.".to_string()),
        unauthenticated: Some("Authenticate your Forgejo or Gitea server with `fj --host <server-url> auth add-token` on the Ortres server. If fj is missing or unconfigured for that server, use `gt auth login`. A configured fj account must be repaired with fj.".to_string()),
    }
}

pub fn pull_path(repository: &str, number: u64) -> String {
    format!("{}/pulls/{number}", repo_path(repository))
}

pub fn issue_path(repository: &str, number: u64) -> String {
    format!("{}/issues/{number}", repo_path(repository))
}

/// Review IDs differ from the issue-comment IDs used by Forgejo's reactions API.
pub fn review_comment_id(review: &ForgejoReview) -> Option<String> {
    let (_, id) = review.html_url.as_deref()?.rsplit_once("#issuecomment-")?;
    let number = !id.is_empty() && !id.starts_with('0') && id.bytes().all(|b| b.is_ascii_digit());
    number.then(|| id.to_string())
}

/// `resolvePullRequestAuthorFilter` from the contracts, which `ortres-types` does not carry.
fn resolve_pull_request_author_filter(author: &str, viewer: &str) -> String {
    let trimmed = js_trim(author);
    let is_me = trimmed.eq_ignore_ascii_case("me") || trimmed.eq_ignore_ascii_case("@me");
    if !is_me || js_trim(viewer).is_empty() {
        trimmed.to_string()
    } else {
        viewer.to_string()
    }
}

fn actor(actor: forgejo_json::PullRequestActor) -> PullRequestActor {
    PullRequestActor {
        is_bot: None,
        login: actor.login,
        name: actor.name,
        avatar_url: actor.avatar_url,
    }
}

fn change_request(pr: &ForgejoPullRequest) -> ProviderChangeRequest {
    let mapped = forgejo_change_request(pr);
    ProviderChangeRequest {
        stack: None,
        number: mapped.number,
        title: mapped.title,
        url: mapped.url,
        author: mapped.author.map(actor),
        head_branch: mapped.head_branch,
        head_repository_name_with_owner: mapped.head_repository_name_with_owner,
        base_branch: mapped.base_branch,
        state: mapped.state,
        is_draft: mapped.is_draft,
        mergeability: mapped.mergeability,
        rebase_required: None,
        additions: mapped.additions,
        deletions: mapped.deletions,
        created_at: mapped.created_at,
        closed_at: mapped.closed_at,
        merged_at: mapped.merged_at,
        updated_at: mapped.updated_at,
        review_request_logins: mapped.review_request_logins,
        assignees: Some(mapped.assignees.into_iter().map(actor).collect()),
        labels: mapped
            .labels
            .into_iter()
            .map(|label| PullRequestLabel {
                name: label.name,
                color: label.color,
                description: label.description,
            })
            .collect(),
        review_decision: None,
        checks_state: None,
        visibility: None,
    }
}

fn comment(mapped: forgejo_json::PullRequestComment) -> PullRequestComment {
    PullRequestComment {
        id: mapped.id,
        kind: mapped.kind,
        author: mapped.author.map(actor),
        body: mapped.body,
        created_at: mapped.created_at,
        edited_at: mapped.edited_at,
        url: mapped.url,
        path: mapped.path,
        review_state: mapped.review_state,
        reactions: None,
        can_edit: None,
    }
}

fn thread_comment(comment: PullRequestComment) -> PullRequestThreadComment {
    PullRequestThreadComment {
        id: comment.id,
        author: comment.author,
        body: comment.body,
        created_at: comment.created_at,
        edited_at: comment.edited_at,
        url: comment.url,
        review_url: None,
        reactions: comment.reactions,
        can_edit: comment.can_edit,
    }
}

fn reactions_of(rows: &[ForgejoReaction], viewer: &str) -> Vec<PullRequestReaction> {
    forgejo_reactions(rows, viewer)
        .into_iter()
        .map(|reaction| PullRequestReaction {
            content: reaction.content,
            count: i64::try_from(reaction.count).unwrap_or(i64::MAX),
            actors: reaction.actors,
            viewer_has_reacted: reaction.viewer_has_reacted,
        })
        .collect()
}

fn permissions(
    repo: &ForgejoRepository,
    pr: &ForgejoPullRequest,
    viewer: &str,
) -> PullRequestViewerPermissions {
    let can_write = repo.permissions.as_ref().is_some_and(|p| p.push);
    let is_author = pr.user.as_ref().is_some_and(|user| user.login == viewer);
    let can_edit = can_write || is_author;
    let active = !repo.archived.unwrap_or(false);
    let actions = [
        ("merge", can_write),
        ("enable-auto-merge", can_write),
        ("disable-auto-merge", can_write),
        ("close", can_edit),
        ("reopen", can_edit),
        ("update-branch", can_write),
    ];
    let verdicts: &[&str] = if is_author {
        &["comment"]
    } else {
        &["comment", "approve", "request-changes"]
    };
    let update_methods: &[&str] = if !(active && can_write) {
        &[]
    } else if repo.allow_rebase_update.unwrap_or(false) {
        &["merge", "rebase"]
    } else {
        &["merge"]
    };
    let strings = |values: &[&str]| values.iter().map(|value| value.to_string()).collect();
    PullRequestViewerPermissions {
        stack_rebase: None,
        actions: actions
            .iter()
            .filter(|(_, allowed)| active && *allowed)
            .map(|(action, _)| action.to_string())
            .collect(),
        comment: active && (!pr.is_locked.unwrap_or(false) || can_write),
        resolve: false,
        verdicts: if active {
            strings(verdicts)
        } else {
            Vec::new()
        },
        request_reviewers: active && can_edit,
        labels: Some(active && can_write),
        update_methods: Some(strings(update_methods)),
        edit_change_request: None,
        maintainer_edits: None,
    }
}

/// Only the PATCH reply carries the pull request; merge and update reply with an empty body.
pub fn forgejo_action_summary(stdout: &str) -> Option<ProviderChangeRequestSummary> {
    let pr: ForgejoPullRequest = serde_json::from_str(stdout).ok()?;
    // A state PATCH does not recompute conflicts, so "unknown" there would hide a known conflict.
    let summary = change_request(&pr);
    Some(ProviderChangeRequestSummary {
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
        additions: pr.additions,
        deletions: pr.deletions,
        changed_files: None,
        review_decision: None,
        checks_state: None,
        mergeability: Some(summary.mergeability).filter(|value| value != "unknown"),
        rebase_required: None,
        stack: None,
        head_sha: Some(pr.head.sha.clone()).filter(|sha| !js_trim(sha).is_empty()),
        auto_merge_enabled: None,
        merge_queue: None,
        auto_merge_method: None,
    })
}

/// A provider error, with the CLI error it came from.
struct Failed {
    error: PullRequestProviderError,
    cli: Option<Box<ForgejoCliError>>,
}

impl From<Failed> for PullRequestProviderError {
    fn from(failed: Failed) -> Self {
        failed.error
    }
}

fn failure(operation: &str, detail: &str, cause: Option<String>) -> Failed {
    Failed {
        error: PullRequestProviderError {
            provider: KIND.to_string(),
            operation: operation.to_string(),
            reason: "failed".to_string(),
            detail: detail.to_string(),
            retry_at: None,
            access_hint: None,
            cause,
        },
        cli: None,
    }
}

/// Where a call is made from: `ForgejoRepositoryInput` without the reference.
#[derive(Debug, Clone, Copy)]
struct At<'a> {
    cwd: &'a str,
    repository: Option<&'a str>,
    host: Option<&'a str>,
}

fn at(input: &ProviderRepositoryRef) -> At<'_> {
    At {
        cwd: &input.cwd,
        repository: Some(&input.repository),
        host: Some(&input.host),
    }
}

/// The result of `readPage`.
struct Page<A> {
    rows: Vec<A>,
    more: bool,
}

/// The `link` header, lower-cased.
fn link_header(stderr: &str) -> Option<String> {
    let regex = regex::Regex::new(r"(?imR)^link:\s*(.*)$").ok()?;
    Some(
        regex
            .captures(stderr)?
            .get(1)?
            .as_str()
            .to_ascii_lowercase(),
    )
}

fn names_next(links: &str) -> bool {
    links.contains("rel=next") || links.contains("rel=\"next")
}

/// The input of `listChangeRequests`.
#[derive(Debug, Clone)]
pub struct ListChangeRequestsInput {
    pub repository: ProviderRepositoryRef,
    pub state: String,
    pub viewer: String,
    pub limit: usize,
    pub cursor: Option<ProviderListCursor>,
    pub filters: Option<PullRequestListFilters>,
}

pub struct ForgejoPullRequestProvider {
    api: Api,
}

impl ForgejoPullRequestProvider {
    /// `make`.
    pub fn make(api: Api) -> Self {
        Self { api }
    }

    async fn request(
        &self,
        input: At<'_>,
        path: &str,
    ) -> Result<SourceControlProcessOutput, Failed> {
        self.send(input, path, None, None).await
    }

    async fn send(
        &self,
        input: At<'_>,
        path: &str,
        method: Option<&str>,
        body: Option<Value>,
    ) -> Result<SourceControlProcessOutput, Failed> {
        (self.api)(ForgejoApiInput {
            base: ForgejoRepositoryInput {
                cwd: input.cwd.to_string(),
                repository: input.repository.map(str::to_string),
                reference: None,
                host: input.host.map(str::to_string),
            },
            path: path.to_string(),
            method: method.map(str::to_string),
            body,
        })
        .await
        .map_err(|error| {
            let reason = match error.reason.as_deref() {
                Some("missing-cli") => "missing-tool",
                Some("authentication") => "unauthenticated",
                Some("rate-limit") => "rate-limited",
                Some("not-found") => "not-found",
                _ => "failed",
            };
            let mut failed = failure(path, &error.detail, Some(error.to_string()));
            failed.error.reason = reason.to_string();
            failed.cli = Some(Box::new(error));
            failed
        })
    }

    async fn read<A: DeserializeOwned>(&self, input: At<'_>, path: &str) -> Result<A, Failed> {
        let result = self.request(input, path).await?;
        if result.stdout_truncated {
            return Err(failure(
                path,
                "Forgejo response exceeded the output limit.",
                None,
            ));
        }
        serde_json::from_str(&result.stdout).map_err(|cause| {
            failure(
                path,
                "Forgejo returned an invalid response.",
                Some(cause.to_string()),
            )
        })
    }

    async fn read_array<A: DeserializeOwned>(
        &self,
        input: At<'_>,
        path: &str,
    ) -> Result<Vec<A>, Failed> {
        let rows: Option<Vec<A>> = self.read(input, path).await?;
        Ok(rows.unwrap_or_default())
    }

    async fn read_page<A: DeserializeOwned>(
        &self,
        input: At<'_>,
        path: &str,
        index: usize,
    ) -> Result<Page<A>, Failed> {
        let separator = if path.contains('?') { "&" } else { "?" };
        let paged = format!("{path}{separator}limit=50&page={index}");
        let result = self.request(input, &paged).await?;
        if result.stdout_truncated {
            return Err(failure(
                path,
                "Forgejo response exceeded the output limit.",
                None,
            ));
        }
        let rows: Option<Vec<A>> = serde_json::from_str(&result.stdout).map_err(|cause| {
            failure(
                path,
                "Forgejo returned an invalid response.",
                Some(cause.to_string()),
            )
        })?;
        let rows = rows.unwrap_or_default();
        let more =
            !rows.is_empty() && link_header(&result.stderr).is_none_or(|links| names_next(&links));
        Ok(Page { rows, more })
    }

    /// Forgejo's default page limit is 50. Answers the items and whether they were cut short.
    async fn page<A: DeserializeOwned>(
        &self,
        input: At<'_>,
        path: &str,
    ) -> Result<(Vec<A>, bool), Failed> {
        let mut items = Vec::new();
        let mut index = 1;
        while items.len() < 500 {
            let next = self.read_page(input, path, index).await?;
            items.extend(next.rows);
            if !next.more {
                return Ok((items, false));
            }
            index += 1;
        }
        Ok((items, true))
    }

    async fn get_pull(&self, input: At<'_>, number: u64) -> Result<ForgejoPullRequest, Failed> {
        let path = pull_path(input.repository.unwrap_or_default(), number);
        self.read(input, &path).await
    }

    async fn get_repo(&self, input: At<'_>) -> Result<ForgejoRepository, Failed> {
        let path = repo_path(input.repository.unwrap_or_default());
        self.read(input, &path).await
    }

    async fn viewer_of(&self, input: At<'_>) -> Result<String, Failed> {
        let user: ForgejoUser = self.read(input, "user").await?;
        Ok(user.login)
    }

    pub async fn get_viewer(
        &self,
        cwd: &str,
        repository: Option<&str>,
        host: Option<&str>,
    ) -> Result<String, PullRequestProviderError> {
        let input = At {
            cwd,
            repository,
            host,
        };
        Ok(self.viewer_of(input).await?)
    }

    pub async fn get_permissions(
        &self,
        input: &ProviderRepositoryRef,
        number: u64,
    ) -> Result<PullRequestViewerPermissions, PullRequestProviderError> {
        let (repo, pr, viewer) = tokio::try_join!(
            self.get_repo(at(input)),
            self.get_pull(at(input), number),
            self.viewer_of(at(input)),
        )?;
        Ok(permissions(&repo, &pr, &viewer))
    }

    fn actions_run_id(check: &ProviderCheckReference) -> Option<String> {
        let id = check.native_id.as_deref()?;
        (!id.is_empty() && id.chars().all(|c| c.is_ascii_digit())).then(|| id.to_owned())
    }

    pub async fn get_check_logs(
        &self,
        input: &ProviderRepositoryRef,
        checks: &[ProviderCheckReference],
        tail_lines: usize,
    ) -> Result<Vec<ProviderCheckLog>, PullRequestProviderError> {
        const NOT_A_RUN: &str = "This check is not a Forgejo Actions run.";
        const EMPTY_LOG: &str = "Forgejo returned no logs for this run.";
        const LOG_TOO_LARGE: &str = "The log is larger than 16 MiB; this is its beginning.";
        let at = at(input);
        let repository = repo_path(&input.repository);
        let mut logs = Vec::new();
        for check in checks {
            let Some(run) = Self::actions_run_id(check) else {
                logs.push(ProviderCheckLog {
                    name: check.name.clone(),
                    url: check.url.clone(),
                    log: None,
                    truncated: false,
                    detail: Some(NOT_A_RUN.to_owned()),
                });
                continue;
            };
            let jobs_path = format!("{repository}/actions/runs/{run}/jobs");
            let jobs = match self.read::<Vec<Value>>(at, &jobs_path).await {
                Ok(jobs) => jobs,
                Err(failed) => {
                    logs.push(ProviderCheckLog {
                        name: check.name.clone(),
                        url: check.url.clone(),
                        log: None,
                        truncated: false,
                        detail: Some(failed.error.detail),
                    });
                    continue;
                }
            };
            let failed: Vec<&Value> = jobs
                .iter()
                .filter(|job| {
                    matches!(
                        job["status"].as_str(),
                        Some("failure" | "error" | "cancelled")
                    ) || matches!(
                        job["conclusion"].as_str(),
                        Some("failure" | "cancelled" | "timed_out" | "startup_failure")
                    )
                })
                .collect();
            let selected = if failed.is_empty() {
                jobs.iter().collect()
            } else {
                failed
            };
            let mut parts: Vec<String> = Vec::new();
            let mut truncated = false;
            let mut detail = None;
            for job in selected {
                let Some(id) = job["id"].as_i64() else {
                    continue;
                };
                let path = format!("{repository}/actions/runs/{run}/jobs/{id}/logs");
                let output = self
                    .request(at, &path)
                    .await
                    .map_err(PullRequestProviderError::from)?;
                truncated |= output.stdout_truncated;
                if output.stdout_truncated {
                    detail = Some(LOG_TOO_LARGE.to_owned());
                }
                if !output.stdout.is_empty() {
                    parts.push(output.stdout);
                }
            }
            if parts.is_empty() {
                logs.push(ProviderCheckLog {
                    name: check.name.clone(),
                    url: check.url.clone(),
                    log: None,
                    truncated: false,
                    detail: Some(detail.unwrap_or_else(|| EMPTY_LOG.to_owned())),
                });
                continue;
            }
            let combined = parts.join("\n");
            let (log, cut) = tail_log_lines(&combined, tail_lines);
            logs.push(ProviderCheckLog {
                name: check.name.clone(),
                url: check.url.clone(),
                log: Some(log),
                truncated: truncated || cut,
                detail,
            });
        }
        Ok(logs)
    }

    pub async fn rerun_checks(
        &self,
        input: &ProviderRepositoryRef,
        checks: &[ProviderCheckReference],
    ) -> Result<Vec<ProviderCheckRerun>, PullRequestProviderError> {
        const NOT_A_RUN: &str = "This check is not a Forgejo Actions run.";
        let at = at(input);
        let repository = repo_path(&input.repository);
        let located: Vec<(&ProviderCheckReference, Option<String>)> = checks
            .iter()
            .map(|check| (check, Self::actions_run_id(check)))
            .collect();
        let mut runs: Vec<String> = Vec::new();
        for (_, run) in &located {
            if let Some(run) = run
                && !runs.contains(run)
            {
                runs.push(run.clone());
            }
        }
        let mut outcomes: std::collections::HashMap<String, Option<String>> =
            std::collections::HashMap::new();
        for run in runs {
            let path = format!("{repository}/actions/runs/{run}/rerun");
            let detail = match self.send(at, &path, Some("POST"), None).await {
                Ok(_) => None,
                Err(failed) => Some(failed.error.detail),
            };
            outcomes.insert(run, detail);
        }
        Ok(located
            .into_iter()
            .map(|(check, run)| {
                let detail = match run {
                    None => Some(NOT_A_RUN.to_owned()),
                    Some(run) => outcomes.remove(&run).unwrap_or(None),
                };
                ProviderCheckRerun {
                    name: check.name.clone(),
                    rerun: detail.is_none(),
                    detail,
                }
            })
            .collect())
    }

    async fn read_checks(
        &self,
        input: At<'_>,
        pr: &ForgejoPullRequest,
    ) -> Result<Vec<PullRequestCheck>, Failed> {
        let repository = repo_path(input.repository.unwrap_or_default());
        let segments: Vec<String> = pr
            .base
            .ref_field
            .split('/')
            .map(encode_uri_component)
            .collect();
        let branch_path = format!("{repository}/branches/{}", segments.join("/"));
        let branch = async {
            match self
                .read::<ForgejoBranchStatusChecks>(input, &branch_path)
                .await
            {
                Err(failed)
                    if failed.cli.as_ref().is_some_and(|cli| {
                        matches!(cli.reason.as_deref(), Some("forbidden" | "not-found"))
                    }) =>
                {
                    Ok(ForgejoBranchStatusChecks {
                        enable_status_check: None,
                        status_check_contexts: None,
                    })
                }
                result => result,
            }
        };
        let statuses_path = format!(
            "{repository}/statuses/{}?sort=recentupdate",
            encode_uri_component(&pr.head.sha)
        );
        let ((statuses, _), policy) =
            tokio::try_join!(self.page::<ForgejoStatus>(input, &statuses_path), branch,)?;
        let checks: Vec<Value> = forgejo_checks(&statuses, &pr.html_url)
            .into_iter()
            .map(|check| {
                let mut value = json!({
                    "name": check.name,
                    "status": check.status,
                    "description": check.description,
                    "url": check.url,
                });
                if let Some(native_id) = check.url.as_deref().and_then(forgejo_actions_run_id) {
                    value["nativeId"] = json!(native_id);
                }
                value
            })
            .collect();
        mark_required_forgejo_checks(&checks, &policy)
            .into_iter()
            .map(|check| {
                serde_json::from_value(check).map_err(|cause| {
                    failure(
                        &statuses_path,
                        "Forgejo returned an invalid response.",
                        Some(cause.to_string()),
                    )
                })
            })
            .collect()
    }

    pub async fn list_change_requests(
        &self,
        input: &ListChangeRequestsInput,
    ) -> Result<ProviderChangeRequestPage, PullRequestProviderError> {
        let repository = at(&input.repository);
        let path = repo_path(&input.repository.repository);
        let offset = input
            .cursor
            .as_ref()
            .map_or(0, |cursor| usize::try_from(cursor.delivered).unwrap_or(0));
        let mut items: Vec<ProviderChangeRequest> = Vec::new();
        let state = match input.state.as_str() {
            "merged" => "closed",
            state => state,
        };
        let mut params: Vec<(&str, String)> = vec![
            ("state", state.to_string()),
            ("sort", "recentupdate".to_string()),
        ];
        let filters = input.filters.as_ref();
        // Several `labels` match a pull request holding any of them but list it once per label it
        // holds, which would throw the row offset off, so one required label is all Forgejo is
        // asked for. The service narrows the rest.
        let single = filters
            .and_then(|filters| filters.labels.as_ref())
            .and_then(|groups| groups.iter().find(|group| group.len() == 1))
            .and_then(|group| group.first());
        if let Some(single) = single {
            let (labels, _) = self
                .page::<ForgejoLabel>(repository, &format!("{path}/labels"))
                .await?;
            let wanted = js_trim(single).to_lowercase();
            if let Some(label) = labels
                .iter()
                .find(|label| label.name.to_lowercase() == wanted)
            {
                set_param(&mut params, "labels", &label.id.to_string());
            }
        }
        let author = filters.and_then(|filters| filters.author.as_ref());
        if let Some(author) = author {
            let poster = resolve_pull_request_author_filter(author, &input.viewer);
            set_param(&mut params, "poster", &poster);
        }
        let query = format!("{path}/pulls?{}", search_params(&params));
        // Self-hosted servers may cap pages below 50. Establish their actual page size before
        // translating the service's row offset into an API page number.
        let first: Page<Option<ForgejoPullRequest>> =
            match self.read_page(repository, &query, 1).await {
                Ok(first) => first,
                // Forgejo answers a `poster` naming no account with a 400: nobody to list for.
                Err(failed)
                    if author.is_some()
                        && failed
                            .cli
                            .as_ref()
                            .is_some_and(|cli| cli.http_status == Some(400)) =>
                {
                    return Ok(ProviderChangeRequestPage {
                        items,
                        truncated: false,
                        cursor_advance: None,
                        resume_after: None,
                        continues: false,
                    });
                }
                Err(failed) => return Err(failed.into()),
            };
        let page_size = match first.rows.len() {
            0 => 50,
            length => length,
        };
        let first_index = offset / page_size + 1;
        let mut consumed = 0_usize;
        let mut more = true;
        let mut first = Some(first);
        // Forgejo has no `merged` list state: `state=closed` returns merged and
        // closed-unmerged rows alike, so rows are filtered by their mapped state and
        // only matching rows count toward the requested limit.
        let mut index = first_index;
        while more && items.len() < input.limit {
            let result = match first.take().filter(|_| index == 1) {
                Some(result) => result,
                None => self.read_page(repository, &query, index).await?,
            };
            let start = if index == first_index {
                offset % page_size
            } else {
                0
            };
            let count_before = consumed;
            for row in result.rows.iter().skip(start) {
                if items.len() >= input.limit {
                    break;
                }
                consumed += 1;
                let Some(row) = row else {
                    continue;
                };
                let mapped = change_request(row);
                if input.state != "all" && mapped.state != input.state {
                    continue;
                }
                items.push(mapped);
            }
            more = result.more || result.rows.len() > start + (consumed - count_before);
            index += 1;
        }
        Ok(ProviderChangeRequestPage {
            items,
            truncated: more,
            cursor_advance: Some(i64::try_from(consumed).unwrap_or(i64::MAX)),
            resume_after: None,
            continues: true,
        })
    }

    pub async fn get_change_request_preview(
        &self,
        input: &ProviderRepositoryRef,
        number: u64,
    ) -> Result<ProviderChangeRequest, PullRequestProviderError> {
        Ok(change_request(&self.get_pull(at(input), number).await?))
    }

    pub async fn get_change_request_summary(
        &self,
        input: &ProviderRepositoryRef,
        number: u64,
    ) -> Result<ProviderChangeRequest, PullRequestProviderError> {
        self.get_change_request_preview(input, number).await
    }

    /// The change request's state and its checks.
    pub async fn get_change_request_checks(
        &self,
        input: &ProviderRepositoryRef,
        number: u64,
    ) -> Result<(String, Vec<PullRequestCheck>), PullRequestProviderError> {
        let pr = self.get_pull(at(input), number).await?;
        let state = change_request(&pr).state;
        Ok((state, self.read_checks(at(input), &pr).await?))
    }

    /// Auto merge lives in the issue timeline, which is open ended, so only a complete read can
    /// tell whether it is scheduled.
    async fn read_auto_merge(&self, input: At<'_>, number: u64) -> Option<bool> {
        let path = format!(
            "{}/timeline",
            issue_path(input.repository.unwrap_or_default(), number)
        );
        match self.page::<ForgejoTimelineEvent>(input, &path).await {
            Ok((events, truncated)) if !truncated => Some(forgejo_auto_merge_scheduled(&events)),
            Ok(_) => None,
            Err(failed) => {
                tracing::warn!(error = ?failed.error, "could not read Forgejo auto-merge state");
                None
            }
        }
    }

    pub async fn get_change_request(
        &self,
        input: &ProviderRepositoryRef,
        number: u64,
    ) -> Result<ProviderChangeRequestDetail, PullRequestProviderError> {
        let (pr, repo, viewer) = tokio::try_join!(
            self.get_pull(at(input), number),
            self.get_repo(at(input)),
            self.viewer_of(at(input)),
        )?;
        let auto_merge = async {
            if pr.state == "open" {
                self.read_auto_merge(at(input), number).await
            } else {
                None
            }
        };
        let (checks, auto_merge_enabled) =
            tokio::join!(self.read_checks(at(input), &pr), auto_merge);
        let checks = checks?;
        let viewer_permissions = permissions(&repo, &pr, &viewer);
        let base = change_request(&pr);
        let base_comparison = match pr.merge_base.as_deref().filter(|sha| !sha.is_empty()) {
            None => "unknown",
            Some(sha) if sha == pr.base.sha => "up-to-date",
            Some(_) => "behind",
        };
        Ok(ProviderChangeRequestDetail {
            stack: base.stack,
            number: base.number,
            title: base.title,
            url: base.url,
            author: base.author,
            head_branch: base.head_branch,
            head_repository_name_with_owner: base.head_repository_name_with_owner,
            base_branch: base.base_branch,
            state: base.state,
            is_draft: base.is_draft,
            mergeability: base.mergeability,
            rebase_required: None,
            additions: base.additions,
            deletions: base.deletions,
            created_at: base.created_at,
            updated_at: base.updated_at,
            review_request_logins: base.review_request_logins,
            labels: base.labels,
            review_decision: None,
            checks_state: None,
            visibility: None,
            maintainer_can_modify: None,
            head_sha: Some(pr.head.sha.clone()),
            merge_commit_sha: pr.merge_commit_sha.clone().filter(|sha| !sha.is_empty()),
            merged_by: forgejo_actor(pr.merged_by.as_ref()).map(actor),
            body: pr.body.clone().unwrap_or_default(),
            changed_files: pr.changed_files.unwrap_or(0),
            merged_at: base.merged_at,
            closed_at: base.closed_at,
            reviewers: pr
                .requested_reviewers
                .iter()
                .flatten()
                .filter_map(|user| forgejo_actor(Some(user)))
                .chain(
                    pr.requested_reviewers_teams
                        .iter()
                        .flatten()
                        .filter_map(|team| forgejo_team_actor(team.as_ref())),
                )
                .map(actor)
                .collect(),
            checks,
            base_comparison: Some(base_comparison.to_string()),
            viewer_permissions,
            merge_capabilities: PullRequestMergeCapabilities {
                merge: repo.allow_merge_commits.unwrap_or(true),
                squash: repo.allow_squash_merge.unwrap_or(true),
                rebase: repo.allow_rebase.unwrap_or(true),
                // Added in Forgejo 7; older servers cannot fast-forward-only merge.
                fast_forward: Some(repo.allow_fast_forward_only_merge.unwrap_or(false)),
                merge_trains_enabled: None,
            },
            behind_by: None,
            auto_merge_enabled,
            auto_merge_method: None,
            unresolved_threads_block_merge: None,
            workflow_approvals_required: None,
            merge_queue: None,
            merge_queue_removal: None,
        })
    }

    pub async fn get_change_request_activity(
        &self,
        input: &ProviderRepositoryRef,
        number: u64,
    ) -> Result<ProviderChangeRequestActivity, PullRequestProviderError> {
        let repository = at(input);
        let issue = issue_path(&input.repository, number);
        let pull = pull_path(&input.repository, number);
        let comments_path = format!("{issue}/comments");
        let reviews_path = format!("{pull}/reviews");
        // Commit file lists can exceed the output limit on large merges.
        let commits_path = format!("{pull}/commits?files=false&verification=false");
        let reactions_path = format!("{issue}/reactions");
        let (mut comments, reviews, commits, reactions, viewer) = tokio::try_join!(
            // Issue comments ignore page/limit; fetch this unpaginated endpoint once.
            self.read_array::<ForgejoComment>(repository, &comments_path),
            self.page::<ForgejoReview>(repository, &reviews_path),
            self.page::<ForgejoCommit>(repository, &commits_path),
            self.page::<ForgejoReaction>(repository, &reactions_path),
            self.viewer_of(repository),
        )?;
        let comments_truncated = comments.len() > 500;
        comments.truncate(500);
        let (reviews, reviews_truncated) = reviews;

        let pending: Vec<_> = reviews
            .iter()
            .filter(|review| review.comments_count > 0 && review.state != "PENDING")
            .map(|review| {
                let path = format!("{pull}/reviews/{}/comments", review.id);
                async move {
                    self.read_array::<ForgejoReviewComment>(repository, &path)
                        .await
                }
            })
            .collect();
        let review_comments: Vec<Vec<ForgejoReviewComment>> = futures::stream::iter(pending)
            .buffered(4)
            .try_collect()
            .await?;
        let mut inline: Vec<ForgejoReviewComment> = review_comments.into_iter().flatten().collect();
        let all_inline = inline.len();
        inline.truncate(500);
        let inline_comment = |review_comment: &ForgejoReviewComment| {
            comment(forgejo_comment(&ForgejoComment {
                id: review_comment.id,
                body: review_comment.body.clone(),
                user: review_comment.user.clone(),
                created_at: review_comment.created_at.clone(),
                updated_at: review_comment.updated_at.clone(),
                html_url: review_comment.html_url.clone(),
            }))
        };

        let mut entries: Vec<(PullRequestComment, Option<String>)> = comments
            .iter()
            .map(|row| (comment(forgejo_comment(row)), Some(row.id.to_string())))
            .collect();
        entries.extend(
            reviews
                .iter()
                .filter(|review| review.state != "PENDING" && review.state != "REQUEST_REVIEW")
                .map(|review| (comment(forgejo_review(review)), review_comment_id(review))),
        );
        entries.extend(inline.iter().map(|row| {
            let mut mapped = inline_comment(row);
            mapped.kind = "review-comment".to_string();
            mapped.path = Some(row.path.clone());
            (mapped, Some(row.id.to_string()))
        }));

        let viewer_login = viewer.as_str();
        let pending: Vec<_> = entries
            .into_iter()
            .map(|(mut entry, reaction_id)| async move {
                let rows: Vec<ForgejoReaction> = match reaction_id {
                    None => Vec::new(),
                    Some(id) => {
                        let path = format!(
                            "{}/issues/comments/{id}/reactions",
                            repo_path(&input.repository)
                        );
                        self.read_array(repository, &path).await?
                    }
                };
                entry.reactions = Some(reactions_of(&rows, viewer_login));
                Ok::<_, Failed>(entry)
            })
            .collect();
        let mut timeline: Vec<PullRequestComment> = futures::stream::iter(pending)
            .buffered(4)
            .try_collect()
            .await?;
        // The last entry with an id wins, as in a `Map`.
        let review_threads = inline
            .iter()
            .map(|row| {
                let id = row.id.to_string();
                let first = timeline
                    .iter()
                    .rev()
                    .find(|entry| entry.id == id)
                    .cloned()
                    .unwrap_or_else(|| inline_comment(row));
                let thread = forgejo_review_thread(row);
                PullRequestReviewThread {
                    id: thread.id,
                    path: thread.path,
                    line: thread.line,
                    side: thread.side,
                    is_resolved: thread.is_resolved,
                    is_outdated: thread.is_outdated,
                    comments: vec![thread_comment(first)],
                    comment_count: None,
                    next_comments_cursor: None,
                    can_resolve: None,
                }
            })
            .collect();
        timeline.sort_by(|a, b| a.created_at.cmp(&b.created_at));
        Ok(ProviderChangeRequestActivity {
            author: None,
            reviewers: None,
            comment_count: i64::try_from(timeline.len()).unwrap_or(i64::MAX),
            comments: timeline,
            comments_truncated: comments_truncated
                || reviews_truncated
                || all_inline > inline.len(),
            review_threads_truncated: None,
            review_threads,
            overview_threads: None,
            commits: commits
                .0
                .iter()
                .map(|row| {
                    let commit = forgejo_commit(row);
                    PullRequestCommit {
                        oid: commit.oid,
                        message_headline: commit.message_headline,
                        committed_date: commit.committed_date,
                        additions: commit.additions,
                        deletions: commit.deletions,
                        authors: Some(commit.authors.into_iter().map(actor).collect()),
                    }
                })
                .collect(),
            reactions: Some(reactions_of(&reactions.0, &viewer)),
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn provider(
        respond: impl Fn(&str) -> Value + Send + Sync + 'static,
    ) -> ForgejoPullRequestProvider {
        ForgejoPullRequestProvider::make(Arc::new(move |input| {
            let stdout = respond(&input.path).to_string();
            Box::pin(async move {
                Ok(SourceControlProcessOutput {
                    exit_code: json!(0),
                    stdout,
                    stderr: String::new(),
                    stdout_truncated: false,
                    stderr_truncated: false,
                    stdout_invalid_utf8: None,
                    stderr_invalid_utf8: None,
                })
            })
        }))
    }

    fn reference() -> ProviderRepositoryRef {
        ProviderRepositoryRef {
            cwd: "/forgejo".into(),
            repository: "maria/project".into(),
            host: "forge.example:3000".into(),
        }
    }

    fn row(number: u32, state: &str, merged: bool) -> Value {
        json!({
            "number": number, "title": format!("Pull request {number}"), "body": "",
            "html_url": format!("https://forge.example:3000/maria/project/pulls/{number}"),
            "user": { "login": "maria" }, "state": state, "merged": merged, "mergeable": true,
            "head": { "ref": "feature", "sha": "head-sha", "repo": null },
            "base": { "ref": "main", "sha": "base-sha", "repo": null },
            "merge_base": "base-sha",
            "created_at": "2026-10-12T00:00:00Z", "updated_at": "2026-10-12T00:00:00Z",
            "closed_at": null, "merged_at": null, "labels": [],
        })
    }

    #[tokio::test]
    async fn filters_listed_pull_requests_by_the_requested_state() {
        let api = provider(|path| {
            let (path, query) = path.split_once('?').unwrap();
            assert_eq!(path, "repos/maria/project/pulls");
            if query.contains("page=1") && !query.contains("state=open") {
                json!([row(1, "closed", true), row(2, "closed", false)])
            } else {
                json!([])
            }
        });
        for (state, expected) in [
            ("merged", vec![1]),
            ("closed", vec![2]),
            ("all", vec![1, 2]),
            ("open", vec![]),
        ] {
            let page = api
                .list_change_requests(&ListChangeRequestsInput {
                    repository: reference(),
                    state: state.into(),
                    viewer: "maria".into(),
                    limit: 10,
                    cursor: None,
                    filters: None,
                })
                .await
                .unwrap();
            let numbers: Vec<_> = page.items.iter().map(|item| item.number).collect();
            assert_eq!(numbers, expected, "{state}");
        }
    }

    fn fast_forward_only(settings: Value) -> ForgejoPullRequestProvider {
        provider(move |path| match path.split('?').next().unwrap() {
            "user" => json!({ "login": "maria" }),
            "repos/maria/project" => {
                let mut repository = json!({
                    "full_name": "maria/project",
                    "permissions": { "push": true, "admin": true },
                });
                for (key, value) in settings.as_object().unwrap() {
                    repository[key] = value.clone();
                }
                repository
            }
            "repos/maria/project/pulls/3" => row(3, "open", false),
            "repos/maria/project/branches/main" => json!({}),
            _ => json!([]),
        })
    }

    #[tokio::test]
    async fn offers_a_fast_forward_merge_when_it_is_the_only_method() {
        let api = fast_forward_only(json!({
            "allow_merge_commits": false, "allow_squash_merge": false, "allow_rebase": false,
            "allow_rebase_explicit": false, "allow_fast_forward_only_merge": true,
            "default_merge_style": "fast-forward-only",
        }));
        let detail = api.get_change_request(&reference(), 3).await.unwrap();
        let allowed = detail.merge_capabilities;
        assert!(!allowed.merge && !allowed.squash && !allowed.rebase);
        assert_eq!(allowed.fast_forward, Some(true));
    }

    #[tokio::test]
    async fn lists_team_review_requests_alongside_people() {
        let api = provider(|path| match path.split('?').next().unwrap() {
            "user" => json!({ "login": "maria" }),
            "repos/maria/project" => json!({
                "full_name": "maria/project",
                "permissions": { "push": true, "admin": true },
                "allow_merge_commits": true,
                "allow_squash_merge": true,
                "allow_rebase": true,
            }),
            "repos/maria/project/pulls/3" => {
                let mut pull = row(3, "open", false);
                pull["requested_reviewers"] = json!([{ "login": "sam" }]);
                pull["requested_reviewers_teams"] = json!([
                    null,
                    { "name": "Docs", "organization": { "username": "acme" } },
                    { "name": "Infra" }
                ]);
                pull
            }
            "repos/maria/project/branches/main" => json!({}),
            "repos/maria/project/statuses/head-sha" => json!([]),
            "repos/maria/project/issues/3/timeline" => json!([]),
            _ => json!([]),
        });
        let detail = api.get_change_request(&reference(), 3).await.unwrap();
        let logins: Vec<String> = detail
            .reviewers
            .into_iter()
            .map(|reviewer| reviewer.login)
            .collect();
        assert_eq!(logins, ["sam", "acme/Docs", "Infra"]);
    }

    #[tokio::test]
    async fn does_not_offer_fast_forward_when_forgejo_omits_the_setting() {
        let api = fast_forward_only(json!({}));
        let detail = api.get_change_request(&reference(), 3).await.unwrap();
        assert_eq!(detail.merge_capabilities.fast_forward, Some(false));
        assert!(detail.merge_capabilities.merge);
    }

    #[tokio::test]
    async fn reads_action_job_logs_and_reruns_the_run() {
        let api = ForgejoPullRequestProvider::make(Arc::new(|input| {
            let path = input.path.clone();
            let method = input.method.clone();
            Box::pin(async move {
                let stdout = if path.ends_with("/logs") {
                    "line1\nline2\n".to_owned()
                } else if path.ends_with("/jobs") {
                    json!([{
                        "id": 9, "name": "unit", "status": "completed", "conclusion": "failure",
                    }])
                    .to_string()
                } else {
                    if path.ends_with("/rerun") {
                        assert_eq!(method.as_deref(), Some("POST"));
                    }
                    "{}".to_owned()
                };
                Ok(SourceControlProcessOutput {
                    exit_code: json!(0),
                    stdout,
                    stderr: String::new(),
                    stdout_truncated: false,
                    stderr_truncated: false,
                    stdout_invalid_utf8: None,
                    stderr_invalid_utf8: None,
                })
            })
        }));
        let check = ProviderCheckReference {
            name: "ci / unit".to_owned(),
            url: Some("https://forge.example:3000/maria/project/actions/runs/5".to_owned()),
            native_id: Some("5".to_owned()),
        };
        let logs = api
            .get_check_logs(&reference(), std::slice::from_ref(&check), 1)
            .await
            .unwrap();
        assert_eq!(logs[0].log.as_deref(), Some("line2"));
        assert_eq!(logs[0].detail, None);
        let reruns = api.rerun_checks(&reference(), &[check]).await.unwrap();
        assert!(reruns[0].rerun);
        assert_eq!(reruns[0].detail, None);
    }
}
