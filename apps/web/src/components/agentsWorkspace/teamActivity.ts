import { hasSimulatedWork } from "./orchestration";
import { pendingBatches } from "./replyBatching";
import type { AgentsWorkspaceState, WorkspaceEvent } from "./types";

/**
 * A team's Activity shows its own events and its members' work, never another team's or the
 * workspace-level seed event.
 */
export function groupActivityEvents(
  events: ReadonlyArray<WorkspaceEvent>,
  groupId: string,
  memberIds: ReadonlySet<string>,
): ReadonlyArray<WorkspaceEvent> {
  return events.filter(
    (event) =>
      event.groupId === groupId || (event.agentId !== null && memberIds.has(event.agentId)),
  );
}

/**
 * Whether a team still has work that needs its runtime: a run in a member's session (a run held
 * for Continue waits for the user, so it does not count), a task waiting for a member, a manager
 * wake due, messages waiting for their reply delay, or members the orchestration tick simulates.
 */
export function hasActiveTeamWork(
  state: AgentsWorkspaceState,
  pendingManagerWake = false,
): boolean {
  const running = (state.groupRequests ?? []).some(
    (request) => request.status === "running" && request.interrupted === undefined,
  );
  const queued = state.tasks.some((task) => task.status === "queued");
  return (
    pendingManagerWake ||
    running ||
    queued ||
    pendingBatches(state).length > 0 ||
    hasSimulatedWork(state)
  );
}
