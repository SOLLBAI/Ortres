//! The answers that stay in view when the work around them does not.

use std::collections::{HashMap, HashSet};

use ortres_shared::orchestration_timing::parse_time_ms;

use super::Scene;
use super::entry::{Entry, Kind, WorkKind};

impl Scene<'_> {
    /// `retainedAssistantReplyEntryIds`: replies that were answers although a later message cut
    /// their attempt short.
    pub(super) fn retained_replies(&self) -> HashSet<usize> {
        let mut replies = HashSet::new();
        let mut last_output: HashMap<&str, usize> = HashMap::new();
        for (index, entry) in self.shown_entries() {
            let is_output = match &entry.kind {
                Kind::Assistant { final_answer, .. } => {
                    if *final_answer {
                        replies.insert(index);
                    }
                    true
                }
                Kind::Work(work) => {
                    !matches!(work.kind, WorkKind::SystemNotice | WorkKind::Notification)
                }
                _ => false,
            };
            let Some(attempt) = self.attempts[index].filter(|_| is_output) else {
                continue;
            };
            let held = last_output
                .get(attempt.id())
                .map(|held| &self.entries[*held]);
            let covered = held
                .and_then(|held| Some(held.deferred_end? > entry.ordinal?))
                .unwrap_or(false);
            if !covered {
                last_output.insert(attempt.id(), index);
            }
        }
        for index in last_output.into_values() {
            let Kind::Assistant {
                replied: Some(replied),
                ..
            } = &self.entries[index].kind
            else {
                continue;
            };
            let superseded =
                self.attempts[index].and_then(|attempt| parse_time_ms(attempt.str("completedAt")?));
            if superseded.is_some_and(|superseded| *replied < superseded) {
                replies.insert(index);
            }
        }
        replies
    }

    /// `deriveInFlightSteerAnswerIds`: what the agent said to a message sent while it worked.
    fn steer_answers(&self) -> HashSet<usize> {
        let mut answers = HashSet::new();
        let mut awaiting = false;
        let mut candidate = None;
        for (index, entry) in self.shown_entries() {
            if entry.work_kind() == Some(WorkKind::Reasoning) {
                continue;
            }
            let is_reply = matches!(entry.kind, Kind::Assistant { .. });
            if let Some(answer) = candidate.take().filter(|_| is_reply) {
                answers.insert(answer);
            }
            if entry.is_steer() {
                awaiting = true;
            } else if matches!(entry.kind, Kind::User { .. }) {
                awaiting = false;
            } else if is_reply && awaiting {
                candidate = Some(index);
                awaiting = false;
            }
        }
        answers
    }

    /// `workShownAsFinalAnswerOnly`
    fn shows_beside_answers(&self, entry: &Entry) -> bool {
        match &entry.kind {
            Kind::Work(work) => {
                self.is_pending_approval(entry)
                    || work.answered.is_some()
                    || matches!(work.kind, WorkKind::Compaction | WorkKind::Notification)
                    || work.alerts
            }
            _ => !entry.is_subagent(),
        }
    }

    /// What `zen` leaves of `shown`.
    pub(super) fn final_answers_only(&self, turn_ended: bool) -> Vec<usize> {
        let answering = self.working && !turn_ended;
        let from = if answering {
            self.last_prompt().map_or(0, |at| at + 1)
        } else {
            self.shown.len()
        };
        let answering_run = self.unsettled.filter(|_| answering);
        let answers = self.terminal_answers();
        let steered = self.steer_answers();
        let retained = self.retained_replies();
        let shows = |(at, index): (usize, &usize)| {
            let entry = &self.entries[*index];
            let shows = match &entry.kind {
                Kind::User { .. } => true,
                Kind::Assistant { .. } => {
                    steered.contains(index)
                        || retained.contains(index)
                        || (answers.contains(index)
                            && at < from
                            && (answering_run.is_none() || entry.run.as_deref() != answering_run))
                }
                _ => self.shows_beside_answers(entry),
            };
            shows.then_some(*index)
        };
        self.shown.iter().enumerate().filter_map(shows).collect()
    }
}
