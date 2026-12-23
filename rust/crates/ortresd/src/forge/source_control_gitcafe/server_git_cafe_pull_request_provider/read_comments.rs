//! Port of `packages/source-control-gitcafe/src/server/GitCafePullRequestProvider.ts`,
//! lines 454-813.
#![allow(dead_code)]
// The error carries the whole TS error value.
#![allow(clippy::result_large_err)]

use futures::{StreamExt, TryStreamExt, stream};
use indexmap::IndexMap;
use reqwest::Method;
use serde_json::{Value, json};

use super::super::server_git_cafe_api::{encode_uri_component, search_params};
use super::super::server_git_cafe_pull_request_json::{
    GitCafeComments, GitCafeDiffFile, GitCafeDiffFiles, GitCafePullDetail, GitCafeStack,
    GitCafeStackEnvelope, PullState,
};
use super::{
    BranchCommit, CHANGES_PAGE_LIMIT, Changes, DIFF_FILES_BATCH, DiffCursor, DiffFiles,
    FAILED_STACK_STATES, Failed, GitCafePullRequestProvider, LINE_STATS_CACHE_SIZE,
    LINE_STATS_MAX_FILES, LineStats, LineTotals, Listed, MAX_CHANGE_PAGES, MergeOutcome,
    MergeOutcomeState, Principal, StackOutcome, Versioned, detailable_paths, failure, locked,
    pull_path, repository_path, stack_heads_current,
};
use crate::server_pull_request_provider::PullRequestProviderError;
use crate::server_pull_request_provider::provider_diff_file_contents::{
    ProviderRepositoryRef, PullRequestAction, PullRequestMergeMethod, PullRequestStackHead,
};

/// The input of `runAction`.
#[derive(Debug, Clone)]
pub struct RunActionInput {
    pub repository: ProviderRepositoryRef,
    pub number: i64,
    pub action: PullRequestAction,
    pub stack_number: Option<i64>,
    pub expected_stack_heads: Option<Vec<PullRequestStackHead>>,
    pub expected_head_sha: Option<String>,
    pub merge_method: Option<PullRequestMergeMethod>,
}

pub(super) fn is_check_failure(failed: &Failed) -> bool {
    matches!(
        failed.error.reason.as_str(),
        "not-found" | "forbidden" | "failed"
    )
}

pub(super) fn is_forbidden(failed: &Failed) -> bool {
    failed.status() == Some(403)
}

/// GitCafe offers no way to read a token's scopes, so reviewer controls show for anyone who may
/// edit the pull request; a token without the reviewer scopes learns which ones it lacks when it
/// uses them.
pub(super) fn explain_reviewer_scopes(operation: &str) -> impl Fn(Failed) -> Failed {
    move |failed| {
        if !is_forbidden(&failed) {
            return failed;
        }
        failure(
            operation,
            "This GitCafe token cannot request reviewers. It needs the pr:review:read and pr:reviewers:write scopes.",
            serde_json::to_string(&failed.error).ok(),
        )
    }
}

/// The name a contract enum has on the wire.
pub(super) fn wire_name(value: impl serde::Serialize) -> String {
    match serde_json::to_value(value) {
        Ok(Value::String(name)) => name,
        _ => String::new(),
    }
}

/// `toggleListed`'s `list`.
#[derive(Debug, Clone, Copy)]
pub(super) enum ToggledList {
    Reviewers,
    Labels,
}

impl ToggledList {
    fn name(self) -> &'static str {
        match self {
            Self::Reviewers => "reviewers",
            Self::Labels => "labels",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Reviewers => "actorIds",
            Self::Labels => "labelIds",
        }
    }
}

/// The commits a diff was read between.
#[derive(Debug, Clone)]
pub(super) struct Revision {
    pub(super) version: i64,
    pub(super) head_oid: String,
    pub(super) base_oid: String,
}

pub(super) struct DiffPage {
    pub(super) items: GitCafeDiffFiles,
    pub(super) revision: Revision,
    pub(super) next_cursor: Option<String>,
}

/// The input of `getDiff` and `getDiffFilePaths`.
#[derive(Debug, Clone, Copy)]
pub(super) struct DiffInput<'a> {
    pub(super) repository: &'a ProviderRepositoryRef,
    pub(super) number: i64,
    pub(super) cursor: Option<&'a str>,
    pub(super) commit: Option<&'a str>,
}

/// What `countLines` answers. Only `complete` stats may be held.
struct Counted {
    head_oid: Option<String>,
    complete: bool,
    stats: LineStats,
}

fn remember<V>(cache: &mut IndexMap<String, V>, key: String, value: V) {
    if cache.len() >= LINE_STATS_CACHE_SIZE {
        cache.shift_remove_index(0);
    }
    cache.insert(key, value);
}

impl GitCafePullRequestProvider {
    pub(super) async fn read_comments(
        &self,
        operation: &str,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Result<GitCafeComments, Failed> {
        let path = pull_path(operation, input, number)?;
        self.read_pages(operation, &input.host, &format!("{path}/comments"))
            .await
    }

    /// GitCafe replaces a pull request's whole reviewer or label list, so one toggle reads the
    /// list, changes it, and writes it back fenced on the pull request's version. The version is
    /// read first: a change landing between the two reads then fails the fence instead of being
    /// overwritten.
    pub(super) async fn toggle_listed(
        &self,
        operation: &str,
        (input, number): (&ProviderRepositoryRef, i64),
        list: ToggledList,
        ids: &[String],
        on: bool,
    ) -> Result<(), Failed> {
        let path = format!("{}/{}", pull_path(operation, input, number)?, list.name());
        let pull = self.read_pull(operation, input, number).await?;
        let listed: Listed = self.read_pages(operation, &input.host, &path).await?;
        let current: Vec<String> = listed.items.into_iter().map(|item| item.id).collect();
        let next: Vec<&String> = if on {
            let mut next: Vec<&String> = Vec::new();
            for id in current.iter().chain(ids) {
                if !next.contains(&id) {
                    next.push(id);
                }
            }
            next
        } else {
            current.iter().filter(|id| !ids.contains(id)).collect()
        };
        if next.len() == current.len() {
            return Ok(());
        }
        let mut body = json!({ "expectedVersion": pull.version });
        body[list.key()] = json!(next);
        self.write::<Versioned>(operation, &input.host, Method::PUT, path, Some(body))
            .await?;
        Ok(())
    }

    /// GitCafe's stack lists no heads, and they are what a land or restack is fenced on, so each
    /// open layer's pull is read.
    pub(super) async fn read_stack(
        &self,
        operation: &str,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Result<Option<GitCafeStack>, Failed> {
        let path = pull_path(operation, input, number)?;
        let envelope: GitCafeStackEnvelope = self
            .read(operation, &input.host, format!("{path}/stack"))
            .await?;
        let Some(mut stack) = envelope.stack else {
            return Ok(None);
        };
        let reads: Vec<_> = std::mem::take(&mut stack.members)
            .into_iter()
            .map(|mut member| async move {
                if member.state != PullState::Merged {
                    let pull = self
                        .read_pull(operation, input, member.pull_request_number)
                        .await?;
                    member.head_oid = pull.head_oid.or(member.head_oid);
                }
                Ok::<_, Failed>(member)
            })
            .collect();
        stack.members = stream::iter(reads).buffered(4).try_collect().await?;
        Ok(Some(stack))
    }

    pub(super) async fn read_diff_page(
        &self,
        operation: &str,
        input: DiffInput<'_>,
        limit: usize,
    ) -> Result<DiffPage, Failed> {
        if input.commit.is_some() {
            return Err(failure(
                operation,
                "GitCafe commit diffs are not supported yet.",
                None,
            ));
        }
        let cursor = input
            .cursor
            .map(serde_json::from_str::<DiffCursor>)
            .transpose()
            .map_err(|cause| {
                failure(
                    operation,
                    "Invalid GitCafe diff cursor.",
                    Some(cause.to_string()),
                )
            })?;
        // A pull without a head yet has nothing to pin; its version still is.
        let (version, expected_head) = match &cursor {
            Some(cursor) => (cursor.version, Some(cursor.head_oid.clone())),
            None => {
                let pull = self
                    .read_pull(operation, input.repository, input.number)
                    .await?;
                (pull.version, pull.head_oid)
            }
        };
        let path = pull_path(operation, input.repository, input.number)?;
        let mut query = vec![
            ("expectedVersion", version.to_string()),
            ("limit", limit.to_string()),
        ];
        query.extend(
            cursor
                .as_ref()
                .map(|cursor| ("after", cursor.after.clone())),
        );
        let page: Changes = self
            .read(
                operation,
                &input.repository.host,
                format!("{path}/changes?{}", search_params(&query)),
            )
            .await?;
        if page.version != version
            || expected_head.is_some_and(|head| page.head_oid != head)
            || cursor
                .as_ref()
                .is_some_and(|cursor| cursor.base_oid != page.comparison_base_oid)
        {
            return Err(failure(
                operation,
                "GitCafe answered from a different revision of the pull request. Refresh the diff.",
                None,
            ));
        }
        if cursor.is_some_and(|cursor| page.next.as_ref() == Some(&cursor.after)) {
            return Err(failure(
                operation,
                "GitCafe returned a repeated diff page cursor.",
                None,
            ));
        }
        let revision = Revision {
            version,
            head_oid: page.head_oid,
            base_oid: page.comparison_base_oid,
        };
        let next_cursor = page
            .next
            .map(|after| {
                serde_json::to_string(&DiffCursor {
                    version,
                    head_oid: revision.head_oid.clone(),
                    base_oid: revision.base_oid.clone(),
                    after,
                })
            })
            .transpose()
            .map_err(|cause| {
                failure(
                    operation,
                    "Invalid GitCafe diff cursor.",
                    Some(cause.to_string()),
                )
            })?;
        Ok(DiffPage {
            items: page.items,
            revision,
            next_cursor,
        })
    }

    pub(super) async fn read_diff_files(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        revision: &Revision,
        paths: &[String],
    ) -> Result<GitCafeDiffFiles, Failed> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let path = pull_path("getDiff", input, number)?;
        let files: DiffFiles = self
            .write(
                "getDiff",
                &input.host,
                Method::POST,
                format!("{path}/diff-files"),
                Some(json!({ "paths": paths, "expectedVersion": revision.version })),
            )
            .await?;
        if files.version != revision.version
            || files.head_oid != revision.head_oid
            || files.comparison_base_oid != revision.base_oid
        {
            return Err(failure(
                "getDiff",
                "GitCafe answered from a different revision of the pull request. Refresh the diff.",
                None,
            ));
        }
        Ok(files.items)
    }

    pub(super) async fn run_stack_action(
        &self,
        input: &RunActionInput,
        stack_number: i64,
    ) -> Result<(), Failed> {
        let land = input.action == PullRequestAction::Merge;
        let operation = if land {
            "landStackThrough"
        } else {
            "restackStack"
        };
        if !land && input.action != PullRequestAction::UpdateBranch {
            return Err(failure(
                operation,
                format!("GitCafe cannot {} a stack.", wire_name(input.action)),
                None,
            ));
        }
        let repository = &input.repository;
        let stack = self
            .read_stack(operation, repository, input.number)
            .await?
            .filter(|stack| stack.number == stack_number)
            .filter(|stack| {
                input
                    .expected_stack_heads
                    .as_ref()
                    .is_some_and(|heads| stack_heads_current(stack, input.number, land, heads))
            });
        let Some(stack) = stack else {
            return Err(failure(
                operation,
                "The stack changed since it was read. Refresh it and try again.",
                None,
            ));
        };
        let base = repository_path(operation, repository)?;
        let mut body = json!({
            "expectedRevision": stack.revision,
            "requestId": uuid::Uuid::new_v4().to_string(),
        });
        if land {
            let method = input.merge_method.unwrap_or(PullRequestMergeMethod::Merge);
            body["throughPullRequestNumber"] = json!(input.number);
            body["strategy"] = json!(method);
        }
        let step = if land { "land-through" } else { "restack" };
        let outcome: StackOutcome = self
            .write(
                operation,
                &repository.host,
                Method::POST,
                format!("{base}/pulls/stacks/{}/{step}", stack.number),
                Some(body),
            )
            .await?;
        if FAILED_STACK_STATES.contains(&outcome.state.as_str()) {
            return Err(failure(
                operation,
                format!("GitCafe's stack operation {}.", outcome.state),
                None,
            ));
        }
        Ok(())
    }

    async fn count_lines(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        version: i64,
    ) -> Result<Counted, Failed> {
        let operation = "getChangeRequest";
        let path = pull_path(operation, input, number)?;
        let mut files: Vec<GitCafeDiffFile> = Vec::new();
        let mut revision: Option<Revision> = None;
        let mut after: Option<String> = None;
        for _ in 0..MAX_CHANGE_PAGES {
            let mut query = vec![
                ("expectedVersion", version.to_string()),
                ("limit", CHANGES_PAGE_LIMIT.to_string()),
            ];
            query.extend(after.as_ref().map(|after| ("after", after.clone())));
            let batch: Changes = self
                .read(
                    operation,
                    &input.host,
                    format!("{path}/changes?{}", search_params(&query)),
                )
                .await?;
            revision.get_or_insert(Revision {
                version: batch.version,
                head_oid: batch.head_oid,
                base_oid: batch.comparison_base_oid,
            });
            let is_empty = batch.items.is_empty();
            files.extend(batch.items);
            let previous = std::mem::replace(&mut after, batch.next);
            if after.is_none() || after == previous || is_empty {
                break;
            }
        }
        let changed_files = i64::try_from(files.len()).unwrap_or(i64::MAX);
        let Some(revision) = revision else {
            return Ok(Counted {
                head_oid: None,
                complete: true,
                stats: LineStats {
                    changed_files,
                    totals: Some(LineTotals {
                        additions: 0,
                        deletions: 0,
                    }),
                },
            });
        };
        let key = format!(
            "{} {} {number} {} {}",
            input.host,
            input.repository.to_lowercase(),
            revision.base_oid,
            revision.head_oid
        );
        // A listing that stopped before its last page counts only part of the diff, so nothing is
        // held.
        let listed = after.is_none();
        let head_oid = Some(revision.head_oid.clone());
        let held = locked(&self.line_totals).get(&key).copied();
        if held.is_some() {
            return Ok(Counted {
                head_oid,
                complete: listed,
                stats: LineStats {
                    changed_files,
                    totals: held,
                },
            });
        }
        let too_many = files.len() > LINE_STATS_MAX_FILES;
        let counted = if files.iter().any(|file| file.additions.is_some()) {
            Some(files)
        } else if too_many {
            None
        } else {
            let paths = detailable_paths(&files);
            let revision = &revision;
            let reads: Vec<_> = paths
                .chunks(DIFF_FILES_BATCH)
                .map(|paths| self.read_diff_files(input, number, revision, paths))
                .collect();
            stream::iter(reads)
                .buffered(4)
                .try_collect::<Vec<GitCafeDiffFiles>>()
                .await
                .ok()
                .map(|batches| batches.into_iter().flatten().collect())
        };
        // Unread hunks leave the lines unknown rather than zero; the file count still stands.
        let Some(counted) = counted else {
            return Ok(Counted {
                head_oid,
                complete: listed && too_many,
                stats: LineStats {
                    changed_files,
                    totals: None,
                },
            });
        };
        let totals = LineTotals {
            additions: counted.iter().filter_map(|file| file.additions).sum(),
            deletions: counted.iter().filter_map(|file| file.deletions).sum(),
        };
        if listed {
            remember(&mut locked(&self.line_totals), key, totals);
        }
        Ok(Counted {
            head_oid,
            complete: listed,
            stats: LineStats {
                changed_files,
                totals: Some(totals),
            },
        })
    }

    pub(super) async fn read_line_stats(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        pull: &GitCafePullDetail,
    ) -> Result<LineStats, Failed> {
        let tips_key = pull
            .head_oid
            .as_ref()
            .zip(pull.observed_base_oid.as_ref())
            .map(|(head_oid, base_oid)| {
                format!(
                    "{} {} {number} {} {base_oid} {head_oid}",
                    input.host,
                    input.repository.to_lowercase(),
                    pull.target_branch
                )
            });
        let held = tips_key
            .as_ref()
            .and_then(|key| locked(&self.stats_by_tips).get(key).copied());
        if let Some(held) = held {
            return Ok(held);
        }
        let counted = self.count_lines(input, number, pull.version).await?;
        // A failed hunk read is retried next time rather than held as unknown, and a head that
        // moved between the two reads would hold another pair's stats.
        if let Some(key) = tips_key
            && counted.complete
            && counted.head_oid == pull.head_oid
        {
            remember(&mut locked(&self.stats_by_tips), key, counted.stats);
        }
        Ok(counted.stats)
    }

    pub(super) async fn merge(&self, input: &RunActionInput) -> Result<(), Failed> {
        let operation = "merge";
        let repository = &input.repository;
        let pull = self.read_pull(operation, repository, input.number).await?;
        if pull.state == PullState::Merged {
            return Ok(());
        }
        if pull.merge_route.as_deref() == Some("unsupported") {
            return Err(failure(
                operation,
                "This GitCafe pull request has no supported merge route.",
                None,
            ));
        }
        let base = repository_path(operation, repository)?;
        // Native merges fence on the current target commit; provider-routed merges supply the base.
        let base_oid = if pull.merge_route.as_deref() == Some("provider") {
            pull.observed_base_oid
        } else {
            let target = encode_uri_component(&format!("refs/heads/{}", pull.target_branch));
            let commit: BranchCommit = self
                .read(
                    operation,
                    &repository.host,
                    format!("{base}/commit?ref={target}"),
                )
                .await?;
            Some(commit.oid)
        };
        let Some((head_oid, base_oid)) = pull.head_oid.zip(base_oid) else {
            return Err(failure(
                operation,
                "GitCafe has not reported the pull request's head and base yet. Refresh and try again.",
                None,
            ));
        };
        let path = pull_path(operation, repository, input.number)?;
        let outcome: MergeOutcome = self
            .write(
                operation,
                &repository.host,
                Method::POST,
                format!("{path}/merge"),
                Some(json!({
                    "requestId": uuid::Uuid::new_v4().to_string(),
                    "expectedVersion": pull.version,
                    "headOid": input.expected_head_sha.as_ref().unwrap_or(&head_oid),
                    "baseOid": base_oid,
                    "strategy": input.merge_method.unwrap_or(PullRequestMergeMethod::Merge),
                })),
            )
            .await?;
        if outcome.state == MergeOutcomeState::Failed {
            let reason = outcome
                .reason
                .unwrap_or_else(|| "GitCafe could not merge the pull request.".to_string());
            return Err(failure(operation, reason, None));
        }
        Ok(())
    }

    pub async fn get_viewer(&self, host: Option<&str>) -> Result<String, PullRequestProviderError> {
        let host = host.unwrap_or("git.cafe");
        let principal: Principal = self
            .read("getViewer", host, "/auth/principal".to_string())
            .await?;
        Ok(principal.handle)
    }
}
