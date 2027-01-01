//! The turns that have an agent act on replies waiting for it, take over stopped work, or hand out
//! the cards left in To do (`groupChat.ts`, `idleManager.ts`).

use std::collections::HashSet;

use super::batching::pending_batches;
use super::recovery::RunFailure;
use super::state::{Agent, Group, Request, State, Task};
use super::taking_back::CARD_RETURNED_REASON;
use super::task_queue::{
    latest_task_of, may_take, queue_summary, queued_tasks, running_work_owner, stopped_by_user,
    unblocked, waits_for_hand,
};
use super::text::{at_names, head, join_parts, task_headline};
use crate::js_text::js_trim;
use crate::team_reach::Reach;

/// `chainAbove`: who is above a hand-off, nearest first, up to the start.
pub fn chain_above<'a>(state: &'a State, task_id: Option<&str>) -> Vec<&'a Agent> {
    let mut out: Vec<&Agent> = Vec::new();
    let mut seen = HashSet::new();
    let mut next = task_id.and_then(|id| state.task(id));
    while let Some(task) = next.filter(|task| seen.insert(task.id.as_str())) {
        let asker = task.assigned_by.as_deref().and_then(|id| state.agent(id));
        if let Some(asker) = asker.filter(|asker| !out.iter().any(|agent| agent.id == asker.id)) {
            out.push(asker);
        }
        next = task.parent_task_id.as_deref().and_then(|id| state.task(id));
    }
    out
}

/// Whom an agent reaches while it works on a task of its team.
pub fn reach_of<'a>(
    state: &'a State,
    group: &'a Group,
    agent_id: &'a str,
    task_id: Option<&str>,
) -> Reach<'a> {
    Reach {
        member: agent_id,
        manager: group.deputy_id.as_deref(),
        members: state
            .members(&group.id)
            .map(|member| (member.id.as_str(), member.name.as_str()))
            .collect(),
        links: state.links(&group.id),
        above: chain_above(state, task_id)
            .into_iter()
            .map(|agent| agent.id.as_str())
            .collect(),
    }
}

/// `nextStepMembers`: the members the workflow lets a member hand its finished work to, apart from
/// the manager and whoever asked.
pub fn next_step_members<'a>(state: &'a State, agent_id: &str, except: &[&str]) -> Vec<&'a Agent> {
    let group = state
        .agent(agent_id)
        .and_then(|agent| state.group(agent.group_id.as_deref()?));
    let Some(group) = group.filter(|group| !group.is_manager(agent_id)) else {
        return Vec::new();
    };
    let links = state.links(&group.id);
    state
        .members(&group.id)
        .filter(|member| {
            member.id != agent_id
                && !except.contains(&member.id.as_str())
                && !group.is_manager(&member.id)
                && links.iter().any(|link| link.hands(agent_id, &member.id))
        })
        .collect()
}

/// Whether work has changed hands as often as the team allows. One card is taken over only so often
/// until the user writes again; its depth does not grow, so failures do not use up the hand-offs.
fn is_passed_on_enough(state: &State, group: &Group, request: &Request) -> bool {
    let limit = state.handoff_limit(group);
    let Some(card) = state.handoff_of(request).and_then(|task| task.card) else {
        return request.depth.unwrap_or(0) + 1 > limit;
    };
    let wrote_at = user_wrote_at(state, &request.group_id);
    let taken = state.tasks.iter().filter(|task| {
        task.takeover
            && task.card == Some(card)
            && task.started_at.as_str() >= wrote_at
            && state
                .members(&request.group_id)
                .any(|agent| agent.id == task.agent_id)
    });
    u64::try_from(taken.count()).unwrap_or(u64::MAX) >= limit
}

/// `stoppedWorkTakenBy`: who picks up a member's work when it stops before finishing.
pub fn stopped_work_taken_by<'a>(
    state: &'a State,
    group: &Group,
    request: &Request,
) -> Option<&'a Agent> {
    // Work the user stopped stays stopped.
    if request.stop_requested
        || !group.takes_over_stopped()
        || is_passed_on_enough(state, group, request)
    {
        return None;
    }
    let member = |id: &str| {
        state
            .agent(id)
            .filter(|agent| agent.group_id.as_deref() == Some(&group.id))
    };
    let manager = || member(group.deputy_id.as_deref()?);
    let asked_by = state
        .handoff_of(request)
        .and_then(|task| task.assigned_by.as_deref());
    let asker = asked_by.map_or_else(manager, member)?;
    let taker = if asker.paused_by_user {
        manager().unwrap_or(asker)
    } else {
        asker
    };
    (taker.id != request.agent_id).then_some(taker)
}

/// A turn that has an agent act on replies waiting in its inbox.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct InboxTurn {
    pub group_id: String,
    pub agent_id: String,
    pub text: String,
    pub depth: u64,
    pub continues_task_id: Option<String>,
    /// The manager's @mention woke it, so the manager hears its answer.
    pub answers_manager: bool,
    /// Members it asked are still working, so the turn can wait for more replies to join it.
    pub still_working: bool,
    /// The tasks whose results this turn reports, for the final summary only.
    pub reports_task_ids: Vec<String>,
}

/// The task still open at the end of a task's chain: itself, its take-over or work handed on.
fn open_task<'a>(
    state: &'a State,
    task: &'a Task,
    seen: &mut HashSet<&'a str>,
) -> Option<&'a Task> {
    if !seen.insert(&task.id) {
        return None;
    }
    if task.is_open() {
        return Some(task);
    }
    let successor = state
        .tasks
        .iter()
        .find(|other| other.supersedes.as_ref() == Some(&task.id));
    if let Some(open) = successor.and_then(|successor| open_task(state, successor, seen)) {
        return Some(open);
    }
    state
        .tasks
        .iter()
        .filter(|child| child.parent_task_id.as_ref() == Some(&task.id))
        .find_map(|child| open_task(state, child, seen))
}

/// `inboxTurn`: the turn that has an idle agent act on the replies waiting for it. `None` when
/// nothing waits or the agent is busy. `worktrees`: members work in their own git worktrees.
pub fn inbox_turn(
    state: &State,
    agent_id: &str,
    group_id: &str,
    worktrees: bool,
) -> Option<InboxTurn> {
    let agent = state
        .agent(agent_id)
        .filter(|agent| agent.group_id.as_deref() == Some(group_id))?;
    let pending = &agent.pending_replies;
    if pending.is_empty() || state.is_busy(agent_id) {
        return None;
    }
    let mentions: Vec<_> = pending
        .iter()
        .filter_map(|reply| reply.mention.as_ref())
        .collect();
    let turn = InboxTurn {
        group_id: group_id.into(),
        agent_id: agent_id.into(),
        ..InboxTurn::default()
    };
    let queue = queue_summary(state, group_id, agent_id);
    if mentions.len() == pending.len() {
        let mut from: Vec<&str> = Vec::new();
        for reply in pending {
            if !from.contains(&reply.from_name.as_str()) {
                from.push(&reply.from_name);
            }
        }
        let names = at_names(from);
        let depth = mentions.iter().map(|mention| mention.depth).max();
        let turn = InboxTurn {
            depth: depth.unwrap_or(0),
            ..turn
        };
        if mentions.iter().any(|mention| mention.report) {
            let mut lines = vec![format!("[{names} answered your message in the team chat]")];
            lines.extend(team_status_lines(state, group_id, agent_id));
            lines.push("Act on it now: hand out the next work, answer a question, or tell the user a result, a blocker or a decision you need. If nothing here needs you or the user, end your turn without writing anything.".into());
            lines.push(queue);
            return Some(InboxTurn {
                text: join_parts(lines, "\n"),
                ..turn
            });
        }
        return Some(InboxTurn {
            text: format!(
                "[{names} mentioned you in the team chat]\n{}",
                "Act on it only if it needs you: answer a question, or do the work if it is yours along the workflow. Answer with the team_send tool, `reply` set to the id in front of the message. If nothing here needs you, end your turn without writing anything. No acknowledgements."
            ),
            answers_manager: mentions.iter().any(|mention| mention.by_manager),
            ..turn
        });
    }

    let handed_out: Vec<&Task> = state
        .tasks
        .iter()
        .filter(|task| task.assigned_by.as_deref() == Some(agent_id))
        .collect();
    // Each member still working, with the work it holds: the asker must not hand it out again.
    let mut working: Vec<(&str, String)> = Vec::new();
    for task in &handed_out {
        // A task still in the queue is held by the asker itself, not worked on yet.
        if task.waits_in_queue() {
            continue;
        }
        let open = open_task(state, task, &mut HashSet::new());
        let held = open.and_then(|open| Some((open, state.agent(&open.agent_id)?)));
        if let Some((open, member)) = held
            && !working.iter().any(|(name, _)| *name == member.name)
        {
            working.push((&member.name, task_headline(&open.title)));
        }
    }
    let latest = handed_out.last();
    let parent = latest
        .and_then(|task| task.parent_task_id.as_deref())
        .and_then(|id| state.task(id));
    let above = parent
        .and_then(|parent| parent.assigned_by.as_deref())
        .and_then(|id| state.agent(id));
    let target = above.map_or_else(|| "the user".to_owned(), |above| format!("@{}", above.name));
    // The asker's own place in the chain, so handing out task after task never reaches the limit.
    let depth = match parent {
        None => 0,
        Some(parent) if parent.agent_id == agent_id => parent.depth.unwrap_or(0),
        Some(_) => latest
            .and_then(|task| task.depth)
            .unwrap_or(1)
            .saturating_sub(1),
    };
    let turn = InboxTurn { depth, ..turn };
    if !working.is_empty() {
        let names = at_names(working.iter().map(|(name, _)| name));
        let work: Vec<String> = working
            .iter()
            .map(|(name, title)| format!("@{name}: {title}"))
            .collect();
        let mut lines = vec![
            format!("[New replies to you; still working: {names}]"),
            format!("Still working on: {}", work.join(" | ")),
        ];
        lines.extend(team_status_lines(state, group_id, agent_id));
        lines.push(format!("Act on what needs you now: answer a question, fix or resend a hand-off, or hand on the next step. Never hand work someone above is doing to another member, unless the user asked for several members on it. If nothing here needs {target}, end your turn without writing anything: an empty reply stays out of the team chat. When you ask {target} something, need a decision, or report a result or blocker, write it: your reply is posted to the team chat. Report to {target} once everyone has replied."));
        lines.push(queue);
        return Some(InboxTurn {
            text: join_parts(lines, "\n"),
            still_working: true,
            ..turn
        });
    }
    // Nobody is working, yet tasks wait in the queue: none can be given out as they stand.
    if !queue.is_empty() {
        return Some(InboxTurn {
            text: [
                "[New replies to you; nobody is working, and cards still wait in To do]",
                &queue,
                "Nothing goes out by itself: hand out the next cards now, one per free member, in one team_send with `tasks`. If a card cannot go yet, say what blocks it, or take it out with team_queue_remove if nobody needs it.",
            ]
            .join("\n"),
            ..turn
        });
    }
    // The round this report covers: the tasks handed out in the asker's latest batch.
    let round_parent = latest.and_then(|task| task.parent_task_id.as_ref());
    let round: Vec<&Task> = handed_out
        .iter()
        .copied()
        .filter(|task| latest.is_some() && task.parent_task_id.as_ref() == round_parent)
        .collect();
    let fresh: Vec<&Task> = round
        .iter()
        .copied()
        .filter(|task| !agent.reported_task_ids.contains(&task.id))
        .collect();
    // The final summary goes out once per round; messages that came with a late reply still count.
    if !round.is_empty() && fresh.is_empty() {
        if mentions.is_empty() {
            return None;
        }
        let mut only_mentions = state.clone();
        only_mentions
            .agent_mut(agent_id)?
            .pending_replies
            .retain(|reply| reply.mention.is_some());
        return inbox_turn(&only_mentions, agent_id, group_id, worktrees);
    }
    let how = if worktrees {
        format!(
            "Members worked in their own git worktrees, each on its own branch, and named it in its reply. Do not merge those branches unless the user asked you to; tell {target} in one short message how it went, which branch holds each task, and what is left. If you do merge, never settle a conflict by taking one side's whole file (`git checkout --theirs` or `--ours`): keep both sides' changes, or leave that branch out and say so."
        )
    } else {
        format!(
            "Tell {target} how it went in one short message. The replies are in the chat for everyone, so sum up instead of copying them."
        )
    };
    Some(InboxTurn {
        text: join_parts(
            [
                "[Everyone you asked has replied]",
                &round_results(state, &fresh),
                &how,
                "If something is still missing, hand it out instead.",
            ],
            "\n",
        ),
        reports_task_ids: fresh.iter().map(|task| task.id.clone()).collect(),
        continues_task_id: parent.map(|parent| parent.id.clone()),
        ..turn
    })
}

/// `taskOutcome`: the task whose status decides `task`'s fate, along its chain of take-overs. A
/// manager's take-over that handed nothing on did no work, so the chain stops before it.
fn outcome<'a>(state: &'a State, task: &'a Task) -> &'a Task {
    let mut seen = HashSet::new();
    let (mut current, mut last_work) = (task, task);
    while seen.insert(&current.id) {
        if !current.takeover {
            last_work = current;
        }
        let successor = state
            .tasks
            .iter()
            .find(|other| other.supersedes.as_ref() == Some(&current.id));
        match successor {
            Some(successor) => current = successor,
            None => return if current.takeover { last_work } else { current },
        }
    }
    current
}

/// `openTakeover`: the manager's take-over still running that has not handed its work on yet.
pub fn open_takeover<'a>(tasks: &'a [Task], agent_id: &str) -> Option<&'a Task> {
    tasks.iter().find(|task| {
        task.takeover
            && task.agent_id == agent_id
            && task.status == "running"
            && !tasks
                .iter()
                .any(|other| other.supersedes.as_ref() == Some(&task.id))
    })
}

/// `takeoversNotHandedOn`: failed tasks a manager took over but has not handed on yet.
pub fn takeovers_not_handed_on<'a>(tasks: &[&'a Task]) -> Vec<&'a Task> {
    let successor = |id: &str| {
        tasks
            .iter()
            .find(|other| other.supersedes.as_deref() == Some(id))
    };
    tasks
        .iter()
        .copied()
        .filter(|task| {
            task.status == "failed"
                && !task.takeover
                && successor(&task.id).is_some_and(|taken| {
                    taken.takeover && taken.status != "running" && successor(&taken.id).is_none()
                })
        })
        .collect()
}

/// `roundResults`: the results of the tasks an asker handed out, one line each, for its report.
fn round_results(state: &State, tasks: &[&Task]) -> String {
    let in_batch = |id: &str| tasks.iter().any(|task| task.id == id);
    // A task that was taken over stands for its chain; the take-over would double the count.
    let replaces_one = |task: &Task| {
        let mut seen = HashSet::new();
        let mut replaced = task.supersedes.as_deref();
        while let Some(id) = replaced.filter(|id| seen.insert(*id)) {
            if in_batch(id) {
                return true;
            }
            replaced = state.task(id).and_then(|task| task.supersedes.as_deref());
        }
        false
    };
    let finished: Vec<(&Task, &Task)> = tasks
        .iter()
        .filter(|task| !replaces_one(task))
        .map(|task| (*task, outcome(state, task)))
        .filter(|(_, outcome)| matches!(outcome.status.as_str(), "completed" | "failed"))
        .collect();
    if finished.len() < 2 {
        return String::new();
    }
    let name_of = |id: &str| state.agent(id).map_or("", |agent| &agent.name);
    let first_line = |text: &str, units: usize| {
        let line = text.split('\n').next().unwrap_or_default();
        head(line, units).to_owned()
    };
    let failed = finished
        .iter()
        .filter(|(_, outcome)| outcome.status == "failed")
        .count();
    let mut lines = vec![format!(
        "Tasks: {} done{}.",
        finished.len() - failed,
        if failed == 0 {
            String::new()
        } else {
            format!(", {failed} failed")
        }
    )];
    for (task, outcome) in finished {
        let (who, by) = (name_of(&task.agent_id), name_of(&outcome.agent_id));
        let name = match &task.queue {
            Some(queue) => queue.key.clone(),
            None => first_line(&task.title, 60),
        };
        let done = outcome.status == "completed";
        let label = if done { "done" } else { "failed" };
        // Say who finished the work when it was taken over from the member it was handed to.
        let by = if done && outcome.agent_id != task.agent_id && !by.is_empty() {
            format!(", by @{by}")
        } else {
            String::new()
        };
        let result = first_line(js_trim(&outcome.result), 200);
        lines.push(format!("- {label} {name} (@{who}{by}): {result}"));
    }
    lines.join("\n")
}

/// `mentionTurns`: the turns that wake the members a settled reply @mentioned.
pub fn mention_turns(state: &State, request_id: &str, worktrees: bool) -> Vec<InboxTurn> {
    let Some(request) = state.request(request_id) else {
        return Vec::new();
    };
    state
        .members(&request.group_id)
        .filter(|agent| {
            agent.id != request.agent_id
                && agent
                    .pending_replies
                    .iter()
                    .any(|reply| reply.mention.is_some())
        })
        .filter_map(|agent| inbox_turn(state, &agent.id, &request.group_id, worktrees))
        .collect()
}

/// `reportBackTurn`: after a member answers a hand-off, the turn that has whoever asked act on it.
pub fn report_back_turn(state: &State, request_id: &str, worktrees: bool) -> Option<InboxTurn> {
    let request = state
        .request(request_id)
        .filter(|request| request.status == "done")?;
    let asker = state.handoff_of(request)?.assigned_by.as_deref()?;
    inbox_turn(state, asker, &request.group_id, worktrees)
}

/// `freeMemberNames`: members that can take work now.
pub fn free_members<'a>(state: &'a State, group_id: &'a str, exclude: &[&str]) -> Vec<&'a Agent> {
    state
        .members(group_id)
        .filter(|agent| {
            !exclude.contains(&agent.id.as_str())
                && !agent.paused_by_user
                && !state.has_work_out(&agent.id)
        })
        .collect()
}

/// `teamStatusLines`: who is free now, and who stopped on an error with that error.
fn team_status_lines(state: &State, group_id: &str, manager_id: &str) -> Vec<String> {
    let free = free_members(state, group_id, &[manager_id]);
    let (mut failed, mut silent, mut held) = (Vec::new(), Vec::new(), Vec::new());
    for agent in &free {
        let request = state.latest_request(&agent.id);
        if agent.status != "failed" && request.is_none_or(|request| request.status != "failed") {
            continue;
        }
        // A request saved without a provider error was stopped, not failed.
        let Some(failure) = request.and_then(|request| request.last_failure.as_deref()) else {
            continue;
        };
        let mut parts = failure.splitn(3, '|');
        let kind = parts.next().unwrap_or_default();
        let code = match parts.next().unwrap_or_default() {
            "" => String::new(),
            code => format!("code {code}"),
        };
        let error = join_parts([kind, &code, parts.next().unwrap_or_default()], ", ");
        let error = if error.is_empty() {
            "failed, no error recorded"
        } else {
            &error
        };
        let line = format!("@{} ({error})", agent.name);
        if !state.held_after_failure(agent) {
            failed.push(line);
        } else if kind == super::recovery::NO_REPORT {
            silent.push(format!("@{}", agent.name));
        } else {
            held.push(line);
        }
    }
    let paused = at_names(
        state
            .workers(group_id, manager_id)
            .filter(|agent| agent.paused_by_user)
            .map(|agent| &agent.name),
    );
    let mut lines = Vec::new();
    if free.is_empty() {
        lines.push("Free now: nobody.".to_owned());
    } else {
        let names = at_names(free.iter().map(|agent| &agent.name));
        lines.push(format!("Free now: {names}. If there is work worth handing out, give a free member its next task (team_send). A member left free is fine when nothing needs it."));
    }
    if !failed.is_empty() {
        let list = failed.join("; ");
        lines.push(format!(
            "Their last run stopped on an error (they are free again and can take work): {list}."
        ));
    }
    if !silent.is_empty() {
        let list = silent.join(", ");
        lines.push(format!("Their last run ended without writing anything, so the queue gives them nothing until you hand them work with team_send: {list}."));
    }
    if !held.is_empty() {
        let list = held.join("; ");
        lines.push(format!("Their last run failed on the model they still run, so give them no work until the user changes their model; use team_send for them only if the user says the problem is fixed: {list}."));
    }
    if !paused.is_empty() {
        lines.push(format!(
            "Paused by the user (do not hand them work): {paused}."
        ));
    }
    lines
}

/// `takeoverTurnText`: the turn that hands a stopped member's work to whoever takes over.
/// `happened` says what happened to a run that never started or was lost.
pub fn takeover_turn_text(
    stopped: &str,
    task: &str,
    work_so_far: &str,
    free: &[&Agent],
    failure: Option<&RunFailure>,
    happened: Option<&str>,
) -> String {
    let what = match (happened, failure) {
        (Some(happened), _) => happened.to_owned(),
        (None, None) => {
            "stopped before finishing: it may be out of quota or was cancelled".to_owned()
        }
        (None, Some(failure)) if failure.is_no_report() => {
            "stopped before finishing: it ended its turn without writing anything".to_owned()
        }
        (None, Some(failure)) => format!(
            "stopped before finishing: its provider failed: {}",
            head(js_trim(&failure.message), 300)
        ),
    };
    let advice = match failure {
        Some(failure) if failure.out_of_capacity() => {
            "The provider is overloaded or unavailable right now. Sending the task again at once will most likely fail the same way: give it to a member on another provider, or wait and tell the user.".to_owned()
        }
        Some(failure) if failure.is_no_report() => {
            format!("The task is not done and its card is in Needs you. Work may exist that @{stopped} did not report, such as a branch or a pull request, so tell whoever continues to look for it first. The queue gives @{stopped} nothing until you hand it work with team_send.")
        }
        Some(failure) if failure.out_of_balance() => {
            format!("The account behind @{stopped}'s model has no balance left, so its runs fail until someone adds money. Do not send @{stopped} more work: give the task to a member on another account, or tell the user which account needs a top-up.")
        }
        _ => format!("@{stopped} is free again: only this run ended, and its next hand-off starts a new session. You can hand the task back to @{stopped} or to another free member."),
    };
    let free = if free.is_empty() {
        "No other member is free right now.".to_owned()
    } else {
        let names = at_names(free.iter().map(|agent| &agent.name));
        format!("Free members you can hand it to: {names}.")
    };
    let work = match js_trim(work_so_far) {
        "" => "(nothing yet)",
        work => work,
    };
    [
        format!("[@{stopped} {what}]"),
        advice,
        format!("Its task:\n{task}"),
        format!("What @{stopped} did so far:\n{work}"),
        free,
        "Hand the rest to a free member with team_send (or a ```tasks block), saying what is already done so they continue from there. Do not edit files, run commands, commit or push yourself on this turn. If no one can take it, tell the user in one short message.".to_owned(),
    ]
    .join("\n\n")
}

const IDLE_WAKE: &str = "idle-wake-";
const MAX_CARDS_NAMED: usize = 10;

/// When the user last wrote in the team chat; empty when never.
fn user_wrote_at<'a>(state: &'a State, group_id: &str) -> &'a str {
    let message = state.log(group_id).iter().rfind(|message| {
        message.role == "user"
            && message.sender_id.is_none()
            && message.visibility.as_deref() != Some("session")
    });
    message.map_or("", |message| &message.at)
}

/// Whether the user stopped this agent's latest work, or took its card back, and has not written
/// in the chat since.
fn user_stop_stands(state: &State, group_id: &str, agent_id: &str, wrote_at: &str) -> bool {
    let request = state
        .group_requests
        .iter()
        .rfind(|request| request.group_id == group_id && request.agent_id == agent_id);
    let Some(request) = request.filter(|request| request.stop_requested) else {
        return false;
    };
    let by_manager = request
        .cancelled_by
        .as_ref()
        .is_some_and(|by| by.reason != CARD_RETURNED_REASON);
    !by_manager
        && latest_task_of(&state.tasks, agent_id).is_some_and(|task| {
            task.status == "stopped"
                && wrote_at < task.finished_at.as_deref().unwrap_or(&request.created_at)
        })
}

/// `teamStandsIdle`: whether nobody in the team works, starts or waits for the user.
pub fn team_stands_idle(state: &State, group: &Group, starting: &HashSet<String>) -> bool {
    let manager = state
        .members(&group.id)
        .find(|agent| group.is_manager(&agent.id));
    let Some(manager) = manager.filter(|manager| !manager.paused_by_user && !group.is_deleted())
    else {
        return false;
    };
    let requests: Vec<&Request> = state
        .group_requests
        .iter()
        .filter(|request| request.group_id == group.id)
        .collect();
    let proposed = state.proposals.iter().any(|proposal| {
        let by = proposal["createdBy"].as_str().unwrap_or_default();
        state.members(&group.id).any(|agent| agent.id == by)
    });
    let last = requests
        .iter()
        .rfind(|request| request.agent_id == manager.id);
    let depth = [last, requests.last()]
        .into_iter()
        .flatten()
        .filter_map(|request| request.depth)
        .max()
        .unwrap_or(0);
    let wrote_at = user_wrote_at(state, &group.id);
    let busy = requests.iter().any(|request| request.is_running())
        || state
            .members(&group.id)
            .any(|agent| starting.contains(&agent.id))
        // Another client's runs may not be in this state yet, but the tasks they work on are.
        || state
            .workers(&group.id, &manager.id)
            .any(|agent| state.has_work_out(&agent.id))
        || pending_batches(state)
            .iter()
            .any(|batch| batch.group_id == group.id);
    !busy
        && !proposed
        // A failed run would fail again, and past the limit the chain waits for the user.
        && last.is_none_or(|request| request.status != "failed")
        && depth < state.handoff_limit(group)
        && !state
            .members(&group.id)
            .any(|agent| user_stop_stands(state, &group.id, &agent.id, wrote_at))
}

fn base36(mut value: u32) -> String {
    let mut digits = Vec::new();
    loop {
        digits.push(char::from_digit(value % 36, 36).unwrap_or('0'));
        value /= 36;
        if value == 0 {
            return digits.iter().rev().collect();
        }
    }
}

/// One id per team and set of open cards, so the server's lease lets each set wake once.
fn idle_wake_id(group_id: &str, tasks: &[&Task]) -> String {
    let mut ids: Vec<&str> = tasks.iter().map(|task| task.id.as_str()).collect();
    ids.sort_unstable();
    ids.insert(0, group_id);
    let units: Vec<u32> = ids.join("\n").encode_utf16().map(u32::from).collect();
    let mixed = |hash: u32, unit: &u32| (hash ^ unit).wrapping_mul(0x0100_0193);
    let forward = units.iter().fold(0x811c_9dc5, mixed);
    let backward = units.iter().rev().fold(0x9dc5_811c, mixed);
    format!("{IDLE_WAKE}{}{}", base36(forward), base36(backward))
}

#[derive(Clone, Debug, PartialEq)]
pub struct IdleTurn {
    pub request_id: String,
    pub agent_id: String,
    pub text: String,
}

/// `idleManagerTurn`: the turn that has a manager hand out the cards it left in To do while its
/// team stands idle. `let_go`: the user just let the team go on.
pub fn idle_manager_turn(state: &State, group: &Group, let_go: bool) -> Option<IdleTurn> {
    let manager_id = group.deputy_id.as_deref()?;
    let members: Vec<&Agent> = state.workers(&group.id, manager_id).collect();
    let open: Vec<&Task> = queued_tasks(&state.tasks, &group.id)
        .filter(|task| {
            waits_for_hand(task)
                && unblocked(task, &state.tasks)
                && running_work_owner(&state.tasks, &members, &task.title).is_none()
        })
        .collect();
    let free: Vec<&Agent> = members
        .iter()
        .copied()
        .filter(|member| {
            !member.paused_by_user
                && !state.has_work_out(&member.id)
                && !state.held_after_failure(member)
                && !stopped_by_user(state, &member.id)
        })
        .collect();
    let ready: Vec<&Task> = open
        .iter()
        .copied()
        .filter(|task| free.iter().any(|member| may_take(task, &member.id)))
        .collect();
    if ready.is_empty() {
        return None;
    }
    let request_id = idle_wake_id(&group.id, &open);
    let wrote_at = user_wrote_at(state, &group.id);
    let own = || {
        state
            .group_requests
            .iter()
            .filter(|request| request.group_id == group.id)
    };
    let wakes: Vec<&Request> = own()
        .filter(|request| {
            request.id.starts_with(IDLE_WAKE) && request.created_at.as_str() >= wrote_at
        })
        .collect();
    if own().any(|request| request.id == request_id)
        || u64::try_from(wakes.len()).unwrap_or(u64::MAX) >= group.handoff_limit()
    {
        return None;
    }
    if let Some(last) = wakes.last().filter(|_| !let_go) {
        let card_done = state.tasks.iter().any(|task| {
            members.iter().any(|member| member.id == task.agent_id)
                && task.assigned_by.is_some()
                && !task.takeover
                && task.status == "completed"
                && task.finished_at.as_ref() >= Some(&last.created_at)
        });
        if !card_done {
            return None;
        }
    }
    let mut lines =
        vec!["[Nobody in the team is working, and these cards wait in To do]".to_owned()];
    for task in ready.iter().take(MAX_CARDS_NAMED) {
        let pool = task.queue.iter().flat_map(|queue| &queue.pool);
        let pool: Vec<&String> = pool.collect();
        let names = at_names(
            members
                .iter()
                .filter(|member| pool.contains(&&member.id))
                .map(|member| &member.name),
        );
        let card = task
            .card
            .map(|card| format!("#{card} "))
            .unwrap_or_default();
        let to = if names.is_empty() {
            String::new()
        } else {
            format!(" (for {names})")
        };
        lines.push(format!("{card}{}{to}", task_headline(&task.title)));
    }
    if ready.len() > MAX_CARDS_NAMED {
        lines.push(format!("and {} more", ready.len() - MAX_CARDS_NAMED));
    }
    lines.push(format!(
        "Free now: {}.",
        at_names(free.iter().map(|member| &member.name))
    ));
    lines.push("Hand out the next cards now, one per free member, in one team_send with `tasks: [{ card: N, to: name }]`.".into());
    lines.push("If you wait for the user or for someone else, hand out only what does not depend on that, or just say in one short message what you wait for. Do not go on without an answer you asked the user for, and hand out nothing if the user told you to stop or wait.".into());
    Some(IdleTurn {
        request_id,
        agent_id: manager_id.into(),
        text: lines.join("\n"),
    })
}
