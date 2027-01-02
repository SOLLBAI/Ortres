//! The rules of the team form (`teamDraft.ts`, `managerPackage.ts`).

use ortres_shared::team_runtime::mentions::USER;
use ortres_shared::team_workflow::{WorkflowExtractLink as WorkflowLink, layout_workflow_nodes};
use serde_json::{Value, json};

use super::document::{
    TEAM_DELETION_UNDO_MS, agent, millis, normalized_name, number, some_text, text,
};
use super::form::{ROLE_COLORS, create_agent, first_model, merge};
use super::providers::Provider;
use super::{iso_now, new_id};
use crate::screens::agents::fields::strings::{NAME_RESERVED, NAME_TAKEN};

const TEAM_NAME_MAX: usize = 80;
const MEMBER_ROLE: &str = "Member";
const MANAGER_ROLE: &str = "Manager";
/// `WORKFLOW_MAX_ROWS_PER_COLUMN`
const MAX_ROWS: usize = 4;
const COLUMN: f64 = 300.;
const ROW: f64 = 170.;

/// `MANAGER_DEFAULTS`
pub fn manager_defaults() -> Value {
    json!({
        "decidePolicy": "balanced",
        "replyDelaySeconds": 0,
        "managerWakeDelaySeconds": 0,
        "handoffLimit": 6,
        "takeOverStopped": true,
        "managerInvolvement": "balanced",
        "memberWorktrees": false,
        "newSessionPerTask": false,
        "retryStopped": 1,
        "backupModels": [],
        "requireApproval": false,
        "defaultExecutionMode": null,
    })
}

/// `managerSettings`: what a team is set to, with the defaults for what it leaves out.
pub fn manager_settings(group: &Value) -> Value {
    let mut settings = manager_defaults();
    let known = settings.as_object().cloned().unwrap_or_default();
    for (key, default) in known {
        let Some(value) = group.get(&key) else {
            continue;
        };
        let valid = match key.as_str() {
            "replyDelaySeconds" | "managerWakeDelaySeconds" => {
                value.as_f64().is_some_and(|seconds| seconds >= 0.)
            }
            "handoffLimit" => value.as_u64().is_some_and(|limit| limit >= 1),
            "retryStopped" => value.as_u64().is_some(),
            "managerInvolvement" => {
                matches!(value.as_str(), Some("low" | "balanced" | "high"))
            }
            "defaultExecutionMode" => value.is_string(),
            _ => std::mem::discriminant(value) == std::mem::discriminant(&default),
        };
        if valid {
            settings[&key] = value.clone();
        }
    }
    settings
}

/// The settings that differ from `initial`, so a save does not undo what changed elsewhere.
pub fn changed_settings(draft: &Value, initial: &Value) -> Value {
    let changed = draft
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, value)| initial.get(key.as_str()) != Some(value))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    Value::Object(changed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameProblem {
    Missing,
    Duplicate,
    /// A deleted team that can still be undone has it.
    Deleted,
}

/// Cuts a typed name at the length the web app allows.
pub fn team_name(typed: &str) -> String {
    typed.chars().take(TEAM_NAME_MAX).collect()
}

/// `teamNameProblem`
pub fn team_name_problem(
    name: &str,
    teams: &[Value],
    except: Option<&str>,
    now: i64,
) -> Option<NameProblem> {
    let key = normalized_name(name);
    if key.is_empty() {
        return Some(NameProblem::Missing);
    }
    let same = || {
        teams.iter().filter(|team| {
            Some(text(team, "id")) != except && normalized_name(text(team, "name")) == key
        })
    };
    if same().any(|team| some_text(team, "deletedAt").is_none()) {
        return Some(NameProblem::Duplicate);
    }
    let undoable = |team: &Value| {
        some_text(team, "deletedAt")
            .and_then(millis)
            .is_some_and(|at| at + TEAM_DELETION_UNDO_MS > now)
    };
    same().any(undoable).then_some(NameProblem::Deleted)
}

/// The names of the agents an agent of `team` shares a list with: its team, or the agents on
/// their own.
///
/// Those of deleted agents that can still come back count too.
pub fn agent_names(doc: &Value, team: Option<&str>, except: Option<&str>) -> Vec<String> {
    let mut names = live_agent_names(doc, team, except);
    names.extend(deleted_agent_names(doc, team));
    names
}

fn deleted_agent_names(doc: &Value, team: Option<&str>) -> Vec<String> {
    super::document::list(doc, "deletedAgents")
        .iter()
        .map(|entry| &entry["agent"])
        .filter(|agent| some_text(agent, "groupId") == team)
        .map(|agent| text(agent, "name").to_owned())
        .collect()
}

/// Whether only a deleted agent that can still come back has this name.
pub fn is_name_deleted(doc: &Value, team: Option<&str>, name: &str) -> bool {
    !is_taken(name, &live_agent_names(doc, team, None))
        && is_taken(name, &deleted_agent_names(doc, team))
}

pub fn live_agent_names(doc: &Value, team: Option<&str>, except: Option<&str>) -> Vec<String> {
    super::document::list(doc, "agents")
        .iter()
        .filter(|agent| some_text(agent, "groupId") == team && Some(text(agent, "id")) != except)
        .map(|agent| text(agent, "name").to_owned())
        .collect()
}

/// Whether a new name of an agent is one that another agent of its list has. Agents that share
/// a name already keep it until it changes.
pub fn is_name_taken(doc: &Value, id: &str, name: &str) -> bool {
    agent(doc, id).is_some_and(|agent| {
        normalized_name(text(agent, "name")) != normalized_name(name)
            && is_taken(
                name,
                &agent_names(doc, some_text(agent, "groupId"), Some(id)),
            )
    })
}

/// Whether a name stands for the user in a team's chat. An agent that has it already keeps it.
pub fn is_reserved(name: &str) -> bool {
    normalized_name(name) == USER
}

/// Why a name that is taken cannot be used.
pub fn taken_words(name: &str) -> &'static str {
    if is_reserved(name) {
        NAME_RESERVED
    } else {
        NAME_TAKEN
    }
}

pub fn is_taken(name: &str, taken: &[String]) -> bool {
    let key = normalized_name(name);
    is_reserved(name) || !key.is_empty() && taken.iter().any(|other| normalized_name(other) == key)
}

/// `uniqueMemberName`: `name`, `name 2`, `name 3`.
pub fn unique_name(name: &str, taken: &[String]) -> String {
    let name = name.trim();
    if !is_taken(name, taken) {
        return name.to_owned();
    }
    (2..)
        .map(|number| format!("{name} {number}"))
        .find(|name| !is_taken(name, taken))
        .unwrap_or_default()
}

/// `suggestMemberName`: a first name nobody has, then the harness with a number.
pub fn suggest_name(label: &str, taken: &[String]) -> String {
    const NAMES: [&str; 12] = [
        "Alex", "Sam", "Robin", "Kim", "Jordan", "Casey", "Morgan", "Riley", "Taylor", "Jamie",
        "Avery", "Quinn",
    ];
    NAMES
        .iter()
        .map(|name| (*name).to_owned())
        .chain((1..).map(|number| format!("{} {number}", label.trim())))
        .find(|name| !is_taken(name, taken))
        .unwrap_or_default()
}

/// A member of a team that is not created yet: an agent to copy, or a new one.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub key: String,
    /// The agent this member copies.
    pub copies: Option<String>,
    /// The fields set for this member; for a new one also its name, provider, model and colour.
    pub settings: Value,
}

pub fn new_entry(name: &str, provider: Option<&Provider>, model: &str, index: usize) -> Entry {
    let label = provider.map_or("ACP", |provider| provider.label.as_str());
    Entry {
        key: new_id(),
        copies: None,
        settings: json!({
            "name": name,
            "providerInstanceId": provider.map_or("", |provider| provider.id.as_str()),
            "providerLabel": label,
            "model": model,
            "harness": label,
            "color": ROLE_COLORS[index % ROLE_COLORS.len()],
        }),
    }
}

pub fn existing_entry(agent_id: &str) -> Entry {
    Entry {
        key: format!("existing:{agent_id}"),
        copies: Some(agent_id.to_owned()),
        settings: json!({}),
    }
}

/// The members of the built-in template a link opened the form with. They get no role.
pub fn entries_for_roles(roles: &[&str], provider: Option<&Provider>) -> Vec<Entry> {
    roles
        .iter()
        .enumerate()
        .map(|(index, role)| {
            let name = role.strip_suffix("Agent").map_or(*role, str::trim);
            new_entry(name, provider, first_model(provider), index)
        })
        .collect()
}

/// What a member looks like now: the agent it copies with its own settings on top.
pub fn entry_values(doc: &Value, entry: &Entry) -> Option<Value> {
    let mut values = match &entry.copies {
        Some(id) => agent(doc, id)?.clone(),
        None => json!({}),
    };
    merge(&mut values, &entry.settings);
    Some(values)
}

/// `buildTeamMemberAgent`: a copy keeps its settings, never its session, profile or worktree.
fn member_agent(doc: &Value, entry: &Entry, parent: Option<&str>) -> Option<Value> {
    let mut values = entry_values(doc, entry)?;
    if entry.copies.is_some() {
        if let Some(fields) = values.as_object_mut() {
            for key in [
                "threadId",
                "sessionRosterKey",
                "sessionTagged",
                "pastSessions",
                "worktreeRemoved",
                "pendingReplies",
                "profileId",
            ] {
                fields.shift_remove(key);
            }
        }
        merge(
            &mut values,
            &json!({
                "id": new_id(),
                "parentId": parent,
                "groupId": null,
                "status": "idle",
                "progress": 0,
                "currentTask": "No active task",
                "createdAt": iso_now(),
                "worktree": "",
                "artifacts": [],
            }),
        );
        return Some(values);
    }
    if values.get("executionMode").is_none() && values.get("followsTeamAccess").is_none() {
        values["followsTeamAccess"] = json!(true);
    }
    if text(&values, "name").trim().is_empty() {
        values["name"] = values["providerLabel"].clone();
    }
    if text(&values, "role").trim().is_empty() {
        values["role"] = json!(MEMBER_ROLE);
    }
    values["parentId"] = json!(parent);
    Some(create_agent(&values))
}

pub struct TeamDraft<'a> {
    pub name: &'a str,
    pub description: &'a str,
    pub color: &'a str,
    pub members: &'a [Entry],
    pub manager_key: &'a str,
    pub manager: &'a Value,
    pub parent_id: Option<&'a str>,
}

/// `buildTeamFromDraft`: the team, its members and the manager's id. `None` when a picked agent
/// is gone.
pub fn build_team(doc: &Value, draft: &TeamDraft) -> Option<(Value, Vec<Value>, String)> {
    let entry = draft
        .members
        .iter()
        .find(|member| member.key == draft.manager_key)?;
    let mut manager = member_agent(doc, entry, draft.parent_id)?;
    if some_text(&entry.settings, "role").is_none() {
        let role = text(&manager, "role");
        manager["role"] = if role == MEMBER_ROLE {
            json!(MANAGER_ROLE)
        } else {
            json!(format!("{MANAGER_ROLE} · {role}"))
        };
    }
    let manager_id = text(&manager, "id").to_owned();
    let mut members = vec![manager];
    members.extend(
        draft
            .members
            .iter()
            .filter(|member| member.key != draft.manager_key)
            .filter_map(|member| member_agent(doc, member, Some(&manager_id))),
    );

    let mut taken = Vec::new();
    for member in &mut members {
        let name = unique_name(text(member, "name"), &taken);
        taken.push(name.clone());
        member["name"] = json!(name);
    }

    let ids: Vec<String> = members
        .iter()
        .map(|member| text(member, "id").to_owned())
        .collect();
    let links: Vec<WorkflowLink> = ids
        .iter()
        .skip(1)
        .map(|id| WorkflowLink {
            from: manager_id.clone(),
            to: id.clone(),
        })
        .collect();
    let lowest = super::document::list(doc, "agents")
        .iter()
        .map(|agent| number(agent, "y"))
        .reduce(f64::max);
    let top = lowest.map_or(60, |y| y as i32 + 220);
    let places = layout_workflow_nodes(&ids, &links, Some((80, top)));
    for member in &mut members {
        if let Some((x, y)) = places.get(text(member, "id")) {
            member["x"] = json!(x);
            member["y"] = json!(y);
        }
    }

    let description = match draft.description.trim() {
        "" => "A team led by you, coordinated by an AI manager.",
        given => given,
    };
    let mut group = json!({
        "id": new_id(),
        "name": draft.name.trim(),
        "description": description,
        "color": draft.color,
        "leaderId": manager_id,
        "deputyId": manager_id,
        "ownerIsUser": true,
        "favorite": false,
        "collapsed": false,
    });
    let mut settings = draft.manager.clone();
    if let Some(settings) = settings.as_object_mut()
        && settings.get("defaultExecutionMode") == Some(&Value::Null)
    {
        settings.shift_remove("defaultExecutionMode");
    }
    merge(&mut group, &settings);
    Some((group, members, manager_id))
}

/// `buildMembersForTeam`: copies for a team that exists, beside the cards it has.
pub fn build_members(doc: &Value, group_id: &str, parent: &str, entries: &[Entry]) -> Vec<Value> {
    let team = super::document::members(doc, group_id);
    let mut taken: Vec<String> = team
        .iter()
        .map(|member| text(member, "name").to_owned())
        .collect();
    let start = agent(doc, parent).map(|agent| (number(agent, "x"), number(agent, "y")));
    let mut cards: Vec<(f64, f64)> = team
        .iter()
        .filter(|member| text(member, "id") != parent)
        .map(|member| (number(member, "x"), number(member, "y")))
        .collect();
    entries
        .iter()
        .filter_map(|entry| member_agent(doc, entry, Some(parent)))
        .map(|mut member| {
            let name = unique_name(text(&member, "name"), &taken);
            taken.push(name.clone());
            member["name"] = json!(name);
            member["groupId"] = json!(group_id);
            if let Some(start) = start {
                let place = place_below(start, &cards);
                cards.push(place);
                member["x"] = json!(place.0);
                member["y"] = json!(place.1);
            }
            member
        })
        .collect()
}

/// The first column after the manager with room, below the cards in it.
fn place_below(start: (f64, f64), cards: &[(f64, f64)]) -> (f64, f64) {
    let mut column = start.0;
    loop {
        column += COLUMN;
        let in_column: Vec<f64> = cards
            .iter()
            .filter(|card| (card.0 - column).abs() < COLUMN / 2.)
            .map(|card| card.1)
            .collect();
        if in_column.len() < MAX_ROWS {
            let y = in_column
                .into_iter()
                .reduce(f64::max)
                .map_or(start.1, |lowest| lowest + ROW);
            return (column, y);
        }
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn only_a_changed_setting_is_saved() {
        let defaults = manager_defaults();
        let mut draft = defaults.clone();
        draft["handoffLimit"] = json!(3);
        assert_eq!(
            changed_settings(&draft, &defaults),
            json!({ "handoffLimit": 3 })
        );
        // A stored value that makes no sense falls back to the default.
        assert_eq!(
            manager_settings(&json!({ "handoffLimit": 0 }))["handoffLimit"],
            6
        );
    }

    #[test]
    fn a_name_is_used_once() {
        let teams = [json!({ "id": "t1", "name": "Shop" })];
        let problem = |name, except| team_name_problem(name, &teams, except, 0);
        assert_eq!(problem(" shop ", None), Some(NameProblem::Duplicate));
        assert_eq!(problem("shop", Some("t1")), None);
        assert_eq!(problem(" ", None), Some(NameProblem::Missing));
        assert_eq!(unique_name("Leo", &["leo".into(), "Leo 2".into()]), "Leo 3");
    }

    #[test]
    fn an_agent_added_late_gets_the_next_free_name() {
        let mut doc = json!({
            "agents": [{ "id": "a", "name": "Leo", "groupId": null }],
            "groups": [], "edges": [],
        });
        let late = json!({ "id": "b", "name": "leo", "groupId": null });
        super::super::edits::add_agent(&mut doc, &late);
        assert_eq!(agent_names(&doc, None, None), ["Leo", "leo 2"]);
        assert!(is_name_taken(&doc, "b", "LEO"));
        assert!(!is_name_taken(&doc, "b", "Leo 2"));
        assert!(is_name_taken(&doc, "b", "User"));
        assert_eq!(unique_name("User", &[]), "User 2");
    }
}
