//! What a thread row says, read from the shell record. Ported from `presentThreadShell`
//! (`client-runtime/state/models.ts`), `state/threadSettled.ts`, `state/threadShell.ts` and
//! `apps/web/src/components/Sidebar.logic.ts`.

use std::collections::{HashMap, HashSet};

use ortres_client::store::Row;
use ortres_client::thread_sort::{
    LatestRunTimes, SettledThreadTimestampInput, ThreadSortInput, resolve_settled_thread_timestamp,
    resolve_thread_activity_timestamp, to_sortable_timestamp,
};
use ortres_shared::agent_awareness::background_work_holds_completion;
use serde_json::Value;

const TEAM_SESSION_THREAD_TAG: &str = "agents-team-session";

/// `SidebarThreadStatus`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Approval,
    Input,
    Request,
    Preparing,
    Working,
    Waiting,
    Failed,
    Limited,
    Ready,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Pinned,
    Active,
    Snoozed,
    Settled,
}

/// `PendingSubagentRequest`, without the user-only mark the list does not show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubagentRequest {
    Approval,
    UserInput,
}

pub fn field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key)?.as_str()
}

fn time(value: Option<&str>) -> Option<i64> {
    to_sortable_timestamp(value)
}

fn lineage<'a>(thread: &'a Row, key: &str) -> Option<&'a Value> {
    thread.get("lineage")?.get(key)
}

fn relationship(thread: &Row) -> Option<&str> {
    lineage(thread, "relationshipToParent")?.as_str()
}

fn parent_id(thread: &Row) -> Option<&str> {
    lineage(thread, "parentThreadId")?.as_str()
}

fn side_chat(thread: &Row) -> bool {
    lineage(thread, "sideChat") == Some(&Value::Bool(true))
}

/// `isListedSidebarThreadShell`.
pub fn is_listed(thread: &Row) -> bool {
    relationship(thread) != Some("subagent")
        && !side_chat(thread)
        && lineage(thread, "workflowStep") != Some(&Value::Bool(true))
        && thread.str("archivedAt").is_none()
        && !tags(thread).any(|tag| tag == TEAM_SESSION_THREAD_TAG)
}

pub fn tags(thread: &Row) -> impl Iterator<Item = &str> {
    thread
        .get("tags")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

fn request_kind(thread: &Row) -> Option<&str> {
    thread.get("pendingRuntimeRequest")?.get("kind")?.as_str()
}

fn run_status(thread: &Row) -> Option<&str> {
    thread.str("status")
}

fn is_child_run_live(thread: &Row) -> bool {
    match thread.get("activityRunStatus") {
        Some(status) => !status.is_null(),
        None => matches!(
            run_status(thread),
            Some("preparing" | "starting" | "running" | "waiting")
        ),
    }
}

fn asked(kind: &str) -> SubagentRequest {
    if kind == "user_input" {
        SubagentRequest::UserInput
    } else {
        SubagentRequest::Approval
    }
}

/// `pendingSubagentRequestsByThread`: the threads to flag for what a subagent or side chat
/// below them asks.
pub fn subagent_requests(threads: &[Row]) -> HashMap<&str, SubagentRequest> {
    let by_id: HashMap<&str, &Row> = threads.iter().map(|thread| (thread.id(), thread)).collect();
    let mut requests = HashMap::new();
    for child in threads {
        let Some(kind) = request_kind(child).filter(|kind| *kind != "auth_refresh") else {
            continue;
        };
        if side_chat(child) {
            if let Some(parent) = parent_id(child)
                && requests.get(parent) != Some(&SubagentRequest::Approval)
            {
                requests.insert(parent, asked(kind));
            }
            continue;
        }
        // The coordinator answers child questions; approvals need the user.
        if relationship(child) != Some("subagent")
            || child.str("creationSource") == Some("provider")
            || !is_child_run_live(child)
            || kind == "user_input"
        {
            continue;
        }
        let mut seen = HashSet::from([child.id()]);
        let mut next = parent_id(child);
        while let Some(id) = next.filter(|id| seen.insert(id)) {
            requests.insert(id, SubagentRequest::Approval);
            next = by_id
                .get(id)
                .filter(|parent| relationship(parent) == Some("subagent") || side_chat(parent))
                .and_then(|parent| parent_id(parent));
        }
    }
    requests
}

/// `childThreadInputsAtom`, narrowed to approvals: the descendants of `parent` whose approval
/// the user answers from it, as (id, title).
pub fn children_asking_approval<'a>(
    threads: &'a [Row],
    environment_id: &str,
    parent: &str,
) -> Vec<(&'a str, &'a str)> {
    let mut children: HashMap<&str, Vec<&'a Row>> = HashMap::new();
    for thread in threads {
        let by_lineage = parent_id(thread)
            .filter(|_| relationship(thread) == Some("subagent") || side_chat(thread));
        // A task delegated to a linked environment is a child too.
        let delegated = || {
            let from = thread.get("delegatedFrom")?;
            (from.get("environmentId")?.as_str()? == environment_id)
                .then(|| from.get("threadId")?.as_str())?
        };
        if let Some(parent) = by_lineage.or_else(delegated) {
            children.entry(parent).or_default().push(thread);
        }
    }
    let mut seen = HashSet::from([parent]);
    let mut pending = vec![parent];
    let mut asking = Vec::new();
    let mut next = 0;
    while let Some(&parent) = pending.get(next) {
        next += 1;
        for &child in children.get(parent).into_iter().flatten() {
            if !seen.insert(child.id()) {
                continue;
            }
            pending.push(child.id());
            let approval = request_kind(child)
                .is_some_and(|kind| !matches!(kind, "user_input" | "auth_refresh"));
            let from_subagent = (relationship(child) == Some("subagent")
                || child
                    .get("delegatedFrom")
                    .is_some_and(|from| !from.is_null()))
                && child.str("creationSource") != Some("provider")
                && is_child_run_live(child);
            if approval && (side_chat(child) || from_subagent) {
                asking.push((child.id(), child.str("title").unwrap_or_default()));
            }
        }
    }
    asking
}

struct Runtime<'a> {
    status: &'a str,
}

/// `shellRuntime`.
fn runtime(thread: &Row) -> Option<Runtime<'_>> {
    let tasks = thread
        .get("pendingBackgroundTasks")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let parked = background_work_holds_completion(tasks) && run_status(thread) != Some("failed");
    if thread.str("latestRunId").is_none() && !parked {
        return None;
    }
    let status = if parked {
        "idle"
    } else {
        thread
            .str("activityRunStatus")
            .or_else(|| run_status(thread))
            .unwrap_or_default()
    };
    Some(Runtime { status })
}

/// `latestRun`, the fields read here.
pub struct LatestRun<'a> {
    status: &'a str,
    requested_at: Option<&'a str>,
    started_at: Option<&'a str>,
    completed_at: Option<&'a str>,
}

pub fn latest_run(thread: &Row) -> Option<LatestRun<'_>> {
    thread.str("latestRunId")?;
    let status = match run_status(thread).unwrap_or_default() {
        "idle" => "completed",
        status => status,
    };
    let completed_at = match thread.get("latestRunCompletedAt") {
        Some(at) => at.as_str(),
        None if matches!(
            status,
            "completed" | "interrupted" | "failed" | "cancelled" | "rolled_back"
        ) =>
        {
            thread.str("updatedAt")
        }
        None => None,
    };
    Some(LatestRun {
        status,
        requested_at: thread.str("latestRunRequestedAt"),
        started_at: thread.str("latestRunStartedAt"),
        completed_at,
    })
}

fn has_unseen_run_failure(thread: &Row, run: &LatestRun<'_>) -> bool {
    let Some(visited) = thread.str("lastVisitedAt") else {
        return true;
    };
    let failed_at = run.completed_at.or(run.started_at).or(run.requested_at);
    match (time(failed_at), time(Some(visited))) {
        (Some(failed), Some(visited)) => failed > visited,
        _ => true,
    }
}

/// `hasUnseenCompletion`.
pub fn has_unseen_completion(thread: &Row) -> bool {
    let Some(run) = latest_run(thread) else {
        return false;
    };
    if matches!(run.status, "interrupted" | "cancelled") {
        return false;
    }
    let Some(completed) = time(run.completed_at) else {
        return false;
    };
    match thread.str("lastVisitedAt") {
        Some(visited) => time(Some(visited)).is_none_or(|visited| completed > visited),
        None => false,
    }
}

fn pending_approval(thread: &Row, subagent: Option<SubagentRequest>) -> bool {
    request_kind(thread).is_some_and(|kind| !matches!(kind, "user_input" | "auth_refresh"))
        || subagent == Some(SubagentRequest::Approval)
}

fn guest_messages(thread: &Row) -> bool {
    thread
        .get("pendingGuestMessageCount")
        .and_then(Value::as_u64)
        .is_some_and(|count| count > 0)
}

/// `QUEUED_TURN_START_GRACE_MS`.
const QUEUED_TURN_START_GRACE_MS: i64 = 2 * 60 * 1_000;

/// `hasQueuedTurnStart`: a message sent but not yet running.
fn has_queued_turn_start(thread: &Row, now_ms: i64) -> bool {
    if runtime(thread)
        .is_some_and(|runtime| matches!(runtime.status, "preparing" | "queued" | "starting"))
    {
        return true;
    }
    let Some(sent) = time(thread.str("latestUserMessageAt")) else {
        return false;
    };
    if (now_ms - sent).abs() > QUEUED_TURN_START_GRACE_MS {
        return false;
    }
    latest_run(thread).is_none_or(|run| {
        [run.requested_at, run.started_at, run.completed_at]
            .into_iter()
            .all(|at| at.is_none() || time(at).is_some_and(|at| at < sent))
    })
}

/// `canSnooze`: nothing that would wake the thread at once.
pub fn can_snooze(thread: &Row, subagent: Option<SubagentRequest>, now_ms: i64) -> bool {
    request_kind(thread).is_none_or(|kind| kind == "user_input")
        && subagent.is_none()
        && !guest_messages(thread)
        && !has_queued_turn_start(thread, now_ms)
}

/// A run has finished, so there is something to mark unread.
pub fn has_completed_run(thread: &Row) -> bool {
    latest_run(thread).is_some_and(|run| run.completed_at.is_some())
}

/// `resolveSidebarRowStatus`: a failure the user has seen reads as ready.
pub fn row_status(thread: &Row, subagent: Option<SubagentRequest>) -> Status {
    if pending_approval(thread, subagent) {
        return Status::Approval;
    }
    if request_kind(thread) == Some("user_input") || subagent == Some(SubagentRequest::UserInput) {
        return Status::Input;
    }
    if guest_messages(thread) {
        return Status::Request;
    }
    let Some(runtime) = runtime(thread) else {
        return Status::Ready;
    };
    let blocked = thread.get("blockedOnThreadWait") == Some(&Value::Bool(true));
    match runtime.status {
        "running" if blocked => Status::Waiting,
        "preparing" => Status::Preparing,
        "queued" | "starting" | "running" | "waiting" => Status::Working,
        "idle" => Status::Waiting,
        "failed" => {
            let status = if thread.str("lastErrorClass") == Some("usage_limit") {
                Status::Limited
            } else {
                Status::Failed
            };
            match latest_run(thread) {
                Some(run) if run.status == "failed" && !has_unseen_run_failure(thread, &run) => {
                    Status::Ready
                }
                _ => status,
            }
        }
        _ => Status::Ready,
    }
}

/// `threadRuntimeCanArchive`.
pub fn can_archive(thread: &Row) -> bool {
    match runtime(thread) {
        Some(runtime) if runtime.status == "queued" => thread.str("activeRunId").is_none(),
        Some(runtime) => !matches!(runtime.status, "preparing" | "starting" | "running"),
        None => true,
    }
}

/// `failureEdgeAt`: `None` when the thread has not failed.
fn failure_edge(thread: &Row) -> Option<Option<&str>> {
    if runtime(thread)?.status != "failed" {
        return None;
    }
    Some(match latest_run(thread) {
        Some(run) if run.status == "failed" => run.completed_at,
        _ => thread.str("updatedAt"),
    })
}

fn question_at(thread: &Row) -> Option<&str> {
    let request = thread.get("pendingRuntimeRequest")?;
    (field(request, "kind") == Some("user_input")).then(|| field(request, "createdAt"))?
}

/// `threadRaisedHandWhileSnoozed`.
fn raised_hand(thread: &Row, subagent: Option<SubagentRequest>) -> bool {
    if pending_approval(thread, None)
        || request_kind(thread).is_some_and(|kind| kind != "user_input")
    {
        return true;
    }
    let snoozed_at = thread.str("snoozedAt");
    if request_kind(thread) == Some("user_input") {
        let asked_before = matches!(
            (time(question_at(thread)), time(snoozed_at)),
            (Some(asked), Some(snoozed)) if asked <= snoozed
        );
        if !asked_before {
            return true;
        }
    }
    if subagent.is_some() || guest_messages(thread) {
        return true;
    }
    failure_edge(thread).is_some_and(|failed| {
        snoozed_at.is_none()
            || matches!((time(failed), time(snoozed_at)), (Some(failed), Some(at)) if failed > at)
    })
}

/// `effectiveSnoozed`: the wake time while the thread still sleeps.
pub fn snoozed_until(thread: &Row, subagent: Option<SubagentRequest>, now_ms: i64) -> Option<i64> {
    let wake = time(thread.str("snoozedUntil"))?;
    (wake > now_ms && !raised_hand(thread, subagent)).then_some(wake)
}

/// `threadWokeAt`.
fn woke_at(thread: &Row, subagent: Option<SubagentRequest>, now_ms: i64) -> Option<i64> {
    let wake = time(thread.str("snoozedUntil"))?;
    if !raised_hand(thread, subagent) {
        return (wake <= now_ms).then_some(wake);
    }
    let snoozed = time(thread.str("snoozedAt"));
    let failed = failure_edge(thread)
        .and_then(time)
        .filter(|failed| snoozed.is_none_or(|snoozed| *failed > snoozed));
    let asked =
        time(question_at(thread)).filter(|asked| snoozed.is_some_and(|snoozed| *asked > snoozed));
    match (failed, asked) {
        (Some(failed), asked) if asked.is_none_or(|asked| failed >= asked) => Some(failed),
        (_, Some(asked)) => Some(asked),
        _ => time(thread.str("updatedAt")).or(snoozed),
    }
}

/// `isWoke` in `SidebarThreadRow`.
pub fn is_woke(thread: &Row, subagent: Option<SubagentRequest>, now_ms: i64) -> bool {
    thread.str("settledOverride") != Some("settled")
        && woke_at(thread, subagent, now_ms).is_some_and(|woke| {
            time(thread.str("lastVisitedAt")).is_none_or(|visited| visited < woke)
        })
}

pub fn timestamp_input(thread: &Row) -> SettledThreadTimestampInput {
    let owned = |value: Option<&str>| value.map(str::to_owned);
    SettledThreadTimestampInput {
        id: thread.id().to_owned(),
        settled_at: owned(thread.str("settledAt")),
        latest_user_message_at: owned(thread.str("latestUserMessageAt")),
        latest_run: latest_run(thread).map(|run| LatestRunTimes {
            requested_at: owned(run.requested_at),
            started_at: owned(run.started_at),
            completed_at: owned(run.completed_at),
        }),
        updated_at: thread.str("updatedAt").unwrap_or_default().to_owned(),
    }
}

/// The time a row shows: when a settled thread settled, else its latest activity.
pub fn activity_ms(input: &SettledThreadTimestampInput, settled: bool) -> Option<i64> {
    let at = if settled {
        resolve_settled_thread_timestamp(input)
    } else {
        resolve_thread_activity_timestamp(input)
    };
    time(at.as_deref())
}

pub fn sort_input(thread: &Row) -> ThreadSortInput {
    let owned = |key: &str| thread.str(key).map(str::to_owned);
    ThreadSortInput {
        id: thread.id().to_owned(),
        created_at: owned("createdAt").unwrap_or_default(),
        updated_at: owned("updatedAt").unwrap_or_default(),
        latest_user_message_at: owned("latestUserMessageAt"),
        latest_user_authored_message_at: thread
            .get("latestUserAuthoredMessageAt")
            .map(|at| at.as_str().map(str::to_owned)),
        messages: Vec::new(),
    }
}

/// The key `sortWorkingThreadsBySend` orders by: the newest of creation and the user's send.
pub fn send_ms(thread: &Row) -> i64 {
    let sent = match thread.get("latestUserAuthoredMessageAt") {
        Some(at) => at.as_str(),
        None => latest_run(thread).and_then(|run| run.requested_at),
    };
    time(thread.str("createdAt"))
        .unwrap_or(0)
        .max(time(sent).unwrap_or(0))
}
