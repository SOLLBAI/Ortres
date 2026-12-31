//! Which threads belong to a thread and how they are listed (`threadRelationships.ts`,
//! `ThreadRelationshipsControl.tsx`), and what an automation's line says.

use ortres_client::store::{Row, ThreadProjection};
use ortres_client::thread_workflows::{latest_run, provider_session, run_status};
use serde_json::Value;

use super::strings;
use crate::screens::thread::panel::details::usage_rules::ms;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Fork,
    Subagent,
    Transfer,
}

#[derive(Clone, Debug, PartialEq)]
struct Edge {
    source: String,
    target: String,
    kind: Kind,
    status: Option<String>,
}

/// One thread beside the open one.
#[derive(Clone, Debug, PartialEq)]
pub struct Related {
    pub thread_id: String,
    pub kind: Kind,
    /// The open thread came from it.
    pub is_parent: bool,
    pub side_chat: bool,
    pub status: Option<String>,
    pub title: Option<String>,
    /// The task that this thread works on, when the open thread gave it.
    pub agent: Option<Row>,
    created_at: Option<i64>,
    outgoing: bool,
}

/// `lineage.parentThreadId`, or the thread whose run this one was forked from.
fn parent_of(thread: &Row) -> Option<&str> {
    let forked = thread.get("forkedFrom");
    if let Some(forked) = forked.filter(|forked| forked["type"] == "run") {
        return forked["threadId"].as_str();
    }
    lineage(thread, "parentThreadId")?.as_str()
}

fn lineage<'a>(thread: &'a Row, key: &str) -> Option<&'a Value> {
    thread.get("lineage")?.get(key)
}

fn status_of(thread: &Row) -> Option<&str> {
    thread
        .str("activityRunStatus")
        .or_else(|| thread.str("status"))
}

pub fn is_active(status: Option<&str>) -> bool {
    matches!(status, Some("pending" | "running" | "waiting"))
}

/// `isFinishedAgentStatus`
pub fn is_finished(status: Option<&str>) -> bool {
    matches!(
        status,
        Some("completed" | "failed" | "error" | "cancelled" | "interrupted" | "idle")
    )
}

pub fn is_failed(status: Option<&str>) -> bool {
    matches!(status, Some("failed" | "error"))
}

/// The links of `thread_id` with other threads.
fn edges(threads: &[Row], own: Option<&ThreadProjection>, thread_id: &str) -> Vec<Edge> {
    let mut edges: Vec<Edge> = Vec::new();
    let mut add = |mut edge: Edge| {
        if edge.source != thread_id && edge.target != thread_id {
            return;
        }
        if edge.kind == Kind::Subagent && edge.status.as_deref() == Some("rolled_back") {
            edge.status = Some("interrupted".to_owned());
        }
        let same = |held: &&mut Edge| {
            (&held.source, &held.target, held.kind) == (&edge.source, &edge.target, edge.kind)
        };
        match edges.iter_mut().find(same) {
            Some(held) => *held = edge,
            None => edges.push(edge),
        }
    };
    let listed = |id: &str| threads.iter().find(|thread| thread.id() == id);
    let unlisted = own
        .map(|own| &own.thread)
        .filter(|own| listed(own.id()).is_none());
    for thread in threads.iter().chain(unlisted) {
        let parent = parent_of(thread);
        let Some(parent) = parent.filter(|id| *id == thread_id || thread.id() == thread_id) else {
            continue;
        };
        let is_own = unlisted.is_some_and(|own| own.is(thread));
        let relationship = lineage(thread, "relationshipToParent").and_then(Value::as_str);
        add(Edge {
            source: parent.to_owned(),
            target: thread.id().to_owned(),
            kind: if relationship == Some("subagent") {
                Kind::Subagent
            } else {
                Kind::Fork
            },
            status: status_of(thread).filter(|_| !is_own).map(str::to_owned),
        });
    }
    let Some(own) = own else {
        return edges;
    };
    for agent in own.subagents.iter() {
        let Some(child) = agent.str("childThreadId") else {
            continue;
        };
        let thread = listed(child);
        let live = thread.and_then(|thread| thread.str("activityRunStatus"));
        // A child that ran again after its task says more than the finished task.
        let later = thread
            .filter(|thread| thread.str("latestRunId").is_some() && !is_active(agent.str("status")))
            .map(|thread| thread.str("status"));
        let status = live.or(later.unwrap_or_else(|| agent.str("status")));
        add(Edge {
            source: own.thread.id().to_owned(),
            target: child.to_owned(),
            kind: Kind::Subagent,
            status: status.map(str::to_owned),
        });
    }
    for transfer in own.context_transfers.iter() {
        let ends = transfer
            .str("sourceThreadId")
            .zip(transfer.str("targetThreadId"));
        if let Some((source, target)) = ends.filter(|(source, target)| source != target) {
            add(Edge {
                source: source.to_owned(),
                target: target.to_owned(),
                kind: Kind::Transfer,
                status: transfer.str("status").map(str::to_owned),
            });
        }
    }
    edges
}

/// The threads one step from `thread_id`: its parent, where it can merge back to, then the
/// newest first (`immediateThreadRelationships`, `orderWebThreadLineageRows`).
pub fn related(threads: &[Row], own: Option<&ThreadProjection>, thread_id: &str) -> Vec<Related> {
    let mut rows: Vec<Related> = Vec::new();
    for edge in edges(threads, own, thread_id) {
        let outgoing = edge.source == thread_id;
        let other = if outgoing {
            &edge.target
        } else if edge.target == thread_id {
            &edge.source
        } else {
            continue;
        };
        if rows.iter().any(|row| row.thread_id == *other) {
            continue;
        }
        let thread = threads.iter().find(|thread| thread.id() == other);
        let is_parent = edge.kind != Kind::Transfer && !outgoing;
        let agent = own.filter(|_| edge.kind == Kind::Subagent && !is_parent);
        let agent = agent.and_then(|own| {
            let mut agents = own.subagents.iter();
            agents.find(|agent| agent.str("childThreadId") == Some(other.as_str()))
        });
        let side_chat = thread.and_then(|thread| lineage(thread, "sideChat"));
        let status = if is_parent {
            thread.and_then(status_of).map(str::to_owned)
        } else {
            edge.status.clone()
        };
        rows.push(Related {
            thread_id: other.clone(),
            kind: edge.kind,
            is_parent,
            side_chat: !is_parent && side_chat == Some(&Value::Bool(true)),
            status,
            title: thread
                .and_then(|thread| thread.str("title"))
                .or_else(|| agent?.str("title"))
                .map(str::to_owned),
            agent: agent.cloned(),
            created_at: thread.and_then(|thread| ms(thread.str("createdAt"))),
            outgoing,
        });
    }
    let target = own.and_then(|own| merge_target(&own.thread));
    rows.sort_by(|left, right| {
        let rank = |row: &Related| match row {
            row if row.is_parent => 0,
            row if Some(row.thread_id.as_str()) == target => 1,
            _ => 2,
        };
        let newest = |row: &Related| std::cmp::Reverse(row.created_at);
        (rank(left), newest(left), &left.thread_id).cmp(&(
            rank(right),
            newest(right),
            &right.thread_id,
        ))
    });
    rows
}

/// `resolveMergeBackTargetThreadId`
pub fn merge_target(thread: &Row) -> Option<&str> {
    let relationship = lineage(thread, "relationshipToParent").and_then(Value::as_str);
    parent_of(thread).filter(|_| relationship == Some("fork"))
}

/// `resolveLatestMergeBackRun`: a waiting run has finished and only saves its checkpoint.
pub fn merge_run(own: &ThreadProjection) -> Option<&Row> {
    let done = |run: &&Row| matches!(run_status(run), "waiting" | "completed");
    let latest = latest_run(own.runs.iter().filter(done))?;
    let ordinal = |run: &Row| run.get("ordinal").and_then(Value::as_i64);
    let is_newer = |run: &Row| {
        ordinal(run) > ordinal(latest)
            && matches!(run_status(run), "preparing" | "starting" | "running")
    };
    (!own.runs.iter().any(is_newer)).then_some(latest)
}

/// `canDetachThreadProviderSession`
pub fn can_detach(own: &ThreadProjection) -> bool {
    let active = ortres_client::thread_workflows::active_run(own);
    let session = provider_session(own, active);
    session.is_some_and(|session| !matches!(session.str("status"), Some("stopped" | "error")))
}

/// Whether the user can end this task alone. Only some agents take a stop for one of their own.
pub fn can_stop(agent: &Row) -> bool {
    if agent.str("startedAt").is_none() || !is_active(agent.str("status")) {
        return false;
    }
    match agent.str("origin") {
        Some("app_owned") => true,
        Some("provider_native") => {
            let task = agent.get("nativeTaskRef").unwrap_or(&Value::Null);
            agent.str("driver") == Some("claudeAgent")
                && agent.str("runId").is_some()
                && task["strength"] == "strong"
                && task["nativeId"].is_string()
        }
        _ => false,
    }
}

/// `currentSubagent`: a finished task whose thread works again shows that newer work.
pub fn timing(agent: &Row, child: Option<&Row>) -> (Option<String>, Option<i64>, Option<i64>) {
    let own = || {
        (
            agent.str("status").map(str::to_owned),
            ms(agent.str("startedAt")),
            ms(agent.str("completedAt")),
        )
    };
    let Some(child) = child.filter(|_| !is_active(agent.str("status"))) else {
        return own();
    };
    let live = child
        .str("activityRunStatus")
        .or_else(|| child.str("status").filter(|status| *status == "queued"));
    let ended = ["completedAt", "startedAt", "updatedAt"];
    let ended = ended.iter().find_map(|key| ms(agent.str(key)));
    let newer = ms(child.str("latestRunRequestedAt")).is_some_and(|at| Some(at) > ended);
    if live.is_none() && !newer {
        return own();
    }
    let status = match live.or_else(|| child.str("status")) {
        Some("preparing" | "starting" | "queued") => Some("pending"),
        Some("rolled_back") => Some("interrupted"),
        status => status,
    };
    let started = if live.is_some() {
        child.str("activityRunStartedAt")
    } else {
        child.str("latestRunStartedAt")
    };
    let completed = child.str("latestRunCompletedAt").filter(|_| live.is_none());
    (status.map(str::to_owned), ms(started), ms(completed))
}

/// `deriveSubagentElapsedMs` with `formatCompactElapsedSeconds`
pub fn elapsed(
    status: Option<&str>,
    started: Option<i64>,
    completed: Option<i64>,
    now: i64,
) -> Option<String> {
    let end = if is_active(status) { now } else { completed? };
    let seconds = (end - started?).max(0) / 1000;
    let minutes = seconds / 60;
    Some(match minutes {
        0 => format!("{seconds}s"),
        1..60 => format!("{minutes}m"),
        60..600 => format!("{}h", (minutes / 6) as f64 / 10.),
        _ => format!("{}h", minutes / 60),
    })
}

/// `threadRelationshipStatusLabel`
pub fn status_label(status: Option<&str>) -> &'static str {
    match status {
        Some("preparing" | "starting") => "Starting",
        Some("running" | "in_progress") => "Running",
        Some("pending" | "queued") => "Queued",
        Some("waiting" | "blocked") => "Waiting",
        Some("completed") => "Done",
        Some("failed" | "error") => "Failed",
        Some("cancelled" | "interrupted") => "Stopped",
        Some("rolled_back") => "Reverted",
        Some("resolved_native") => "Resolved (native)",
        Some("resolved_portable") => "Resolved (portable)",
        Some("consumed") => "Consumed",
        Some("superseded") => "Superseded",
        Some("idle") => "Idle",
        _ => "Unknown",
    }
}

/// `relationshipHint`
pub fn hint(row: &Related) -> &'static str {
    match row.kind {
        _ if row.side_chat => strings::OPEN_SIDE_CHAT,
        Kind::Transfer => strings::OPEN_TRANSFER,
        Kind::Subagent if row.outgoing => strings::OPEN_SUBAGENT,
        Kind::Subagent => strings::OPEN_PARENT_AGENT,
        Kind::Fork if row.outgoing => strings::OPEN_FORK,
        Kind::Fork => strings::OPEN_PARENT,
    }
}

/// `formatSubagentDisplayTitle`: `/root/ui/fix_login` reads "Fix Login".
pub fn agent_title(title: &str) -> String {
    const PREFIX: &str = "subagent:";
    let shown = match title.get(..PREFIX.len()) {
        Some(start) if start.eq_ignore_ascii_case(PREFIX) => {
            title.get(PREFIX.len()..).unwrap_or_default().trim_start()
        }
        _ => title,
    };
    let Some(path) = shown.strip_prefix("/root/") else {
        return shown.to_owned();
    };
    let name = path.strip_suffix('/').unwrap_or(path).rsplit('/').next();
    let words = name.unwrap_or_default().split(['_', ' ', '\t']);
    let words: Vec<String> = words
        .filter(|word| !word.is_empty())
        .map(|word| {
            let mut letters = word.chars();
            let first = letters
                .next()
                .map(|letter| letter.to_uppercase().to_string());
            first.unwrap_or_default() + letters.as_str()
        })
        .collect();
    if words.is_empty() {
        shown.to_owned()
    } else {
        words.join(" ")
    }
}

fn time_of_day(time: &str, twelve_hour: bool) -> String {
    let parts = time.split_once(':');
    let parts = parts
        .and_then(|(hour, minute)| Some((hour.parse::<u32>().ok()?, minute.parse::<u32>().ok()?)));
    match parts {
        Some((hour, minute)) if twelve_hour => {
            let half = if hour < 12 { "AM" } else { "PM" };
            format!("{}:{minute:02} {half}", (hour + 11) % 12 + 1)
        }
        _ => time.to_owned(),
    }
}

/// `scheduleLabel`
fn schedule_label(schedule: &Value, now: i64, twelve_hour: bool) -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    match schedule["type"].as_str() {
        Some("webhook") => return "On webhook".to_owned(),
        Some("once") => {
            let at = ms(schedule["runAt"].as_str()).unwrap_or_default();
            let time = crate::screens::thread::panel::details::usage_rules::upcoming;
            return format!("Once, {}", time(at, now, twelve_hour));
        }
        Some("interval") => {
            let seconds = schedule["everyMs"].as_f64().unwrap_or_default() / 1000.;
            return if seconds % 60. == 0. {
                format!("Every {} min", seconds / 60.)
            } else {
                format!("Every {} sec", seconds.round())
            };
        }
        _ => {}
    }
    let time = time_of_day(
        schedule["timeOfDay"].as_str().unwrap_or_default(),
        twelve_hour,
    );
    let days: Vec<usize> = schedule["weekdays"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|day| usize::try_from(day.as_u64()?).ok())
        .collect();
    if days.is_empty() {
        format!("Daily at {time}")
    } else if days.len() == 5 && days.iter().all(|day| (1..=5).contains(day)) {
        format!("Weekdays at {time}")
    } else {
        let names = days.iter().filter_map(|day| DAYS.get(*day).copied());
        format!("{} at {time}", names.collect::<Vec<_>>().join(", "))
    }
}

/// `relativeLabel` of a run that is still to come.
fn relative(at: i64, now: i64) -> String {
    let minutes = (at - now).max(0) as u64;
    let minutes = minutes.div_ceil(60_000);
    let hours = (minutes as f64 / 60.).round();
    let fill = |text: &str, count: f64| text.replace("{count}", &count.to_string());
    if minutes < 2 {
        strings::UNDER_A_MINUTE.to_owned()
    } else if minutes < 60 {
        fill(strings::IN_MINUTES, minutes as f64)
    } else if hours < 24. {
        fill(strings::IN_HOURS, hours)
    } else {
        fill(strings::IN_DAYS, (hours / 24.).round())
    }
}

/// `taskScheduleLine`
pub fn schedule_line(task: &Value, now: i64, twelve_hour: bool) -> String {
    let label = schedule_label(&task["schedule"], now, twelve_hour);
    let next = ms(task["nextRunAt"].as_str());
    let state = if let Some(blocked) = task["blockedByPolicy"].as_str() {
        blocked.to_owned()
    } else if task["enabled"] != Value::Bool(true) {
        strings::PAUSED.to_owned()
    } else if let Some(at) = next {
        strings::NEXT.replace("{time}", &relative(at, now))
    } else {
        return label;
    };
    format!("{label} · {state}")
}
