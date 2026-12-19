import type { AgentStatus, AgentsWorkspaceState, WorkspaceAgent } from "./types";
import { waitsForContinueOnly } from "./heldRuns";
import { updateAgentInWorkspace } from "./workspaceState";

/**
 * Statuses where an agent is mid-work, so its model cannot change. Paused counts too: it is
 * suspended work, and the run that carries on after it stays on the model it started with.
 */
const WORKING_STATUSES: ReadonlySet<AgentStatus> = new Set([
  "planning",
  "running",
  "waiting",
  "blocked",
  "paused",
]);

/**
 * True while a queued or running task belongs to this agent. A task waiting in the team queue
 * does not count: it is held by the manager that queued it only until a member takes it, so a
 * full queue kept the manager's model locked while the manager itself did nothing.
 */
export function agentHasActiveTask(
  tasks: ReadonlyArray<{
    readonly agentId: string;
    readonly status: string;
    readonly queue?: unknown;
  }>,
  agentId: string,
): boolean {
  return tasks.some(
    (task) =>
      task.agentId === agentId &&
      (task.status === "running" || (task.status === "queued" && task.queue === undefined)),
  );
}

/**
 * True when this agent's model may be changed: idle, or terminal (completed/failed) with nothing
 * queued or running for it. Planning, running, waiting, blocked and paused are all mid-work.
 */
export function canChangeAgentModel(
  agent: Pick<WorkspaceAgent, "id" | "status">,
  tasks: ReadonlyArray<{ readonly agentId: string; readonly status: string }>,
  groupRequests?: AgentsWorkspaceState["groupRequests"],
): boolean {
  // A member stopped by the user only waits for Continue: nothing runs, so its model can change
  // and Continue goes on with the new one.
  if (waitsForContinueOnly(groupRequests, agent.id)) return !agentHasActiveTask(tasks, agent.id);
  // A failed run has stopped. A task row left behind must not lock out the retry on another model.
  if (agent.status === "failed") return true;
  if (WORKING_STATUSES.has(agent.status)) return false;
  return !agentHasActiveTask(tasks, agent.id);
}

/** Why a model change did not happen: the agent works, or it is gone. */
export type AgentModelChange =
  | { readonly changed: true }
  | { readonly changed: false; readonly reason: "busy" | "missing" };

/**
 * Changes one agent's model, and only that agent's: the team, its leader and deputy, the other
 * members, tasks and the workflow are left alone, and no run is restarted. The idle lock is
 * checked here, not in the picker, so a picker left open while the agent starts working cannot
 * change the model: the state comes back untouched and the change is refused.
 */
export function updateAgentModelInWorkspace(
  state: AgentsWorkspaceState,
  agentId: string,
  model: string,
): { readonly state: AgentsWorkspaceState; readonly change: AgentModelChange } {
  const agent = state.agents.find((candidate) => candidate.id === agentId);
  if (agent === undefined) return { state, change: { changed: false, reason: "missing" } };
  if (agent.model === model) return { state, change: { changed: true } };
  if (!canChangeAgentModel(agent, state.tasks, state.groupRequests)) {
    return { state, change: { changed: false, reason: "busy" } };
  }
  return {
    state: updateAgentInWorkspace(state, agentId, { model }),
    change: { changed: true },
  };
}
