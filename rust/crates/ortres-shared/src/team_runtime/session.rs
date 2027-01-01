//! Whether a member's session answered its turn, and with what (`sessionTurnOutcome` of
//! `groupChat.ts`).

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use super::recovery::RunFailure;
use super::state::{Request, millis};
use super::text::join_parts;
use super::turn::{self, Cancel, Mark, QueueOp, Return, RuleChange, Run, Send, View, team_tool};
use crate::js_text::js_trim;
use crate::team_work::team_send_tasks;

const ORPHANED_REQUEST_GRACE_MS: i64 = 60_000;
/// Why the team chat ends a run it did not get an answer from; the session shows it.
pub const WORK_AFTER_HANDOFF_REASON: &str =
    "Ended by the team chat: kept working after handing off";
pub const TEAM_CANCEL_REASON: &str = "Cancelled by the team manager";

/// What an answered turn wrote and asked for.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Answer {
    pub text: String,
    /// It wrote nothing: the turn stays out of the team chat.
    pub silent: bool,
    pub queue_ops: Vec<QueueOp>,
    pub cancels: Vec<Cancel>,
    pub returns: Vec<Return>,
    pub mark: Option<Mark>,
    pub rules: Vec<RuleChange>,
    pub sends: Vec<Send>,
    /// `team_send` calls the server refused.
    pub refused: Vec<Send>,
    /// A take-over turn edited files or ran a write command instead of handing the work on.
    pub overstepped: bool,
    /// The run is still going but looping: settle and stop it, with this shown in the session.
    pub stop_run: Option<&'static str>,
}

/// How a run ended without an answer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Failure {
    pub status: String,
    pub text: String,
    pub failure: Option<RunFailure>,
    /// The server or the agent's process died under the run; nobody stopped it.
    pub process_lost: bool,
    /// Its card removals and rule changes; the server answered them, so the stop keeps them.
    pub removals: Vec<QueueOp>,
    pub rules: Vec<RuleChange>,
    /// Its `team_send` calls the server accepted, for what they tell the user.
    pub sends: Vec<Send>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Pending,
    Answered(Answer),
    Failed(Failure),
    /// The message waits in the session's queue. `held`: only a client action starts it; `busy`:
    /// another run is still going.
    Queued {
        run_id: String,
        held: bool,
        busy: bool,
    },
}

fn is_active(run: &Run) -> bool {
    matches!(
        run.status.as_str(),
        "preparing" | "starting" | "running" | "waiting"
    )
}

fn has_failed(run: &Run) -> bool {
    matches!(
        run.status.as_str(),
        "failed" | "interrupted" | "cancelled" | "rolled_back"
    )
}

/// The run that answers a message: after a server restart cancels a run, a continuation run answers
/// in its place.
fn answering_run<'a>(view: &'a View, turn_message_id: &str) -> Option<&'a Run> {
    let of = |id: &str| view.runs.iter().find(|run| run.user_message_id == id);
    let mut run = of(turn_message_id)?;
    let mut seen = HashSet::new();
    while has_failed(run) && seen.insert(&run.id) {
        match of(&format!("message:restart-continuation:{}", run.id)) {
            Some(next) => run = next,
            None => break,
        }
    }
    Some(run)
}

/// `isOrphanedRunningRequest`: a running request whose turn never reached the server, or fell out
/// of its history, while the thread is idle.
pub fn is_orphaned(view: &View, request: &Request, now_ms: i64) -> bool {
    let Some(turn) = request
        .turn_message_id
        .as_deref()
        .filter(|_| request.is_working())
    else {
        return false;
    };
    let since = request
        .dispatched_at
        .as_ref()
        .unwrap_or(&request.created_at);
    !view.runs.is_empty()
        && answering_run(view, turn).is_none()
        && !view
            .runs
            .iter()
            .any(|run| is_active(run) || run.status == "queued")
        && millis(since).is_some_and(|since| now_ms - since >= ORPHANED_REQUEST_GRACE_MS)
}

/// `sendHandsOutWork`: board cards, or `@name: what to do` lines.
pub fn hands_out_work(message: Option<&str>, has_cards: bool) -> bool {
    has_cards || message.is_some_and(|message| !team_send_tasks(message).is_empty())
}

/// `workAfterHandoff`: whether the run called another tool, not a team one, after a `team_send` that
/// hands out work.
fn works_after_handoff(view: &View, run_id: &str) -> bool {
    let mut handed_out = false;
    for item in view.items(run_id) {
        let is_tool = matches!(
            item.kind.as_str(),
            "dynamic_tool" | "command_execution" | "file_change" | "file_search" | "web_search"
        );
        if !is_tool || item.status == "failed" {
            continue;
        }
        let tool = team_tool(&item.tool_name).filter(|tool| *tool != "team_task_status");
        if handed_out && tool.is_none() {
            return true;
        }
        if item.kind == "dynamic_tool" && tool == Some("team_send") {
            let cards = item.input["tasks"].as_array();
            handed_out |= hands_out_work(
                item.input["message"].as_str(),
                cards.is_some_and(|cards| !cards.is_empty()),
            );
        }
    }
    false
}

static WRITE_COMMAND: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"(?i)(?-u:\b)git\s+(?:add|commit|push|checkout|switch|merge|rebase|reset|restore|cherry-pick|apply)(?-u:\b)").ok()
});
static ACTION_BLOCK: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)```(?:tasks?|mermaid)[^\n`]*\n(?s:.*?)```").ok());

/// Whether a take-over turn edited files or wrote to git instead of handing the work on.
fn worked_itself(view: &View, run_id: &str) -> bool {
    view.items(run_id)
        .filter(|item| item.status != "failed")
        .any(|item| {
            item.kind == "file_change"
                || (item.kind == "command_execution"
                    && WRITE_COMMAND
                        .as_ref()
                        .is_some_and(|write| write.is_match(&item.title)))
        })
}

/// `finalReply`: a run's last message. The ones before it are progress notes and stay in the
/// session; a tasks or mermaid block written in one of them is kept.
fn final_reply(texts: &[&str]) -> String {
    let parts: Vec<&str> = texts
        .iter()
        .map(|text| js_trim(text))
        .filter(|text| !text.is_empty())
        .collect();
    let Some((last, earlier)) = parts.split_last() else {
        return String::new();
    };
    let mut kept = vec![*last];
    if let Some(block) = ACTION_BLOCK.as_ref() {
        kept.extend(
            earlier
                .iter()
                .flat_map(|part| block.find_iter(part))
                .map(|found| found.as_str())
                .filter(|block| !last.contains(block)),
        );
    }
    join_parts(kept, "\n\n")
}

fn run_failure(view: &View, run_id: &str) -> Option<RunFailure> {
    let failure = &view
        .items(run_id)
        .rfind(|item| item.kind == "error")?
        .failure;
    Some(RunFailure {
        class: failure["class"].as_str()?.into(),
        message: failure["message"].as_str()?.into(),
        code: failure
            .get("code")
            .and_then(Value::as_str)
            .map(str::to_owned),
    })
}

/// `sessionTurnOutcome`: whether the session finished the turn started by `turn_message_id`.
pub fn turn_outcome(view: &View, turn_message_id: &str, takeover: bool) -> Outcome {
    let Some(run) = answering_run(view, turn_message_id) else {
        return Outcome::Pending;
    };
    if run.status == "queued" {
        return Outcome::Queued {
            run_id: run.id.clone(),
            held: run.queue_held,
            busy: view.runs.iter().any(is_active),
        };
    }
    let replies: Vec<_> = view
        .messages
        .iter()
        .filter(|message| message.run_id.as_ref() == Some(&run.id) && message.role == "assistant")
        .collect();
    let failed = has_failed(run);
    let completed = run.status == "completed";
    let looping = !completed && !failed && works_after_handoff(view, &run.id);
    if completed || looping {
        if completed && replies.iter().any(|message| message.streaming) {
            return Outcome::Pending;
        }
        let texts: Vec<&str> = replies
            .iter()
            .filter(|message| !message.streaming)
            .map(|message| message.text.as_str())
            .collect();
        let text = final_reply(&texts);
        let sends = turn::sends(view, &run.id);
        let queue_ops = turn::queue_ops(view, &run.id);
        return Outcome::Answered(Answer {
            silent: text.is_empty(),
            text,
            overstepped: takeover
                && queue_ops.is_empty()
                && !sends
                    .iter()
                    .any(|send| hands_out_work(Some(&send.message), !send.tasks.is_empty()))
                && worked_itself(view, &run.id),
            queue_ops,
            cancels: turn::cancels(view, &run.id),
            returns: turn::returns(view, &run.id),
            mark: turn::task_mark(view, &run.id),
            rules: turn::rule_changes(view, &run.id),
            sends,
            refused: turn::refused_sends(view, &run.id),
            stop_run: looping.then_some(WORK_AFTER_HANDOFF_REASON),
        });
    }
    if !failed {
        return Outcome::Pending;
    }
    let mut removals = turn::queue_ops(view, &run.id);
    removals.retain(|op| matches!(op, QueueOp::Remove { .. }));
    Outcome::Failed(Failure {
        status: run.status.clone(),
        text: join_parts(replies.iter().map(|message| js_trim(&message.text)), "\n\n"),
        failure: run_failure(view, &run.id),
        // A Stop the server did not live to finish leaves its interrupt request.
        process_lost: run.status == "cancelled"
            && run.started_at.is_some()
            && !view
                .items(&run.id)
                .any(|item| item.kind == "run_interrupt_request"),
        removals,
        rules: turn::rule_changes(view, &run.id),
        sends: turn::sends(view, &run.id),
    })
}
