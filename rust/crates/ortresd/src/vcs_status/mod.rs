//! Git status served by ortresd. [`owner`] owns detailed status: the cache, the
//! client streams and the pollers. Node keeps the fetch, the pull request lookup
//! and the automatic pull, which ortresd asks of it (crate::node_calls).

pub mod caches;
pub mod local;
pub mod owner;
pub mod remote;
pub mod review_diff_preview;

use crate::vcs_branch::VcsState;
use serde_json::{Value, json};
use std::time::Duration;

/// The Node callback that adds `pr` to remote details: `{cwd, details}` to
/// `VcsStatusRemoteResult | null` (apps/server/src/ortresd/OrtresdNodeRequests.ts).
pub const PULL_REQUEST_STATUS: &str = "pullRequestStatus";
/// Node's forge lookups have their own timeouts; this only bounds a stalled Node.
const PULL_REQUEST_STATUS_TIMEOUT: Duration = Duration::from_secs(35);

/// Node's `readRemoteStatus` from `details` on: null outside a repository, else
/// the pull request lookup Node runs (`pullRequestStatus`).
pub async fn pull_request_status(
    state: &VcsState,
    cwd: &str,
    details: Value,
    refresh_missing_pull_request: bool,
) -> Option<Value> {
    if details.get("isRepo") != Some(&Value::Bool(true)) {
        return Some(Value::Null);
    }
    let mut payload = json!({ "cwd": cwd, "details": details });
    if refresh_missing_pull_request {
        payload["refreshMissingPullRequest"] = Value::Bool(true);
    }
    state
        .node()
        .call(PULL_REQUEST_STATUS, payload, PULL_REQUEST_STATUS_TIMEOUT)
        .await
        .ok()
}
