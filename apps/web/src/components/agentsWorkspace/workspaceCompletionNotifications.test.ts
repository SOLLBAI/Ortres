import { EnvironmentId } from "@t3tools/contracts";
import { describe, expect, it, vi } from "vite-plus/test";

import {
  createWorkspaceCompletionGate,
  publishWorkspaceCompletion,
  subscribeWorkspaceCompletions,
  WORKSPACE_COMPLETION_COALESCE_MS,
  type WorkspaceCompletionEvent,
} from "./workspaceCompletionNotifications";

const environmentId = EnvironmentId.make("environment");

function agentCompletion(
  overrides: Partial<WorkspaceCompletionEvent> = {},
): WorkspaceCompletionEvent {
  return {
    id: "agent-task-1",
    kind: "agent",
    environmentId,
    agentId: "agent-1",
    teamId: "team-1",
    name: "Backend",
    threadId: null,
    ...overrides,
  };
}

describe("workspace completion gate", () => {
  it("drops a repeated completion id", () => {
    const gate = createWorkspaceCompletionGate();
    const event = agentCompletion();
    expect(gate.accept(event, 1_000)).toBe(true);
    expect(gate.accept(event, 1_001)).toBe(false);
  });

  it("coalesces agents from one team inside the window and allows them after it", () => {
    const gate = createWorkspaceCompletionGate();
    expect(gate.accept(agentCompletion({ id: "task-1" }), 1_000)).toBe(true);
    expect(gate.accept(agentCompletion({ id: "task-2" }), 1_001)).toBe(false);
    expect(
      gate.accept(agentCompletion({ id: "task-3" }), 1_000 + WORKSPACE_COMPLETION_COALESCE_MS),
    ).toBe(true);
  });

  it("coalesces each team separately and leaves standalone agents alone", () => {
    const gate = createWorkspaceCompletionGate();
    expect(gate.accept(agentCompletion({ id: "one", teamId: "team-1" }), 1_000)).toBe(true);
    expect(gate.accept(agentCompletion({ id: "two", teamId: "team-2" }), 1_001)).toBe(true);
    expect(gate.accept(agentCompletion({ id: "three", teamId: null }), 1_002)).toBe(true);
    expect(gate.accept(agentCompletion({ id: "four", teamId: null }), 1_003)).toBe(true);
  });

  it("forgets seen completions after the ttl once the map is large", () => {
    const gate = createWorkspaceCompletionGate({ seenTtlMs: 10 });
    for (let index = 0; index < 257; index += 1) {
      expect(gate.accept(agentCompletion({ id: `task-${index}`, teamId: null }), index)).toBe(true);
    }
    expect(gate.accept(agentCompletion({ id: "task-0", teamId: null }), 1_000)).toBe(true);
  });
});

describe("workspace completion inbox", () => {
  it("delivers published completions until the listener unsubscribes", () => {
    const listener = vi.fn();
    const unsubscribe = subscribeWorkspaceCompletions(listener);
    const event = agentCompletion();
    publishWorkspaceCompletion(event);
    expect(listener).toHaveBeenCalledWith(event);
    unsubscribe();
    publishWorkspaceCompletion(agentCompletion({ id: "agent-task-2" }));
    expect(listener).toHaveBeenCalledTimes(1);
  });
});
