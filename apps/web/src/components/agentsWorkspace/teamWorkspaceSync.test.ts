import { describe, expect, it } from "vite-plus/test";

import { createAgent } from "./workspaceData";
import type { AgentsWorkspaceState, WorkspaceEdge, WorkspaceGroup } from "./types";
import {
  applyTaskPlanProposal,
  applyWorkflowProposal,
  managerTurnRunning,
  mergeTeamWorkspaceFromServer,
  resolveWorkspaceOnLoad,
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
});

describe("resolveWorkspaceOnLoad", () => {
  it("opens the server's workspace when this browser has no local copy", () => {
    const local = state({ agents: [] });
    const server = state({ agents: [createAgent({ name: "Real Manager" })] });
    const resolved = resolveWorkspaceOnLoad(
      { state: local, pendingLocalEdits: false },
      { status: "ok", state: server },
    );
    expect(resolved.state).toBe(server);
    expect(resolved.savingEnabled).toBe(true);
  });

  it("does not enable saving when the server read fails", () => {
    const local = state();
    const resolved = resolveWorkspaceOnLoad(
      { state: local, pendingLocalEdits: false },
      { status: "failed" },
    );
    expect(resolved.state).toBe(local);
    expect(resolved.savingEnabled).toBe(false);
  });

  it("keeps a local copy with unconfirmed edits instead of the server copy", () => {
    const local = state({ agents: [] });
    const server = state();
    const resolved = resolveWorkspaceOnLoad(
      { state: local, pendingLocalEdits: true },
      { status: "ok", state: server },
    );
    expect(resolved.state).toBe(local);
  });

  it("opens the local starter team only while the server has no copy", () => {
    const local = state({ agents: [] });
    const resolved = resolveWorkspaceOnLoad(
      { state: local, pendingLocalEdits: false },
      { status: "empty" },
    );
    expect(resolved.state).toBe(local);
    expect(resolved.savingEnabled).toBe(true);
  });
});
