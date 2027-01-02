//! The rows of My Agents, from one or more team workspaces (`AgentsWorkspacePage.tsx`,
//! `otherProjectRows.ts`, `teamSessions`).

use ortres_shared::team_runtime::text::task_headline;
use serde_json::Value;

use super::strings as s;
use super::workspace::cards::{board_tasks, team_tasks};
use super::workspace::document::{
    self as document, MemberBadge, Status, flag, list, member_badge, members, messages,
    shown_status, some_text, team_status, text,
};
use super::workspace::providers::{self, Provider, harness_label, model_label};
use super::workspace::{Activity, Workspace, thread_activity};

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    /// `team:<id>` or `agent:<id>`, behind the project's id for another project.
    pub key: String,
    pub is_team: bool,
    pub id: String,
    pub name: String,
    pub subtitle: String,
    pub color: String,
    pub avatar: Option<String>,
    pub status: Status,
    pub favorite: bool,
    /// The user leads this team, so its settings can change.
    pub editable: bool,
    pub last_message: Option<(String, String)>,
    pub sessions: Vec<Session>,
    pub profile_id: Option<String>,
    /// Another project: opening the row switches to it.
    pub project_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Session {
    pub agent_id: String,
    pub thread_id: Option<String>,
    pub name: String,
    pub color: String,
    pub avatar: Option<String>,
    pub role: String,
    pub runtime: String,
    pub model: String,
    /// The provider's driver, for its mark.
    pub driver: String,
    pub badge: Option<MemberBadge>,
    pub status: Status,
    pub task: Option<String>,
    pub started_at: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionState {
    Running,
    NeedsYou,
    Failed,
    Paused,
    Idle,
    None,
}

impl Session {
    /// `sessionActivity`: its thread says it when there is one, else the workspace.
    pub fn state(&self, thread: Option<&Value>) -> SessionState {
        if let (Some(_), Some(thread)) = (&self.thread_id, thread) {
            return match thread_activity(thread) {
                Activity::NeedsYou => SessionState::NeedsYou,
                Activity::Running => SessionState::Running,
                Activity::Failed => SessionState::Failed,
                Activity::Idle => SessionState::Idle,
            };
        }
        match self.status {
            Status::Running | Status::Planning => SessionState::Running,
            Status::Waiting | Status::Blocked => SessionState::NeedsYou,
            Status::Failed => SessionState::Failed,
            Status::Paused => SessionState::Paused,
            _ if self.thread_id.is_none() => SessionState::None,
            _ => SessionState::Idle,
        }
    }

    /// `shortModelLabel`: a routed model id such as "router/vendor/model" reads as its
    /// last part.
    pub fn short_model(&self) -> &str {
        let model = self.model.trim();
        model.rsplit('/').next().unwrap_or(model)
    }

    /// The line under the member's name.
    pub fn detail(&self, state: SessionState, team: &str, thread: Option<&Value>) -> String {
        match state {
            SessionState::NeedsYou => s::WAITING_FOR_YOU.to_owned(),
            SessionState::Failed => s::STUCK.to_owned(),
            SessionState::Paused => s::PAUSED.to_owned(),
            SessionState::Running => self.task.clone().unwrap_or_else(|| s::WORKING.to_owned()),
            _ if self.thread_id.is_none() => s::NO_SESSION_YET.to_owned(),
            _ => {
                let given = format!("{team} · {}", self.name);
                let title = thread.map(|thread| text(thread, "title").trim());
                let about = match title.filter(|title| !title.is_empty() && *title != given) {
                    Some(title) => title,
                    None if !self.model.trim().is_empty() => self.short_model(),
                    None => &self.runtime,
                };
                // The state in words comes before what the member is or runs on.
                let word = if self.status == Status::Completed {
                    s::STATUS_DONE
                } else {
                    s::IDLE
                };
                if about.is_empty() {
                    word.to_owned()
                } else {
                    format!("{word} · {about}")
                }
            }
        }
    }
}

pub fn sessions(
    doc: &Value,
    agents: &[&Value],
    group: Option<&Value>,
    providers: &[Provider],
) -> Vec<Session> {
    agents
        .iter()
        .map(|agent| {
            let id = text(agent, "id");
            let model = model_label(
                providers,
                text(agent, "providerInstanceId"),
                text(agent, "model"),
            );
            let short = model.rsplit('/').next().unwrap_or_default();
            let runtime: Vec<&str> = [harness_label(agent), short]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect();
            Session {
                agent_id: id.to_owned(),
                thread_id: some_text(agent, "threadId").map(str::to_owned),
                name: text(agent, "name").to_owned(),
                color: text(agent, "color").to_owned(),
                avatar: some_text(agent, "avatar").map(str::to_owned),
                role: text(agent, "role").to_owned(),
                runtime: runtime.join(" · "),
                driver: providers::find(providers, text(agent, "providerInstanceId"))
                    .map(|provider| provider.driver.clone())
                    .unwrap_or_default(),
                badge: group.and_then(|group| member_badge(group, id)),
                status: shown_status(doc, agent),
                // What woke a member can be a report of hundreds of lines.
                task: document::task_title(doc, agent)
                    .map(task_headline)
                    .filter(|task| !task.is_empty()),
                started_at: document::current_task(doc, id)
                    .and_then(|task| some_text(task, "startedAt"))
                    .map(str::to_owned),
                model,
            }
        })
        .collect()
}

pub fn team_subtitle(doc: &Value, group_id: &str) -> String {
    let members = s::count(members(doc, group_id).len(), "member");
    match board_tasks(&team_tasks(doc, group_id)).len() {
        0 => members,
        tasks => format!("{members} · {}", s::count(tasks, "task")),
    }
}

pub fn agent_subtitle(agent: &Value) -> String {
    [text(agent, "role"), text(agent, "providerLabel")]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" • ")
}

fn last_message(doc: &Value, id: &str) -> Option<(String, String)> {
    messages(doc, id).last().map(|message| {
        (
            text(message, "at").to_owned(),
            text(message, "role").to_owned(),
        )
    })
}

fn team_row(doc: &Value, group: &Value, providers: &[Provider]) -> Row {
    let id = text(group, "id");
    Row {
        key: format!("team:{id}"),
        is_team: true,
        id: id.to_owned(),
        name: text(group, "name").to_owned(),
        subtitle: team_subtitle(doc, id),
        color: text(group, "color").to_owned(),
        avatar: some_text(group, "avatar").map(str::to_owned),
        status: team_status(doc, id),
        favorite: flag(group, "favorite"),
        editable: flag(group, "ownerIsUser"),
        last_message: last_message(doc, id),
        sessions: sessions(doc, &members(doc, id), Some(group), providers),
        profile_id: None,
        project_id: None,
    }
}

fn agent_row(doc: &Value, agent: &Value, providers: &[Provider]) -> Row {
    let id = text(agent, "id");
    Row {
        key: format!("agent:{id}"),
        is_team: false,
        id: id.to_owned(),
        name: text(agent, "name").to_owned(),
        subtitle: agent_subtitle(agent),
        color: text(agent, "color").to_owned(),
        avatar: some_text(agent, "avatar").map(str::to_owned),
        status: Status::parse(text(agent, "status")),
        favorite: flag(agent, "favorite"),
        editable: false,
        last_message: last_message(doc, id),
        sessions: sessions(doc, &[agent], None, providers),
        profile_id: some_text(agent, "profileId").map(str::to_owned),
        project_id: None,
    }
}

/// The teams of one workspace, then its agents that are in no team.
fn rows_of(doc: &Value, providers: &[Provider]) -> Vec<Row> {
    let teams = list(doc, "groups")
        .iter()
        .filter(|group| !document::is_deleted(group))
        .map(|group| team_row(doc, group, providers));
    let agents = list(doc, "agents")
        .iter()
        .filter(|agent| some_text(agent, "groupId").is_none())
        .map(|agent| agent_row(doc, agent, providers));
    teams.chain(agents).collect()
}

/// Every project's rows in the projects' own order, so opening one moves nothing. The pinned
/// ones come first, and the number says how many they are.
pub fn all_rows(workspace: &Workspace) -> (Vec<Row>, usize) {
    let current = workspace.project().map(|project| project.id.as_str());
    let several = workspace.projects().len() > 1;
    let mut rows = Vec::new();
    for project in workspace.projects() {
        let is_current = Some(project.id.as_str()) == current;
        let doc = if is_current {
            Some(workspace.doc())
        } else {
            workspace.other(&project.id)
        };
        let Some(doc) = doc else { continue };
        for mut row in rows_of(doc, workspace.providers()) {
            if several {
                row.subtitle = if row.subtitle.is_empty() {
                    project.title.clone()
                } else {
                    format!("{} · {}", row.subtitle, project.title)
                };
            }
            if !is_current {
                row.key = format!("{}|{}", project.id, row.key);
                row.project_id = Some(project.id.clone());
            }
            rows.push(row);
        }
    }
    rows.sort_by_key(|row| !row.favorite);
    let pinned = rows.iter().filter(|row| row.favorite).count();
    (rows, pinned)
}

/// The deleted teams and agents that can still come back or wait for their end, newest first.
pub fn deleted_rows(doc: &Value) -> Vec<(Row, &Value)> {
    let mut rows: Vec<(Row, &Value)> = list(doc, "groups")
        .iter()
        .filter(|group| document::is_deleted(group))
        .map(|group| (team_row(doc, group, &[]), group))
        .collect();
    let agents = list(doc, "deletedAgents").iter();
    rows.extend(agents.map(|entry| (agent_row(doc, &entry["agent"], &[]), entry)));
    rows.sort_by(|(_, left), (_, right)| text(right, "deletedAt").cmp(text(left, "deletedAt")));
    rows
}

/// The sessions started with an agent's profile, the last used first.
pub fn agent_sessions<'a>(workspace: &'a Workspace, row: &Row) -> Vec<&'a Value> {
    let Some(profile) = row
        .profile_id
        .as_deref()
        .filter(|_| row.project_id.is_none())
    else {
        return Vec::new();
    };
    let last_active = |thread: &Value| {
        some_text(thread, "latestUserMessageAt")
            .map_or_else(|| text(thread, "updatedAt").to_owned(), str::to_owned)
    };
    let mut threads: Vec<&Value> = workspace
        .threads()
        .filter(|thread| document::is_profile_session(thread, profile))
        .collect();
    threads.sort_by_key(|thread| std::cmp::Reverse(last_active(thread)));
    threads
}

/// `formatElapsed`
pub fn elapsed(started_at: &str, now: i64) -> String {
    let seconds = document::millis(started_at).map_or(0, |at| ((now - at) / 1000).max(0));
    let minutes = seconds / 60;
    match (seconds, minutes) {
        (0..60, _) => format!("{seconds}s"),
        (_, 0..60) => format!("{minutes}m"),
        _ => format!("{}h {}m", minutes / 60, minutes % 60),
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn a_member_at_rest_says_so_before_its_model() {
        let mut session = Session {
            agent_id: "leo".into(),
            thread_id: Some("thread-leo".into()),
            name: "Leo".into(),
            color: String::new(),
            avatar: None,
            role: "Backend developer".into(),
            runtime: "Codex · gpt-5".into(),
            model: "router/openai/gpt-5".into(),
            driver: String::new(),
            badge: None,
            status: Status::Idle,
            task: None,
            started_at: None,
        };
        let line = |session: &Session| session.detail(SessionState::Idle, "Shop", None);
        assert_eq!(line(&session), "Idle · gpt-5");
        session.status = Status::Completed;
        assert_eq!(line(&session), "Done · gpt-5");
    }

    #[test]
    fn a_long_report_is_one_short_line_on_its_member() {
        let report = format!("[Everyone has replied]\n{}", "- done card\n".repeat(238));
        let doc = serde_json::json!({});
        let task = |said: &str| {
            let agent = serde_json::json!({ "id": "leo", "name": "Leo", "currentTask": said });
            sessions(&doc, &[&agent], None, &[])[0].task.clone()
        };
        assert_eq!(task(&report).as_deref(), Some("[Everyone has replied]"));
        let long = task(&"word ".repeat(60)).unwrap();
        assert!(long.chars().count() <= 100 && long.ends_with('…'));
    }
}
