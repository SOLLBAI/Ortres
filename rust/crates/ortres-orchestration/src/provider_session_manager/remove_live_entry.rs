//! `removeLiveEntry`: the one place where a session leaves the live map.

use super::live_sessions::LiveSessionEntry;
use super::manager::Manager;
use super::{KeepIf, OwnBusyTurns, is_own_busy_turn};

/// The input of `removeLiveEntry`.
#[derive(Clone, Default)]
pub(super) struct RemoveLiveEntryInput {
    pub(super) provider_session_id: String,
    pub(super) only_if_idle_generation: Option<u64>,
    pub(super) keep_if_busy_other_than: Option<OwnBusyTurns>,
    pub(super) keep_if: Option<KeepIf>,
}

enum Outcome {
    Gone,
    Changed,
    Kept,
    Removed(Box<LiveSessionEntry>),
}

impl Manager {
    /// Answers the removed session, if any, and when. A request the event pump is persisting for
    /// this runtime lands before the cutoff, and once the entry is gone the pump persists no more
    /// for it.
    pub(super) async fn remove_live_entry(
        &self,
        input: &RemoveLiveEntryInput,
    ) -> (Option<LiveSessionEntry>, i64) {
        loop {
            let Some(candidate) = self.sessions.get(&input.provider_session_id) else {
                return (None, self.now());
            };
            let permit = candidate.request_event_permit.lock().await;
            let keep_requested = match &input.keep_if {
                Some(keep_if) => keep_if().await,
                None => false,
            };
            let outcome = self.remove_unless_kept(input, &candidate, keep_requested);
            let released_at = self.now();
            drop(permit);
            match outcome {
                Outcome::Changed => {}
                Outcome::Removed(entry) => return (Some(*entry), released_at),
                Outcome::Gone | Outcome::Kept => return (None, released_at),
            }
        }
    }

    /// `remove`: turn starts change the same map, so a session never gains a turn on its way out.
    fn remove_unless_kept(
        &self,
        input: &RemoveLiveEntryInput,
        candidate: &LiveSessionEntry,
        keep_requested: bool,
    ) -> Outcome {
        let key = &input.provider_session_id;
        self.sessions.modify(|sessions| {
            let Some(existing) = sessions.get_mut(key) else {
                return Outcome::Gone;
            };
            if existing.revision != candidate.revision
                || !existing.is_same_session(&candidate.runtime)
            {
                return Outcome::Changed;
            }
            if let Some(generation) = input.only_if_idle_generation
                && (!existing.busy_turns.is_empty() || existing.idle.generation() != generation)
            {
                return Outcome::Kept;
            }
            let own = input.keep_if_busy_other_than.as_ref();
            let busy_with_others = own.is_some_and(|own| {
                let mut turns = existing.busy_turns.iter();
                turns.any(|turn_key| !is_own_busy_turn(turn_key, own))
            });
            if keep_requested || busy_with_others {
                // The caller settled its own turns; one whose end never arrives must not keep the
                // session from going idle once the turn it was kept for ends.
                if let Some(own) = own {
                    existing.revision += 1;
                    (existing.busy_turns).retain(|turn_key| !is_own_busy_turn(turn_key, own));
                }
                return Outcome::Kept;
            }
            match sessions.remove(key) {
                Some(entry) => Outcome::Removed(Box::new(entry)),
                None => Outcome::Gone,
            }
        })
    }
}
