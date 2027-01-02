//! Lines 461-1042: the operations of the tracker, over the reads in the parent module.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use futures::{StreamExt, TryStreamExt};
use ortres_shared::js_text::js_trim;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::{
    AzureDevOpsIssueTracker, CAPABILITIES, CREATE_TYPES, Cursor, Invocation, KIND, LIST_FIELDS,
    LINKED_PULL_REQUEST_LIMIT, Member, PAGE_SIZE, ProjectScope, Tags, Team, VIEWER_PERMISSIONS,
    Wiql, decode_as, involvement_clause, invoke_args, parse_cursor, parse_number, quoted, refused,
    scoped, state_clause, strings, target, unreadable,
};
use crate::forge::source_control_azure_devops::server_azure_dev_ops_cli::normalize_default_branch::text_option;
use crate::forge::source_control_azure_devops::server_azure_dev_ops_issue_json::{
    AzureDevOpsWorkItem, ClosedStates, closed_state_names, decode_work_item_json,
    decode_work_items_json, work_item_states,
};
use crate::forge::source_control_azure_devops::server_azure_dev_ops_issue_json_to_reactions::{
    IssueComment as AzureComment, IssueEvent as AzureEvent, azure_dev_ops_reaction_type,
    pull_request_number_of,
};
use crate::forge::source_control_azure_devops::server_azure_dev_ops_pull_request_json::decode_pull_request_list_json::decode_pull_request_json;
use crate::server_issue_tracker::{
    BoxFuture, IssueAssigneeCandidate, IssueCandidates, IssueCapabilities, IssueComment,
    IssueCommentQuery, IssueCommentsPage, IssueCommentsQuery, IssueCreateQuery, IssueCreateResult,
    IssueEvent, IssueLabelCandidate, IssueLinkedPullRequest, IssueListQuery, IssueListSort,
    IssueReactionQuery, IssueScopeTarget, IssueSetStateQuery, IssueTarget, IssueTrackerApi,
    IssueTrackerError, IssueTrackerErrorReason, IssueTrackerKind, IssueUpdateQuery,
    TrackerIssueDetail, TrackerIssuePage, TrackerIssueSummary,
};

static TRACKER_KIND: LazyLock<IssueTrackerKind> =
    LazyLock::new(|| IssueTrackerKind(KIND.to_owned()));

type Outcome<A> = Result<A, IssueTrackerError>;

/// The parsers answer in loose JSON; this is the step into the neutral shapes.
fn shape<A: DeserializeOwned>(operation: &str, value: Value) -> Outcome<A> {
    serde_json::from_value(value).map_err(|error| unreadable(operation, error.to_string()))
}

fn summary_of(operation: &str, item: &AzureDevOpsWorkItem) -> Outcome<TrackerIssueSummary> {
    shape(
        operation,
        json!({
            "key": item.key,
            "displayKey": item.display_key,
            "title": item.title,
            "url": item.url,
            "author": item.author,
            "state": item.state,
            "createdAt": item.created_at,
            "updatedAt": item.updated_at,
            "closedAt": item.closed_at,
            "assignees": item.assignees,
            "labels": item.labels,
            "commentCount": u32::try_from(item.comment_count).unwrap_or(u32::MAX),
        }),
    )
}

fn comments_of(operation: &str, comments: Vec<AzureComment>) -> Outcome<Vec<IssueComment>> {
    let comment_of = |comment: AzureComment| {
        let reactions: Vec<Value> = comment
            .reactions
            .into_iter()
            .map(|reaction| {
                json!({
                    "content": reaction.content,
                    "count": u32::try_from(reaction.count).unwrap_or(u32::MAX),
                    "actors": reaction.actors,
                    "viewerHasReacted": reaction.viewer_has_reacted,
                })
            })
            .collect();
        shape(
            operation,
            json!({
                "id": comment.id,
                "author": comment.author,
                "body": comment.body,
                "createdAt": comment.created_at,
                "url": comment.url,
                "reactions": reactions,
            }),
        )
    };
    comments.into_iter().map(comment_of).collect()
}

fn event_of(event: AzureEvent) -> Outcome<IssueEvent> {
    shape(
        "getIssue",
        json!({
            "id": event.id,
            "kind": event.kind,
            "actor": event.actor,
            "createdAt": event.created_at,
            "detail": event.detail,
        }),
    )
}

/// `Effect.forEach` with a concurrency: answers in order, the first failure ends the rest.
async fn all<A, F: Future<Output = Outcome<A>>>(
    reads: Vec<F>,
    concurrency: usize,
) -> Outcome<Vec<A>> {
    // Gathered first: a closure inside the stream hides that the whole is `Send`.
    let numbered: Vec<_> = reads
        .into_iter()
        .enumerate()
        .map(|(index, read)| async move { read.await.map(|value| (index, value)) })
        .collect();
    let mut answers: Vec<(usize, A)> = futures::stream::iter(numbered)
        .buffer_unordered(concurrency)
        .try_collect()
        .await?;
    answers.sort_by_key(|(index, _)| *index);
    Ok(answers.into_iter().map(|(_, value)| value).collect())
}

/// Azure keeps tags as one `; `-joined field and takes exactly one assignee.
fn field_args(
    operation: &str,
    labels: Option<&[String]>,
    assignees: Option<&[String]>,
) -> Outcome<Vec<String>> {
    if assignees.is_some_and(|assignees| assignees.len() > 1) {
        return Err(refused(
            operation,
            "An Azure DevOps work item has one assignee at most.",
            None,
        ));
    }
    let mut fields = Vec::new();
    if let Some(labels) = labels {
        fields.push(("System.Tags", labels.join("; ")));
    }
    if let Some(assignees) = assignees {
        let assignee = assignees.first().cloned().unwrap_or_default();
        fields.push(("System.AssignedTo", assignee));
    }
    // `az` reads `field=@path` as that local file, and a field value has no stdin to go through.
    if fields.iter().any(|(_, value)| value.starts_with('@')) {
        return Err(refused(
            operation,
            "Azure DevOps takes no label or assignee that starts with `@`.",
            None,
        ));
    }
    Ok(fields
        .into_iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect())
}

/// One title or body write: the argument, what stdin holds for it, and whether it is a field.
struct Text {
    arg: String,
    stdin: Option<String>,
    field: bool,
}

fn text_of(option: &str, value: &str, field: bool) -> Text {
    let (arg, stdin) = text_option(option, value);
    Text { arg, stdin, field }
}

impl AzureDevOpsIssueTracker {
    async fn linked_pull_request(
        &self,
        cwd: &str,
        organization: &str,
        number: u64,
    ) -> Outcome<Option<IssueLinkedPullRequest>> {
        let mut args = strings(&["repos", "pr", "show", "--detect", "false", "--organization"]);
        args.push(organization.to_owned());
        args.extend(["--id".to_owned(), number.to_string()]);
        let read = self
            .read(cwd, "getIssue", args, None, decode_pull_request_json)
            .await;
        let pull_request = match read {
            Ok(pull_request) => pull_request,
            // A link to a pull request this account cannot see is left out, not a failed detail.
            Err(error) if error.reason == IssueTrackerErrorReason::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let Some(pull_request) = pull_request else {
            return Ok(None);
        };
        let Some(location) = &pull_request.location else {
            return Ok(None);
        };
        let linked = json!({
            "repository": format!("{}/{}", location.project, location.repository),
            "number": pull_request.number,
            "title": pull_request.title,
            "url": pull_request.url,
            "state": pull_request.state,
            "isDraft": pull_request.is_draft,
            // Azure links a pull request to a work item but never says whether completing it
            // resolves the item; that lives in a completion option nothing reports.
            "closesIssue": false,
        });
        shape("getIssue", linked).map(Some)
    }

    async fn linked_pull_requests(
        &self,
        cwd: &str,
        organization: &str,
        item: &AzureDevOpsWorkItem,
    ) -> Outcome<Vec<IssueLinkedPullRequest>> {
        let mut seen = HashSet::new();
        let reads: Vec<_> = item
            .relations
            .iter()
            .filter_map(pull_request_number_of)
            .filter(|number| seen.insert(*number))
            .take(LINKED_PULL_REQUEST_LIMIT)
            .map(|number| self.linked_pull_request(cwd, organization, number))
            .collect();
        Ok(all(reads, 2).await?.into_iter().flatten().collect())
    }

    /// `update`: `az boards work-item update` of one item.
    async fn write(
        &self,
        cwd: &str,
        operation: &str,
        organization: &str,
        number: i64,
        args: Vec<String>,
        stdin: Option<String>,
    ) -> Outcome<()> {
        let mut command = strings(&["boards", "work-item", "update", "--detect", "false"]);
        command.extend(["--organization".to_owned(), organization.to_owned()]);
        command.extend(["--id".to_owned(), number.to_string()]);
        command.extend(args);
        self.run(cwd, operation, command, stdin).await.map(drop)
    }

    async fn list(&self, input: &IssueListQuery) -> Outcome<TrackerIssuePage> {
        const OPERATION: &str = "listIssues";
        let cursor = match &input.cursor {
            None => None,
            Some(cursor) => Some(parse_cursor(cursor).ok_or_else(|| {
                refused(
                    OPERATION,
                    "The cursor was not one Azure DevOps handed out.",
                    None,
                )
            })?),
        };
        let limit = usize::try_from(input.limit)
            .unwrap_or(PAGE_SIZE)
            .clamp(1, PAGE_SIZE);
        let words = input.query.as_deref().map_or("", js_trim);
        let created = input.sort == IssueListSort::Created;
        let date_field = if created {
            "[System.CreatedDate]"
        } else {
            "[System.ChangedDate]"
        };
        let at = &input.target;
        let cwd = at.cwd.as_str();
        let scope = scoped(OPERATION, &at.host, &at.scope)?;
        let refresh = cursor.is_none() && input.refresh == Some(true);
        let closed = self.list_closed_states(cwd, &scope, refresh).await?;

        let mut query = format!(
            "SELECT [System.Id] FROM WorkItems WHERE [System.TeamProject] = {}",
            quoted(&scope.project)
        );
        query += &state_clause(input.state, &closed);
        query += involvement_clause(input.involvement.involvement());
        if !words.is_empty() {
            query += &format!(" AND [System.Title] CONTAINS {}", quoted(words));
        }
        for label in input.labels.iter().flatten() {
            query += &format!(" AND [System.Tags] CONTAINS {}", quoted(label));
        }
        if let Some(assignee) = &input.assignee {
            query += &format!(" AND [System.AssignedTo] = {}", quoted(assignee));
        }
        if let Some(Cursor { date, id }) = &cursor {
            let date = quoted(date);
            query += &format!(
                " AND ({date_field} < {date} OR ({date_field} = {date} AND [System.Id] < {id}))"
            );
        }
        query += &format!(" ORDER BY {date_field} DESC, [System.Id] DESC");

        let args = invoke_args(
            &scope,
            Invocation {
                resource: "wiql",
                method: Some("POST"),
                // One more than the page, which is how a next page reveals itself.
                query: vec![
                    "timePrecision=true".to_owned(),
                    format!("$top={}", limit + 1),
                ],
                ..Invocation::default()
            },
        );
        let raw = self
            .invoke_with_body(cwd, OPERATION, args, &json!({ "query": query }))
            .await?;
        let ids: Vec<i64> = decode_as::<Wiql>(&raw)
            .map_err(|cause| unreadable(OPERATION, cause))?
            .work_items
            .unwrap_or_default()
            .into_iter()
            .map(|row| row.id)
            .collect();
        if ids.is_empty() {
            return Ok(TrackerIssuePage {
                items: Vec::new(),
                next_cursor: None,
            });
        }
        // az resolves `wit/workitems` to the create route (`workitems/${type}`) and fails before
        // sending; `workitemsbatch` has a single route.
        let args = invoke_args(
            &scope,
            Invocation {
                resource: "workitemsbatch",
                method: Some("POST"),
                ..Invocation::default()
            },
        );
        let body = json!({
            "ids": ids.iter().take(limit).collect::<Vec<_>>(),
            "fields": LIST_FIELDS,
        });
        let raw = self.invoke_with_body(cwd, OPERATION, args, &body).await?;
        let mut hydrated =
            decode_work_items_json(&raw, &closed).map_err(|cause| unreadable(OPERATION, cause))?;
        // The cursor is the last row WIQL sorted, so its order is restored.
        let position: HashMap<String, usize> = ids
            .iter()
            .enumerate()
            .map(|(index, id)| (id.to_string(), index))
            .collect();
        hydrated.sort_by_key(|item| position.get(&item.key).copied().unwrap_or(0));
        let next_cursor = hydrated.last().filter(|_| ids.len() > limit).map(|last| {
            let date = if created {
                &last.created_at
            } else {
                &last.updated_at
            };
            format!("{date}|{}", last.key)
        });
        let items = hydrated
            .iter()
            .map(|item| summary_of(OPERATION, item))
            .collect::<Outcome<_>>()?;
        Ok(TrackerIssuePage { items, next_cursor })
    }

    async fn detail(&self, input: &IssueTarget) -> Outcome<TrackerIssueDetail> {
        const OPERATION: &str = "getIssue";
        let cwd = input.cwd.as_str();
        let (scope, number) = target(OPERATION, &input.host, &input.scope, &input.key)?;
        let types = self.work_item_types(cwd, OPERATION, &scope).await?;
        let closed = closed_state_names(&types);
        let item = self
            .work_item(cwd, OPERATION, &scope, number, &closed)
            .await?;
        let states = work_item_states(&types, &item);
        let ((comments, comments_cursor), events, linked_pull_requests) = futures::try_join!(
            self.comments(cwd, OPERATION, &scope, number, None),
            self.updates(cwd, &scope, number, &closed),
            self.linked_pull_requests(cwd, &scope.organization, &item),
        )?;
        // Its type's own entry, so the category is the one that type gives the name.
        let state = states
            .iter()
            .find(|state| state.get("name") == item.state.get("name"))
            .unwrap_or(&item.state)
            .clone();
        let mut summary = summary_of(OPERATION, &item)?;
        summary.state = shape(OPERATION, state)?;
        Ok(TrackerIssueDetail {
            summary,
            body: item.body.clone(),
            // Nothing cheap names the viewer here; the service already read it per host.
            viewer: None,
            viewer_permissions: VIEWER_PERMISSIONS,
            states: shape(OPERATION, Value::Array(states))?,
            reactions: None,
            comments: comments_of(OPERATION, comments)?,
            comments_cursor,
            events: events.into_iter().map(event_of).collect::<Outcome<_>>()?,
            linked_pull_requests,
        })
    }

    async fn comments_page(&self, input: &IssueCommentsQuery) -> Outcome<IssueCommentsPage> {
        const OPERATION: &str = "getComments";
        let at = &input.target;
        let (scope, number) = target(OPERATION, &at.host, &at.scope, &at.key)?;
        // `az` would read a `continuationToken=@path` as that local file.
        if input.cursor.starts_with('@') {
            return Err(refused(
                OPERATION,
                "The cursor was not one Azure DevOps handed out.",
                None,
            ));
        }
        let (comments, next_cursor) = self
            .comments(&at.cwd, OPERATION, &scope, number, Some(&input.cursor))
            .await?;
        Ok(IssueCommentsPage {
            comments: comments_of(OPERATION, comments)?,
            next_cursor,
        })
    }

    /// `create`.
    async fn file(&self, input: &IssueCreateQuery) -> Outcome<IssueCreateResult> {
        const OPERATION: &str = "create";
        let cwd = input.target.cwd.as_str();
        let title = text_of("--title", &input.title, false);
        let body = (!input.body.is_empty()).then(|| text_of("--description", &input.body, false));
        // az has one stdin, so a second value read from it goes in a call of its own.
        let body_follows =
            title.stdin.is_some() && body.as_ref().is_some_and(|body| body.stdin.is_some());
        let scope = scoped(OPERATION, &input.target.host, &input.target.scope)?;
        let types = self.work_item_types(cwd, OPERATION, &scope).await?;
        let names: Vec<&str> = types
            .iter()
            .filter(|entry| entry.get("isDisabled").and_then(Value::as_bool) != Some(true))
            .filter_map(|entry| entry.get("name").and_then(Value::as_str))
            .collect();
        let kind = CREATE_TYPES
            .iter()
            .copied()
            .find(|name| names.contains(name))
            .or_else(|| names.first().copied())
            .ok_or_else(|| {
                refused(
                    OPERATION,
                    "The project offers no work item type to file.",
                    None,
                )
            })?;
        let fields = field_args(
            OPERATION,
            (!input.labels.is_empty()).then_some(input.labels.as_slice()),
            (!input.assignees.is_empty()).then_some(input.assignees.as_slice()),
        )?;
        let closed = closed_state_names(&types);
        let mut args = strings(&["boards", "work-item", "create", "--detect", "false"]);
        args.extend(["--organization".to_owned(), scope.organization.clone()]);
        args.extend(["--project".to_owned(), scope.project.clone()]);
        args.extend(["--type".to_owned(), kind.to_owned(), title.arg]);
        args.extend(
            body.as_ref()
                .filter(|_| !body_follows)
                .map(|body| body.arg.clone()),
        );
        if !fields.is_empty() {
            args.push("--fields".to_owned());
            args.extend(fields);
        }
        let stdin = title
            .stdin
            .or_else(|| body.as_ref().and_then(|body| body.stdin.clone()));
        let item = self
            .read(cwd, OPERATION, args, stdin, |raw| {
                decode_work_item_json(raw, &closed)
            })
            .await?
            .ok_or_else(|| unreadable(OPERATION, "incomplete-response".to_owned()))?;
        if let Some(body) = body.filter(|_| body_follows) {
            let number = item
                .key
                .parse()
                .map_err(|_| unreadable(OPERATION, "incomplete-response".to_owned()))?;
            let organization = &scope.organization;
            self.write(
                cwd,
                OPERATION,
                organization,
                number,
                vec![body.arg],
                body.stdin,
            )
            .await?;
        }
        Ok(IssueCreateResult {
            key: item.key,
            display_key: item.display_key,
            url: item.url,
        })
    }

    async fn post_comment(&self, input: &IssueCommentQuery) -> Outcome<()> {
        const OPERATION: &str = "comment";
        let at = &input.target;
        let (scope, number) = target(OPERATION, &at.host, &at.scope, &at.key)?;
        let args = invoke_args(
            &scope,
            Invocation {
                resource: "comments",
                route: vec![format!("workItemId={number}")],
                method: Some("POST"),
                api_version: Some("7.1-preview"),
                query: strings(&["format=markdown", "api-version=7.1-preview.4"]),
            },
        );
        self.invoke_with_body(&at.cwd, OPERATION, args, &json!({ "text": input.body }))
            .await
            .map(drop)
    }

    /// The item as the scope's own; `az` names a work item by id alone.
    async fn owned_item(
        &self,
        cwd: &str,
        operation: &str,
        scope: &ProjectScope,
        number: i64,
    ) -> Outcome<AzureDevOpsWorkItem> {
        self.work_item(cwd, operation, scope, number, &ClosedStates::default())
            .await
    }

    /// `update`.
    async fn rewrite(&self, input: &IssueUpdateQuery) -> Outcome<()> {
        const OPERATION: &str = "update";
        let at = &input.target;
        let cwd = at.cwd.as_str();
        let (scope, number) = target(OPERATION, &at.host, &at.scope, &at.key)?;
        let fields = field_args(
            OPERATION,
            input.labels.as_deref(),
            input.assignees.as_deref(),
        )?;
        // The read proves the item is the scope's own; it also names the field the item keeps
        // its text in.
        let item = self.owned_item(cwd, OPERATION, &scope, number).await?;
        let body_field = item.body_field;
        let mut texts = Vec::new();
        if let Some(title) = &input.title {
            texts.push(text_of("--title", title, false));
        }
        if let Some(body) = &input.body {
            texts.push(if body_field == "System.Description" {
                text_of("--description", body, false)
            } else {
                text_of(body_field, body, true)
            });
        }
        // az has one stdin, so each value read from it needs its own call.
        let split = texts.iter().filter(|text| text.stdin.is_some()).count() > 1;
        let batches: Vec<Vec<Text>> = if split {
            texts.into_iter().map(|text| vec![text]).collect()
        } else {
            vec![texts]
        };
        for (index, batch) in batches.into_iter().enumerate() {
            // az keeps only the last `--fields`, so every field of a call goes in one.
            let mut pairs = if index == 0 {
                fields.clone()
            } else {
                Vec::new()
            };
            let mut args = Vec::new();
            let mut stdin = None;
            for text in batch {
                stdin = stdin.or(text.stdin);
                if text.field {
                    pairs.push(text.arg);
                } else {
                    args.push(text.arg);
                }
            }
            if !pairs.is_empty() {
                args.push("--fields".to_owned());
                args.extend(pairs);
            }
            self.write(cwd, OPERATION, &scope.organization, number, args, stdin)
                .await?;
        }
        Ok(())
    }

    /// `setState`.
    async fn move_to(&self, input: &IssueSetStateQuery) -> Outcome<()> {
        const OPERATION: &str = "setState";
        let at = &input.target;
        let cwd = at.cwd.as_str();
        let (scope, number) = target(OPERATION, &at.host, &at.scope, &at.key)?;
        let item = self.owned_item(cwd, OPERATION, &scope, number).await?;
        let types = self.work_item_types(cwd, OPERATION, &scope).await?;
        let known = work_item_states(&types, &item)
            .iter()
            .any(|state| state.get("name").and_then(Value::as_str) == Some(input.state.as_str()));
        if !known {
            return Err(refused(
                OPERATION,
                &format!("This work item has no \"{}\" state.", input.state),
                None,
            ));
        }
        let args = vec!["--state".to_owned(), input.state.clone()];
        self.write(cwd, OPERATION, &scope.organization, number, args, None)
            .await
    }

    /// `setReaction`.
    async fn react(&self, input: &IssueReactionQuery) -> Outcome<()> {
        const OPERATION: &str = "setReaction";
        let at = &input.target;
        let (scope, number) = target(OPERATION, &at.host, &at.scope, &at.key)?;
        let kind = serde_json::to_value(input.content)
            .ok()
            .and_then(|content| content.as_str().and_then(azure_dev_ops_reaction_type));
        let refuse = |detail: &str| Err(refused(OPERATION, detail, None));
        let Some(subject) = &input.subject_id else {
            return refuse("Azure DevOps reactions go on comments only.");
        };
        if parse_number(subject).is_none() {
            return refuse("The comment id names no Azure DevOps comment.");
        }
        let Some(kind) = kind else {
            return refuse("Azure DevOps has no such reaction.");
        };
        let args = invoke_args(
            &scope,
            Invocation {
                resource: "commentsReactions",
                route: vec![
                    format!("workItemId={number}"),
                    format!("commentId={subject}"),
                    format!("reactionType={kind}"),
                ],
                method: Some(if input.reacted { "PUT" } else { "DELETE" }),
                api_version: Some("7.1-preview"),
                query: strings(&["api-version=7.1-preview.1"]),
            },
        );
        self.run(&at.cwd, OPERATION, args, None).await.map(drop)
    }

    async fn team_members(
        &self,
        cwd: &str,
        scope: &ProjectScope,
        team: String,
    ) -> Outcome<Vec<Member>> {
        let mut args = strings(&["devops", "team", "list-member", "--detect", "false"]);
        args.extend(["--organization".to_owned(), scope.organization.clone()]);
        args.extend(["--project".to_owned(), scope.project.clone()]);
        args.extend(["--team".to_owned(), team]);
        args.extend(["--top".to_owned(), PAGE_SIZE.to_string()]);
        self.read(cwd, "listCandidates", args, None, decode_as)
            .await
    }

    /// Nothing in `az boards` lists who a work item may go to; the project's teams are the
    /// nearest thing, read a handful at a time.
    async fn assignable(
        &self,
        cwd: &str,
        scope: &ProjectScope,
    ) -> Outcome<Vec<IssueAssigneeCandidate>> {
        const OPERATION: &str = "listCandidates";
        let mut args = strings(&["devops", "team", "list", "--detect", "false"]);
        args.extend(["--organization".to_owned(), scope.organization.clone()]);
        args.extend(["--project".to_owned(), scope.project.clone()]);
        args.extend(strings(&["--top", "10"]));
        let teams: Vec<Team> = self.read(cwd, OPERATION, args, None, decode_as).await?;
        let reads: Vec<_> = teams
            .into_iter()
            .map(|team| self.team_members(cwd, scope, team.id))
            .collect();
        let mut seen = HashSet::new();
        let mut candidates = Vec::new();
        for member in all(reads, 3).await?.into_iter().flatten() {
            let identity = member.identity;
            let login = js_trim(&identity.unique_name);
            if identity.is_container.unwrap_or(false)
                || login.is_empty()
                || !seen.insert(login.to_lowercase())
            {
                continue;
            }
            let filled = |value: Option<&str>| {
                value
                    .map(js_trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned)
            };
            candidates.push(shape(
                OPERATION,
                json!({
                    "id": login,
                    "login": login,
                    "name": filled(identity.display_name.as_deref()),
                    "avatarUrl": filled(identity.image_url.as_deref()),
                }),
            )?);
        }
        Ok(candidates)
    }

    async fn candidates(&self, input: &IssueScopeTarget) -> Outcome<IssueCandidates> {
        const OPERATION: &str = "listCandidates";
        let cwd = input.cwd.as_str();
        let scope = scoped(OPERATION, &input.host, &input.scope)?;
        let args = invoke_args(
            &scope,
            Invocation {
                resource: "tags",
                ..Invocation::default()
            },
        );
        let labels = async {
            let tags: Tags = self.read(cwd, OPERATION, args, None, decode_as).await?;
            Ok(tags
                .value
                .into_iter()
                .map(|tag| IssueLabelCandidate {
                    name: tag.name,
                    color: None,
                    description: None,
                })
                .collect::<Vec<_>>())
        };
        let (labels, assignees) = futures::try_join!(labels, self.assignable(cwd, &scope))?;
        // Teams are a sample of who can be assigned, so somebody missing is not ineligible.
        Ok(IssueCandidates {
            labels,
            assignees,
            truncated: true,
        })
    }
}

impl IssueTrackerApi for AzureDevOpsIssueTracker {
    fn kind(&self) -> &IssueTrackerKind {
        &TRACKER_KIND
    }

    fn capabilities(&self) -> &IssueCapabilities {
        &CAPABILITIES
    }

    // Listing filters with WIQL's `@Me`, so nothing compares against a name. Looking one up
    // needs a profile host that a PAT saved for one organization cannot reach.
    fn get_viewer<'a>(&'a self, _cwd: &'a str, _host: &'a str) -> BoxFuture<'a, Outcome<String>> {
        Box::pin(async { Ok("@Me".to_owned()) })
    }

    fn list_issues<'a>(
        &'a self,
        input: &'a IssueListQuery,
    ) -> BoxFuture<'a, Outcome<TrackerIssuePage>> {
        Box::pin(self.list(input))
    }

    fn get_issue<'a>(
        &'a self,
        input: &'a IssueTarget,
    ) -> BoxFuture<'a, Outcome<TrackerIssueDetail>> {
        Box::pin(self.detail(input))
    }

    fn get_comments<'a>(
        &'a self,
        input: &'a IssueCommentsQuery,
    ) -> BoxFuture<'a, Outcome<IssueCommentsPage>> {
        Box::pin(self.comments_page(input))
    }

    fn create<'a>(
        &'a self,
        input: &'a IssueCreateQuery,
    ) -> Option<BoxFuture<'a, Outcome<IssueCreateResult>>> {
        Some(Box::pin(self.file(input)))
    }

    fn comment<'a>(&'a self, input: &'a IssueCommentQuery) -> Option<BoxFuture<'a, Outcome<()>>> {
        Some(Box::pin(self.post_comment(input)))
    }

    fn update<'a>(&'a self, input: &'a IssueUpdateQuery) -> Option<BoxFuture<'a, Outcome<()>>> {
        Some(Box::pin(self.rewrite(input)))
    }

    fn set_state<'a>(
        &'a self,
        input: &'a IssueSetStateQuery,
    ) -> Option<BoxFuture<'a, Outcome<()>>> {
        Some(Box::pin(self.move_to(input)))
    }

    fn set_reaction<'a>(
        &'a self,
        input: &'a IssueReactionQuery,
    ) -> Option<BoxFuture<'a, Outcome<()>>> {
        Some(Box::pin(self.react(input)))
    }

    fn list_candidates<'a>(
        &'a self,
        input: &'a IssueScopeTarget,
    ) -> Option<BoxFuture<'a, Outcome<IssueCandidates>>> {
        Some(Box::pin(self.candidates(input)))
    }
}
