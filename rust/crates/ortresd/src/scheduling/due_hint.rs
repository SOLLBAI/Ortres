#![allow(dead_code)]
//! Port of `apps/server/src/scheduling/DueHint.ts`.

/// Backstop for a write path that forgets to invalidate; the tick still runs every few seconds.
pub const DUE_HINT_MAX_AGE_MS: i64 = 10 * 60 * 1_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Hint {
    due_at_ms: i64,
    checked_at_ms: i64,
}

/// Remembers when a poller next has work so idle scheduler ticks skip SQL.
/// `invalidate` after every write that can move work earlier; a tick records
/// only if no write happened since it read `version`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DueHint {
    version: i64,
    hint: Option<Hint>,
}

/// `make` from `DueHint.ts`.
pub fn make() -> DueHint {
    DueHint {
        version: 0,
        hint: None,
    }
}

impl DueHint {
    pub fn invalidate(&mut self) {
        self.version += 1;
        self.hint = None;
    }

    pub fn version(&self) -> i64 {
        self.version
    }

    pub fn is_idle(&self, now_ms: i64) -> bool {
        match self.hint {
            Some(hint) => {
                hint.due_at_ms > now_ms && now_ms - hint.checked_at_ms < DUE_HINT_MAX_AGE_MS
            }
            None => false,
        }
    }

    pub fn record(&mut self, read_version: i64, due_at_ms: i64, now_ms: i64) {
        if read_version == self.version {
            self.hint = Some(Hint {
                due_at_ms,
                checked_at_ms: now_ms,
            });
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn fresh_hint_is_not_idle() {
        let hint = make();
        assert_eq!(hint.version(), 0);
        assert!(!hint.is_idle(0));
        assert!(!hint.is_idle(1_000));
    }

    #[test]
    fn record_stores_hint_for_the_current_version() {
        let mut hint = make();
        hint.record(0, 5_000, 1_000);
        assert!(hint.is_idle(2_000));
        assert_eq!(hint.version(), 0);
    }

    #[test]
    fn record_ignores_a_stale_version() {
        let mut hint = make();
        hint.invalidate();
        assert_eq!(hint.version(), 1);
        hint.record(0, 5_000, 1_000);
        assert!(!hint.is_idle(2_000));
    }

    #[test]
    fn invalidate_clears_the_hint_and_bumps_version() {
        let mut hint = make();
        hint.record(0, 5_000, 1_000);
        assert!(hint.is_idle(2_000));
        hint.invalidate();
        assert_eq!(hint.version(), 1);
        assert!(!hint.is_idle(2_000));
    }

    #[test]
    fn is_idle_is_false_when_due_time_has_passed() {
        let mut hint = make();
        hint.record(0, 1_000, 0);
        assert!(hint.is_idle(999));
        assert!(!hint.is_idle(1_000));
        assert!(!hint.is_idle(1_001));
    }

    #[test]
    fn is_idle_is_false_when_the_hint_is_too_old() {
        let mut hint = make();
        hint.record(0, 1_000_000, 0);
        assert!(hint.is_idle(DUE_HINT_MAX_AGE_MS - 1));
        assert!(!hint.is_idle(DUE_HINT_MAX_AGE_MS));
    }
}
