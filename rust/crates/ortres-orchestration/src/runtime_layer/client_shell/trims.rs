//! The pure part of `apps/server/src/orchestration-v2/ShellStream.ts`: which rows a snapshot
//! leaves out, and which events and items a client needs.

use std::collections::{HashMap, HashSet};

use ortres_shared::agent_awareness::turn_item_can_change_user_wait;
use ortres_store::active_shell_index::ShellIndexEntry;
use ortres_store::payload_scalars::{format_iso_millis, iso_millis};
use ortres_store::thread_projection_wire::TEAM_SESSION_THREAD_TAG;
use serde_json::{Value, json};

use crate::checkpoint_restore_safety::UNFINISHED_RUN_STATUSES;

const NEWEST_SETTLED_KEPT: usize = 25;
/// So that skipped rows do not leave a client's cursor behind.
const UNCHANGED_SHELL_RESEND_MS: i64 = 5_000;

/// What the trims read of an active thread, from its shell or from the store's index.
pub(super) struct TrimRow<'a> {
    id: &'a str,
    project_id: &'a str,
    parent: Option<&'a str>,
    root: &'a str,
    is_subagent: bool,
    is_side_chat: bool,
    is_workflow_step: bool,
    /// Archived, or a session of a team.
    is_hidden: bool,
    settled_ms: Option<i64>,
    is_pinned: bool,
    snoozed_until: Option<&'a str>,
    /// The index may say so of a thread that is not.
    is_live: bool,
    /// Only the index knows.
    has_remote_tasks: bool,
}

fn settled_ms(settled_override: Option<&str>, settled_at: Option<&str>) -> Option<i64> {
    let settled_at = settled_at.filter(|_| settled_override == Some("settled"));
    settled_at.and_then(iso_millis)
}

impl<'a> TrimRow<'a> {
    pub(super) fn of_entry(entry: &'a ShellIndexEntry) -> Self {
        let lineage = &entry.lineage;
        Self {
            id: &entry.id,
            project_id: &entry.project_id,
            parent: lineage.parent_thread_id.as_deref(),
            root: &lineage.root_thread_id,
            is_subagent: lineage.relationship_to_parent.as_deref() == Some("subagent"),
            is_side_chat: lineage.side_chat == Some(true),
            is_workflow_step: lineage.workflow_step,
            is_hidden: entry.archived_at.is_some()
                || entry.tags.iter().any(|tag| tag == TEAM_SESSION_THREAD_TAG),
            settled_ms: settled_ms(
                entry.settled_override.as_deref(),
                entry.settled_at.as_deref(),
            ),
            is_pinned: entry.pinned_at.is_some(),
            snoozed_until: entry.snoozed_until.as_deref(),
            is_live: entry.may_be_live,
            has_remote_tasks: entry.has_remote_tasks,
        }
    }

    pub(super) fn of_shell(shell: &'a Value) -> Self {
        let text = |key: &str| shell[key].as_str();
        let list = |key: &str| shell[key].as_array().map(Vec::as_slice).unwrap_or_default();
        let is_set = |key: &str| !shell[key].is_null();
        let lineage = &shell["lineage"];
        Self {
            id: text("id").unwrap_or_default(),
            project_id: text("projectId").unwrap_or_default(),
            parent: lineage["parentThreadId"].as_str(),
            root: lineage["rootThreadId"].as_str().unwrap_or_default(),
            is_subagent: lineage["relationshipToParent"] == "subagent",
            is_side_chat: lineage["sideChat"] == true,
            is_workflow_step: lineage["workflowStep"] == true,
            is_hidden: is_set("archivedAt")
                || list("tags")
                    .iter()
                    .any(|tag| tag == TEAM_SESSION_THREAD_TAG),
            settled_ms: settled_ms(text("settledOverride"), text("settledAt")),
            is_pinned: is_set("pinnedAt"),
            snoozed_until: text("snoozedUntil"),
            // `isLiveSubagentShell`.
            is_live: is_set("activityRunStatus")
                || text("status").is_some_and(|it| UNFINISHED_RUN_STATUSES.contains(&it))
                || is_set("pendingRuntimeRequest")
                || !list("pendingBackgroundTasks").is_empty(),
            has_remote_tasks: false,
        }
    }

    /// `isListedThreadLineage`.
    fn is_listed(&self) -> bool {
        !self.is_subagent && !self.is_side_chat && !self.is_workflow_step
    }

    /// `isOlderSettledThreadShell`.
    fn is_older(&self, before_ms: i64) -> bool {
        self.is_listed() && self.settled_ms.is_some_and(|settled| settled < before_ms)
    }
}

/// `ShellTrimFacts`.
#[derive(Default)]
pub(super) struct Facts {
    pub(super) subagents: HashSet<String>,
    subagent_parents: HashSet<String>,
    remote_task_parents: HashSet<String>,
    /// `None` when no thread is settled.
    older_before_ms: Option<i64>,
    older_counts: Vec<(String, i64)>,
}

/// `shellTrimFacts`.
pub(super) fn facts(rows: &[TrimRow<'_>]) -> Facts {
    let mut facts = Facts::default();
    let mut settled = Vec::new();
    for row in rows {
        if row.has_remote_tasks {
            facts.remote_task_parents.insert(row.id.to_owned());
        }
        if row.is_subagent {
            facts.subagents.insert(row.id.to_owned());
            facts.subagent_parents.extend(row.parent.map(str::to_owned));
        } else if row.is_listed() && !row.is_hidden {
            settled.extend(row.settled_ms);
        }
    }
    settled.sort_unstable_by(|left, right| right.cmp(left));
    // With fewer than 25 the oldest one is the cut, so nothing is older.
    let cut = settled.get(NEWEST_SETTLED_KEPT - 1).or(settled.last());
    facts.older_before_ms = cut.copied();
    let Some(before_ms) = facts.older_before_ms else {
        return facts;
    };
    for row in rows {
        if row.is_hidden || !row.is_older(before_ms) {
            continue;
        }
        let counts = &mut facts.older_counts;
        match counts.iter_mut().find(|(id, _)| id == row.project_id) {
            Some((_, count)) => *count += 1,
            None => counts.push((row.project_id.to_owned(), 1)),
        }
    }
    facts
}

/// `hiddenChildAncestorIds` of one thread.
fn hidden_child_ancestors<'a>(row: &TrimRow<'a>) -> impl Iterator<Item = String> + use<'a> {
    let ancestors = (!row.is_listed()).then_some([row.parent, Some(row.root)]);
    let ancestors = ancestors.into_iter().flatten().flatten();
    ancestors.map(str::to_owned)
}

/// `ShellSubscriberOptions`.
#[derive(Clone, Copy)]
pub(super) struct ShellTrims {
    pub(super) omit_idle_subagents: bool,
    pub(super) omit_older_settled: bool,
}

impl ShellTrims {
    pub(super) fn any(self) -> bool {
        self.omit_idle_subagents || self.omit_older_settled
    }

    fn keeps_subagent(self, row: &TrimRow<'_>, facts: &Facts) -> bool {
        !self.omit_idle_subagents
            || row.is_live
            || facts.subagent_parents.contains(row.id)
            || facts.remote_task_parents.contains(row.id)
    }

    /// `shellSubscriberThreadIds`: at least the threads that [`Self::trim`] keeps.
    pub(super) fn thread_ids(self, rows: &[TrimRow<'_>], facts: &Facts) -> Vec<String> {
        let ancestors: HashSet<String> = (rows.iter())
            .filter(|row| (row.is_subagent && self.keeps_subagent(row, facts)) || row.is_side_chat)
            .flat_map(hidden_child_ancestors)
            .collect();
        let is_kept = |row: &&TrimRow<'_>| {
            if row.is_subagent {
                return self.keeps_subagent(row, facts);
            }
            let is_older = facts.older_before_ms.is_some_and(|it| row.is_older(it));
            !self.omit_older_settled
                || !is_older
                || row.is_pinned
                || row.snoozed_until.is_some()
                || row.is_live
                || row.has_remote_tasks
                || ancestors.contains(row.id)
        };
        let kept = rows.iter().filter(is_kept);
        kept.map(|row| row.id.to_owned()).collect()
    }

    /// `trimShellSnapshot`: the threads, and `olderSettled` when the older ones are left out.
    pub(super) fn trim(
        self,
        mut threads: Vec<Value>,
        facts: &Facts,
        sequence: i64,
        now_ms: i64,
    ) -> (Vec<Value>, Option<Value>) {
        threads.retain(|shell| {
            let row = TrimRow::of_shell(shell);
            !row.is_subagent || self.keeps_subagent(&row, facts)
        });
        if !self.omit_older_settled {
            return (threads, None);
        }
        let before_ms = facts.older_before_ms.unwrap_or(now_ms);
        let ancestors: HashSet<String> = (threads.iter())
            .flat_map(|shell| hidden_child_ancestors(&TrimRow::of_shell(shell)))
            .collect();
        threads.retain(|shell| {
            let row = TrimRow::of_shell(shell);
            let snoozed_until = row.snoozed_until.and_then(iso_millis);
            !row.is_older(before_ms)
                || row.is_pinned
                || snoozed_until.is_some_and(|until| until > now_ms)
                || row.is_live
                || ancestors.contains(row.id)
                || facts.remote_task_parents.contains(row.id)
        });
        let counts: Vec<_> = (facts.older_counts.iter())
            .map(|(id, count)| json!({ "projectId": id, "count": count }))
            .collect();
        let older_settled = json!({
            "before": format_iso_millis(before_ms),
            "asOfSequence": sequence,
            "counts": counts,
        });
        (threads, Some(older_settled))
    }
}

/// `ShellApplicationEvent`: whose row to read again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ShellEvent {
    Project {
        id: String,
        sequence: i64,
        deleted: bool,
    },
    Thread {
        id: String,
        sequence: i64,
        deleted: bool,
    },
}

impl ShellEvent {
    /// `shouldPublishShellApplicationEvent`: `None` for the transcript of a subagent, which a
    /// client gets from its thread's own subscription.
    pub(super) fn read(stored: &Value, subagents: &mut HashSet<String>) -> Option<Self> {
        let sequence = stored["sequence"].as_i64()?;
        if stored.get("aggregateKind").is_some() {
            return Some(Self::Project {
                id: stored["aggregateId"].as_str()?.to_owned(),
                sequence,
                deleted: stored["type"] == "project.deleted",
            });
        }
        let event = &stored["event"];
        let id = event["threadId"].as_str()?;
        let payload = &event["payload"];
        let event_type = event["type"].as_str()?;
        let is_transcript = match event_type {
            "thread.created" => {
                if payload["lineage"]["relationshipToParent"] == "subagent" {
                    subagents.insert(id.to_owned());
                }
                false
            }
            "turn-item.updated" => {
                let item_type = payload["type"].as_str().unwrap_or_default();
                !turn_item_can_change_user_wait(item_type)
            }
            "node.updated" | "provider-turn.updated" | "message.updated" => true,
            _ => false,
        };
        if is_transcript && subagents.contains(id) {
            return None;
        }
        Some(Self::Thread {
            id: id.to_owned(),
            sequence,
            deleted: event_type == "thread.deleted",
        })
    }

    fn sequence(&self) -> i64 {
        match self {
            Self::Project { sequence, .. } | Self::Thread { sequence, .. } => *sequence,
        }
    }

    /// `coalesceShellApplicationEvents`.
    pub(super) fn latest_of_each(events: Vec<Self>) -> Vec<Self> {
        let mut latest = HashMap::new();
        for event in events {
            let key = match &event {
                Self::Project { id, .. } => (true, id.clone()),
                Self::Thread { id, .. } => (false, id.clone()),
            };
            latest.insert(key, event);
        }
        let mut events: Vec<_> = latest.into_values().collect();
        events.sort_unstable_by_key(Self::sequence);
        events
    }
}

fn is_same_shell(left: &Value, right: &Value) -> bool {
    let (Some(left), Some(right)) = (left.as_object(), right.as_object()) else {
        return false;
    };
    let is_same = |(key, value)| key == "updatedAt" || right.get(key) == Some(value);
    left.len() == right.len() && left.iter().all(is_same)
}

/// `skipUnchangedThreadShells`: each thread's last shell, and when it was sent.
#[derive(Default)]
pub(super) struct SentShells(HashMap<String, (Value, i64)>);

impl SentShells {
    pub(super) fn is_new(&mut self, item: &Value, now_ms: i64) -> bool {
        if item["kind"] == "thread.removed" {
            self.0.remove(item["threadId"].as_str().unwrap_or_default());
        }
        if item["kind"] != "thread.updated" {
            return true;
        }
        let shell = &item["thread"];
        let id = shell["id"].as_str().unwrap_or_default();
        let is_unchanged = self.0.get(id).is_some_and(|(sent, at)| {
            now_ms - at < UNCHANGED_SHELL_RESEND_MS && is_same_shell(sent, shell)
        });
        if !is_unchanged {
            self.0.insert(id.to_owned(), (shell.clone(), now_ms));
        }
        !is_unchanged
    }
}

/// `dedupeShellEnrichment`: the projects and roots of the last marked snapshot.
#[derive(Default)]
pub(super) struct UniqueRefreshes(Option<(Value, HashSet<String>)>);

impl UniqueRefreshes {
    pub(super) fn is_new(&mut self, item: &Value) -> bool {
        match item["kind"].as_str() {
            Some("snapshot") => {}
            Some("project.updated" | "project.removed") => {
                self.0 = None;
                return true;
            }
            _ => return true,
        }
        let snapshot = &item["snapshot"];
        let has = |key: &str| (snapshot[key].as_array()).is_some_and(|rows| !rows.is_empty());
        let roots = item["resolvedRepositoryIdentityRoots"].as_array();
        let Some(roots) = roots.filter(|_| !has("threads") && !has("archivedThreads")) else {
            self.0 = None;
            return true;
        };
        let roots: HashSet<String> = (roots.iter())
            .filter_map(|root| root.as_str().map(str::to_owned))
            .collect();
        let projects = &snapshot["projects"];
        let is_repeated = (self.0.as_ref())
            .is_some_and(|(sent, sent_roots)| sent == projects && *sent_roots == roots);
        if !is_repeated {
            self.0 = Some((projects.clone(), roots));
        }
        !is_repeated
    }
}
