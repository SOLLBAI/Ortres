import { describe, expect, it } from "vite-plus/test";

import {
  hasActiveAgents,
  orchestrationTick,
  pauseAgents,
  resumeAgents,
  startAgents,
  workspaceStats,
} from "./orchestration";
import { seedWorkspace } from "./workspaceData";
import { deleteGroupFromWorkspace } from "./workspaceState";

describe("agent orchestration", () => {
  it("waits for dependency edges before running the target", () => {
    const state = seedWorkspace("project", "/workspace");
    const manager = state.agents.find((agent) => agent.role === "Project Manager")!;
    const qa = state.agents.find((agent) => agent.role === "QA Agent")!;
    const started = startAgents(state, [manager.id, qa.id]);
    expect(started.agents.find((agent) => agent.id === manager.id)?.status).toBe("running");
    expect(started.agents.find((agent) => agent.id === qa.id)?.status).toBe("waiting");
    expect(started.tasks).toHaveLength(2);
  });

  it("advances running agents and reports stats", () => {
    const state = seedWorkspace("project", "/workspace");
    const started = startAgents(
      state,
      state.agents.map((agent) => agent.id),
    );
    const before = workspaceStats(started);
    expect(before.running).toBeGreaterThan(0);
    const next = orchestrationTick(started);
    const manager = next.agents.find((agent) => agent.role === "Project Manager")!;
    expect(manager.progress).toBeGreaterThan(0);
  });

  it("does not simulate progress for a standalone agent", () => {
    const state = seedWorkspace("project", "/workspace");
    const solo = {
      ...state.agents[0]!,
      id: "solo",
      groupId: null,
      status: "running" as const,
      progress: 10,
    };
    const next = orchestrationTick({ ...state, agents: [solo], groups: [] });
    const after = next.agents[0]!;
    expect(after.progress).toBe(10);
    expect(after.status).toBe("running");
  });

  it("pauses and resumes running work", () => {
    const state = seedWorkspace("project", "/workspace");
    const started = startAgents(state, [state.agents[0]!.id]);
    const paused = pauseAgents(started);
    expect(paused.agents[0]!.status).toBe("paused");
    const resumed = resumeAgents(paused);
    expect(resumed.agents[0]!.status).toBe("running");
  });

  it("does not start, tick or count agents in a deleted team", () => {
    const state = seedWorkspace("project", "/workspace");
    const group = state.groups[0]!;
    const member = state.agents.find((agent) => agent.groupId === group.id)!;
    const deleted = deleteGroupFromWorkspace(state, group.id, "2026-01-01T00:00:00.000Z");
    const started = startAgents(deleted, [member.id]);
    expect(started.agents.find((agent) => agent.id === member.id)?.status).toBe(member.status);
    expect(started.tasks.some((task) => task.agentId === member.id)).toBe(false);
    expect(hasActiveAgents(started)).toBe(false);
    expect(workspaceStats(deleted).total).toBeLessThan(workspaceStats(state).total);

    const running = startAgents(state, [member.id]);
    const deletedRunning = deleteGroupFromWorkspace(running, group.id, "2026-01-01T00:00:00.000Z");
    const ticked = orchestrationTick(deletedRunning);
    const after = ticked.agents.find((agent) => agent.id === member.id)!;
    expect(after.progress).toBe(running.agents.find((agent) => agent.id === member.id)!.progress);
    expect(after.status).toBe("running");
  });
});
