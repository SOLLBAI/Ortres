//! Which rows of a thread's timeline show, and which hide behind a turn's fold. From
//! `apps/web/src/components/chat/MessagesTimeline.logic.ts` and `apps/web/src/session-logic.ts`.

mod entry;
mod final_answers;
mod folds;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

pub use self::entry::Entry;
use self::entry::{Kind, WorkKind};
pub use self::folds::{Fold, FoldLabel};
use crate::composer_dispatch::is_compact_command;
use crate::store::{Row, ThreadProjection};
use crate::thread_workflows::{active_run, activity_run, is_active_run, run_status};
use ortres_shared::date_parse::date_parse;

/// `ToolCallVisibility`
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ToolCallVisibility {
    #[default]
    ShowAll,
    HideSuccessful,
    HideAll,
    /// Only what the user sent and the answers.
    Zen,
}

impl ToolCallVisibility {
    pub fn from_setting(value: &str) -> Self {
        match value {
            "hideSuccessful" => Self::HideSuccessful,
            "hideAll" => Self::HideAll,
            "zen" => Self::Zen,
            _ => Self::ShowAll,
        }
    }

    /// `workEntryHiddenByToolCallVisibility`
    fn hides(self, entry: &Entry) -> bool {
        let Kind::Work(work) = &entry.kind else {
            return false;
        };
        work.kind == WorkKind::Tool
            && match self {
                Self::HideAll => true,
                Self::HideSuccessful => work.completed && !work.failed,
                Self::ShowAll | Self::Zen => false,
            }
    }
}

/// How one entry shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EntryState {
    pub hidden: bool,
    /// The header that stands before the entry, hidden or not.
    pub turn_fold: Option<Fold>,
    pub attempt_fold: Option<Fold>,
    /// Shows when it was sent or answered.
    pub has_time: bool,
}

/// What the thread is doing, as far as its folds depend on it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Activity {
    /// The newest run and its status.
    pub run: Option<(String, String)>,
    pub working: bool,
}

impl Activity {
    pub fn read(projection: &ThreadProjection) -> Self {
        let run = activity_run(projection);
        // A held queued run is never the activity run.
        let run_works = |run: &Row| is_active_run(run) || run_status(run) == "queued";
        Self {
            run: run.map(|run| (run.id().to_owned(), run_status(run).to_owned())),
            working: run.is_some_and(run_works) || is_runless_work_active(projection),
        }
    }
}

/// `deriveRunlessWorkStartedAt`: a subagent thread the provider made has no runs of its own.
fn is_runless_work_active(projection: &ThreadProjection) -> bool {
    let thread = &projection.thread;
    let is_native_subagent = thread.str("creationSource") == Some("provider")
        && thread
            .get("lineage")
            .is_some_and(|lineage| lineage["relationshipToParent"] == "subagent");
    is_native_subagent
        && projection
            .nodes
            .iter()
            .rfind(|node| node.str("kind") == Some("root_turn") && node.str("runId").is_none())
            .is_some_and(|node| {
                matches!(node.str("status"), Some("pending" | "running" | "waiting"))
                    && node.str("startedAt").is_some()
            })
}

/// What is known about the thread around its entries.
struct Scene<'a> {
    entries: &'a [Entry],
    /// The entries the visibility setting leaves, in order.
    shown: Vec<usize>,
    /// The superseded attempt an entry belongs to.
    attempts: Vec<Option<&'a Row>>,
    run: Option<&'a Row>,
    working: bool,
    runless_work: bool,
    /// The run that has not settled: its work stays in view.
    unsettled: Option<&'a str>,
    pending_approvals: HashSet<&'a str>,
}

/// `resolveAttempt`, for superseded attempts only: no other attempt changes how an entry shows.
fn superseded_attempts<'a>(
    entries: &[Entry],
    projection: &'a ThreadProjection,
) -> Vec<Option<&'a Row>> {
    let is_superseded = |attempt: &Row| attempt.str("status") == Some("superseded");
    if !projection.attempts.iter().any(is_superseded) {
        return vec![None; entries.len()];
    }
    let by_root: HashMap<&str, &Row> = projection
        .attempts
        .iter()
        .filter_map(|attempt| Some((attempt.str("rootNodeId")?, attempt)))
        .collect();
    let nodes: HashMap<&str, &Row> = projection.nodes.iter().map(|row| (row.id(), row)).collect();
    let find = |entry: &Entry| {
        let run = entry.run.as_deref()?;
        let of_run = |node: &str| {
            by_root
                .get(node)
                .copied()
                .filter(|attempt| attempt.str("runId") == Some(run))
        };
        let mut next = entry.node.as_deref();
        let mut visited = HashSet::new();
        while let Some(id) = next.filter(|id| visited.insert(*id)) {
            if let Some(attempt) = of_run(id) {
                return Some(attempt);
            }
            let node = nodes.get(id)?;
            if let Some(attempt) = node.str("rootNodeId").and_then(of_run) {
                return Some(attempt);
            }
            next = node.str("parentNodeId");
        }
        None
    };
    entries
        .iter()
        .map(|entry| find(entry).filter(|attempt| is_superseded(attempt)))
        .collect()
}

/// `turnEnded`: the provider finished although the run still settles.
fn turn_ended(projection: &ThreadProjection, run: &Row) -> bool {
    let Some(attempt) = run.str("activeAttemptId").filter(|_| is_active_run(run)) else {
        return false;
    };
    projection
        .provider_turns
        .iter()
        .filter(|turn| turn.str("runAttemptId") == Some(attempt))
        .max_by_key(|turn| turn.get("ordinal").and_then(serde_json::Value::as_i64))
        .is_some_and(|turn| !matches!(turn.str("status"), Some("pending" | "running")))
}

/// Entries that never show: an answer already told by its question is one of them.
fn told_answers(entries: &[Entry]) -> HashSet<usize> {
    let mut answers = entries.iter().enumerate().filter_map(|(index, entry)| {
        let Kind::User {
            answers: Some(request),
            ..
        } = &entry.kind
        else {
            return None;
        };
        Some((index, request, &entry.run))
    });
    let Some(first) = answers.next() else {
        return HashSet::new();
    };
    let questions: HashSet<_> = entries
        .iter()
        .filter_map(|entry| match &entry.kind {
            Kind::Work(work) => Some((work.answered.as_ref()?, &entry.run)),
            _ => None,
        })
        .collect();
    std::iter::once(first)
        .chain(answers)
        .filter(|(_, request, run)| questions.contains(&(*request, *run)))
        .map(|(index, ..)| index)
        .collect()
}

/// `deriveMessagesTimelineRows`, one state for each entry. `expanded` holds the keys of the folds
/// the reader opened.
pub fn entry_states(
    entries: &[Entry],
    projection: &ThreadProjection,
    visibility: ToolCallVisibility,
    expanded: &HashSet<String>,
) -> Vec<EntryState> {
    let run = activity_run(projection);
    let unsettled = unsettled_run(projection);
    let told = told_answers(entries);
    let mut scene = Scene {
        entries,
        shown: (0..entries.len())
            .filter(|index| !matches!(entries[*index].kind, Kind::Never) && !told.contains(index))
            .collect(),
        attempts: superseded_attempts(entries, projection),
        run,
        working: Activity::read(projection).working,
        runless_work: is_runless_work_active(projection),
        unsettled,
        pending_approvals: projection
            .runtime_requests
            .iter()
            .filter(|request| request.str("status") == Some("pending"))
            .map(Row::id)
            .collect(),
    };
    if visibility == ToolCallVisibility::Zen {
        let ended = run.is_some_and(|run| turn_ended(projection, run));
        scene.shown = scene.final_answers_only(ended);
    } else {
        scene
            .shown
            .retain(|index| !visibility.hides(&entries[*index]));
    }

    let mut states = vec![
        EntryState {
            hidden: true,
            ..EntryState::default()
        };
        entries.len()
    ];
    for index in &scene.shown {
        states[*index].hidden = matches!(entries[*index].kind, Kind::Event(entry::Event::Stopping));
    }
    let active = scene.active_response_runs();
    let answers = scene.terminal_answers();
    for index in &scene.shown {
        let entry = &entries[*index];
        states[*index].has_time = match &entry.kind {
            Kind::User { .. } => true,
            Kind::Assistant { streaming, .. } => {
                let answering = match &entry.run {
                    Some(run) => active.contains(&**run),
                    None => scene.working && scene.runless_work,
                };
                !streaming && !answering && answers.contains(index)
            }
            _ => false,
        };
    }
    scene.fold(
        &mut states,
        &active,
        &answers,
        visibility == ToolCallVisibility::Zen,
        expanded,
    );
    states
}

impl<'a> Scene<'a> {
    fn shown_entries(&self) -> impl DoubleEndedIterator<Item = (usize, &'a Entry)> + '_ {
        self.shown
            .iter()
            .map(|index| (*index, &self.entries[*index]))
    }

    /// `lastResponseBoundaryIndex`, as a place in `shown`.
    fn last_prompt(&self) -> Option<usize> {
        self.shown
            .iter()
            .rposition(|index| self.entries[*index].starts_response())
    }

    /// `deriveActiveVisualResponseRunIds`
    fn active_response_runs(&self) -> HashSet<&'a str> {
        let mut runs: HashSet<&str> = self.unsettled.into_iter().collect();
        if self.working && !runs.is_empty() {
            let from = self.last_prompt().map_or(0, |at| at + 1);
            let entries = self.shown[from..].iter();
            runs.extend(entries.filter_map(|index| self.entries[*index].run.as_deref()));
        }
        runs
    }

    /// `deriveTerminalAssistantMessageIds`: the last answer to each prompt.
    fn terminal_answers(&self) -> HashSet<usize> {
        #[derive(PartialEq, Eq, Hash)]
        enum Response<'a> {
            Run(&'a str),
            Runless(usize),
        }
        let mut prompts = 0;
        let mut last = HashMap::new();
        for (index, entry) in self.shown_entries() {
            match &entry.kind {
                Kind::User { .. } => prompts += 1,
                Kind::Assistant { .. } => {
                    let response = match &entry.run {
                        Some(run) => Response::Run(run),
                        None => Response::Runless(prompts),
                    };
                    last.insert(response, index);
                }
                _ => {}
            }
        }
        last.into_values().collect()
    }

    fn is_pending_approval(&self, entry: &Entry) -> bool {
        matches!(&entry.kind, Kind::Work(work) if work
            .approval
            .as_deref()
            .is_some_and(|request| self.pending_approvals.contains(request)))
    }
}

/// What the row at the end of a working timeline says when no step shows activity (the
/// `thinking` row of `deriveMessagesTimelineRows`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveRow {
    Thinking,
    /// The run has done nothing since launching this many subagents, which still run.
    WaitingOnSubagents(usize),
}

/// `has_activity`: a step at the end already shows what the agent does.
pub fn live_row(
    entries: &[Entry],
    projection: &ThreadProjection,
    has_activity: bool,
) -> Option<LiveRow> {
    let run = activity_run(projection);
    if has_activity
        || !Activity::read(projection).working
        || run.is_some_and(|run| turn_ended(projection, run))
        || projection.runtime_requests.iter().any(is_pending_approval)
    {
        return None;
    }
    let mut shown = entries
        .iter()
        .rev()
        .filter(|entry| !matches!(entry.kind, Kind::Never));
    if let Some(Kind::Assistant {
        streaming: true, ..
    }) = shown.clone().next().map(|entry| &entry.kind)
    {
        return None;
    }
    let unsettled = unsettled_run(projection);
    let of_run = |entry: &&Entry| entry.run.as_deref() == unsettled;
    if unsettled.is_some() && compacts(entries.iter().filter(of_run), projection, unsettled) {
        return None;
    }
    let mut waiting = 0;
    if let Some(run) = unsettled {
        for entry in shown.by_ref() {
            match &entry.kind {
                // The run's own finished reply is the parent parking on the children.
                Kind::Assistant {
                    streaming: false, ..
                } if entry.run.as_deref() == Some(run) => {}
                Kind::Event(entry::Event::Subagent { live, .. })
                    if entry.run.as_deref() == Some(run) =>
                {
                    waiting += usize::from(*live);
                }
                _ => break,
            }
        }
    }
    Some(match waiting {
        0 => LiveRow::Thinking,
        waiting => LiveRow::WaitingOnSubagents(waiting),
    })
}

/// Where the row that says how long the agent works stands, as the number of entries before it,
/// and since when it works (the `working` row of `deriveMessagesTimelineRows`).
pub fn working_row(
    entries: &[Entry],
    projection: &ThreadProjection,
) -> Option<(usize, Option<i64>)> {
    if !Activity::read(projection).working {
        return None;
    }
    let unsettled = unsettled_run(projection);
    let of_run = |entry: &&Entry| entry.run.as_deref() == unsettled;
    if unsettled.is_some() && compacts(entries.iter().filter(of_run), projection, unsettled) {
        return None;
    }
    let boundary = entries.iter().rposition(Entry::starts_response);
    let started = activity_run(projection)
        .and_then(|run| run.str("startedAt").or_else(|| run.str("requestedAt")))
        .and_then(date_parse);
    Some((boundary.map_or(0, |boundary| boundary + 1), started))
}

fn is_pending_approval(request: &Row) -> bool {
    request.str("status") == Some("pending")
        && !matches!(
            request.str("kind"),
            Some("user_input" | "auth_refresh" | "dynamic_tool_call")
        )
}

/// Whether the compaction row already shows what the run does: one is running, or the run is a
/// bare `/compact`.
fn compacts<'a>(
    mut of_run: impl Iterator<Item = &'a Entry> + Clone,
    projection: &ThreadProjection,
    run: Option<&str>,
) -> bool {
    let compaction = |entry: &Entry| match &entry.kind {
        Kind::Work(work) if work.kind == WorkKind::Compaction => Some(work.active),
        _ => None,
    };
    if of_run.clone().any(|entry| compaction(entry) == Some(true)) {
        return true;
    }
    let asked_to = projection.visible_turn_items.iter().any(|row| {
        row.item.str("runId") == run
            && row.item.str("type") == Some("user_message")
            && is_compact_command(row.item.str("text").unwrap_or_default())
    });
    asked_to
        && of_run
            .all(|entry| compaction(entry).is_some() || matches!(entry.kind, Kind::User { .. }))
}

/// The run whose work stays in view.
fn unsettled_run(projection: &ThreadProjection) -> Option<&str> {
    active_run(projection)
        .or_else(|| {
            activity_run(projection).filter(|run| {
                run.str("completedAt").is_none()
                    || matches!(run_status(run), "running" | "starting" | "waiting")
            })
        })
        .map(Row::id)
}

fn shared(item: &Row, key: &str) -> Option<Arc<str>> {
    item.str(key).map(Arc::from)
}
