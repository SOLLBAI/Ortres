//! What ortresd and Node tell each other so that both read, and tell their readers, the same.
//!
//! Every write, refresh and finished turn of either server ends in Node raising its revision: what
//! ortresd writes is reported there first. Node passes each revision on, and clients are told from
//! here, so one write is one revision whichever server made it.

use std::sync::{Arc, LazyLock};

use futures::future::BoxFuture;
use futures::stream::{self, BoxStream};
use futures::{FutureExt, StreamExt};
use ortres_protocol::{Failure, Router};
use ortres_store::pull_request_review_guides::ThreadPullRequestKey;
use serde_json::{Value, json};

use super::super::pull_request_merge_event::Revisions;
use super::super::pull_request_rpc::PullRequestSyncReactor;
use super::{NODE_TIMEOUT, PullRequestLive};
use crate::methods::hand_back;
use crate::node_calls::NodeCalls;

const REFRESHED: &str = "internal.pullRequests.refreshed";

/// The revisions clients follow.
pub struct Refreshes {
    pull_requests: Revisions,
    linked_threads: Revisions,
}

pub static REFRESHES: LazyLock<Refreshes> = LazyLock::new(Refreshes::default);

impl Default for Refreshes {
    fn default() -> Self {
        Self {
            pull_requests: Revisions::new(),
            linked_threads: Revisions::new(),
        }
    }
}

/// Node's numbers restart with its process; a client must never see one twice.
fn raise(revisions: &Revisions, revision: i64) {
    revisions.update(|current| revision.max(current + 1));
}

impl Refreshes {
    /// A write Node could not be told of.
    pub(super) fn raise_unreported(&self) {
        raise(&self.pull_requests, 0);
    }

    fn receive(&self, payload: &Value) -> Option<()> {
        let revision = payload["revision"].as_i64()?;
        let revisions = match payload["readers"].as_str()? {
            "pullRequests" => &self.pull_requests,
            "linkedThreads" => &self.linked_threads,
            _ => return None,
        };
        raise(revisions, revision);
        Some(())
    }

    /// Answers one of `pull_request_rpc::STREAMS`; the caller has checked the scope.
    pub fn subscribe(&self, method: &str) -> BoxStream<'static, Result<Vec<Value>, Failure>> {
        let revisions = match method {
            "pullRequests.subscribeRefreshes" => &self.pull_requests,
            "pullRequests.subscribeLinkedThreadRefreshes" => &self.linked_threads,
            _ => return stream::once(async { Err(hand_back()) }).boxed(),
        };
        revisions
            .subscribe()
            .map(|revision| Ok(vec![json!(revision)]))
            .boxed()
    }
}

/// What Node reports (OrtresdPullRequests.ts).
pub fn routes(router: Router, refreshes: &'static Refreshes) -> Router {
    router.unary(REFRESHED, move |payload, _| {
        let received = refreshes
            .receive(&payload)
            .map(|()| Value::Null)
            .ok_or_else(|| Failure::Die(json!(format!("Invalid payload for {REFRESHED}"))));
        std::future::ready(received).boxed()
    })
}

async fn tell_state_changed(node: &NodeCalls, key: Value) {
    // Unheard, the pull request is read on the reactor's next sweep.
    let _ = node
        .call("pullRequestStateChanged", key, NODE_TIMEOUT)
        .await;
}

/// Node's `PullRequestSyncReactor`, which reads each pull request whose state is said to change.
pub(super) struct NodeSync(pub(super) Arc<NodeCalls>);

impl PullRequestSyncReactor for NodeSync {
    fn request_sync(&self, key: ThreadPullRequestKey) -> BoxFuture<'_, ()> {
        let key = json!({ "host": key.host, "repository": key.repository, "number": key.number });
        tell_state_changed(&self.0, key).boxed()
    }
}

impl PullRequestLive {
    /// Passes the states that differ from the last ones seen on to Node, whose reactor syncs them.
    pub(super) fn forward_state_changes(&self) {
        let mut changes = self.rpc.pull_requests.subscribe_state_changes();
        let node = Arc::clone(&self.node);
        tokio::spawn(async move {
            while let Some(key) = changes.next().await {
                tell_state_changed(&node, key).await;
            }
        });
    }

    /// `pullRequests.invalidate`: both servers forget, then Node raises the revision.
    pub(super) async fn invalidate(&self, input: &Value) -> Result<Value, Failure> {
        self.rpc.pull_requests.invalidate(input, false).await;
        self.node
            .call("pullRequestsInvalidated", input.clone(), NODE_TIMEOUT)
            .await
            .map_err(|_| hand_back())?;
        // Last, so the sync cannot be answered with what Node has just forgotten.
        if let Some(reference) = input.get("reference")
            && input["filesViewedOnly"] != true
        {
            self.rpc.request_sync(reference).await;
        }
        Ok(Value::Null)
    }

    /// Tells Node of a write made here. The write stands either way; reads Node still holds run
    /// out on their own.
    pub(super) async fn report_write(&self, method: &str, mut reference: Value, succeeded: bool) {
        let (tag, payload) = if method == "pullRequests.setFilesViewed" {
            // Says nothing about the pull request itself, whose readers are left alone.
            (
                "pullRequestsInvalidated",
                json!({ "reference": reference, "filesViewedOnly": true }),
            )
        } else {
            reference["succeeded"] = json!(succeeded);
            ("pullRequestWritten", reference)
        };
        let told = self.node.call(tag, payload, NODE_TIMEOUT).await;
        if told.is_err() && succeeded && tag == "pullRequestWritten" {
            self.refreshes.raise_unreported();
        }
    }
}
