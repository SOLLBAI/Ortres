import type {
  AgentsWorkspaceState,
  WorkspaceAgent,
  WorkspaceGroup,
  WorkspaceMessage,
} from "./types";
import { managerSettings } from "./managerPackage";
import { nextRestoredName, normalizedName } from "./nameUniqueness";
import { addTombstones } from "./teamWorkspaceSync";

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
  deleteSessions = false,
): AgentsWorkspaceState {
  const group = state.groups.find((candidate) => candidate.id === groupId);
  if (group === undefined || group.deletedAt !== undefined) return state;
  return {
    ...state,
    groups: state.groups.map((candidate) =>
      candidate.id === groupId
        ? {
            ...candidate,
            deletedAt: timestamp(nowMs),
            ...(deleteSessions ? { deleteSessions: true } : {}),
          }
        : candidate,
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

export interface RestoreGroupResult {
  readonly state: AgentsWorkspaceState;
  /** The name the team came back under when its old name was taken, otherwise null. */
  readonly renamedTo: string | null;
}

/**
 * Undoes a soft delete. If another live team took the name while this one waited, the restored
 * team keeps its work but comes back under "{name} (restored)" so two teams never share a name.
 */
export function restoreGroupWithFreeName(
  state: AgentsWorkspaceState,
  groupId: string,
  nowMs = Date.now(),
): RestoreGroupResult {
  const group = state.groups.find((candidate) => candidate.id === groupId);
  if (group === undefined || group.deletedAt === undefined) {
    return { state, renamedTo: null };
  }
  const liveNames = new Set(
    state.groups
      .filter((candidate) => candidate.id !== groupId && candidate.deletedAt === undefined)
      .map((candidate) => normalizedName(candidate.name)),
  );
  const renamedTo = liveNames.has(normalizedName(group.name))
    ? nextRestoredName(group.name, (candidate) => liveNames.has(normalizedName(candidate)))
    : null;
  return {
    state: {
      ...state,
      groups: state.groups.map((candidate) =>
        candidate.id === groupId
          ? {
              ...candidate,
              ...(renamedTo === null ? {} : { name: renamedTo }),
              deletedAt: undefined,
              deleteSessions: undefined,
            }
          : candidate,
      ),
      updatedAt: timestamp(nowMs),
    },
    renamedTo,
  };
}

/** Undoes a soft delete, restoring the team and its members without ever duplicating a name. */
export function restoreGroup(
  state: AgentsWorkspaceState,
  groupId: string,
  nowMs = Date.now(),
): AgentsWorkspaceState {
  return restoreGroupWithFreeName(state, groupId, nowMs).state;
}

function deletionDeadline(group: WorkspaceGroup): number | null {
  if (group.deletedAt === undefined) return null;
  const deletedAt = Date.parse(group.deletedAt);
  return Number.isFinite(deletedAt) ? deletedAt + DELETED_TEAM_TTL_MS : null;
}

function expiredGroupIds(state: AgentsWorkspaceState, nowMs: number): Set<string> {
  const expired = new Set<string>();
  for (const group of state.groups) {
    const deadline = deletionDeadline(group);
    if (deadline !== null && deadline <= nowMs) expired.add(group.id);
  }
  return expired;
}

/**
 * The member sessions (threads) to delete when the next purge runs: those of expired teams the
 * user deleted with their sessions. Read before purging, since the purge drops the agents.
 */
export function purgedSessionThreadIds(
  state: AgentsWorkspaceState,
  nowMs = Date.now(),
): ReadonlyArray<string> {
  const expired = expiredGroupIds(state, nowMs);
  const withSessions = new Set(
    state.groups
      .filter((group) => expired.has(group.id) && group.deleteSessions === true)
      .map((group) => group.id),
  );
  // Its members' earlier sessions go with their current ones.
  return state.agents.flatMap((agent) =>
    agent.groupId !== null && withSessions.has(agent.groupId)
      ? [
          ...(agent.threadId === undefined ? [] : [agent.threadId]),
          ...(agent.pastSessions ?? []).map((session) => session.threadId),
        ]
      : [],
  );
}

/**
 * The members whose worktrees the next purge should remove: expired teams that give members their
 * own worktrees, minus the manager and deputy (their work belongs to the team's branch). Read
 * before the purge, which drops the agents that name the sessions.
 */
export function purgedMemberSessions(
  state: AgentsWorkspaceState,
  nowMs = Date.now(),
): ReadonlyArray<{
  readonly agentId: string;
  readonly agentName: string;
  readonly threadId: string;
  readonly groupId: string;
}> {
  const expired = expiredGroupIds(state, nowMs);
  if (expired.size === 0) return [];
  const groups = new Map(state.groups.map((group) => [group.id, group]));
  return state.agents.flatMap((agent) => {
    const groupId = agent.groupId;
    const threadId = agent.threadId;
    if (groupId === null || threadId === undefined || !expired.has(groupId)) return [];
    const group = groups.get(groupId);
    if (group === undefined || !managerSettings(group).memberWorktrees) return [];
    if (agent.id === group.leaderId || agent.id === group.deputyId) return [];
    return [{ agentId: agent.id, agentName: agent.name, threadId, groupId }];
  });
}

/**
 * Purges teams past their undo window with their agents, edges, tasks, messages, requests,
 * proposals and agent events.
 * Agents whose group is gone are removed too, never detached; running twice is a no-op.
 */
export function purgeDeletedGroups(
  state: AgentsWorkspaceState,
  nowMs = Date.now(),
): AgentsWorkspaceState {
  const groupIds = new Set(state.groups.map((group) => group.id));
  const expiredGroups = expiredGroupIds(state, nowMs);
  const purgedAgentIds = new Set(
    state.agents
      .filter(
        (agent) =>
          agent.groupId !== null &&
          (expiredGroups.has(agent.groupId) || !groupIds.has(agent.groupId)),
      )
      .map((agent) => agent.id),
  );
  if (expiredGroups.size === 0 && purgedAgentIds.size === 0) return state;

  const messages: Record<string, ReadonlyArray<WorkspaceMessage>> = {};
  for (const [key, log] of Object.entries(state.messages)) {
    if (expiredGroups.has(key) || purgedAgentIds.has(key)) continue;
    messages[key] = log;
  }

  const purged: AgentsWorkspaceState = {
    ...state,
    groups: state.groups.filter((group) => !expiredGroups.has(group.id)),
    agents: state.agents.filter((agent) => !purgedAgentIds.has(agent.id)),
    edges: state.edges.filter(
      (edge) => !purgedAgentIds.has(edge.source) && !purgedAgentIds.has(edge.target),
    ),
    tasks: state.tasks.filter((task) => !purgedAgentIds.has(task.agentId)),
    messages,
    ...(state.groupRequests === undefined
      ? {}
      : {
          groupRequests: state.groupRequests.filter(
            (request) =>
              !expiredGroups.has(request.groupId) && !purgedAgentIds.has(request.agentId),
          ),
        }),
    ...(state.proposals === undefined
      ? {}
      : {
          proposals: state.proposals.filter((proposal) => !purgedAgentIds.has(proposal.createdBy)),
        }),
    events: state.events.filter(
      (event) =>
        (event.agentId === null || !purgedAgentIds.has(event.agentId)) &&
        (event.groupId === undefined || !expiredGroups.has(event.groupId)),
    ),
    updatedAt: timestamp(nowMs),
  };
  // The server may still hold the team (saves lag a manager's turn): remember the purge so a
  // merge cannot restore it or its members.
  return addTombstones(purged, {
    ...(expiredGroups.size === 0 ? {} : { groups: [...expiredGroups] }),
    ...(purgedAgentIds.size === 0 ? {} : { agents: [...purgedAgentIds] }),
  });
}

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
    events: state.events.filter(
      (event) =>
        (event.agentId === null || agentIds.has(event.agentId)) &&
        (event.groupId === undefined || !deletedGroupIds.has(event.groupId)),
    ),
  };
}
