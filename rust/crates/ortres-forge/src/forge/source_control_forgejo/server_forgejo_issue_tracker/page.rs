//! Port of `packages/source-control-forgejo/src/server/ForgejoIssueTracker.ts`, lines 476-639:
//! the rest of the `IssueTrackerApi` that `make` builds.

use std::sync::LazyLock;

use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::{
    CAPABILITIES, ForgejoIssueTracker, KIND, Page, Request, issue_path, parse_comments_cursor,
    parse_number, parse_page, refused, repo_path,
};
use crate::server_forgejo_issue_json::{
    ForgejoIssue, ForgejoIssueConfig, ForgejoIssueTemplate, ISSUE_STATES, forgejo_issue_template,
};
use crate::server_forgejo_pull_request_json::{
    FORGEJO_REACTIONS, ForgejoLabel, ForgejoUser, forgejo_actor,
};
use crate::server_issue_tracker::{
    IssueActor, IssueAssigneeCandidate, IssueCandidates, IssueCapabilities, IssueCommentQuery,
    IssueCommentsPage, IssueCommentsQuery, IssueCreateQuery, IssueCreateResult,
    IssueLabelCandidate, IssueListQuery, IssueReactionQuery, IssueScopeTarget, IssueSetStateQuery,
    IssueTarget, IssueTemplateList, IssueTrackerApi, IssueTrackerError, IssueTrackerErrorReason,
    IssueTrackerKind, IssueUpdateQuery, TrackerIssueDetail, TrackerIssuePage,
};

static TRACKER_KIND: LazyLock<IssueTrackerKind> =
    LazyLock::new(|| IssueTrackerKind(KIND.to_string()));

fn scope_of(target: &IssueTarget) -> IssueScopeTarget {
    IssueScopeTarget {
        cwd: target.cwd.clone(),
        host: target.host.clone(),
        scope: target.scope.clone(),
    }
}

fn request(path: String, method: &'static str, body: Value) -> Request {
    Request {
        path,
        method: Some(method),
        body: Some(body),
    }
}

impl ForgejoIssueTracker {
    async fn comments_after(
        &self,
        input: &IssueCommentsQuery,
    ) -> Result<IssueCommentsPage, IssueTrackerError> {
        let Some(before) = parse_comments_cursor(&input.cursor) else {
            return Err(refused(
                "getComments",
                "The cursor was not one Forgejo handed out.",
                None,
            ));
        };
        let (_, path) = self.issue_target("getComments", &input.target)?;
        let target = scope_of(&input.target);
        let viewer = self.viewer_of(&target, "getComments").await?;
        self.comments_page(&target, "getComments", &path, Some(before), &viewer)
            .await
    }

    async fn create_issue(
        &self,
        input: &IssueCreateQuery,
    ) -> Result<IssueCreateResult, IssueTrackerError> {
        let labels = self
            .label_ids(&input.target, "create", &input.labels)
            .await?;
        let body = json!({
            "title": input.title,
            "body": input.body,
            "labels": labels,
            "assignees": input.assignees,
        });
        let path = format!("{}/issues", repo_path(&input.target.scope));
        let issue: ForgejoIssue = self
            .read(&input.target, "create", request(path, "POST", body))
            .await?;
        Ok(IssueCreateResult {
            key: issue.number.to_string(),
            display_key: format!("#{}", issue.number),
            url: issue.html_url,
        })
    }

    async fn add_comment(&self, input: &IssueCommentQuery) -> Result<(), IssueTrackerError> {
        let (_, path) = self.issue_target("comment", &input.target)?;
        let request = request(
            format!("{path}/comments"),
            "POST",
            json!({ "body": input.body }),
        );
        self.write(&scope_of(&input.target), "comment", request)
            .await
    }

    async fn rewrite(&self, input: &IssueUpdateQuery) -> Result<(), IssueTrackerError> {
        let (_, path) = self.issue_target("update", &input.target)?;
        let target = scope_of(&input.target);
        // Resolved before anything is written, so an unknown label changes nothing.
        let labels = match &input.labels {
            Some(names) => Some(self.label_ids(&target, "update", names).await?),
            None => None,
        };
        let fields = async {
            if input.title.is_none() && input.body.is_none() && input.assignees.is_none() {
                return Ok(());
            }
            let mut body = serde_json::Map::new();
            if let Some(title) = &input.title {
                body.insert("title".to_owned(), json!(title));
            }
            if let Some(text) = &input.body {
                body.insert("body".to_owned(), json!(text));
            }
            if let Some(assignees) = &input.assignees {
                body.insert("assignees".to_owned(), json!(assignees));
            }
            let request = request(path.clone(), "PATCH", Value::Object(body));
            self.write(&target, "update", request).await
        };
        let relabel = async {
            let Some(labels) = &labels else {
                return Ok(());
            };
            let request = request(format!("{path}/labels"), "PUT", json!({ "labels": labels }));
            self.write(&target, "update", request).await
        };
        tokio::try_join!(fields, relabel)?;
        Ok(())
    }

    async fn move_to(&self, input: &IssueSetStateQuery) -> Result<(), IssueTrackerError> {
        let Some(wanted) = ISSUE_STATES.iter().find(|state| state.name == input.state) else {
            let detail = format!("A Forgejo issue has no \"{}\" state.", input.state);
            return Err(refused("setState", &detail, None));
        };
        let (_, path) = self.issue_target("setState", &input.target)?;
        let request = request(path, "PATCH", json!({ "state": wanted.category }));
        self.write(&scope_of(&input.target), "setState", request)
            .await
    }

    async fn react(&self, input: &IssueReactionQuery) -> Result<(), IssueTrackerError> {
        let (number, _) = self.issue_target("setReaction", &input.target)?;
        let path = match &input.subject_id {
            None => format!("{}/reactions", issue_path(&input.target.scope, number)),
            Some(id) => {
                // `/^[1-9]\d*$/`.
                if parse_number(id).is_none() && !is_long_number(id) {
                    return Err(refused(
                        "setReaction",
                        "The comment id names no Forgejo comment.",
                        None,
                    ));
                }
                format!(
                    "{}/issues/comments/{id}/reactions",
                    repo_path(&input.target.scope)
                )
            }
        };
        let content = json!(input.content);
        let content = FORGEJO_REACTIONS
            .iter()
            .find(|(name, _)| content.as_str() == Some(name))
            .map(|(_, forgejo)| *forgejo);
        let method = if input.reacted { "POST" } else { "DELETE" };
        let request = request(path, method, json!({ "content": content }));
        self.write(&scope_of(&input.target), "setReaction", request)
            .await
    }

    async fn templates(
        &self,
        target: &IssueScopeTarget,
    ) -> Result<IssueTemplateList, IssueTrackerError> {
        let repository = repo_path(&target.scope);
        let templates = self.read_array::<ForgejoIssueTemplate>(
            target,
            "listTemplates",
            format!("{repository}/issue_templates"),
        );
        // A repository with no config leaves the blank issue where Forgejo puts it.
        let blank = async {
            let config = self
                .read::<ForgejoIssueConfig>(
                    target,
                    "listTemplates",
                    Request::get(format!("{repository}/issue_config")),
                )
                .await;
            match config {
                Ok(config) => Ok(config.blank_issues_enabled != Some(false)),
                Err(error)
                    if matches!(
                        error.reason,
                        IssueTrackerErrorReason::NotFound | IssueTrackerErrorReason::Failed
                    ) =>
                {
                    Ok(true)
                }
                Err(error) => Err(error),
            }
        };
        let (templates, blank_issues_enabled) = tokio::try_join!(templates, blank)?;
        Ok(IssueTemplateList {
            templates: templates
                .iter()
                .filter_map(forgejo_issue_template)
                .collect(),
            external_templates: None,
            blank_issues_enabled,
        })
    }

    async fn candidates(
        &self,
        target: &IssueScopeTarget,
    ) -> Result<IssueCandidates, IssueTrackerError> {
        let repository = repo_path(&target.scope);
        let labels_path = format!("{repository}/labels");
        let assignees_path = format!("{repository}/assignees");
        let (labels, assignees): (Page<ForgejoLabel>, Page<ForgejoUser>) = tokio::try_join!(
            self.read_page(target, "listCandidates", &labels_path, 1),
            self.read_page(target, "listCandidates", &assignees_path, 1),
        )?;
        Ok(IssueCandidates {
            truncated: labels.next_cursor.is_some() || assignees.next_cursor.is_some(),
            labels: labels
                .rows
                .into_iter()
                .map(|label| IssueLabelCandidate {
                    name: label.name,
                    color: label.color,
                    description: label.description,
                })
                .collect(),
            assignees: assignees
                .rows
                .iter()
                .filter_map(|user| forgejo_actor(Some(user)))
                .map(|actor| IssueAssigneeCandidate {
                    id: actor.login.clone(),
                    actor: IssueActor {
                        is_bot: None,
                        login: actor.login,
                        name: actor.name,
                        avatar_url: actor.avatar_url,
                    },
                })
                .collect(),
        })
    }
}

/// A comment id past `u32`, which `/^[1-9]\d*$/` still accepts.
fn is_long_number(id: &str) -> bool {
    !id.is_empty() && !id.starts_with('0') && id.bytes().all(|byte| byte.is_ascii_digit())
}

impl IssueTrackerApi for ForgejoIssueTracker {
    fn kind(&self) -> &IssueTrackerKind {
        &TRACKER_KIND
    }

    fn capabilities(&self) -> &IssueCapabilities {
        &CAPABILITIES
    }

    fn get_viewer<'a>(
        &'a self,
        cwd: &'a str,
        host: &'a str,
    ) -> BoxFuture<'a, Result<String, IssueTrackerError>> {
        Box::pin(self.get_viewer(cwd, host))
    }

    fn list_issues<'a>(
        &'a self,
        input: &'a IssueListQuery,
    ) -> BoxFuture<'a, Result<TrackerIssuePage, IssueTrackerError>> {
        Box::pin(self.list_issues(input))
    }

    fn get_issue<'a>(
        &'a self,
        input: &'a IssueTarget,
    ) -> BoxFuture<'a, Result<TrackerIssueDetail, IssueTrackerError>> {
        Box::pin(self.get_issue(input))
    }

    fn get_comments<'a>(
        &'a self,
        input: &'a IssueCommentsQuery,
    ) -> BoxFuture<'a, Result<IssueCommentsPage, IssueTrackerError>> {
        Box::pin(self.comments_after(input))
    }

    fn create<'a>(
        &'a self,
        input: &'a IssueCreateQuery,
    ) -> Option<BoxFuture<'a, Result<IssueCreateResult, IssueTrackerError>>> {
        Some(Box::pin(self.create_issue(input)))
    }

    fn comment<'a>(
        &'a self,
        input: &'a IssueCommentQuery,
    ) -> Option<BoxFuture<'a, Result<(), IssueTrackerError>>> {
        Some(Box::pin(self.add_comment(input)))
    }

    fn update<'a>(
        &'a self,
        input: &'a IssueUpdateQuery,
    ) -> Option<BoxFuture<'a, Result<(), IssueTrackerError>>> {
        Some(Box::pin(self.rewrite(input)))
    }

    fn set_state<'a>(
        &'a self,
        input: &'a IssueSetStateQuery,
    ) -> Option<BoxFuture<'a, Result<(), IssueTrackerError>>> {
        Some(Box::pin(self.move_to(input)))
    }

    fn set_reaction<'a>(
        &'a self,
        input: &'a IssueReactionQuery,
    ) -> Option<BoxFuture<'a, Result<(), IssueTrackerError>>> {
        Some(Box::pin(self.react(input)))
    }

    fn list_templates<'a>(
        &'a self,
        input: &'a IssueScopeTarget,
    ) -> Option<BoxFuture<'a, Result<IssueTemplateList, IssueTrackerError>>> {
        Some(Box::pin(self.templates(input)))
    }

    fn list_candidates<'a>(
        &'a self,
        input: &'a IssueScopeTarget,
    ) -> Option<BoxFuture<'a, Result<IssueCandidates, IssueTrackerError>>> {
        Some(Box::pin(self.candidates(input)))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::sync::{Arc, Mutex};

    use pretty_assertions::assert_eq;

    use super::*;
    use crate::server_source_control_host::SourceControlProcessOutput;

    type Calls = Arc<Mutex<Vec<(String, String, Option<Value>)>>>;

    fn tracker(
        respond: impl Fn(&str) -> (Value, &'static str) + Send + Sync + 'static,
    ) -> (ForgejoIssueTracker, Calls) {
        let calls: Calls = Arc::default();
        let recorded = calls.clone();
        let api = ForgejoIssueTracker::make(Arc::new(move |input| {
            let method = input.method.clone().unwrap_or_else(|| "GET".to_owned());
            recorded
                .lock()
                .unwrap()
                .push((method, input.path.clone(), input.body.clone()));
            let (stdout, stderr) = respond(&input.path);
            Box::pin(async move {
                Ok(SourceControlProcessOutput {
                    exit_code: json!(0),
                    stdout: stdout.to_string(),
                    stderr: stderr.to_owned(),
                    stdout_truncated: false,
                    stderr_truncated: false,
                    stdout_invalid_utf8: None,
                    stderr_invalid_utf8: None,
                })
            })
        }));
        (api, calls)
    }

    fn target() -> IssueTarget {
        IssueTarget {
            cwd: "/w".into(),
            host: "forgejo.test:3000".into(),
            scope: "acme/web".into(),
            key: "42".into(),
        }
    }

    fn update(title: Option<&str>, labels: &[&str]) -> IssueUpdateQuery {
        IssueUpdateQuery {
            target: target(),
            title: title.map(str::to_owned),
            body: None,
            labels: Some(labels.iter().map(|label| (*label).to_owned()).collect()),
            assignees: None,
            held_assignees: None,
        }
    }

    #[tokio::test]
    async fn cuts_the_unpaged_comments_into_pages_and_resolves_labels_past_the_first_page() {
        let (api, calls) = tracker(|path| {
            let route = path.split('?').next().unwrap_or(path);
            match route {
                "user" => (json!({ "login": "julius" }), ""),
                "repos/acme/web/issues/42/comments" => {
                    let comments: Vec<Value> = (0..51)
                        .map(|index| {
                            json!({
                                "id": index + 1, "body": format!("Comment {}", index + 1),
                                "user": { "login": "theo" },
                                "created_at": "2026-07-02T00:00:00Z", "html_url": "",
                            })
                        })
                        .collect();
                    (json!(comments), "")
                }
                "repos/acme/web/labels" if path.ends_with("page=1") => (
                    json!([{ "id": 3, "name": "bug" }]),
                    "link: <https://forgejo.test:3000/api/v1/x?page=2>; rel=\"next\"\n",
                ),
                "repos/acme/web/labels" => (json!([{ "id": 9, "name": "urgent" }]), "link: \n"),
                _ => (json!([]), ""),
            }
        });
        let page = IssueTrackerApi::get_comments(
            &api,
            &IssueCommentsQuery {
                target: target(),
                cursor: "1782950400000.2".into(),
            },
        )
        .await
        .unwrap();
        let ids: Vec<_> = page.comments.iter().map(|comment| &*comment.id).collect();
        assert_eq!(ids, ["1"]);
        assert_eq!(page.next_cursor, None);
        assert_eq!(
            calls.lock().unwrap()[1].1,
            "repos/acme/web/issues/42/comments"
        );

        calls.lock().unwrap().clear();
        api.rewrite(&update(None, &["bug", "urgent"]))
            .await
            .unwrap();
        assert_eq!(
            calls.lock().unwrap().last(),
            Some(&(
                "PUT".to_owned(),
                "repos/acme/web/issues/42/labels".to_owned(),
                Some(json!({ "labels": [3, 9] }))
            ))
        );
        // A name the repository lacks refuses the save before anything is written.
        calls.lock().unwrap().clear();
        let error = api
            .rewrite(&update(Some("Renamed"), &["bug", "missing"]))
            .await
            .unwrap_err();
        assert_eq!(error.reason, IssueTrackerErrorReason::Failed);
        let methods: Vec<_> = calls
            .lock()
            .unwrap()
            .iter()
            .map(|call| call.0.clone())
            .collect();
        assert_eq!(methods, ["GET", "GET"]);
    }

    #[tokio::test]
    async fn comments_open_on_the_newest_slice_and_page_back_to_the_first() {
        let (api, _) = tracker(|path| {
            let route = path.split('?').next().unwrap_or(path);
            match route {
                "user" => (json!({ "login": "julius" }), ""),
                "repos/acme/web/issues/42/comments" => {
                    let comments: Vec<Value> = (0..51)
                        .map(|index| {
                            let minutes = index * 7;
                            json!({
                                "id": index + 1, "body": format!("Comment {}", index + 1),
                                "user": { "login": "theo" },
                                "created_at": format!(
                                    "2026-07-02T{:02}:{:02}:00Z", minutes / 60, minutes % 60
                                ),
                                "html_url": "",
                            })
                        })
                        .collect();
                    (json!(comments), "")
                }
                _ => (json!([]), ""),
            }
        });
        let target = target();
        let comments = |cursor: Option<&str>| async {
            let page = IssueTrackerApi::get_comments(
                &api,
                &IssueCommentsQuery {
                    target: target.clone(),
                    cursor: cursor.unwrap_or_default().to_owned(),
                },
            )
            .await
            .unwrap();
            (
                page.comments
                    .iter()
                    .map(|comment| comment.id.clone())
                    .collect::<Vec<_>>(),
                page.next_cursor,
            )
        };
        let newest = api
            .comments_page(
                &target,
                "getIssue",
                "repos/acme/web/issues/42",
                None,
                "julius",
            )
            .await
            .unwrap();
        assert_eq!(
            newest
                .comments
                .iter()
                .map(|comment| comment.id.as_str())
                .collect::<Vec<_>>(),
            (2..=51).map(|id| id.to_string()).collect::<Vec<_>>()
        );
        let cursor = newest.next_cursor.unwrap();
        assert_eq!(cursor, "1782950820000.2");
        let older = comments(Some(&cursor)).await;
        assert_eq!(older.0, ["1"]);
        assert_eq!(older.1, None);
    }

    #[tokio::test]
    async fn moves_an_issue_to_a_state_by_its_name_and_refuses_any_other_name() {
        let (api, calls) = tracker(|_| (json!({}), ""));
        let state = |state: &str| IssueSetStateQuery {
            target: target(),
            state: state.into(),
        };
        api.move_to(&state("Closed")).await.unwrap();
        api.move_to(&state("Open")).await.unwrap();
        // The category is not a state name: nothing is sent for it.
        let error = api.move_to(&state("closed")).await.unwrap_err();
        assert_eq!(
            (error.operation.as_str(), error.reason),
            ("setState", IssueTrackerErrorReason::Failed)
        );
        let patch = |state: &str| {
            (
                "PATCH".to_owned(),
                "repos/acme/web/issues/42".to_owned(),
                Some(json!({ "state": state })),
            )
        };
        assert_eq!(*calls.lock().unwrap(), [patch("closed"), patch("open")]);
    }
}
