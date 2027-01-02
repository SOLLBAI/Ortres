//! The saved team workspace document (`types.ts`). Fields the rules do not read stay in `extra`,
//! so a document written here keeps everything another client put in it.

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value, json};

use crate::date_parse::date_parse;
use crate::js_json;

pub const NO_ACTIVE_TASK: &str = "No active task";

fn is_false(value: &bool) -> bool {
    !value
}

fn progress_start() -> Value {
    json!(0)
}

/// Milliseconds of an ISO date; `None` for text that is no date.
pub fn millis(iso: &str) -> Option<i64> {
    date_parse(iso)
}

/// `Date.prototype.toISOString`
pub fn iso(ms: i64) -> String {
    let at = jiff::Timestamp::from_millisecond(ms).unwrap_or(jiff::Timestamp::UNIX_EPOCH);
    at.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

pub fn number(value: &Option<Number>) -> Option<f64> {
    value.as_ref().and_then(Number::as_f64)
}

/// `None` for a missing or an empty text.
pub fn some(text: &Option<String>) -> Option<&str> {
    text.as_deref().filter(|text| !text.is_empty())
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Mention {
    pub depth: u64,
    #[serde(skip_serializing_if = "is_false")]
    pub by_manager: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub report: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Reply {
    pub from_name: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mention: Option<Mention>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KeptWorktree {
    pub path: String,
    pub finished: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PastSession {
    pub thread_id: String,
    pub task: String,
    pub ended_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Agent {
    pub id: String,
    pub name: String,
    pub role: String,
    pub specialization: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_roster_key: Option<String>,
    #[serde(skip_serializing_if = "is_false")]
    pub worktree_removed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kept_worktree: Option<KeptWorktree>,
    #[serde(skip_serializing_if = "is_false")]
    pub session_tagged: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub paused_by_user: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub past_sessions: Vec<PastSession>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pending_replies: Vec<Reply>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reported_task_ids: Vec<String>,
    /// Members that were busy when it wanted to hand them work; it is told when they are free.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub waits_for: Vec<WaitsFor>,
    pub instructions: String,
    pub status: String,
    #[serde(default = "progress_start")]
    pub progress: Value,
    pub current_task: String,
    pub provider_instance_id: String,
    pub provider_label: String,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_provider_instance_id: Option<String>,
    pub harness: String,
    pub skills: Vec<String>,
    pub execution_mode: String,
    #[serde(skip_serializing_if = "is_false")]
    pub follows_team_access: bool,
    pub parent_id: Option<String>,
    pub group_id: Option<String>,
    pub x: Value,
    pub y: Value,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Edge {
    pub id: String,
    pub source: String,
    pub target: String,
    pub kind: String,
    pub condition: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_loops: Option<i64>,
    /// When work goes along it, in the user's words: "docs only".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WaitsFor {
    pub agent_id: String,
    /// The place in the chain of the turn that wanted to hand work out.
    pub depth: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Rule {
    pub id: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub added_by: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RuleFile {
    pub id: String,
    pub name: String,
    pub content: String,
    pub sending: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BackupModel {
    pub instance_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub model: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Group {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub leader_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deputy_id: Option<String>,
    #[serde(skip_serializing_if = "is_false")]
    pub owner_is_user: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_execution_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decide_policy: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_delay_seconds: Option<Number>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manager_wake_delay_seconds: Option<Number>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handoff_limit: Option<Number>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub take_over_stopped: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manager_involvement: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub member_worktrees: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub card_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_session_per_task: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_stopped: Option<Number>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backup_models: Option<Vec<BackupModel>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require_approval: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rules: Option<Vec<Rule>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule_files: Option<Vec<RuleFile>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rules_from_chat: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deleted_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delete_sessions: Option<bool>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Group {
    pub fn is_deleted(&self) -> bool {
        self.deleted_at.is_some()
    }

    pub fn is_manager(&self, agent_id: &str) -> bool {
        self.deputy_id.as_deref() == Some(agent_id)
    }

    pub fn leads(&self, agent_id: &str) -> bool {
        self.is_manager(agent_id) || self.leader_id.as_deref() == Some(agent_id)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Returning {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pool: Option<Vec<String>>,
    #[serde(skip_serializing_if = "is_false")]
    pub manual: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Unfinished {
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CardBatch {
    pub key: String,
    pub title: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Queue {
    pub group_id: String,
    pub key: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pool: Vec<String>,
    #[serde(skip_serializing_if = "is_false")]
    pub manual: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub exclude: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "is_false")]
    pub urgent: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub review: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub next: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub sent_by_user: bool,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Task {
    pub id: String,
    pub agent_id: String,
    pub title: String,
    pub status: String,
    #[serde(default = "progress_start")]
    pub progress: Value,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub result: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work_so_far: Option<String>,
    #[serde(skip_serializing_if = "is_false")]
    pub returned: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub returning: Option<Returning>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unfinished: Option<Unfinished>,
    #[serde(skip_serializing_if = "is_false")]
    pub cancelled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub card_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assigned_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub depth: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_task_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supersedes: Option<String>,
    #[serde(skip_serializing_if = "is_false")]
    pub takeover: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub card: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub card_parent: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub card_batch: Option<CardBatch>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue: Option<Queue>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Task {
    pub fn is_open(&self) -> bool {
        matches!(self.status.as_str(), "queued" | "running")
    }

    /// `isWaitingInQueue`: queued and not yet taken by a member.
    pub fn waits_in_queue(&self) -> bool {
        self.queue.is_some() && self.status == "queued"
    }

    pub fn queue_group(&self) -> Option<&str> {
        self.queue.as_ref().map(|queue| queue.group_id.as_str())
    }
}

/// A question of the team's manager to the user.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Ask {
    pub question: String,
    /// Answers the user can pick; any other can be written.
    pub options: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    #[serde(skip_serializing_if = "is_false")]
    pub dismissed: bool,
}

impl Ask {
    pub fn is_open(&self) -> bool {
        self.answer.is_none() && !self.dismissed
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Message {
    pub id: String,
    pub role: String,
    pub text: String,
    pub at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sender_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recipient_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_to_id: Option<String>,
    #[serde(rename = "final", skip_serializing_if = "is_false")]
    pub is_final: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visibility: Option<String>,
    #[serde(skip_serializing_if = "is_false")]
    pub workflow_applied: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule_was: Option<String>,
    #[serde(skip_serializing_if = "is_false")]
    pub pending: bool,
    /// The manager wrote it to the user.
    #[serde(skip_serializing_if = "is_false")]
    pub for_user: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ask: Option<Ask>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub team_send_assignments: Vec<TeamSendAssignment>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handoff_task_id: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamSendAssignment {
    pub task_id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub card: Option<u64>,
    pub title: String,
}

impl Message {
    /// What it still asks the user.
    pub fn open_question(&self) -> Option<&Ask> {
        self.ask.as_ref().filter(|ask| ask.is_open())
    }

    /// A line the app itself writes in a team's chat.
    pub fn note(id: String, text: String, at: &str) -> Self {
        Self {
            id,
            role: "system".into(),
            text,
            at: at.into(),
            visibility: Some("group".into()),
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BackupFrom {
    pub instance_id: String,
    pub label: String,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CancelledBy {
    pub agent_id: String,
    pub reason: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Worktree {
    pub path: String,
    #[serde(default)]
    pub branch: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Interrupted {
    pub status: String,
    pub work_so_far: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<Worktree>,
    #[serde(skip_serializing_if = "is_false")]
    pub told_manager: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub team_stop: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Request {
    pub id: String,
    pub group_id: String,
    pub agent_id: String,
    pub message_id: String,
    pub text: String,
    pub status: String,
    pub created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dispatched_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handoff_task_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub depth: Option<u64>,
    #[serde(skip_serializing_if = "is_false")]
    pub answers_manager: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tried_models: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backup_from: Option<BackupFrom>,
    #[serde(skip_serializing_if = "is_false")]
    pub stop_requested: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub team_stop: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cancelled_by: Option<CancelledBy>,
    #[serde(skip_serializing_if = "is_false")]
    pub takeover: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub status_wake: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_failure: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed_on: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compaction: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stopped_work: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unfinished_reply: Option<String>,
    #[serde(skip_serializing_if = "is_false")]
    pub fresh_session: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub process_losses: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interrupted: Option<Interrupted>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Request {
    pub fn is_running(&self) -> bool {
        self.status == "running"
    }

    /// Its session works now: a run held for Continue is running only by name.
    pub fn is_working(&self) -> bool {
        self.is_running() && self.interrupted.is_none()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Event {
    pub id: String,
    pub at: String,
    pub agent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    pub text: String,
    pub tone: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Card {
    pub number: u64,
    pub group_id: String,
    pub title: String,
    pub key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<u64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Tombstones {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub edges: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub proposals: Vec<String>,
}

impl Tombstones {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    pub fn add(&mut self, other: &Self) {
        for (held, new) in [
            (&mut self.agents, &other.agents),
            (&mut self.groups, &other.groups),
            (&mut self.edges, &other.edges),
            (&mut self.proposals, &other.proposals),
        ] {
            for id in new {
                if !held.contains(id) {
                    held.push(id.clone());
                }
            }
        }
    }
}

/// A deleted agent with all that left the document with it, until the hour to undo is over.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DeletedAgent {
    /// The agent's own id.
    pub id: String,
    pub deleted_at: String,
    pub agent: Agent,
    pub edges: Vec<Edge>,
    pub tasks: Vec<Task>,
    pub messages: Vec<Message>,
    /// The sessions it worked in.
    pub thread_ids: Vec<String>,
    /// Chats started with its profile, which another agent on the same profile keeps.
    pub profile_thread_ids: Vec<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct State {
    pub version: u64,
    pub project_id: String,
    pub agents: Vec<Agent>,
    pub edges: Vec<Edge>,
    pub groups: Vec<Group>,
    pub tasks: Vec<Task>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cards: Vec<Card>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub proposals: Vec<Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub deleted_agents: Vec<DeletedAgent>,
    #[serde(skip_serializing_if = "Tombstones::is_empty")]
    pub tombstones: Tombstones,
    pub messages: BTreeMap<String, Vec<Message>>,
    pub group_requests: Vec<Request>,
    pub events: Vec<Event>,
    pub updated_at: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl State {
    pub fn agent(&self, id: &str) -> Option<&Agent> {
        self.agents.iter().find(|agent| agent.id == id)
    }

    pub fn agent_mut(&mut self, id: &str) -> Option<&mut Agent> {
        self.agents.iter_mut().find(|agent| agent.id == id)
    }

    pub fn group(&self, id: &str) -> Option<&Group> {
        self.groups.iter().find(|group| group.id == id)
    }

    pub fn task(&self, id: &str) -> Option<&Task> {
        self.tasks.iter().find(|task| task.id == id)
    }

    pub fn request(&self, id: &str) -> Option<&Request> {
        self.group_requests.iter().find(|request| request.id == id)
    }

    pub fn request_mut(&mut self, id: &str) -> Option<&mut Request> {
        self.group_requests
            .iter_mut()
            .find(|request| request.id == id)
    }

    /// The hand-off a request answers.
    pub fn handoff_of(&self, request: &Request) -> Option<&Task> {
        self.task(request.handoff_task_id.as_deref()?)
    }

    pub fn members<'a>(&'a self, group_id: &'a str) -> impl Iterator<Item = &'a Agent> {
        self.agents
            .iter()
            .filter(move |agent| agent.group_id.as_deref() == Some(group_id))
    }

    /// The team's members without its manager.
    pub fn workers<'a>(
        &'a self,
        group_id: &'a str,
        manager_id: &'a str,
    ) -> impl Iterator<Item = &'a Agent> {
        self.members(group_id)
            .filter(move |agent| agent.id != manager_id)
    }

    pub fn log(&self, conversation: &str) -> &[Message] {
        self.messages
            .get(conversation)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    pub fn log_mut(&mut self, conversation: &str) -> &mut Vec<Message> {
        self.messages.entry(conversation.to_owned()).or_default()
    }

    /// `memberHasWorkOut`
    pub fn has_work_out(&self, agent_id: &str) -> bool {
        self.group_requests
            .iter()
            .any(|request| request.is_running() && request.agent_id == agent_id)
            || self
                .tasks
                .iter()
                .any(|task| task.agent_id == agent_id && task.is_open())
    }

    /// `isAgentBusy`: a turn runs in the agent's session right now.
    pub fn is_busy(&self, agent_id: &str) -> bool {
        self.group_requests
            .iter()
            .any(|request| request.agent_id == agent_id && request.is_working())
    }

    /// `memberHeldAfterFailure`
    pub fn held_after_failure(&self, agent: &Agent) -> bool {
        self.latest_request(&agent.id).is_some_and(|latest| {
            latest.status == "failed" && latest.failed_on.as_deref() == Some(&model_key_of(agent))
        })
    }

    /// The agent's newest request by the time it was made.
    pub fn latest_request(&self, agent_id: &str) -> Option<&Request> {
        self.group_requests
            .iter()
            .filter(|request| request.agent_id == agent_id)
            .reduce(|latest, request| {
                if request.created_at >= latest.created_at {
                    request
                } else {
                    latest
                }
            })
    }

    pub fn is_in_deleted_group(&self, agent: &Agent) -> bool {
        agent
            .group_id
            .as_deref()
            .and_then(|id| self.group(id))
            .is_some_and(Group::is_deleted)
    }
}

pub fn model_key(instance_id: &str, model: &str) -> String {
    format!("{instance_id}\u{0}{model}")
}

pub fn model_key_of(agent: &Agent) -> String {
    model_key(&agent.provider_instance_id, &agent.model)
}

/// `parseWorkspaceState` and `normalizeWorkspaceState`: `None` for text that is no team workspace,
/// which must never be written over.
pub fn parse(raw: &str, project_id: &str) -> Option<State> {
    let mut doc = js_json::parse(raw)?;
    if !doc.get("agents")?.is_array() || !doc.get("edges")?.is_array() {
        return None;
    }
    let fields = doc.as_object_mut()?;
    for key in [
        "groups",
        "tasks",
        "events",
        "groupRequests",
        "cards",
        "proposals",
    ] {
        if fields.get(key).is_some_and(|list| !list.is_array()) {
            fields.shift_remove(key);
        }
    }
    match fields.get_mut("messages") {
        Some(Value::Object(messages)) => messages.retain(|_, list| list.is_array()),
        _ => {
            fields.insert("messages".into(), json!({}));
        }
    }
    if !fields.get("viewport").is_some_and(Value::is_object) {
        fields.insert("viewport".into(), json!({ "x": 0, "y": 0, "zoom": 1 }));
    }
    let paused = fields.get("stopAllPausesCleared") != Some(&Value::Bool(true));
    fields.insert("stopAllPausesCleared".into(), json!(true));
    fields.insert("version".into(), json!(1));
    fields.insert("projectId".into(), json!(project_id));
    let mut state: State = serde_json::from_value(doc).ok()?;
    if paused {
        clear_stop_all_pauses(&mut state);
    }
    super::task_cards::number_cards(&mut state);
    Some(state)
}

pub fn empty(project_id: &str) -> State {
    let mut state = State {
        version: 1,
        project_id: project_id.into(),
        updated_at: "1970-01-01T00:00:00.000Z".into(),
        ..State::default()
    };
    state
        .extra
        .insert("stopAllPausesCleared".into(), json!(true));
    state
        .extra
        .insert("viewport".into(), json!({ "x": 0, "y": 0, "zoom": 1 }));
    state
}

/// An older Stop all left every member paused, and nothing cleared those pauses.
fn clear_stop_all_pauses(state: &mut State) {
    let cleared: HashSet<String> = state
        .groups
        .iter()
        .filter(|group| {
            let manager = group.deputy_id.as_deref();
            let mut others = state
                .members(&group.id)
                .filter(|agent| Some(agent.id.as_str()) != manager)
                .peekable();
            others.peek().is_some() && others.all(|agent| agent.paused_by_user)
        })
        .map(|group| group.id.clone())
        .collect();
    for agent in &mut state.agents {
        if agent
            .group_id
            .as_ref()
            .is_some_and(|id| cleared.contains(id))
        {
            agent.paused_by_user = false;
        }
    }
}
