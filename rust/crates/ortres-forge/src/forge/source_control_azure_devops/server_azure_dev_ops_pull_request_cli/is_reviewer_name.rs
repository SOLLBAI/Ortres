//! Port of `packages/source-control-azure-devops/src/server/AzureDevOpsPullRequestCli.ts`,
//! lines 316-879: `make`, the service over the `az` CLI.
#![allow(dead_code)]

use std::sync::Arc;

use indexmap::IndexMap;
use ortres_shared::js_text::js_trim;

use super::{
    AzureDevOpsIterationChanges, AzureDevOpsPullRequestCli, AzureDevOpsPullRequestCliError,
    AzureDevOpsPullRequestPage, BLOB_ARCHIVE_MAX_BYTES, BLOB_BATCH_MAX_BYTES, BLOB_ID,
    BLOB_MAX_BYTES, CHANGE_ENTRIES_MAX_OUTPUT_BYTES, CHANGE_ENTRIES_PER_PAGE, CliFuture,
    ITEM_CONTENT_MAX_OUTPUT_BYTES, ListPullRequestsInput, LocatedPullRequestInput,
    MAX_CHANGE_ENTRIES, MAX_POLICY_EVALUATIONS, POLICY_EVALUATIONS_PER_PAGE,
    PULL_REQUEST_LIST_MAX_OUTPUT_BYTES, REST_API_VERSION, REVIEW_HISTORY_MAX_OUTPUT_BYTES,
    ReadBlobsInput, ReadItemContentInput, RunPullRequestActionInput, SetPullRequestReviewersInput,
    UpdatePullRequestInput, action_args, involvement_args, status_args,
};
use crate::forge::source_control_azure_devops::server_azure_dev_ops_cli::normalize_default_branch::{
    AzureDevOpsCli, ExecuteInput, text_option,
};
use crate::forge::source_control_azure_devops::server_azure_dev_ops_pull_request_json::decode_pull_request_list_json::{
    AzureDevOpsItemContent, AzureDevOpsIteration, AzureDevOpsPolicyChecks,
    decode_item_content_json, decode_iteration_changes_json, decode_iterations_json,
    decode_labels_json, decode_policy_checks_json, decode_pull_request_json,
    decode_pull_request_list_json, decode_threads_json, decode_viewer_json,
};
use crate::forge::source_control_azure_devops::server_azure_dev_ops_pull_request_json::{
    AzureDevOpsPullRequest, AzureDevOpsRepositoryLocation, PullRequestLabel,
};
use crate::forge::source_control_gitlab::server_git_lab_cli::git_lab_cli::encode_uri_component;
use crate::server_azure_dev_ops_blob_zip::{blob_content, read_blob_zip};
use crate::server_pull_request_provider::provider_diff_file_contents::PullRequestInvolvement;
use crate::server_pull_request_provider::{PullRequestCheck, PullRequestComment};
use crate::server_source_control_host::SourceControlProcessOutput;

fn is_reviewer_name(value: &str) -> bool {
    let name = js_trim(value);
    !name.is_empty() && !name.starts_with('-')
}

const DETECT_ARGS: [&str; 2] = ["--detect", "true"];
const JSON_OUTPUT_ARGS: [&str; 3] = ["--only-show-errors", "--output", "json"];

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_string()).collect()
}

/// Azure's items route requires a leading slash.
fn to_item_path(path: &str) -> String {
    if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    }
}

fn repository_route(location: &AzureDevOpsRepositoryLocation) -> Vec<String> {
    vec![
        format!("project={}", location.project),
        format!("repositoryId={}", location.repository),
    ]
}

fn pull_request_route(input: &LocatedPullRequestInput) -> Vec<String> {
    let mut route = repository_route(&input.location);
    route.push(format!("pullRequestId={}", input.number));
    route
}

fn unreadable(
    cwd: &str,
    operation: &str,
    cause: impl std::fmt::Display,
) -> AzureDevOpsPullRequestCliError {
    AzureDevOpsPullRequestCliError::Read {
        cwd: cwd.to_string(),
        operation: operation.to_string(),
        cause: cause.to_string(),
    }
}

fn viewer_unavailable(cwd: &str) -> AzureDevOpsPullRequestCliError {
    AzureDevOpsPullRequestCliError::ViewerUnavailable {
        cwd: cwd.to_string(),
    }
}

/// The input of `invoke`.
struct Invoke<'a> {
    cwd: &'a str,
    operation: &'a str,
    resource: &'a str,
    route_parameters: Vec<String>,
    query_parameters: Vec<String>,
    max_output_bytes: Option<usize>,
}

/// The archive `invoke` wrote, or `None` past the size this holds in memory.
fn read_archive(archive: &str) -> Result<Option<IndexMap<String, Vec<u8>>>, String> {
    let size = std::fs::metadata(archive)
        .map_err(|error| error.to_string())?
        .len();
    if size > BLOB_ARCHIVE_MAX_BYTES as u64 {
        return Ok(None);
    }
    let zip = std::fs::read(archive).map_err(|error| error.to_string())?;
    read_blob_zip(&zip, BLOB_MAX_BYTES, BLOB_BATCH_MAX_BYTES)
        .map(Some)
        .ok_or_else(|| "Azure returned an unreadable archive.".to_string())
}

struct AzureDevOpsPullRequestCliLive {
    azure: Arc<AzureDevOpsCli>,
}

/// `make` and `layer`.
pub fn make(azure: Arc<AzureDevOpsCli>) -> impl AzureDevOpsPullRequestCli {
    AzureDevOpsPullRequestCliLive { azure }
}

impl AzureDevOpsPullRequestCliLive {
    async fn execute_json(
        &self,
        cwd: &str,
        mut args: Vec<String>,
        max_output_bytes: Option<usize>,
        stdin: Option<String>,
    ) -> Result<SourceControlProcessOutput, AzureDevOpsPullRequestCliError> {
        args.extend(strings(&JSON_OUTPUT_ARGS));
        let input = ExecuteInput {
            cwd: cwd.to_string(),
            args,
            max_output_bytes,
            stdin,
            ..ExecuteInput::default()
        };
        Ok(self.azure.execute(input).await?)
    }

    /// Use the extension's credentials; `az rest` uses the default tenant.
    async fn invoke<A>(
        &self,
        input: Invoke<'_>,
        decode: impl Fn(&str) -> Result<A, String>,
    ) -> Result<A, AzureDevOpsPullRequestCliError> {
        let mut args = strings(&["devops", "invoke"]);
        args.extend(strings(&DETECT_ARGS));
        args.extend(strings(&["--area", "git", "--resource", input.resource]));
        args.extend(strings(&["--api-version", REST_API_VERSION]));
        args.push("--route-parameters".to_string());
        args.extend(input.route_parameters);
        if !input.query_parameters.is_empty() {
            args.push("--query-parameters".to_string());
            args.extend(input.query_parameters);
        }
        let result = self
            .execute_json(input.cwd, args, input.max_output_bytes, None)
            .await?;
        decode(js_trim(&result.stdout))
            .map_err(|cause| unreadable(input.cwd, input.operation, cause))
    }

    async fn account_viewer(&self, cwd: &str) -> Result<String, AzureDevOpsPullRequestCliError> {
        let args = strings(&["account", "show", "--query", "user"]);
        let result = self.execute_json(cwd, args, None, None).await?;
        let user = match js_trim(&result.stdout) {
            "" => "null",
            user => user,
        };
        decode_viewer_json(&format!("{{\"user\":{user}}}"))
            .map_err(|cause| unreadable(cwd, "getViewer", cause))?
            .ok_or_else(|| viewer_unavailable(cwd))
    }

    async fn creator_viewer(&self, cwd: &str) -> Result<String, AzureDevOpsPullRequestCliError> {
        let mut args = strings(&["repos", "pr", "list"]);
        args.extend(strings(&DETECT_ARGS));
        args.extend(strings(&["--creator", "me", "--status", "all"]));
        args.extend(strings(&["--top", "1"]));
        let result = self.execute_json(cwd, args, None, None).await?;
        let rows = match js_trim(&result.stdout) {
            "" => "[]",
            rows => rows,
        };
        decode_pull_request_list_json(rows)
            .ok()
            .and_then(|decoded| decoded.items.into_iter().next())
            .and_then(|item| item.author)
            .map(|author| author.login)
            .ok_or_else(|| viewer_unavailable(cwd))
    }

    async fn pull_request_page(
        &self,
        input: ListPullRequestsInput,
    ) -> Result<AzureDevOpsPullRequestPage, AzureDevOpsPullRequestCliError> {
        let mut skip = input.cursor.as_ref().map_or(0, |cursor| cursor.delivered);
        let mut page = AzureDevOpsPullRequestPage {
            items: Vec::new(),
            truncated: false,
            cursor_advance: 0,
        };
        // Decoding can shorten a non-final page; advance by raw rows.
        loop {
            let remaining = input.limit.saturating_sub(page.items.len());
            let top = remaining + 1;
            let mut args = strings(&["repos", "pr", "list"]);
            args.extend(strings(&DETECT_ARGS));
            args.extend(["--repository".to_string(), input.repository.clone()]);
            args.extend(strings(&status_args(input.state)));
            args.extend(involvement_args(input.involvement, &input.viewer));
            if let Some(author) = &input.author
                && input.involvement != PullRequestInvolvement::Authored
            {
                args.extend(["--creator".to_string(), author.clone()]);
            }
            args.push("--include-links".to_string());
            if skip != 0 {
                args.extend(["--skip".to_string(), skip.to_string()]);
            }
            args.extend(["--top".to_string(), top.to_string()]);
            let max_bytes = Some(PULL_REQUEST_LIST_MAX_OUTPUT_BYTES);
            let result = self.execute_json(&input.cwd, args, max_bytes, None).await?;
            let raw = js_trim(&result.stdout);
            if raw.is_empty() {
                return Ok(page);
            }
            let decoded = decode_pull_request_list_json(raw)
                .map_err(|cause| unreadable(&input.cwd, "listPullRequests", cause))?;
            let last_item_index = remaining
                .checked_sub(1)
                .and_then(|last| decoded.raw_indexes.get(last));
            if let Some(last_item_index) = last_item_index {
                let consumed = last_item_index + 1;
                page.items.extend(decoded.items.into_iter().take(remaining));
                page.truncated = consumed < decoded.raw_count || decoded.raw_count == top;
                page.cursor_advance += consumed;
                return Ok(page);
            }
            page.items.extend(decoded.items);
            page.cursor_advance += decoded.raw_count;
            if decoded.raw_count < top {
                return Ok(page);
            }
            skip += i64::try_from(decoded.raw_count).unwrap_or(i64::MAX);
        }
    }

    async fn policy_checks(
        &self,
        cwd: &str,
        number: i64,
        is_draft: bool,
    ) -> Result<AzureDevOpsPolicyChecks, AzureDevOpsPullRequestCliError> {
        let unreadable = |cause: &str| unreadable(cwd, "listPolicyChecks", cause);
        let mut checks = Vec::new();
        let mut waiting_for_approval = false;
        for skip in (0..MAX_POLICY_EVALUATIONS).step_by(POLICY_EVALUATIONS_PER_PAGE) {
            let mut args = strings(&["repos", "pr", "policy", "list"]);
            args.extend(strings(&DETECT_ARGS));
            args.extend(["--id".to_string(), number.to_string()]);
            args.extend([
                "--top".to_string(),
                POLICY_EVALUATIONS_PER_PAGE.to_string(),
                "--skip".to_string(),
                skip.to_string(),
            ]);
            let result = self.execute_json(cwd, args, None, None).await?;
            if result.stdout_truncated {
                return Err(unreadable("Policy output was truncated"));
            }
            let page = decode_policy_checks_json(js_trim(&result.stdout), is_draft)
                .map_err(|cause| unreadable(&cause))?;
            waiting_for_approval |= page.waiting_for_approval;
            checks.extend(page.checks);
            if page.raw_count < POLICY_EVALUATIONS_PER_PAGE {
                // `sortChecks`, whose port takes its own copy of this type.
                checks.sort_by_key(|check| !matches!(&*check.status, "failure" | "cancelled"));
                return Ok(AzureDevOpsPolicyChecks {
                    checks,
                    waiting_for_approval,
                });
            }
        }
        Err(unreadable("Policy evaluations exceeded the read limit"))
    }

    async fn iteration_changes(
        &self,
        input: &LocatedPullRequestInput,
        iteration_id: i64,
    ) -> Result<AzureDevOpsIterationChanges, AzureDevOpsPullRequestCliError> {
        let mut changes = Vec::new();
        let mut skip = 0.0;
        loop {
            let mut route_parameters = pull_request_route(input);
            route_parameters.push(format!("iterationId={iteration_id}"));
            let request = Invoke {
                cwd: &input.cwd,
                operation: "listIterationChanges",
                resource: "pullRequestIterationChanges",
                route_parameters,
                query_parameters: vec![
                    format!("$top={CHANGE_ENTRIES_PER_PAGE}"),
                    format!("$skip={skip}"),
                ],
                max_output_bytes: Some(CHANGE_ENTRIES_MAX_OUTPUT_BYTES),
            };
            let answer = self.invoke(request, decode_iteration_changes_json).await?;
            changes.extend(answer.changes);
            let truncated = match answer.next_skip {
                None => false,
                Some(next) if next <= skip || next >= MAX_CHANGE_ENTRIES as f64 => true,
                Some(next) => {
                    skip = next;
                    continue;
                }
            };
            return Ok(AzureDevOpsIterationChanges { changes, truncated });
        }
    }

    async fn blobs(
        &self,
        input: &ReadBlobsInput,
    ) -> Result<IndexMap<String, AzureDevOpsItemContent>, AzureDevOpsPullRequestCliError> {
        // Azure states ids in uppercase and names entries in lowercase.
        let mut requested: IndexMap<String, &str> = IndexMap::new();
        for id in &input.object_ids {
            if BLOB_ID.as_ref().is_some_and(|pattern| pattern.is_match(id)) {
                requested.entry(id.to_lowercase()).or_insert(id);
            }
        }
        let mut contents = IndexMap::new();
        if requested.is_empty() {
            return Ok(contents);
        }
        let read_failure = |cause: String| unreadable(&input.cwd, "readBlobs", cause);
        let directory = tempfile::Builder::new()
            .prefix("t3-azure-blobs-")
            .tempdir()
            .map_err(|error| read_failure(error.to_string()))?;
        let request = format!("{}/ids.json", directory.path().display());
        // invoke refuses to overwrite its output, so the archive gets a name nothing holds yet.
        let archive = format!("{}/blobs.zip", directory.path().display());
        let ids: Vec<String> = requested.values().map(|id| format!("\"{id}\"")).collect();
        std::fs::write(&request, format!("[{}]", ids.join(",")))
            .map_err(|error| read_failure(error.to_string()))?;

        let mut args = strings(&["devops", "invoke"]);
        args.extend(strings(&DETECT_ARGS));
        args.extend(strings(&["--area", "git", "--resource", "blobs"]));
        args.extend(strings(&["--api-version", REST_API_VERSION]));
        args.push("--route-parameters".to_string());
        args.extend(repository_route(&input.location));
        args.extend(strings(&["--http-method", "POST", "--in-file", &request]));
        args.extend(strings(&["--accept-media-type", "application/zip"]));
        args.extend(strings(&["--out-file", &archive, "--only-show-errors"]));
        self.azure
            .execute(ExecuteInput {
                cwd: input.cwd.clone(),
                args,
                ..ExecuteInput::default()
            })
            .await?;

        let entries = tokio::task::spawn_blocking(move || read_archive(&archive))
            .await
            .map_err(|error| read_failure(error.to_string()))?
            .map_err(read_failure)?;
        for (id, bytes) in entries.unwrap_or_default() {
            if !requested.contains_key(&id) {
                continue;
            }
            if let Some(content) = blob_content(&bytes) {
                let text = content["contents"].as_str().unwrap_or_default();
                contents.insert(
                    id,
                    AzureDevOpsItemContent {
                        contents: text.to_string(),
                        is_binary: content["isBinary"] == true,
                    },
                );
            }
        }
        Ok(contents)
    }

    /// `az repos pr update` of one pull request.
    async fn update(
        &self,
        cwd: &str,
        number: i64,
        changes: Vec<String>,
        stdin: Option<String>,
    ) -> Result<SourceControlProcessOutput, AzureDevOpsPullRequestCliError> {
        let mut args = strings(&["repos", "pr", "update"]);
        args.extend(strings(&DETECT_ARGS));
        args.extend(["--id".to_string(), number.to_string()]);
        args.extend(changes);
        self.execute_json(cwd, args, None, stdin).await
    }
}

impl AzureDevOpsPullRequestCli for AzureDevOpsPullRequestCliLive {
    fn get_viewer(&self, cwd: String) -> CliFuture<'_, String> {
        Box::pin(async move {
            match self.account_viewer(&cwd).await {
                // `az account show` cannot identify PAT logins; the extension resolves `--creator me`.
                Err(error) if error.tag() != "AzureDevOpsCliUnavailableError" => {
                    self.creator_viewer(&cwd).await
                }
                answer => answer,
            }
        })
    }

    fn list_pull_requests(
        &self,
        input: ListPullRequestsInput,
    ) -> CliFuture<'_, AzureDevOpsPullRequestPage> {
        Box::pin(self.pull_request_page(input))
    }

    fn get_pull_request(&self, cwd: String, number: i64) -> CliFuture<'_, AzureDevOpsPullRequest> {
        Box::pin(async move {
            let mut args = strings(&["repos", "pr", "show"]);
            args.extend(strings(&DETECT_ARGS));
            args.extend(["--id".to_string(), number.to_string()]);
            let result = self.execute_json(&cwd, args, None, None).await?;
            decode_pull_request_json(js_trim(&result.stdout))
                .map_err(|cause| unreadable(&cwd, "getPullRequest", cause))?
                .ok_or(AzureDevOpsPullRequestCliError::Incomplete { cwd, number })
        })
    }

    fn list_policy_checks(
        &self,
        cwd: String,
        number: i64,
        is_draft: bool,
    ) -> CliFuture<'_, AzureDevOpsPolicyChecks> {
        Box::pin(async move { self.policy_checks(&cwd, number, is_draft).await })
    }

    fn list_threads(
        &self,
        input: LocatedPullRequestInput,
    ) -> CliFuture<'_, Vec<PullRequestComment>> {
        Box::pin(async move {
            let request = Invoke {
                cwd: &input.cwd,
                operation: "listThreads",
                resource: "pullRequestThreads",
                route_parameters: pull_request_route(&input),
                query_parameters: Vec::new(),
                max_output_bytes: Some(REVIEW_HISTORY_MAX_OUTPUT_BYTES),
            };
            self.invoke(request, decode_threads_json).await
        })
    }

    fn list_labels(&self, input: LocatedPullRequestInput) -> CliFuture<'_, Vec<PullRequestLabel>> {
        Box::pin(async move {
            let request = Invoke {
                cwd: &input.cwd,
                operation: "listLabels",
                resource: "pullRequestLabels",
                route_parameters: pull_request_route(&input),
                query_parameters: Vec::new(),
                max_output_bytes: None,
            };
            self.invoke(request, decode_labels_json).await
        })
    }

    fn list_iterations(
        &self,
        input: LocatedPullRequestInput,
    ) -> CliFuture<'_, Vec<AzureDevOpsIteration>> {
        Box::pin(async move {
            let request = Invoke {
                cwd: &input.cwd,
                operation: "listIterations",
                resource: "pullRequestIterations",
                route_parameters: pull_request_route(&input),
                query_parameters: Vec::new(),
                max_output_bytes: Some(REVIEW_HISTORY_MAX_OUTPUT_BYTES),
            };
            self.invoke(request, decode_iterations_json).await
        })
    }

    fn list_iteration_changes(
        &self,
        input: LocatedPullRequestInput,
        iteration_id: i64,
    ) -> CliFuture<'_, AzureDevOpsIterationChanges> {
        Box::pin(async move { self.iteration_changes(&input, iteration_id).await })
    }

    fn read_item_content(
        &self,
        input: ReadItemContentInput,
    ) -> CliFuture<'_, AzureDevOpsItemContent> {
        Box::pin(async move {
            // `az devops invoke` does not escape query values, so `#` or `&` in a path would truncate it.
            let path = encode_uri_component(&to_item_path(&input.path));
            let request = Invoke {
                cwd: &input.cwd,
                operation: "readItemContent",
                resource: "items",
                route_parameters: repository_route(&input.location),
                query_parameters: vec![
                    format!("path={path}"),
                    "versionDescriptor.versionType=commit".to_string(),
                    format!("versionDescriptor.version={}", input.commit),
                    "includeContent=true".to_string(),
                    // Encoded content cannot identify binaries; request Azure's binary flag.
                    "includeContentMetadata=true".to_string(),
                    // `az devops invoke` requires JSON; otherwise Azure returns raw file bytes.
                    "$format=json".to_string(),
                ],
                max_output_bytes: Some(ITEM_CONTENT_MAX_OUTPUT_BYTES),
            };
            self.invoke(request, decode_item_content_json).await
        })
    }

    fn read_blobs(
        &self,
        input: ReadBlobsInput,
    ) -> CliFuture<'_, IndexMap<String, AzureDevOpsItemContent>> {
        Box::pin(async move { self.blobs(&input).await })
    }

    fn run_pull_request_action(
        &self,
        input: RunPullRequestActionInput,
    ) -> CliFuture<'_, Option<AzureDevOpsPullRequest>> {
        Box::pin(async move {
            let RunPullRequestActionInput { cwd, number, .. } = &input;
            let changes = action_args(input.action, input.merge_method)
                .map_err(|cause| unreadable(cwd, "runPullRequestAction", cause))?;
            let result = self.update(cwd, *number, strings(&changes), None).await?;
            // `pr update` prints the pull request it left, in the shape `pr show` prints.
            Ok(decode_pull_request_json(js_trim(&result.stdout))
                .ok()
                .flatten())
        })
    }

    fn update_pull_request(&self, input: UpdatePullRequestInput) -> CliFuture<'_, ()> {
        Box::pin(async move {
            // One argv entry preserves leading dashes and multi-string descriptions.
            let fields: Vec<(String, Option<String>)> = [
                ("--title", input.title.as_deref()),
                ("--description", input.body.as_deref()),
            ]
            .into_iter()
            .filter_map(|(option, value)| Some(text_option(option, value?)))
            .collect();
            // az has one stdin, so each value read from it needs its own call.
            let read_from_stdin = fields.iter().filter(|(_, stdin)| stdin.is_some()).count();
            let batches: Vec<Vec<(String, Option<String>)>> = if read_from_stdin > 1 {
                fields.into_iter().map(|field| vec![field]).collect()
            } else {
                vec![fields]
            };
            for batch in batches {
                let (args, stdin): (Vec<String>, Vec<Option<String>>) = batch.into_iter().unzip();
                let stdin = stdin.into_iter().flatten().next();
                self.update(&input.cwd, input.number, args, stdin).await?;
            }
            Ok(())
        })
    }

    fn set_pull_request_reviewers(&self, input: SetPullRequestReviewersInput) -> CliFuture<'_, ()> {
        Box::pin(async move {
            if !input.reviewers.iter().all(|name| is_reviewer_name(name)) {
                return Err(AzureDevOpsPullRequestCliError::ReviewerName { cwd: input.cwd });
            }
            let change = if input.requested { "add" } else { "remove" };
            let mut args = strings(&["repos", "pr", "reviewer", change]);
            args.extend(strings(&DETECT_ARGS));
            args.extend(["--id".to_string(), input.number.to_string()]);
            // Repeating `--reviewers` replaces the earlier list.
            args.push("--reviewers".to_string());
            args.extend(input.reviewers);
            self.execute_json(&input.cwd, args, None, None).await?;
            Ok(())
        })
    }
}

#[cfg(test)]
#[path = "is_reviewer_name_tests.rs"]
mod tests;
