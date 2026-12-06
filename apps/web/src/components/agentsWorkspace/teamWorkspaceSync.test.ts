import { describe, expect, it } from "vite-plus/test";

import { createAgent } from "./workspaceData";
import type { AgentsWorkspaceState, WorkspaceEdge, WorkspaceGroup } from "./types";
import {
  applyTaskPlanProposal,
  applyWorkflowProposal,
  managerTurnRunning,
  mergeTeamWorkspaceFromServer,
  newerWorkspace,
} from "./teamWorkspaceSync";

const group: WorkspaceGroup = {
  id: "team-1",
  name: "Delivery",
  color: "#000",
  leaderId: "m",
  deputyId: "m",
  collapsed: false,
};

const state = (overrides: Partial<AgentsWorkspaceState> = {}): AgentsWorkspaceState => {
  const manager = createAgent({ name: "Manager", groupId: "team-1" });
  const worker = createAgent({ name: "Worker", groupId: "team-1" });
  return {
    version: 1,
    projectId: "project-1",
    agents: [manager, worker],
    edges: [],
    groups: [group],
    tasks: [],
    messages: {},
    events: [],
    viewport: { x: 0, y: 0, zoom: 1 },
    updatedAt: "2026-12-05T00:00:00.000Z",
    ...overrides,
  };
};

const edge = (source: string, target: string): WorkspaceEdge => ({
  id: `${source}-${target}`,
  source,
  target,
  kind: "delegation",
  condition: "always",
});

describe("mergeTeamWorkspaceFromServer", () => {
  it("takes the manager's graph, tasks and proposals while keeping live progress", () => {
    const local = state();
    const [manager, worker] = local.agents;
    const running = {
      id: "task-1",
      agentId: worker!.id,
      title: "Running",
      status: "running" as const,
      progress: 60,
      startedAt: local.updatedAt,
      finishedAt: null,
      result: "",
    };
    const withTask = { ...local, tasks: [running] };
    const remote = state({
      edges: [edge(manager!.id, worker!.id)],
      tasks: [
        { ...running, status: "queued", progress: 0 },
        {
          id: "task-2",
          agentId: worker!.id,
          title: "Planned",
          status: "queued",
          progress: 0,
          startedAt: local.updatedAt,
          finishedAt: null,
          result: "",
          assignedBy: manager!.id,
        },
      ],
      proposals: [
        {
          id: "p1",
          kind: "tasks",
          createdBy: manager!.id,
          createdAt: local.updatedAt,
          summary: "A plan",
          signature: "sig",
          tasks: [],
        },
      ],
    });
    const merged = mergeTeamWorkspaceFromServer(withTask, remote);
    expect(merged.edges).toEqual(remote.edges);
    expect(merged.tasks.map((task) => task.id)).toEqual(["task-1", "task-2"]);
    expect(merged.tasks[0]).toMatchObject({ status: "running", progress: 60 });
    expect(merged.proposals).toHaveLength(1);
  });
});

describe("mergeTeamWorkspaceFromServer conflict merge", () => {
  it("keeps messages from both clients, oldest first", () => {
    const local = state({
      messages: {
        "team-1": [
          { id: "m1", role: "user", text: "one", at: "2026-12-05T00:00:01.000Z" },
          { id: "m3", role: "agent", text: "three", at: "2026-12-05T00:00:03.000Z" },
        ],
      },
    });
    const remote = state({
      messages: {
        "team-1": [
          { id: "m1", role: "user", text: "one", at: "2026-12-05T00:00:01.000Z" },
          { id: "m2", role: "agent", text: "two", at: "2026-12-05T00:00:02.000Z" },
        ],
      },
    });
    const merged = mergeTeamWorkspaceFromServer(local, remote);
    expect(merged.messages["team-1"]?.map((message) => message.id)).toEqual(["m1", "m2", "m3"]);
  });

  it("keeps a request once either client has its terminal answer", () => {
    const base = {
      groupId: "team-1",
      agentId: "m",
      messageId: "msg",
      text: "do it",
      createdAt: "2026-12-05T00:00:00.000Z",
    };
    const local = state({
      groupRequests: [{ ...base, id: "r1", status: "running" }],
    });
    const remote = state({
      groupRequests: [{ ...base, id: "r1", status: "done" }],
    });
    expect(mergeTeamWorkspaceFromServer(local, remote).groupRequests?.[0]?.status).toBe("done");
  });

  it("keeps a finished task from the client that settled it", () => {
    const task = {
      id: "task-1",
      agentId: "w",
      title: "Work",
      progress: 0,
      startedAt: "2026-12-05T00:00:00.000Z",
      finishedAt: null,
      result: "",
    };
    const local = state({
      tasks: [{ ...task, status: "running", progress: 60 }],
    });
    const remote = state({
      tasks: [{ ...task, status: "completed", progress: 100, result: "done" }],
    });
    const merged = mergeTeamWorkspaceFromServer(local, remote);
    expect(merged.tasks[0]).toMatchObject({ status: "completed", progress: 100, result: "done" });
  });
});

describe("proposal application", () => {
  it("adds a task plan without duplicating an existing task", () => {
    const local = state();
    const task = {
      id: "task-1",
      agentId: local.agents[1]!.id,
      title: "Planned",
      status: "queued" as const,
      progress: 0,
      startedAt: local.updatedAt,
      finishedAt: null,
      result: "",
    };
    const once = applyTaskPlanProposal(local, [task]);
    const twice = applyTaskPlanProposal(once, [task]);
    expect(twice.tasks).toHaveLength(1);
  });

  it("applies a workflow proposal's graph and hierarchy", () => {
    const local = state();
    const [manager, worker] = local.agents;
    const next = applyWorkflowProposal(local, {
      edges: [edge(manager!.id, worker!.id)],
      agents: [
        { id: manager!.id, parentId: null, x: 10, y: 20 },
        { id: worker!.id, parentId: manager!.id, x: 40, y: 50, instructions: "Build" },
      ],
    });
    expect(next.edges).toEqual([edge(manager!.id, worker!.id)]);
    expect(next.agents.find((agent) => agent.id === worker!.id)).toMatchObject({
      parentId: manager!.id,
      x: 40,
      y: 50,
      instructions: "Build",
    });
  });
});

describe("saving while the team works", () => {
  const request = (agentId: string) => ({
    id: `req-${agentId}`,
    groupId: "team-1",
    agentId,
    messageId: "msg",
    text: "do it",
    status: "running" as const,
    createdAt: "2026-12-05T00:00:00.000Z",
  });

  it("merges with the server only while the manager's own turn runs", () => {
    expect(managerTurnRunning(state({ groupRequests: [request("w")] }))).toBe(false);
    expect(managerTurnRunning(state({ groupRequests: [request("m")] }))).toBe(true);
    expect(
      managerTurnRunning(state({ groupRequests: [{ ...request("m"), status: "done" }] })),
    ).toBe(false);
  });

  it("opens this browser's copy when it is newer than the server's", () => {
    const older = state({ updatedAt: "2026-12-05T06:44:00.000Z" });
    const newer = state({ updatedAt: "2026-12-05T07:30:00.000Z" });
    expect(newerWorkspace(newer, older)).toBe(newer);
    expect(newerWorkspace(older, newer)).toBe(newer);
    expect(newerWorkspace(state({ updatedAt: "not a date" }), older)).toBe(older);
  });
});
