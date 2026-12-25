//! Port of `packages/source-control-gitcafe/src/server/GitCafePullRequestProvider.ts`,
//! lines 1397-1525: labels, people, replies, reactions and thread resolution.
#![allow(dead_code)]
// The error carries the whole TS error value.
#![allow(clippy::result_large_err)]

use std::collections::HashSet;

use ortres_shared::js_text::js_trim;
use reqwest::Method;
use serde_json::json;

use super::super::server_git_cafe_api::search_params;
use super::super::server_git_cafe_pull_request_json::{
    Emoji, GitCafeLabels, GitCafePeople, GitCafeReactions, to_people,
};
use super::super::server_git_cafe_pull_request_json_repository_on_host::{
    REACTION_EMOJI, reaction_content,
};
use super::read_comments::ToggledList;
use super::{
    GitCafePullRequestProvider, Listed, Written, failure, is_id, pull_path, repository_path,
};
use crate::server_pull_request_provider::provider_diff_file_contents::{
    ProviderFilterOptionPage, ProviderRepositoryRef, PullRequestLabelCandidate,
    PullRequestLabelCandidateList, PullRequestReactionContent,
};
use crate::server_pull_request_provider::{
    PullRequestActor, PullRequestLabel, PullRequestProviderError,
};

type Provided<T> = Result<T, PullRequestProviderError>;

impl GitCafePullRequestProvider {
    pub async fn list_label_candidates(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Provided<PullRequestLabelCandidateList> {
        let operation = "listLabelCandidates";
        let base = repository_path(operation, input)?;
        let labels_path = format!("{base}/labels");
        let applied_path = format!("{base}/pulls/{number}/labels");
        let (labels, applied) = tokio::try_join!(
            self.read_pages::<GitCafeLabels>(operation, &input.host, &labels_path),
            self.read_pages::<Listed>(operation, &input.host, &applied_path),
        )?;
        let applied_ids: HashSet<String> =
            applied.items.into_iter().map(|label| label.id).collect();
        Ok(PullRequestLabelCandidateList {
            candidates: labels
                .items
                .into_iter()
                .map(|label| PullRequestLabelCandidate {
                    is_applied: applied_ids.contains(&label.id),
                    name: label.name,
                    color: label.color,
                    description: label.description,
                })
                .collect(),
            truncated: labels.next.is_some(),
        })
    }

    pub async fn list_repository_labels(
        &self,
        input: &ProviderRepositoryRef,
    ) -> Provided<ProviderFilterOptionPage<PullRequestLabel>> {
        let operation = "listRepositoryLabels";
        let path = format!("{}/labels", repository_path(operation, input)?);
        let labels: GitCafeLabels = self.read_pages(operation, &input.host, &path).await?;
        Ok(ProviderFilterOptionPage {
            items: labels
                .items
                .into_iter()
                .map(|label| PullRequestLabel {
                    name: label.name,
                    color: label.color,
                    description: None,
                })
                .collect(),
            truncated: labels.next.is_some(),
        })
    }

    pub async fn search_repository_authors(
        &self,
        input: &ProviderRepositoryRef,
        query: Option<&str>,
    ) -> Provided<ProviderFilterOptionPage<PullRequestActor>> {
        let operation = "searchRepositoryAuthors";
        let query = js_trim(query.unwrap_or_default());
        let limit = ("limit", "50".to_string());
        // User search needs two characters; before that the repository's own people stand in.
        let path = if query.encode_utf16().count() < 2 {
            format!(
                "{}/collaborators?{}",
                repository_path(operation, input)?,
                search_params(&[limit])
            )
        } else {
            format!(
                "/users?{}",
                search_params(&[("q", query.to_string()), limit])
            )
        };
        let people: GitCafePeople = self.read(operation, &input.host, path).await?;
        Ok(ProviderFilterOptionPage {
            items: to_people(&people, &input.host)
                .into_iter()
                .map(|person| PullRequestActor {
                    is_bot: None,
                    login: person.login,
                    name: person.name,
                    avatar_url: person.avatar_url,
                })
                .collect(),
            truncated: people.next.is_some(),
        })
    }

    pub async fn set_labels(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        labels: &[String],
        applied: bool,
    ) -> Provided<()> {
        let operation = "setLabels";
        let path = format!("{}/labels", repository_path(operation, input)?);
        let known: GitCafeLabels = self.read_pages(operation, &input.host, &path).await?;
        let selected: Vec<String> = known
            .items
            .into_iter()
            .filter(|label| labels.contains(&label.name))
            .map(|label| label.id)
            .collect();
        if selected.len() != labels.len() {
            return Err(failure(
                operation,
                "One or more requested labels could not be found.",
                None,
            )
            .into());
        }
        self.toggle_listed(
            operation,
            (input, number),
            ToggledList::Labels,
            &selected,
            applied,
        )
        .await?;
        Ok(())
    }

    pub async fn reply_to_thread(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        thread_id: &str,
        body: &str,
    ) -> Provided<()> {
        let operation = "replyToThread";
        if !is_id(thread_id) {
            return Err(failure(operation, "GitCafe thread ids are opaque slugs.", None).into());
        }
        let path = pull_path(operation, input, number)?;
        self.write::<Written>(
            operation,
            &input.host,
            Method::POST,
            format!("{path}/comments/{thread_id}/replies"),
            Some(json!({ "body": body })),
        )
        .await?;
        Ok(())
    }

    pub async fn set_reaction(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        subject_id: Option<&str>,
        content: PullRequestReactionContent,
        reacted: bool,
    ) -> Provided<()> {
        let operation = "setReaction";
        let host = &input.host;
        let path = format!("{}/reactions/", pull_path(operation, input, number)?);
        let (kind, id) = match subject_id {
            None => (
                "pull_request",
                self.read_pull(operation, input, number).await?.id,
            ),
            Some(id) => ("pull_request_comment", id.to_string()),
        };
        let reactions: GitCafeReactions = self.read_pages(operation, host, &path).await?;
        let mine = reactions
            .items
            .into_iter()
            .find(|item| {
                item.subject.kind == kind
                    && item.subject.id == id
                    && matches!(&item.emoji, Emoji::Unicode { value }
                        if reaction_content(value) == Some(content))
            })
            .and_then(|item| item.viewer_reaction_id);
        if reacted == mine.is_some() {
            return Ok(());
        }
        let Some(mine) = mine else {
            let emoji = REACTION_EMOJI
                .iter()
                .find(|(candidate, _)| *candidate == content)
                .map(|(_, emoji)| *emoji);
            let body = json!({
                "subject": { "kind": kind, "id": id },
                "emoji": { "kind": "unicode", "value": emoji },
            });
            self.send(operation, host, Method::POST, path, Some(body))
                .await?;
            return Ok(());
        };
        if !is_id(&mine) {
            return Err(failure(
                operation,
                "GitCafe returned an unreadable reaction id.",
                None,
            )
            .into());
        }
        self.send(
            operation,
            host,
            Method::DELETE,
            format!("{path}{mine}"),
            None,
        )
        .await?;
        Ok(())
    }

    pub async fn set_thread_resolution(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        thread_id: &str,
        resolved: bool,
    ) -> Provided<()> {
        let operation = "setThreadResolution";
        let comments = self.read_comments(operation, input, number).await?;
        let root = comments
            .items
            .iter()
            .find(|comment| comment.id == thread_id && comment.thread_id == thread_id)
            .filter(|root| is_id(&root.id))
            .and_then(|root| Some((root, root.version?)));
        let Some((root, version)) = root else {
            return Err(failure(operation, "GitCafe did not return the thread root.", None).into());
        };
        if resolved == root.resolved_at.is_some() {
            return Ok(());
        }
        let path = pull_path(operation, input, number)?;
        let step = if resolved { "resolve" } else { "unresolve" };
        self.write::<Written>(
            operation,
            &input.host,
            Method::POST,
            format!("{path}/comments/{}/{step}", root.id),
            Some(json!({ "expectedVersion": version })),
        )
        .await?;
        Ok(())
    }
}
