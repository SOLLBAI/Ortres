import { pendingBatches } from "./replyBatching";
import { queuedTasks } from "./taskQueue";
import type { AgentsWorkspaceState, WorkspaceGroup } from "./types";

/**
 * Every team that exists when the app starts is held: no queued task, wake, retry, hand-off or
 * waiting message starts until the user's Continue all, Continue, Resume, Retry or new message.
 * Releases live outside the team runtime, so one that idles out and remounts keeps them.
 */
export interface TeamStartupHold {
  isReleased(scope: string, groupId: string): boolean;
  /** Lets the team work; true when it was held until now. */
  release(scope: string, groupId: string): boolean;
  /** Changes whenever a team is released, for useSyncExternalStore. */
  version(): number;
  subscribe(listener: () => void): () => void;
}

export function createTeamStartupHold(): TeamStartupHold {
  const released = new Set<string>();
  const listeners = new Set<() => void>();
  let version = 0;
  const key = (scope: string, groupId: string) => `${scope}\u0000${groupId}`;
  return {
    isReleased: (scope, groupId) => released.has(key(scope, groupId)),
    release(scope, groupId) {
      const id = key(scope, groupId);
      if (released.has(id)) return false;
      released.add(id);
      version += 1;
      for (const listener of listeners) listener();
      return true;
    },
    version: () => version,
    subscribe(listener) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
  };
}

/** The app session's holds. */
export const teamStartupHold: TeamStartupHold = createTeamStartupHold();

/** The scope a project's teams are held in. */
export function startupHoldScope(environmentId: string, projectId: string): string {
  return `${environmentId}\u0000${projectId}`;
}

/** Whether this id is a team (not a standalone agent's chat) that waits for the user. */
export function isTeamHeldSinceStart(
  hold: Pick<TeamStartupHold, "isReleased">,
  scope: string,
  state: Pick<AgentsWorkspaceState, "groups">,
  groupId: string,
): boolean {
  const group = state.groups.find((candidate) => candidate.id === groupId);
  if (group === undefined || group.deletedAt !== undefined) return false;
  return !hold.isReleased(scope, groupId);
}

/**
 * Whether a held team has work that Continue all would start: queued tasks, messages waiting to
 * go out, replies waiting for an agent, a run still out, or follow-ups held back this session.
 * The chat shows Continue all for it; a held team with nothing waiting shows nothing.
 */
export function heldTeamHasWork(
  state: Pick<AgentsWorkspaceState, "agents" | "tasks" | "groupRequests" | "groups" | "messages">,
  group: Pick<WorkspaceGroup, "id">,
  heldFollowUps = 0,
): boolean {
  if (heldFollowUps > 0) return true;
  if (queuedTasks(state.tasks, group.id).length > 0) return true;
  if (pendingBatches(state as AgentsWorkspaceState).some((batch) => batch.groupId === group.id)) {
    return true;
  }
  if (
    state.agents.some(
      (agent) => agent.groupId === group.id && (agent.pendingReplies ?? []).length > 0,
    )
  ) {
    return true;
  }
  return (state.groupRequests ?? []).some(
    (request) =>
      request.groupId === group.id &&
      request.status === "running" &&
      request.interrupted === undefined,
  );
}
