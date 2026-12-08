import { removableMemberWorktreePath } from "./memberWorktrees";
import type { AgentsWorkspaceState } from "./types";

export interface PurgedMemberSession {
  readonly agentId: string;
  readonly agentName: string;
  readonly threadId: string;
  readonly groupId: string;
}

export interface PurgedMemberWorktreeTarget {
  readonly agentId: string;
  readonly agentName: string;
  readonly threadId: string;
  readonly groupId: string;
  readonly path: string;
}

export interface PurgedWorktreeThread {
  readonly id: string;
  readonly worktreePath: string | null;
}

/**
 * The worktrees a permanent team delete should remove: one per member session, skipping the
 * manager, shared-worktree teams, missing paths and the project folder itself. The branch stays.
 */
export function resolvePurgedMemberWorktreeTargets(
  state: Pick<AgentsWorkspaceState, "groups">,
  sessions: ReadonlyArray<PurgedMemberSession>,
  threads: ReadonlyArray<PurgedWorktreeThread>,
  projectRoot: string,
): ReadonlyArray<PurgedMemberWorktreeTarget> {
  const threadsById = new Map(threads.map((thread) => [thread.id, thread]));
  return sessions.flatMap((session) => {
    const path = threadsById.get(session.threadId)?.worktreePath ?? null;
    if (
      path === null ||
      !removableMemberWorktreePath(state, session.groupId, session.agentId, path, projectRoot)
    ) {
      return [];
    }
    return [{ ...session, path }];
  });
}

/**
 * Removes each worktree with the caller's Git call. A kept worktree (uncommitted changes, or the
 * folder still in use) is reported through `onKept` instead of failing the whole purge.
 */
export async function removePurgedMemberWorktrees(input: {
  readonly targets: ReadonlyArray<PurgedMemberWorktreeTarget>;
  readonly remove: (target: PurgedMemberWorktreeTarget) => Promise<boolean>;
  readonly onRemoved: (target: PurgedMemberWorktreeTarget) => void | Promise<void>;
  readonly onKept: (target: PurgedMemberWorktreeTarget) => void;
}): Promise<void> {
  for (const target of input.targets) {
    let removed = false;
    try {
      removed = await input.remove(target);
    } catch {
      removed = false;
    }
    if (removed) await input.onRemoved(target);
    else input.onKept(target);
  }
}

/** Waits before retrying a worktree that is still in use (an editor or process holds it). */
export const WORKTREE_RELEASE_RETRY_MS: ReadonlyArray<number> = [30_000, 120_000, 600_000];
