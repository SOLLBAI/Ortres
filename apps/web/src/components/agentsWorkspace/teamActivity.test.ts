import { describe, expect, it } from "vite-plus/test";

import { groupActivityEvents, hasActiveTeamWork } from "./teamActivity";
import type {
  AgentsWorkspaceState,
  WorkspaceEvent,
  WorkspaceGroupRequest,
  WorkspaceTask,
} from "./types";

const at = "2026-01-01T10:00:00.000Z";
const event = (id: string, patch: Partial<WorkspaceEvent>): WorkspaceEvent => ({
  id,
  at,
  agentId: null,
  text: id,
  tone: "info",
  ...patch,
});

describe("groupActivityEvents", () => {
  const events = [
    event("seed", { text: "Workspace created with a starter delivery team." }),
    event("team-a", { groupId: "a", text: "Team A created." }),
    event("member-a", { agentId: "a-1", text: "Member A worked." }),
    event("team-b", { groupId: "b", text: "Team B created." }),
    event("member-b", { agentId: "b-1", text: "Member B worked." }),
  ];

  it("shows a team's own events and its members', never the workspace seed", () => {
    expect(groupActivityEvents(events, "a", new Set(["a-1"])).map((entry) => entry.id)).toEqual([
      "team-a",
      "member-a",
    ]);
  });

  it("does not show another team's launch or members", () => {
    expect(groupActivityEvents(events, "b", new Set(["b-1"])).map((entry) => entry.id)).toEqual([
      "team-b",
      "member-b",
    ]);
  });
});

describe("active team work", () => {
  const request: WorkspaceGroupRequest = {
    id: "r",
    groupId: "team",
    agentId: "member",
    messageId: "m",
    text: "Fix it",
    status: "running",
    createdAt: at,
    threadId: "thread",
  };
  const state = (requests: ReadonlyArray<WorkspaceGroupRequest>): AgentsWorkspaceState => ({
    version: 1,
    projectId: "p",
    agents: [],
    edges: [],
    groups: [],
    tasks: [],
    messages: {},
    events: [],
    viewport: { x: 0, y: 0, zoom: 1 },
    updatedAt: at,
    groupRequests: requests,
  });

  it("counts a running member run, but not one held for Continue", () => {
    expect(hasActiveTeamWork(state([request]))).toBe(true);
    const held = { ...request, interrupted: { status: "Stopped", workSoFar: "" } };
    expect(hasActiveTeamWork(state([held]))).toBe(false);
    expect(hasActiveTeamWork(state([{ ...request, status: "done" }]))).toBe(false);
  });

  it("counts a queued task and a manager wake that is due", () => {
    const queued: WorkspaceTask = {
      id: "task",
      agentId: "member",
      title: "Waiting for a member",
      status: "queued",
      progress: 0,
      startedAt: at,
      finishedAt: null,
      result: "",
    };
    expect(hasActiveTeamWork({ ...state([]), tasks: [queued] })).toBe(true);
    expect(hasActiveTeamWork(state([]), true)).toBe(true);
  });
});
