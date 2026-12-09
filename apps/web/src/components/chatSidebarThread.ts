import { scopedThreadKey } from "@t3tools/client-runtime/environment";
import type { EnvironmentId, ThreadId } from "@t3tools/contracts";

import { TEAM_SESSION_THREAD_TAG } from "./agentsWorkspace/teamSessionTag";

interface ChatSidebarThreadShape {
  readonly environmentId: EnvironmentId;
  readonly id: ThreadId;
  readonly archivedAt?: string | null;
  readonly tags?: ReadonlyArray<string> | undefined;
}

/** A thread a chat sidebar row shows: not archived, and not a team member's session. */
export function isChatSidebarThread(thread: {
  readonly archivedAt?: string | null;
  readonly tags?: ReadonlyArray<string> | undefined;
}): boolean {
  return thread.archivedAt == null && !(thread.tags?.includes(TEAM_SESSION_THREAD_TAG) ?? false);
}

/**
 * The thread Threads returns to: the chat-sidebar thread this user visited most
 * recently. Activity does not count; a busy background thread must not steal the jump.
 */
export function resolveLastVisitedChatThread<T extends ChatSidebarThreadShape>(
  threads: ReadonlyArray<T>,
  lastVisitedAtById: Readonly<Record<string, string | undefined>>,
): T | null {
  let last: T | null = null;
  let lastMs = Number.NEGATIVE_INFINITY;
  for (const thread of threads) {
    if (!isChatSidebarThread(thread)) continue;
    const visitedAt =
      lastVisitedAtById[
        scopedThreadKey({ environmentId: thread.environmentId, threadId: thread.id })
      ];
    const visitedMs = visitedAt === undefined ? Number.NaN : Date.parse(visitedAt);
    if (!Number.isFinite(visitedMs) || visitedMs <= lastMs) continue;
    last = thread;
    lastMs = visitedMs;
  }
  return last;
}
