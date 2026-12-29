//! What ortresd and Node tell each other so that both read, and tell their readers, the same.
//!
//! Every write, refresh and finished turn of either server ends in Node raising its revision: what
//! ortresd writes is reported there first. Node passes each revision on, and clients are told from
//! here, so one write is one revision whichever server made it.

use std::sync::{Arc, LazyLock};

use futures::stream::{self, BoxStream};
use futures::{FutureExt, StreamExt};
use ortres_protocol::{Failure, Router};
use serde_json::{Value, json};

use super::super::pull_request_merge_event::Revisions;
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
    pub fn raise_unreported(&self) {
        raise(&self.pull_requests, 0);
    }

    /// A change of the threads that are linked to a pull request or an issue.
    pub fn raise_linked_threads(&self) {
        raise(&self.linked_threads, 0);
    }

    /// What Node would report of its own reads.
    pub fn raise_to(&self, revision: i64) {
        raise(&self.pull_requests, revision);
    }

    pub(super) fn receive(&self, payload: &Value) -> Option<()> {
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

impl PullRequestLive {
    /// Passes the states clients report on to Node, whose reactor syncs them. Node finds the
    /// changes itself in the details it is told of.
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
            && let Some(key) = self.rpc.resolve_sync_key(reference).await
        {
            let key = json!({
                "host": key.host, "repository": key.repository, "number": key.number,
            });
            tell_state_changed(&self.node, key).await;
        }
        Ok(Value::Null)
    }
}
