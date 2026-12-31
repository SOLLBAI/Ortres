//! Whether a team's workflow waits for its work to finish (`workflowLock.ts`).

use super::state::State;

/// `isTeamWorking`: any member works, a live session runs, or a team task is queued or running.
pub fn is_team_working(state: &State, group_id: &str) -> bool {
    state.members(group_id).any(|member| {
        matches!(
            member.status.as_str(),
            "running" | "planning" | "waiting" | "blocked"
        ) || state.is_busy(&member.id)
            || state
                .tasks
                .iter()
                .any(|task| task.agent_id == member.id && task.is_open())
    })
}
