//! What happens when a member's run stops before it finishes (`stoppedRecovery.ts`): the member is
//! told to continue, its session is compacted or replaced, it moves to a backup model, or the run
//! waits for the user's Continue.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::json;

use super::stamp::Stamp;
use super::state::{
    Agent, BackupFrom, Group, Interrupted, Reply, Request, State, Worktree, model_key, model_key_of,
};
use super::text::{join_parts, utf16_len};
use super::words::msg;
use crate::js_text::js_trim;

/// The provider error that ended a run.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunFailure {
    pub class: String,
    pub message: String,
    pub code: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RecoveryStep {
    /// With a wait, the turn goes out only after it (a provider out of capacity).
    Continue { wait_ms: Option<i64> },
    /// Sends `/compact` to the session, then tells the member to continue.
    Compact,
    /// Starts a new session on the same model, with the task and the work so far.
    Fresh,
    Switch {
        instance_id: String,
        label: String,
        model: String,
        /// A different harness cannot pick up the old session.
        new_session: bool,
    },
}

pub const NO_REPORT: &str = "no_report";
/// The status a member is told to continue with after its session was compacted.
pub const COMPACTED: &str = "compacted";
pub const COMPACT_COMMAND: &str = "/compact";
pub const CUT_OFF: &str = "cut off";
pub const NOT_PUSHED: &str = "not pushed";
const CAPACITY_WAITS_MS: [i64; 3] = [20_000, 45_000, 90_000];
/// A team that decides alone sits a busy provider out, about an hour in all, before the work moves
/// on: the other members mostly run on the same provider.
const PATIENT_WAITS_MS: [i64; 8] = [
    20_000, 45_000, 90_000, 180_000, 300_000, 600_000, 900_000, 1_200_000,
];
const MAX_PROCESS_LOSS_CONTINUES: u64 = 5;
const NEXT_STEP_MAX_LENGTH: usize = 400;

type Pattern = LazyLock<Option<Regex>>;

macro_rules! patterns {
    ($($name:ident = $pattern:literal;)+) => {
        $(static $name: Pattern = LazyLock::new(|| Regex::new($pattern).ok());)+

        #[cfg(test)]
        pub(super) const PATTERNS: &[&Pattern] = &[$(&$name),+];
    };
}

patterns! {
    CONTEXT_OVERFLOW = r"(?i)context[ _-]?(?:length|window|limit)|maximum context|too many tokens|prompt is too long|input is too long|token limit|exceeds? (?:the )?(?:max|maximum)[^.]{0,40}tokens|request too large";
    OUT_OF_CAPACITY = r"(?i)capacity (?:is )?exhausted|no (?:available )?capacity|over ?capacity|overloaded|rate[ _-]?limit|too many requests|(?-u:\b)(?:429|529)(?-u:\b)|service (?:is )?unavailable|temporarily unavailable|server is busy|try again later";
    ACCESS_BLOCKED = r"(?i)blocked by a (?:gateway|proxy|firewall)|(?-u:\b)403(?-u:\b)|(?-u:\b)forbidden(?-u:\b)|access denied|request (?:was )?blocked|self[ -]signed certificate|certificate (?:has expired|is not trusted)|unable to (?:get|verify) (?:local issuer|the first) certificate|(?-u:\b)ECONNRESET(?-u:\b)|(?-u:\b)ECONNREFUSED(?-u:\b)|(?-u:\b)ETIMEDOUT(?-u:\b)|(?-u:\b)ENOTFOUND(?-u:\b)|socket hang up";
    OUT_OF_BALANCE = r"(?i)insufficient[ _](?:account[ _])?(?:balance|credits?|funds|quota)|(?:out of|not enough|no (?:more|remaining)) (?:credits?|balance|funds)|credit balance is too low|payment required|(?-u:\b)402(?-u:\b)";
    UNEXPLAINED = r"(?i)unexpected error|unknown error|something went wrong|internal (?:server )?error[.!]?$|provider returned error[.!]?$";
    REQUEST_ID = r"(?i)\(?\s*request[_ -]?id\s*[:=]?\s*[A-Za-z0-9_-]+\s*\)?";
    SPACES = r"\s+";
    RAW_TOOL_CALL = r"(?i)</?tool_call>|<parameter=|<function=|</?invoke(?-u:\b)|<\|tool_call|<tool_use>";
    NEXT_STEP_ONLY = r"(?i)^(?:i'll|i will|i'm going to|let me|let's|now(?:,)? (?:i'll|let me)|next(?:,)? i'll|first(?:,)? i'll|running|checking|tôi sẽ|để tôi)(?-u:\b)";
    ASKS_TO_PUSH = r"(?i)(?-u:\b)push(?-u:\b)|đẩy lên";
    SAYS_PUSHED = r"(?i)(?-u:\b)push(?:ed|ing)?(?-u:\b)|đã đẩy";
    NOTHING_TO_PUSH = r"(?i)(?-u:\b)no (?:new )?(?:changes|commits?)(?-u:\b)|(?-u:\b)nothing (?:new )?to (?:commit|push)(?-u:\b)|(?-u:\b)head (?:is )?unchanged(?-u:\b)|(?-u:\b)re-?ran(?-u:\b)|(?-u:\b)rerun(?-u:\b)|(?-u:\b)already (?:green|up to date|in sync)(?-u:\b)|không có thay đổi";
}

fn hits(pattern: &Pattern, text: &str) -> bool {
    pattern
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(text))
}

fn replaced(pattern: &Pattern, text: &str, with: &str) -> String {
    match pattern.as_ref() {
        Some(pattern) => pattern.replace_all(text, with).into_owned(),
        None => text.to_owned(),
    }
}

impl RunFailure {
    /// A handed-out task whose member ended its turns without writing or sending anything.
    pub fn no_report(name: &str) -> Self {
        Self {
            class: NO_REPORT.into(),
            message: format!(
                "{name} ended its turn without writing anything, so nobody knows what it did"
            ),
            code: None,
        }
    }

    pub fn is_no_report(&self) -> bool {
        self.class == NO_REPORT
    }

    pub fn out_of_balance(&self) -> bool {
        hits(&OUT_OF_BALANCE, &self.message)
    }

    pub fn access_blocked(&self) -> bool {
        hits(&ACCESS_BLOCKED, &self.message)
    }

    pub fn out_of_capacity(&self) -> bool {
        hits(&OUT_OF_CAPACITY, &self.message)
    }

    fn without_request_id(&self) -> String {
        let message = replaced(&REQUEST_ID, &self.message, "");
        js_trim(&replaced(&SPACES, &message, " ")).to_owned()
    }

    fn is_unexplained(&self) -> bool {
        hits(&UNEXPLAINED, &self.without_request_id())
    }

    /// `failureKey`: the failure with its request id left out, so the same one compares equal.
    pub fn key(&self) -> String {
        let code = self.code.as_deref().unwrap_or_default();
        format!("{}|{code}|{}", self.class, self.without_request_id())
    }
}

/// `sessionLooksTooLong`
pub fn session_looks_too_long(failure: Option<&RunFailure>, request: &Request) -> bool {
    let Some(failure) = failure else {
        return false;
    };
    let says_nothing = matches!(
        failure.class.as_str(),
        "usage_limit" | "permission_error" | "transport_error"
    );
    if says_nothing
        || failure.out_of_capacity()
        || failure.access_blocked()
        || failure.out_of_balance()
    {
        return false;
    }
    hits(&CONTEXT_OVERFLOW, &failure.message)
        || (failure.is_unexplained() && request.last_failure.as_ref() == Some(&failure.key()))
}

/// `recoveryStep`: what to try next for a request whose run ended with `status`, or `None` to let
/// it fail.
pub fn recovery_step(
    group: &Group,
    agent: &Agent,
    request: &Request,
    status: &str,
    failure: Option<&RunFailure>,
    can_compact: bool,
) -> Option<RecoveryStep> {
    // A run the user cancelled stays cancelled.
    if !matches!(status, "failed" | "interrupted") {
        return None;
    }
    if session_looks_too_long(failure, request) {
        if can_compact && request.compaction.is_none() {
            return Some(RecoveryStep::Compact);
        }
        if !request.fresh_session {
            return Some(RecoveryStep::Fresh);
        }
    }
    let own = [model_key_of(agent)];
    let tried = request.tried_models.as_deref().unwrap_or(&own);
    let backup = group
        .backup_models()
        .iter()
        .find(|backup| !tried.contains(&model_key(&backup.instance_id, &backup.model)))
        .map(|backup| RecoveryStep::Switch {
            instance_id: backup.instance_id.clone(),
            label: backup
                .label
                .clone()
                .unwrap_or_else(|| backup.instance_id.clone()),
            model: backup.model.clone(),
            new_session: backup.instance_id != agent.provider_instance_id,
        });
    if failure.is_some_and(RunFailure::out_of_balance) {
        return backup;
    }
    let attempt = request.attempt.unwrap_or(0);
    let tries_left = attempt < group.retry_stopped();
    let out_of_capacity = failure.is_some_and(RunFailure::out_of_capacity);
    let place = usize::try_from(attempt).unwrap_or(usize::MAX);
    let wait = || {
        let place = place.min(CAPACITY_WAITS_MS.len() - 1);
        RecoveryStep::Continue {
            wait_ms: Some(CAPACITY_WAITS_MS[place]),
        }
    };
    let patient = group.decides_alone() && group.retry_stopped() > 0 && backup.is_none();
    if out_of_capacity
        && patient
        && request.tried_models.is_none()
        && let Some(wait_ms) = PATIENT_WAITS_MS.get(place)
    {
        return Some(RecoveryStep::Continue {
            wait_ms: Some(*wait_ms),
        });
    }
    // Refused before the model: a backup at once, else wait, since a gateway block often lifts.
    if failure.is_some_and(RunFailure::access_blocked) {
        return backup.or_else(|| tries_left.then(wait));
    }
    if request.tried_models.is_none() && tries_left {
        return Some(if out_of_capacity {
            wait()
        } else {
            RecoveryStep::Continue { wait_ms: None }
        });
    }
    // An unexplained error with no continue left can still be a long session: compact it once.
    let unexplained = failure
        .is_some_and(|failure| failure.class == "provider_error" && failure.is_unexplained());
    if can_compact && !out_of_capacity && unexplained && request.compaction.is_none() {
        return Some(RecoveryStep::Compact);
    }
    backup
}

pub struct Resume<'a> {
    pub request_id: &'a str,
    pub step: &'a RecoveryStep,
    pub status: &'a str,
    pub turn_message_id: &'a str,
    /// The new session's id, when the step needs one.
    pub thread_id: Option<&'a str>,
    pub failure: Option<&'a RunFailure>,
    pub work_so_far: &'a str,
    /// The user pressed Continue: it does not use up the team's own tries.
    pub by_user: bool,
    /// The run lost its process: counted apart, since the member did not fail.
    pub process_lost: bool,
}

/// `resumeStoppedRequest`: the request carried on under a new turn, with a note in the chat.
/// Returns whether the member starts a new session, or `None` when nothing was changed.
pub fn resume_request(state: &mut State, input: &Resume, stamp: &mut Stamp) -> Option<bool> {
    let request = state
        .request(input.request_id)
        .filter(|request| request.is_running())?
        .clone();
    let agent = state.agent(&request.agent_id)?.clone();
    state.group(&request.group_id)?;
    let new_session = matches!(
        input.step,
        RecoveryStep::Fresh
            | RecoveryStep::Switch {
                new_session: true,
                ..
            }
    );
    let thread_id = if new_session {
        input.thread_id.map(str::to_owned)
    } else {
        request
            .thread_id
            .clone()
            .or_else(|| agent.thread_id.clone())
    }?;

    let mut moved = agent.clone();
    if new_session {
        moved.session_roster_key = None;
        moved.session_tagged = false;
        let left = agent.thread_id.as_deref().filter(|left| *left != thread_id);
        moved.retire_session(left, &request.text, stamp.at);
    }
    if !matches!(
        input.step,
        RecoveryStep::Continue { .. } | RecoveryStep::Compact
    ) {
        moved.thread_id = Some(thread_id.clone());
    }

    let mut resumed = request.clone();
    if let RecoveryStep::Switch {
        instance_id,
        label,
        model,
        ..
    } = input.step
    {
        moved.provider_instance_id.clone_from(instance_id);
        moved.provider_label.clone_from(label);
        moved.model.clone_from(model);
        // The first switch keeps the member's own model and session, to return to them.
        if resumed.backup_from.is_none() {
            resumed.backup_from = Some(BackupFrom {
                instance_id: agent.provider_instance_id.clone(),
                label: agent.provider_label.clone(),
                model: agent.model.clone(),
                thread_id: agent.thread_id.clone(),
            });
        }
        resumed
            .tried_models
            .get_or_insert_with(|| vec![model_key_of(&agent)])
            .push(model_key(instance_id, model));
    }
    let compacts = *input.step == RecoveryStep::Compact;
    resumed.stopped_work = None;
    resumed.interrupted = None;
    resumed.thread_id = Some(thread_id);
    resumed.turn_message_id = Some(input.turn_message_id.into());
    // Compacting is not a try of its own; the continue after it is.
    let counts = !(compacts || input.by_user || input.process_lost);
    resumed.attempt = Some(request.attempt.unwrap_or(0) + u64::from(counts));
    if input.process_lost {
        resumed.process_losses = Some(request.process_losses.unwrap_or(0) + 1);
    }
    if let Some(failure) = input.failure {
        resumed.last_failure = Some(failure.key());
    }
    if compacts {
        resumed.compaction = Some("running".into());
        resumed.stopped_work = Some(input.work_so_far.into());
    } else if request.compaction.as_deref() == Some("running") {
        resumed.compaction = Some("done".into());
    }
    resumed.fresh_session |= *input.step == RecoveryStep::Fresh;
    if input.status == NOT_PUSHED && !js_trim(input.work_so_far).is_empty() {
        resumed.unfinished_reply = Some(join_unfinished_reply(
            request.unfinished_reply.as_deref(),
            input.work_so_far,
        ));
    }

    let text = if input.by_user {
        msg("Continuing @{name}.", &[("name", json!(agent.name))])
    } else {
        recovery_note(input.step, &agent.name, input.status)
    };
    let note = stamp.note(text);
    state.log_mut(&request.group_id).push(note);
    for task in &mut state.tasks {
        if Some(&task.id) == request.handoff_task_id.as_ref() && task.status == "stopped" {
            task.work_so_far = None;
            task.status = "running".into();
            task.finished_at = None;
        }
    }
    if let Some(agent) = state.agent_mut(&request.agent_id) {
        *agent = moved;
    }
    if let Some(request) = state.request_mut(input.request_id) {
        *request = resumed;
    }
    state.updated_at = stamp.at.into();
    Some(new_session)
}

/// `releaseBackupModel`: the member back on its own model and session after the request that moved
/// it to a backup settled. A model the user picked after the switch is kept.
pub fn release_backup_model(agent: &mut Agent, request: &Request, at: &str) {
    let Some(original) = &request.backup_from else {
        return;
    };
    let last = request.tried_models.as_ref().and_then(|tried| tried.last());
    if last.is_some_and(|last| *last != model_key_of(agent)) {
        return;
    }
    agent.session_roster_key = None;
    if original.thread_id.is_some() && agent.thread_id != original.thread_id {
        let left = agent.thread_id.clone();
        agent.retire_session(left.as_deref(), &request.text, at);
    }
    agent
        .past_sessions
        .retain(|session| Some(&session.thread_id) != original.thread_id.as_ref());
    agent.provider_instance_id.clone_from(&original.instance_id);
    agent.provider_label.clone_from(&original.label);
    agent.model.clone_from(&original.model);
    if original.thread_id.is_some() {
        agent.thread_id.clone_from(&original.thread_id);
    }
}

/// `waitsForContinue`: a run interrupted or cancelled without a provider error waits for the user.
pub fn waits_for_continue(status: &str, failure: Option<&RunFailure>) -> bool {
    matches!(status, "interrupted" | "cancelled") && failure.is_none()
}

/// `continuesAfterProcessLoss`
pub fn continues_after_process_loss(
    group: &Group,
    request: &Request,
    process_lost: bool,
    held_team: bool,
) -> bool {
    process_lost
        && !held_team
        && !request.stop_requested
        && group.retry_stopped() > 0
        && request.process_losses.unwrap_or(0) < MAX_PROCESS_LOSS_CONTINUES
}

/// What the asker hears when the user stops a member, which now waits for Continue or Dismiss.
pub const HELD_STOP_NOTICE: &str = "[The user stopped this run; it waits for the user to press Continue or Dismiss. Do not restart it or hand its task to anyone else unless the user asks]";

fn or_nothing_yet(work: &str) -> &str {
    match js_trim(work) {
        "" => "(nothing yet)",
        work => work,
    }
}

/// `holdInterruptedRequest`: marks the request as interrupted, with a chat note that it waits for
/// Continue. A run the user stopped also tells its asker (or the manager) at once.
pub fn hold_request(
    state: &mut State,
    request_id: &str,
    status: &str,
    work_so_far: &str,
    worktree: Option<Worktree>,
    stamp: &mut Stamp,
) {
    let Some(request) = state
        .request(request_id)
        .filter(|request| request.is_working())
        .cloned()
    else {
        return;
    };
    let name = state
        .agent(&request.agent_id)
        .map(|agent| agent.name.clone())
        .unwrap_or_default();
    let by_user = request.stop_requested && request.cancelled_by.is_none();
    let asked_by = state
        .handoff_of(&request)
        .and_then(|task| task.assigned_by.clone())
        .or_else(|| state.group(&request.group_id)?.deputy_id.clone());
    let told = state
        .members(&request.group_id)
        .find(|agent| {
            by_user && Some(&agent.id) == asked_by.as_ref() && agent.id != request.agent_id
        })
        .map(|agent| (agent.id.clone(), agent.name.clone()));
    let mut values = vec![("name", json!(name))];
    let text = match &told {
        _ if !by_user => msg(
            "@{name} was interrupted before finishing; press Continue to pick it up.",
            &values,
        ),
        None => msg(
            "You stopped @{name}; press Continue to pick it up.",
            &values,
        ),
        Some((_, manager)) => {
            values.push(("manager", json!(manager)));
            msg(
                "You stopped @{name}; @{manager} was told. Press Continue to pick it up.",
                &values,
            )
        }
    };
    let note = stamp.note(text);
    // One note per member: its other held requests already said it waits.
    let already_waiting = state.group_requests.iter().any(|other| {
        other.id != request.id
            && other.agent_id == request.agent_id
            && other.group_id == request.group_id
            && other.is_running()
            && other.interrupted.is_some()
    });
    for task in &mut state.tasks {
        if Some(&task.id) == request.handoff_task_id.as_ref() && task.status == "running" {
            task.status = "stopped".into();
            task.finished_at = Some(stamp.at.into());
            task.result = String::new();
            if !js_trim(work_so_far).is_empty() {
                task.work_so_far = Some(work_so_far.into());
            }
        }
    }
    if let Some(held) = state.request_mut(request_id) {
        held.stop_requested = false;
        held.team_stop = false;
        held.interrupted = Some(Interrupted {
            status: status.into(),
            work_so_far: work_so_far.into(),
            worktree,
            told_manager: told.is_some(),
            team_stop: request.team_stop,
        });
    }
    if let Some(asker) = told.and_then(|(id, _)| state.agent_mut(&id)) {
        asker.pending_replies.push(Reply {
            from_name: name,
            text: format!(
                "{HELD_STOP_NOTICE}\nWork so far:\n{}",
                or_nothing_yet(work_so_far)
            ),
            ..Reply::default()
        });
    }
    if !already_waiting {
        state.log_mut(&request.group_id).push(note);
    }
    state.updated_at = stamp.at.into();
}

fn recovery_note(step: &RecoveryStep, name: &str, status: &str) -> String {
    let mut values = vec![("name", json!(name)), ("status", json!(status))];
    match step {
        RecoveryStep::Continue {
            wait_ms: Some(wait_ms),
        } => {
            values.push(("seconds", json!(wait_ms / 1000)));
            msg(
                "@{name} stopped ({status}) because its provider is out of capacity right now; telling it to continue in {seconds} seconds.",
                &values,
            )
        }
        RecoveryStep::Continue { wait_ms: None } if status == COMPACTED => msg(
            "@{name}'s session is compacted; telling it to continue.",
            &values[..1],
        ),
        RecoveryStep::Continue { wait_ms: None } => msg(
            "@{name} stopped ({status}); telling it to continue.",
            &values,
        ),
        RecoveryStep::Compact => msg(
            "@{name} stopped ({status}), likely because its session grew too long for the model; compacting the session, then it continues.",
            &values,
        ),
        RecoveryStep::Fresh => msg(
            "@{name}'s session could not go on ({status}); starting a new session with the task and its work so far.",
            &values,
        ),
        RecoveryStep::Switch { label, model, .. } => {
            values.push(("model", json!(format!("{label} · {model}"))));
            msg(
                "@{name} stopped ({status}); moving it to {model} to continue.",
                &values,
            )
        }
    }
}

/// `continueTurnText`: the turn that gets a stopped member going again.
pub fn continue_turn_text(
    status: &str,
    task: &str,
    work_so_far: &str,
    new_session: bool,
) -> String {
    if new_session {
        return format!(
            "[You are picking up a task from a session that stopped before finishing]\n\nThe task:\n{task}\n\nWhat was done so far:\n{}\n\nContinue from there and finish it. Reply with the result only.",
            or_nothing_yet(work_so_far)
        );
    }
    match status {
        NOT_PUSHED => "[Your task asks you to add, commit and push, and your last reply does not say you pushed]\nFinish that now: stage your changes, commit them and push the branch the task names. Reply with the branch and commit.".into(),
        COMPACTED => "[Your session was compacted because it grew too long for the model]\nContinue the task where you left off and finish it. Reply with the result only.".into(),
        _ => format!(
            "[Your last run stopped before finishing ({status})]\nContinue where you left off and finish the task. Reply with the result only."
        ),
    }
}

/// A reply held while its member was told to finish, put before the reply that finished it.
pub fn join_unfinished_reply(held: Option<&str>, reply: &str) -> String {
    join_parts([js_trim(held.unwrap_or_default()), js_trim(reply)], "\n\n")
}

/// `unfinishedReason`: why a member's answer to its task looks unfinished, or `None`.
pub fn unfinished_reason(task: &str, reply: &str) -> Option<&'static str> {
    let reply = js_trim(reply);
    if reply.is_empty()
        || hits(&RAW_TOOL_CALL, reply)
        || (utf16_len(reply) <= NEXT_STEP_MAX_LENGTH && hits(&NEXT_STEP_ONLY, reply))
    {
        return Some(CUT_OFF);
    }
    (hits(&ASKS_TO_PUSH, task) && !hits(&SAYS_PUSHED, reply) && !hits(&NOTHING_TO_PUSH, reply))
        .then_some(NOT_PUSHED)
}

/// `shouldNudgeCutOff`: whether a cut-off turn is told to continue.
pub fn nudges_cut_off(group: &Group, request: &Request) -> bool {
    !request.stop_requested
        && request.tried_models.is_none()
        && request.attempt.unwrap_or(0) < group.retry_stopped()
}

/// `shouldNudgeUnfinished`: the same, only for a handed-out task.
pub fn nudges_unfinished(group: &Group, request: &Request) -> bool {
    request.handoff_task_id.is_some() && nudges_cut_off(group, request)
}

#[cfg(test)]
#[test]
fn every_pattern_can_be_read() {
    assert!(PATTERNS.iter().all(|pattern| pattern.is_some()));
}
