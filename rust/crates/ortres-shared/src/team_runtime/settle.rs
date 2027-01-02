//! A session's answer becomes the request's one final team message, and what it asked for is handed
//! out (`settleGroupRequest` of `groupChat.ts`).

use std::collections::{HashMap, HashSet};

use serde_json::json;

use super::inbox::{open_takeover, reach_of, stopped_work_taken_by};
use super::mentions::{mentioned_member_ids, mentions_all, mentions_user, starting_name};
use super::prompts::applies_workflows;
use super::recovery::{HELD_STOP_NOTICE, RunFailure, release_backup_model};
use super::requests::{complete_superseded, stopped_task_ids};
use super::stamp::Stamp;
use super::state::{
    Agent, CardBatch, Group, Mention, Message, Reply, Request, State, Task, TeamSendAssignment,
    Unfinished, WaitsFor, model_key_of,
};
use super::task_cards::{card_text, take_pool_cards};
use super::task_queue::{
    QueueChange, QueueChanged, apply_queue_ops, running_work_owner, too_deep_note,
};
use super::text::{at_line, at_names, fences, join_parts, plain_name, same_key, task_headline};
use super::turn::{Mark, QueueOp, Send};
use super::words::msg;
use super::workflow::{Harness, apply_mermaid};
use crate::js_text::{js_trim, js_trim_end};
use crate::team_reach::{Link, Reach};
use crate::team_work::{card_reference, find_team_message_by_ref, same_team_work, team_send_lines};
use crate::team_workflow::{extract_mermaid_block, parse_workflow_mermaid};

/// What an asker that already heard of a held stop hears when the user dismisses it.
const DISMISSED_STOP_NOTICE: &str = "[The user dismissed this stopped run; it will not continue. Do not restart it unless the user asks]";
/// The failure of a session whose worktree could not be made.
const NO_WORKSPACE_CODE: &str = "workspace_preparation_failed";

#[derive(Clone, Debug, Default)]
pub struct Settle<'a> {
    pub request_id: &'a str,
    pub succeeded: bool,
    /// Settles a stopped or failed request again when the same run answers late.
    pub revive: bool,
    pub failure: Option<&'a RunFailure>,
    pub text: &'a str,
    /// A stopped run's partial work, kept apart from its final answer.
    pub work_so_far: Option<&'a str>,
    /// The run's own end status.
    pub status: Option<&'a str>,
    /// The run wrote nothing: its turn stays in its session and goes to no one.
    pub silent: bool,
    pub mark: Option<&'a Mark>,
    /// It answered nothing and sent nothing: `text` only says so, and the task is not done.
    pub unanswered: bool,
    pub sends: &'a [Send],
    /// `team_send` calls the server refused.
    pub refused: &'a [Send],
    pub queue_ops: &'a [QueueOp],
    pub overstepped: bool,
    /// The harness new members get when an applied workflow adds them.
    pub harness: Option<&'a Harness>,
}

/// One piece of work a reply hands out: a `team_send` line or board card, or a tasks-block line.
#[derive(Clone, Debug, Default)]
struct Given {
    to: String,
    task: String,
    worktree: Option<bool>,
    batch: Option<CardBatch>,
    /// The `team_send` call it came from, by its place in the turn.
    send: Option<usize>,
    chat_text: Option<String>,
}

/// The `@name: what to do` lines of a reply's tasks blocks; a task runs on over the lines below it.
fn task_lines(text: &str, roster: &[&str]) -> Vec<Given> {
    let mut out: Vec<(String, String, Vec<&str>)> = Vec::new();
    for fence in fences(text) {
        let lang = js_trim(fence.lang).to_lowercase();
        if lang != "tasks" && lang != "task" {
            continue;
        }
        let mut inside = false;
        for line in fence.body.split('\n') {
            let line = line.strip_suffix('\r').unwrap_or(line);
            if let Some((name, first)) = at_line(line) {
                let (name, first) = match starting_name(name, roster) {
                    Some((index, after)) if !js_trim(after).is_empty() => {
                        (roster[index], format!("{}: {first}", js_trim(after)))
                    }
                    _ => (name, first.to_owned()),
                };
                out.push((name.to_owned(), first, Vec::new()));
                inside = true;
            } else if let Some((_, _, rest)) = out.last_mut().filter(|_| inside) {
                rest.push(js_trim_end(line));
            }
        }
    }
    out.into_iter()
        .map(|(to, first, rest)| Given {
            to,
            task: join_parts([first.as_str(), js_trim(&rest.join("\n"))], "\n"),
            ..Given::default()
        })
        .filter(|given| !given.task.is_empty())
        .collect()
}

/// The cards and lines of the run's `team_send` calls, and the cards that are on no board.
fn sent_work(
    state: &State,
    request: &Request,
    team: &Team,
    sends: &[Send],
    queued: &QueueChanged,
) -> (Vec<Given>, Vec<u64>) {
    let mut lines = Vec::new();
    let mut cards: Vec<(u64, Given)> = Vec::new();
    for (index, send) in sends.iter().enumerate() {
        let given: Vec<(u64, &str)> = send
            .tasks
            .iter()
            .map(|(card, to)| (*card, to.as_str()))
            .collect();
        let mut sent = team_send_lines(&send.message, &given, &team.roster());
        // A line for the manager is a report, not work.
        sent.tasks.retain(|line| !team.reach.is_report(&line.to));
        for (card, to) in &given {
            let card = queued.renumbered.get(card).unwrap_or(card);
            let own = sent
                .card_lines
                .iter()
                .find(|line| plain_name(&line.to) == plain_name(to));
            let words = own.map_or(&send.message, |line| &line.task);
            let alone = given.len() == 1 && sent.tasks.is_empty();
            let given = Given {
                to: (*to).to_owned(),
                task: format!("card #{card}: {words}"),
                worktree: send.worktree,
                send: Some(index),
                chat_text: (!alone).then(|| format!("card #{card}")),
                batch: None,
            };
            cards.push((*card, given));
        }
        // Several lines under one brief are one piece of work: the brief gets a parent card.
        let batch = (sent.tasks.len() > 1).then(|| CardBatch {
            key: format!("{}:{index}", request.id),
            title: sent
                .brief
                .split('\n')
                .map(js_trim)
                .find(|line| !line.is_empty())
                .map_or_else(
                    || at_names(sent.tasks.iter().map(|task| &task.to)),
                    str::to_owned,
                ),
        });
        for (at, line) in sent.tasks.into_iter().enumerate() {
            // The first hand-off shows the shared brief, unless the chat shows the whole message; the
            // others only what is theirs.
            let own = ((at > 0 || given.len() > 1) && !sent.brief.is_empty())
                .then(|| line.task.strip_suffix(&sent.brief))
                .flatten();
            lines.push(Given {
                to: line.to,
                chat_text: own.map(|own| js_trim_end(own).to_owned()),
                task: line.task,
                worktree: send.worktree,
                batch: batch.clone(),
                send: Some(index),
            });
        }
    }
    let on_board = |card: u64| {
        state.tasks.iter().any(|task| {
            task.card == Some(card)
                && match task.queue_group() {
                    Some(group) => group == request.group_id,
                    None => state
                        .members(&request.group_id)
                        .any(|agent| agent.id == task.agent_id),
                }
        })
    };
    let mut missing: Vec<u64> = Vec::new();
    for (card, given) in cards {
        if on_board(card) {
            lines.push(given);
        } else if !missing.contains(&card) {
            missing.push(card);
        }
    }
    (lines, missing)
}

/// What a reply hands out, checked against the team: who gets what, and why the rest does not go.
#[derive(Default)]
struct Handouts {
    /// Every hand-off the reply names, before the checks.
    given: Vec<Given>,
    /// One per member, with the member's id.
    wanted: Vec<(String, Given)>,
    /// Members `wanted` names whose work really goes out.
    accepted: HashSet<String>,
    too_deep: bool,
    /// A capped link refused a hand-off, so the manager is woken to decide.
    wake_manager: bool,
    /// Members refused because a loop link reached its limit, with the limit.
    capped: Vec<(String, i64)>,
    refusals: Vec<String>,
}

struct Team<'a> {
    others: Vec<&'a Agent>,
    reach: Reach<'a>,
    sender: &'a str,
}

impl<'a> Team<'a> {
    fn roster(&self) -> Vec<&'a str> {
        self.others
            .iter()
            .map(|member| member.name.as_str())
            .collect()
    }

    /// Whether a `team_send` message has a line for the manager.
    fn reports_up(&self, message: &str) -> bool {
        let lines = team_send_lines(message, &[], &self.roster()).tasks;
        lines.iter().any(|line| self.reach.is_report(&line.to))
    }

    fn name(&self, id: &str) -> &str {
        self.others
            .iter()
            .find(|member| member.id == id)
            .map_or("", |member| &member.name)
    }

    fn names<'b>(&self, ids: impl IntoIterator<Item = &'b String>) -> String {
        at_names(ids.into_iter().map(|id| self.name(id)))
    }
}

fn pushed_once(list: &mut Vec<String>, id: &str) {
    if !list.iter().any(|held| held == id) {
        list.push(id.to_owned());
    }
}

/// What a member is working on now, for the note that refuses more work for it.
fn current_work(state: &State, agent_id: &str) -> String {
    let running = state
        .group_requests
        .iter()
        .find(|request| request.agent_id == agent_id && request.is_running())
        .map(|request| &request.text);
    let title = running.or_else(|| {
        let open = state
            .tasks
            .iter()
            .rfind(|task| task.agent_id == agent_id && task.is_open());
        open.map(|task| &task.title)
    });
    format!("\"{}\"", task_headline(title.map_or("", String::as_str)))
}

fn hand_out(
    state: &State,
    team: &Team,
    text: &str,
    (sent, missing): (Vec<Given>, Vec<u64>),
    too_deep: bool,
    task_id: Option<&str>,
) -> Handouts {
    let mut given: Vec<Given> = sent
        .into_iter()
        .filter_map(|given| {
            let to = js_trim(&given.to);
            let to = js_trim(to.strip_prefix('@').unwrap_or(to)).to_owned();
            let task = js_trim(&given.task).to_owned();
            (!to.is_empty() && !task.is_empty()).then_some(Given { to, task, ..given })
        })
        .collect();
    given.extend(task_lines(text, &team.roster()));
    let (mut unknown, mut doubled, mut unlinked, mut busy) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut capped: Vec<(String, i64)> = Vec::new();
    let mut wanted: Vec<(String, Given)> = Vec::new();
    for given in &given {
        let name = given.to.to_lowercase();
        // The last of two members with one name, like the web.
        let member = team
            .others
            .iter()
            .rfind(|member| js_trim(&member.name).to_lowercase() == name);
        let Some(member) = member else {
            pushed_once(&mut unknown, &given.to);
            continue;
        };
        if wanted.iter().any(|(id, _)| *id == member.id) {
            pushed_once(&mut doubled, &member.id);
        } else {
            wanted.push((member.id.clone(), given.clone()));
        }
    }
    let held: HashSet<&str> = state
        .group_requests
        .iter()
        .filter(|request| request.interrupted.is_some())
        .filter_map(|request| request.handoff_task_id.as_deref())
        .collect();
    let mut accepted: HashSet<String> = HashSet::new();
    let mut duplicates = Vec::new();
    // Refused as a duplicate, yet still the owner of its work for the lines after it.
    let mut owners: Vec<(&str, &str)> = Vec::new();
    for (id, given) in &wanted {
        if !team.reach.can_hand_to(id) {
            unlinked.push(id.clone());
            continue;
        }
        if let Some(max) = loop_cap_reached(state, team, id, task_id) {
            capped.push((id.clone(), max));
            continue;
        }
        if state.has_work_out(id) {
            busy.push(id.clone());
            continue;
        }
        let rest: Vec<&Agent> = team
            .others
            .iter()
            .copied()
            .filter(|member| member.id != *id)
            .collect();
        let live = state
            .tasks
            .iter()
            .filter(|task| !held.contains(task.id.as_str()));
        let owner = running_work_owner(live, &rest, &given.task)
            .map(|owner| owner.name.as_str())
            .or_else(|| {
                team.others
                    .iter()
                    .find(|member| {
                        owners.iter().any(|(id, title)| {
                            member.id == *id && same_team_work(title, &given.task)
                        })
                    })
                    .map(|member| member.name.as_str())
            });
        match owner {
            Some(owner) => duplicates.push((id, owner, &given.task)),
            None => {
                accepted.insert(id.clone());
            }
        }
        owners.push((id, &given.task));
    }
    let mut refusals = Vec::new();
    if !unknown.is_empty() {
        refusals.push(msg(
            "Not handed out: no team member is named {names}.",
            &[("names", json!(at_names(&unknown)))],
        ));
    }
    if !missing.is_empty() {
        let cards: Vec<String> = missing.iter().map(|card| format!("card #{card}")).collect();
        refusals.push(msg(
            "Not handed out: {cards} is not on the board.",
            &[("cards", json!(cards.join(", ")))],
        ));
    }
    if !unlinked.is_empty() && !too_deep {
        refusals.push(msg(
            "Not handed out: @{from} is not linked to {names} in the team workflow.",
            &[
                ("from", json!(team.sender)),
                ("names", json!(team.names(&unlinked))),
            ],
        ));
    }
    if !doubled.is_empty() {
        refusals.push(msg(
            "Not handed out: {names} already got a task in this reply. Hand out one task per member; queue the rest, or hand them out as members report back.",
            &[("names", json!(team.names(&doubled)))],
        ));
    }
    for (id, owner, title) in duplicates {
        refusals.push(msg(
            "Not handed out to @{name}: @{owner} is already working on {task}. One member per task.",
            &[
                ("name", json!(team.name(id))),
                ("owner", json!(owner)),
                ("task", json!(format!("\"{}\"", task_headline(title)))),
            ],
        ));
    }
    for (id, max) in &capped {
        let manager = team
            .reach
            .manager
            .filter(|manager| *manager != team.reach.member && *manager != id.as_str())
            .and_then(|manager| state.agent(manager))
            .map(|manager| manager.name.clone());
        let mut values = vec![
            ("name", json!(team.name(id))),
            ("from", json!(team.sender)),
            ("limit", json!(max)),
        ];
        if let Some(manager) = &manager {
            values.push(("manager", json!(manager)));
        }
        refusals.push(msg(
            if manager.is_some() {
                "Not handed out to @{name}: the link from @{from} reached its limit of {limit} hand-offs. @{manager} was woken to decide."
            } else {
                "Not handed out to @{name}: the link from @{from} reached its limit of {limit} hand-offs."
            },
            &values,
        ));
    }
    for id in &busy {
        refusals.push(msg(
            "Not handed out: @{name} is still working on {task}. Wait for its answer, then hand it out again.",
            &[
                ("name", json!(team.name(id))),
                ("task", json!(current_work(state, id))),
            ],
        ));
    }
    let wake_manager = !capped.is_empty()
        && team
            .reach
            .manager
            .is_some_and(|manager| manager != team.reach.member);
    Handouts {
        too_deep: too_deep && !wanted.is_empty(),
        wake_manager,
        capped,
        accepted: if too_deep { HashSet::new() } else { accepted },
        given,
        wanted,
        refusals,
    }
}

/// How many hand-offs along a capped link the task's chain already made, when the next would pass
/// the link's `max_loops`.
fn loop_cap_reached(state: &State, team: &Team, to: &str, task_id: Option<&str>) -> Option<i64> {
    let inside = |id: &str| team.reach.members.iter().any(|(member, _)| *member == id);
    let links: Vec<(Link<'_>, i64)> = (state.edges.iter())
        .filter(|edge| inside(&edge.source) && inside(&edge.target))
        .filter_map(|edge| {
            let link = Link {
                source: &edge.source,
                target: &edge.target,
                kind: &edge.kind,
            };
            link.hands(team.reach.member, to)
                .then_some((link, edge.max_loops?))
        })
        .collect();
    if links.is_empty() {
        return None;
    }
    let mut chain = Vec::new();
    let mut seen = HashSet::new();
    let mut next = task_id.and_then(|id| state.task(id));
    while let Some(task) = next.filter(|task| seen.insert(task.id.as_str())) {
        chain.push(task);
        next = task.parent_task_id.as_deref().and_then(|id| state.task(id));
    }
    for (link, max) in links {
        let count = chain
            .iter()
            .filter(|task| {
                task.assigned_by
                    .as_deref()
                    .is_some_and(|by| link.hands(by, &task.agent_id))
            })
            .count() as i64;
        if count >= max {
            return Some(max);
        }
    }
    None
}

/// Whether every hand-off of the `team_send` at `index` went out, so the chat shows those messages
/// instead of the call's own. A call for several cards is always shown itself: each of its
/// hand-offs only names its card.
fn shown_as_handoffs(handouts: &Handouts, team: &Team, index: usize) -> bool {
    let mut own = handouts
        .given
        .iter()
        .filter(|given| given.send == Some(index))
        .peekable();
    own.peek().is_some()
        && own.all(|given| {
            handouts.wanted.iter().any(|(id, wanted)| {
                wanted.send == Some(index)
                    && plain_name(team.name(id)) == plain_name(&given.to)
                    && handouts.accepted.contains(id)
            })
        })
}

/// What an asker hears when the user stopped the member it asked.
fn stopped_reply_text(work_so_far: &str) -> String {
    let work = match js_trim(work_so_far) {
        "" => "(nothing yet)",
        work => work,
    };
    format!(
        "{}\nWork so far:\n{work}",
        "[The user stopped this run before it finished; do not restart it unless the user asks]"
    )
}

/// Who hears what when a request settles.
#[derive(Default)]
struct Told {
    stopped: Option<(String, Reply)>,
    report: Option<(String, Reply)>,
    mentions: HashMap<String, Vec<Reply>>,
    manager: Option<(String, Reply)>,
}

fn is_for_user(send: &Send, names: &[&str]) -> bool {
    send.ask.is_some() || mentions_user(&send.message, names)
}

/// Whether the chat holds this message for the user since the request began: the same question,
/// however it is worded around, or else the same words.
fn user_has(log: &[Message], request: &Request, send: &Send) -> bool {
    log.iter().any(|message| {
        message.for_user
            && message.sender_id.as_ref() == Some(&request.agent_id)
            && message.at >= request.created_at
            && match &send.ask {
                Some(ask) => message
                    .ask
                    .as_ref()
                    .is_some_and(|had| same_key(&had.question, &ask.question)),
                None => message.text == send.message,
            }
    })
}

/// Posts what the manager's `team_send` calls tell or ask the user, of a run whose answer is not
/// posted. Returns the new messages.
pub fn keep_user_messages(
    state: &mut State,
    request_id: &str,
    sends: &[Send],
    stamp: &mut Stamp,
) -> Vec<Message> {
    let Some(request) = state.request(request_id).cloned() else {
        return Vec::new();
    };
    let is_manager = state
        .group(&request.group_id)
        .is_some_and(|group| group.is_manager(&request.agent_id));
    if !is_manager {
        return Vec::new();
    }
    let names: Vec<&str> = state
        .members(&request.group_id)
        .map(|member| member.name.as_str())
        .collect();
    let log = state.log(&request.group_id);
    let kept: Vec<Message> = sends
        .iter()
        .filter(|send| is_for_user(send, &names) && !user_has(log, &request, send))
        .map(|send| Message {
            id: stamp.id(),
            role: "agent".into(),
            text: send.message.clone(),
            at: stamp.at.into(),
            sender_id: Some(request.agent_id.clone()),
            visibility: Some("group".into()),
            for_user: true,
            ask: send.ask.clone(),
            ..Message::default()
        })
        .collect();
    state.log_mut(&request.group_id).extend(kept.clone());
    kept
}

/// `settleGroupRequest`: posts the session's answer and settles the agent. A request that no longer
/// runs is left as it is, and `false` comes back.
#[expect(
    clippy::too_many_lines,
    reason = "one settle writes one consistent state"
)]
pub fn settle_request(state: &mut State, input: &Settle, stamp: &mut Stamp) -> bool {
    let Some(request) = state
        .request(input.request_id)
        .filter(|request| request.is_running() || input.revive)
        .cloned()
    else {
        return false;
    };
    let group: Option<Group> = state.group(&request.group_id).cloned();
    let sender = state.agent(&request.agent_id).cloned();
    let sender_name = sender
        .as_ref()
        .map(|agent| agent.name.clone())
        .unwrap_or_default();
    // A run that stopped without a provider error is stopped work, not a failure.
    let stopped_without_failure = !input.succeeded
        && input.failure.is_none()
        && matches!(input.status, Some("interrupted" | "cancelled"));
    let stopped_run = !input.succeeded && input.work_so_far.is_some();
    let depth = request.depth.unwrap_or(0) + 1;
    let limit = group.as_ref().map_or(0, |group| state.handoff_limit(group));
    let is_manager = group
        .as_ref()
        .is_some_and(|group| group.is_manager(&request.agent_id));

    // The manager's queue changes apply before its hand-offs, so a card it made and handed out in
    // one turn is there to take.
    let queued = if !input.succeeded || input.queue_ops.is_empty() {
        QueueChanged::default()
    } else if !is_manager {
        QueueChanged {
            notes: vec![msg("Only the team manager can queue tasks.", &[])],
            ..QueueChanged::default()
        }
    } else {
        let change = QueueChange {
            group_id: &request.group_id,
            manager_id: &request.agent_id,
            parent_task_id: request.handoff_task_id.as_deref(),
            depth,
            handoff_limit: Some(limit),
            stopped_task_ids: stopped_task_ids(state),
            by_user: false,
        };
        apply_queue_ops(state, &change, input.queue_ops, stamp)
    };

    let team = {
        let others: Vec<&Agent> = if group.is_some() {
            state
                .members(&request.group_id)
                .filter(|member| member.id != request.agent_id)
                .collect()
        } else {
            Vec::new()
        };
        let task_id = request.handoff_task_id.as_deref();
        Team {
            others,
            reach: group.as_ref().map_or_else(Reach::default, |group| {
                reach_of(state, group, &request.agent_id, task_id)
            }),
            sender: &sender_name,
        }
    };
    let handouts = if input.succeeded && group.is_some() {
        let sent = sent_work(state, &request, &team, input.sends, &queued);
        hand_out(
            state,
            &team,
            input.text,
            sent,
            depth > limit,
            request.handoff_task_id.as_deref(),
        )
    } else {
        Handouts::default()
    };
    let take_over = group
        .as_ref()
        .filter(|_| !input.succeeded)
        .and_then(|group| stopped_work_taken_by(state, group, &request));

    let mut notes = Vec::new();
    // Whoever asked for the work, or the manager, is told that the user stopped this run. One the
    // manager cancelled has its note in the chat already.
    let stopped_by_user =
        request.stop_requested && !input.succeeded && request.cancelled_by.is_none();
    let cancelled = request.stop_requested && !input.succeeded && request.cancelled_by.is_some();
    let handoff = state.handoff_of(&request);
    let asked_by = handoff.and_then(|task| task.assigned_by.clone());
    let manager_id = group.as_ref().and_then(|group| group.deputy_id.clone());
    let told_of_stop = asked_by
        .as_ref()
        .or(manager_id.as_ref())
        .filter(|_| stopped_by_user)
        .and_then(|id| state.agent(id))
        .filter(|agent| {
            agent.id != request.agent_id && agent.group_id.as_ref() == Some(&request.group_id)
        });
    if stopped_by_user {
        let mut values = vec![("name", json!(sender_name))];
        notes.push(match told_of_stop {
            None => msg("You stopped @{name}.", &values),
            Some(told) => {
                values.push(("manager", json!(told.name)));
                msg("You stopped @{name}; @{manager} was told.", &values)
            }
        });
    } else if stopped_run && !cancelled && take_over.is_none() {
        notes.push(msg(
            "@{name} stopped before finishing ({status}).",
            &[
                ("name", json!(sender_name)),
                ("status", json!(input.status.unwrap_or("failed"))),
            ],
        ));
    }
    notes.extend(handouts.refusals.iter().cloned());
    if let Some(taker) = take_over {
        notes.push(msg(
            "@{name} stopped before finishing; @{manager} takes over its work.",
            &[("name", json!(sender_name)), ("manager", json!(taker.name))],
        ));
    }
    if input.overstepped {
        notes.push(msg(
            "@{manager} took over a stopped member's work and did it itself instead of handing it on.",
            &[("manager", json!(sender_name))],
        ));
    }
    if handouts.too_deep {
        notes.push(too_deep_note(limit));
    }

    // Outside "Ask me first", a workflow the deputy draws is applied right away. One with
    // unreadable lines is not: replacing links wholesale would drop work.
    let workflow = extract_mermaid_block(input.text);
    let drawable = group
        .as_ref()
        .filter(|group| input.succeeded && !group.is_deleted());
    let mut apply = None;
    if let (Some(code), Some(group)) = (&workflow, drawable) {
        let errors = parse_workflow_mermaid(code).errors;
        if !errors.is_empty() {
            let lines: Vec<String> = errors
                .iter()
                .take(3)
                .map(|line| format!("`{line}`"))
                .collect();
            notes.push(msg(
                "The workflow {name} drew was not applied: these lines could not be read: {lines}. Ask for it again with those lines fixed.",
                &[
                    ("name", json!(sender_name)),
                    ("lines", json!(lines.join(", "))),
                ],
            ));
        } else if applies_workflows(&request.agent_id, group) {
            apply = Some(code.clone());
        } else {
            notes.push(msg(
                "The workflow {name} drew is only proposed: press Apply workflow under it to put it on the team canvas.",
                &[("name", json!(sender_name))],
            ));
        }
    }

    let accepted: Vec<_> = handouts
        .wanted
        .iter()
        .filter(|(id, _)| handouts.accepted.contains(id))
        .collect();
    let mut assigned: Vec<Task> = accepted
        .iter()
        .map(|(id, given)| Task {
            id: stamp.id(),
            agent_id: id.clone(),
            title: given.task.clone(),
            chat_text: given.chat_text.clone(),
            status: "queued".into(),
            progress: json!(0),
            started_at: stamp.at.into(),
            assigned_by: Some(request.agent_id.clone()),
            depth: Some(depth),
            worktree: given.worktree,
            card_batch: given.batch.clone(),
            // The work the assigner was itself asked for, so it can report back up the chain.
            parent_task_id: request.handoff_task_id.clone(),
            ..Task::default()
        })
        .collect();
    let taken_from_pool = take_pool_cards(state, &mut assigned, &request.group_id);
    // What a take-over turn hands out counts as its work: the task on its card, else the first one
    // that is on no other card.
    if let Some(takeover) = open_takeover(&state.tasks, &request.agent_id) {
        let card_of = |task: &Task| task.card.or_else(|| card_reference(&task.title));
        let own = assigned
            .iter()
            .position(|task| takeover.card.is_some() && card_of(task) == takeover.card)
            .or_else(|| assigned.iter().position(|task| card_of(task).is_none()));
        if let Some(own) = own {
            assigned[own].supersedes = Some(takeover.id.clone());
        }
    }

    let mut assignments = HashMap::<usize, Vec<TeamSendAssignment>>::new();
    for ((_, given), task) in accepted.into_iter().zip(&assigned) {
        if let Some(index) = given
            .send
            .filter(|&index| !input.sends[index].tasks.is_empty())
        {
            assignments
                .entry(index)
                .or_default()
                .push(TeamSendAssignment {
                    task_id: task.id.clone(),
                    name: given.to.clone(),
                    card: task.card.or_else(|| card_reference(&given.task)),
                    title: task_headline(&card_text(task)),
                });
        }
    }
    let log = state.log(&request.group_id);
    let mut names = team.roster();
    names.push(&sender_name);
    let posts: Vec<Message> = input
        .sends
        .iter()
        .enumerate()
        .filter(|_| input.succeeded)
        .map(|(index, send)| {
            let answered = send
                .reply
                .as_deref()
                .and_then(|reply| {
                    find_team_message_by_ref(log.iter().map(|message| message.id.as_str()), reply)
                })
                .and_then(|id| log.iter().find(|message| message.id == id));
            let mut for_user = is_manager && is_for_user(send, &names);
            // The user has it from a try of this request that did not get to answer.
            let told = for_user && user_has(log, &request, send);
            for_user &= !told;
            let hidden = told
                || !for_user
                    && send.tasks.len() < 2
                    && shown_as_handoffs(&handouts, &team, index)
                    && !team.reports_up(&send.message);
            Message {
                id: stamp.id(),
                role: "agent".into(),
                text: send.message.clone(),
                at: stamp.at.into(),
                sender_id: Some(request.agent_id.clone()),
                recipient_id: answered.and_then(|message| message.sender_id.clone()),
                reply_to_id: answered.map(|message| message.id.clone()),
                visibility: Some(if hidden { "session" } else { "group" }.into()),
                for_user,
                ask: send.ask.clone().filter(|_| is_manager && !told),
                team_send_assignments: assignments.remove(&index).unwrap_or_default(),
                ..Message::default()
            }
        })
        .collect();
    // A message the user wrote in the chat always gets an answer there, even that nothing was
    // written.
    let asked_in_chat = log.iter().any(|message| {
        message.id == request.message_id
            && message.role == "user"
            && message.sender_id.is_none()
            && message.visibility.as_deref() != Some("session")
    });
    let silent = input.silent && input.succeeded && !asked_in_chat;
    // Work the manager gave in a message has no hand-off to answer, and the manager still hears it.
    let answers_manager = asked_by.is_none()
        && request.answers_manager
        && manager_id.as_ref() != Some(&request.agent_id);
    let reports_to = if answers_manager {
        manager_id.as_ref()
    } else {
        asked_by.as_ref()
    };
    let asker = reports_to.and_then(|id| team.others.iter().find(|member| member.id == *id));
    let last_text = js_trim(input.text);
    let mut reports: Vec<&Message> = posts
        .iter()
        .filter(|post| {
            post.reply_to_id.as_ref() == Some(&request.message_id)
                || asker.is_some_and(|asker| !mentioned_member_ids(&post.text, &[asker]).is_empty())
        })
        .collect();
    // With no last message either, what it sent to the chat is all there is to report.
    if asker.is_some() && reports.is_empty() && last_text.is_empty() {
        reports = posts.iter().collect();
    }
    let repeated = posts.iter().any(|post| js_trim(&post.text) == last_text);
    let sent_instead = !posts.is_empty() && (last_text.is_empty() || repeated);
    let mut answer: Vec<&str> = reports.iter().map(|post| post.text.as_str()).collect();
    if reports.is_empty() || !(last_text.is_empty() || repeated) {
        answer.push(input.text);
    }
    let answer = answer.join("\n\n");
    let final_message = (!stopped_run).then(|| Message {
        id: stamp.id(),
        role: "agent".into(),
        text: input.text.into(),
        at: stamp.at.into(),
        sender_id: Some(request.agent_id.clone()),
        recipient_id: asked_by.clone(),
        request_id: Some(request.message_id.clone()),
        reply_to_id: Some(request.message_id.clone()),
        visibility: Some(
            if silent || sent_instead {
                "session"
            } else {
                "group"
            }
            .into(),
        ),
        is_final: true,
        workflow_applied: apply.is_some(),
        ..Message::default()
    });

    let mut told = Told::default();
    let (mentions, not_linked) = told_members(
        &team,
        &request,
        &posts,
        (reports_to, &reports),
        &assigned,
        is_manager,
    );
    if !not_linked.is_empty() {
        notes.push(msg(
            "Not told: @{from} is not linked to {names} in the team workflow.",
            &[
                ("from", json!(sender_name)),
                ("names", json!(team.names(&not_linked))),
            ],
        ));
    }
    // Work another member gave it can be reported to the manager instead: in the manager's own
    // place in the chain, and past the limit too.
    let reports_up = manager_id
        .as_deref()
        .filter(|id| !is_manager && asked_by.as_deref().is_some_and(|asker| asker != *id));
    let (mentions, past_limit): (Heard, Heard) = mentions
        .into_iter()
        .partition(|(id, _)| depth <= limit || reports_up == Some(id.as_str()));
    if !past_limit.is_empty() {
        notes.push(msg(
            "Not told: this request already went through {count} hand-offs, the team's limit, so {names} were not woken.",
            &[
                ("count", json!(limit)),
                ("names", json!(team.names(past_limit.iter().map(|(id, _)| id)))),
            ],
        ));
    }
    let chose_manager = reports.is_empty()
        && mentions
            .iter()
            .any(|(id, _)| reports_up == Some(id.as_str()))
        && input.mark.is_none_or(|mark| mark.status == "done");
    for (id, posts) in mentions {
        let up = reports_up == Some(id.as_str());
        let replies = posts.into_iter().map(|post| Reply {
            from_name: sender_name.clone(),
            text: post.text.clone(),
            message_id: Some(post.id.clone()),
            mention: Some(Mention {
                depth: if up {
                    place_of(state, request.handoff_task_id.as_deref(), &id)
                } else {
                    depth
                },
                by_manager: is_manager,
                report: up,
            }),
            ..Reply::default()
        });
        let replies = replies.collect();
        told.mentions.insert(id, replies);
    }
    let stopped_reply = Reply {
        from_name: sender_name.clone(),
        text: stopped_reply_text(input.work_so_far.unwrap_or(input.text)),
        ..Reply::default()
    };
    // Stop all stops the whole team, so the manager hears of every member it stopped.
    let team_stopped = request.team_stop
        || request
            .interrupted
            .as_ref()
            .is_some_and(|interrupted| interrupted.team_stop);
    told.manager = manager_id
        .clone()
        .filter(|id| {
            stopped_by_user
                && team_stopped
                && *id != request.agent_id
                && told_of_stop.is_none_or(|told| told.id != *id)
        })
        .map(|id| (id, stopped_reply.clone()));
    if handouts.wake_manager
        && told.manager.is_none()
        && let Some(manager) = manager_id.clone().filter(|id| id != &request.agent_id)
    {
        let targets = at_names(handouts.capped.iter().map(|(id, _)| team.name(id)));
        let max = handouts.capped.first().map_or(0, |(_, max)| *max);
        told.manager = Some((
            manager,
            Reply {
                from_name: sender_name.clone(),
                text: format!(
                    "@{sender_name} could not hand work to {targets}: the link reached its limit of {max} hand-offs. Decide how to continue."
                ),
                ..Reply::default()
            },
        ));
    }
    told.stopped = told_of_stop.map(|agent| (agent.id.clone(), stopped_reply));
    let no_report = input.failure.is_some_and(RunFailure::is_no_report) && take_over.is_none();
    // A reply that only handed the work on is not an answer yet; the asker hears the real one.
    // When a loop link refused a hand-off, the manager decides instead of waking the asker.
    let heard = (input.succeeded || no_report)
        && assigned.is_empty()
        && !chose_manager
        && !handouts.wake_manager
        && (!silent || !reports.is_empty());
    told.report = reports_to.filter(|_| heard).map(|id| {
        let message = reports.last().copied().or(final_message.as_ref());
        let reply = Reply {
            from_name: sender_name.clone(),
            text: answer.clone(),
            message_id: message.map(|message| message.id.clone()),
            // The manager's own place in the chain: rounds of messages never reach the limit.
            mention: answers_manager.then(|| Mention {
                depth: depth.saturating_sub(2),
                by_manager: false,
                report: true,
            }),
            ..Reply::default()
        };
        (id.clone(), reply)
    });

    let (waits_for, freed) = busy_members(state, &team, input, &handouts, &request);
    let handed: Vec<String> = handouts.accepted.iter().cloned().collect();

    let mut lines: Vec<Message> = final_message.into_iter().chain(posts).collect();
    notes.extend(queued.notes.iter().cloned());
    lines.extend(notes.into_iter().map(|note| stamp.note(note)));

    if let Some(code) = apply {
        apply_mermaid(
            state,
            &request.group_id,
            &request.agent_id,
            &code,
            input.harness,
            stamp,
        );
    }
    let settled = Settled {
        input,
        request: &request,
        answer,
        stopped: stopped_run || stopped_without_failure,
        stopped_run,
    };
    settle_tasks(state, &settled, &taken_from_pool, stamp.at);
    state.tasks.extend(assigned);
    if input.succeeded {
        complete_superseded(state, stamp.at);
    }
    let hit_limit = handouts.too_deep
        || queued
            .notes
            .iter()
            .any(|note| note.starts_with("Stopped handing out:"));
    let status = match (input.succeeded, hit_limit) {
        (true, true) => "waiting",
        (true, false) => "completed",
        (false, _) if stopped_without_failure => "idle",
        (false, _) => "failed",
    };
    tell(state, &request, told);
    if let Some(agent) = state.agent_mut(&request.agent_id) {
        agent.status = status.into();
        if input.succeeded {
            agent.progress = json!(100);
        }
        leave_broken_session(agent, &request, input.failure, stamp.at);
        release_backup_model(agent, &request, stamp.at);
    }
    state.log_mut(&request.group_id).extend(lines);
    for candidate in &mut state.group_requests {
        if candidate.id == request.id {
            candidate.status = match (input.succeeded, stopped_without_failure) {
                (true, _) => "done",
                (false, true) => "stopped",
                (false, false) => "failed",
            }
            .into();
            if let Some(failure) = input.failure.filter(|_| !input.succeeded) {
                // Kept so the manager's wake can say why, and so the queue skips the member until
                // its model changes.
                candidate.last_failure = Some(failure.key());
                candidate.failed_on = sender.as_ref().map(model_key_of);
            }
        } else if candidate.agent_id == request.agent_id
            && candidate.is_working()
            && candidate.created_at <= request.created_at
        {
            candidate.status = "stopped".into();
        }
    }
    if input.succeeded
        && let Some(agent) = state.agent_mut(&request.agent_id)
    {
        agent
            .waits_for
            .retain(|wait| !handed.contains(&wait.agent_id) && !waits_for.contains(&wait.agent_id));
        agent
            .waits_for
            .extend(waits_for.into_iter().map(|agent_id| WaitsFor {
                agent_id,
                depth: depth - 1,
            }));
    }
    tell_waiting(state, &request.agent_id);
    for name in &freed {
        tell_free(state, &request.agent_id, name, depth - 1);
    }
    state.updated_at = stamp.at.into();
    true
}

/// How deep in the chain an agent further up stands, so that what it hands out next counts from
/// there.
fn place_of(state: &State, task_id: Option<&str>, agent_id: &str) -> u64 {
    let mut seen = HashSet::new();
    let mut next = task_id.and_then(|id| state.task(id));
    while let Some(task) = next.filter(|task| seen.insert(task.id.as_str())) {
        if task.assigned_by.as_deref() == Some(agent_id) {
            return task.depth.unwrap_or(1).saturating_sub(1);
        }
        next = task.parent_task_id.as_deref().and_then(|id| state.task(id));
    }
    0
}

/// The members this turn wanted to hand work to, and could not because they were at work: those
/// still at it, and those that finished while the turn ran.
fn busy_members(
    state: &State,
    team: &Team,
    input: &Settle,
    handouts: &Handouts,
    request: &Request,
) -> (Vec<String>, Vec<String>) {
    let roster = team.roster();
    let mut names: Vec<String> = Vec::new();
    for send in input.refused {
        let lines = team_send_lines(&send.message, &[], &roster).tasks;
        names.extend(lines.into_iter().map(|line| line.to));
        names.extend(send.tasks.iter().map(|(_, to)| to.clone()));
    }
    let refused = handouts
        .wanted
        .iter()
        .filter(|(id, _)| !handouts.accepted.contains(id))
        .map(|(id, _)| team.name(id).to_owned());
    names.extend(refused);
    let finished_since = |id: &str| {
        state.tasks.iter().any(|task| {
            task.agent_id == id
                && task
                    .finished_at
                    .as_deref()
                    .is_some_and(|at| at > request.created_at.as_str())
        })
    };
    let (mut busy, mut freed) = (Vec::new(), Vec::new());
    for name in &names {
        let member = team
            .others
            .iter()
            .rfind(|member| plain_name(&member.name) == plain_name(name));
        if let Some(member) = member
            && !team.reach.is_report(name)
            && !handouts.accepted.contains(&member.id)
            && team.reach.can_hand_to(&member.id)
        {
            if state.has_work_out(&member.id) {
                pushed_once(&mut busy, &member.id);
            } else if finished_since(&member.id) {
                pushed_once(&mut freed, &member.name);
            }
        }
    }
    (busy, freed)
}

/// Tells whoever wanted to hand this member work while it was busy that it is free now.
pub(super) fn tell_waiting(state: &mut State, member_id: &str) {
    if state.has_work_out(member_id) {
        return;
    }
    let name = state
        .agent(member_id)
        .map(|agent| agent.name.clone())
        .unwrap_or_default();
    let mut waiting = Vec::new();
    for agent in &mut state.agents {
        if let Some(at) = (agent.waits_for.iter()).position(|wait| wait.agent_id == member_id) {
            waiting.push((agent.id.clone(), agent.waits_for.remove(at).depth));
        }
    }
    for (id, depth) in waiting {
        tell_free(state, &id, &name, depth);
    }
}

/// The reply that says a member is free again, unless its answer already says as much.
fn tell_free(state: &mut State, agent_id: &str, name: &str, depth: u64) {
    let Some(agent) = state.agent_mut(agent_id) else {
        return;
    };
    if (agent.pending_replies.iter()).any(|reply| reply.from_name == name) {
        return;
    }
    agent.pending_replies.push(Reply {
        from_name: name.to_owned(),
        text: format!("[@{name} was busy when you wanted to hand it work, and is free now. Hand it out now if it is still needed.]"),
        mention: Some(Mention {
            depth,
            by_manager: false,
            report: true,
        }),
        ..Reply::default()
    });
}

type Heard<'a> = Vec<(String, Vec<&'a Message>)>;

/// Like a person in a group chat, a `team_send` message tells every member it @mentions, and the
/// sender of the message it answers. Returns who hears which messages, and who is not linked.
fn told_members<'a>(
    team: &Team,
    request: &Request,
    posts: &'a [Message],
    (reports_to, reports): (Option<&String>, &[&Message]),
    assigned: &[Task],
    is_manager: bool,
) -> (Heard<'a>, Vec<String>) {
    let mut told: Heard = Vec::new();
    let mut not_linked = Vec::new();
    for post in posts {
        // Its `@name:` lines are hand-offs, told as tasks; only the rest of it mentions anyone.
        let sent = team_send_lines(&post.text, &[], &team.roster());
        let said = if sent.tasks.is_empty() {
            &post.text
        } else {
            &sent.brief
        };
        let mut targets = if is_manager && mentions_all(said) {
            team.others.iter().map(|member| member.id.clone()).collect()
        } else {
            mentioned_member_ids(said, &team.others)
        };
        if let Some(manager) = team.reach.manager.filter(|_| team.reports_up(&post.text)) {
            pushed_once(&mut targets, manager);
        }
        if let Some(id) = &post.recipient_id {
            pushed_once(&mut targets, id);
        }
        for id in targets {
            // Whoever asked already hears the report; a member handed a task here gets the task.
            let is_report = reports_to == Some(&id) && reports.iter().any(|r| r.id == post.id);
            if id == request.agent_id
                || is_report
                || assigned.iter().any(|task| task.agent_id == id)
                || !team.others.iter().any(|member| member.id == id)
            {
                continue;
            }
            if !team.reach.can_tell(&id) {
                pushed_once(&mut not_linked, &id);
            } else if let Some((_, heard)) = told.iter_mut().find(|(held, _)| *held == id) {
                heard.push(post);
            } else {
                told.push((id, vec![post]));
            }
        }
    }
    (told, not_linked)
}

struct Settled<'a> {
    input: &'a Settle<'a>,
    request: &'a Request,
    answer: String,
    /// The task ends as stopped, not as failed.
    stopped: bool,
    stopped_run: bool,
}

fn settle_tasks(
    state: &mut State,
    settled: &Settled,
    taken_from_pool: &HashMap<String, String>,
    at: &str,
) {
    let Settled { input, request, .. } = settled;
    let mark = input.mark.filter(|_| input.succeeded);
    let unfinished = match mark {
        Some(mark) if mark.status == "done" => None,
        Some(mark) => Some(Unfinished {
            kind: mark.status.clone(),
            note: mark.note.clone(),
        }),
        None => (input.succeeded && input.unanswered).then(|| Unfinished {
            kind: "unanswered".into(),
            note: None,
        }),
    };
    state
        .tasks
        .retain(|task| !taken_from_pool.contains_key(&task.id));
    for task in &mut state.tasks {
        // Work that waits for a card taken from the pool now waits for the hand-off that took it.
        for id in task
            .queue
            .iter_mut()
            .flat_map(|queue| queue.after_ids.iter_mut().flatten())
        {
            if let Some(by) = taken_from_pool.get(id) {
                id.clone_from(by);
            }
        }
        let handed = request.handoff_task_id.as_ref() == Some(&task.id);
        let own = task.agent_id == request.agent_id;
        // A late answer of the same run also finishes the card its earlier end left open.
        let revived =
            input.revive && handed && own && matches!(task.status.as_str(), "failed" | "stopped");
        let settles = if handed {
            task.status == "running" || revived
        } else {
            own && (task.status == "running"
                || (task.status == "queued" && task.assigned_by.is_none()))
        };
        if !settles {
            continue;
        }
        if revived {
            task.work_so_far = None;
            task.unfinished = None;
        }
        let left = unfinished.as_ref().filter(|_| handed);
        task.status = if settled.stopped || left.is_some() {
            "stopped"
        } else if input.succeeded {
            "completed"
        } else {
            "failed"
        }
        .into();
        if input.succeeded && left.is_none() {
            task.progress = json!(100);
        }
        if left.is_some() {
            task.unfinished = left.cloned();
        }
        task.finished_at = Some(at.into());
        // The partial text is work left for a taker, not this task's answer.
        if settled.stopped_run {
            task.result = String::new();
            if let Some(work) = input.work_so_far.filter(|work| !js_trim(work).is_empty()) {
                task.work_so_far = Some(work.into());
            }
        } else {
            task.result.clone_from(&settled.answer);
        }
    }
}

fn tell(state: &mut State, request: &Request, mut told: Told) {
    let told_before = request
        .interrupted
        .as_ref()
        .is_some_and(|interrupted| interrupted.told_manager);
    for agent in &mut state.agents {
        let replies = &mut agent.pending_replies;
        if let Some((_, mut reply)) = told.stopped.take_if(|(id, _)| *id == agent.id) {
            // Told when the stop held the run: the notice it has not read yet is replaced, so it
            // hears the run is stopped once; one it already read gets a short update.
            let unread = replies.iter().position(|held| {
                held.from_name == reply.from_name && held.text.starts_with(HELD_STOP_NOTICE)
            });
            match unread.filter(|_| told_before) {
                Some(unread) => replies[unread] = reply,
                None => {
                    if told_before {
                        reply.text = DISMISSED_STOP_NOTICE.into();
                    }
                    replies.push(reply);
                }
            }
        } else if let Some((_, reply)) = told.report.take_if(|(id, _)| *id == agent.id) {
            replies.push(reply);
        } else if let Some(mentions) = told.mentions.remove(&agent.id) {
            replies.extend(mentions);
        } else if let Some((_, reply)) = told.manager.take_if(|(id, _)| *id == agent.id) {
            replies.push(reply);
        }
    }
}

/// A session whose worktree could not be made has none, and the server holds every later turn in
/// it, so the member's next task starts a new one.
fn leave_broken_session(
    agent: &mut Agent,
    request: &Request,
    failure: Option<&RunFailure>,
    at: &str,
) {
    let broken = failure.is_some_and(|failure| failure.code.as_deref() == Some(NO_WORKSPACE_CODE));
    if !broken || request.thread_id.is_none() || agent.thread_id != request.thread_id {
        return;
    }
    agent.thread_id = None;
    agent.session_roster_key = None;
    agent.session_tagged = false;
    agent.worktree_removed = false;
    agent.retire_session(request.thread_id.as_deref(), &request.text, at);
}
