//! When a thread is worth telling about: `ThreadNotificationCoordinator.logic.ts` over the
//! server's thread rows.

use std::collections::{HashMap, HashSet};

use ortres_client::store::Row;
use ortres_shared::agent_awareness::is_pull_request_watch_task;
use serde_json::Value;

use super::strings;
use crate::shell::sidebar::model::{
    Status, SubagentRequest, latest_run, row_status, snoozed_until,
};

/// A final wake can start right after a progress wake, so a wake's completion waits this long.
pub const RELEASED_COMPLETION_GRACE_MS: i64 = 5_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Input,
    Completion,
}

/// What the coordinator watches of one thread.
#[derive(Clone, Debug, PartialEq)]
pub struct Seen {
    pub title: String,
    pub status: Status,
    /// Status and request, or status and run, while the thread needs attention.
    pub attention: Option<String>,
    pub request_id: Option<String>,
    /// The thread is idle and its latest run completed.
    pub settled: bool,
    pub completed_at: Option<i64>,
    /// The latest run answers a background-work progress wake, like a Monitor line.
    pub background_wake: bool,
    pub archived: bool,
    /// The latest run was stopped by the user.
    pub quiet: bool,
    pub snoozed: bool,
}

fn flag(thread: &Row, name: &str) -> bool {
    thread.get(name) == Some(&Value::Bool(true))
}

fn time(at: Option<&str>) -> Option<i64> {
    ortres_shared::date_parse::date_parse(at?)
}

/// `monitorHoldsWakeCompletion`.
fn monitor_holds_wake(thread: &Row) -> bool {
    let tasks = thread
        .get("pendingBackgroundTasks")
        .and_then(Value::as_array);
    flag(thread, "latestRunBackgroundWake")
        && tasks.into_iter().flatten().any(|task| {
            task.get("kind").and_then(Value::as_str) == Some("monitor")
                && !is_pull_request_watch_task(task)
        })
}

pub fn see(thread: &Row, subagent: Option<SubagentRequest>, now_ms: i64) -> Seen {
    let run = latest_run(thread);
    let mut status = row_status(thread, subagent);
    if status == Status::Ready && run.as_ref().is_some_and(|run| run.status == "failed") {
        status = Status::Failed;
    }
    let needs_attention = matches!(
        status,
        Status::Input | Status::Request | Status::Approval | Status::Failed | Status::Limited
    );
    let request_id = needs_attention
        .then(|| thread.get("pendingRuntimeRequest")?.get("id")?.as_str())
        .flatten()
        .map(str::to_owned);
    let attention = needs_attention.then(|| match &request_id {
        Some(id) => format!("{status:?}:{id}"),
        None => format!(
            "{}:{status:?}",
            thread.str("latestRunId").unwrap_or_default()
        ),
    });
    let completed =
        status == Status::Ready && run.as_ref().is_some_and(|run| run.status == "completed");
    let settled = completed && !monitor_holds_wake(thread);
    let completed_at = settled
        .then(|| time(run.as_ref().and_then(|run| run.completed_at)))
        .flatten();
    // A completion that landed during the snooze stays quiet when it is read after the wake.
    let slept_through = completed_at.is_some_and(|completed| {
        time(thread.str("snoozedAt")).is_none_or(|at| completed >= at)
            && time(thread.str("snoozedUntil")).is_some_and(|until| until > completed)
    });
    Seen {
        title: thread.str("title").unwrap_or_default().to_owned(),
        status,
        attention,
        request_id,
        settled,
        completed_at,
        background_wake: flag(thread, "latestRunBackgroundWake"),
        archived: thread.str("archivedAt").is_some(),
        quiet: flag(thread, "latestRunStopRequested"),
        snoozed: slept_through || snoozed_until(thread, subagent, now_ms).is_some(),
    }
}

/// `createThreadNotificationGate`: what is new about a thread since it was last seen.
#[derive(Debug, Default)]
pub struct Gate {
    /// The newest completion already told, or left out on purpose.
    handled: HashMap<String, i64>,
    /// Wake completions waiting out the grace: the completion, and when it is told. No time
    /// while the rows are stale.
    releases: HashMap<String, (i64, Option<i64>)>,
    /// Request keys seen since the thread last stopped needing attention.
    attended: HashMap<String, HashSet<String>>,
}

impl Gate {
    fn attend(&mut self, key: &str, prior: Option<&Seen>, next: &Seen) -> bool {
        let Some(attention) = &next.attention else {
            self.attended.remove(key);
            return false;
        };
        if next.request_id.is_none() {
            return prior.and_then(|prior| prior.attention.as_ref()) != Some(attention);
        }
        self.attended
            .entry(key.to_owned())
            .or_default()
            .insert(attention.clone())
    }

    pub fn observe(
        &mut self,
        key: &str,
        prior: Option<&Seen>,
        next: &Seen,
        now_ms: i64,
    ) -> Option<Kind> {
        let silenced = next.archived || next.quiet || next.snoozed;
        // The grace survives updates that keep the wake's completion; anything else ends it.
        if let Some((at, due)) = self.releases.get_mut(key)
            && Some(*at) == next.completed_at
            && !silenced
        {
            due.get_or_insert(now_ms + RELEASED_COMPLETION_GRACE_MS);
            return None;
        }
        self.releases.remove(key);
        if (prior.is_none() || silenced)
            && let Some(at) = next.completed_at
        {
            let held = self.handled.entry(key.to_owned()).or_insert(at);
            *held = (*held).max(at);
        }
        let fresh = self.attend(key, prior, next);
        if prior.is_none() || next.archived {
            return None;
        }
        if fresh {
            return Some(Kind::Input);
        }
        let at = next.completed_at?;
        if !next.settled || self.handled.get(key).is_some_and(|held| at <= *held) {
            return None;
        }
        if next.background_wake {
            let due = now_ms + RELEASED_COMPLETION_GRACE_MS;
            self.releases.insert(key.to_owned(), (at, Some(due)));
            return None;
        }
        self.handled.insert(key.to_owned(), at);
        Some(Kind::Completion)
    }

    /// The threads whose wake completion has waited long enough.
    pub fn take_due(&mut self, now_ms: i64) -> Vec<String> {
        let due: Vec<(String, i64)> = self
            .releases
            .iter()
            .filter(|(_, (_, due))| due.is_some_and(|due| due <= now_ms))
            .map(|(key, (at, _))| (key.clone(), *at))
            .collect();
        for (key, at) in &due {
            self.releases.remove(key);
            self.handled.insert(key.clone(), *at);
        }
        due.into_iter().map(|(key, _)| key).collect()
    }

    pub fn next_due(&self) -> Option<i64> {
        self.releases.values().filter_map(|(_, due)| *due).min()
    }

    /// Stops the grace while the rows are stale; the next sighting restarts or drops it.
    pub fn pause(&mut self) {
        for (_, due) in self.releases.values_mut() {
            *due = None;
        }
    }

    /// Forgets threads that are no longer listed.
    pub fn retain(&mut self, listed: impl Fn(&str) -> bool) {
        self.handled.retain(|key, _| listed(key));
        self.releases.retain(|key, _| listed(key));
        self.attended.retain(|key, _| listed(key));
    }
}

pub fn alert_title(kind: Kind, status: Status) -> &'static str {
    if kind == Kind::Completion {
        return strings::THREAD_COMPLETED;
    }
    match status {
        Status::Approval => strings::APPROVAL_NEEDED,
        Status::Limited => strings::USAGE_LIMIT_REACHED,
        Status::Failed => strings::THREAD_FAILED,
        Status::Request => strings::GUEST_REQUEST,
        _ => strings::INPUT_NEEDED,
    }
}

/// The `notificationMode` preference asks for system notifications.
pub fn shows_on_desktop(mode: &str) -> bool {
    matches!(mode, "notifications" | "notifications-and-sound")
}

/// `hasNotificationSound`: the mode asks for a chime.
pub fn plays_sound(mode: &str) -> bool {
    matches!(mode, "sound" | "notifications-and-sound")
}

/// The web's name for [`plays_sound`].
pub fn has_notification_sound(mode: &str) -> bool {
    plays_sound(mode)
}

/// `threadNotificationTag`: one short tag per thread, so a newer notification replaces the
/// older one.
pub fn tag(environment_id: &str, thread_id: &str) -> String {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for unit in format!("{environment_id}:{thread_id}").encode_utf16() {
        hash = (hash ^ u64::from(unit)).wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
