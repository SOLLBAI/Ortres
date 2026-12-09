import { describe, expect, it } from "vite-plus/test";

import {
  hasActiveAgents,
  hasSimulatedWork,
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

  it("leaves a handed-out task to its session while the member still shows an old failure", () => {
    const state = seedWorkspace("project", "/workspace");
    const member = { ...state.agents[1]!, status: "failed" as const };
    const handedOut = {
      id: "task-handoff",
      agentId: member.id,
      title: "Continue issue #318",
      status: "queued" as const,
      progress: 0,
      startedAt: "2026-12-08T10:21:47.256Z",
      finishedAt: null,
      result: "",
      assignedBy: state.agents[0]!.id,
      depth: 1,
    };
    const next = orchestrationTick({
      ...state,
      agents: state.agents.map((agent) => (agent.id === member.id ? member : agent)),
      tasks: [handedOut],
    });
    expect(next.tasks[0]).toMatchObject({ status: "queued", result: "" });
  });

  it("leaves queued team tasks alone when the manager's own turn ends", () => {
    const state = seedWorkspace("project", "/workspace");
    const manager = state.agents.find((agent) => agent.role === "Project Manager")!;
    // The manager's run has settled; nothing is running and no member took the queued tasks.
    const settledManager = { ...manager, status: "completed" as const, progress: 100 };
    const tasks = ["issue-286", "issue-287", "issue-288"].map((key, index) => ({
      id: `task-${index}`,
      agentId: manager.id,
      title: `Fix ${key}`,
      status: "queued" as const,
      progress: 0,
      startedAt: "2026-12-06T12:51:53.000Z",
      finishedAt: null,
      result: "",
      assignedBy: manager.id,
      queue: { groupId: manager.groupId!, key },
    }));

    const next = orchestrationTick({
      ...state,
      agents: state.agents.map((agent) => (agent.id === manager.id ? settledManager : agent)),
      tasks,
      groupRequests: [],
    });

    expect(next.tasks).toHaveLength(3);
    for (const task of next.tasks) {
      expect(task).toMatchObject({
        status: "queued",
        progress: 0,
        result: "",
        finishedAt: null,
      });
    }
  });

  it("leaves a queued task with no member yet even if its agent looks completed", () => {
    const state = seedWorkspace("project", "/workspace");
    const manager = state.agents.find((agent) => agent.role === "Project Manager")!;
    const queued = {
      id: "task-unassigned",
      agentId: manager.id,
      title: "Fix issue #295",
      status: "queued" as const,
      progress: 0,
      startedAt: "2026-12-06T12:51:53.000Z",
      finishedAt: null,
      result: "",
      queue: { groupId: manager.groupId!, key: "issue-295" },
    };

    const next = orchestrationTick({
      ...state,
      agents: state.agents.map((agent) =>
        agent.id === manager.id ? { ...agent, status: "completed" as const, progress: 100 } : agent,
      ),
      tasks: [queued],
      groupRequests: [],
    });

    expect(next.tasks[0]).toMatchObject({ status: "queued", progress: 0, result: "" });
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

  it("returns the same state while a session-driven member works", () => {
    const state = seedWorkspace("project", "/workspace");
    const member = state.agents.find((agent) => agent.groupId !== null)!;
    const started = startAgents(state, [member.id]);
    const running = {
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
    expect(hasActiveAgents(running)).toBe(true);
    // The server's session settles this member, so the tick must not fabricate a new state object
    // every 550 ms: that re-rendered the workspace and reset the save timer until the run ended.
    expect(orchestrationTick(running)).toBe(running);
  });

  it("needs the tick only while a simulated member is working", () => {
    const state = seedWorkspace("project", "/workspace");
    const manager = state.agents.find((agent) => agent.role === "Project Manager")!;
    expect(hasSimulatedWork(state)).toBe(false);
    const started = startAgents(state, [manager.id]);
    expect(hasSimulatedWork(started)).toBe(true);
    // The same member running in a real session is settled by that session, not the tick.
    const inSession = {
      ...started,
      groupRequests: [
        {
          id: "request",
          groupId: manager.groupId!,
          agentId: manager.id,
          messageId: "message",
          text: "Plan",
          status: "running" as const,
          createdAt: started.updatedAt,
          threadId: "thread",
        },
      ],
    };
    expect(hasActiveAgents(inSession)).toBe(true);
    expect(hasSimulatedWork(inSession)).toBe(false);
    expect(orchestrationTick(inSession)).toBe(inSession);
  });
});
