import { describe, expect, it } from "vite-plus/test";

import {
  orchestrationTick,
  pauseAgents,
  resumeAgents,
  startAgents,
  workspaceStats,
} from "./orchestration";
import { seedWorkspace } from "./workspaceData";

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

  it("pauses and resumes running work", () => {
    const state = seedWorkspace("project", "/workspace");
    const started = startAgents(state, [state.agents[0]!.id]);
    const paused = pauseAgents(started);
    expect(paused.agents[0]!.status).toBe("paused");
    const resumed = resumeAgents(paused);
    expect(resumed.agents[0]!.status).toBe("running");
  });
});
