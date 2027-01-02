//! One issue as `issues.detail` answers it, and what the viewer may do to it
//! (`issuePresentation.ts`).

use ortres_client::issue_selection::{
    IssueAssigneeCandidate, IssueLabelCandidate, issue_assignee_held, issue_assignee_write,
    issue_assignees_after_picks, issue_label_write, issue_labels_after_picks,
};
use ortres_client::pull_request_selection::{SelectionDraft, SelectionEntry};
use ortres_shared::date_parse::date_parse;
use serde::Deserialize;
use serde_json::{Value, json};

use super::strings as copy;
use crate::screens::issues::model::State;
use crate::screens::pull_requests::detail::model::{Actor, Label, Reaction};
use crate::screens::pull_requests::pickers::Candidate;

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Capabilities {
    pub edit: bool,
    pub comment: bool,
    pub labels: bool,
    pub assignees: bool,
    pub reactions: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Permissions {
    pub set_state: bool,
    pub comment: bool,
    pub edit: bool,
    pub labels: bool,
    pub assignees: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Comment {
    pub id: String,
    pub author: Option<Actor>,
    pub body: String,
    pub created_at: String,
    pub url: Option<String>,
    pub reactions: Option<Vec<Reaction>>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Source {
    pub repository: String,
    pub number: u64,
    pub kind: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Event {
    pub id: String,
    pub kind: String,
    pub actor: Option<Actor>,
    pub created_at: String,
    pub detail: Option<String>,
    pub reference: Option<Source>,
}

impl Event {
    /// What happened, as the text before and after the thing it names.
    pub fn sentence(&self) -> (String, Option<String>, String) {
        let (named, plain) = match self.kind.as_str() {
            "closed" => (copy::CLOSED_AS, copy::CLOSED_THIS),
            "reopened" => (copy::REOPENED_THIS, copy::REOPENED_THIS),
            "labeled" => (copy::ADDED_LABEL, copy::ADDED_A_LABEL),
            "unlabeled" => (copy::REMOVED_LABEL, copy::REMOVED_A_LABEL),
            "assigned" => (copy::ASSIGNED_PERSON, copy::ASSIGNED_SOMEONE),
            "unassigned" => (copy::UNASSIGNED_PERSON, copy::UNASSIGNED_SOMEONE),
            "renamed" => (copy::RENAMED_TO, copy::RENAMED),
            "referenced" => (copy::REFERENCED_FROM, copy::REFERENCED),
            _ => (copy::MOVED_TO, copy::MOVED),
        };
        let detail = self.detail.as_ref().map(|detail| match self.kind.as_str() {
            "closed" => detail.replace(['-', '_'], " ").trim().to_lowercase(),
            _ => detail.clone(),
        });
        match (detail, named.split_once("{}")) {
            (Some(detail), Some((before, after))) => {
                (before.to_owned(), Some(detail), after.to_owned())
            }
            _ => (plain.to_owned(), None, String::new()),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct LinkedPullRequest {
    pub repository: String,
    pub number: u64,
    pub title: String,
    pub state: String,
    pub is_draft: bool,
    pub closes_issue: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Detail {
    pub tracker: String,
    pub scope: String,
    pub display_key: String,
    pub title: String,
    pub url: String,
    pub author: Option<Actor>,
    pub state: State,
    pub created_at: String,
    pub closed_at: Option<String>,
    pub assignees: Vec<Actor>,
    pub labels: Vec<Label>,
    pub comment_count: u64,
    pub writable: bool,
    pub capabilities: Capabilities,
    pub viewer_permissions: Permissions,
    pub states: Vec<State>,
    pub body: String,
    pub reactions: Option<Vec<Reaction>>,
    pub comments: Vec<Comment>,
    pub comments_cursor: Option<String>,
    pub events: Vec<Event>,
    pub linked_pull_requests: Vec<LinkedPullRequest>,
}

/// What the viewer may do: this device's scope, the project's scope, what the tracker can do
/// at all and what it grants the account.
#[derive(Clone, Debug, PartialEq)]
pub struct Access {
    pub blocked: Option<&'static str>,
    pub comment: bool,
    pub edit: bool,
    pub labels: bool,
    pub assignees: bool,
    pub react: bool,
    /// The states the issue can move to; empty when the viewer may not move it.
    pub states: Vec<State>,
}

impl Detail {
    pub fn access(&self, can_write: bool) -> Access {
        let blocked = if !can_write {
            Some(copy::NEEDS_WRITE_SCOPE)
        } else if !self.writable {
            Some(copy::OUTSIDE_PROJECTS)
        } else {
            None
        };
        let free = blocked.is_none();
        let (can, may) = (&self.capabilities, &self.viewer_permissions);
        let states = self.states.iter().filter(|it| it.name != self.state.name);
        Access {
            blocked,
            comment: free && can.comment && may.comment,
            edit: free && can.edit && may.edit,
            labels: free && can.labels && may.labels,
            assignees: free && can.assignees && may.assignees,
            react: free && can.reactions,
            states: states.filter(|_| free && may.set_state).cloned().collect(),
        }
    }

    fn logins(&self) -> Vec<String> {
        self.assignees.iter().map(|it| it.login.clone()).collect()
    }

    /// Where the button beside the comment moves the issue: a closed one opens again, and any other
    /// closes, the way the tracker names first.
    pub fn other_end<'a>(&self, access: &'a Access) -> Option<&'a State> {
        let category = if self.state.category == "closed" {
            "open"
        } else {
            "closed"
        };
        access.states.iter().find(|it| it.category == category)
    }

    /// The labels of `issues.candidates`, with the ones on the issue ticked.
    pub fn label_candidates(&self, answer: &Value) -> Vec<Candidate> {
        rows(answer, "labels", |it| {
            let name = text(it, "name")?;
            Some(Candidate {
                key: name.clone(),
                hint: text(it, "description").filter(|it| !it.is_empty()),
                color: text(it, "color"),
                selected: self.labels.iter().any(|label| label.name == name),
                payload: Value::Null,
                name,
            })
        })
    }

    pub fn people_candidates(&self, answer: &Value) -> Vec<Candidate> {
        let logins = self.logins();
        rows(answer, "assignees", |it| {
            let (id, login) = (text(it, "id")?, text(it, "login")?);
            let held = issue_assignee_held(&logins, &person(&id, &login));
            Some(Candidate {
                key: id,
                hint: text(it, "name").filter(|name| *name != login),
                color: None,
                selected: held,
                payload: Value::Null,
                name: login,
            })
        })
    }

    /// The whole set of labels after the picks; a write replaces it. `None` when nothing changed.
    pub fn labels_after(&self, draft: &SelectionDraft<Candidate>) -> Option<Vec<String>> {
        let names: Vec<_> = self.labels.iter().map(|it| it.name.clone()).collect();
        let draft = picks(draft, |it| IssueLabelCandidate {
            name: it.name.clone(),
            color: it.color.clone(),
            description: it.hint.clone(),
        });
        issue_labels_after_picks(&names, &draft)
    }

    /// People already assigned are written by login, new ones by the tracker's own id.
    pub fn assignees_after(&self, draft: &SelectionDraft<Candidate>) -> Option<Vec<String>> {
        let draft = picks(draft, |it| person(&it.key, &it.name));
        issue_assignees_after_picks(&self.logins(), &draft)
    }

    /// The replacement labels older servers read, beside the changes new servers apply to the
    /// labels the tracker holds at the write.
    pub fn labels_update(&self, draft: &SelectionDraft<Candidate>) -> Option<Value> {
        let names: Vec<_> = self.labels.iter().map(|it| it.name.clone()).collect();
        let draft = picks(draft, |it| IssueLabelCandidate {
            name: it.name.clone(),
            color: it.color.clone(),
            description: it.hint.clone(),
        });
        let write = issue_label_write(&names, &draft)?;
        Some(json!({
            "labels": write.values,
            "labelChanges": { "add": write.add, "remove": write.remove },
        }))
    }

    pub fn assignees_update(&self, draft: &SelectionDraft<Candidate>) -> Option<Value> {
        let draft = picks(draft, |it| person(&it.key, &it.name));
        let write = issue_assignee_write(&self.logins(), &draft)?;
        let add: Vec<_> = write
            .add
            .iter()
            .map(|person| {
                json!({
                    "id": person.id.clone(),
                    "login": person.login.clone(),
                })
            })
            .collect();
        Some(json!({
            "assignees": write.values,
            "assigneeChanges": { "add": add, "remove": write.remove },
        }))
    }
}

fn person(id: &str, login: &str) -> IssueAssigneeCandidate {
    IssueAssigneeCandidate {
        login: login.to_owned(),
        id: id.to_owned(),
        name: None,
        avatar_url: None,
    }
}

fn picks<T>(
    draft: &SelectionDraft<Candidate>,
    item: impl Fn(&Candidate) -> T,
) -> SelectionDraft<T> {
    let entries = draft.entries.iter().map(|(key, entry)| {
        let entry = SelectionEntry {
            item: item(&entry.item),
            selected: entry.selected,
        };
        (key.clone(), entry)
    });
    SelectionDraft {
        entries: entries.collect(),
    }
}

fn text(value: &Value, key: &str) -> Option<String> {
    Some(value.get(key)?.as_str()?.to_owned())
}

fn rows(answer: &Value, key: &str, parse: impl Fn(&Value) -> Option<Candidate>) -> Vec<Candidate> {
    let list = answer.get(key).and_then(Value::as_array);
    list.into_iter().flatten().filter_map(parse).collect()
}

#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    Comment(String),
    Event(String),
}

/// Comments and events in one line of time, the oldest first.
pub fn timeline(comments: &[Comment], events: &[Event]) -> Vec<Item> {
    let mut items: Vec<_> = comments
        .iter()
        .map(|it| (date_parse(&it.created_at), Item::Comment(it.id.clone())))
        .chain(
            events
                .iter()
                .map(|it| (date_parse(&it.created_at), Item::Event(it.id.clone()))),
        )
        .collect();
    items.sort_by_key(|(at, _)| *at);
    items.into_iter().map(|(_, item)| item).collect()
}

/// `page` over the comments already held, so none is lost between two reads.
pub fn merge_comments(held: &mut Vec<Comment>, page: Vec<Comment>) {
    for comment in page {
        match held.iter_mut().find(|it| it.id == comment.id) {
            Some(known) => *known = comment,
            None => held.push(comment),
        }
    }
}
