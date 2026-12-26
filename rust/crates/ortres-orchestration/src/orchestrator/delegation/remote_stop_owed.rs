use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `emitRemoteStopOwed`: the end that `dispatchRemoteDelegatedTaskComplete` and
    /// `dispatchRemoteDelegatedTaskStop` share. `remote_child` is `task`'s.
    pub(super) fn emit_remote_stop_owed(
        &self,
        command: &Value,
        task: &Value,
        remote_child: &Value,
        events: &mut Events,
    ) -> Dispatched {
        let _ = (task, remote_child, events);
        Err(unported(command, "emitRemoteStopOwed"))
    }
}
