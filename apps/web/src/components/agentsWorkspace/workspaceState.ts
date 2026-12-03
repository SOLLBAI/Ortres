import {
  type AtomCommandResult,
  squashAtomCommandFailure,
} from "@t3tools/client-runtime/state/runtime";

import { enforceTeamManagers } from "./teamManager";
import { isGroupDeleted, isGroupDeletionExpired } from "./teamDeletion";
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

export function workspaceSaveResult<A, E>(result: AtomCommandResult<A, E>): WorkspaceSaveResult {
  if (result._tag === "Success") return { ok: true };
  const error = squashAtomCommandFailure(result);
  return {
    ok: false,
    message: error instanceof Error && error.message.trim().length > 0 ? error.message : null,
  };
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
