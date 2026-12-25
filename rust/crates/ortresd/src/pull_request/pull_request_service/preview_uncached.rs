#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `apps/server/src/pullRequest/PullRequestService.ts`, part 6: uncached reads of one
//! change request, and running an action on it.

use std::collections::BTreeMap;

use ortres_shared::js_text::js_trim;
use ortres_shared::project_settings::resolve_project_settings;
use serde_json::{Value, json};

use super::caller_context::ensuring;
use super::effect_cache::{Read, lock};
use super::filter_options_limit::is_head_sha;
use super::provider_api::ProviderMethod;
use super::pull_request_merge_event::PullRequestService;
use super::read_repository::{preview_fields, to_summary};
use super::verdict_labels::{
    SupportedProject, action_access_refusal, copy_fields, flag, includes, operation_error,
    optional_text, text,
};

/// `ActionOutcome`.
pub struct ActionOutcome {
    pub repository: String,
    pub summary: Option<Value>,
}

impl PullRequestService {
    /// `stackUncached`.
    pub(super) async fn stack_uncached(&self, input: &Value, include_details: bool) -> Read<Value> {
        let project = self.require_project(input).await?;
        if !project.api.supports(ProviderMethod::GetChangeRequestStack) {
            return Ok(Value::Null);
        }
        let mut request = project.change_request_ref(input);
        request["includeDetails"] = json!(include_details);
        let stack = self
            .ask(
                &project,
                ProviderMethod::GetChangeRequestStack,
                request,
                "stack",
            )
            .await?;
        if stack.is_null() {
            return Ok(stack);
        }
        let mut answer = json!({});
        copy_fields(
            &stack,
            &mut answer,
            &["id", "number", "url", "base", "layers"],
        );
        Ok(answer)
    }

    /// `detailUncached`.
    pub(super) async fn detail_uncached(&self, input: &Value) -> Read<Value> {
        let project = self.require_project(input).await?;
        let read = self.observe_read(self.ask(
            &project,
            ProviderMethod::GetChangeRequest,
            project.change_request_ref(input),
            "detail",
        ));
        let viewer = async { Ok(self.viewer_of(&project).await) };
        let ((change_request, observed_at), viewer) = tokio::try_join!(read, viewer)?;
        let mut detail = json!({
            "provider": project.api.kind(),
            "capabilities": project.api.capabilities(),
            "projectId": project.id(),
            "projectTitle": project.title(),
            "workspaceRoot": project.workspace_root(),
            "repository": project.repository,
        });
        copy_fields(
            &change_request,
            &mut detail,
            &[
                "number",
                "title",
                "body",
                "url",
                "author",
                "state",
                "isDraft",
                "mergeability",
                "rebaseRequired",
                "additions",
                "deletions",
                "changedFiles",
                "headBranch",
                "headRepositoryNameWithOwner",
            ],
        );
        let copy_named = |detail: &mut Value, key: &str| {
            let value = &change_request[key];
            if !value.is_null() && value != "" {
                detail[key] = value.clone();
            }
        };
        copy_named(&mut detail, "headSha");
        copy_fields(
            &change_request,
            &mut detail,
            &["baseBranch", "createdAt", "updatedAt"],
        );
        detail["observedAt"] = json!(observed_at);
        copy_fields(&change_request, &mut detail, &["mergedAt"]);
        copy_named(&mut detail, "mergeCommitSha");
        copy_named(&mut detail, "mergedBy");
        copy_fields(
            &change_request,
            &mut detail,
            &[
                "closedAt",
                "reviewers",
                "labels",
                "checks",
                "mergeCapabilities",
                "viewerPermissions",
            ],
        );
        if let Some(viewer) = viewer.filter(|viewer| !js_trim(viewer).is_empty()) {
            detail["viewer"] = json!(viewer);
        }
        copy_fields(
            &change_request,
            &mut detail,
            &[
                "baseComparison",
                "behindBy",
                "autoMergeEnabled",
                "autoMergeMethod",
                "maintainerCanModify",
                "workflowApprovalsRequired",
                "mergeQueueRemoval",
                "visibility",
            ],
        );
        Ok(detail)
    }

    /// `previewUncached`.
    pub(super) async fn preview_uncached(&self, input: &Value) -> Read<Value> {
        let project = self.require_project(input).await?;
        let method = if project
            .api
            .supports(ProviderMethod::GetChangeRequestPreview)
        {
            ProviderMethod::GetChangeRequestPreview
        } else {
            ProviderMethod::GetChangeRequest
        };
        let request = project.change_request_ref(input);
        let mut value = self.ask(&project, method, request, "preview").await?;
        value["projectId"] = json!(project.id());
        value["repository"] = json!(project.repository);
        Ok(preview_fields(&value))
    }

    /// `activityUncached`.
    pub(super) async fn activity_uncached(&self, input: &Value) -> Read<Value> {
        let project = self.require_project(input).await?;
        let answered = self
            .ask(
                &project,
                ProviderMethod::GetChangeRequestActivity,
                project.change_request_ref(input),
                "activity",
            )
            .await?;
        let mut activity = json!({});
        copy_fields(
            &answered,
            &mut activity,
            &[
                "author",
                "reviewers",
                "comments",
                "commentCount",
                "commentsTruncated",
                "reviewThreadsTruncated",
                "reviewThreads",
                "overviewThreads",
                "commits",
                "reactions",
            ],
        );
        Ok(activity)
    }

    /// `threadComments`.
    pub async fn thread_comments(&self, input: &Value) -> Read<Value> {
        let project = self.require_project(input).await?;
        if !project
            .api
            .supports(ProviderMethod::GetReviewThreadComments)
        {
            return Err(operation_error(
                "threadComments",
                "This host does not page review thread comments.",
            ));
        }
        let mut request = project.change_request_ref(input);
        copy_fields(input, &mut request, &["threadId", "cursor"]);
        self.ask(
            &project,
            ProviderMethod::GetReviewThreadComments,
            request,
            "threadComments",
        )
        .await
    }

    /// `diffUncached`.
    pub(super) async fn diff_uncached(&self, input: &Value) -> Read<Value> {
        let project = self.require_project(input).await?;
        let capabilities = project.api.capabilities();
        if input.get("path").is_some() && !flag(capabilities, "withheldFileDiff") {
            return Err(operation_error(
                "diff",
                "This host cannot read one file of a change request's diff.",
            ));
        }
        if !flag(capabilities, "diff") {
            return Err(operation_error(
                "diff",
                "This host cannot provide a diff for a change request.",
            ));
        }
        let mut request = project.change_request_ref(input);
        copy_fields(input, &mut request, &["path", "cursor", "commit"]);
        self.ask(&project, ProviderMethod::GetDiff, request, "diff")
            .await
    }

    /// `readDiffFileContents`.
    pub(super) async fn read_diff_file_contents(&self, input: &Value) -> Read<Value> {
        let project = self.require_project(input).await?;
        if !flag(project.api.capabilities(), "diff")
            || !project.api.supports(ProviderMethod::GetDiffFileContents)
        {
            return Err(operation_error(
                "diffFileContents",
                "This host cannot expand unchanged pull request lines.",
            ));
        }
        let mut request = project.change_request_ref(input);
        copy_fields(
            input,
            &mut request,
            &["commit", "changeType", "oldPath", "newPath"],
        );
        self.ask(
            &project,
            ProviderMethod::GetDiffFileContents,
            request,
            "diffFileContents",
        )
        .await
    }

    /// `requiredViewerOf`. A failed viewer lookup is refused: an unnamed fallback would hide marks
    /// and orphan the writes that follow.
    pub(super) async fn required_viewer_of(
        &self,
        project: &SupportedProject,
        operation: &str,
    ) -> Read<Option<String>> {
        let resolved = self
            .resolve_viewers(std::slice::from_ref(project), &BTreeMap::new(), true)
            .await
            .into_iter()
            .next();
        match resolved {
            Some(resolved) => match resolved.error {
                Some(error) => Err(self.failed(operation, &error)),
                None => Ok(resolved.viewer),
            },
            None => Ok(None),
        }
    }

    /// `setFilesViewed`. The marks change, and not as a mutation would: ticking a file off says
    /// nothing about the change request, and dropping a 300-file diff on every checkbox is the
    /// whole cost of the feature.
    pub async fn set_files_viewed(&self, input: &Value) -> Read<()> {
        let reference = self.canonical_ref(input).await?;
        let records_a_revision = input["files"].as_array().is_some_and(|files| {
            files
                .iter()
                .any(|file| flag(file, "viewed") && file.get("revision").is_some())
        });
        let service = self.clone();
        ensuring(self.0.viewed_files.set_files_viewed(input), async move {
            let mut epochs = lock(&service.0.epochs);
            epochs.bump_files_viewed(&reference);
            if records_a_revision {
                epochs.bump_file_revisions(&reference);
            }
        })
        .await
    }

    fn action_refusal(project: &SupportedProject, input: &Value) -> Option<String> {
        let action = text(input, "action");
        let capabilities = project.api.capabilities();
        if action == "delete-branch" && !flag(capabilities, "deleteBranch") {
            return Some("This host cannot delete a change request's source branch.".to_owned());
        }
        let stack_auto_merge = matches!(action, "enable-auto-merge" | "disable-auto-merge");
        let stack_action = matches!(action, "merge" | "update-branch")
            || (stack_auto_merge && flag(capabilities, "stackAutoMerge"));
        if input.get("stackNumber").is_some()
            && (!flag(capabilities, "stackActions")
                || !stack_action
                || (input.get("expectedStackHeads").is_none() && action != "disable-auto-merge")
                || (action == "update-branch" && text(input, "updateMethod") != "rebase"))
        {
            return Some(
                "This stack action is not supported or has no expected head revision.".to_owned(),
            );
        }
        if !includes(&capabilities["actions"], action) {
            return Some(format!("This host cannot {action} a change request."));
        }
        // Providers silently map a method they do not know to their default.
        if let Some(method) = optional_text(input, "mergeMethod")
            && !includes(&capabilities["mergeMethods"], method)
        {
            return Some(format!(
                "This host cannot merge with the {method} strategy."
            ));
        }
        if let Some(method) = optional_text(input, "updateMethod")
            && !includes(&capabilities["updateMethods"], method)
        {
            return Some(format!("This host cannot update a branch by {method}."));
        }
        None
    }

    /// `runAction`, without telling readers.
    pub(super) async fn run_action_uncached(&self, input: &Value) -> Read<ActionOutcome> {
        let project = self.require_project(input).await?;
        if let Some(refusal) = Self::action_refusal(&project, input) {
            return Err(operation_error("runAction", &refusal));
        }
        let operation = self.permitted_action(&project, input);
        if text(input, "action") == "delete-branch" && project.api.api.verifies_credentials() {
            let credential = project
                .api
                .api
                .verify_credential(project.repository_ref())
                .await
                .map_err(|error| self.failed("runAction", &error))?;
            return Self::pinned_to(credential, false, operation).await;
        }
        operation.await
    }

    async fn permitted_action(
        &self,
        project: &SupportedProject,
        input: &Value,
    ) -> Read<ActionOutcome> {
        let action = text(input, "action");
        let stack = input.get("stackNumber").is_some();
        let viewer = self
            .viewer_permissions_of(project, input, "runAction", action == "update-branch")
            .await?;
        let stack_rebase = stack && action == "update-branch";
        let permitted = if stack_rebase {
            flag(&viewer, "stackRebase")
        } else {
            includes(&viewer["actions"], action)
        };
        if !permitted {
            return Err(operation_error("runAction", action_access_refusal(action)));
        }
        if !stack_rebase
            && let Some(method) = optional_text(input, "updateMethod")
            && !includes(&viewer["updateMethods"], method)
        {
            return Err(operation_error(
                "runAction",
                action_access_refusal("update-branch"),
            ));
        }
        let expected_head_sha = self.pinned_head(project, input, "runAction").await?;
        let rewrites = project.api.api.rewrites_merge_messages()
            && !stack
            && matches!(action, "merge" | "enable-auto-merge");
        let remove_agent_credits = rewrites && self.removes_agent_credits(project).await?;

        let mut request = project.change_request_ref(input);
        request["action"] = json!(action);
        if remove_agent_credits {
            request["removeAgentCreditsOnMerge"] = json!(true);
        }
        copy_fields(input, &mut request, &["stackNumber", "expectedStackHeads"]);
        if let Some(head) = expected_head_sha {
            request["expectedHeadSha"] = json!(head);
        }
        copy_fields(input, &mut request, &["mergeMethod", "updateMethod"]);
        let observed_at = self.now();
        let work = self.ask(project, ProviderMethod::RunAction, request, "runAction");
        let value = if stack {
            let (service, project_id) = (self.clone(), project.id().to_owned());
            ensuring(work, async move {
                service.refresh_after_turn(&project_id, false).await;
            })
            .await?
        } else {
            work.await?
        };
        Ok(ActionOutcome {
            repository: if project.repository_key.is_some() {
                js_trim(text(input, "repository")).to_owned()
            } else {
                project.repository.clone()
            },
            summary: (!value.is_null() && !stack)
                .then(|| to_summary(project, &value, observed_at, true)),
        })
    }

    async fn removes_agent_credits(&self, project: &SupportedProject) -> Read<bool> {
        let settings = (self.0.dependencies.get_settings)()
            .await
            .map_err(|_| operation_error("runAction", "Could not read merge settings."))?;
        let resolved = resolve_project_settings(&settings, Some(project.id()), None, None);
        Ok(resolved.settings.get("removeAgentCreditsOnMerge") == Some(&Value::Bool(true)))
    }

    /// `pinnedHead`. Hosts that cannot pin a write to a commit still refuse a head that already
    /// moved.
    pub(super) async fn pinned_head(
        &self,
        project: &SupportedProject,
        input: &Value,
        operation: &str,
    ) -> Read<Option<String>> {
        let Some(expected) = optional_text(input, "expectedHeadSha") else {
            return Ok(None);
        };
        let current = self
            .ask(
                project,
                ProviderMethod::GetChangeRequest,
                project.change_request_ref(input),
                operation,
            )
            .await?;
        let head = optional_text(&current, "headSha");
        match head {
            Some(head) if is_head_sha(head, expected) => Ok(Some(head.to_owned())),
            _ => Err(operation_error(
                operation,
                &format!(
                    "The head is now {}, not {expected}. Review the new commits first.",
                    head.unwrap_or("unknown")
                ),
            )),
        }
    }
}

#[cfg(test)]
#[path = "preview_uncached_tests.rs"]
mod preview_uncached_tests;
