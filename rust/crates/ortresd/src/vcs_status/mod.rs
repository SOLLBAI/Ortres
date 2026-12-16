//! Git status served by ortresd. Node's `VcsStatusBroadcaster` still owns the
//! cache, the HEAD watches, the fetches and the events; it asks here for each
//! local and remote read instead of running git.

pub mod caches;
pub mod local;
pub mod remote;

use crate::vcs_branch::VcsState;
use ortres_protocol::Failure;
use serde_json::Value;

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
