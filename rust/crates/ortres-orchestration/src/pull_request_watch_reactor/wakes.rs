//! What a pass records in the watches, and the wakes it sends.

use std::collections::HashSet;
use std::sync::Arc;

use serde_json::{Value, json};

use super::read_group::READ_FAILURE_LIMIT;
use super::{Reactor, Target, WatchEndReason, WatchLife};
use crate::orchestrator::helpers::{spread, text};
use crate::pull_request_sync_reactor::support::{Failure, caught};
use crate::pull_request_watch::tag_names::{
    NotificationOutcome, NotificationSource, OrchestrationV2Notification,
    PullRequestWatchEndDetail, PullRequestWatchWake, combine_pull_request_wakes,
    pull_request_watch_end_message,
};

#[derive(Debug, Clone)]
pub(super) struct Wake {
    pub(super) message: PullRequestWatchWake,
    /// Absent when no remarks were judged.
    pub(super) includes_remarks: Option<bool>,
}

/// A wake a pass holds back so each thread gets one for everything the pass found.
pub(super) struct HeldWake {
    pub(super) group_key: String,
    pub(super) target: Arc<Target>,
    pub(super) next: Option<Value>,
    pub(super) ended_watch: Option<Value>,
    pub(super) wake: Wake,
    pub(super) reason: Option<WatchEndReason>,
}

fn minutes(ms: i64) -> i64 {
    ((ms + 30_000) / 60_000).max(0)
}

/// What a `thread.pull-request-watch.sync` says about one pull request.
fn watch_change(target: &Target, next: Option<&Value>, ended_watch: Option<&Value>) -> Value {
    let mut change = target.identity();
    change["startedAt"] = target.watch["startedAt"].clone();
    change["watch"] = json!(next);
    // Lets the orchestrator tell that a push cleared the answer while this read was in flight.
    if let Some(checks_pending) = target.watch.get("checksPending") {
        change["checksPendingBefore"] = checks_pending.clone();
    }
    if let Some(ended_watch) = ended_watch {
        change["endedWatch"] = ended_watch.clone();
    }
    change
}

impl Reactor {
    fn report_end(&self, life: &WatchLife, reason: WatchEndReason) {
        let now = self.services.clock.now();
        let quiet_ms = now - life.pushed_at;
        tracing::info!(
            thread_id = life.thread_id,
            pull_request = life.pull_request,
            reason = reason.as_str(),
            minutes = minutes(now - life.started_at),
            quiet_minutes = minutes(quiet_ms),
            longest_quiet_minutes = minutes(life.longest_quiet_ms.max(quiet_ms)),
            wakes = life.wakes,
            reads = life.reads,
            partial = life.started_at < self.booted_at,
            "pull request watch ended"
        );
    }

    /// Reports the watches that are no longer there.
    pub(super) fn report_stopped(&self, targets: &[Arc<Target>]) {
        let present: HashSet<String> = targets.iter().map(|target| target.life_key()).collect();
        let mut state = self.state();
        state.lives.retain(|key, life| {
            let is_present = present.contains(key);
            if !is_present {
                self.report_end(life, WatchEndReason::Stopped);
            }
            is_present
        });
    }

    pub(super) fn ended(&self, target: &Target, reason: WatchEndReason) {
        let mut state = self.state();
        let life = state.life_of(target).clone();
        state.lives.remove(&target.life_key());
        self.report_end(&life, reason);
    }

    fn woke(&self, target: &Target) {
        self.state().life_of(target).wakes += 1;
    }

    /// The orchestrator applies this only while the same watch is on, so a stop or restart that
    /// lands during the host read wins.
    pub(super) async fn record(
        &self,
        target: &Target,
        next: Option<&Value>,
        wake: Option<&Wake>,
        ended_watch: Option<&Value>,
    ) -> Result<(), Failure> {
        let mut change = watch_change(target, next, ended_watch);
        let uuid = (self.services.random_uuid)();
        if let Some(wake) = wake {
            change["wake"] = wake.message.to_value();
            if let Some(includes_remarks) = wake.includes_remarks {
                change["wake"]["includesRemarks"] = json!(includes_remarks);
            }
            change["wake"]["messageId"] = json!(format!("message:pr-watch:{uuid}"));
        }
        self.sync(&target.thread_id, &uuid, change).await
    }

    async fn sync(&self, thread_id: &str, uuid: &str, change: Value) -> Result<(), Failure> {
        let command = json!({
            "type": "thread.pull-request-watch.sync",
            "commandId": format!("server:pr-watch:{thread_id}:{uuid}"),
            "threadId": thread_id,
        });
        let command = spread(&command, change);
        Ok(self.services.orchestrator.dispatch(command).await?)
    }

    pub(super) async fn give_up(&self, target: Arc<Target>, cause: Failure) -> Result<(), Failure> {
        // The message is the host's own setup instruction, never the subprocess output in `cause`.
        let unusable = match &cause {
            Failure::Encoded(error)
                if error["_tag"] == "PullRequestUnavailableError"
                    && error["reason"] != "provider-unsupported" =>
            {
                text(error, "message")
            }
            _ => None,
        };
        let (number, url) = (target.number(), target.url());
        let subject = format!("Ortres stopped watching pull request #{number} ({url}) because");
        let (text, why) = match unusable {
            None => (
                format!(
                    "{subject} it failed to read it from the host {READ_FAILURE_LIMIT} times in a row. Check it yourself, and call watch_pull_request only if it is still open."
                ),
                "could not read it",
            ),
            Some(message) => (
                format!(
                    "{subject} the Ortres server cannot use the host: {message} Fix that on the server, then call watch_pull_request only if it is still open."
                ),
                "host not set up on the server",
            ),
        };
        let wake = Wake {
            message: PullRequestWatchWake {
                text,
                notification: OrchestrationV2Notification {
                    source: NotificationSource::Monitor,
                    outcome: NotificationOutcome::Failed,
                    summary: format!("#{number}: stopped watching, {why}"),
                },
            },
            includes_remarks: None,
        };
        match self.record(&target, None, Some(&wake), None).await {
            Ok(()) => self.woke(&target),
            Err(_) => self.record(&target, None, None, None).await?,
        }
        self.ended(&target, WatchEndReason::Unreadable);
        Ok(())
    }

    pub(super) fn hold(&self, wake: HeldWake) {
        self.state().held.push(wake);
    }

    /// `finished`: ends the watch on a pull request that is no longer open.
    pub(super) async fn finish(
        &self,
        group_key: String,
        target: Arc<Target>,
        detail: &PullRequestWatchEndDetail,
    ) -> Result<(), Failure> {
        let reason = if detail.state == "merged" {
            WatchEndReason::Merged
        } else {
            WatchEndReason::Closed
        };
        let is_own = self.state().ended_by_agent(&target);
        if is_own {
            self.record(&target, None, None, None).await?;
            self.ended(&target, reason);
            return Ok(());
        }
        let number = target.link["number"].as_i64().unwrap_or_default();
        let message = pull_request_watch_end_message(number, target.url(), detail);
        self.hold(HeldWake {
            group_key,
            target,
            next: None,
            ended_watch: None,
            wake: Wake {
                message,
                includes_remarks: None,
            },
            reason: Some(reason),
        });
        Ok(())
    }

    fn note_sent(&self, item: &HeldWake) {
        self.woke(&item.target);
        if let Some(reason) = item.reason {
            self.ended(&item.target, reason);
        }
    }

    async fn send_one(&self, item: &HeldWake) {
        let (next, ended_watch) = (item.next.as_ref(), item.ended_watch.as_ref());
        let sent = self.record(&item.target, next, Some(&item.wake), ended_watch);
        match caught(sent).await {
            Ok(()) => self.note_sent(item),
            Err(cause) => {
                self.state().last_reads.remove(&item.group_key);
                tracing::warn!(
                    thread_id = item.target.thread_id,
                    pull_request = item.group_key,
                    %cause,
                    "pull request watch update failed"
                );
            }
        }
    }

    async fn send_together(&self, first: &HeldWake, rest: &[HeldWake]) -> Result<(), Failure> {
        let items = || std::iter::once(first).chain(rest);
        let messages: Vec<PullRequestWatchWake> =
            items().map(|item| item.wake.message.clone()).collect();
        let Some(combined) = combine_pull_request_wakes(&messages) else {
            return Ok(());
        };
        let change_of = |item: &HeldWake| {
            let (next, ended_watch) = (item.next.as_ref(), item.ended_watch.as_ref());
            watch_change(&item.target, next, ended_watch)
        };
        let others: Vec<Value> = rest
            .iter()
            .map(|item| {
                let mut other = change_of(item);
                if item.wake.includes_remarks == Some(true) {
                    other["includesRemarks"] = json!(true);
                }
                other
            })
            .collect();
        let sections: Vec<Value> = messages
            .iter()
            .map(|message| {
                json!({
                    "text": message.text,
                    "outcome": message.notification.outcome.as_str(),
                    "summary": message.notification.summary,
                })
            })
            .collect();
        let uuid = (self.services.random_uuid)();
        let mut wake = combined.to_value();
        if first.wake.includes_remarks == Some(true) {
            wake["includesRemarks"] = json!(true);
        }
        wake["sections"] = json!(sections);
        wake["messageId"] = json!(format!("message:pr-watch:{uuid}"));
        let mut change = change_of(first);
        change["others"] = json!(others);
        change["wake"] = wake;
        self.sync(&first.target.thread_id, &uuid, change).await?;
        items().for_each(|item| self.note_sent(item));
        Ok(())
    }

    pub(super) async fn send_held(&self) {
        let held = std::mem::take(&mut self.state().held);
        let mut threads: Vec<Vec<HeldWake>> = Vec::new();
        for item in held {
            let thread_id = &item.target.thread_id;
            let mut known = threads.iter_mut();
            match known.find(|items| items[0].target.thread_id == *thread_id) {
                Some(items) => items.push(item),
                None => threads.push(vec![item]),
            }
        }
        for items in &threads {
            if let [first, rest @ ..] = items.as_slice()
                && !rest.is_empty()
                && caught(self.send_together(first, rest)).await.is_ok()
            {
                continue;
            }
            // A watch that ended or moved during the pass fails the whole command; each then goes
            // on its own, as the orchestrator decides for it alone.
            for item in items {
                self.send_one(item).await;
            }
        }
    }
}
