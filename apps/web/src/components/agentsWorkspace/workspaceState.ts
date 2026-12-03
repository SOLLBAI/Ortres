import {
  type AtomCommandResult,
  squashAtomCommandFailure,
} from "@t3tools/client-runtime/state/runtime";

import { enforceTeamManagers } from "./teamManager";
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
