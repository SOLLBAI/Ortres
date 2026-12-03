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

export function workspaceSaveResult<A, E>(result: AtomCommandResult<A, E>): WorkspaceSaveResult {
  if (result._tag === "Success") return { ok: true };
  const error = squashAtomCommandFailure(result);
  return {
    ok: false,
    message: error instanceof Error && error.message.trim().length > 0 ? error.message : null,
  };
}
