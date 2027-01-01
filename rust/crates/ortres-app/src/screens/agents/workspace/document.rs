//! The team workspace document as the web app reads it (`workspaceData.ts`, `workspaceChat.ts`,
//! `heldRuns.ts`, `teamDeletion.ts`). It stays JSON, so a field this app does not know survives
//! an edit here.

use std::collections::HashSet;

use serde_json::{Map, Value, json};

/// How long a deleted team can come back.
pub const TEAM_DELETION_UNDO_MS: i64 = 60 * 60 * 1000;
const TEAM_SESSION_THREAD_TAG: &str = "agents-team-session";
pub const NO_ACTIVE_TASK: &str = "No active task";

pub fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// A text that is there and not empty.
pub fn some_text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    Some(text(value, key)).filter(|text| !text.is_empty())
}

pub fn flag(value: &Value, key: &str) -> bool {
    value.get(key) == Some(&Value::Bool(true))
}

/// Whether a message of the manager still waits for the user's answer.
pub fn is_asking(message: &Value) -> bool {
    let ask = &message["ask"];
    ask.is_object() && some_text(ask, "answer").is_none() && !flag(ask, "dismissed")
}

pub fn number(value: &Value, key: &str) -> f64 {
    value.get(key).and_then(Value::as_f64).unwrap_or_default()
}

pub fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

/// The list under `key`, made when it is missing.
pub fn list_mut<'a>(value: &'a mut Value, key: &str) -> Option<&'a mut Vec<Value>> {
    let entry = value.as_object_mut()?.entry(key).or_insert(Value::Null);
    if !entry.is_array() {
        *entry = json!([]);
    }
    entry.as_array_mut()
}

pub fn texts(value: &Value, key: &str) -> Vec<String> {
    list(value, key)
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

pub fn by_id<'a>(items: &'a [Value], id: &str) -> Option<&'a Value> {
    items.iter().find(|item| text(item, "id") == id)
}

pub fn agent<'a>(doc: &'a Value, id: &str) -> Option<&'a Value> {
    by_id(list(doc, "agents"), id)
}

pub fn group<'a>(doc: &'a Value, id: &str) -> Option<&'a Value> {
    by_id(list(doc, "groups"), id)
}

pub fn members<'a>(doc: &'a Value, group_id: &str) -> Vec<&'a Value> {
    list(doc, "agents")
        .iter()
        .filter(|agent| some_text(agent, "groupId") == Some(group_id))
        .collect()
}

/// Whether a plan or workflow that one of these agents proposed waits for the user's answer.
pub fn waits_for_approval<'a>(doc: &Value, mut agents: impl Iterator<Item = &'a str>) -> bool {
    let proposals = list(doc, "proposals");
    agents.any(|id| {
        proposals
            .iter()
            .any(|proposal| text(proposal, "createdBy") == id)
    })
}

pub fn messages<'a>(doc: &'a Value, conversation: &str) -> &'a [Value] {
    doc.get("messages")
        .map(|messages| list(messages, conversation))
        .unwrap_or_default()
}

pub fn is_deleted(group: &Value) -> bool {
    some_text(group, "deletedAt").is_some()
}

pub fn millis(iso: &str) -> Option<i64> {
    ortres_shared::date_parse::date_parse(iso)
}

pub fn deletion_remaining_ms(group: &Value, now: i64) -> i64 {
    some_text(group, "deletedAt")
        .and_then(millis)
        .map_or(0, |at| (at + TEAM_DELETION_UNDO_MS - now).max(0))
}

/// `formatDeletionCountdown`
pub fn deletion_countdown(remaining_ms: i64) -> String {
    let seconds = (remaining_ms.max(0) + 999) / 1000;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// `parseWorkspaceState`: `None` for JSON that is no team workspace.
pub fn parse(raw: &str, project_id: &str) -> Option<Value> {
    let mut doc: Value = serde_json::from_str(raw).ok()?;
    if !doc.get("agents")?.is_array() || !doc.get("edges")?.is_array() {
        return None;
    }
    for key in ["groups", "tasks", "events"] {
        list_mut(&mut doc, key)?;
    }
    if !flag(&doc, "stopAllPausesCleared") {
        clear_stop_all_pauses(&mut doc);
    }
    let messages = match doc.get("messages").and_then(Value::as_object) {
        Some(messages) => messages
            .iter()
            .filter(|(_, list)| list.is_array())
            .map(|(id, list)| (id.clone(), list.clone()))
            .collect(),
        None => Map::new(),
    };
    let fields = doc.as_object_mut()?;
    fields.insert("version".into(), json!(1));
    fields.insert("projectId".into(), json!(project_id));
    fields.insert("stopAllPausesCleared".into(), json!(true));
    fields.insert("messages".into(), Value::Object(messages));
    if !fields.get("viewport").is_some_and(Value::is_object) {
        fields.insert("viewport".into(), json!({ "x": 0, "y": 0, "zoom": 1 }));
    }
    super::cards::number_cards(&mut doc);
    Some(doc)
}

/// `emptyWorkspace`
pub fn empty(project_id: &str) -> Value {
    json!({
        "version": 1,
        "projectId": project_id,
        "stopAllPausesCleared": true,
        "agents": [],
        "edges": [],
        "groups": [],
        "tasks": [],
        "messages": {},
        "events": [],
        "viewport": { "x": 0, "y": 0, "zoom": 1 },
        "updatedAt": super::iso(0),
    })
}

/// An older Stop all left every member paused, and nothing cleared those pauses.
fn clear_stop_all_pauses(doc: &mut Value) {
    let cleared: HashSet<String> = list(doc, "groups")
        .iter()
        .filter(|group| {
            let manager = some_text(group, "deputyId");
            let mut others = members(doc, text(group, "id"))
                .into_iter()
                .filter(|agent| some_text(agent, "id") != manager)
                .peekable();
            others.peek().is_some() && others.all(|agent| flag(agent, "pausedByUser"))
        })
        .map(|group| text(group, "id").to_owned())
        .collect();
    for agent in list_mut(doc, "agents").into_iter().flatten() {
        if cleared.contains(text(agent, "groupId")) && flag(agent, "pausedByUser") {
            agent["pausedByUser"] = json!(false);
        }
    }
}

/// `visibleWorkspaceState`: a deleted team hides its members, which stay stored for Undo.
pub fn is_visible_agent(doc: &Value, agent: &Value) -> bool {
    some_text(agent, "groupId").is_none_or(|id| !group(doc, id).is_some_and(is_deleted))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Idle,
    Planning,
    Running,
    Waiting,
    Blocked,
    Attention,
    Completed,
    Failed,
    Paused,
}

impl Status {
    pub fn parse(status: &str) -> Self {
        match status {
            "planning" => Self::Planning,
            "running" => Self::Running,
            "waiting" => Self::Waiting,
            "blocked" => Self::Blocked,
            "attention" => Self::Attention,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "paused" => Self::Paused,
            _ => Self::Idle,
        }
    }

    pub fn is_working(self) -> bool {
        matches!(self, Self::Running | Self::Planning)
    }
}

/// `waitsForContinueOnly`: the run was stopped, though the status stays "running".
pub fn waits_for_continue_only(doc: &Value, agent_id: &str) -> bool {
    let mut running = list(doc, "groupRequests")
        .iter()
        .filter(|request| {
            text(request, "agentId") == agent_id && text(request, "status") == "running"
        })
        .peekable();
    running.peek().is_some() && running.all(|request| request.get("interrupted").is_some())
}

/// `shownAgentStatus`
pub fn shown_status(doc: &Value, agent: &Value) -> Status {
    let id = text(agent, "id");
    let status = Status::parse(text(agent, "status"));
    if status.is_working() && waits_for_continue_only(doc, id) {
        return Status::Paused;
    }
    if status == Status::Failed {
        let mut failed = list(doc, "groupRequests")
            .iter()
            .filter(|request| text(request, "agentId") == id && text(request, "status") == "failed")
            .peekable();
        if failed.peek().is_some() && failed.all(|request| request.get("lastFailure").is_none()) {
            return Status::Idle;
        }
    }
    status
}

/// `teamStatus`
pub fn team_status(doc: &Value, group_id: &str) -> Status {
    let members = members(doc, group_id);
    if members.is_empty() {
        return Status::Idle;
    }
    let statuses: Vec<Status> = members
        .iter()
        .map(|member| shown_status(doc, member))
        .collect();
    let any = |status: Status| statuses.contains(&status);
    if statuses.iter().any(|status| status.is_working()) {
        return Status::Running;
    }
    for (found, shown) in [
        (Status::Blocked, Status::Blocked),
        (Status::Failed, Status::Attention),
        (Status::Waiting, Status::Waiting),
        (Status::Paused, Status::Paused),
    ] {
        if any(found) {
            return shown;
        }
    }
    let on_team = |task: &&Value| {
        members
            .iter()
            .any(|member| text(member, "id") == text(task, "agentId"))
            || task
                .get("queue")
                .is_some_and(|queue| text(queue, "groupId") == group_id)
    };
    let tasks: Vec<&str> = list(doc, "tasks")
        .iter()
        .filter(on_team)
        .map(|task| text(task, "status"))
        .collect();
    if tasks.contains(&"running") {
        return Status::Running;
    }
    if tasks.contains(&"queued")
        || members
            .iter()
            .any(|member| !list(member, "pendingReplies").is_empty())
    {
        return Status::Waiting;
    }
    if statuses.iter().all(|status| *status == Status::Completed) {
        return Status::Completed;
    }
    Status::Idle
}

/// `teamLeader`
pub fn leader<'a>(group: &Value, members: &[&'a Value]) -> Option<&'a Value> {
    some_text(group, "leaderId")
        .and_then(|id| members.iter().find(|member| text(member, "id") == id))
        .or_else(|| {
            members
                .iter()
                .find(|member| some_text(member, "parentId").is_none())
        })
        .or_else(|| members.first())
        .copied()
}

/// `teamManagerId`
pub fn manager_id(group: &Value) -> Option<&str> {
    some_text(group, "deputyId").or_else(|| some_text(group, "leaderId"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemberBadge {
    Manager,
    Leader,
}

pub fn member_badge(group: &Value, agent_id: &str) -> Option<MemberBadge> {
    if flag(group, "ownerIsUser") {
        (some_text(group, "deputyId") == Some(agent_id)).then_some(MemberBadge::Manager)
    } else {
        (some_text(group, "leaderId") == Some(agent_id)).then_some(MemberBadge::Leader)
    }
}

/// The newest running or waiting task of a member, as its session row names it.
pub fn current_task<'a>(doc: &'a Value, agent_id: &str) -> Option<&'a Value> {
    list(doc, "tasks")
        .iter()
        .filter(|task| {
            text(task, "agentId") == agent_id
                && matches!(text(task, "status"), "running" | "queued")
        })
        .reduce(|newest, task| {
            if text(task, "startedAt") > text(newest, "startedAt") {
                task
            } else {
                newest
            }
        })
}

pub fn task_title<'a>(doc: &'a Value, agent: &'a Value) -> Option<&'a str> {
    match current_task(doc, text(agent, "id")) {
        Some(task) => Some(text(task, "title")),
        None => some_text(agent, "currentTask").filter(|task| *task != NO_ACTIVE_TASK),
    }
}

pub fn has_active_task(doc: &Value, agent_id: &str) -> bool {
    list(doc, "tasks").iter().any(|task| {
        text(task, "agentId") == agent_id
            && (text(task, "status") == "running"
                || text(task, "status") == "queued" && task.get("queue").is_none())
    })
}

/// `canChangeAgentModel`
pub fn can_change_model(doc: &Value, agent: &Value) -> bool {
    let id = text(agent, "id");
    if waits_for_continue_only(doc, id) {
        return !has_active_task(doc, id);
    }
    match Status::parse(text(agent, "status")) {
        Status::Failed => true,
        Status::Planning | Status::Running | Status::Waiting | Status::Blocked | Status::Paused => {
            false
        }
        _ => !has_active_task(doc, id),
    }
}

/// `agentSessionThreads`: the threads started with a profile, newest first. Its own chat and team
/// sessions carry the team tag and stay out, and so do subagents.
pub fn is_profile_session(thread: &Value, profile_id: &str) -> bool {
    some_text(thread, "agentProfileId") == Some(profile_id)
        && some_text(thread, "archivedAt").is_none()
        && some_text(thread, "deletedAt").is_none()
        && !is_team_session(thread)
        && thread
            .get("lineage")
            .is_none_or(|lineage| text(lineage, "relationshipToParent") != "subagent")
}

pub fn is_team_session(thread: &Value) -> bool {
    list(thread, "tags")
        .iter()
        .any(|tag| tag.as_str() == Some(TEAM_SESSION_THREAD_TAG))
}

/// `agentOwnedThreadIds`: the sessions an agent worked in, and the other chats of its profile.
pub fn owned_thread_ids<'a>(
    agent: &Value,
    threads: impl Iterator<Item = &'a Value>,
) -> (Vec<String>, Vec<String>) {
    let mut own: Vec<String> = Vec::new();
    let past = list(agent, "pastSessions").iter();
    let ids = some_text(agent, "threadId")
        .into_iter()
        .chain(past.map(|session| text(session, "threadId")));
    for id in ids {
        if !own.iter().any(|held| held == id) {
            own.push(id.to_owned());
        }
    }
    let of_profile = some_text(agent, "profileId").map_or_else(Vec::new, |profile| {
        threads
            .filter(|thread| {
                some_text(thread, "agentProfileId") == Some(profile)
                    && some_text(thread, "deletedAt").is_none()
                    && !is_team_session(thread)
            })
            .map(|thread| text(thread, "id").to_owned())
            .filter(|id| !own.contains(id))
            .collect()
    });
    (own, of_profile)
}

/// `normalizedName`
pub fn normalized_name(name: &str) -> String {
    name.trim().to_lowercase()
}

/// `formatModelSlugName`
pub fn model_slug_name(slug: &str) -> String {
    let (prefix, name) = slug
        .rfind('/')
        .map_or(("", slug), |at| slug.split_at(at + 1));
    let lower = name.to_ascii_lowercase();
    let starts_with_digit = |rest: Option<&str>| {
        rest.is_some_and(|rest| rest.starts_with(|first: char| first.is_ascii_digit()))
    };
    let capital = |part: &str| {
        let mut letters = part.chars();
        letters
            .next()
            .map(|first| first.to_uppercase().chain(letters).collect::<String>())
            .unwrap_or_default()
    };
    if starts_with_digit(lower.strip_prefix("gpt-")) {
        let rest: Vec<String> = name[3..].split('-').map(capital).collect();
        return format!("{prefix}GPT{}", rest.join("-"));
    }
    let families = [
        "claude-opus-",
        "claude-sonnet-",
        "claude-haiku-",
        "claude-fable-",
        "gemini-",
        "grok-",
        "composer-",
    ];
    if !families
        .iter()
        .any(|family| starts_with_digit(lower.strip_prefix(family)))
    {
        return slug.to_owned();
    }
    let mut parts: Vec<String> = name.split('-').map(capital).collect();
    // `claude-opus-4-8` is version 4.8, and `claude-opus-4-20250101` is not.
    if lower.starts_with("claude-") && parts.len() > 3 {
        let digits = parts[3].split('[').next().unwrap_or_default();
        if (1..=2).contains(&digits.len()) && digits.bytes().all(|byte| byte.is_ascii_digit()) {
            let minor = parts.remove(3);
            parts[2] = format!("{}.{minor}", parts[2]);
        }
    }
    format!("{prefix}{}", parts.join(" "))
}
