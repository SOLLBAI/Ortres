//! The rules of the team form (`teamDraft.ts`, `teamTemplates.ts`, `managerPackage.ts`).

use ortres_shared::team_workflow::{WorkflowExtractLink as WorkflowLink, layout_workflow_nodes};
use serde_json::{Value, json};

use super::document::{
    TEAM_DELETION_UNDO_MS, agent, millis, normalized_name, number, some_text, text,
};
use super::form::{ROLE_COLORS, create_agent, first_model, merge};
use super::providers::Provider;
use super::{iso_now, new_id};

pub const TEAM_NAME_MAX: usize = 80;
const MEMBER_ROLE: &str = "Member";
const MANAGER_ROLE: &str = "Manager";
/// `WORKFLOW_MAX_ROWS_PER_COLUMN`
const MAX_ROWS: usize = 4;
const COLUMN: f64 = 300.;
const ROW: f64 = 170.;

pub struct TeamTemplate {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    /// Name, job title and instructions. The first is the manager and has no job title.
    pub members: [(&'static str, Option<&'static str>, &'static str); 3],
}

const COORDINATOR: (&str, Option<&str>, &str) = (
    "Coordinator",
    None,
    "Plan the work, hand it to the others, and tell me when it is done.",
);

pub const TEAM_TEMPLATES: [TeamTemplate; 3] = [
    TeamTemplate {
        id: "build",
        name: "Build team",
        description: "Makes changes and checks them.",
        members: [
            COORDINATOR,
            (
                "Builder",
                Some("Does the work"),
                "Make the change that was asked for, and keep it small.",
            ),
            (
                "Reviewer",
                Some("Checks the work"),
                "Check the work for mistakes and say what needs fixing.",
            ),
        ],
    },
    TeamTemplate {
        id: "review",
        name: "Review team",
        description: "Finds problems in work that already exists.",
        members: [
            COORDINATOR,
            (
                "Reviewer",
                Some("Checks the work"),
                "Read the work carefully. List each problem and why it matters.",
            ),
            (
                "Tester",
                Some("Tries it out"),
                "Try the work as a user would. Report what breaks and how to see it.",
            ),
        ],
    },
    TeamTemplate {
        id: "research",
        name: "Research team",
        description: "Looks things up and writes them down.",
        members: [
            COORDINATOR,
            (
                "Researcher",
                Some("Finds the facts"),
                "Find the facts and say where each one comes from.",
            ),
            (
                "Writer",
                Some("Writes it up"),
                "Write the findings in plain, short words.",
            ),
        ],
    },
];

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

fn is_taken(name: &str, taken: &[String]) -> bool {
    let key = normalized_name(name);
    !key.is_empty() && taken.iter().any(|other| normalized_name(other) == key)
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
    /// Still as a template made it, so another template may replace it.
    pub from_template: bool,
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
        from_template: false,
    }
}

pub fn existing_entry(agent_id: &str) -> Entry {
    Entry {
        key: format!("existing:{agent_id}"),
        copies: Some(agent_id.to_owned()),
        settings: json!({}),
        from_template: false,
    }
}

/// The members of the built-in template a link opened the form with. They get no role.
pub fn entries_for_roles(roles: &[&str], provider: Option<&Provider>) -> Vec<Entry> {
    roles
        .iter()
        .enumerate()
        .map(|(index, role)| {
            let name = role.strip_suffix("Agent").map_or(*role, str::trim);
            let mut entry = new_entry(name, provider, first_model(provider), index);
            entry.from_template = true;
            entry
        })
        .collect()
}

/// The members of a team template, under names the picked members do not have.
pub fn entries_for_template(
    template: &TeamTemplate,
    provider: Option<&Provider>,
    mut taken: Vec<String>,
) -> Vec<Entry> {
    let own = taken.len();
    template
        .members
        .iter()
        .enumerate()
        .map(|(index, (name, job, instructions))| {
            let name = unique_name(name, &taken);
            let mut entry = new_entry(&name, provider, first_model(provider), own + index);
            taken.push(name);
            entry.settings["instructions"] = json!(instructions);
            if let Some(job) = job {
                entry.settings["role"] = json!(job);
            }
            entry.from_template = true;
            entry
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
}
