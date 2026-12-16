//! Git status served by ortresd. Node's `VcsStatusBroadcaster` still owns the
//! cache, the HEAD watches and the events, because its streams also carry the
//! remote status it reads; it asks here for each local read instead of running git.

pub mod caches;
pub mod local;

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
