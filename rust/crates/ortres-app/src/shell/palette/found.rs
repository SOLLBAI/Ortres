//! What the palette finds beside threads and projects: the teams and agents of every project,
//! and the themes (`workspaceSearch.ts`, `CommandPaletteThemeItems.tsx`).

use std::cmp::Reverse;
use std::collections::HashMap;

use gpui_kit::App;
use serde_json::Value;

use super::items::Face;
use super::strings;
use crate::screens::agents::workspace::document::{
    Status, flag, is_deleted, is_visible_agent, list, millis, shown_status, team_status, text,
};
use crate::screens::settings::themes::Library;

/// A team or an agent of a project.
#[derive(Clone, Debug, PartialEq)]
pub struct Conversation {
    pub project: String,
    pub id: String,
    pub is_team: bool,
    pub name: String,
    pub description: String,
    /// What else it is found by.
    pub terms: Vec<String>,
    pub face: Option<Face>,
    pinned: bool,
    used_at: i64,
}

/// `workspaceLastUsedAt`: the latest message, request or task of a chat.
fn last_used(doc: &Value, id: &str) -> i64 {
    let messages = list(&doc["messages"], id).iter().map(|it| text(it, "at"));
    let requests = list(doc, "groupRequests").iter();
    let requests = requests
        .filter(|it| text(it, "agentId") == id || text(it, "groupId") == id)
        .map(|it| text(it, "createdAt"));
    let tasks = list(doc, "tasks").iter();
    let tasks = tasks.filter(|it| text(it, "agentId") == id).map(|it| {
        let finished = text(it, "finishedAt");
        if finished.is_empty() {
            text(it, "startedAt")
        } else {
            finished
        }
    });
    let times = messages.chain(requests).chain(tasks).filter_map(millis);
    times.max().unwrap_or_default()
}

fn team(doc: &Value, project: &str, group: &Value) -> Conversation {
    let id = text(group, "id");
    let members: Vec<&Value> = list(doc, "agents")
        .iter()
        .filter(|agent| text(agent, "groupId") == id)
        .collect();
    let count = if members.len() == 1 {
        strings::ONE_MEMBER
    } else {
        strings::MEMBERS
    };
    let mut description = count
        .replace("{count}", &members.len().to_string())
        .replace("{status}", team_status(doc, id).label());
    let failed = members
        .iter()
        .filter(|agent| shown_status(doc, agent) == Status::Failed)
        .count();
    if failed > 0 {
        let failed = strings::FAILED_COUNT.replace("{count}", &failed.to_string());
        description = format!("{description} · {failed}");
    }
    Conversation {
        project: project.to_owned(),
        id: id.to_owned(),
        is_team: true,
        name: text(group, "name").to_owned(),
        description,
        terms: vec![text(group, "description").to_owned()],
        face: None,
        pinned: flag(group, "favorite"),
        used_at: last_used(doc, id),
    }
}

fn agent(doc: &Value, project: &str, agent: &Value) -> Conversation {
    let id = text(agent, "id");
    let role = text(agent, "role");
    let provider = text(agent, "providerLabel");
    let group = list(doc, "groups")
        .iter()
        .find(|group| !text(group, "id").is_empty() && text(group, "id") == text(agent, "groupId"));
    let description = match group {
        Some(group) if [text(group, "deputyId"), text(group, "leaderId")].contains(&id) => {
            strings::MANAGER_OF.replace("{team}", text(group, "name"))
        }
        other => {
            let place = other.map_or(provider, |group| text(group, "name"));
            let parts = [role, place].into_iter().filter(|part| !part.is_empty());
            parts.collect::<Vec<_>>().join(" · ")
        }
    };
    let avatar = text(agent, "avatar").trim();
    Conversation {
        project: project.to_owned(),
        id: id.to_owned(),
        is_team: false,
        name: text(agent, "name").to_owned(),
        description,
        terms: vec![
            role.to_owned(),
            text(agent, "description").to_owned(),
            format!("{provider} {}", text(agent, "model")),
            group.map_or("", |group| text(group, "name")).to_owned(),
        ],
        face: Some(Face::Agent {
            color: text(agent, "color").to_owned(),
            avatar: (!avatar.is_empty()).then(|| avatar.to_owned()),
        }),
        pinned: flag(agent, "favorite"),
        used_at: last_used(doc, id),
    }
}

/// The teams and agents of the documents of projects, the last used first.
pub fn conversations(documents: &[(String, Value)]) -> Vec<Conversation> {
    let mut found = Vec::new();
    for (project, doc) in documents {
        let groups = list(doc, "groups").iter();
        let groups = groups.filter(|group| !is_deleted(group));
        found.extend(groups.map(|group| team(doc, project, group)));
        let agents = list(doc, "agents").iter();
        let agents = agents.filter(|agent| is_visible_agent(doc, agent));
        found.extend(agents.map(|held| agent(doc, project, held)));
    }
    found.sort_by_cached_key(|it| (Reverse(it.used_at), !it.pinned, it.name.to_lowercase()));
    found
}

#[derive(Clone, Debug, PartialEq)]
pub struct Offer {
    /// `None` is the standard look.
    pub id: Option<String>,
    pub label: String,
    /// What a theme with one palette is for.
    pub only: Option<&'static str>,
    pub current: bool,
}

/// The themes and the looks a person can choose, with the ones in use.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Themes {
    pub offered: Vec<Offer>,
    pub looks: [&'static str; 4],
    pub look: usize,
}

impl Themes {
    pub fn read(cx: &App) -> Self {
        Self::of(&Library::read(cx))
    }

    pub fn of(library: &Library) -> Self {
        let current = library.active().map(|theme| theme.id.as_str());
        let mut offered: Vec<Offer> = vec![Offer {
            id: None,
            label: strings::ORTRES.to_owned(),
            only: None,
            current: current.is_none(),
        }];
        let mut seen: HashMap<&str, ()> = HashMap::new();
        for theme in library.all() {
            if seen.insert(&theme.id, ()).is_some() {
                continue;
            }
            offered.push(Offer {
                id: Some(theme.id.clone()),
                label: theme.label.clone(),
                only: theme.single().map(|appearance| match appearance {
                    crate::theme::Appearance::Light => strings::FOR_LIGHT,
                    crate::theme::Appearance::Dark => strings::FOR_DARK,
                }),
                current: current == Some(theme.id.as_str()),
            });
        }
        Self {
            offered,
            looks: Library::LOOKS,
            look: library.look(),
        }
    }
}
