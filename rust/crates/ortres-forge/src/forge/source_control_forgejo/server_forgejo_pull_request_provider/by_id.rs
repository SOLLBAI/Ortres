//! Port of `packages/source-control-forgejo/src/server/ForgejoPullRequestProvider.ts`,
//! lines 463-792 (the diff reads and every write). `getChangeRequestActivity` is in `mod.rs`.

use std::collections::BTreeMap;

use ortres_shared::js_text::js_trim;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{
    At, Failed, ForgejoPullRequestProvider, ForgejoUserSearch, USER_SEARCH_LIMIT, actor, at,
    failure, forgejo_action_summary, issue_path, link_header, names_next, pull_path,
    review_comment_id,
};
use crate::server_diff_file_revisions::parse_diff_file_revisions;
use crate::server_forgejo_pull_request_json::{
    FORGEJO_REACTIONS, ForgejoCommit, ForgejoLabel, ForgejoReview, ForgejoUser, forgejo_actor,
};
use crate::server_pull_request_provider::provider_diff_file_contents::{
    ProviderDiffFileContents, ProviderFileRevisions, ProviderFilterOptionPage,
    ProviderRepositoryRef, PullRequestAction, PullRequestLabelCandidate,
    PullRequestLabelCandidateList, PullRequestMergeMethod, PullRequestReactionContent,
    PullRequestReviewCommentDraft, PullRequestReviewVerdict, PullRequestReviewerCandidate,
    PullRequestReviewerCandidateList, PullRequestUpdateMethod,
};
use crate::server_pull_request_provider::{
    ProviderChangeRequestSummary, ProviderDiffSlice, PullRequestActor, PullRequestLabel,
    PullRequestProviderError,
};

use super::super::server_forgejo_issue_tracker::{encode_uri_component, repo_path, search_params};

/// `{ content: Schema.String, encoding: Schema.Literal("base64") }`.
#[derive(Deserialize)]
struct FileContents {
    content: String,
    encoding: Base64,
}

#[derive(Deserialize)]
enum Base64 {
    #[serde(rename = "base64")]
    Base64,
}

/// Node's `Buffer.from(content, "base64").toString("utf8")`: both alphabets, skipping what it
/// cannot read and stopping at the padding.
fn decode_base64(content: &str) -> String {
    let mut bytes = Vec::new();
    let (mut buffer, mut bits) = (0u32, 0u32);
    for byte in content.bytes().take_while(|byte| *byte != b'=') {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => continue,
        };
        // Only the low `bits` are still unread, so what shifts out has been written.
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((buffer >> bits) as u8);
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn unsupported(operation: &str) -> PullRequestProviderError {
    let detail = format!("Forgejo does not expose {operation} through its API.");
    failure(operation, &detail, None).into()
}

fn action_name(action: PullRequestAction) -> String {
    serde_json::to_value(action)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn actors(users: &[ForgejoUser]) -> Vec<PullRequestActor> {
    users
        .iter()
        .filter_map(|user| forgejo_actor(Some(user)))
        .map(actor)
        .collect()
}

impl ForgejoPullRequestProvider {
    async fn write(
        &self,
        input: At<'_>,
        path: &str,
        method: &str,
        body: Option<Value>,
    ) -> Result<(), Failed> {
        self.send(input, path, Some(method), body).await.map(|_| ())
    }

    pub async fn get_file_revisions(
        &self,
        input: &ProviderRepositoryRef,
        number: u64,
        paths: &[String],
    ) -> Result<ProviderFileRevisions, PullRequestProviderError> {
        let path = format!("{}.diff", pull_path(&input.repository, number));
        let result = self.request(at(input), &path).await?;
        if result.stdout_truncated {
            return Err(failure(
                "getFileRevisions",
                "Forgejo diff exceeded the output limit.",
                None,
            )
            .into());
        }
        let mut revisions: BTreeMap<String, String> = parse_diff_file_revisions(&result.stdout)
            .into_iter()
            .collect();
        for path in paths {
            revisions.entry(path.clone()).or_default();
        }
        Ok(ProviderFileRevisions {
            revisions,
            complete: Some(true),
        })
    }

    pub async fn get_diff(
        &self,
        input: &ProviderRepositoryRef,
        number: u64,
        commit: Option<&str>,
    ) -> Result<ProviderDiffSlice, PullRequestProviderError> {
        let path = match commit.filter(|commit| !commit.is_empty()) {
            Some(commit) => format!(
                "{}/git/commits/{}.diff",
                repo_path(&input.repository),
                encode_uri_component(commit)
            ),
            None => format!("{}.diff", pull_path(&input.repository, number)),
        };
        let result = self.request(at(input), &path).await?;
        Ok(ProviderDiffSlice {
            patch: result.stdout,
            truncated: result.stdout_truncated,
            next_cursor: None,
            omitted_file_stats: None,
            withheld_files_readable: None,
        })
    }

    /// One file at one ref, of `repository`.
    async fn contents(
        &self,
        input: &ProviderRepositoryRef,
        repository: &str,
        reference: &str,
        file: &str,
    ) -> Result<String, Failed> {
        let segments: Vec<String> = file.split('/').map(encode_uri_component).collect();
        let path = format!(
            "{}/contents/{}?ref={}",
            repo_path(repository),
            segments.join("/"),
            encode_uri_component(reference)
        );
        let target = At {
            repository: Some(repository),
            ..at(input)
        };
        let file: FileContents = self.read(target, &path).await?;
        let Base64::Base64 = file.encoding;
        Ok(decode_base64(&file.content))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn get_diff_file_contents(
        &self,
        input: &ProviderRepositoryRef,
        number: u64,
        commit: Option<&str>,
        change_type: &str,
        old_path: &str,
        new_path: &str,
    ) -> Result<ProviderDiffFileContents, PullRequestProviderError> {
        let pr = self.get_pull(at(input), number).await?;
        let commit = commit.filter(|commit| !commit.is_empty());
        let read_commit: Option<ForgejoCommit> = match commit {
            Some(commit) => {
                let path = format!(
                    "{}/git/commits/{}?files=false&verification=false",
                    repo_path(&input.repository),
                    encode_uri_component(commit)
                );
                Some(self.read(at(input), &path).await?)
            }
            None => None,
        };
        let old_ref = match &read_commit {
            Some(read) => read.parents.first().map(|parent| parent.sha.clone()),
            None => pr
                .merge_base
                .clone()
                .filter(|base| !base.is_empty())
                .or_else(|| Some(pr.base.sha.clone())),
        };
        let new_ref = commit.map_or_else(|| pr.head.sha.clone(), str::to_owned);
        let head = pr
            .head
            .repo
            .as_ref()
            .map_or(input.repository.as_str(), |repo| repo.full_name.as_str());
        let old = async {
            match old_ref.as_deref().filter(|reference| !reference.is_empty()) {
                Some(reference) if change_type != "new" => {
                    self.contents(input, &input.repository, reference, old_path)
                        .await
                }
                _ => Ok(String::new()),
            }
        };
        let new = async {
            if change_type == "deleted" {
                return Ok(String::new());
            }
            self.contents(input, head, &new_ref, new_path).await
        };
        let (old_contents, new_contents) = tokio::try_join!(old, new)?;
        Ok(ProviderDiffFileContents {
            old_contents,
            new_contents,
        })
    }

    async fn merge_pull(
        &self,
        input: At<'_>,
        number: u64,
        expected_head_sha: Option<&str>,
        merge_method: Option<PullRequestMergeMethod>,
        merge_when_checks_succeed: bool,
    ) -> Result<(), Failed> {
        let pull = pull_path(input.repository.unwrap_or_default(), number);
        let delete_branch = self
            .get_repo(input)
            .await?
            .default_delete_branch_after_merge
            .unwrap_or(false);
        let method = match merge_method {
            Some(PullRequestMergeMethod::FastForward) => json!("fast-forward-only"),
            Some(method) => json!(method),
            None => json!("merge"),
        };
        let mut body = Map::new();
        body.insert("Do".to_owned(), method);
        body.insert("delete_branch_after_merge".to_owned(), json!(delete_branch));
        if let Some(sha) = expected_head_sha {
            body.insert("head_commit_id".to_owned(), json!(sha));
        }
        if merge_when_checks_succeed {
            body.insert("merge_when_checks_succeed".to_owned(), json!(true));
        }
        let merged = self
            .write(
                input,
                &format!("{pull}/merge"),
                "POST",
                Some(Value::Object(body)),
            )
            .await;
        // Forgejo merges before deleting the branch, so a refused deletion still merged.
        if let Err(error) = merged {
            let merged_anyway =
                delete_branch && self.get_pull(input, number).await.is_ok_and(|pr| pr.merged);
            if !merged_anyway {
                return Err(error);
            }
        }
        Ok(())
    }

    /// The answer of a close or reopen carries the pull request.
    #[allow(clippy::too_many_arguments)]
    pub async fn run_action(
        &self,
        input: &ProviderRepositoryRef,
        number: u64,
        action: PullRequestAction,
        expected_head_sha: Option<&str>,
        merge_method: Option<PullRequestMergeMethod>,
        update_method: Option<PullRequestUpdateMethod>,
    ) -> Result<Option<ProviderChangeRequestSummary>, PullRequestProviderError> {
        let pull = pull_path(&input.repository, number);
        match action {
            PullRequestAction::Merge => {
                self.merge_pull(at(input), number, expected_head_sha, merge_method, false)
                    .await?;
                Ok(None)
            }
            PullRequestAction::EnableAutoMerge => {
                self.merge_pull(at(input), number, expected_head_sha, merge_method, true)
                    .await?;
                Ok(None)
            }
            PullRequestAction::DisableAutoMerge => {
                self.write(at(input), &format!("{pull}/merge"), "DELETE", None)
                    .await?;
                Ok(None)
            }
            PullRequestAction::Close | PullRequestAction::Reopen => {
                let state = if action == PullRequestAction::Close {
                    "closed"
                } else {
                    "open"
                };
                let result = self
                    .send(
                        at(input),
                        &pull,
                        Some("PATCH"),
                        Some(json!({ "state": state })),
                    )
                    .await?;
                Ok(forgejo_action_summary(&result.stdout))
            }
            PullRequestAction::UpdateBranch => {
                let style = update_method.map_or_else(|| json!("merge"), |method| json!(method));
                let style = style.as_str().unwrap_or("merge");
                let path = format!("{pull}/update?style={style}");
                self.write(at(input), &path, "POST", None).await?;
                Ok(None)
            }
            other => Err(unsupported(&action_name(other))),
        }
    }

    pub async fn update_change_request(
        &self,
        input: &ProviderRepositoryRef,
        number: u64,
        title: Option<&str>,
        body: Option<&str>,
    ) -> Result<(), PullRequestProviderError> {
        let mut fields = Map::new();
        if let Some(title) = title {
            fields.insert("title".to_owned(), json!(title));
        }
        if let Some(body) = body {
            fields.insert("body".to_owned(), json!(body));
        }
        let path = pull_path(&input.repository, number);
        self.write(at(input), &path, "PATCH", Some(Value::Object(fields)))
            .await?;
        Ok(())
    }

    pub async fn comment(
        &self,
        input: &ProviderRepositoryRef,
        number: u64,
        body: &str,
    ) -> Result<(), PullRequestProviderError> {
        let path = format!("{}/comments", issue_path(&input.repository, number));
        self.write(at(input), &path, "POST", Some(json!({ "body": body })))
            .await?;
        Ok(())
    }

    pub async fn update_comment(
        &self,
        input: &ProviderRepositoryRef,
        comment_id: &str,
        body: &str,
    ) -> Result<(), PullRequestProviderError> {
        let path = format!(
            "{}/issues/comments/{}",
            repo_path(&input.repository),
            encode_uri_component(comment_id)
        );
        self.write(at(input), &path, "PATCH", Some(json!({ "body": body })))
            .await?;
        Ok(())
    }

    pub async fn submit_review(
        &self,
        input: &ProviderRepositoryRef,
        number: u64,
        verdict: PullRequestReviewVerdict,
        body: &str,
        comments: &[PullRequestReviewCommentDraft],
        expected_head_sha: Option<&str>,
    ) -> Result<(), PullRequestProviderError> {
        let pr = self.get_pull(at(input), number).await?;
        let event = match verdict {
            PullRequestReviewVerdict::Approve => "APPROVED",
            PullRequestReviewVerdict::RequestChanges => "REQUEST_CHANGES",
            PullRequestReviewVerdict::Comment => "COMMENT",
        };
        let comments: Vec<Value> = comments
            .iter()
            .map(|comment| {
                let position = &comment.position;
                let old = position.kind == "deleted"
                    || (position.kind == "context" && position.side.as_deref() == Some("left"));
                let path = match &comment.old_path {
                    Some(old_path) if old => old_path,
                    _ => &comment.path,
                };
                let (old_position, new_position) = if old {
                    (position.old_line.unwrap_or(0), 0)
                } else {
                    (0, position.new_line.unwrap_or(0))
                };
                json!({
                    "path": path, "body": comment.body,
                    "old_position": old_position, "new_position": new_position,
                })
            })
            .collect();
        let review = json!({
            "event": event,
            "body": body,
            "commit_id": expected_head_sha.unwrap_or(&pr.head.sha),
            "comments": comments,
        });
        let path = format!("{}/reviews", pull_path(&input.repository, number));
        self.write(at(input), &path, "POST", Some(review)).await?;
        Ok(())
    }

    pub async fn list_reviewer_candidates(
        &self,
        input: &ProviderRepositoryRef,
        number: u64,
    ) -> Result<PullRequestReviewerCandidateList, PullRequestProviderError> {
        // Unpaginated in Forgejo: paging it returns the full list on every page.
        let assignees = format!("{}/assignees", repo_path(&input.repository));
        let (pr, users) = tokio::try_join!(
            self.get_pull(at(input), number),
            self.read_array::<ForgejoUser>(at(input), &assignees),
        )?;
        let author = pr.user.as_ref().map(|user| user.login.as_str());
        let candidates = users
            .iter()
            .filter(|user| Some(user.login.as_str()) != author)
            .filter_map(|user| {
                let actor = forgejo_actor(Some(user))?;
                Some(PullRequestReviewerCandidate {
                    is_bot: None,
                    login: actor.login,
                    name: actor.name,
                    avatar_url: actor.avatar_url,
                    id: user.login.clone(),
                    kind: "user".to_owned(),
                    is_requested: pr.requested_reviewers.as_ref().is_some_and(|requested| {
                        requested
                            .iter()
                            .any(|reviewer| reviewer.login == user.login)
                    }),
                })
            })
            .collect();
        Ok(PullRequestReviewerCandidateList {
            candidates,
            truncated: false,
        })
    }

    /// `reviewers` are candidate ids.
    pub async fn set_reviewer_request(
        &self,
        input: &ProviderRepositoryRef,
        number: u64,
        reviewers: &[String],
        requested: bool,
    ) -> Result<(), PullRequestProviderError> {
        let path = format!(
            "{}/requested_reviewers",
            pull_path(&input.repository, number)
        );
        let method = if requested { "POST" } else { "DELETE" };
        let body = json!({ "reviewers": reviewers });
        self.write(at(input), &path, method, Some(body)).await?;
        Ok(())
    }

    async fn labels(
        &self,
        input: &ProviderRepositoryRef,
    ) -> Result<(Vec<ForgejoLabel>, bool), Failed> {
        let path = format!("{}/labels", repo_path(&input.repository));
        self.page(at(input), &path).await
    }

    pub async fn list_label_candidates(
        &self,
        input: &ProviderRepositoryRef,
        number: u64,
    ) -> Result<PullRequestLabelCandidateList, PullRequestProviderError> {
        let (pr, (labels, truncated)) =
            tokio::try_join!(self.get_pull(at(input), number), self.labels(input))?;
        let candidates = labels
            .into_iter()
            .map(|label| PullRequestLabelCandidate {
                is_applied: pr
                    .labels
                    .as_ref()
                    .is_some_and(|applied| applied.iter().any(|applied| applied.id == label.id)),
                name: label.name,
                color: label.color,
                description: label.description,
            })
            .collect();
        Ok(PullRequestLabelCandidateList {
            candidates,
            truncated,
        })
    }

    pub async fn list_repository_labels(
        &self,
        input: &ProviderRepositoryRef,
    ) -> Result<ProviderFilterOptionPage<PullRequestLabel>, PullRequestProviderError> {
        let (labels, truncated) = self.labels(input).await?;
        Ok(ProviderFilterOptionPage {
            items: labels
                .into_iter()
                .map(|label| PullRequestLabel {
                    name: label.name,
                    color: label.color,
                    description: None,
                })
                .collect(),
            truncated,
        })
    }

    pub async fn search_repository_authors(
        &self,
        input: &ProviderRepositoryRef,
        query: Option<&str>,
    ) -> Result<ProviderFilterOptionPage<PullRequestActor>, PullRequestProviderError> {
        let query = js_trim(query.unwrap_or_default());
        // Before anything is typed the repository's own people stand in; a search reaches
        // contributors from forks, who are never assignable.
        if query.is_empty() {
            let path = format!("{}/assignees", repo_path(&input.repository));
            let users: Vec<ForgejoUser> = self.read_array(at(input), &path).await?;
            return Ok(ProviderFilterOptionPage {
                items: actors(&users),
                truncated: false,
            });
        }
        let params = [
            ("q", query.to_owned()),
            ("limit", USER_SEARCH_LIMIT.to_string()),
        ];
        let path = format!("users/search?{}", search_params(&params));
        let result = self.request(at(input), &path).await?;
        if result.stdout_truncated {
            return Err(failure(&path, "Forgejo response exceeded the output limit.", None).into());
        }
        let found: ForgejoUserSearch = serde_json::from_str(&result.stdout).map_err(|cause| {
            failure(
                &path,
                "Forgejo returned an invalid response.",
                Some(cause.to_string()),
            )
        })?;
        let users = found.data.unwrap_or_default();
        // A server may cap pages below the limit asked for; its `link` header still says more.
        let next = link_header(&result.stderr).is_some_and(|links| names_next(&links));
        Ok(ProviderFilterOptionPage {
            truncated: next || users.len() >= USER_SEARCH_LIMIT,
            items: actors(&users),
        })
    }

    pub async fn set_labels(
        &self,
        input: &ProviderRepositoryRef,
        number: u64,
        labels: &[String],
        applied: bool,
    ) -> Result<(), PullRequestProviderError> {
        let (known, _) = self.labels(input).await?;
        let selected: Vec<i64> = known
            .iter()
            .filter(|label| labels.contains(&label.name))
            .map(|label| label.id)
            .collect();
        if selected.len() != labels.len() {
            return Err(failure(
                "setLabels",
                "One or more requested labels could not be found.",
                None,
            )
            .into());
        }
        let path = format!("{}/labels", issue_path(&input.repository, number));
        if applied {
            let body = json!({ "labels": selected });
            self.write(at(input), &path, "POST", Some(body)).await?;
        } else {
            for id in selected {
                self.write(at(input), &format!("{path}/{id}"), "DELETE", None)
                    .await?;
            }
        }
        Ok(())
    }

    pub async fn set_reaction(
        &self,
        input: &ProviderRepositoryRef,
        number: u64,
        subject_id: Option<&str>,
        content: PullRequestReactionContent,
        reacted: bool,
    ) -> Result<(), PullRequestProviderError> {
        // `/^[1-9]\d*$/`.
        let is_number = |id: &str| {
            !id.is_empty() && !id.starts_with('0') && id.bytes().all(|b| b.is_ascii_digit())
        };
        let refuse = |detail: &str| -> PullRequestProviderError {
            failure("setReaction", detail, None).into()
        };
        let mut comment_id = subject_id.map(str::to_owned);
        if let Some(review) = subject_id.and_then(|id| id.strip_prefix("review:")) {
            if !is_number(review) {
                return Err(refuse("Invalid Forgejo review ID."));
            }
            let path = format!("{}/reviews/{review}", pull_path(&input.repository, number));
            let review: ForgejoReview = self.read(at(input), &path).await?;
            comment_id = review_comment_id(&review);
            if comment_id.is_none() {
                return Err(refuse(
                    "Forgejo did not return a comment ID for this review.",
                ));
            }
        }
        let comment_id = comment_id.filter(|id| !id.is_empty());
        if comment_id.as_deref().is_some_and(|id| !is_number(id)) {
            return Err(refuse("Invalid Forgejo comment ID."));
        }
        let path = match comment_id {
            Some(id) => format!(
                "{}/issues/comments/{id}/reactions",
                repo_path(&input.repository)
            ),
            None => format!("{}/reactions", issue_path(&input.repository, number)),
        };
        let name = json!(content);
        let content = FORGEJO_REACTIONS
            .iter()
            .find(|(known, _)| name.as_str() == Some(known))
            .map(|(_, forgejo)| *forgejo);
        let method = if reacted { "POST" } else { "DELETE" };
        let body = json!({ "content": content });
        self.write(at(input), &path, method, Some(body)).await?;
        Ok(())
    }

    pub fn reply_to_thread(&self) -> Result<(), PullRequestProviderError> {
        Err(unsupported("thread replies"))
    }

    pub fn set_thread_resolution(&self) -> Result<(), PullRequestProviderError> {
        Err(unsupported("thread resolution"))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::sync::{Arc, Mutex};

    use pretty_assertions::assert_eq;

    use super::*;
    use crate::server_source_control_host::SourceControlProcessOutput;

    type Writes = Arc<Mutex<Vec<(String, Option<Value>)>>>;

    fn provider(
        respond: impl Fn(&str) -> (String, bool) + Send + Sync + 'static,
    ) -> (ForgejoPullRequestProvider, Writes) {
        let writes: Writes = Arc::default();
        let recorded = writes.clone();
        let provider = ForgejoPullRequestProvider::make(Arc::new(move |input| {
            assert_eq!(input.base.host.as_deref(), Some("forge.example:3000"));
            if input.method.is_some() {
                recorded
                    .lock()
                    .unwrap()
                    .push((input.path.clone(), input.body.clone()));
            }
            let (stdout, truncated) = respond(&input.path);
            Box::pin(async move {
                Ok(SourceControlProcessOutput {
                    exit_code: json!(0),
                    stdout,
                    stderr: String::new(),
                    stdout_truncated: truncated,
                    stderr_truncated: false,
                    stdout_invalid_utf8: None,
                    stderr_invalid_utf8: None,
                })
            })
        }));
        (provider, writes)
    }

    fn reference(repository: &str) -> ProviderRepositoryRef {
        ProviderRepositoryRef {
            cwd: "/forgejo".into(),
            repository: repository.into(),
            host: "forge.example:3000".into(),
        }
    }

    #[tokio::test]
    async fn reads_file_revisions_from_the_diff_and_refuses_a_truncated_one() {
        let diff = [
            "diff --git a/alpha.ts b/alpha.ts",
            "index eb2d7c5..b485fe5 100644",
            "diff --git a/beta.ts b/beta.ts",
            "index b39e8b3..5851425 100644",
            "diff --git \"a/caf\\303\\251 notes.txt\" \"b/caf\\303\\251 notes.txt\"",
            "index ffd99ce..6dd9855 100644",
            "diff --git a/deleted.txt b/deleted.txt",
            "deleted file mode 100644",
            "index 233f5c6..0000000",
            "diff --git a/old.txt b/renamed.txt",
            "similarity index 100%",
            "rename from old.txt",
            "rename to renamed.txt",
            "",
        ]
        .join("\n");
        let paths: Vec<String> = [
            "alpha.ts",
            "beta.ts",
            "café notes.txt",
            "deleted.txt",
            "renamed.txt",
        ]
        .map(str::to_owned)
        .to_vec();
        for truncated in [false, true] {
            let diff = diff.clone();
            let (api, _) = provider(move |path| {
                assert_eq!(path, "repos/reviewer/project/pulls/1.diff");
                (diff.clone(), truncated)
            });
            let answer = api
                .get_file_revisions(&reference("reviewer/project"), 1, &paths)
                .await;
            if truncated {
                assert_eq!(
                    answer.unwrap_err().detail,
                    "Forgejo diff exceeded the output limit."
                );
                continue;
            }
            let answer = answer.unwrap();
            assert_eq!(answer.complete, Some(true));
            let revisions: Vec<_> = paths
                .iter()
                .map(|path| answer.revisions.get(path).map(String::as_str))
                .collect();
            assert_eq!(
                revisions,
                ["b485fe5", "5851425", "6dd9855", "0000000", ""].map(Some)
            );
        }
    }

    #[test]
    fn decodes_base64_as_node_does() {
        assert_eq!(decode_base64("aGVs\nbG8="), "hello");
        assert_eq!(decode_base64("aGVsbG8"), "hello");
    }

    #[tokio::test]
    async fn merges_with_forgejos_fast_forward_only_style() {
        let (api, writes) = provider(|path| match path {
            "repos/maria/project" => (json!({ "full_name": "maria/project" }).to_string(), false),
            _ => (String::new(), false),
        });
        api.run_action(
            &reference("maria/project"),
            3,
            PullRequestAction::Merge,
            None,
            Some(PullRequestMergeMethod::FastForward),
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            *writes.lock().unwrap(),
            [(
                "repos/maria/project/pulls/3/merge".to_owned(),
                Some(json!({ "Do": "fast-forward-only", "delete_branch_after_merge": false }))
            )]
        );
    }
}
