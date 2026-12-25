#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `apps/server/src/pullRequest/PullRequestService.ts`, part 7: comments, reviews,
//! reviewers and filter options. The writes here do not tell readers; their public forms do.

use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};

use super::effect_cache::Read;
use super::filter_options_limit::{ProjectFilter, for_each, rank_filter_options};
use super::provider_api::ProviderMethod;
use super::pull_request_merge_event::PullRequestService;
use super::verdict_labels::{
    REVIEWER_REQUEST_REFUSAL, SupportedProject, copy_fields, flag, includes, operation_error,
    optional_text, text, verdict_label,
};

fn refuse<T>(operation: &str, detail: &str) -> Read<T> {
    Err(operation_error(operation, detail))
}

impl PullRequestService {
    /// Sends the change request with the named fields of `input`; the answer means nothing.
    pub(super) async fn send(
        &self,
        project: &SupportedProject,
        input: &Value,
        method: ProviderMethod,
        fields: &[&str],
        operation: &str,
    ) -> Read<()> {
        let mut request = project.change_request_ref(input);
        copy_fields(input, &mut request, fields);
        self.ask(project, method, request, operation)
            .await
            .map(|_| ())
    }

    pub(super) async fn comment_uncached(&self, input: &Value) -> Read<()> {
        const OPERATION: &str = "comment";
        if js_trim(text(input, "body")).is_empty() {
            return refuse(OPERATION, "A comment cannot be empty.");
        }
        let project = self.require_project(input).await?;
        if !flag(project.api.capabilities(), "comment") {
            return refuse(
                OPERATION,
                "This host cannot post a comment on a change request.",
            );
        }
        let viewer = self
            .viewer_permissions_of(&project, input, OPERATION, false)
            .await?;
        if !flag(&viewer, "comment") {
            return refuse(
                OPERATION,
                "You need write access on this repository to comment on a change request.",
            );
        }
        self.send(
            &project,
            input,
            ProviderMethod::Comment,
            &["body"],
            OPERATION,
        )
        .await
    }

    /// Hosts let authors edit without reporting that permission; checking it would wrongly deny
    /// access.
    pub(super) async fn update_uncached(&self, input: &Value) -> Read<()> {
        const OPERATION: &str = "update";
        let project = self.require_project(input).await?;
        let edit = &project.api.capabilities()["edit"];
        if !flag(edit, "changeRequest")
            || !project.api.supports(ProviderMethod::UpdateChangeRequest)
        {
            return refuse(OPERATION, "This host cannot rewrite a change request.");
        }
        if input.get("maintainerCanModify").is_some() && !flag(edit, "maintainerEdits") {
            return refuse(OPERATION, "This host does not support maintainer edits.");
        }
        let fields = ["maintainerCanModify", "title", "body"];
        if fields.iter().all(|field| input.get(*field).is_none()) {
            return refuse(OPERATION, "Nothing was changed.");
        }
        self.send(
            &project,
            input,
            ProviderMethod::UpdateChangeRequest,
            &fields,
            OPERATION,
        )
        .await
    }

    pub(super) async fn update_comment_uncached(&self, input: &Value) -> Read<()> {
        const OPERATION: &str = "updateComment";
        if js_trim(text(input, "body")).is_empty() {
            return refuse(OPERATION, "A comment cannot be empty.");
        }
        let project = self.require_project(input).await?;
        if !flag(&project.api.capabilities()["edit"], "comment")
            || !project.api.supports(ProviderMethod::UpdateComment)
        {
            return refuse(OPERATION, "This host cannot rewrite a comment.");
        }
        self.send(
            &project,
            input,
            ProviderMethod::UpdateComment,
            &["commentId", "kind", "body"],
            OPERATION,
        )
        .await
    }

    pub(super) async fn submit_review_uncached(&self, input: &Value) -> Read<()> {
        const OPERATION: &str = "submitReview";
        let project = self.require_project(input).await?;
        let review = &project.api.capabilities()["review"];
        let verdict = text(input, "verdict");
        let comments = input["comments"].as_array().map_or(0, Vec::len);
        if !includes(&review["verdicts"], verdict) {
            return refuse(
                OPERATION,
                &format!(
                    "This host cannot {} a change request.",
                    verdict_label(verdict)
                ),
            );
        }
        if comments > 0 && !flag(review, "inlineComment") {
            return refuse(
                OPERATION,
                "This host cannot comment on a line of a change request.",
            );
        }
        if verdict != "approve" && js_trim(text(input, "body")).is_empty() && comments == 0 {
            return refuse(
                OPERATION,
                "A review needs a summary or at least one comment.",
            );
        }
        let viewer = self
            .viewer_permissions_of(&project, input, OPERATION, false)
            .await?;
        if !includes(&viewer["verdicts"], verdict) {
            return refuse(
                OPERATION,
                &format!(
                    "You need write access on this repository to {} a change request.",
                    verdict_label(verdict)
                ),
            );
        }
        if comments > 0 && !flag(&viewer, "comment") {
            return refuse(
                OPERATION,
                "You need write access on this repository to comment on a line of a change request.",
            );
        }
        let head = self.pinned_head(&project, input, OPERATION).await?;
        let mut request = project.change_request_ref(input);
        copy_fields(input, &mut request, &["verdict", "body", "comments"]);
        if let Some(head) = head {
            request["expectedHeadSha"] = json!(head);
        }
        self.ask(&project, ProviderMethod::SubmitReview, request, OPERATION)
            .await
            .map(|_| ())
    }

    pub(super) async fn reply_to_thread_uncached(&self, input: &Value) -> Read<()> {
        const OPERATION: &str = "replyToThread";
        if js_trim(text(input, "body")).is_empty() {
            return refuse(OPERATION, "A reply cannot be empty.");
        }
        let project = self.require_project(input).await?;
        if !flag(&project.api.capabilities()["review"], "reply") {
            return refuse(
                OPERATION,
                "This host cannot reply to a review conversation.",
            );
        }
        let viewer = self
            .viewer_permissions_of(&project, input, OPERATION, false)
            .await?;
        if !flag(&viewer, "comment") {
            return refuse(
                OPERATION,
                "You need write access on this repository to reply to a review conversation.",
            );
        }
        self.send(
            &project,
            input,
            ProviderMethod::ReplyToThread,
            &["threadId", "body"],
            OPERATION,
        )
        .await
    }

    pub(super) async fn set_thread_resolution_uncached(&self, input: &Value) -> Read<()> {
        const OPERATION: &str = "setThreadResolution";
        let project = self.require_project(input).await?;
        if !flag(&project.api.capabilities()["review"], "resolve") {
            return refuse(OPERATION, "This host cannot resolve a review conversation.");
        }
        let viewer = self
            .viewer_permissions_of(&project, input, OPERATION, false)
            .await?;
        if !flag(&viewer, "resolve") {
            return refuse(
                OPERATION,
                "You need write access on this repository, or to have opened this change request, to resolve a review conversation.",
            );
        }
        self.send(
            &project,
            input,
            ProviderMethod::SetThreadResolution,
            &["threadId", "resolved"],
            OPERATION,
        )
        .await
    }

    /// Hosts permit reactions from any reader; reading the PR already checks access.
    pub(super) async fn set_reaction_uncached(&self, input: &Value) -> Read<()> {
        const OPERATION: &str = "setReaction";
        let project = self.require_project(input).await?;
        if !flag(project.api.capabilities(), "reactions") {
            return refuse(OPERATION, "This host has no reactions.");
        }
        self.send(
            &project,
            input,
            ProviderMethod::SetReaction,
            &["subjectId", "content", "reacted"],
            OPERATION,
        )
        .await
    }

    /// `reviewerCandidates`.
    pub async fn reviewer_candidates(&self, input: &Value) -> Read<Value> {
        const OPERATION: &str = "reviewerCandidates";
        let project = self.require_project(input).await?;
        if !flag(&project.api.capabilities()["reviewers"], "listCandidates") {
            return refuse(
                OPERATION,
                "This host cannot say who may review a change request.",
            );
        }
        let viewer = self
            .viewer_permissions_of(&project, input, OPERATION, false)
            .await?;
        if !flag(&viewer, "requestReviewers") {
            return refuse(OPERATION, REVIEWER_REQUEST_REFUSAL);
        }
        let mut request = project.change_request_ref(input);
        copy_fields(input, &mut request, &["query"]);
        self.ask(
            &project,
            ProviderMethod::ListReviewerCandidates,
            request,
            OPERATION,
        )
        .await
    }

    pub(super) async fn request_reviewers_uncached(&self, input: &Value) -> Read<()> {
        const OPERATION: &str = "requestReviewers";
        let project = self.require_project(input).await?;
        if !flag(&project.api.capabilities()["reviewers"], "request") {
            return refuse(OPERATION, "This host cannot ask somebody for a review.");
        }
        let viewer = self
            .viewer_permissions_of(&project, input, OPERATION, false)
            .await?;
        if !flag(&viewer, "requestReviewers") {
            return refuse(OPERATION, REVIEWER_REQUEST_REFUSAL);
        }
        self.send(
            &project,
            input,
            ProviderMethod::SetReviewerRequest,
            &["reviewers", "requested"],
            OPERATION,
        )
        .await
    }

    /// `gather`: one repository the host cannot read leaves the others' options standing, as a
    /// listing does.
    async fn gather(
        &self,
        repositories: &[SupportedProject],
        method: ProviderMethod,
        input: &Value,
        fields: &'static [&'static str],
    ) -> Vec<Value> {
        for_each(repositories.to_vec(), |project| {
            let mut request = project.repository_ref();
            copy_fields(input, &mut request, fields);
            async move {
                if !project.api.supports(method) {
                    return None;
                }
                project.api.call(method, request).await.ok()
            }
        })
        .await
        .into_iter()
        .flatten()
        .collect()
    }

    /// `filterOptions`.
    pub async fn filter_options(&self, input: &Value) -> Read<Value> {
        let workspace = self
            .list_workspace_projects(ProjectFilter::of(input))
            .await?;
        let repositories = &workspace.supported;
        let query = optional_text(input, "query");
        let string = |item: &Value, key: &str| optional_text(item, key).map(str::to_owned);
        let mut answer = json!({ "labels": [], "authors": [], "references": [] });
        let (list, items, truncated) = match text(input, "kind") {
            "labels" => {
                let pages = self
                    .gather(
                        repositories,
                        ProviderMethod::ListRepositoryLabels,
                        input,
                        &["query"],
                    )
                    .await;
                let (items, truncated) = rank_filter_options(
                    &pages,
                    query,
                    |label| text(label, "name").to_owned(),
                    |label| vec![string(label, "name")],
                    false,
                );
                ("labels", items, truncated)
            }
            "references" => {
                let pages = self
                    .gather(
                        repositories,
                        ProviderMethod::SearchRepositoryReferences,
                        input,
                        &["query", "sigil"],
                    )
                    .await;
                let (items, truncated) = rank_filter_options(
                    &pages,
                    query,
                    |candidate| text(candidate, "reference").to_owned(),
                    |candidate| {
                        vec![
                            Some(candidate["number"].to_string()),
                            string(candidate, "title"),
                        ]
                    },
                    true,
                );
                ("references", items, truncated)
            }
            _ => {
                let pages = self
                    .gather(
                        repositories,
                        ProviderMethod::SearchRepositoryAuthors,
                        input,
                        &["query"],
                    )
                    .await;
                let (items, truncated) = rank_filter_options(
                    &pages,
                    query,
                    |author| text(author, "login").to_owned(),
                    |author| vec![string(author, "login"), string(author, "name")],
                    false,
                );
                ("authors", items, truncated)
            }
        };
        answer[list] = json!(items);
        answer["truncated"] = json!(truncated);
        Ok(answer)
    }
}

#[cfg(test)]
#[path = "update_comment_tests.rs"]
mod update_comment_tests;
