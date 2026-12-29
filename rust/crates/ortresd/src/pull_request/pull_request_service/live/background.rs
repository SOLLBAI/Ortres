//! `PullRequestService` as the orchestrator's background services use it: the reads of GitHub are
//! made here, those of every other host by Node (OrtresdBackgroundReads.ts).
//!
//! Node's streams of merges and state changes hold ortresd's own too, as it is told of each one,
//! so they are the only ones followed here.

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use futures::stream::{self, BoxStream};
use futures::{FutureExt as _, StreamExt as _};
use ortres_orchestration::pull_request_sync_reactor::{
    PullRequestSummaries, SummaryOptions, SyncPullRequests,
};
use ortres_orchestration::pull_request_watch_reactor::{WatchFingerprint, WatchPullRequests};
use ortres_orchestration::thread_settlement_service::{
    PullRequestMergeEvent, SettlementPullRequests,
};
use serde_json::{Value, json};

use super::super::live_listings::reference_in;
use super::super::pull_request_merge_event::PullRequestService;
use super::super::refresh_after_turn;
use super::super::verdict_labels::{operation_error, optional_text};
use super::{NODE_TIMEOUT, PullRequestLive};
use crate::node_calls::NodeCalls;
use crate::orchestrator_host_ports::host_events::follow;

const READ: &str = "orchestrationPullRequestRead";
const FORGET: &str = "orchestrationPullRequestForget";
/// Past Node's own limit of 40 s on an answer (`HANDLER_TIMEOUT`).
const READ_TIMEOUT: Duration = Duration::from_secs(45);

/// The `message` getters of the contract's errors.
pub(crate) fn message_of(error: &Value) -> String {
    let field = |key: &str| optional_text(error, key);
    match (error["_tag"].as_str(), error["reason"].as_str()) {
        (Some("PullRequestOperationError"), _) => format!(
            "Pull request operation {} failed: {}",
            field("operation").unwrap_or_default(),
            field("detail").unwrap_or_default()
        ),
        (_, Some("cli-missing")) => field("requirement")
            .unwrap_or("The tool this host is read through is not installed or set up.")
            .to_owned(),
        (_, Some("cli-unauthenticated")) => field("requirement")
            .unwrap_or("This host has no working credentials.")
            .to_owned(),
        (_, Some("provider-unsupported")) => {
            "Change requests cannot be browsed for this project's host yet.".to_owned()
        }
        (_, Some("repository-without-project")) => match field("host") {
            Some(host) => format!(
                "No project in Ortres is on {host}. Add any {host} project to read its change requests."
            ),
            None => format!(
                "{} is not a project in Ortres. Add it as a project to read its change requests.",
                field("repository").unwrap_or("This repository")
            ),
        },
        (tag, _) => tag.unwrap_or("Pull request operation failed").to_owned(),
    }
}

fn with_message(mut error: Value) -> Value {
    if error.is_object() && error["message"].is_null() {
        error["message"] = json!(message_of(&error));
    }
    error
}

/// What a handler of OrtresdBackgroundReads.ts answers: `{ value }` or `{ error }`.
pub(crate) async fn read_of_node(
    node: &NodeCalls,
    tag: &str,
    payload: Value,
) -> Result<Value, Value> {
    if let Ok(mut answer) = node.call(tag, payload, READ_TIMEOUT).await {
        if let Some(value) = answer.get_mut("value") {
            return Ok(value.take());
        }
        if let Some(error) = answer.get_mut("error") {
            return Err(error.take());
        }
    }
    let error = operation_error(tag, "The server did not answer.");
    Err(with_message(error))
}

pub struct BackgroundPullRequests(pub Arc<PullRequestLive>);

impl BackgroundPullRequests {
    fn service(&self) -> &PullRequestService {
        &self.0.rpc.pull_requests
    }

    /// Whether ortresd reads this pull request itself, with nothing old left of it.
    async fn reads_here(&self, reference: &Value) -> bool {
        if self.0.services.require_settings().is_err() {
            return false;
        }
        let Ok(project) = self.service().require_project(reference).await else {
            return false;
        };
        if project.kind != "github" {
            return false;
        }
        let reference = reference_in(&project, &reference["number"]);
        self.0.catch_up(&reference).await.is_ok()
    }

    async fn ask(&self, payload: Value) -> Result<Value, Value> {
        read_of_node(&self.0.node, READ, payload).await
    }

    async fn forget(&self, reference: Value, notify_readers: bool) {
        let input = json!({ "reference": reference });
        self.service().invalidate(&input, false).await;
        // Node raises the revision that the readers of both servers follow.
        let tag = if notify_readers {
            "pullRequestsInvalidated"
        } else {
            FORGET
        };
        let told = self.0.node.call(tag, input, NODE_TIMEOUT).await;
        if told.is_err() && notify_readers {
            self.0.refreshes.raise_unreported();
        }
    }
}

impl PullRequestSummaries for BackgroundPullRequests {
    fn summary(
        &self,
        reference: Value,
        options: SummaryOptions,
    ) -> BoxFuture<'_, Result<Value, Value>> {
        async move {
            if self.reads_here(&reference).await {
                let options = refresh_after_turn::SummaryOptions {
                    recover_transient_failure: options.recover_transient_failure,
                    bypass_cache: options.bypass_cache,
                };
                let read = self.service().summary(&reference, options).boxed();
                return read.await.map_err(with_message);
            }
            self.ask(json!({
                "read": "summary",
                "reference": reference,
                "recoverTransientFailure": options.recover_transient_failure,
                "bypassCache": options.bypass_cache,
            }))
            .await
        }
        .boxed()
    }
}

impl SyncPullRequests for BackgroundPullRequests {
    fn stack(&self, reference: Value) -> BoxFuture<'_, Result<Option<Value>, Value>> {
        async move {
            let stack = if self.reads_here(&reference).await {
                let options = refresh_after_turn::StackOptions {
                    include_details: false,
                    ..refresh_after_turn::StackOptions::default()
                };
                let read = self.service().stack(&reference, options).boxed();
                read.await.map_err(with_message)?
            } else {
                self.ask(json!({ "read": "stack", "reference": reference }))
                    .await?
            };
            Ok(Some(stack).filter(|stack| !stack.is_null()))
        }
        .boxed()
    }

    fn invalidate(&self, reference: Value) -> BoxFuture<'_, ()> {
        self.forget(reference, false).boxed()
    }

    fn batches_reads(&self, reference: Value) -> BoxFuture<'_, bool> {
        async move {
            let project = self.service().require_project(&reference).await;
            if project.is_ok_and(|project| project.kind == "github") {
                return self.service().batches_reads(&reference).await;
            }
            let asked = json!({ "read": "batchesReads", "reference": reference });
            self.ask(asked).await == Ok(Value::Bool(true))
        }
        .boxed()
    }

    fn with_shared_project_reads<'a>(&'a self, sweep: BoxFuture<'a, ()>) -> BoxFuture<'a, ()> {
        self.service().with_shared_project_reads(sweep).boxed()
    }

    fn subscribe_state_changes(&self) -> BoxStream<'static, Value> {
        follow(&self.0.node, json!({ "topic": "pullRequestStates" }))
    }
}

impl WatchPullRequests for BackgroundPullRequests {
    fn watch_fingerprint(
        &self,
        reference: Value,
    ) -> BoxFuture<'_, Result<Option<WatchFingerprint>, Value>> {
        async move {
            let found = if self.reads_here(&reference).await {
                let read = self.service().watch_fingerprint(&reference).boxed();
                read.await.map_err(with_message)?
            } else {
                self.ask(json!({ "read": "watchFingerprint", "reference": reference }))
                    .await?
            };
            let text = |key: &str| optional_text(&found, key).map(str::to_owned);
            Ok(text("status")
                .zip(text("remarks"))
                .map(|(status, remarks)| WatchFingerprint {
                    status,
                    remarks,
                    covers_detail: found["coversDetail"] == true,
                }))
        }
        .boxed()
    }

    fn invalidate(&self, reference: Value, notify_readers: bool) -> BoxFuture<'_, ()> {
        self.forget(reference, notify_readers).boxed()
    }

    fn fresh_detail(&self, mut reference: Value) -> BoxFuture<'_, Result<Value, Value>> {
        async move {
            if self.reads_here(&reference).await {
                reference["allowStale"] = json!(false);
                let read = self.service().detail(&reference).boxed();
                return read.await.map_err(with_message);
            }
            self.ask(json!({ "read": "detail", "reference": reference }))
                .await
        }
        .boxed()
    }

    fn activity(&self, reference: Value) -> BoxFuture<'_, Result<Value, Value>> {
        async move {
            if self.reads_here(&reference).await {
                let read = self.service().activity(&reference).boxed();
                return read.await.map_err(with_message);
            }
            self.ask(json!({ "read": "activity", "reference": reference }))
                .await
        }
        .boxed()
    }

    fn thread_comments(&self, input: Value) -> BoxFuture<'_, Result<Value, Value>> {
        async move {
            if self.reads_here(&input).await {
                let read = self.service().thread_comments(&input).boxed();
                return read.await.map_err(with_message);
            }
            self.ask(json!({ "read": "threadComments", "reference": input }))
                .await
        }
        .boxed()
    }

    fn changes(&self, reference: Value) -> BoxStream<'static, ()> {
        let live = Arc::clone(&self.0);
        stream::once(async move {
            let service = &live.rpc.pull_requests;
            let project = service.require_project(&reference).await;
            if project.is_ok_and(|project| project.kind == "github") {
                return service.changes(&reference);
            }
            let feed = json!({ "topic": "pullRequestChanges", "reference": reference });
            follow(&live.node, feed).map(|_| ()).boxed()
        })
        .flatten()
        .boxed()
    }
}

fn merge_event(event: &Value) -> Option<PullRequestMergeEvent> {
    let text = |key: &str| optional_text(event, key).map(str::to_owned);
    Some(PullRequestMergeEvent {
        project_id: text("projectId")?,
        repository: text("repository")?,
        number: event["number"].as_u64()?,
        merged_at: text("mergedAt")?,
    })
}

impl SettlementPullRequests for BackgroundPullRequests {
    fn subscribe_merges(&self) -> BoxStream<'static, PullRequestMergeEvent> {
        follow(&self.0.node, json!({ "topic": "merges" }))
            .filter_map(|event| std::future::ready(merge_event(&event)))
            .boxed()
    }

    fn subscribe_refreshes(&self) -> BoxStream<'static, ()> {
        let refreshes = self.0.refreshes;
        refreshes
            .subscribe("pullRequests.subscribeRefreshes")
            .map(|_| ())
            .boxed()
    }
}
