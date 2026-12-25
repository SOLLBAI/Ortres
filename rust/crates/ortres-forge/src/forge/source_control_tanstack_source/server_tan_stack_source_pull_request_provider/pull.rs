//! `TanStackSourcePullRequestProvider.ts` lines 463-957: everything a pull request answers and
//! takes beyond the listing and the detail.

use std::collections::{HashMap, HashSet};

use futures::stream::{self, BoxStream, StreamExt, TryStreamExt};
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};

use super::*;
use crate::forge::source_control_azure_devops::server_azure_dev_ops_issue_json::encode_uri_component;
use crate::forge::source_control_tanstack_source::server_tan_stack_source_json::completed_status::{
    SourceActivityInput, parse_ci_job_url, patch_sections, to_activity, to_review_comment,
    to_stack,
};
use crate::forge::source_control_tanstack_source::server_tan_stack_source_json::{
    CommitDetails, SourceCommits, SourceContents, SourceDiff, SourceThreads, SourceTimeline,
};
use crate::server_pull_request_provider::provider_diff_file_contents::{
    ProviderDiffFileContents, ProviderDiffFilePath, ProviderDiffFilePaths, ProviderFileStat,
    ProviderFileStats, ProviderFilterOptionPage, PullRequestLabelCandidate,
    PullRequestLabelCandidateList, PullRequestReviewCommentDraft,
    PullRequestReviewerCandidateList,
};
use crate::server_pull_request_provider::{
    ProviderChangeRequestActivity, ProviderChangeRequestStack, ProviderCheckLog,
    ProviderCheckReference, ProviderCheckRerun, ProviderDiffSlice, PullRequestOmittedFileStat,
    tail_log_lines,
};

/// `SourceLabels[number]`.
#[derive(Deserialize)]
struct SourceLabel {
    name: String,
    #[serde(deserialize_with = "Option::deserialize")]
    color: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

/// `LogSteps[number]`.
#[derive(Deserialize)]
struct LogStep {
    lines: i64,
}

/// Sign-in and rate-limit failures fail the whole call.
fn fails_the_call(error: &PullRequestProviderError) -> bool {
    error.reason == "unauthenticated" || error.reason == "rate-limited"
}

fn is_number(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
}

impl TanStackSourcePullRequestProvider {
    pub fn change_request_events(
        &self,
        input: &ProviderRepositoryRef,
        number: u64,
    ) -> BoxStream<'static, ()> {
        (self.events)(&PullRequestEventsInput {
            host: input.host.clone(),
            repository: input.repository.clone(),
            number,
        })
    }

    pub async fn get_change_request_stack(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Provided<Option<ProviderChangeRequestStack>> {
        let pull = PullRef { input, number };
        let stack = self.read_stack("getChangeRequestStack", pull).await?;
        // The stack names no states; a merged layer leaves it, so the rest are open.
        Ok(to_stack(
            &stack,
            &input.host,
            &input.repository,
            &HashMap::new(),
        ))
    }

    pub async fn get_change_request_activity(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Provided<ProviderChangeRequestActivity> {
        const OPERATION: &str = "getChangeRequestActivity";
        let base = repository_path(OPERATION, input)?;
        let path = pull_path(OPERATION, PullRef { input, number })?;
        let host = &input.host;
        let (timeline, threads, commits) = futures::try_join!(
            self.read::<SourceTimeline>(OPERATION, host, format!("{base}/issues/{number}")),
            self.read::<SourceThreads>(OPERATION, host, format!("{path}/comments")),
            async {
                let path = format!("{path}/commits");
                let commits = self.read::<SourceCommits>(OPERATION, host, path).await;
                Ok(commits.unwrap_or_else(|_| SourceCommits {
                    details: CommitDetails {
                        base_sha: None,
                        head_sha: None,
                        merge_base_sha: None,
                        available: false,
                        unavailable: None,
                        too_large: None,
                    },
                    commits_truncated: None,
                    commits: None,
                }))
            },
        )?;
        to_activity(SourceActivityInput {
            timeline: &timeline,
            threads: &threads,
            commits: &commits,
            host,
            repository: &input.repository,
            number,
        })
        .ok_or_else(|| unreadable(OPERATION, "invalid time".to_owned()))
    }

    pub async fn get_viewer_permissions(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Provided<PullRequestViewerPermissions> {
        let pull = PullRef { input, number };
        let (read, viewer) = futures::try_join!(
            self.read_pull("getViewerPermissions", pull),
            self.viewer_of(&input.host),
        )?;
        Ok(permissions_of(&read, Some(&viewer)))
    }

    pub async fn get_diff(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        commit: Option<&str>,
        path: Option<&str>,
    ) -> Provided<ProviderDiffSlice> {
        const OPERATION: &str = "getDiff";
        if commit.is_some() {
            let detail = "TanStack Source cannot show one commit's diff here yet.";
            return Err(failure(OPERATION, detail, None));
        }
        let pull = pull_path(OPERATION, PullRef { input, number })?;
        let host = &input.host;
        let (diff, files) = futures::try_join!(
            self.read::<SourceDiff>(OPERATION, host, format!("{pull}/diff")),
            async {
                let path = format!("{pull}/files");
                let files = self.read::<SourceFiles>(OPERATION, host, path).await;
                Ok(files.ok())
            },
        )?;
        let Some(patch) = diff.patch.filter(|_| diff.details.available) else {
            let detail = "TanStack Source has no diff for this pull request right now.";
            return Err(failure(OPERATION, detail, None));
        };
        let sections = patch_sections(&patch);
        if let Some(path) = path {
            let section = sections.get(path);
            return Ok(ProviderDiffSlice {
                patch: section.cloned().unwrap_or_default(),
                truncated: section.is_none() && diff.truncated == Some(true),
                next_cursor: None,
                omitted_file_stats: None,
                withheld_files_readable: None,
            });
        }
        // Files the cut-off patch leaves out still show, as counts.
        let omitted: Vec<PullRequestOmittedFileStat> = (files.and_then(|files| files.files))
            .into_iter()
            .flatten()
            .filter(|file| !sections.contains_key(&file.path))
            .map(|file| PullRequestOmittedFileStat {
                path: file.path,
                additions: file.additions.unwrap_or(0),
                deletions: file.deletions.unwrap_or(0),
            })
            .collect();
        Ok(ProviderDiffSlice {
            truncated: diff.truncated == Some(true) || !omitted.is_empty(),
            patch,
            next_cursor: None,
            omitted_file_stats: (!omitted.is_empty()).then_some(omitted),
            withheld_files_readable: None,
        })
    }

    async fn read_files(
        &self,
        operation: &str,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Provided<SourceFiles> {
        let path = pull_path(operation, PullRef { input, number })?;
        let path = format!("{path}/files");
        self.read(operation, &input.host, path).await
    }

    pub async fn get_diff_file_paths(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        commit: Option<&str>,
    ) -> Provided<ProviderDiffFilePaths> {
        const OPERATION: &str = "getDiffFilePaths";
        if commit.is_some() {
            let detail = "TanStack Source cannot list one commit's files here yet.";
            return Err(failure(OPERATION, detail, None));
        }
        let files = self.read_files(OPERATION, input, number).await?;
        Ok(ProviderDiffFilePaths {
            files: (files.files.into_iter().flatten())
                .map(|file| ProviderDiffFilePath {
                    old_path: file.old_path.unwrap_or_else(|| file.path.clone()),
                    new_path: file.path,
                })
                .collect(),
            next_cursor: None,
        })
    }

    pub async fn get_file_stats(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Provided<ProviderFileStats> {
        let files = self.read_files("getFileStats", input, number).await?;
        Ok(ProviderFileStats {
            files: (files.files.into_iter().flatten())
                .map(|file| ProviderFileStat {
                    path: file.path,
                    additions: file.additions.unwrap_or(0),
                    deletions: file.deletions.unwrap_or(0),
                })
                .collect(),
            truncated: files.truncated == Some(true),
        })
    }

    async fn read_file_contents(
        &self,
        input: &ProviderRepositoryRef,
        repository: &str,
        revision: &str,
        file_path: &str,
    ) -> Provided<String> {
        const OPERATION: &str = "getDiffFileContents";
        let repository = ProviderRepositoryRef {
            repository: repository.to_owned(),
            ..input.clone()
        };
        let base = repository_path(OPERATION, &repository)?;
        let encoded: Vec<String> = file_path.split('/').map(encode_uri_component).collect();
        let path = format!(
            "{base}/contents/{}?{}",
            encoded.join("/"),
            search_params(&[("ref", revision)])
        );
        let file: SourceContents = self.read(OPERATION, &input.host, path).await?;
        file.content
            .filter(|_| !file.binary && !file.truncated)
            .ok_or_else(|| {
                let detail = format!("{file_path} is too large or binary to show.");
                failure(OPERATION, &detail, None)
            })
    }

    pub async fn get_diff_file_contents(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        commit: Option<&str>,
        change_type: &str,
        old_path: &str,
        new_path: &str,
    ) -> Provided<ProviderDiffFileContents> {
        const OPERATION: &str = "getDiffFileContents";
        if commit.is_some() {
            let detail = "TanStack Source cannot read one commit's files here yet.";
            return Err(failure(OPERATION, detail, None));
        }
        let pull = PullRef { input, number };
        let (read, files) = futures::try_join!(
            self.read_pull(OPERATION, pull),
            self.read_files(OPERATION, input, number),
        )?;
        let (Some(old_revision), Some(new_revision)) =
            (files.details.merge_base_sha, files.details.head_sha)
        else {
            let detail = "TanStack Source has not reported the diff's commits.";
            return Err(failure(OPERATION, detail, None));
        };
        let head = read.head_repo.as_deref().unwrap_or(&input.repository);
        let (old_contents, new_contents) = futures::try_join!(
            async {
                if change_type == "new" {
                    return Ok(String::new());
                }
                self.read_file_contents(input, &input.repository, &old_revision, old_path)
                    .await
            },
            async {
                if change_type == "deleted" {
                    return Ok(String::new());
                }
                self.read_file_contents(input, head, &new_revision, new_path)
                    .await
            },
        )?;
        Ok(ProviderDiffFileContents {
            old_contents,
            new_contents,
        })
    }

    async fn log_response(&self, host: &str, path: String) -> Provided<TanStackSourceApiResponse> {
        const OPERATION: &str = "getCheckLogs";
        let request = TanStackSourceApiRequest {
            host: host.to_owned(),
            operation: OPERATION.to_owned(),
            method: None,
            path,
            body: None,
            accept: Some("text/plain".to_owned()),
        };
        let answer = self.api.response(request).await;
        answer.map_err(|error| to_provider_error(OPERATION, error))
    }

    /// The end of one job's log, and whether anything before it was left out.
    async fn read_log_tail(
        &self,
        host: &str,
        logs: &str,
        tail_lines: usize,
    ) -> Provided<(String, bool)> {
        // The first line's answer names every step's line count, so the tail is one more read.
        let head = self
            .log_response(host, format!("{logs}?from=1&to=1"))
            .await?;
        let steps = head.headers.get("x-log-steps").map_or("", String::as_str);
        let total: i64 = serde_json::from_str::<Vec<LogStep>>(steps)
            .map_or(0, |steps| steps.iter().map(|step| step.lines).sum());
        let tail = i64::try_from(tail_lines).unwrap_or(i64::MAX);
        let from = total.saturating_sub(tail).saturating_add(1).max(1);
        let text = if total <= 1 {
            head.text
        } else {
            self.log_response(host, format!("{logs}?from={from}&to={total}"))
                .await?
                .text
        };
        let plain = match ANSI.as_ref() {
            Some(ansi) => ansi.replace_all(&text, ""),
            None => text.as_str().into(),
        };
        let (log, truncated) = tail_log_lines(&plain, tail_lines);
        Ok((log, truncated || from > 1))
    }

    pub async fn get_check_logs(
        &self,
        input: &ProviderRepositoryRef,
        checks: &[ProviderCheckReference],
        tail_lines: usize,
    ) -> Provided<Vec<ProviderCheckLog>> {
        let base = repository_path("getCheckLogs", input)?;
        let base = &base;
        let reads: Vec<_> = checks
            .iter()
            .map(|check| async move {
                let answer = |log, truncated, detail| ProviderCheckLog {
                    name: check.name.clone(),
                    url: check.url.clone(),
                    log,
                    truncated,
                    detail,
                };
                let Some(job) = parse_ci_job_url(check.url.as_deref(), &input.host) else {
                    let detail = "This check did not run on TanStack Source CI, which holds no log for it. Open its url.";
                    return Ok(answer(None, false, Some(detail.to_owned())));
                };
                let logs = format!(
                    "{base}/ci/runs/{}/jobs/{}/logs",
                    encode_uri_component(&job.run_id),
                    encode_uri_component(&job.job)
                );
                match self.read_log_tail(&input.host, &logs, tail_lines).await {
                    Ok((log, truncated)) => Ok(answer(Some(log), truncated, None)),
                    // The rest are this check's own failures.
                    Err(error) if !fails_the_call(&error) => {
                        Ok(answer(None, false, Some(error.detail)))
                    }
                    Err(error) => Err(error),
                }
            })
            .collect();
        stream::iter(reads).buffered(4).try_collect().await
    }

    pub async fn rerun_checks(
        &self,
        input: &ProviderRepositoryRef,
        checks: &[ProviderCheckReference],
    ) -> Provided<Vec<ProviderCheckRerun>> {
        const OPERATION: &str = "rerunChecks";
        let base = repository_path(OPERATION, input)?;
        let base = &base;
        let located: Vec<_> = checks
            .iter()
            .map(|check| {
                let job = parse_ci_job_url(check.url.as_deref(), &input.host);
                (check, job.map(|job| job.run_id))
            })
            .collect();
        let mut seen = HashSet::new();
        let reruns: Vec<_> = located
            .iter()
            .filter_map(|(_, run_id)| run_id.as_deref())
            .filter(|run_id| seen.insert(*run_id))
            .map(|run_id| async move {
                let path = format!("{base}/ci/runs/{}/rerun", encode_uri_component(run_id));
                let body = json!({ "failedOnly": true });
                let sent = self
                    .send(OPERATION, &input.host, Some(Method::POST), path, Some(body))
                    .await;
                match sent {
                    Ok(_) => Ok((run_id, None)),
                    Err(error) if !fails_the_call(&error) => Ok((run_id, Some(error.detail))),
                    Err(error) => Err(error),
                }
            })
            .collect();
        let outcomes: HashMap<&str, Option<String>> = stream::iter(reruns)
            .buffer_unordered(2)
            .try_collect()
            .await?;
        Ok(located
            .iter()
            .map(|(check, run_id)| {
                let detail = match run_id {
                    Some(run_id) => outcomes.get(run_id.as_str()).cloned().flatten(),
                    None => Some(
                        "This check did not run on TanStack Source CI, so it cannot be re-run here."
                            .to_owned(),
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

    async fn write(
        &self,
        operation: &str,
        host: &str,
        method: Method,
        path: String,
        body: Option<Value>,
    ) -> Provided<()> {
        self.send(operation, host, Some(method), path, body)
            .await
            .map(drop)
    }

    pub async fn run_action(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        action: PullRequestAction,
        expected_head_sha: Option<&str>,
        merge_method: Option<PullRequestMergeMethod>,
        update_method: Option<PullRequestUpdateMethod>,
    ) -> Provided<()> {
        let name = serde_json::to_value(action).ok();
        let operation = name.as_ref().and_then(Value::as_str).unwrap_or_default();
        let pull = PullRef { input, number };
        let path = pull_path(operation, pull)?;
        let host = &input.host;
        match action {
            PullRequestAction::Merge => self.merge(pull, merge_method, expected_head_sha).await,
            PullRequestAction::Ready | PullRequestAction::Draft => {
                let method = if action == PullRequestAction::Ready {
                    Method::PUT
                } else {
                    Method::DELETE
                };
                let path = format!("{path}/ready");
                self.write(operation, host, method, path, None).await
            }
            PullRequestAction::Close | PullRequestAction::Reopen => {
                let state = if action == PullRequestAction::Close {
                    "closed"
                } else {
                    "open"
                };
                let body = json!({ "state": state });
                self.write(operation, host, Method::PATCH, path, Some(body))
                    .await
            }
            PullRequestAction::UpdateBranch => {
                let read = self.read_pull(operation, pull).await?;
                let rebase = update_method == Some(PullRequestUpdateMethod::Rebase);
                let mut body = json!({ "rebase": rebase });
                if let Some(head_sha) = &read.head_sha {
                    body["sha"] = json!(expected_head_sha.unwrap_or(head_sha));
                }
                let path = format!("{path}/update-branch");
                self.write(operation, host, Method::POST, path, Some(body))
                    .await
            }
            PullRequestAction::EnableAutoMerge => {
                let method = if merge_method == Some(PullRequestMergeMethod::Squash) {
                    "squash"
                } else {
                    "merge"
                };
                let body = json!({ "merge_method": method });
                let path = format!("{path}/auto-merge");
                self.write(operation, host, Method::PUT, path, Some(body))
                    .await
            }
            PullRequestAction::DisableAutoMerge => {
                let path = format!("{path}/auto-merge");
                self.write(operation, host, Method::DELETE, path, None)
                    .await
            }
            _ => {
                let detail = format!("TanStack Source cannot {operation} from Ortres.");
                Err(failure(operation, &detail, None))
            }
        }
    }

    pub async fn update_change_request(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        title: Option<&str>,
        body: Option<&str>,
    ) -> Provided<()> {
        const OPERATION: &str = "updateChangeRequest";
        let path = pull_path(OPERATION, PullRef { input, number })?;
        let mut patch = serde_json::Map::new();
        patch.extend(title.map(|title| ("title".to_owned(), json!(title))));
        patch.extend(body.map(|body| ("body".to_owned(), json!(body))));
        let patch = Value::Object(patch);
        self.write(OPERATION, &input.host, Method::PATCH, path, Some(patch))
            .await
    }

    pub async fn comment(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        body: &str,
    ) -> Provided<()> {
        const OPERATION: &str = "comment";
        let base = repository_path(OPERATION, input)?;
        let path = format!("{base}/issues/{number}/comments");
        let body = json!({ "body": body });
        self.write(OPERATION, &input.host, Method::POST, path, Some(body))
            .await
    }

    pub async fn update_comment(
        &self,
        input: &ProviderRepositoryRef,
        comment_id: &str,
        body: &str,
    ) -> Provided<()> {
        const OPERATION: &str = "updateComment";
        if !is_number(comment_id) {
            let detail = "TanStack Source comment ids are numbers.";
            return Err(failure(OPERATION, detail, None));
        }
        let base = repository_path(OPERATION, input)?;
        let path = format!("{base}/issues/comments/{comment_id}");
        let body = json!({ "body": body });
        self.write(OPERATION, &input.host, Method::PATCH, path, Some(body))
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
        const OPERATION: &str = "submitReview";
        let pull = PullRef { input, number };
        let read = self.read_pull(OPERATION, pull).await?;
        let head_sha = read.head_sha.as_deref();
        if !comments.is_empty() && head_sha.is_none() {
            let detail = "TanStack Source has not reported the pull request's head, which line comments pin to.";
            return Err(failure(OPERATION, detail, None));
        }
        let path = format!("{}/reviews", pull_path(OPERATION, pull)?);
        let verdict = match verdict {
            PullRequestReviewVerdict::Approve => "approved",
            PullRequestReviewVerdict::RequestChanges => "changes_requested",
            PullRequestReviewVerdict::Comment => "commented",
        };
        let mut review = json!({ "verdict": verdict });
        if !body.is_empty() {
            review["body"] = json!(body);
        }
        if let Some(head_sha) = head_sha.filter(|_| !comments.is_empty()) {
            let comments: Vec<_> = (comments.iter())
                .map(|comment| to_review_comment(comment, head_sha))
                .collect();
            review["comments"] = json!(comments);
        }
        self.write(OPERATION, &input.host, Method::POST, path, Some(review))
            .await
    }

    pub fn list_reviewer_candidates(&self) -> PullRequestReviewerCandidateList {
        PullRequestReviewerCandidateList {
            candidates: Vec::new(),
            truncated: false,
        }
    }

    /// `reviewers` are their ids, which are usernames.
    pub async fn set_reviewer_request(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        reviewers: &[String],
        requested: bool,
    ) -> Provided<()> {
        const OPERATION: &str = "setReviewerRequest";
        let path = pull_path(OPERATION, PullRef { input, number })?;
        let path = format!("{path}/reviewers");
        let body = if requested {
            json!({ "add": reviewers })
        } else {
            json!({ "remove": reviewers })
        };
        self.write(OPERATION, &input.host, Method::POST, path, Some(body))
            .await
    }

    async fn read_labels(
        &self,
        operation: &str,
        input: &ProviderRepositoryRef,
    ) -> Provided<Vec<SourceLabel>> {
        let base = repository_path(operation, input)?;
        let path = format!("{base}/labels");
        self.read(operation, &input.host, path).await
    }

    pub async fn list_label_candidates(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Provided<PullRequestLabelCandidateList> {
        const OPERATION: &str = "listLabelCandidates";
        let (labels, read) = futures::try_join!(
            self.read_labels(OPERATION, input),
            self.read_pull(OPERATION, PullRef { input, number }),
        )?;
        let applied: HashSet<String> = read.labels.into_iter().flatten().collect();
        Ok(PullRequestLabelCandidateList {
            candidates: (labels.into_iter())
                .map(|label| PullRequestLabelCandidate {
                    is_applied: applied.contains(&label.name),
                    name: label.name,
                    color: label.color,
                    description: label.description,
                })
                .collect(),
            truncated: false,
        })
    }

    pub async fn list_repository_labels(
        &self,
        input: &ProviderRepositoryRef,
    ) -> Provided<ProviderFilterOptionPage<PullRequestLabel>> {
        let labels = self.read_labels("listRepositoryLabels", input).await?;
        Ok(ProviderFilterOptionPage {
            items: (labels.into_iter())
                .map(|label| PullRequestLabel {
                    name: label.name,
                    color: label.color,
                    description: None,
                })
                .collect(),
            truncated: false,
        })
    }

    pub async fn set_labels(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        labels: &[String],
        applied: bool,
    ) -> Provided<()> {
        const OPERATION: &str = "setLabels";
        let base = repository_path(OPERATION, input)?;
        let path = format!("{base}/issues/{number}/labels");
        let host = &input.host;
        if applied {
            let body = json!({ "labels": labels });
            return self
                .write(OPERATION, host, Method::POST, path, Some(body))
                .await;
        }
        let removals: Vec<_> = labels
            .iter()
            .map(|label| {
                let path = format!("{path}/{}", encode_uri_component(label));
                self.write(OPERATION, host, Method::DELETE, path, None)
            })
            .collect();
        stream::iter(removals)
            .buffer_unordered(2)
            .try_collect()
            .await
    }

    pub async fn reply_to_thread(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        thread_id: &str,
        body: &str,
    ) -> Provided<()> {
        const OPERATION: &str = "replyToThread";
        let reply_to = thread_id.parse::<u64>().ok();
        let Some(reply_to) = reply_to.filter(|_| is_number(thread_id)) else {
            let detail = "TanStack Source thread ids are numbers.";
            return Err(failure(OPERATION, detail, None));
        };
        let path = pull_path(OPERATION, PullRef { input, number })?;
        let path = format!("{path}/comments");
        let body = json!({ "replyTo": reply_to, "body": body });
        self.write(OPERATION, &input.host, Method::POST, path, Some(body))
            .await
    }

    pub fn set_reaction(&self) -> Provided<()> {
        let detail = "TanStack Source reactions are not supported here yet.";
        Err(failure("setReaction", detail, None))
    }

    pub async fn set_thread_resolution(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        thread_id: &str,
        resolved: bool,
    ) -> Provided<()> {
        const OPERATION: &str = "setThreadResolution";
        if !is_number(thread_id) {
            let detail = "TanStack Source thread ids are numbers.";
            return Err(failure(OPERATION, detail, None));
        }
        let path = pull_path(OPERATION, PullRef { input, number })?;
        let path = format!("{path}/threads/{thread_id}");
        let body = json!({ "resolved": resolved });
        self.write(OPERATION, &input.host, Method::PUT, path, Some(body))
            .await
    }
}
