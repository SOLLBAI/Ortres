pub const STATUS_SHOW_DELAY_MS: i64 = 400;
pub const STATUS_MIN_VISIBLE_MS: i64 = 400;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DelayedStatusState<A> {
    Idle {
        key: String,
    },
    /// `showAt`
    Pending {
        key: String,
        show_at: i64,
    },
    /// `holdUntil`
    Shown {
        key: String,
        value: A,
        hold_until: i64,
    },
}

#[derive(Debug, Clone)]
pub struct DelayedStatusInput<A> {
    pub key: String,
    pub value: Option<A>,
    /// `deadlinePassed`
    pub deadline_passed: bool,
    /// `showDelayMs`; `None` means `STATUS_SHOW_DELAY_MS`.
    pub show_delay_ms: Option<i64>,
}

fn state_key<A>(state: &DelayedStatusState<A>) -> &str {
    match state {
        DelayedStatusState::Idle { key }
        | DelayedStatusState::Pending { key, .. }
        | DelayedStatusState::Shown { key, .. } => key,
    }
}

/// Returns a clone of `state` when nothing changes. `now` is called only to stamp a new deadline.
pub fn step_delayed_status<A: Clone + PartialEq>(
    state: Option<&DelayedStatusState<A>>,
    input: DelayedStatusInput<A>,
    now: impl FnOnce() -> i64,
) -> DelayedStatusState<A> {
    let DelayedStatusInput {
        key,
        value,
        deadline_passed,
        show_delay_ms,
    } = input;
    let show_delay = show_delay_ms.unwrap_or(STATUS_SHOW_DELAY_MS);
    let mut now = Some(now);
    let mut stamp = |offset: i64| -> i64 {
        match now.take() {
            Some(read_now) => read_now() + offset,
            None => offset,
        }
    };

    let Some(current) = state else {
        return match value {
            None => DelayedStatusState::Idle { key },
            Some(_) => DelayedStatusState::Pending {
                key,
                show_at: stamp(show_delay),
            },
        };
    };
    if state_key(current) != key.as_str() {
        return match value {
            None => DelayedStatusState::Idle { key },
            Some(_) => DelayedStatusState::Pending {
                key,
                show_at: stamp(show_delay),
            },
        };
    }

    match current {
        DelayedStatusState::Idle { .. } => match value {
            None => current.clone(),
            Some(_) => DelayedStatusState::Pending {
                key,
                show_at: stamp(show_delay),
            },
        },
        DelayedStatusState::Pending { .. } => match value {
            None => DelayedStatusState::Idle { key },
            Some(value) => {
                if deadline_passed {
                    DelayedStatusState::Shown {
                        key,
                        value,
                        hold_until: stamp(STATUS_MIN_VISIBLE_MS),
                    }
                } else {
                    current.clone()
                }
            }
        },
        DelayedStatusState::Shown {
            value: current_value,
            ..
        } => match value {
            None => {
                if deadline_passed {
                    DelayedStatusState::Idle { key }
                } else {
                    current.clone()
                }
            }
            Some(value) => {
                if &value == current_value {
                    current.clone()
                } else {
                    DelayedStatusState::Shown {
                        key,
                        value,
                        hold_until: stamp(STATUS_MIN_VISIBLE_MS),
                    }
                }
            }
        },
    }
}

pub fn delayed_status_deadline<A>(state: &DelayedStatusState<A>) -> Option<i64> {
    match state {
        DelayedStatusState::Idle { .. } => None,
        DelayedStatusState::Pending { show_at, .. } => Some(*show_at),
        DelayedStatusState::Shown { hold_until, .. } => Some(*hold_until),
    }
}

pub fn shown_delayed_status<'a, A>(state: &'a DelayedStatusState<A>, key: &str) -> Option<&'a A> {
    match state {
        DelayedStatusState::Shown {
            key: state_key,
            value,
            ..
        } if state_key.as_str() == key => Some(value),
        _ => None,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn step(
        state: Option<&DelayedStatusState<String>>,
        value: Option<&str>,
        now: i64,
        key: &str,
    ) -> DelayedStatusState<String> {
        let deadline = state.and_then(delayed_status_deadline);
        step_delayed_status(
            state,
            DelayedStatusInput {
                key: key.to_string(),
                value: value.map(str::to_string),
                deadline_passed: deadline.is_some_and(|d| now >= d),
                show_delay_ms: None,
            },
            || now,
        )
    }

    const KEY: &str = "thread-1";

    #[test]
    fn shows_after_delay_and_respects_custom_delay() {
        let pending = step(None, Some("syncing"), 0, KEY);
        assert_eq!(delayed_status_deadline(&pending), Some(400));
        assert_eq!(step(Some(&pending), Some("syncing"), 399, KEY), pending);
        let shown = step(Some(&pending), Some("syncing"), 400, KEY);
        assert_eq!(
            shown_delayed_status(&shown, KEY),
            Some(&"syncing".to_string())
        );

        let slow = step_delayed_status(
            None,
            DelayedStatusInput {
                key: KEY.to_string(),
                value: Some("failed".to_string()),
                deadline_passed: false,
                show_delay_ms: Some(5000),
            },
            || 0,
        );
        assert_eq!(delayed_status_deadline(&slow), Some(5000));
        assert_eq!(
            shown_delayed_status(&step(Some(&slow), Some("failed"), 4999, KEY), KEY),
            None
        );
        assert_eq!(
            shown_delayed_status(&step(Some(&slow), Some("failed"), 5000, KEY), KEY),
            Some(&"failed".to_string())
        );
        assert_eq!(
            step(Some(&slow), None, 200, KEY),
            DelayedStatusState::Idle {
                key: KEY.to_string()
            }
        );
    }

    #[test]
    fn clears_before_delay_and_restarts_it() {
        let pending = step(None, Some("syncing"), 0, KEY);
        let cleared = step(Some(&pending), None, 200, KEY);
        assert_eq!(
            cleared,
            DelayedStatusState::Idle {
                key: KEY.to_string()
            }
        );
        assert_eq!(
            delayed_status_deadline(&step(Some(&cleared), Some("syncing"), 300, KEY)),
            Some(700)
        );
    }

    #[test]
    fn shows_latest_value_when_delay_passes() {
        let pending = step(None, Some("connecting"), 0, KEY);
        let changed = step(Some(&pending), Some("syncing"), 200, KEY);
        assert_eq!(changed, pending);
        let shown = step(Some(&changed), Some("syncing"), 400, KEY);
        assert_eq!(
            shown_delayed_status(&shown, KEY),
            Some(&"syncing".to_string())
        );
    }

    #[test]
    fn holds_shown_status_for_minimum_visible_time() {
        let shown = step(
            Some(&step(None, Some("syncing"), 0, KEY)),
            Some("syncing"),
            400,
            KEY,
        );
        assert_eq!(delayed_status_deadline(&shown), Some(800));
        assert_eq!(step(Some(&shown), None, 500, KEY), shown);
        assert_eq!(
            step(Some(&shown), None, 800, KEY),
            DelayedStatusState::Idle {
                key: KEY.to_string()
            }
        );
        assert_eq!(step(Some(&shown), Some("syncing"), 900, KEY), shown);
        assert_eq!(
            step(Some(&shown), None, 1000, KEY),
            DelayedStatusState::Idle {
                key: KEY.to_string()
            }
        );
    }

    #[test]
    fn restarts_hold_when_value_changes() {
        let shown = step(
            Some(&step(None, Some("syncing"), 0, KEY)),
            Some("syncing"),
            400,
            KEY,
        );
        let replaced = step(Some(&shown), Some("replaying"), 600, KEY);
        assert_eq!(
            shown_delayed_status(&replaced, KEY),
            Some(&"replaying".to_string())
        );
        assert_eq!(delayed_status_deadline(&replaced), Some(1000));
    }

    #[test]
    fn hides_and_restarts_delay_when_key_changes() {
        let shown = step(
            Some(&step(None, Some("syncing"), 0, KEY)),
            Some("syncing"),
            400,
            KEY,
        );
        assert_eq!(shown_delayed_status(&shown, "thread-2"), None);
        let other = step(Some(&shown), Some("syncing"), 500, "thread-2");
        assert_eq!(shown_delayed_status(&other, "thread-2"), None);
        assert_eq!(delayed_status_deadline(&other), Some(900));
        let cleared = step(Some(&shown), None, 500, "cleared");
        assert_eq!(shown_delayed_status(&cleared, "cleared"), None);
        let retry = step_delayed_status(
            Some(&cleared),
            DelayedStatusInput {
                key: KEY.to_string(),
                value: Some("failed".to_string()),
                deadline_passed: false,
                show_delay_ms: Some(5000),
            },
            || 501,
        );
        assert_eq!(shown_delayed_status(&retry, KEY), None);
        assert_eq!(delayed_status_deadline(&retry), Some(5501));
    }

    #[test]
    fn does_not_read_now_when_state_is_unchanged() {
        let pending = step(None, Some("syncing"), 0, KEY);
        let called = Cell::new(false);
        let next = step_delayed_status(
            Some(&pending),
            DelayedStatusInput {
                key: KEY.to_string(),
                value: Some("syncing".to_string()),
                deadline_passed: false,
                show_delay_ms: None,
            },
            || {
                called.set(true);
                999
            },
        );
        assert_eq!(next, pending);
        assert!(!called.get());
    }
}
