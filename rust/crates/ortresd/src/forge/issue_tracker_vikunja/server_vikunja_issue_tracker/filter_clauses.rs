//! Port of `packages/issue-tracker-vikunja/src/server/VikunjaIssueTracker.ts` lines 461–664:
//! the listing, the reads and writes, and the trait implementations over `mod.rs`.

use std::collections::HashSet;
use std::sync::LazyLock;

use futures::future::BoxFuture;
use ortres_shared::js_text::js_trim;

use super::{
    CAPABILITIES, EMOJI_BY_CONTENT, KanbanContext, TaskPatch, VIEWER_PERMISSIONS,
    VikunjaIssueTracker, build_update_payload, descriptor, done_state, failed, filled,
    matches_involvement, normalize_hex_color, not_found, open_state, parse_positive_int,
    states_for_project, to_actor, to_comment, to_reactions, to_summary, user_login,
};
use crate::forge::issue_tracker_vikunja::list_project_users::{CreateTaskInput, ListTasksInput};
use crate::forge::issue_tracker_vikunja::server_vikunja_api::KIND;
use crate::forge::issue_tracker_vikunja::shared_issue_url::{
    parse_vikunja_issue_url, vikunja_task_url,
};
use crate::forge::source_control_core::shared_definition::IssueLink;
use crate::server_issue_tracker::{
    IssueAssigneeCandidate, IssueCandidates, IssueCapabilities, IssueCommentQuery,
    IssueCommentsPage, IssueCommentsQuery, IssueCreateQuery, IssueCreateResult,
    IssueLabelCandidate, IssueListQuery, IssueListSort, IssueListState, IssueReactionQuery,
    IssueScopeTarget, IssueSetStateQuery, IssueTarget, IssueTrackerApi, IssueTrackerError,
    IssueTrackerKind, IssueTrackerProbeResult, IssueUpdateQuery, ParsedIssueUrl,
    StandaloneIssueTrackerApi, StandaloneIssueTrackerDescriptor, TrackerIssueDetail,
    TrackerIssuePage,
};

static TRACKER_KIND: LazyLock<IssueTrackerKind> =
    LazyLock::new(|| IssueTrackerKind(KIND.to_string()));
static DESCRIPTOR: LazyLock<StandaloneIssueTrackerDescriptor> = LazyLock::new(descriptor);

fn lowered(value: &str) -> String {
    js_trim(value).to_lowercase()
}

impl VikunjaIssueTracker {
    async fn list(&self, input: &IssueListQuery) -> Result<TrackerIssuePage, IssueTrackerError> {
        let project_id = self.require_project_id("listIssues", &input.target.scope)? as f64;
        let base_url = self.require_base_url("listIssues").await?;
        let page = input
            .cursor
            .as_deref()
            .and_then(parse_positive_int)
            .unwrap_or(1)
            .unsigned_abs();

        let views = self
            .vikunja
            .list_project_views(project_id)
            .await
            .unwrap_or_default();
        let list_view = views
            .iter()
            .find(|view| view.view_kind == "list")
            .or_else(|| views.iter().find(|view| view.view_kind == "table"));
        let kanban = match views.iter().find(|view| view.view_kind == "kanban") {
            None => None,
            Some(view) => self
                .vikunja
                .list_buckets(project_id, view.id)
                .await
                .ok()
                .map(|buckets| KanbanContext {
                    done_bucket_id: view.done_bucket_id.flatten().filter(|id| *id > 0.0),
                    buckets,
                }),
        };

        let mut filter_clauses = Vec::new();
        if list_view.is_none() {
            filter_clauses.push(format!("project_id = {project_id}"));
        }
        match input.state {
            IssueListState::Open => filter_clauses.push("done = false".to_string()),
            IssueListState::Closed => filter_clauses.push("done = true".to_string()),
            IssueListState::All => {}
        }

        let result = self
            .vikunja
            .list_tasks(ListTasksInput {
                project_id,
                view_id: list_view.map(|view| view.id),
                page,
                per_page: u64::from(input.limit),
                sort_by: Some(
                    match input.sort {
                        IssueListSort::Created => "created",
                        IssueListSort::Updated => "updated",
                    }
                    .to_string(),
                ),
                search: input.query.clone(),
                filter: (!filter_clauses.is_empty()).then(|| filter_clauses.join(" && ")),
            })
            .await?;

        let required_labels: Vec<String> = input
            .labels
            .iter()
            .flatten()
            .map(|label| lowered(label))
            .collect();
        let required_assignee = input.assignee.as_deref().map(lowered);

        let items = result
            .tasks
            .iter()
            .filter(|task| {
                if task.project_id != project_id || !matches_involvement(task, &input.involvement) {
                    return false;
                }
                if !required_labels.is_empty() {
                    let task_labels: HashSet<String> = task
                        .labels
                        .iter()
                        .flatten()
                        .flatten()
                        .map(|label| lowered(&label.title))
                        .collect();
                    if !required_labels
                        .iter()
                        .all(|wanted| task_labels.contains(wanted))
                    {
                        return false;
                    }
                }
                required_assignee.as_ref().is_none_or(|wanted| {
                    task.assignees
                        .iter()
                        .flatten()
                        .flatten()
                        .any(|user| user_login(user).to_lowercase() == *wanted)
                })
            })
            .map(|task| to_summary(task, &base_url, kanban.as_ref(), None))
            .collect();
        let total_pages = u64::try_from(result.total_pages).unwrap_or(u64::MAX);
        Ok(TrackerIssuePage {
            items,
            next_cursor: (page < total_pages).then(|| (page + 1).to_string()),
        })
    }

    async fn detail(&self, input: &IssueTarget) -> Result<TrackerIssueDetail, IssueTrackerError> {
        let task_id = self.require_task_id("getIssue", &input.key)? as f64;
        let base_url = self.require_base_url("getIssue").await?;
        let task = self.vikunja.get_task(task_id).await?;
        let comments = self
            .vikunja
            .list_comments(task_id)
            .await
            .unwrap_or_default();
        let me = self
            .vikunja
            .viewer(None)
            .await
            .ok()
            .map(|viewer| viewer.user);
        let Some(task) = task else {
            return Err(not_found("getIssue"));
        };
        let kanban = self.load_kanban(task.project_id).await;
        let viewer_id = me.as_ref().map(|user| user.id);
        Ok(TrackerIssueDetail {
            summary: to_summary(&task, &base_url, kanban.as_ref(), Some(comments.len())),
            body: task.description.clone().flatten().unwrap_or_default(),
            viewer: me.as_ref().map(user_login),
            viewer_permissions: VIEWER_PERMISSIONS,
            states: states_for_project(kanban.as_ref()),
            reactions: Some(to_reactions(
                task.reactions.iter().flatten().next(),
                viewer_id,
            )),
            comments: comments
                .iter()
                .map(|comment| to_comment(comment, viewer_id))
                .collect(),
            comments_cursor: None,
            events: Vec::new(),
            linked_pull_requests: Vec::new(),
        })
    }

    async fn create_task(
        &self,
        input: &IssueCreateQuery,
    ) -> Result<IssueCreateResult, IssueTrackerError> {
        let project_id = self.require_project_id("create", &input.target.scope)? as f64;
        let base_url = self.require_base_url("create").await?;
        let label_ids = self.resolve_label_ids("create", &input.labels).await?;
        let assignee_ids = self
            .resolve_assignee_ids("create", project_id, &input.assignees)
            .await?;
        let created = self
            .vikunja
            .create_task(
                project_id,
                CreateTaskInput {
                    title: input.title.clone(),
                    description: Some(input.body.clone()),
                },
            )
            .await?;
        if !label_ids.is_empty() {
            self.vikunja.set_task_labels(created.id, label_ids).await?;
        }
        if !assignee_ids.is_empty() {
            self.vikunja
                .set_task_assignees(created.id, assignee_ids)
                .await?;
        }
        Ok(IssueCreateResult {
            key: created.id.to_string(),
            display_key: filled(&created.identifier)
                .map_or_else(|| format!("#{}", created.id), str::to_string),
            url: vikunja_task_url(&base_url, created.id as i64),
        })
    }

    async fn update_task(&self, input: &IssueUpdateQuery) -> Result<(), IssueTrackerError> {
        let task = self.require_project_task("update", &input.target).await?;
        if input.title.is_some() || input.body.is_some() {
            let patch = TaskPatch {
                title: input.title.clone(),
                description: input.body.clone(),
                ..TaskPatch::default()
            };
            self.vikunja
                .update_task(task.id, build_update_payload(&task, &patch))
                .await?;
        }
        if let Some(labels) = &input.labels {
            let label_ids = self.resolve_label_ids("update", labels).await?;
            self.vikunja.set_task_labels(task.id, label_ids).await?;
        }
        if let Some(assignees) = &input.assignees {
            let assignee_ids = self
                .resolve_assignee_ids("update", task.project_id, assignees)
                .await?;
            self.vikunja
                .set_task_assignees(task.id, assignee_ids)
                .await?;
        }
        Ok(())
    }

    async fn move_task(&self, input: &IssueSetStateQuery) -> Result<(), IssueTrackerError> {
        let task = self.require_project_task("setState", &input.target).await?;
        let kanban = self.load_kanban(task.project_id).await;
        let wanted = js_trim(&input.state);
        let (open, done) = (open_state().name, done_state().name);

        let patch = match kanban.filter(|kanban| !kanban.buckets.is_empty()) {
            Some(kanban) => {
                if let Some(bucket) = kanban.buckets.iter().find(|entry| entry.title == wanted) {
                    TaskPatch {
                        done: Some(kanban.done_bucket_id == Some(bucket.id)),
                        bucket_id: Some(bucket.id),
                        ..TaskPatch::default()
                    }
                } else if wanted == done {
                    TaskPatch {
                        done: Some(true),
                        bucket_id: kanban.done_bucket_id,
                        ..TaskPatch::default()
                    }
                } else {
                    return Err(failed(
                        "setState",
                        format!("This project has no \"{wanted}\" state."),
                    ));
                }
            }
            None if wanted == open || wanted == done => TaskPatch {
                done: Some(wanted == done),
                ..TaskPatch::default()
            },
            None => {
                return Err(failed(
                    "setState",
                    format!("Vikunja has no \"{wanted}\" state for this project."),
                ));
            }
        };
        self.vikunja
            .update_task(task.id, build_update_payload(&task, &patch))
            .await?;
        Ok(())
    }

    async fn react(&self, input: &IssueReactionQuery) -> Result<(), IssueTrackerError> {
        let task = self
            .require_project_task("setReaction", &input.target)
            .await?;
        let emoji = EMOJI_BY_CONTENT
            .iter()
            .find(|(content, _)| *content == input.content)
            .map(|(_, emoji)| (*emoji).to_string())
            .unwrap_or_default();
        let (kind, id) = match &input.subject_id {
            None => ("tasks", task.id),
            Some(subject_id) => {
                let Some(comment_id) = parse_positive_int(subject_id) else {
                    return Err(failed("setReaction", "Invalid comment ID.".to_string()));
                };
                let comment_id = comment_id as f64;
                let comments = self.vikunja.list_comments(task.id).await?;
                if !comments.iter().any(|comment| comment.id == comment_id) {
                    return Err(failed(
                        "setReaction",
                        "The comment does not belong to the selected task.".to_string(),
                    ));
                }
                ("comments", comment_id)
            }
        };
        if input.reacted {
            self.vikunja.add_reaction(kind, id, emoji).await
        } else {
            self.vikunja.delete_reaction(kind, id, emoji).await
        }
    }

    async fn candidates(
        &self,
        input: &IssueScopeTarget,
    ) -> Result<IssueCandidates, IssueTrackerError> {
        let project_id = self.require_project_id("listCandidates", &input.scope)? as f64;
        let labels = self.vikunja.list_labels().await?;
        let users = self.vikunja.list_project_users(project_id).await?;
        Ok(IssueCandidates {
            truncated: labels.truncated,
            labels: labels
                .labels
                .into_iter()
                .map(|label| IssueLabelCandidate {
                    color: normalize_hex_color(
                        label.hex_color.iter().flatten().next().map(String::as_str),
                    ),
                    name: label.title,
                    description: label.description.flatten(),
                })
                .collect(),
            assignees: users
                .iter()
                .map(|user| IssueAssigneeCandidate {
                    actor: to_actor(user),
                    id: user.id.to_string(),
                })
                .collect(),
        })
    }
}

impl IssueTrackerApi for VikunjaIssueTracker {
    fn kind(&self) -> &IssueTrackerKind {
        &TRACKER_KIND
    }

    fn capabilities(&self) -> &IssueCapabilities {
        &CAPABILITIES
    }

    fn standalone(&self) -> Option<&StandaloneIssueTrackerDescriptor> {
        Some(&DESCRIPTOR)
    }

    fn get_viewer<'a>(
        &'a self,
        _cwd: &'a str,
        _host: &'a str,
    ) -> BoxFuture<'a, Result<String, IssueTrackerError>> {
        Box::pin(VikunjaIssueTracker::get_viewer(self))
    }

    fn list_issues<'a>(
        &'a self,
        input: &'a IssueListQuery,
    ) -> BoxFuture<'a, Result<TrackerIssuePage, IssueTrackerError>> {
        Box::pin(self.list(input))
    }

    fn get_issue<'a>(
        &'a self,
        input: &'a IssueTarget,
    ) -> BoxFuture<'a, Result<TrackerIssueDetail, IssueTrackerError>> {
        Box::pin(self.detail(input))
    }

    fn get_comments<'a>(
        &'a self,
        _input: &'a IssueCommentsQuery,
    ) -> BoxFuture<'a, Result<IssueCommentsPage, IssueTrackerError>> {
        Box::pin(async {
            Ok(IssueCommentsPage {
                comments: Vec::new(),
                next_cursor: None,
            })
        })
    }

    fn create<'a>(
        &'a self,
        input: &'a IssueCreateQuery,
    ) -> Option<BoxFuture<'a, Result<IssueCreateResult, IssueTrackerError>>> {
        Some(Box::pin(self.create_task(input)))
    }

    fn comment<'a>(
        &'a self,
        input: &'a IssueCommentQuery,
    ) -> Option<BoxFuture<'a, Result<(), IssueTrackerError>>> {
        Some(Box::pin(async move {
            let task = self.require_project_task("comment", &input.target).await?;
            self.vikunja
                .create_comment(task.id, input.body.clone())
                .await?;
            Ok(())
        }))
    }

    fn update<'a>(
        &'a self,
        input: &'a IssueUpdateQuery,
    ) -> Option<BoxFuture<'a, Result<(), IssueTrackerError>>> {
        Some(Box::pin(self.update_task(input)))
    }

    fn set_state<'a>(
        &'a self,
        input: &'a IssueSetStateQuery,
    ) -> Option<BoxFuture<'a, Result<(), IssueTrackerError>>> {
        Some(Box::pin(self.move_task(input)))
    }

    fn set_reaction<'a>(
        &'a self,
        input: &'a IssueReactionQuery,
    ) -> Option<BoxFuture<'a, Result<(), IssueTrackerError>>> {
        Some(Box::pin(self.react(input)))
    }

    fn list_candidates<'a>(
        &'a self,
        input: &'a IssueScopeTarget,
    ) -> Option<BoxFuture<'a, Result<IssueCandidates, IssueTrackerError>>> {
        Some(Box::pin(self.candidates(input)))
    }
}

impl StandaloneIssueTrackerApi for VikunjaIssueTracker {
    fn parse_issue_url(&self, url: &str, base_url: Option<&str>) -> Option<ParsedIssueUrl> {
        let parsed = parse_vikunja_issue_url(url, base_url)?;
        Some(ParsedIssueUrl {
            link: IssueLink {
                host: parsed.host,
                scope: parsed.scope,
                scope_alias: None,
                key: parsed.key,
            },
            workspace: parsed.workspace,
        })
    }

    fn resolve_host<'a>(&'a self) -> Option<BoxFuture<'a, Result<String, IssueTrackerError>>> {
        Some(Box::pin(VikunjaIssueTracker::resolve_host(self)))
    }

    fn resolve_base_url<'a>(
        &'a self,
    ) -> Option<BoxFuture<'a, Result<Option<String>, IssueTrackerError>>> {
        Some(Box::pin(VikunjaIssueTracker::resolve_base_url(self)))
    }

    fn probe_credential<'a>(
        &'a self,
        token: &'a str,
        base_url: Option<&'a str>,
    ) -> BoxFuture<'a, Result<IssueTrackerProbeResult, IssueTrackerError>> {
        Box::pin(VikunjaIssueTracker::probe_credential(self, token, base_url))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::sync::{Arc, Mutex};

    use pretty_assertions::assert_eq;
    use serde::de::DeserializeOwned;
    use serde_json::{Value, json};

    use super::super::make;
    use super::*;
    use crate::forge::issue_tracker_vikunja::list_project_users::{
        ListLabelsResult, ListTasksResult,
    };
    use crate::forge::issue_tracker_vikunja::server_vikunja_api::{
        VikunjaApi, VikunjaBucket, VikunjaCredentials, VikunjaProject, VikunjaProjectView,
        VikunjaTask, VikunjaTaskComment, VikunjaUser, VikunjaViewer,
    };

    const BASE_URL: &str = "https://vikunja.example.com";

    fn from<T: DeserializeOwned>(value: Value) -> T {
        serde_json::from_value(value).unwrap()
    }

    fn alice() -> Value {
        json!({ "id": 1, "username": "alice", "name": "Alice Doe", "email": "alice@example.com" })
    }

    fn bob() -> Value {
        json!({ "id": 2, "username": "bob", "name": "Bob Smith", "email": "bob@example.com" })
    }

    fn sample_task() -> Value {
        json!({
            "id": 42,
            "project_id": 7,
            "identifier": "ENG-42",
            "title": "Ship Vikunja integration",
            "description": "Support self-hosted Vikunja instances.",
            "done": false,
            "done_at": "0001-01-01T00:00:00Z",
            "created": "2026-10-01T10:00:00Z",
            "updated": "2026-10-02T12:00:00Z",
            "created_by": alice(),
            "assignees": [bob()],
            "labels": [{ "id": 10, "title": "backend", "hex_color": "2563eb" }],
            "bucket_id": 101,
            "comment_count": 1,
            "reactions": { "👍": [alice(), bob()] },
        })
    }

    #[derive(Default)]
    struct Writes {
        labels: Vec<Vec<f64>>,
        assignees: Vec<Vec<f64>>,
        updates: Vec<Value>,
    }

    struct Fake(Arc<Mutex<Writes>>);

    type Answer<'a, T> = BoxFuture<'a, Result<T, IssueTrackerError>>;

    fn answer<'a, T: Send + 'a>(value: T) -> Answer<'a, T> {
        Box::pin(async move { Ok(value) })
    }

    impl VikunjaApi for Fake {
        fn resolve_base_url(&self) -> Answer<'_, Option<String>> {
            answer(Some(BASE_URL.to_string()))
        }
        fn viewer(&self, _: Option<VikunjaCredentials>) -> Answer<'_, VikunjaViewer> {
            answer(VikunjaViewer {
                user: from(alice()),
                base_url: BASE_URL.to_string(),
            })
        }
        fn list_projects(&self, _: Option<VikunjaCredentials>) -> Answer<'_, Vec<VikunjaProject>> {
            answer(Vec::new())
        }
        fn get_project(&self, _: f64) -> Answer<'_, Option<VikunjaProject>> {
            answer(None)
        }
        fn list_project_views(&self, _: f64) -> Answer<'_, Vec<VikunjaProjectView>> {
            answer(from(json!([
                { "id": 11, "view_kind": "list", "project_id": 7 },
                { "id": 12, "view_kind": "kanban", "project_id": 7, "done_bucket_id": 102 },
            ])))
        }
        fn list_buckets(&self, _: f64, _: f64) -> Answer<'_, Vec<VikunjaBucket>> {
            answer(from(json!([
                { "id": 101, "title": "In Progress", "position": 1 },
                { "id": 102, "title": "Done", "position": 2 },
            ])))
        }
        fn list_project_users(&self, _: f64) -> Answer<'_, Vec<VikunjaUser>> {
            answer(from(json!([alice(), bob()])))
        }
        fn list_labels(&self) -> Answer<'_, ListLabelsResult> {
            answer(ListLabelsResult {
                labels: from(json!([
                    { "id": 10, "title": "backend", "hex_color": "2563eb", "description": "Server work" },
                    { "id": 11, "title": "urgent", "hex_color": "#dc2626", "description": null },
                ])),
                truncated: false,
            })
        }
        fn list_tasks(&self, _: ListTasksInput) -> Answer<'_, ListTasksResult> {
            answer(ListTasksResult {
                tasks: vec![from(sample_task())],
                total_pages: 2,
            })
        }
        fn get_task(&self, _: f64) -> Answer<'_, Option<VikunjaTask>> {
            answer(Some(from(sample_task())))
        }
        fn create_task(&self, _: f64, input: CreateTaskInput) -> Answer<'_, VikunjaTask> {
            let mut task = sample_task();
            task["id"] = json!(99);
            task["identifier"] = json!("");
            task["title"] = json!(input.title);
            task["description"] = json!(input.description);
            answer(from(task))
        }
        fn update_task(&self, _: f64, task: Value) -> Answer<'_, VikunjaTask> {
            self.0.lock().unwrap().updates.push(task);
            answer(from(sample_task()))
        }
        fn list_comments(&self, _: f64) -> Answer<'_, Vec<VikunjaTaskComment>> {
            answer(from(json!([{
                "id": 501,
                "comment": "Looks great!",
                "author": bob(),
                "created": "2026-10-02T11:00:00Z",
                "reactions": { "🚀": [alice()] },
            }])))
        }
        fn create_comment(&self, _: f64, _: String) -> Answer<'_, VikunjaTaskComment> {
            Box::pin(async { Err(failed("createComment", "unexpected call".to_string())) })
        }
        fn set_task_labels(&self, _: f64, label_ids: Vec<f64>) -> Answer<'_, ()> {
            self.0.lock().unwrap().labels.push(label_ids);
            answer(())
        }
        fn set_task_assignees(&self, _: f64, user_ids: Vec<f64>) -> Answer<'_, ()> {
            self.0.lock().unwrap().assignees.push(user_ids);
            answer(())
        }
        fn add_reaction(&self, _: &'static str, _: f64, _: String) -> Answer<'_, ()> {
            answer(())
        }
        fn delete_reaction(&self, _: &'static str, _: f64, _: String) -> Answer<'_, ()> {
            answer(())
        }
    }

    fn tracker() -> (VikunjaIssueTracker, Arc<Mutex<Writes>>) {
        let writes: Arc<Mutex<Writes>> = Arc::default();
        (make(Arc::new(Fake(writes.clone()))), writes)
    }

    fn target() -> IssueTarget {
        IssueTarget {
            cwd: "/repo".to_string(),
            host: "vikunja.example.com".to_string(),
            scope: "7".to_string(),
            key: "42".to_string(),
        }
    }

    fn scope() -> IssueScopeTarget {
        IssueScopeTarget {
            cwd: "/repo".to_string(),
            host: "vikunja.example.com".to_string(),
            scope: "7".to_string(),
        }
    }

    #[tokio::test]
    async fn lists_tasks_with_kanban_states_a_next_cursor_and_filters() {
        let (tracker, _) = tracker();
        let query: IssueListQuery = from(json!({
            "cwd": "/repo",
            "host": "vikunja.example.com",
            "scope": "7",
            "involvement": "all",
            "state": "open",
            "limit": 20,
            "sort": "updated",
            "labels": ["BACKEND"],
            "assignee": "bob",
        }));
        let page = tracker.list_issues(&query).await.unwrap();
        assert_eq!(page.next_cursor.as_deref(), Some("2"));
        assert_eq!(page.items.len(), 1);
        let item = serde_json::to_value(&page.items[0]).unwrap();
        assert_eq!(item["key"], "42");
        assert_eq!(item["displayKey"], "ENG-42");
        assert_eq!(item["title"], "Ship Vikunja integration");
        assert_eq!(item["url"], "https://vikunja.example.com/tasks/42");
        assert_eq!(
            item["state"],
            json!({ "category": "open", "name": "In Progress" })
        );
        assert_eq!(item["closedAt"], Value::Null);
        assert_eq!(item["labels"][0]["name"], "backend");
        assert_eq!(item["labels"][0]["color"], "#2563eb");
    }

    #[tokio::test]
    async fn reads_task_detail_with_states_comments_and_reactions() {
        let (tracker, _) = tracker();
        let detail = serde_json::to_value(tracker.get_issue(&target()).await.unwrap()).unwrap();
        assert_eq!(
            detail["states"],
            json!([
                { "category": "open", "name": "In Progress" },
                { "category": "closed", "name": "Done", "closeReason": "completed" },
            ])
        );
        assert_eq!(
            detail["reactions"],
            json!([{ "content": "thumbs-up", "count": 2, "actors": ["bob"], "viewerHasReacted": true }])
        );
        assert_eq!(detail["comments"].as_array().unwrap().len(), 1);
        assert_eq!(detail["comments"][0]["body"], "Looks great!");
        assert_eq!(
            detail["comments"][0]["reactions"],
            json!([{ "content": "rocket", "count": 1, "actors": [], "viewerHasReacted": true }])
        );
    }

    #[tokio::test]
    async fn creates_a_task_and_attaches_resolved_labels_and_assignees() {
        let (tracker, writes) = tracker();
        let query = IssueCreateQuery {
            target: scope(),
            title: "New ticket".to_string(),
            body: "Details".to_string(),
            labels: vec!["backend".to_string(), "urgent".to_string()],
            assignees: vec!["bob".to_string()],
        };
        let created = tracker.create(&query).unwrap().await.unwrap();
        assert_eq!(
            created,
            IssueCreateResult {
                key: "99".to_string(),
                display_key: "#99".to_string(),
                url: "https://vikunja.example.com/tasks/99".to_string(),
            }
        );
        let writes = writes.lock().unwrap();
        assert_eq!(writes.labels, [vec![10.0, 11.0]]);
        assert_eq!(writes.assignees, [vec![2.0]]);
    }

    #[tokio::test]
    async fn moves_a_task_to_the_done_bucket_and_marks_it_done() {
        let (tracker, writes) = tracker();
        let query = IssueSetStateQuery {
            target: target(),
            state: "Done".to_string(),
        };
        tracker.set_state(&query).unwrap().await.unwrap();
        let writes = writes.lock().unwrap();
        assert_eq!(writes.updates.len(), 1);
        assert_eq!(writes.updates[0]["id"], 42);
        assert_eq!(writes.updates[0]["done"], true);
        assert_eq!(writes.updates[0]["bucket_id"], 102);
    }
}
