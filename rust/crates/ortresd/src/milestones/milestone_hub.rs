#![allow(dead_code)]

//! In-memory milestone hub, ported from `apps/server/src/milestones/MilestoneHub.ts`.
//!
//! The contract's `MilestoneEvent`/`MilestoneFilter`/`MilestoneId` types are not yet generated in
//! `ortres-types`, so the hub keeps those declarations as JSON `Value`/`String` aliases and ports
//! the `milestoneMatches` predicate locally.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use futures::StreamExt;
use futures::future;
use futures::stream::{self, BoxStream};
use serde_json::Value;
use tokio::sync::Notify;

use crate::iso;

pub const KEPT: usize = 1_000;
pub const IDS_KEPT: usize = 4 * KEPT;
pub const SUBSCRIBER_BACKLOG: usize = 256;
pub const RECENT_LIMIT: usize = 200;

pub type MilestoneId = String;
pub type MilestoneEvent = Value;
pub type MilestoneFilter = Value;

/// A milestone and the cursor that reads on after it.
#[derive(Debug, Clone, PartialEq)]
pub struct PositionedMilestone {
    pub event: MilestoneEvent,
    pub cursor: String,
}

/// Where a cursor read starts. `None` starts from now.
#[derive(Debug, Clone, Default)]
pub struct MilestoneReadOptions {
    pub cursor: Option<String>,
    pub max_age_ms: Option<i64>,
    pub filter: Option<MilestoneFilter>,
}

/// What a follower reads after its start: a milestone, a position passed without one, or a gap.
#[derive(Debug, Clone, PartialEq)]
pub enum MilestoneFollowItem {
    Milestone {
        event: MilestoneEvent,
        cursor: String,
    },
    Position {
        cursor: String,
    },
    Gap {
        cursor: String,
    },
}

#[derive(Debug, Clone)]
pub struct Kept {
    pub event: MilestoneEvent,
    pub seq: u64,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn is_js_whitespace(character: char) -> bool {
    matches!(
        character,
        '\u{0009}'..='\u{000d}'
            | '\u{0020}'
            | '\u{00a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

fn base36(mut value: u64) -> String {
    if value == 0 {
        return "0".to_string();
    }
    let mut digits = Vec::new();
    while value > 0 {
        let digit = (value % 36) as u8;
        digits.push(if digit < 10 {
            char::from(b'0' + digit)
        } else {
            char::from(b'a' + digit - 10)
        });
        value /= 36;
    }
    digits.into_iter().rev().collect()
}

fn epoch_string(now_ms: i64) -> String {
    if now_ms < 0 {
        format!("-{}", base36(now_ms.unsigned_abs()))
    } else {
        base36(now_ms as u64)
    }
}

fn cursor_at(epoch: &str, at: u64) -> String {
    format!("{epoch}.{at}")
}

fn parse_cursor_number(text: &str) -> Option<u64> {
    let trimmed = text.trim_matches(is_js_whitespace);
    if trimmed.is_empty() {
        return Some(0);
    }
    let parse_radix = |digits: &str, radix: u32| -> Option<u64> {
        if digits.is_empty() || !digits.bytes().all(|byte| char::from(byte).is_digit(radix)) {
            return None;
        }
        let value = u64::from_str_radix(digits, radix).ok()?;
        (value <= 9_007_199_254_740_991).then_some(value)
    };
    if let Some(rest) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        return parse_radix(rest, 16);
    }
    if let Some(rest) = trimmed
        .strip_prefix("0b")
        .or_else(|| trimmed.strip_prefix("0B"))
    {
        return parse_radix(rest, 2);
    }
    if let Some(rest) = trimmed
        .strip_prefix("0o")
        .or_else(|| trimmed.strip_prefix("0O"))
    {
        return parse_radix(rest, 8);
    }
    let value = trimmed.parse::<f64>().ok()?;
    if !value.is_finite() || value < 0.0 || value.fract() != 0.0 || value > 9_007_199_254_740_991.0
    {
        return None;
    }
    Some(value as u64)
}

fn array_contains(array: &[Value], value: &Value) -> bool {
    array.iter().any(|candidate| candidate == value)
}

/// The contracts' `milestoneMatches` predicate over JSON milestone events.
pub fn milestone_matches(event: &MilestoneEvent, filter: Option<&MilestoneFilter>) -> bool {
    let Some(filter) = filter else {
        return !event
            .get("isSubagentChild")
            .and_then(Value::as_bool)
            .unwrap_or(false);
    };
    let filter_object = match filter.as_object() {
        Some(object) => object,
        None => return false,
    };
    let include_children = filter_object.get("includeSubagentChildren") == Some(&Value::Bool(true));
    let is_child = event
        .get("isSubagentChild")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !include_children && is_child {
        return false;
    }
    if let Some(types) = filter_object.get("types").and_then(Value::as_array) {
        let event_type = event.get("type").unwrap_or(&Value::Null);
        if !array_contains(types, event_type) {
            return false;
        }
    }
    if let Some(project_ids) = filter_object.get("projectIds").and_then(Value::as_array) {
        let event_project = event.get("projectId").unwrap_or(&Value::Null);
        if event_project.is_null() || !array_contains(project_ids, event_project) {
            return false;
        }
    }
    if let Some(thread_ids) = filter_object.get("threadIds").and_then(Value::as_array) {
        let event_thread = event.get("threadId").unwrap_or(&Value::Null);
        if event_thread.is_null() || !array_contains(thread_ids, event_thread) {
            return false;
        }
    }
    if let Some(workflows) = filter_object.get("workflows").and_then(Value::as_array) {
        let Some(event_workflow) = event.get("workflow") else {
            return false;
        };
        if !array_contains(workflows, event_workflow) {
            return false;
        }
    }
    if let Some(workflow_run_ids) = filter_object
        .get("workflowRunIds")
        .and_then(Value::as_array)
    {
        let Some(event_workflow_run) = event.get("workflowRunId") else {
            return false;
        };
        if !array_contains(workflow_run_ids, event_workflow_run) {
            return false;
        }
    }
    true
}

struct Subscriber {
    queue: Mutex<VecDeque<Kept>>,
    notify: Notify,
}

struct SubscriberGuard {
    inner: Arc<Mutex<HubInner>>,
    id: u64,
}

impl Drop for SubscriberGuard {
    fn drop(&mut self) {
        let mut inner = lock(&self.inner);
        inner.subscribers.remove(&self.id);
    }
}

struct HubInner {
    kept: VecDeque<Kept>,
    seen: HashSet<MilestoneId>,
    seen_order: VecDeque<MilestoneId>,
    seq: u64,
    epoch: String,
    subscribers: HashMap<u64, Arc<Subscriber>>,
    next_subscriber: u64,
}

impl HubInner {
    fn new(now_ms: i64) -> Self {
        HubInner {
            kept: VecDeque::new(),
            seen: HashSet::new(),
            seen_order: VecDeque::new(),
            seq: 0,
            epoch: epoch_string(now_ms),
            subscribers: HashMap::new(),
            next_subscriber: 0,
        }
    }

    fn seq_of(&self, cursor: &str) -> Option<u64> {
        let mut parts = cursor.split('.');
        let cursor_epoch = parts.next()?;
        let at = parts.next()?;
        if cursor_epoch != self.epoch {
            return None;
        }
        let value = parse_cursor_number(at)?;
        (value <= self.seq).then_some(value)
    }

    fn cursor_at(&self, at: u64) -> String {
        cursor_at(&self.epoch, at)
    }

    fn positioned(&self, entry: &Kept) -> PositionedMilestone {
        PositionedMilestone {
            event: entry.event.clone(),
            cursor: self.cursor_at(entry.seq),
        }
    }

    fn remember(&mut self, event: MilestoneEvent) -> Option<Kept> {
        let id = event
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if self.seen.contains(&id) {
            return None;
        }
        self.seen.insert(id.clone());
        self.seen_order.push_back(id);
        if self.seen.len() > IDS_KEPT
            && let Some(oldest) = self.seen_order.pop_front()
        {
            self.seen.remove(&oldest);
        }
        self.seq += 1;
        let entry = Kept {
            event,
            seq: self.seq,
        };
        self.kept.push_back(entry.clone());
        if self.kept.len() > KEPT {
            self.kept.pop_front();
        }
        Some(entry)
    }

    fn after(&self, options: &MilestoneReadOptions, now: i64) -> (Vec<Kept>, bool) {
        let Some(cursor) = options.cursor.as_deref() else {
            return (Vec::new(), false);
        };
        let from = self.seq_of(cursor);
        let oldest = self
            .kept
            .front()
            .map(|entry| entry.seq)
            .unwrap_or(self.seq + 1);
        let mut entries: Vec<Kept> = match from {
            Some(from) => self
                .kept
                .iter()
                .filter(|entry| entry.seq > from)
                .cloned()
                .collect(),
            None => self.kept.iter().cloned().collect(),
        };
        let mut truncated = match from {
            None => true,
            Some(from) => from < oldest.saturating_sub(1),
        };
        if let Some(max_age_ms) = options.max_age_ms {
            let floor = now.saturating_sub(max_age_ms);
            let before = entries.len();
            entries.retain(|entry| {
                entry
                    .event
                    .get("occurredAt")
                    .and_then(Value::as_str)
                    .and_then(iso::parse)
                    .is_some_and(|millis| millis >= floor)
            });
            if entries.len() < before {
                truncated = true;
            }
        }
        (entries, truncated)
    }

    fn recent(
        &self,
        since_id: Option<&str>,
        limit: Option<usize>,
        filter: Option<&MilestoneFilter>,
    ) -> (Vec<MilestoneEvent>, bool) {
        let limit = limit.unwrap_or(RECENT_LIMIT).clamp(1, KEPT);
        let at = since_id.map(|id| {
            self.kept
                .iter()
                .position(|entry| entry.event.get("id").and_then(Value::as_str) == Some(id))
        });
        let gap = matches!(at, Some(None));
        let start = at.flatten().map(|index| index + 1).unwrap_or(0);
        let matching: Vec<MilestoneEvent> = self
            .kept
            .iter()
            .skip(start)
            .map(|entry| entry.event.clone())
            .filter(|event| milestone_matches(event, filter))
            .collect();
        let matching_len = matching.len();
        let events: Vec<MilestoneEvent> = if since_id.is_some() && !gap {
            matching.into_iter().take(limit).collect()
        } else {
            let skip = matching_len.saturating_sub(limit);
            matching.into_iter().skip(skip).collect()
        };
        let truncated = gap || events.len() < matching_len;
        (events, truncated)
    }

    fn read(
        &self,
        options: &MilestoneReadOptions,
        limit: usize,
        now: i64,
    ) -> (Vec<PositionedMilestone>, String, bool, bool) {
        let (entries, truncated) = self.after(options, now);
        let matching: Vec<Kept> = entries
            .into_iter()
            .filter(|entry| milestone_matches(&entry.event, options.filter.as_ref()))
            .collect();
        let limit = limit.max(1);
        let has_more = limit < matching.len();
        let events: Vec<PositionedMilestone> = matching
            .iter()
            .take(limit)
            .map(|entry| self.positioned(entry))
            .collect();
        let cursor = if has_more {
            let last_seq = matching
                .get(limit - 1)
                .map(|entry| entry.seq)
                .unwrap_or(self.seq);
            self.cursor_at(last_seq)
        } else {
            self.cursor_at(self.seq)
        };
        (events, cursor, truncated, has_more)
    }
}

/// The milestone hub service.
#[derive(Clone)]
pub struct MilestoneHub {
    inner: Arc<Mutex<HubInner>>,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
}

pub fn make(clock: Arc<dyn Fn() -> i64 + Send + Sync>) -> MilestoneHub {
    let now = clock();
    MilestoneHub {
        inner: Arc::new(Mutex::new(HubInner::new(now))),
        clock,
    }
}

pub fn layer() -> MilestoneHub {
    make(Arc::new(|| {
        match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(duration) => duration.as_millis().min(i64::MAX as u128) as i64,
            Err(_) => 0,
        }
    }))
}

impl MilestoneHub {
    fn subscribe_raw(&self) -> BoxStream<'static, Kept> {
        let subscriber = Arc::new(Subscriber {
            queue: Mutex::new(VecDeque::new()),
            notify: Notify::new(),
        });
        let id = {
            let mut inner = lock(&self.inner);
            let id = inner.next_subscriber;
            inner.next_subscriber += 1;
            inner.subscribers.insert(id, Arc::clone(&subscriber));
            id
        };
        let guard = SubscriberGuard {
            inner: Arc::clone(&self.inner),
            id,
        };
        stream::unfold((subscriber, guard), |(subscriber, guard)| async move {
            loop {
                if let Some(entry) = { lock(&subscriber.queue).pop_front() } {
                    return Some((entry, (subscriber, guard)));
                }
                subscriber.notify.notified().await;
            }
        })
        .boxed()
    }

    pub fn publish(&self, event: MilestoneEvent) {
        let mut inner = lock(&self.inner);
        let Some(entry) = inner.remember(event) else {
            return;
        };
        for subscriber in inner.subscribers.values() {
            {
                let mut queue = lock(&subscriber.queue);
                queue.push_back(entry.clone());
                if queue.len() > SUBSCRIBER_BACKLOG {
                    queue.pop_front();
                }
            }
            subscriber.notify.notify_one();
        }
    }

    pub fn subscribe(&self, filter: Option<MilestoneFilter>) -> BoxStream<'static, MilestoneEvent> {
        self.subscribe_raw()
            .filter_map(move |entry| {
                let matches = milestone_matches(&entry.event, filter.as_ref());
                future::ready(matches.then_some(entry.event))
            })
            .boxed()
    }

    pub fn recent(
        &self,
        since_id: Option<&str>,
        limit: Option<usize>,
        filter: Option<&MilestoneFilter>,
    ) -> (Vec<MilestoneEvent>, bool) {
        let inner = lock(&self.inner);
        inner.recent(since_id, limit, filter)
    }

    pub fn read(
        &self,
        options: &MilestoneReadOptions,
        limit: usize,
    ) -> (Vec<PositionedMilestone>, String, bool, bool) {
        let now = (self.clock)();
        let inner = lock(&self.inner);
        inner.read(options, limit, now)
    }

    pub fn follow(
        &self,
        options: &MilestoneReadOptions,
    ) -> (String, bool, BoxStream<'static, MilestoneFollowItem>) {
        let raw = self.subscribe_raw();
        let now = (self.clock)();
        let (replay, truncated, result_cursor, last_initial, epoch) = {
            let inner = lock(&self.inner);
            let (events, caught_cursor, truncated, _has_more) = inner.read(options, KEPT, now);
            let result_cursor = match events.first() {
                None => caught_cursor.clone(),
                Some(first) => {
                    let first_seq = inner.seq_of(&first.cursor).unwrap_or(0);
                    cursor_at(&inner.epoch, first_seq.saturating_sub(1))
                }
            };
            let mut replay: Vec<MilestoneFollowItem> = Vec::new();
            for positioned in &events {
                replay.push(MilestoneFollowItem::Milestone {
                    event: positioned.event.clone(),
                    cursor: positioned.cursor.clone(),
                });
            }
            if !events.is_empty()
                && events
                    .last()
                    .is_some_and(|last| last.cursor != caught_cursor)
            {
                replay.push(MilestoneFollowItem::Position {
                    cursor: caught_cursor.clone(),
                });
            }
            let last_initial = inner.seq_of(&caught_cursor).unwrap_or(0);
            (
                replay,
                truncated,
                result_cursor,
                last_initial,
                inner.epoch.clone(),
            )
        };

        let last = Arc::new(AtomicU64::new(last_initial));
        let filter = options.filter.clone();
        let live = raw.flat_map(move |entry| {
            let previous = last.load(AtomicOrdering::SeqCst);
            if entry.seq <= previous {
                return stream::iter(Vec::<MilestoneFollowItem>::new());
            }
            let gap = entry.seq > previous + 1;
            last.store(entry.seq, AtomicOrdering::SeqCst);
            let cursor = cursor_at(&epoch, entry.seq);
            let item = if milestone_matches(&entry.event, filter.as_ref()) {
                MilestoneFollowItem::Milestone {
                    event: entry.event,
                    cursor: cursor.clone(),
                }
            } else {
                MilestoneFollowItem::Position {
                    cursor: cursor.clone(),
                }
            };
            let mut items = Vec::new();
            if gap {
                items.push(MilestoneFollowItem::Gap {
                    cursor: cursor_at(&epoch, entry.seq - 1),
                });
            }
            items.push(item);
            stream::iter(items)
        });
        let items = stream::iter(replay).chain(live).boxed();
        (result_cursor, truncated, items)
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::{AtomicI64, Ordering};

    use futures::StreamExt;
    use serde_json::json;

    use super::*;

    fn settled(id: &str, child: bool, project: &str) -> MilestoneEvent {
        json!({
            "id": id,
            "type": "thread.run_settled",
            "occurredAt": "2026-11-20T00:00:00.000Z",
            "projectId": project,
            "threadId": format!("thread:{id}"),
            "parentThreadId": if child { Some("thread:parent") } else { None },
            "actor": {"type": "agent"},
            "isSubagentChild": child,
            "runId": format!("run:{id}"),
            "outcome": "completed",
        })
    }

    fn workflow_ended(id: &str, workflow_run_id: &str) -> MilestoneEvent {
        json!({
            "id": id,
            "type": "workflow.run_ended",
            "occurredAt": "2026-11-20T00:00:00.000Z",
            "projectId": null,
            "threadId": null,
            "parentThreadId": null,
            "actor": {"type": "system"},
            "isSubagentChild": false,
            "workflowRunId": workflow_run_id,
            "workflow": "review",
            "runTitle": "Review",
            "parentWorkflowRunId": null,
            "outcome": "completed",
            "detail": null,
        })
    }

    fn ids(events: &[MilestoneEvent]) -> Vec<String> {
        events
            .iter()
            .filter_map(|event| event.get("id").and_then(Value::as_str).map(str::to_string))
            .collect()
    }

    async fn stream_ids(stream: BoxStream<'static, MilestoneEvent>, count: usize) -> Vec<String> {
        let events: Vec<MilestoneEvent> = stream.take(count).collect().await;
        ids(&events)
    }

    #[test]
    fn fans_out_to_every_subscriber_muting_subagent_children_unless_asked_for() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let now = Arc::new(AtomicI64::new(0));
        let clock_now = Arc::clone(&now);
        let hub = make(Arc::new(move || clock_now.load(Ordering::SeqCst)));

        runtime.block_on(async {
            let muted = hub.subscribe(None);
            let everything = hub.subscribe(Some(json!({"includeSubagentChildren": true})));
            let project_b = hub.subscribe(Some(json!({"projectIds": ["project:b"]})));
            let run_r1 = hub.subscribe(Some(json!({"workflowRunIds": ["r1"]})));

            hub.publish(settled("a", false, "project:a"));
            hub.publish(settled("child", true, "project:a"));
            hub.publish(settled("a", false, "project:a"));
            hub.publish(settled("b", false, "project:b"));
            hub.publish(workflow_ended("w0", "r0"));
            hub.publish(workflow_ended("w1", "r1"));

            assert_eq!(stream_ids(muted, 4).await, vec!["a", "b", "w0", "w1"]);
            assert_eq!(stream_ids(everything, 3).await, vec!["a", "child", "b"]);
            assert_eq!(stream_ids(project_b, 1).await, vec!["b"]);
            assert_eq!(stream_ids(run_r1, 1).await, vec!["w1"]);
            let (recent, _) = hub.recent(None, None, None);
            assert_eq!(ids(&recent), vec!["a", "b", "w0", "w1"]);
        });
    }

    #[test]
    fn pages_forward_from_a_kept_id_and_says_when_the_answer_is_cut_short() {
        let now = Arc::new(AtomicI64::new(0));
        let clock_now = Arc::clone(&now);
        let hub = make(Arc::new(move || clock_now.load(Ordering::SeqCst)));
        for index in 0..1_005 {
            hub.publish(settled(&format!("e{index}"), false, "project:a"));
        }

        let (after, after_truncated) = hub.recent(Some("e1000"), Some(3), None);
        assert_eq!(ids(&after), vec!["e1001", "e1002", "e1003"]);
        assert!(after_truncated);
        let (rest, rest_truncated) = hub.recent(Some("e1003"), None, None);
        assert_eq!(ids(&rest), vec!["e1004"]);
        assert!(!rest_truncated);

        let (gone, gone_truncated) = hub.recent(Some("e2"), Some(2), None);
        assert_eq!(ids(&gone), vec!["e1003", "e1004"]);
        assert!(gone_truncated);
        let (newest, newest_truncated) = hub.recent(None, Some(1_000), None);
        assert_eq!(newest.len(), 1_000);
        assert_eq!(
            newest
                .first()
                .and_then(|event| event.get("id"))
                .and_then(Value::as_str),
            Some("e5")
        );
        assert!(!newest_truncated);
    }

    #[test]
    fn skips_expired_milestones_even_when_they_arrive_after_newer_ones() {
        let now = Arc::new(AtomicI64::new(0));
        let clock_now = Arc::clone(&now);
        let hub = make(Arc::new(move || clock_now.load(Ordering::SeqCst)));
        now.store(600_000, Ordering::SeqCst);
        let (_, cursor, _, _) = hub.read(&MilestoneReadOptions::default(), 1);
        let mut fresh = settled("fresh", false, "project:a");
        fresh["occurredAt"] = json!("1970-01-01T00:10:00.000Z");
        hub.publish(fresh);
        let mut expired = settled("expired", false, "project:a");
        expired["occurredAt"] = json!("1970-01-01T00:08:59.000Z");
        hub.publish(expired);
        let mut cutoff = settled("at-cutoff", false, "project:a");
        cutoff["occurredAt"] = json!("1970-01-01T00:09:00.000Z");
        hub.publish(cutoff);

        let first_options = MilestoneReadOptions {
            cursor: Some(cursor),
            max_age_ms: Some(60_000),
            filter: None,
        };
        let (first, first_cursor, first_truncated, first_has_more) = hub.read(&first_options, 1);
        assert_eq!(
            ids(&first.iter().map(|p| p.event.clone()).collect::<Vec<_>>()),
            vec!["fresh"]
        );
        assert!(first_has_more);
        assert!(first_truncated);
        let rest_options = MilestoneReadOptions {
            cursor: Some(first_cursor),
            max_age_ms: Some(60_000),
            filter: None,
        };
        let (rest, _, _, rest_has_more) = hub.read(&rest_options, 1);
        assert_eq!(
            ids(&rest.iter().map(|p| p.event.clone()).collect::<Vec<_>>()),
            vec!["at-cutoff"]
        );
        assert!(!rest_has_more);
    }

    #[test]
    fn a_followers_replay_ends_at_the_position_it_checked_past_its_last_match() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let now = Arc::new(AtomicI64::new(0));
        let clock_now = Arc::clone(&now);
        let hub = make(Arc::new(move || clock_now.load(Ordering::SeqCst)));

        runtime.block_on(async {
            let (_, cursor, _, _) = hub.read(&MilestoneReadOptions::default(), 1);
            hub.publish(settled("a", false, "project:a"));
            hub.publish(settled("b", false, "project:b"));

            let options = MilestoneReadOptions {
                cursor: Some(cursor),
                max_age_ms: None,
                filter: Some(json!({"projectIds": ["project:a"]})),
            };
            let (_, _, items) = hub.follow(&options);
            let collected: Vec<MilestoneFollowItem> = items.take(2).collect().await;
            let milestone_id = match &collected[0] {
                MilestoneFollowItem::Milestone { event, .. } => {
                    event.get("id").and_then(Value::as_str)
                }
                _ => None,
            };
            assert_eq!(milestone_id, Some("a"));
            let position_cursor = match &collected[1] {
                MilestoneFollowItem::Position { cursor } => cursor.clone(),
                _ => String::new(),
            };
            assert!(matches!(collected[1], MilestoneFollowItem::Position { .. }));
            let (_, read_cursor, _, _) = hub.read(&MilestoneReadOptions::default(), 1);
            assert_eq!(read_cursor, position_cursor);
        });
    }

    #[test]
    fn tells_a_follower_that_fell_behind_the_subscriber_backlog_where_its_gap_is() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let now = Arc::new(AtomicI64::new(0));
        let clock_now = Arc::clone(&now);
        let hub = make(Arc::new(move || clock_now.load(Ordering::SeqCst)));

        runtime.block_on(async {
            let (_, _, items) = hub.follow(&MilestoneReadOptions::default());
            for index in 0..300 {
                hub.publish(settled(&format!("e{index}"), false, "project:a"));
            }
            let collected: Vec<MilestoneFollowItem> = items.take(2).collect().await;
            assert!(matches!(collected[0], MilestoneFollowItem::Gap { .. }));
            let first_id = match &collected[1] {
                MilestoneFollowItem::Milestone { event, .. } => {
                    event.get("id").and_then(Value::as_str)
                }
                _ => None,
            };
            assert_eq!(first_id, Some("e44"));
        });
    }
}
