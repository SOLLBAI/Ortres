import type { AgentsWorkspaceState, WorkspaceAgent, WorkspaceGroup } from "./types";

/** How long a deleted team can be restored before permanent cleanup (Part 2) may remove it. */
export const TEAM_DELETION_UNDO_MS = 60 * 60 * 1000;

export function isGroupDeleted(
  group: Pick<WorkspaceGroup, "deletedAt"> | null | undefined,
): boolean {
  return typeof group?.deletedAt === "string";
}

export function isGroupDeletionExpired(
  group: Pick<WorkspaceGroup, "deletedAt"> | null | undefined,
  now: number = Date.now(),
): boolean {
  const deletedAt = group?.deletedAt;
  if (typeof deletedAt !== "string") return false;
  return now - Date.parse(deletedAt) >= TEAM_DELETION_UNDO_MS;
}

export function deletionRemainingMs(
  group: Pick<WorkspaceGroup, "deletedAt">,
  now: number = Date.now(),
): number {
  if (!isGroupDeleted(group)) return 0;
  return Math.max(0, Date.parse(group.deletedAt!) + TEAM_DELETION_UNDO_MS - now);
}

export function formatDeletionCountdown(remainingMs: number): string {
  const totalSeconds = Math.max(0, Math.ceil(remainingMs / 1000));
  const minutes = Math.floor(totalSeconds / 60);
  const seconds = totalSeconds % 60;
  return `${minutes}:${seconds.toString().padStart(2, "0")}`;
}

export function isAgentInDeletedGroup(
  state: Pick<AgentsWorkspaceState, "groups">,
  agent: Pick<WorkspaceAgent, "groupId">,
): boolean {
  if (agent.groupId === null) return false;
  const group = state.groups.find((candidate) => candidate.id === agent.groupId);
  return group !== undefined && isGroupDeleted(group);
}

/**
 * The workspace as normal surfaces should show it: deleted teams and their still-attached agents
 * are hidden, while the stored state keeps every row for Undo.
 */
export function visibleWorkspaceState(state: AgentsWorkspaceState): AgentsWorkspaceState {
  const deletedGroupIds = new Set(
    state.groups.filter((group) => isGroupDeleted(group)).map((group) => group.id),
  );
  if (deletedGroupIds.size === 0) return state;
  const agents = state.agents.filter(
    (agent) => agent.groupId === null || !deletedGroupIds.has(agent.groupId),
  );
  const agentIds = new Set(agents.map((agent) => agent.id));
  return {
    ...state,
    agents,
    groups: state.groups.filter((group) => !deletedGroupIds.has(group.id)),
    edges: state.edges.filter((edge) => agentIds.has(edge.source) && agentIds.has(edge.target)),
    tasks: state.tasks.filter((task) => agentIds.has(task.agentId)),
    events: state.events.filter((event) => event.agentId === null || agentIds.has(event.agentId)),
  };
}
