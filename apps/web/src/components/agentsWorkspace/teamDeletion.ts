import type { AgentsWorkspaceState, WorkspaceGroup, WorkspaceMessage } from "./types";

/** A deleted team stays undoable for an hour, then it is purged with its agents. */
export const DELETED_TEAM_TTL_MS = 60 * 60 * 1000;

function timestamp(nowMs: number): string {
  return new Date(nowMs).toISOString();
}

/**
 * Soft-deletes a team: the group keeps its members attached (hidden by the list) until the undo
 * window ends, and its work stops so nothing advances behind the scenes. Deleting twice keeps
 * the original deadline.
 */
export function softDeleteGroup(
  state: AgentsWorkspaceState,
  groupId: string,
  nowMs = Date.now(),
): AgentsWorkspaceState {
  const group = state.groups.find((candidate) => candidate.id === groupId);
  if (group === undefined || group.deletedAt !== undefined) return state;
  return {
    ...state,
    groups: state.groups.map((candidate) =>
      candidate.id === groupId ? { ...candidate, deletedAt: timestamp(nowMs) } : candidate,
    ),
    agents: state.agents.map((agent) =>
      agent.groupId === groupId
        ? {
            ...agent,
            status: "idle",
            progress: 0,
            currentTask: "No active task",
          }
        : agent,
    ),
    updatedAt: timestamp(nowMs),
  };
}

/** Undoes a soft delete, restoring the exact team and its members. */
export function restoreGroup(
  state: AgentsWorkspaceState,
  groupId: string,
  nowMs = Date.now(),
): AgentsWorkspaceState {
  const group = state.groups.find((candidate) => candidate.id === groupId);
  if (group === undefined || group.deletedAt === undefined) return state;
  return {
    ...state,
    groups: state.groups.map((candidate) =>
      candidate.id === groupId ? { ...candidate, deletedAt: undefined } : candidate,
    ),
    updatedAt: timestamp(nowMs),
  };
}

function deletionDeadline(group: WorkspaceGroup): number | null {
  if (group.deletedAt === undefined) return null;
  const deletedAt = Date.parse(group.deletedAt);
  return Number.isFinite(deletedAt) ? deletedAt + DELETED_TEAM_TTL_MS : null;
}

/**
 * Purges teams past their undo window with their agents, edges, tasks, messages and agent events.
 * Agents whose group is gone are removed too, never detached; running twice is a no-op.
 */
export function purgeDeletedGroups(
  state: AgentsWorkspaceState,
  nowMs = Date.now(),
): AgentsWorkspaceState {
  const groupIds = new Set(state.groups.map((group) => group.id));
  const expiredGroupIds = new Set<string>();
  for (const group of state.groups) {
    const deadline = deletionDeadline(group);
    if (deadline !== null && deadline <= nowMs) expiredGroupIds.add(group.id);
  }
  const purgedAgentIds = new Set(
    state.agents
      .filter(
        (agent) =>
          agent.groupId !== null &&
          (expiredGroupIds.has(agent.groupId) || !groupIds.has(agent.groupId)),
      )
      .map((agent) => agent.id),
  );
  if (expiredGroupIds.size === 0 && purgedAgentIds.size === 0) return state;

  const messages: Record<string, ReadonlyArray<WorkspaceMessage>> = {};
  for (const [key, log] of Object.entries(state.messages)) {
    if (expiredGroupIds.has(key) || purgedAgentIds.has(key)) continue;
    messages[key] = log;
  }

  return {
    ...state,
    groups: state.groups.filter((group) => !expiredGroupIds.has(group.id)),
    agents: state.agents.filter((agent) => !purgedAgentIds.has(agent.id)),
    edges: state.edges.filter(
      (edge) => !purgedAgentIds.has(edge.source) && !purgedAgentIds.has(edge.target),
    ),
    tasks: state.tasks.filter((task) => !purgedAgentIds.has(task.agentId)),
    messages,
    events: state.events.filter(
      (event) => event.agentId === null || !purgedAgentIds.has(event.agentId),
    ),
    updatedAt: timestamp(nowMs),
  };
}

/** Groups that should appear in lists, excluding those waiting out the undo window. */
export function activeGroups(groups: ReadonlyArray<WorkspaceGroup>): ReadonlyArray<WorkspaceGroup> {
  return groups.filter((group) => group.deletedAt === undefined);
}
