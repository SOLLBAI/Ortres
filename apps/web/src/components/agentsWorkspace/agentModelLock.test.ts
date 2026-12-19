import { describe, expect, it } from "vite-plus/test";

import { createAgent, seedWorkspace } from "./workspaceData";
import type { WorkspaceTask } from "./types";
import {
  agentHasActiveTask,
  canChangeAgentModel,
  updateAgentModelInWorkspace,
} from "./agentModelLock";

function task(agentId: string, status: WorkspaceTask["status"]): WorkspaceTask {
  return {
    id: `task-${agentId}-${status}`,
    agentId,
    title: "Ship the session model control",
    status,
    progress: 0,
    startedAt: "2026-12-05T00:00:00.000Z",
    finishedAt: null,
    result: "",
  };
}

describe("canChangeAgentModel", () => {
  const noTasks: ReadonlyArray<WorkspaceTask> = [];

  it("allows an idle agent and a terminal one", () => {
    const idle = createAgent({ name: "Idle", status: "idle" });
    expect(canChangeAgentModel(idle, noTasks)).toBe(true);
    expect(canChangeAgentModel(createAgent({ name: "Done", status: "completed" }), noTasks)).toBe(
      true,
    );
    expect(canChangeAgentModel(createAgent({ name: "Failed", status: "failed" }), noTasks)).toBe(
      true,
    );
  });

  it("blocks an agent that is mid-work, including paused", () => {
    for (const status of ["planning", "running", "waiting", "blocked", "paused"] as const) {
      expect(canChangeAgentModel(createAgent({ name: status, status }), noTasks)).toBe(false);
    }
  });

  it("blocks an agent with a queued or running task, even when terminal", () => {
    const agent = createAgent({ name: "Queued", status: "completed" });
    expect(canChangeAgentModel(agent, [task(agent.id, "completed")])).toBe(true);
    expect(canChangeAgentModel(agent, [task(agent.id, "failed")])).toBe(true);
    expect(canChangeAgentModel(agent, [task(agent.id, "queued")])).toBe(false);
    expect(canChangeAgentModel(agent, [task(agent.id, "running")])).toBe(false);
  });

  it("lets a failed agent change model even if a task row was left queued or running", () => {
    const agent = createAgent({ name: "Failed", status: "failed" });
    expect(canChangeAgentModel(agent, [task(agent.id, "queued")])).toBe(true);
    expect(canChangeAgentModel(agent, [task(agent.id, "running")])).toBe(true);
  });

  it("does not lock a manager for the tasks it queued for the team", () => {
    // Queued tasks are held by the manager until a member takes one: a long queue must not
    // keep the manager's model locked while its own run is over.
    const manager = createAgent({ name: "Manager", status: "completed" });
    const waiting = { ...task(manager.id, "queued"), queue: { groupId: "team", key: "fix-1" } };
    expect(canChangeAgentModel(manager, [waiting])).toBe(true);
    expect(canChangeAgentModel(manager, [waiting, task(manager.id, "running")])).toBe(false);
  });

  it("ignores other agents' tasks", () => {
    const agent = createAgent({ name: "Idle" });
    const other = createAgent({ name: "Busy" });
    expect(agentHasActiveTask([task(other.id, "running")], agent.id)).toBe(false);
    expect(agentHasActiveTask([task(agent.id, "queued")], agent.id)).toBe(true);
  });
});

describe("updateAgentModelInWorkspace", () => {
  it("changes only the target agent's model and leaves everything else alone", () => {
    const state = seedWorkspace("project", "/workspace");
    const target = createAgent({ name: "Target", status: "idle", model: "old-model" });
    const neighbor = createAgent({ name: "Neighbor", status: "idle", model: "neighbor-model" });
    const before = {
      ...state,
      agents: [...state.agents, target, neighbor],
      tasks: [task(neighbor.id, "completed")],
    };
    const { state: next, change } = updateAgentModelInWorkspace(before, target.id, "new-model");
    expect(change).toEqual({ changed: true });
    expect(next.agents.find((agent) => agent.id === target.id)?.model).toBe("new-model");
    expect(next.agents.find((agent) => agent.id === neighbor.id)?.model).toBe("neighbor-model");
    expect(next.agents).toHaveLength(before.agents.length);
    expect(next.groups.map((group) => group.id)).toEqual(before.groups.map((group) => group.id));
    expect(next.tasks.map((item) => item.id)).toEqual(before.tasks.map((item) => item.id));
    expect(next.edges.map((edge) => edge.id)).toEqual(before.edges.map((edge) => edge.id));
  });

  it("refuses a working agent and keeps its previous model", () => {
    const state = seedWorkspace("project", "/workspace");
    const working = createAgent({ name: "Working", status: "running", model: "old-model" });
    const before = { ...state, agents: [...state.agents, working] };
    const { state: next, change } = updateAgentModelInWorkspace(before, working.id, "new-model");
    expect(change).toEqual({ changed: false, reason: "busy" });
    expect(next).toBe(before);
    expect(next.agents.find((agent) => agent.id === working.id)?.model).toBe("old-model");
  });

  it("refuses an agent whose task is queued, and allows it once the agent is idle", () => {
    const state = seedWorkspace("project", "/workspace");
    const agent = createAgent({ name: "Queued", status: "waiting", model: "old-model" });
    const busy = { ...state, agents: [...state.agents, agent], tasks: [task(agent.id, "queued")] };
    expect(updateAgentModelInWorkspace(busy, agent.id, "new-model").change).toEqual({
      changed: false,
      reason: "busy",
    });

    const relaxed = { ...busy, tasks: [] as ReadonlyArray<WorkspaceTask> };
    const change = updateAgentModelInWorkspace(relaxed, agent.id, "new-model").change;
    expect(change).toEqual({ changed: false, reason: "busy" });
  });

  it("reports a missing agent without touching the state", () => {
    const state = seedWorkspace("project", "/workspace");
    expect(updateAgentModelInWorkspace(state, "missing", "new-model")).toEqual({
      state,
      change: { changed: false, reason: "missing" },
    });
  });

  it("keeps the state when the model is already current", () => {
    const state = seedWorkspace("project", "/workspace");
    const agent = createAgent({ name: "Idle", status: "idle", model: "same-model" });
    const before = { ...state, agents: [...state.agents, agent] };
    const result = updateAgentModelInWorkspace(before, agent.id, "same-model");
    expect(result.state).toBe(before);
    expect(result.change).toEqual({ changed: true });
  });
});
