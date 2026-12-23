//! Git status served by ortresd. [`owner`] owns detailed status: the cache, the
//! client streams and the pollers. Node keeps the fetch, the pull request lookup
//! and the automatic pull, which ortresd asks of it (crate::node_calls).

pub mod caches;
pub mod local;
pub mod owner;
pub mod remote;
pub mod review_diff_preview;

use crate::vcs_branch::VcsState;
use ortres_protocol::Failure;
use serde_json::{Value, json};
use std::time::Duration;

/// `internal.vcs.readLocalStatus`: a fresh `VcsStatusLocalResult` for a cwd Node
/// already resolved, or a hand-back when Node must read it itself.
pub async fn read_local(state: &VcsState, payload: &Value) -> Result<Value, Failure> {
    let cwd = payload.get("cwd").and_then(Value::as_str);
    let include_branch_changes = payload.get("includeBranchChanges").and_then(Value::as_bool);
    let (Some(git), Some(cwd), Some(include_branch_changes)) =
        (state.status_git(), cwd, include_branch_changes)
    else {
        return Err(crate::methods::hand_back());
    };
    local::read_local_status(state.status_caches(), &git, cwd, include_branch_changes)
        .await
        .ok_or_else(crate::methods::hand_back)
}

/// `internal.vcs.readRemoteDetails`: Node's `GitRemoteStatusDetails` without a
/// fetch, or a hand-back. No paths are sorted, so any collation will do.
pub async fn read_remote(state: &VcsState, payload: &Value) -> Result<Value, Failure> {
    let cwd = payload.get("cwd").and_then(Value::as_str);
    let include_ahead_of_default = payload
        .get("includeAheadOfDefault")
        .and_then(Value::as_bool);
    let (Some(git), Some(cwd), Some(include_ahead_of_default)) =
        (state.git(), cwd, include_ahead_of_default)
    else {
        return Err(crate::methods::hand_back());
    };
    let hint = |key| payload.get(key).and_then(Value::as_str).map(str::to_string);
    let head = remote::Head {
        branch_ref: hint("branchRef"),
        upstream_remote_name: hint("upstreamRemoteName"),
    };
    let caches = state.status_caches();
    remote::read_remote_details(caches, &git, cwd, include_ahead_of_default, &head)
        .await
        .ok_or_else(crate::methods::hand_back)
}

/// The Node callback that adds `pr` to remote details: `{cwd, details}` to
/// `VcsStatusRemoteResult | null` (apps/server/src/ortresd/OrtresdNodeRequests.ts).
pub const PULL_REQUEST_STATUS: &str = "pullRequestStatus";
/// Node's forge lookups have their own timeouts; this only bounds a stalled Node.
const PULL_REQUEST_STATUS_TIMEOUT: Duration = Duration::from_secs(35);

/// Node's `GitManager.remoteStatus(cwd, { refreshUpstream: false })`: the remote
/// details read here, then Node's pull request lookup and the adjustment for a
/// merged one, which keep using Node's caches. `None` when either side cannot
/// answer, for the caller to hand back.
pub async fn remote_status(state: &VcsState, cwd: &str) -> Option<Value> {
    let git = state.git()?;
    let caches = state.status_caches();
    let details =
        remote::read_remote_details(caches, &git, cwd, true, &remote::Head::default()).await?;
    pull_request_status(state, cwd, details, false).await
}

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
