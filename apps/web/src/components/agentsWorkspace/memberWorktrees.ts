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

/** Records (or forgets, with null) the worktree a member keeps for its next task. */
export function withKeptWorktree(
  state: AgentsWorkspaceState,
  agentId: string,
  kept: NonNullable<WorkspaceAgent["keptWorktree"]> | null,
): AgentsWorkspaceState {
  return {
    ...state,
    agents: state.agents.map((agent): WorkspaceAgent => {
      if (agent.id !== agentId) return agent;
      const { keptWorktree: _kept, worktreeRemoved: _removed, ...rest } = agent;
      return kept === null ? rest : { ...rest, keptWorktree: kept };
    }),
  };
}

/**
 * Whether a member's task is done for good after a turn: the turn handed no work on, and nothing it
 * handed out is still open. Until then its worktree must stay on the same branch, so its report-back
 * turn still holds the member's own commits and can merge a teammate's branch into them. Starting a
 * new branch from the project folder first would lose that work.
 */
export function memberTaskSettled(
  state: Pick<AgentsWorkspaceState, "tasks">,
  request: Pick<WorkspaceGroupRequest, "agentId">,
): boolean {
  return !state.tasks.some(
    (task) =>
      task.assignedBy === request.agentId &&
      (task.status === "queued" || task.status === "running"),
  );
}

/**
 * The kept worktree a member's turn starts a new branch in: on a new session, or on the same
 * session after its last task finished. Undefined when the member keeps none.
 */
export function worktreeToReuse(
  agent: Pick<WorkspaceAgent, "keptWorktree">,
  firstTurn: boolean,
): string | undefined {
  const kept = agent.keptWorktree;
  if (kept === undefined) return undefined;
  return firstTurn || kept.finished ? kept.path : undefined;
}
