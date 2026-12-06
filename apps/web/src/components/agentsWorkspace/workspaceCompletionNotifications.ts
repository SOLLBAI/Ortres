import type { EnvironmentId, ThreadId } from "@t3tools/contracts";

import type { WorkspaceAgent, WorkspaceGroup, WorkspaceGroupRequest } from "./types";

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

/**
 * The completion a settled group request publishes: a manager closes its team's request, a member
 * is an agent completion, and a standalone agent has no team. A team alert opens the team; an
 * agent alert opens its session when the runtime gave it one.
 */
export function workspaceCompletionForSettledRequest(input: {
  readonly environmentId: EnvironmentId;
  readonly request: Pick<WorkspaceGroupRequest, "id" | "agentId" | "groupId" | "threadId">;
  readonly agent: Pick<WorkspaceAgent, "name"> | undefined;
  readonly group: Pick<WorkspaceGroup, "id" | "name" | "leaderId" | "deputyId"> | undefined;
}): WorkspaceCompletionEvent | null {
  const { agent, group, request } = input;
  if (agent === undefined) return null;
  const manager =
    group !== undefined &&
    (request.agentId === group.leaderId || request.agentId === group.deputyId);
  return {
    id: request.id,
    kind: group === undefined || !manager ? "agent" : "team",
    environmentId: input.environmentId,
    agentId: request.agentId,
    teamId: group?.id ?? null,
    name: group !== undefined && manager ? group.name : agent.name,
    threadId: manager ? null : ((request.threadId ?? null) as ThreadId | null),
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
