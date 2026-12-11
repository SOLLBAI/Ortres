import type { AgentStatus, WorkspaceAgent } from "./types";

type RequestLike = {
  readonly agentId: string;
  readonly status: string;
  readonly interrupted?: unknown;
  readonly lastFailure?: string;
};

/**
 * Whether a member only waits for Continue or Dismiss: its run was stopped and nothing of it runs,
 * though its status stays "running" so Continue can pick the work up. Such a member is not busy
 * for the team's badge or for a model change.
 */
export function waitsForContinueOnly(
  requests: ReadonlyArray<RequestLike> | undefined,
  agentId: string,
): boolean {
  const running = (requests ?? []).filter(
    (request) => request.agentId === agentId && request.status === "running",
  );
  return running.length > 0 && running.every((request) => request.interrupted !== undefined);
}

/** The status to show: "paused" for a member that only waits for Continue. */
export function shownAgentStatus(
  agent: Pick<WorkspaceAgent, "id" | "status">,
  requests: ReadonlyArray<RequestLike> | undefined,
): AgentStatus {
  if (
    (agent.status === "running" || agent.status === "planning") &&
    waitsForContinueOnly(requests, agent.id)
  ) {
    return "paused";
  }
  // Older saved workspaces marked a stopped run failed without a provider error. Show such
  // a member as idle rather than Failed; a real failure always has lastFailure.
  if (agent.status === "failed") {
    const failed = (requests ?? []).filter(
      (request) => request.agentId === agent.id && request.status === "failed",
    );
    if (failed.length > 0 && failed.every((request) => request.lastFailure === undefined)) {
      return "idle";
    }
  }
  return agent.status;
}
