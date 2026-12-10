import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

import { orchestrationTick, startAgents } from "./orchestration";
import type { AgentsWorkspaceState } from "./types";
import { seedWorkspace } from "./workspaceData";
import {
  createWorkspaceSaveScheduler,
  SAVE_MAX_WAIT_MS,
  SAVE_WAIT_MS,
  workOutIds,
  workSettled,
} from "./workspaceSave";

function sessionDrivenWorkspace() {
  const state = seedWorkspace("project", "/workspace");
  const member = state.agents.find((agent) => agent.groupId !== null)!;
  const started = startAgents(state, [member.id]);
  return {
    ...started,
    groupRequests: [
      {
        id: "request-1",
        groupId: member.groupId!,
        agentId: member.id,
        messageId: "message-1",
        text: "Do the work.",
        status: "running" as const,
        createdAt: "2026-01-01T00:00:00.000Z",
        threadId: "thread-1",
      },
    ],
  };
}

beforeEach(() => {
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "Date"] });
});

afterEach(() => {
  vi.useRealTimers();
});

describe("workspace save scheduler", () => {
  it("saves while a session-driven member works a long run", () => {
    let saves = 0;
    const scheduler = createWorkspaceSaveScheduler(() => {
      saves += 1;
    });
    let current: AgentsWorkspaceState = sessionDrivenWorkspace();
    // The request that starts the run is the last real state change.
    scheduler.schedule();
    let unchangedTicks = 0;

    for (let tick = 0; tick < 120; tick += 1) {
      vi.advanceTimersByTime(550);
      const next = orchestrationTick(current);
      if (next === current) unchangedTicks += 1;
      else scheduler.schedule();
      current = next;
    }

    expect(unchangedTicks).toBe(120);
    expect(saves).toBeGreaterThan(0);
  });

  it("is a debounce while changes stay quiet", () => {
    let saves = 0;
    const scheduler = createWorkspaceSaveScheduler(() => {
      saves += 1;
    });

    scheduler.schedule();
    vi.advanceTimersByTime(SAVE_WAIT_MS - 100);
    expect(saves).toBe(0);
    scheduler.schedule();
    vi.advanceTimersByTime(SAVE_WAIT_MS - 100);
    expect(saves).toBe(0);
    vi.advanceTimersByTime(100);
    expect(saves).toBe(1);
  });

  it("bounds saves while state keeps changing", () => {
    let saves = 0;
    const scheduler = createWorkspaceSaveScheduler(() => {
      saves += 1;
    });

    for (let elapsed = 0; elapsed < 30_000; elapsed += 550) {
      scheduler.schedule();
      vi.advanceTimersByTime(550);
    }

    const minimum = Math.floor(30_000 / SAVE_MAX_WAIT_MS) - 1;
    const maximum = Math.ceil(30_000 / SAVE_MAX_WAIT_MS) + 1;
    expect(saves).toBeGreaterThanOrEqual(minimum);
    expect(saves).toBeLessThanOrEqual(maximum);
  });

  it("flushes a pending save on pagehide and drops it on dispose", () => {
    let saves = 0;
    const scheduler = createWorkspaceSaveScheduler(() => {
      saves += 1;
    });

    scheduler.schedule();
    scheduler.flush();
    expect(saves).toBe(1);
    vi.advanceTimersByTime(SAVE_WAIT_MS * 2);
    expect(saves).toBe(1);

    scheduler.schedule();
    scheduler.dispose();
    vi.advanceTimersByTime(SAVE_WAIT_MS * 2);
    expect(saves).toBe(1);
  });
});

describe("saving as soon as a member's work ends (#772)", () => {
  it("sees a request or task that left running, and ignores new work", () => {
    const running = workOutIds({
      groupRequests: [{ id: "r1", status: "running" }],
      tasks: [{ id: "t1", status: "running" }],
    });
    const replied = workOutIds({
      groupRequests: [{ id: "r1", status: "done" }],
      tasks: [{ id: "t1", status: "completed" }],
    });
    expect(workSettled(running, replied)).toBe(true);
    const more = workOutIds({
      groupRequests: [
        { id: "r1", status: "running" },
        { id: "r2", status: "running" },
      ],
      tasks: [{ id: "t1", status: "running" }],
    });
    expect(workSettled(running, more)).toBe(false);
    expect(workSettled(new Set(), running)).toBe(false);
  });
});
