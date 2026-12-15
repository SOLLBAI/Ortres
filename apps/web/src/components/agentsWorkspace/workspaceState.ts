import {
  type AtomCommandResult,
  squashAtomCommandFailure,
} from "@ortres/client-runtime/state/runtime";

import { enforceTeamManagers } from "./teamManager";
import { isGroupDeleted, isGroupDeletionExpired } from "./teamDeletion";
import { nextRestoredName, normalizedName } from "./nameUniqueness";
import type { AgentsWorkspaceState, WorkspaceAgent } from "./types";
import { newId, nowIso } from "./workspaceData";

export type WorkspaceSaveResult =
  | { readonly ok: true }
  | { readonly ok: false; readonly message: string | null };

/** Adds an agent once, wires a live parent edge, and leaves unrelated team state alone. */
export function addAgentToWorkspace(
  state: AgentsWorkspaceState,
  agent: WorkspaceAgent,
): AgentsWorkspaceState {
  if (state.agents.some((existing) => existing.id === agent.id)) return state;
  const parentId =
    agent.parentId !== null && state.agents.some((existing) => existing.id === agent.parentId)
      ? agent.parentId
      : null;
  return enforceTeamManagers({
    ...state,
    agents: [...state.agents, { ...agent, parentId }],
    ...(parentId === null
      ? {}
      : {
          edges: [
            ...state.edges,
            {
              id: newId(),
              source: parentId,
              target: agent.id,
              kind: "delegation" as const,
              condition: "always" as const,
            },
          ],
        }),
    updatedAt: nowIso(),
  });
}

/** Updates one agent, keeps a live parent wired as a delegation edge, and re-checks team managers. */
export function updateAgentInWorkspace(
  state: AgentsWorkspaceState,
  id: string,
  patch: Partial<WorkspaceAgent>,
): AgentsWorkspaceState {
  const agent = state.agents.find((candidate) => candidate.id === id);
  if (agent === undefined) return state;
  const requestedParent = patch.parentId === undefined ? agent.parentId : patch.parentId;
  const parentId =
    requestedParent !== null &&
    requestedParent !== id &&
    state.agents.some((candidate) => candidate.id === requestedParent)
      ? requestedParent
      : null;
  let edges = state.edges;
  if (parentId !== agent.parentId) {
    edges = edges.filter((edge) => !(edge.target === id && edge.kind === "delegation"));
    if (parentId !== null) {
      edges = [
        ...edges,
        {
          id: newId(),
          source: parentId,
          target: id,
          kind: "delegation" as const,
          condition: "always" as const,
        },
      ];
    }
  }
  return enforceTeamManagers({
    ...state,
    agents: state.agents.map((candidate) =>
      candidate.id === id ? { ...candidate, ...patch, parentId } : candidate,
    ),
    edges,
    updatedAt: nowIso(),
  });
}

/** Team members stay until they are removed from the team; every caller shares this rule. */
export function removeAgentsFromWorkspace(
  state: AgentsWorkspaceState,
  ids: ReadonlyArray<string>,
): AgentsWorkspaceState {
  const requested = new Set(ids);
  const removed = new Set(
    state.agents
      .filter((agent) => requested.has(agent.id) && agent.groupId === null)
      .map((agent) => agent.id),
  );
  if (removed.size === 0) return state;
  const messages = { ...state.messages };
  for (const agentId of removed) delete messages[agentId];
  return enforceTeamManagers({
    ...state,
    agents: state.agents
      .filter((agent) => !removed.has(agent.id))
      .map((agent) =>
        agent.parentId !== null && removed.has(agent.parentId)
          ? { ...agent, parentId: null }
          : agent,
      ),
    edges: state.edges.filter((edge) => !removed.has(edge.source) && !removed.has(edge.target)),
    tasks: state.tasks.filter((task) => !removed.has(task.agentId)),
    groupRequests: (state.groupRequests ?? []).filter((request) => !removed.has(request.agentId)),
    messages,
    updatedAt: nowIso(),
  });
}

/** Restores a standalone agent removed from the workspace, with its conversation and work. */
export function restoreRemovedAgent(
  state: AgentsWorkspaceState,
  before: AgentsWorkspaceState,
  agentId: string,
): AgentsWorkspaceState {
  return restoreRemovedAgentWithFreeName(state, before, agentId).state;
}

export interface RestoreRemovedAgentResult {
  readonly state: AgentsWorkspaceState;
  /** The name the agent came back under when its old name was taken, otherwise null. */
  readonly renamedTo: string | null;
}

/**
 * Restores one standalone agent and its own work. When a new agent took its name while it was in
 * the undo window, it comes back as "{name} (restored)" so two agents never share a name.
 */
export function restoreRemovedAgentWithFreeName(
  state: AgentsWorkspaceState,
  before: AgentsWorkspaceState,
  agentId: string,
): RestoreRemovedAgentResult {
  const agent = before.agents.find((candidate) => candidate.id === agentId);
  if (agent === undefined || state.agents.some((candidate) => candidate.id === agentId)) {
    return { state, renamedTo: null };
  }
  const taken = new Set(
    state.agents
      .filter((candidate) => candidate.groupId === null)
      .map((candidate) => normalizedName(candidate.name)),
  );
  const renamedTo = taken.has(normalizedName(agent.name))
    ? nextRestoredName(agent.name, (candidate) => taken.has(normalizedName(candidate)))
    : null;
  return {
    state: restoreAgentOnce(
      state,
      before,
      agentId,
      renamedTo === null ? agent : { ...agent, name: renamedTo },
    ),
    renamedTo,
  };
}

function restoreAgentOnce(
  state: AgentsWorkspaceState,
  before: AgentsWorkspaceState,
  agentId: string,
  agent: WorkspaceAgent,
): AgentsWorkspaceState {
  const knownTasks = new Set(state.tasks.map((task) => task.id));
  const knownEdges = new Set(state.edges.map((edge) => edge.id));
  return enforceTeamManagers({
    ...state,
    agents: [
      ...state.agents.map((candidate) =>
        candidate.parentId === null &&
        before.agents.find((previous) => previous.id === candidate.id)?.parentId === agentId
          ? { ...candidate, parentId: agentId }
          : candidate,
      ),
      agent,
    ],
    edges: [
      ...state.edges,
      ...before.edges.filter(
        (edge) =>
          knownEdges.has(edge.id) === false && (edge.source === agentId || edge.target === agentId),
      ),
    ],
    tasks: [
      ...state.tasks,
      ...before.tasks.filter((task) => task.agentId === agentId && !knownTasks.has(task.id)),
    ],
    groupRequests: [
      ...(state.groupRequests ?? []),
      ...(before.groupRequests ?? []).filter(
        (request) =>
          request.agentId === agentId &&
          !(state.groupRequests ?? []).some((existing) => existing.id === request.id),
      ),
    ],
    messages:
      state.messages[agentId] === undefined && before.messages[agentId] !== undefined
        ? { ...state.messages, [agentId]: before.messages[agentId] }
        : state.messages,
    updatedAt: nowIso(),
  });
}

export function workspaceSaveResult<A, E>(result: AtomCommandResult<A, E>): WorkspaceSaveResult {
  if (result._tag === "Success") return { ok: true };
  const error = squashAtomCommandFailure(result);
  return {
    ok: false,
    message: error instanceof Error && error.message.trim().length > 0 ? error.message : null,
  };
}

/** True when the server refused a save because it edits a running team's workflow. */
export function workflowLockedSave<A, E>(result: AtomCommandResult<A, E>): boolean {
  if (result._tag === "Success") return false;
  const error = squashAtomCommandFailure(result);
  return (
    typeof error === "object" &&
    error !== null &&
    "reason" in error &&
    error.reason === "workflowLocked"
  );
}

/**
 * Soft-deletes a team without touching its agents, edges, tasks, messages or events. Repeating
 * the delete is a no-op so a double confirmation cannot restart the undo window.
 */
export function deleteGroupFromWorkspace(
  state: AgentsWorkspaceState,
  id: string,
  deletedAt: string = nowIso(),
): AgentsWorkspaceState {
  const group = state.groups.find((candidate) => candidate.id === id);
  if (group === undefined || isGroupDeleted(group)) return state;
  return {
    ...state,
    groups: state.groups.map((candidate) =>
      candidate.id === id ? { ...candidate, deletedAt } : candidate,
    ),
    updatedAt: nowIso(),
  };
}

/** Restores a team inside its one-hour window; an expired or repeated undo is a no-op. */
export function undoDeleteGroupInWorkspace(
  state: AgentsWorkspaceState,
  id: string,
  now: number = Date.now(),
): AgentsWorkspaceState {
  const group = state.groups.find((candidate) => candidate.id === id);
  if (group === undefined || !isGroupDeleted(group) || isGroupDeletionExpired(group, now)) {
    return state;
  }
  return {
    ...state,
    groups: state.groups.map((candidate) => {
      if (candidate.id !== id) return candidate;
      const { deletedAt: _deletedAt, ...rest } = candidate;
      return rest;
    }),
    updatedAt: nowIso(),
  };
}
