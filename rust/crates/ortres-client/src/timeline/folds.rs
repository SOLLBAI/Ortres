//! A settled turn's work folds behind one header, and so does an attempt another replaced.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use ortres_shared::orchestration_timing::parse_time_ms;

use super::entry::{Card, Entry, Event, Kind, WorkKind};
use super::{EntryState, Scene};
use crate::thread_workflows::run_status;

/// What a header says; the times are milliseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FoldLabel {
    Worked(Option<i64>),
    Stopped(Option<i64>),
    /// Work after a message sent while the agent worked.
    Continued(Option<i64>),
    Superseded,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Fold {
    pub key: Arc<str>,
    pub label: FoldLabel,
    pub expanded: bool,
    /// Items in it whose work the server left out of the page.
    pub deferred: Vec<Arc<str>>,
}

#[derive(Default)]
struct Group {
    entries: Vec<usize>,
    answer: Option<usize>,
    streaming: bool,
    /// When its prompt was sent.
    started: Option<i64>,
    anchor: usize,
    /// Where in `entries` the work after each message sent meanwhile starts, and that message.
    steers: Vec<(usize, usize)>,
}

fn elapsed(start: Option<i64>, end: Option<i64>) -> Option<i64> {
    Some((end? - start?).max(0))
}

impl<'a> Scene<'a> {
    /// `failedTimelineRunIds`
    fn failed_runs(&self) -> HashSet<&'a str> {
        let latest = self.run.filter(|run| run_status(run) == "failed");
        self.shown_entries()
            .filter(|(_, entry)| entry.fails_run)
            .filter_map(|(_, entry)| entry.run.as_deref())
            .chain(latest.map(|run| run.id()))
            .collect()
    }

    /// `liveSubagentCardEntryIds`: subagents started together show while any of them works.
    fn live_subagents(&self) -> HashSet<usize> {
        let mut live = HashSet::new();
        let mut batch: Vec<usize> = Vec::new();
        let mut batch_of = None;
        let mut works = false;
        for (index, entry) in self.shown_entries() {
            let Kind::Event(Event::Subagent {
                turn,
                live: is_live,
            }) = &entry.kind
            else {
                live.extend(batch.drain(..).filter(|_| works));
                works = false;
                continue;
            };
            let of = Some((&entry.run, turn));
            if batch_of != of {
                live.extend(batch.drain(..).filter(|_| works));
                works = false;
                batch_of = of;
            }
            batch.push(index);
            works |= is_live;
        }
        live.extend(batch.into_iter().filter(|_| works));
        live
    }

    /// `timelineEntryFoldRunId`, before a prompt without a run stands in for it.
    fn can_fold(entry: &Entry) -> bool {
        match &entry.kind {
            Kind::Assistant { .. } => true,
            Kind::Work(work) => work.kind != WorkKind::SystemNotice,
            Kind::Event(event) => matches!(event, Event::Resource | Event::Subagent { .. }),
            _ => false,
        }
    }

    /// The first half of `deriveTurnFolds`. Also returns the runs without an id that failed.
    fn groups(&self, answers: &HashSet<usize>) -> (HashMap<Arc<str>, Group>, HashSet<Arc<str>>) {
        let mut prompts: HashMap<&str, usize> = HashMap::new();
        for (at, index) in self.shown.iter().enumerate() {
            let entry = &self.entries[*index];
            if let Some(run) = entry.run.as_deref().filter(|_| entry.starts_response()) {
                prompts.entry(run).or_insert(at);
            }
        }
        let mut groups: HashMap<Arc<str>, Group> = HashMap::new();
        let mut failed = HashSet::new();
        let mut runless: Option<Arc<str>> = None;
        let mut response: Option<Arc<str>> = None;
        let mut boundary = None;
        for (at, index) in self.shown.iter().enumerate() {
            let entry = &self.entries[*index];
            if entry.starts_response() {
                boundary = self.shown.get(at + 1).map(|next| (entry.created, *next));
                runless = match entry.run {
                    Some(_) => None,
                    None => Some(format!("runless:{}", entry.id).into()),
                };
                response = entry.run.clone().or_else(|| runless.clone());
                continue;
            }
            if entry.is_steer() {
                let run = entry.run.as_ref().or(response.as_ref());
                if let Some(group) = run.and_then(|run| groups.get_mut(run)) {
                    let start = group.entries.len();
                    // Messages in a row split once, after the last of them.
                    group.steers.retain(|(held, _)| *held != start);
                    group.steers.push((start, *index));
                }
                continue;
            }
            if !Self::can_fold(entry) {
                continue;
            }
            let Some(own) = entry.run.as_ref().or(runless.as_ref()) else {
                continue;
            };
            // Resumed subagents keep their position and fold with their original turn.
            let is_early = prompts.get(&**own).is_some_and(|prompt| *prompt > at);
            let run = response.as_ref().filter(|_| is_early).unwrap_or(own);
            if Some(run) == runless.as_ref() && entry.fails_run {
                failed.insert(Arc::clone(run));
            }
            let group = groups.entry(Arc::clone(run)).or_insert_with(|| {
                let (started, anchor) = boundary.take().unwrap_or((None, *index));
                Group {
                    started,
                    anchor,
                    ..Group::default()
                }
            });
            group.entries.push(*index);
            if let Kind::Assistant { streaming, .. } = entry.kind {
                if answers.contains(index) {
                    group.answer = Some(*index);
                }
                group.streaming |= streaming;
            }
        }
        (groups, failed)
    }

    /// What a closed fold of this turn hides, by place in `group.entries`.
    fn hidden_in(
        &self,
        group: &Group,
        live_subagents: &HashSet<usize>,
        retained: &HashSet<usize>,
    ) -> HashSet<usize> {
        let answer_at = group
            .answer
            .and_then(|answer| group.entries.iter().position(|index| *index == answer))
            .unwrap_or(group.entries.len());
        let is_compaction =
            |index: usize| self.entries[index].work_kind() == Some(WorkKind::Compaction);
        let last_compaction = group
            .entries
            .iter()
            .rfind(|index| is_compaction(**index))
            .copied();
        let last_shown = self.shown.last().copied();
        let hides = |(at, index): (usize, &usize)| {
            let entry = &self.entries[*index];
            let hides = match &entry.kind {
                _ if group.answer == Some(*index)
                    || last_compaction == Some(*index)
                    || live_subagents.contains(index)
                    || retained.contains(index) =>
                {
                    false
                }
                Kind::Work(work) if work.kind == WorkKind::Compaction => true,
                Kind::Work(work) => {
                    // A thought ends once something follows it.
                    let active = work.active
                        && (work.kind != WorkKind::Reasoning || last_shown == Some(*index));
                    work.kind != WorkKind::Notification
                        && work.answered.is_none()
                        && (at <= answer_at || (!active && !work.failed))
                }
                Kind::Event(Event::Resource) => false,
                _ => at <= answer_at,
            };
            hides.then_some(at)
        };
        group.entries.iter().enumerate().filter_map(hides).collect()
    }

    /// `computeElapsedMs` of a whole turn.
    fn turn_time(&self, run: &str, group: &Group, late: &HashSet<usize>) -> Option<i64> {
        let time = |key: &str| {
            let latest = self.run.filter(|latest| latest.id() == run)?;
            parse_time_ms(latest.str(key)?)
        };
        if let (Some(start), Some(end)) = (time("startedAt"), time("completedAt")) {
            return elapsed(Some(start), Some(end));
        }
        let end_of = |index: usize| self.entries[index].end;
        let last = group
            .entries
            .iter()
            .rfind(|index| !late.contains(index))
            .or(group.entries.last())
            .and_then(|index| end_of(*index));
        let first = group
            .entries
            .first()
            .and_then(|index| self.entries[*index].created);
        elapsed(
            group.started.or(first),
            group.answer.and_then(end_of).max(last),
        )
    }

    /// The headers of one turn: the first stands for the whole turn, and each message sent
    /// meanwhile starts another below it. With each go the places in `group.entries` it covers.
    fn segments(
        &self,
        run: &str,
        group: &Group,
        hidden: &HashSet<usize>,
    ) -> Vec<(usize, Arc<str>, FoldLabel, Range<usize>)> {
        let hides_work = |mut range: Range<usize>| {
            range.any(|at| {
                let kind = self.entries[group.entries[at]].work_kind();
                hidden.contains(&at) && kind != Some(WorkKind::Compaction)
            })
        };
        let all = group.entries.len();
        if !hides_work(0..all) {
            return Vec::new();
        }
        // Subagents started after the answer add no time to the turn.
        let answer_at = group
            .answer
            .and_then(|answer| group.entries.iter().position(|index| *index == answer))
            .unwrap_or(all);
        let late: HashSet<usize> = group
            .entries
            .iter()
            .skip(answer_at)
            .filter(|index| self.entries[**index].is_subagent())
            .copied()
            .collect();
        let stopped = self
            .run
            .is_some_and(|latest| latest.id() == run && run_status(latest) == "interrupted");
        let time = self.turn_time(run, group, &late);
        let label = if stopped {
            FoldLabel::Stopped(time)
        } else {
            FoldLabel::Worked(time)
        };
        let end_of = |at: usize| group.steers.get(at).map_or(all, |(start, _)| *start);
        let mut segments = vec![(group.anchor, run.into(), label, 0..end_of(0))];
        for (at, (start, steer)) in group.steers.iter().enumerate() {
            let range = *start..end_of(at + 1);
            if !hides_work(range.clone()) {
                continue;
            }
            let steer = &self.entries[*steer];
            let end = group.entries[range.clone()]
                .iter()
                .filter(|index| !late.contains(index))
                .filter_map(|index| self.entries[*index].end)
                .max();
            segments.push((
                group.entries[*start],
                format!("{run}:steer:{}", steer.id).into(),
                FoldLabel::Continued(elapsed(steer.created, end.or(steer.created))),
                range,
            ));
        }
        segments
    }

    /// `deriveTurnFolds` and `deriveSupersededAttemptFolds`, applied to `states`.
    pub(super) fn fold(
        &self,
        states: &mut [EntryState],
        active: &HashSet<&str>,
        answers: &HashSet<usize>,
        attempts_only: bool,
        expanded: &HashSet<String>,
    ) {
        let failed = self.failed_runs();
        let live = self.live_subagents();
        let retained = self.retained_replies();
        let mut in_turns = HashSet::new();
        let mut in_attempts = HashSet::new();
        let superseded = self.superseded(&failed, &live, &retained);
        let is_deferred = |index: &&usize| self.entries[**index].deferred;
        let ids = |indexes: Vec<&usize>| -> Vec<Arc<str>> {
            indexes
                .into_iter()
                .map(|index| Arc::clone(&self.entries[*index].id))
                .collect()
        };
        for (attempt, entries) in &superseded {
            let key = format!("attempt:{attempt}");
            let is_expanded = expanded.contains(&key);
            if !is_expanded {
                in_attempts.extend(entries.iter().copied());
            }
            states[entries[0]].attempt_fold = Some(Fold {
                key: key.into(),
                label: FoldLabel::Superseded,
                expanded: is_expanded,
                deferred: ids(entries.iter().filter(is_deferred).collect()),
            });
        }
        if !attempts_only {
            let is_superseded = |index: &usize| {
                superseded
                    .iter()
                    .any(|(_, entries)| entries.contains(index))
            };
            let (groups, failed_runless) = self.groups(answers);
            let interrupted = self.interrupted_runs();
            for (run, group) in &groups {
                let is_live_runless = self.working
                    && self.runless_work
                    && run.starts_with("runless:")
                    && self.last_runless().as_deref() == Some(&**run);
                if active.contains(&**run)
                    || failed.contains(&**run)
                    || interrupted.contains(&**run)
                    || failed_runless.contains(run)
                    || is_live_runless
                    || group.streaming
                {
                    continue;
                }
                let hidden = self.hidden_in(group, &live, &retained);
                for (anchor, key, label, range) in self.segments(run, group, &hidden) {
                    let is_expanded = expanded.contains(&*key);
                    let members = &group.entries[range.clone()];
                    if !is_expanded {
                        in_turns.extend(
                            range
                                .filter(|at| hidden.contains(at))
                                .map(|at| group.entries[at]),
                        );
                    }
                    let deferred = members
                        .iter()
                        .filter(is_deferred)
                        .filter(|index| !is_superseded(index));
                    states[anchor].turn_fold = Some(Fold {
                        key,
                        label,
                        expanded: is_expanded,
                        deferred: ids(deferred.collect()),
                    });
                }
            }
        }
        let hides = |index: &usize| !self.is_pending_approval(&self.entries[*index]);
        for index in in_turns.into_iter().filter(hides) {
            states[index].hidden = true;
            // That header is part of what the turn hides.
            states[index].attempt_fold = None;
        }
        for index in in_attempts.into_iter().filter(hides) {
            states[index].hidden = true;
        }
    }

    fn superseded(
        &self,
        failed: &HashSet<&str>,
        live: &HashSet<usize>,
        retained: &HashSet<usize>,
    ) -> Vec<(&'a str, Vec<usize>)> {
        let keeps: HashSet<&str> = retained
            .iter()
            .filter_map(|index| Some(self.attempts[*index]?.id()))
            .collect();
        let mut folds: Vec<(&str, Vec<usize>)> = Vec::new();
        for (index, entry) in self.shown_entries() {
            let Some(attempt) = self.attempts[index] else {
                continue;
            };
            let stays = match &entry.kind {
                Kind::User { .. } | Kind::Never => true,
                Kind::Card(card) => !matches!(card, Card::Plan),
                Kind::Event(event) => matches!(event, Event::Handoff | Event::Resource),
                Kind::Work(work) => work.kind == WorkKind::SystemNotice,
                Kind::Assistant { .. } => false,
            };
            let run_failed = attempt.str("runId").is_some_and(|run| failed.contains(run));
            if stays || run_failed || keeps.contains(attempt.id()) || live.contains(&index) {
                continue;
            }
            match folds.iter_mut().find(|(id, _)| *id == attempt.id()) {
                Some((_, entries)) => entries.push(index),
                None => folds.push((attempt.id(), vec![index])),
            }
        }
        folds
    }

    fn interrupted_runs(&self) -> HashSet<&'a str> {
        self.shown_entries()
            .filter(|(_, entry)| {
                matches!(entry.kind, Kind::Event(Event::Stopping | Event::Stopped))
            })
            .filter_map(|(_, entry)| entry.run.as_deref())
            .collect()
    }

    /// The key of the newest prompt, when it has no run.
    fn last_runless(&self) -> Option<String> {
        let prompt = &self.entries[self.shown[self.last_prompt()?]];
        prompt
            .run
            .is_none()
            .then(|| format!("runless:{}", prompt.id))
    }
}
