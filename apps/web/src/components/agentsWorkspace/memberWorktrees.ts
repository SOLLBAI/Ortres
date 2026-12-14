import type {
  AgentsWorkspaceState,
  WorkspaceAgent,
  WorkspaceGroup,
  WorkspaceGroupRequest,
  WorkspaceTask,
} from "./types";
import { managerSettings } from "./managerPackage";

export function samePath(left: string, right: string): boolean {
  const normalize = (path: string) => path.replaceAll("\\", "/").replace(/\/+$/, "").toLowerCase();
  return normalize(left) === normalize(right);
}

/**
 * Whether a path is a member's own worktree the app may remove: a member's (not the manager's,
 * whose branch the final report merges into), in a worktree other than the project folder itself.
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
  if (group === undefined) return false;
  if (agentId === group.leaderId || agentId === group.deputyId) return false;
  return !samePath(worktreePath, projectRoot);
}

/**
 * Whether a team agent's task runs in a git worktree of its own. The manager follows the team's
 * setting. For a member the manager's choice for the task wins; otherwise the setting decides,
 * and with it off a member shares the project folder unless someone else may be changing files
 * there at the same time.
 */
export function needsOwnWorktree(
  state: Pick<AgentsWorkspaceState, "groups" | "groupRequests" | "tasks">,
  group: WorkspaceGroup,
  agentId: string,
  task: Pick<WorkspaceTask, "worktree"> | undefined,
): boolean {
  const ownSetting = managerSettings(group).memberWorktrees;
  if (agentId === group.leaderId || agentId === group.deputyId) return ownSetting;
  if (task?.worktree !== undefined) return task.worktree;
  if (ownSetting) return true;
  return (state.groupRequests ?? []).some(
    (request) =>
      request.status === "running" &&
      request.agentId !== agentId &&
      mayChangeProjectFolder(state, request),
  );
}

/**
 * A running request that may be changing files in the project folder: a member's (managers hand
 * work out instead of doing it in the same turn) whose task the manager did not place itself, in
 * a team whose members share the project folder.
 */
function mayChangeProjectFolder(
  state: Pick<AgentsWorkspaceState, "groups" | "tasks">,
  request: Pick<WorkspaceGroupRequest, "groupId" | "agentId" | "handoffTaskId">,
): boolean {
  const group = state.groups.find((candidate) => candidate.id === request.groupId);
  if (group === undefined) return false;
  if (request.agentId === group.leaderId || request.agentId === group.deputyId) return false;
  const task = state.tasks.find((candidate) => candidate.id === request.handoffTaskId);
  if (task?.worktree !== undefined) return false;
  return !managerSettings(group).memberWorktrees;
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

/**
 * The worktree a new session carries on in when a run stopped mid-task: the one it was using, so
 * its partial work is still there. This is about continuing work, not releasing a task's worktree,
 * so it covers the manager and the deputy as well. Undefined when the run was in the project
 * folder itself.
 */
export function recoveryWorktree(
  stopped: {
    readonly worktreePath?: string | null | undefined;
    readonly worktreeBranch?: string | null | undefined;
  },
  projectRoot: string,
): { readonly path: string; readonly branch: string | null } | undefined {
  const path = stopped.worktreePath;
  if (path === null || path === undefined || path.trim() === "") return undefined;
  if (samePath(path, projectRoot)) return undefined;
  return { path, branch: stopped.worktreeBranch ?? null };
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
 * Forgets a kept worktree that no longer exists (storage cleanup removes an idle one with nothing
 * new), so the member's next turn gets a fresh one from the project folder. Restoring the old one
 * would bring back the last task's branch.
 */
export function withKeptWorktreeGone(
  state: AgentsWorkspaceState,
  agentId: string,
): AgentsWorkspaceState {
  return withWorktreeRemoved(withKeptWorktree(state, agentId, null), agentId, true);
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
