//! The payloads of the `tasks.*` methods (packages/contracts/src/tasks.ts).
//!
//! A client's payload is accepted only when Node's decoder would leave it unchanged; anything
//! it would trim, drop or reject goes to Node, whose `TaskService` then sends the decoded input
//! here. That input was already decoded, or built by Node's own code, so it is taken as it is.

use crate::methods::is_untrimmed;
use crate::task_row::{
    ACTOR_TYPES, MAX_SAFE_INTEGER, PHASES, PRIORITIES, SCHEDULING_TYPES, STATUSES, TaskListInput,
    UPDATE_KINDS,
};
use serde_json::{Map, Value, json};

/// How a payload is read. Each reader returns `None` for a payload it does not accept, and
/// `Some(None)` for an absent optional field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Client,
    Node,
}

#[derive(Clone, Copy)]
struct Fields<'a> {
    object: &'a Map<String, Value>,
    source: Source,
}

impl<'a> Fields<'a> {
    fn of(value: &'a Value, source: Source) -> Option<Self> {
        Some(Self {
            object: value.as_object()?,
            source,
        })
    }

    fn get(self, key: &str) -> Option<&'a Value> {
        self.object.get(key)
    }

    /// `TrimmedNonEmptyString`, as `value` holds it.
    fn name_in(self, value: &Value) -> Option<String> {
        let text = value.as_str()?;
        let canonical = !text.is_empty() && is_untrimmed(text);
        (canonical || self.source == Source::Node).then(|| text.to_string())
    }

    fn name(self, key: &str) -> Option<String> {
        self.name_in(self.get(key)?)
    }

    fn optional<T>(
        self,
        key: &str,
        read: impl FnOnce(&'a Value) -> Option<T>,
    ) -> Option<Option<T>> {
        self.get(key)
            .map_or(Some(None), |value| read(value).map(Some))
    }

    fn optional_name(self, key: &str) -> Option<Option<String>> {
        self.optional(key, |value| self.name_in(value))
    }

    fn optional_text(self, key: &str) -> Option<Option<String>> {
        self.optional(key, |value| value.as_str().map(str::to_string))
    }

    /// `optional(NullOr(TrimmedNonEmptyString))`.
    fn clearable_name(self, key: &str) -> Option<Option<Option<String>>> {
        self.optional(key, |value| match value {
            Value::Null => Some(None),
            _ => self.name_in(value).map(Some),
        })
    }

    fn clearable_text(self, key: &str) -> Option<Option<Option<String>>> {
        self.optional(key, |value| match value {
            Value::Null => Some(None),
            _ => value.as_str().map(|text| Some(text.to_string())),
        })
    }

    fn literal(self, key: &str, allowed: &[&str]) -> Option<String> {
        let text = self.get(key)?.as_str()?;
        allowed.contains(&text).then(|| text.to_string())
    }

    fn optional_literal(self, key: &str, allowed: &[&str]) -> Option<Option<String>> {
        self.optional(key, |_| self.literal(key, allowed))
    }

    fn optional_flag(self, key: &str) -> Option<Option<bool>> {
        self.optional(key, Value::as_bool)
    }

    fn optional_int(self, key: &str, max: i64) -> Option<Option<i64>> {
        self.optional(key, |value| {
            value.as_i64().filter(|number| (0..=max).contains(number))
        })
    }

    fn optional_list<T>(
        self,
        key: &str,
        read: impl Fn(&'a Value) -> Option<T>,
    ) -> Option<Option<Vec<T>>> {
        self.optional(key, |value| value.as_array()?.iter().map(read).collect())
    }

    /// The named string members of `value`, the first of them required, in schema order.
    fn named(
        self,
        value: &'a Value,
        required: &str,
        optional: &[&str],
    ) -> Option<Map<String, Value>> {
        let object = Self::of(value, self.source)?;
        let mut members = Map::new();
        members.insert(required.into(), Value::String(object.name(required)?));
        for key in optional {
            if let Some(text) = object.optional_name(key)? {
                members.insert((*key).into(), Value::String(text));
            }
        }
        Some(members)
    }

    /// `TaskActor`, as `JSON.stringify` writes it.
    fn actor(self) -> Option<Option<Actor>> {
        self.optional("actor", |value| {
            let members = self.named(value, "type", &["id", "label"])?;
            let kind = members.get("type")?.as_str()?;
            Some(Actor {
                kind: ACTOR_TYPES.iter().find(|allowed| **allowed == kind)?,
                json: Value::Object(members).to_string(),
            })
        })
    }

    fn artifact(self, value: &'a Value) -> Option<Map<String, Value>> {
        self.named(value, "label", &["path", "url"])
    }

    /// `TaskCriterion` values as their JSON column.
    fn criteria(self) -> Option<Option<Value>> {
        let criteria = self.optional_list("criteria", |value| {
            let mut criterion = self.named(value, "label", &[])?;
            let satisfied = value.get("satisfied")?.as_bool()?;
            criterion.insert("satisfied".into(), json!(satisfied));
            Some(Value::Object(criterion))
        })?;
        Some(criteria.map(Value::Array))
    }

    fn dependencies(self) -> Option<Option<Vec<String>>> {
        self.optional_list("dependencies", |value| self.name_in(value))
    }
}

#[derive(Clone, Debug)]
pub struct Actor {
    pub kind: &'static str,
    /// Its `*_by_json` column.
    pub json: String,
}

impl Actor {
    pub fn of(kind: &'static str) -> Self {
        Self {
            kind,
            json: json!({ "type": kind }).to_string(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Create {
    pub id: Option<String>,
    pub project_id: String,
    pub title: String,
    pub description: Option<String>,
    pub priority: Option<String>,
    pub phase: Option<String>,
    pub parent_task_id: Option<String>,
    pub team_id: Option<String>,
    pub requires_confirmation: Option<bool>,
    pub needs_user: Option<bool>,
    pub assigned_agent: Option<String>,
    pub thread_id: Option<String>,
    pub dependencies: Option<Vec<String>>,
    pub criteria: Option<Value>,
    pub expected_output: Option<String>,
    pub due_at: Option<String>,
    pub scheduled_start: Option<String>,
    pub scheduled_end: Option<String>,
    pub timezone: Option<String>,
    pub scheduling_type: Option<String>,
    pub sort_index: Option<i64>,
    pub status: Option<String>,
    pub actor: Option<Actor>,
}

/// A doubly optional field is absent, cleared by `null`, or set.
#[derive(Clone, Debug)]
pub struct Update {
    pub id: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub priority: Option<String>,
    pub phase: Option<String>,
    pub parent_task_id: Option<String>,
    pub team_id: Option<Option<String>>,
    pub requires_confirmation: Option<bool>,
    pub needs_user: Option<bool>,
    pub assigned_agent: Option<Option<String>>,
    pub thread_id: Option<String>,
    pub dependencies: Option<Vec<String>>,
    pub artifacts: Option<Vec<Map<String, Value>>>,
    pub criteria: Option<Value>,
    pub expected_output: Option<Option<String>>,
    pub due_at: Option<Option<String>>,
    pub scheduled_start: Option<Option<String>>,
    pub scheduled_end: Option<Option<String>>,
    pub timezone: Option<Option<String>>,
    pub scheduling_type: Option<String>,
    pub sort_index: Option<i64>,
    pub actor: Option<Actor>,
}

#[derive(Clone, Debug)]
pub struct SetStatus {
    pub id: String,
    pub status: String,
    pub blocked_reason: Option<String>,
    pub progress: Option<i64>,
    pub actor: Option<Actor>,
}

#[derive(Clone, Debug)]
pub struct Claim {
    pub id: String,
    pub team_id: String,
    pub actor: Option<Actor>,
}

#[derive(Clone, Debug)]
pub struct Confirm {
    pub id: String,
    pub actor: Option<Actor>,
}

#[derive(Clone, Debug)]
pub struct Assign {
    pub id: String,
    pub assigned_agent: Option<String>,
    pub actor: Option<Actor>,
}

#[derive(Clone, Debug)]
pub struct AddUpdate {
    pub id: String,
    pub kind: String,
    pub message: String,
    pub progress: Option<i64>,
    pub status: Option<String>,
    pub needs_user: Option<bool>,
    pub artifact: Option<Map<String, Value>>,
    pub actor: Option<Actor>,
}

#[derive(Clone, Debug)]
pub struct Delete {
    pub id: String,
    pub cascade: bool,
}

/// A write to the task tables.
#[derive(Clone, Debug)]
pub enum TaskWrite {
    Create(Box<Create>),
    Update(Box<Update>),
    SetStatus(SetStatus),
    Claim(Claim),
    Confirm(Confirm),
    Assign(Assign),
    AddUpdate(AddUpdate),
    Delete(Delete),
}

impl TaskWrite {
    /// `method` is the RPC's name after its `tasks.` or `internal.tasks.` prefix.
    pub fn read(method: &str, payload: &Value, source: Source) -> Option<Self> {
        let fields = Fields::of(payload, source)?;
        Some(match method {
            "create" => Self::Create(Box::new(Create {
                id: fields.optional_name("id")?,
                project_id: fields.name("projectId")?,
                title: fields.name("title")?,
                description: fields.optional_text("description")?,
                priority: fields.optional_literal("priority", PRIORITIES)?,
                phase: fields.optional_literal("phase", PHASES)?,
                parent_task_id: fields.optional_name("parentTaskId")?,
                team_id: fields.optional_name("teamId")?,
                requires_confirmation: fields.optional_flag("requiresConfirmation")?,
                needs_user: fields.optional_flag("needsUser")?,
                assigned_agent: fields.optional_name("assignedAgent")?,
                thread_id: fields.optional_name("threadId")?,
                dependencies: fields.dependencies()?,
                criteria: fields.criteria()?,
                expected_output: fields.optional_name("expectedOutput")?,
                due_at: fields.optional_text("dueAt")?,
                scheduled_start: fields.optional_text("scheduledStart")?,
                scheduled_end: fields.optional_text("scheduledEnd")?,
                timezone: fields.optional_name("timezone")?,
                scheduling_type: fields.optional_literal("schedulingType", SCHEDULING_TYPES)?,
                sort_index: fields.optional_int("sortIndex", MAX_SAFE_INTEGER)?,
                status: fields.optional_literal("status", STATUSES)?,
                actor: fields.actor()?,
            })),
            "update" => {
                // Read only by the decoder: the service never looks at it.
                fields.optional_flag("requireExisting")?;
                Self::Update(Box::new(Update {
                    id: fields.name("id")?,
                    title: fields.optional_name("title")?,
                    description: fields.optional_text("description")?,
                    priority: fields.optional_literal("priority", PRIORITIES)?,
                    phase: fields.optional_literal("phase", PHASES)?,
                    parent_task_id: fields.optional_name("parentTaskId")?,
                    team_id: fields.clearable_name("teamId")?,
                    requires_confirmation: fields.optional_flag("requiresConfirmation")?,
                    needs_user: fields.optional_flag("needsUser")?,
                    assigned_agent: fields.clearable_name("assignedAgent")?,
                    thread_id: fields.optional_name("threadId")?,
                    dependencies: fields.dependencies()?,
                    artifacts: fields.optional_list("artifacts", |value| fields.artifact(value))?,
                    criteria: fields.criteria()?,
                    expected_output: fields.clearable_name("expectedOutput")?,
                    due_at: fields.clearable_text("dueAt")?,
                    scheduled_start: fields.clearable_text("scheduledStart")?,
                    scheduled_end: fields.clearable_text("scheduledEnd")?,
                    timezone: fields.clearable_name("timezone")?,
                    scheduling_type: fields.optional_literal("schedulingType", SCHEDULING_TYPES)?,
                    sort_index: fields.optional_int("sortIndex", MAX_SAFE_INTEGER)?,
                    actor: fields.actor()?,
                }))
            }
            "setStatus" => Self::SetStatus(SetStatus {
                id: fields.name("id")?,
                status: fields.literal("status", STATUSES)?,
                blocked_reason: fields.optional_text("blockedReason")?,
                progress: fields.optional_int("progress", 100)?,
                actor: fields.actor()?,
            }),
            "claim" => Self::Claim(Claim {
                id: fields.name("id")?,
                team_id: fields.name("teamId")?,
                actor: fields.actor()?,
            }),
            "confirm" => Self::Confirm(Confirm {
                id: fields.name("id")?,
                actor: fields.actor()?,
            }),
            "assign" => Self::Assign(Assign {
                id: fields.name("id")?,
                // Required, though it may be `null`.
                assigned_agent: fields.clearable_name("assignedAgent")??,
                actor: fields.actor()?,
            }),
            "addUpdate" => Self::AddUpdate(AddUpdate {
                id: fields.name("id")?,
                kind: fields.literal("kind", UPDATE_KINDS)?,
                message: fields.name("message")?,
                progress: fields.optional_int("progress", 100)?,
                status: fields.optional_literal("status", STATUSES)?,
                needs_user: fields.optional_flag("needsUser")?,
                artifact: fields.optional("artifact", |value| fields.artifact(value))?,
                actor: fields.actor()?,
            }),
            "delete" => Self::Delete(Delete {
                id: fields.name("id")?,
                cascade: fields.optional_flag("cascade")?.unwrap_or(false),
            }),
            _ => return None,
        })
    }
}

/// `TaskListInput`, or `None` for Node to decode.
pub fn list_input(payload: &Value) -> Option<TaskListInput> {
    let fields = Fields::of(payload, Source::Client)?;
    let size = |key: &str| {
        let size = fields.optional_int(key, MAX_SAFE_INTEGER)?;
        Some(size.map(|size| usize::try_from(size).unwrap_or(usize::MAX)))
    };
    Some(TaskListInput {
        project_id: fields.name("projectId")?,
        assigned_agent: fields.optional_name("assignedAgent")?,
        statuses: fields
            .optional_list("statuses", |value| {
                let status = value.as_str()?;
                STATUSES.contains(&status).then(|| status.to_string())
            })?
            .unwrap_or_default(),
        parent_task_id: fields.optional_name("parentTaskId")?,
        team_id: fields.optional_name("teamId")?,
        limit: size("limit")?,
        cursor: fields.optional_text("cursor")?,
        updates_per_task: size("updatesPerTask")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn accepts(method: &str, payload: Value) -> bool {
        TaskWrite::read(method, &payload, Source::Client).is_some()
    }

    #[test]
    fn answers_canonical_payloads_only() {
        for (method, good, bad) in [
            (
                "create",
                json!({"projectId": "p", "title": "T", "unknown": 1}),
                json!({"projectId": "p", "title": " T"}),
            ),
            (
                "update",
                json!({"id": "a", "teamId": null, "dueAt": null}),
                json!({"id": "a", "title": null}),
            ),
            (
                "setStatus",
                json!({"id": "a", "status": "done", "progress": 100}),
                json!({"id": "a", "status": "done", "progress": 101}),
            ),
            (
                "claim",
                json!({"id": "a", "teamId": "t"}),
                json!({"id": "a", "teamId": ""}),
            ),
            (
                "confirm",
                json!({"id": "a", "actor": {"type": "user", "label": "Me"}}),
                json!({"id": "a", "actor": {"type": "robot"}}),
            ),
            (
                "assign",
                json!({"id": "a", "assignedAgent": null}),
                json!({"id": "a"}),
            ),
            (
                "addUpdate",
                json!({"id": "a", "kind": "note", "message": "m", "artifact": {"label": "l"}}),
                json!({"id": "a", "kind": "later", "message": "m"}),
            ),
            (
                "delete",
                json!({"id": "a", "cascade": true}),
                json!({"id": "a", "cascade": null}),
            ),
        ] {
            assert!(accepts(method, good), "{method}");
            assert!(!accepts(method, bad), "{method}");
        }
        assert!(list_input(&json!({"projectId": "p", "statuses": ["todo"], "limit": 0})).is_some());
        for bad in [
            json!({"projectId": "p", "statuses": ["later"]}),
            json!({"projectId": "p", "limit": -1}),
            json!({"projectId": "p", "limit": 1.5}),
        ] {
            assert!(list_input(&bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn takes_nodes_own_text_as_it_is() {
        let payload = json!({"id": " a", "teamId": "t "});
        assert!(!accepts("claim", payload.clone()));
        assert!(TaskWrite::read("claim", &payload, Source::Node).is_some());
    }
}
