import type { AgentsWorkspaceState, WorkspaceAgent, WorkspaceGroupRequest } from "./types";
import { managerSettings } from "./managerPackage";

function samePath(left: string, right: string): boolean {
  const normalize = (path: string) => path.replaceAll("\\", "/").replace(/\/+$/, "").toLowerCase();
  return normalize(left) === normalize(right);
}

/**
 * Whether a path is a member's own worktree the app may remove: a member (not the manager, whose
 * branch the final report merges into) of a team whose members work in their own worktrees, in a
 * worktree other than the project folder itself.
 */
export function removableMemberWorktreePath(
  state: Pick<AgentsWorkspaceState, "groups">,
  groupId: string,
  agentId: string,
  worktreePath: string | null | undefined,
  projectRoot: string,
): boolean {
  if (worktreePath === null || worktreePath === undefined || worktreePath.trim() === "") {
    return false;
  }
  const group = state.groups.find((candidate) => candidate.id === groupId);
  if (group === undefined || !managerSettings(group).memberWorktrees) return false;
  if (agentId === group.leaderId || agentId === group.deputyId) return false;
  return !samePath(worktreePath, projectRoot);
}

export function releasableMemberWorktree(
  state: Pick<AgentsWorkspaceState, "groups">,
  request: Pick<WorkspaceGroupRequest, "groupId" | "agentId">,
  worktreePath: string | null | undefined,
  projectRoot: string,
): boolean {
  return removableMemberWorktreePath(
    state,
    request.groupId,
    request.agentId,
    worktreePath,
    projectRoot,
  );
}

/** Marks (or clears) that a member's worktree was removed, so its next turn gets a fresh one. */
export function withWorktreeRemoved(
  state: AgentsWorkspaceState,
  agentId: string,
  removed: boolean,
): AgentsWorkspaceState {
  return {
    ...state,
    agents: state.agents.map((agent): WorkspaceAgent => {
      if (agent.id !== agentId) return agent;
      if (removed) return { ...agent, worktreeRemoved: true };
      const { worktreeRemoved: _removed, ...rest } = agent;
      return rest;
    }),
  };
}

/**
 * When removing a finished member's worktree fails, the wait before each next try. On Windows the
 * member's harness process can still be standing in the folder right after its turn, which keeps
 * the folder from being deleted until the process lets go.
 */
export const WORKTREE_RELEASE_RETRY_MS: ReadonlyArray<number> = [30_000, 120_000, 600_000];

/** Whether a member is running a team request now; its worktree is in use, so it is kept. */
export function memberIsBusy(
  state: Pick<AgentsWorkspaceState, "groupRequests">,
  agentId: string,
): boolean {
  return (state.groupRequests ?? []).some(
    (request) => request.agentId === agentId && request.status === "running",
  );
}
