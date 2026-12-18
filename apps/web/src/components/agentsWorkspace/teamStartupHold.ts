import type { AgentsWorkspaceState } from "./types";

/**
 * Every team that exists when the app starts is held: no queued task, wake, retry, hand-off or
 * waiting message starts until the user continues a stopped member, resumes a paused one,
 * retries, or writes in the chat. No bar asks for it: only members stopped mid-run show Continue.
 * Releases live outside the team runtime, so one that idles out and remounts keeps them.
 */
export interface TeamStartupHold {
  isReleased(scope: string, groupId: string): boolean;
  /** Lets the team work; true when it was held until now. */
  release(scope: string, groupId: string): boolean;
  /** Holds the team again (Stop all), until the user lets it go the same way. */
  hold(scope: string, groupId: string): void;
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
    hold(scope, groupId) {
      if (!released.delete(key(scope, groupId))) return;
      version += 1;
      for (const listener of listeners) listener();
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
