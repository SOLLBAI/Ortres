/// `ProviderTextDeltaUpdate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderTextDeltaUpdate {
    pub turn_id: String,
    pub item_id: String,
    pub text: String,
    pub completed: bool,
}

/// `BufferedProviderText`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct BufferedProviderText {
    turn_id: String,
    item_id: String,
    text: String,
    dirty: bool,
}

#[derive(Debug, Clone)]
pub struct ProviderTextDeltaCoalescer {
    flush_interval_ms: u64,
    /// Insertion-ordered, like the JS `Map`. Look entries up by `(turn_id, item_id)`.
    buffered: Vec<BufferedProviderText>,
    /// `Some(at)` while a flush is scheduled (Node's `flushScheduled`).
    flush_due_at_ms: Option<u64>,
}

impl ProviderTextDeltaCoalescer {
    pub fn new(flush_interval_ms: u64) -> Self {
        Self {
            flush_interval_ms,
            buffered: Vec::new(),
            flush_due_at_ms: None,
        }
    }

    /// `append`. `now_ms` is the caller's clock.
    pub fn append(&mut self, now_ms: u64, turn_id: &str, item_id: &str, delta: &str) {
        if delta.is_empty() {
            return;
        }
        match self
            .buffered
            .iter_mut()
            .find(|entry| entry.turn_id == turn_id && entry.item_id == item_id)
        {
            Some(entry) => {
                entry.text.push_str(delta);
                entry.dirty = true;
            }
            None => self.buffered.push(BufferedProviderText {
                turn_id: turn_id.to_owned(),
                item_id: item_id.to_owned(),
                text: delta.to_owned(),
                dirty: true,
            }),
        }
        if self.flush_due_at_ms.is_none() {
            self.flush_due_at_ms = Some(now_ms.saturating_add(self.flush_interval_ms.max(1)));
        }
    }

    /// When the scheduled flush is due, or `None` when nothing is scheduled.
    pub fn flush_due_at_ms(&self) -> Option<u64> {
        self.flush_due_at_ms
    }

    /// The timed flush (`flushDirty`). Does nothing and returns an empty list when no
    /// flush is scheduled or `now_ms < flush_due_at_ms`.
    pub fn flush_due(&mut self, now_ms: u64) -> Vec<ProviderTextDeltaUpdate> {
        let Some(due_at) = self.flush_due_at_ms else {
            return Vec::new();
        };
        if now_ms < due_at {
            return Vec::new();
        }
        let mut updates = Vec::new();
        for entry in &mut self.buffered {
            if entry.dirty {
                updates.push(ProviderTextDeltaUpdate {
                    turn_id: entry.turn_id.clone(),
                    item_id: entry.item_id.clone(),
                    text: entry.text.clone(),
                    completed: false,
                });
                entry.dirty = false;
            }
        }
        self.flush_due_at_ms = None;
        updates
    }

    /// `complete`. Returns the update to emit (if any) and the text Node's `complete` returns.
    pub fn complete(
        &mut self,
        turn_id: &str,
        item_id: &str,
        final_text: Option<&str>,
        emit_empty: bool,
    ) -> (Option<ProviderTextDeltaUpdate>, String) {
        let position = self
            .buffered
            .iter()
            .position(|entry| entry.turn_id == turn_id && entry.item_id == item_id);
        let existing_text = position.map(|index| self.buffered[index].text.clone());
        let text = match final_text {
            Some(final_text) => final_text.to_owned(),
            None => existing_text.unwrap_or_default(),
        };
        let update = if emit_empty || !text.is_empty() {
            Some(ProviderTextDeltaUpdate {
                turn_id: turn_id.to_owned(),
                item_id: item_id.to_owned(),
                text: text.clone(),
                completed: true,
            })
        } else {
            None
        };
        if let Some(index) = position {
            self.buffered.remove(index);
        }
        (update, text)
    }

    /// `flushTurn`.
    pub fn flush_turn(&mut self, turn_id: &str) -> Vec<ProviderTextDeltaUpdate> {
        let mut updates = Vec::new();
        self.buffered.retain(|entry| {
            if entry.turn_id == turn_id {
                updates.push(ProviderTextDeltaUpdate {
                    turn_id: entry.turn_id.clone(),
                    item_id: entry.item_id.clone(),
                    text: entry.text.clone(),
                    completed: true,
                });
                false
            } else {
                true
            }
        });
        updates
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn u(turn: &str, item: &str, text: &str, completed: bool) -> ProviderTextDeltaUpdate {
        ProviderTextDeltaUpdate {
            turn_id: turn.to_owned(),
            item_id: item.to_owned(),
            text: text.to_owned(),
            completed,
        }
    }

    #[test]
    fn runs_the_whole_coalescing_scenario() {
        let mut coalescer = ProviderTextDeltaCoalescer::new(20);
        coalescer.append(0, "t1", "a", "He");
        coalescer.append(0, "t1", "a", "llo");
        coalescer.append(0, "t1", "b", "x");
        coalescer.append(0, "t1", "a", "");
        assert_eq!(coalescer.flush_due_at_ms(), Some(20));
        assert_eq!(coalescer.flush_due(19), vec![]);
        assert_eq!(
            coalescer.flush_due(100),
            vec![u("t1", "a", "Hello", false), u("t1", "b", "x", false)]
        );
        assert_eq!(coalescer.flush_due_at_ms(), None);
        coalescer.append(100, "t1", "b", "y");
        assert_eq!(coalescer.flush_due(200), vec![u("t1", "b", "xy", false)]);
        coalescer.append(200, "t1", "a", "!");
        coalescer.append(200, "t2", "c", "z");
        assert_eq!(
            coalescer.complete("t1", "b", None, true),
            (Some(u("t1", "b", "xy", true)), "xy".to_owned())
        );
        assert_eq!(
            coalescer.flush_turn("t1"),
            vec![u("t1", "a", "Hello!", true)]
        );
        assert_eq!(coalescer.flush_due(300), vec![u("t2", "c", "z", false)]);
        assert_eq!(
            coalescer.complete("t3", "q", None, false),
            (None, String::new())
        );
        assert_eq!(
            coalescer.complete("t3", "q", None, true),
            (Some(u("t3", "q", "", true)), String::new())
        );
        assert_eq!(
            coalescer.complete("t2", "c", Some("Final"), true),
            (Some(u("t2", "c", "Final", true)), "Final".to_owned())
        );
        assert_eq!(coalescer.flush_turn("t2"), vec![]);
        coalescer.append(300, "t4", "a", "1");
        coalescer.append(300, "t4", "b", "2");
        coalescer.append(300, "t4", "a", "3");
        assert_eq!(
            coalescer.flush_turn("t4"),
            vec![u("t4", "a", "13", true), u("t4", "b", "2", true)]
        );
        assert_eq!(coalescer.flush_due(400), vec![]);
        assert_eq!(coalescer.flush_due_at_ms(), None);
    }

    #[test]
    fn treats_a_zero_interval_as_one_millisecond() {
        let mut coalescer = ProviderTextDeltaCoalescer::new(0);
        coalescer.append(5, "t", "i", "a");
        assert_eq!(coalescer.flush_due_at_ms(), Some(6));
    }

    #[test]
    fn re_added_key_goes_last() {
        let mut coalescer = ProviderTextDeltaCoalescer::new(10);
        coalescer.append(0, "t", "a", "1");
        coalescer.append(0, "t", "b", "2");
        assert_eq!(
            coalescer.complete("t", "a", None, true),
            (Some(u("t", "a", "1", true)), "1".to_owned())
        );
        coalescer.append(0, "t", "a", "3");
        assert_eq!(
            coalescer.flush_turn("t"),
            vec![u("t", "b", "2", true), u("t", "a", "3", true)]
        );
    }
}
