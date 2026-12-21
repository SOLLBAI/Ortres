#![allow(dead_code)]

//! Native notifications (B15, #1470): turn finished, approval needed, and failure.
//!
//! Mirrors the Electron/web behavior in
//! `apps/web/src/components/ThreadNotificationCoordinator` (gate logic in
//! `.logic.ts`, badge in `apps/desktop/src/ipc/methods/notificationBadge.ts`):
//! fresh attention notifies "input", settled completions notify "completion"
//! (background wakes wait out a 5s grace), snoozed/archived/quiet threads stay
//! silent, and the badge shows the count of threads with new notifications
//! (cleared on focus). This module is headless: it decides *what* to show;
//! the platform notifier (B1 front-end) renders it.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

/// `ThreadNotificationKind` (`ThreadNotificationCoordinator.logic.ts:6`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThreadNotificationKind {
    Input,
    Completion,
}

impl ThreadNotificationKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Input => "input",
            Self::Completion => "completion",
        }
    }
}

/// The native failure alert (B15 done-when: "failure notifications like the Electron app").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NotificationKind {
    TurnFinished,
    ApprovalNeeded,
    Failure,
}

impl NotificationKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TurnFinished => "turn-finished",
            Self::ApprovalNeeded => "approval-needed",
            Self::Failure => "failure",
        }
    }

    /// The web gate kinds this maps to: failures that need attention notify as input.
    pub fn gate_kind(self) -> ThreadNotificationKind {
        match self {
            Self::TurnFinished => ThreadNotificationKind::Completion,
            Self::ApprovalNeeded | Self::Failure => ThreadNotificationKind::Input,
        }
    }
}

/// Matches the push relay's completion confirmation: a final wake can start right after a progress wake.
pub const RELEASED_COMPLETION_GRACE_MS: i64 = 5_000;

/// `ThreadNotificationObservation` (logic.ts lines 8–19).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadNotificationObservation {
    /// Status and request key, or status and run without a request, while the thread needs attention.
    pub attention: Option<String>,
    /// The pending request's id, when it has one; null whenever attention is.
    pub request_id: Option<String>,
    /// The thread is idle and its latest run completed.
    pub settled: bool,
    /// When the latest run completed, if it did (epoch ms).
    pub completed_at: Option<i64>,
    /// The latest run answers a background-work progress wake, like a Monitor line.
    pub background_wake: bool,
}

/// `ThreadSnoozeShell` subset `isSnoozedForNotification` reads.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ThreadSnoozeShell {
    pub snoozed_until: Option<String>,
    pub snoozed_at: Option<String>,
}

fn parse_iso_ms(value: &str) -> Option<i64> {
    // ISO timestamps in this flow are millisecond-precision UTC.
    let bytes = value.as_bytes();
    if bytes.len() < 19 {
        return None;
    }
    let year: i64 = value.get(0..4)?.parse().ok()?;
    let month: u32 = value.get(5..7)?.parse().ok()?;
    let day: u32 = value.get(8..10)?.parse().ok()?;
    let hour: u32 = value.get(11..13)?.parse().ok()?;
    let minute: u32 = value.get(14..16)?.parse().ok()?;
    let second: u32 = value.get(17..19)?.parse().ok()?;
    let millis: u32 = if bytes.len() > 20 && bytes[19] == b'.' {
        let frac = &value[20..];
        let digits: String = frac.chars().take_while(char::is_ascii_digit).collect();
        let mut padded = digits;
        while padded.len() < 3 {
            padded.push('0');
        }
        padded.truncate(3);
        padded.parse().ok()?
    } else {
        0
    };
    let days = days_from_civil(year, month, day)?;
    days.checked_mul(86_400_000)?.checked_add(
        (hour as i64) * 3_600_000
            + (minute as i64) * 60_000
            + (second as i64) * 1000
            + millis as i64,
    )
}

fn days_from_civil(year: i64, month: u32, day: u32) -> Option<i64> {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 } as i64;
    let doy = (153 * mp + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

/// `effectiveSnoozed` (client-runtime): snoozed while `now < snoozedUntil`.
pub fn effective_snoozed(thread: &ThreadSnoozeShell, now_ms: i64) -> bool {
    thread
        .snoozed_until
        .as_deref()
        .and_then(parse_iso_ms)
        .is_some_and(|until| now_ms < until)
}

/// `isSnoozedForNotification` (logic.ts lines 28–37).
pub fn is_snoozed_for_notification(
    thread: &ThreadSnoozeShell,
    completed_at: Option<i64>,
    now_ms: i64,
) -> bool {
    if effective_snoozed(thread, now_ms) {
        return true;
    }
    let Some(completed_at) = completed_at else {
        return false;
    };
    if let Some(snoozed_at) = thread.snoozed_at.as_deref()
        && let Some(snoozed_at_ms) = parse_iso_ms(snoozed_at)
        && completed_at < snoozed_at_ms
    {
        return false;
    }
    effective_snoozed(thread, completed_at)
}

/// One notification the gate decided to show.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeNotification {
    pub kind: NotificationKind,
    #[serde(rename = "threadId")]
    pub thread_id: String,
    pub title: String,
    pub body: String,
    #[serde(rename = "tag")]
    pub tag: String,
}

/// Options for one observation (logic.ts `observe` options).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ObserveOptions {
    pub archived: bool,
    pub quiet: bool,
    pub snoozed: bool,
}

/// The notification gate (`createThreadNotificationGate`, logic.ts lines 39–133).
/// Timers become due-time records the host polls via `pump`; `pause` stops timers while stale.
pub struct ThreadNotificationGate {
    handled: HashMap<String, i64>,
    releases: HashMap<String, (i64, Option<i64>)>,
    attended: HashMap<String, HashSet<String>>,
}

impl ThreadNotificationGate {
    pub fn new() -> Self {
        Self {
            handled: HashMap::new(),
            releases: HashMap::new(),
            attended: HashMap::new(),
        }
    }

    fn attend(
        &mut self,
        key: &str,
        prior: Option<&ThreadNotificationObservation>,
        next: &ThreadNotificationObservation,
    ) -> bool {
        let Some(attention) = &next.attention else {
            self.attended.remove(key);
            return false;
        };
        if next.request_id.is_none() {
            return prior.and_then(|prior| prior.attention.as_deref()) != Some(attention.as_str());
        }
        let seen = self.attended.entry(key.to_string()).or_default();
        if seen.contains(attention) {
            return false;
        }
        seen.insert(attention.clone());
        true
    }

    fn skip(&mut self, key: &str, at: Option<i64>) {
        if let Some(at) = at {
            let current = self.handled.get(key).copied().unwrap_or(i64::MIN);
            if at > current {
                self.handled.insert(key.to_string(), at);
            }
        }
    }

    fn cancel(&mut self, key: &str) {
        self.releases.remove(key);
    }

    fn release(&mut self, key: &str, at: i64, now_ms: i64) {
        self.releases.insert(
            key.to_string(),
            (at, Some(now_ms + RELEASED_COMPLETION_GRACE_MS)),
        );
    }

    /// `observe` (logic.ts lines 83–113): returns immediate notifications; grace releases return via `pump`.
    pub fn observe(
        &mut self,
        key: &str,
        prior: Option<&ThreadNotificationObservation>,
        next: &ThreadNotificationObservation,
        options: ObserveOptions,
        now_ms: i64,
    ) -> Vec<(String, ThreadNotificationKind)> {
        let silenced = options.archived || options.quiet || options.snoozed;
        let pending = self.releases.get(key).copied();
        if let Some((at, _timer)) = pending
            && at == next.completed_at.unwrap_or(i64::MIN)
            && !silenced
        {
            if self
                .releases
                .get(key)
                .is_some_and(|(_, timer)| timer.is_none())
            {
                self.release(key, at, now_ms);
            }
            return Vec::new();
        }
        self.cancel(key);
        // The first sighting, archived or snoozed threads, and stopped or silent runs never notify completion.
        if prior.is_none() || silenced {
            self.skip(key, next.completed_at);
        }
        let fresh = self.attend(key, prior, next);
        if prior.is_none() || options.archived {
            return Vec::new();
        }
        if fresh {
            return vec![(key.to_string(), ThreadNotificationKind::Input)];
        }
        let Some(at) = next.completed_at else {
            return Vec::new();
        };
        if !next.settled || at <= *self.handled.get(key).unwrap_or(&i64::MIN) {
            return Vec::new();
        }
        if next.background_wake {
            self.release(key, at, now_ms);
            return Vec::new();
        }
        self.handled.insert(key.to_string(), at);
        vec![(key.to_string(), ThreadNotificationKind::Completion)]
    }

    /// `pause` (logic.ts lines 115–120).
    pub fn pause(&mut self) {
        for (_, timer) in self.releases.values_mut() {
            *timer = None;
        }
    }

    /// Fires grace releases whose deadline passed (the `setTimeout` callback).
    pub fn pump(&mut self, now_ms: i64) -> Vec<(String, ThreadNotificationKind)> {
        let due: Vec<String> = self
            .releases
            .iter()
            .filter(|(_, (_, timer))| timer.is_some_and(|deadline| now_ms >= deadline))
            .map(|(key, _)| key.clone())
            .collect();
        let mut fired = Vec::new();
        for key in due {
            if let Some((at, _)) = self.releases.remove(&key) {
                self.handled.insert(key.clone(), at);
                fired.push((key, ThreadNotificationKind::Completion));
            }
        }
        fired
    }
}

impl Default for ThreadNotificationGate {
    fn default() -> Self {
        Self::new()
    }
}

/// `NotificationBadge` (notificationBadge.ts lines 10–18).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationBadge {
    pub count: i64,
    pub image: Option<Option<String>>,
}

impl NotificationBadge {
    pub const MAX_COUNT: i64 = 2_147_483_647;
    pub const MAX_IMAGE_LENGTH: usize = 16_384;

    pub fn validate(&self) -> bool {
        self.count >= 0
            && self.count <= Self::MAX_COUNT
            && self.image.as_ref().is_none_or(|image| {
                image.as_ref().is_some_and(|data| {
                    data.len() <= Self::MAX_IMAGE_LENGTH && is_png_data_url(data)
                })
            })
    }
}

fn is_png_data_url(data: &str) -> bool {
    // /^data:image\/png;base64,[a-z0-9+/]+={0,2}$/i
    let Some(rest) = data
        .to_lowercase()
        .strip_prefix("data:image/png;base64,")
        .map(str::to_string)
    else {
        return false;
    };
    let body = rest.trim_end_matches('=');
    !body.is_empty()
        && body.chars().all(|character| {
            character.is_ascii_alphanumeric() || character == '+' || character == '/'
        })
        && rest.len() - body.len() <= 2
}

/// Badge state (`applyNotificationBadge`): focused windows suppress the badge to zero.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NotificationBadgeState {
    pub count: i64,
    pub image: Option<String>,
}

impl NotificationBadgeState {
    pub fn apply(&mut self, badge: &NotificationBadge, focused: bool) -> NotificationBadge {
        let count = if focused { 0 } else { badge.count };
        self.count = count;
        self.image = badge.image.clone().flatten();
        NotificationBadge {
            count,
            image: self.image.clone().map(Some),
        }
    }

    /// Accessibility label mirroring the Windows overlay text.
    pub fn accessibility_label(&self) -> String {
        if self.count > 0 {
            format!("{} threads with new notifications", self.count)
        } else {
            String::new()
        }
    }
}

/// Notification titles like the Electron/web copy.
pub fn notification_text(kind: NotificationKind, thread_title: &str) -> (String, String) {
    let title = if thread_title.trim().is_empty() {
        "Ortres".to_string()
    } else {
        thread_title.trim().to_string()
    };
    match kind {
        NotificationKind::TurnFinished => (title, "Turn finished".to_string()),
        NotificationKind::ApprovalNeeded => (title, "Approval needed".to_string()),
        NotificationKind::Failure => (title, "Something went wrong".to_string()),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn observation(
        attention: Option<&str>,
        request_id: Option<&str>,
        settled: bool,
        completed_at: Option<i64>,
        background_wake: bool,
    ) -> ThreadNotificationObservation {
        ThreadNotificationObservation {
            attention: attention.map(str::to_string),
            request_id: request_id.map(str::to_string),
            settled,
            completed_at,
            background_wake,
        }
    }

    // TS: ThreadNotificationCoordinator.logic branches (part-6 slice; B15)
    #[test]
    fn gate_notifies_fresh_attention_as_input() {
        let mut gate = ThreadNotificationGate::new();
        let first = observation(None, None, false, None, false);
        let attention = observation(Some("waiting:req-1"), Some("req-1"), false, None, false);
        let fired = gate.observe(
            "t1",
            Some(&first),
            &attention,
            ObserveOptions::default(),
            1_000,
        );
        assert_eq!(fired, [("t1".to_string(), ThreadNotificationKind::Input)]);
        // Same attention again: not fresh.
        let fired = gate.observe(
            "t1",
            Some(&attention),
            &attention,
            ObserveOptions::default(),
            2_000,
        );
        assert!(fired.is_empty());
        // Attention cleared, then a new request id: fresh again.
        gate.observe(
            "t1",
            Some(&attention),
            &observation(None, None, false, None, false),
            ObserveOptions::default(),
            3_000,
        );
        let next_req = observation(Some("waiting:req-2"), Some("req-2"), false, None, false);
        let fired = gate.observe(
            "t1",
            None,
            &next_req,
            ObserveOptions {
                archived: false,
                quiet: false,
                snoozed: false,
            },
            4_000,
        );
        // prior None with archived=false: attend() runs but `if (!prior)` returns early after skip.
        assert!(fired.is_empty(), "first sighting never notifies: {fired:?}");
    }

    #[test]
    fn gate_completion_and_background_grace() {
        let mut gate = ThreadNotificationGate::new();
        let prior = observation(Some("running"), None, false, None, false);
        let settled = observation(None, None, true, Some(10_000), false);
        let fired = gate.observe(
            "t1",
            Some(&prior),
            &settled,
            ObserveOptions::default(),
            10_000,
        );
        assert_eq!(
            fired,
            [("t1".to_string(), ThreadNotificationKind::Completion)]
        );
        // Same completion again: already handled.
        let fired = gate.observe(
            "t1",
            Some(&settled),
            &settled,
            ObserveOptions::default(),
            11_000,
        );
        assert!(fired.is_empty());

        // Background wake waits out the grace.
        let wake_done = observation(None, None, true, Some(20_000), true);
        let fired = gate.observe(
            "t1",
            Some(&settled),
            &wake_done,
            ObserveOptions::default(),
            20_000,
        );
        assert!(fired.is_empty(), "grace pending: {fired:?}");
        assert!(
            gate.pump(20_000 + RELEASED_COMPLETION_GRACE_MS - 1)
                .is_empty()
        );
        let fired = gate.pump(20_000 + RELEASED_COMPLETION_GRACE_MS);
        assert_eq!(
            fired,
            [("t1".to_string(), ThreadNotificationKind::Completion)]
        );
    }

    #[test]
    fn gate_silences_archived_quiet_and_snoozed() {
        let mut gate = ThreadNotificationGate::new();
        let prior = observation(Some("running"), None, false, None, false);
        let settled = observation(None, None, true, Some(5_000), false);
        for options in [
            ObserveOptions {
                archived: true,
                quiet: false,
                snoozed: false,
            },
            ObserveOptions {
                archived: false,
                quiet: true,
                snoozed: false,
            },
            ObserveOptions {
                archived: false,
                quiet: false,
                snoozed: true,
            },
        ] {
            let fired = gate.observe("t1", Some(&prior), &settled, options, 5_000);
            assert!(fired.is_empty(), "{options:?}");
        }
        // Snooze by time: completion inside the snooze window stays suppressed after it lifts.
        let shell = ThreadSnoozeShell {
            snoozed_until: Some("2026-01-01T01:00:00.000Z".to_string()),
            snoozed_at: Some("2026-01-01T00:00:00.000Z".to_string()),
        };
        let completed_in = parse_iso_ms("2026-01-01T00:30:00.000Z").expect("ms");
        let now_after = parse_iso_ms("2026-01-01T02:00:00.000Z").expect("ms");
        assert!(is_snoozed_for_notification(
            &shell,
            Some(completed_in),
            now_after
        ));
        assert!(effective_snoozed(&shell, completed_in));
        assert!(!effective_snoozed(&shell, now_after));
        // A completion before the snooze started is not suppressed by it.
        let before = parse_iso_ms("2025-12-31T23:00:00.000Z").expect("ms");
        assert!(!is_snoozed_for_notification(
            &shell,
            Some(before),
            now_after
        ));
        assert!(!is_snoozed_for_notification(
            &ThreadSnoozeShell::default(),
            Some(before),
            now_after
        ));
    }

    #[test]
    fn badge_validation_focus_suppression_and_labels() {
        let valid = NotificationBadge {
            count: 2,
            image: Some(Some("data:image/png;base64,iVBORw0KGgo=".to_string())),
        };
        assert!(valid.validate());
        assert!(
            !NotificationBadge {
                count: -1,
                image: None
            }
            .validate()
        );
        assert!(
            !NotificationBadge {
                count: 2_147_483_648,
                image: None
            }
            .validate()
        );
        assert!(
            !NotificationBadge {
                count: 0,
                image: Some(Some("data:image/jpeg;base64,x".to_string())),
            }
            .validate()
        );

        let mut state = NotificationBadgeState::default();
        let applied = state.apply(&valid, false);
        assert_eq!(applied.count, 2);
        assert_eq!(
            state.accessibility_label(),
            "2 threads with new notifications"
        );
        let focused = state.apply(&valid, true);
        assert_eq!(focused.count, 0, "focused window suppresses the badge");
        assert_eq!(state.accessibility_label(), "");
    }

    #[test]
    fn notification_texts_and_kinds() {
        assert_eq!(NotificationKind::TurnFinished.as_str(), "turn-finished");
        assert_eq!(NotificationKind::ApprovalNeeded.as_str(), "approval-needed");
        assert_eq!(NotificationKind::Failure.as_str(), "failure");
        assert_eq!(
            NotificationKind::TurnFinished.gate_kind(),
            ThreadNotificationKind::Completion
        );
        assert_eq!(
            NotificationKind::ApprovalNeeded.gate_kind(),
            ThreadNotificationKind::Input
        );
        assert_eq!(
            NotificationKind::Failure.gate_kind(),
            ThreadNotificationKind::Input
        );
        assert_eq!(
            notification_text(NotificationKind::TurnFinished, "Fix login"),
            ("Fix login".to_string(), "Turn finished".to_string())
        );
        assert_eq!(
            notification_text(NotificationKind::ApprovalNeeded, "  "),
            ("Ortres".to_string(), "Approval needed".to_string())
        );
        assert_eq!(
            notification_text(NotificationKind::Failure, "Build"),
            ("Build".to_string(), "Something went wrong".to_string())
        );
        assert_eq!(ThreadNotificationKind::Input.as_str(), "input");
        assert_eq!(ThreadNotificationKind::Completion.as_str(), "completion");
        assert_eq!(RELEASED_COMPLETION_GRACE_MS, 5_000);
    }

    #[test]
    fn gate_first_sighting_and_pause() {
        let mut gate = ThreadNotificationGate::new();
        let settled = observation(None, None, true, Some(9_000), true);
        // First sighting never notifies, and marks handled.
        assert!(
            gate.observe("t1", None, &settled, ObserveOptions::default(), 9_000)
                .is_empty()
        );
        // A later same-completion observation stays silent (already handled).
        let prior = observation(None, None, true, Some(9_000), false);
        assert!(
            gate.observe(
                "t1",
                Some(&prior),
                &settled,
                ObserveOptions::default(),
                9_500
            )
            .is_empty()
        );

        // Pause stops grace timers; the next observation restarts them.
        let wake = observation(None, None, true, Some(20_000), true);
        assert!(
            gate.observe("t1", Some(&prior), &wake, ObserveOptions::default(), 20_000)
                .is_empty()
        );
        gate.pause();
        assert!(gate.pump(999_999).is_empty(), "paused timers never fire");
        // Re-observing the same wake restarts the grace.
        assert!(
            gate.observe("t1", Some(&prior), &wake, ObserveOptions::default(), 30_000)
                .is_empty()
        );
        let fired = gate.pump(30_000 + RELEASED_COMPLETION_GRACE_MS);
        assert_eq!(
            fired,
            [("t1".to_string(), ThreadNotificationKind::Completion)]
        );
    }
}
