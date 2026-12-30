//! The parts of `apps/server/src/team/teamLiveWork.ts` that a workflow write from a tool needs.
//! Which saves change a workflow, Node judges.

use ortres_shared::team_planning::TeamMemberStatus;
use serde_json::Value;

use super::{TeamDocument, TeamDocumentAgent};

/// Thread states where a run is still live: it works, waits for the user, or is starting.
const LIVE_THREAD_STATUSES: [&str; 5] = ["queued", "preparing", "starting", "running", "waiting"];

/// The members whose threads `liveWorkingMemberIds` reads: not `except_thread_id`, as the call
/// runs inside the caller's turn.
pub fn members_to_check<'a>(
    doc: &'a TeamDocument,
    group_id: &str,
    except_thread_id: &str,
) -> Vec<(&'a TeamDocumentAgent, &'a str)> {
    doc.agents
        .iter()
        .filter(|agent| agent.group_id.as_deref() == Some(group_id))
        .filter_map(|agent| Some((agent, agent.thread_id.as_deref()?)))
        .filter(|(_, thread_id)| *thread_id != except_thread_id)
        .collect()
}

/// Whether a thread shell says its session still works. The shell is in encoded form.
pub fn is_live_shell(shell: &Value) -> bool {
    let set = |key: &str| shell.get(key).is_some_and(|value| !value.is_null());
    set("activeRunId")
        || set("pendingRuntimeRequest")
        || set("activityRunStatus")
        || shell
            .get("status")
            .and_then(Value::as_str)
            .is_some_and(|status| LIVE_THREAD_STATUSES.contains(&status))
}

/// The document without one member's own work: its status and its tasks.
pub fn without_member(doc: &TeamDocument, member_id: &str) -> TeamDocument {
    let mut next = doc.clone();
    for agent in &mut next.agents {
        if agent.id == member_id {
            agent.status = TeamMemberStatus::Idle;
        }
    }
    next.tasks.retain(|task| task.agent_id != member_id);
    next
}
