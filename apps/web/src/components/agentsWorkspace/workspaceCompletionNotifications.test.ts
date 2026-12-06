import { EnvironmentId } from "@t3tools/contracts";
import { describe, expect, it, vi } from "vite-plus/test";

import {
  createWorkspaceCompletionGate,
  publishWorkspaceCompletion,
  subscribeWorkspaceCompletions,
  workspaceCompletionForSettledRequest,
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

const group = {
  id: "team-1",
  name: "Platform team",
  leaderId: "manager",
  deputyId: null,
} as const;

describe("workspaceCompletionForSettledRequest", () => {
  it("closes a manager request as one team completion that opens the team", () => {
    expect(
      workspaceCompletionForSettledRequest({
        environmentId,
        request: { id: "request-1", agentId: "manager", groupId: "team-1", threadId: "thread-1" },
        agent: { name: "Lead" },
        group,
      }),
    ).toEqual({
      id: "request-1",
      kind: "team",
      environmentId,
      agentId: "manager",
      teamId: "team-1",
      name: "Platform team",
      threadId: null,
    });
  });

  it("publishes a member as an agent completion in its team", () => {
    expect(
      workspaceCompletionForSettledRequest({
        environmentId,
        request: { id: "request-2", agentId: "worker", groupId: "team-1", threadId: "thread-2" },
        agent: { name: "Backend" },
        group,
      }),
    ).toMatchObject({
      kind: "agent",
      teamId: "team-1",
      name: "Backend",
      threadId: "thread-2",
    });
  });

  it("publishes a standalone agent's own run without a team", () => {
    expect(
      workspaceCompletionForSettledRequest({
        environmentId,
        request: { id: "request-3", agentId: "solo", groupId: "solo", threadId: "thread-3" },
        agent: { name: "Solo" },
        group: undefined,
      }),
    ).toMatchObject({
      kind: "agent",
      teamId: null,
      name: "Solo",
      threadId: "thread-3",
    });
  });

  it("turns several members of one team request into one grouped alert", () => {
    const gate = createWorkspaceCompletionGate();
    const events = ["Backend", "Tester", "Designer"].flatMap((name, index) => {
      const event = workspaceCompletionForSettledRequest({
        environmentId,
        request: {
          id: `request-${index}`,
          agentId: `worker-${index}`,
          groupId: "team-1",
          threadId: `thread-${index}`,
        },
        agent: { name },
        group,
      });
      return event === null ? [] : [event];
    });
    expect(events.filter((event, index) => gate.accept(event, 1_000 + index))).toHaveLength(1);
  });
});
