import type { EnvironmentId, ThreadId } from "@t3tools/contracts";

export interface WorkspaceCompletionEvent {
  /** Stable id of the finished task or session, used to drop duplicate completions. */
  readonly id: string;
  readonly kind: "agent" | "team";
  readonly environmentId: EnvironmentId;
  readonly agentId: string | null;
  readonly teamId: string | null;
  /** The agent or team name. This is the whole notification body. */
  readonly name: string;
  /** The real working session, once #87 creates one; null opens the workspace chat. */
  readonly threadId: ThreadId | null;
}

type WorkspaceCompletionListener = (event: WorkspaceCompletionEvent) => void;

const listeners = new Set<WorkspaceCompletionListener>();

/**
 * Real completions from the Agents runtime enter the shared notification pipeline here.
 * The simulated orchestration must never publish one.
 */
export function publishWorkspaceCompletion(event: WorkspaceCompletionEvent): void {
  for (const listener of listeners) listener(event);
}

export function subscribeWorkspaceCompletions(listener: WorkspaceCompletionListener): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export const WORKSPACE_COMPLETION_COALESCE_MS = 5_000;
const SEEN_COMPLETION_TTL_MS = 60_000;
const SEEN_COMPLETION_LIMIT = 256;

/**
 * Drops repeated completion ids and keeps one alert per team in a short window, so a
 * burst of agents from the same team cannot stack notifications.
 */
export function createWorkspaceCompletionGate({
  coalesceWindowMs = WORKSPACE_COMPLETION_COALESCE_MS,
  seenTtlMs = SEEN_COMPLETION_TTL_MS,
}: {
  readonly coalesceWindowMs?: number;
  readonly seenTtlMs?: number;
} = {}) {
  const seen = new Map<string, number>();
  const lastByTeam = new Map<string, number>();
  return {
    accept(event: WorkspaceCompletionEvent, now: number): boolean {
      const dedupeKey = `${event.kind}:${event.id}`;
      if (seen.has(dedupeKey)) return false;
      seen.set(dedupeKey, now);
      if (seen.size > SEEN_COMPLETION_LIMIT) {
        for (const [key, at] of seen) {
          if (now - at > seenTtlMs) seen.delete(key);
        }
      }
      if (event.teamId === null) return true;
      const last = lastByTeam.get(event.teamId);
      if (last !== undefined && now - last < coalesceWindowMs) return false;
      lastByTeam.set(event.teamId, now);
      return true;
    },
    clear(): void {
      seen.clear();
      lastByTeam.clear();
    },
  };
}
