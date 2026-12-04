import { describe, expect, it } from "vite-plus/test";

import { settleGroupRequest, startGroupRequest, taskAssignments } from "./groupChat";
import type { AgentsWorkspaceState, WorkspaceAgent } from "./types";

const AT = "2026-01-01T10:00:00.000Z";
const member = (id: string, name: string) =>
  ({
    id,
    name,
    groupId: "team",
    status: "idle",
    progress: 0,
    currentTask: "",
    parentId: null,
    instructions: "",
  }) as unknown as WorkspaceAgent;

function state(): AgentsWorkspaceState {
  return startGroupRequest(
    {
      version: 1,
      projectId: "p",
      agents: [member("lead", "1"), member("two", "2"), member("three", "3")],
      groups: [
        {
          id: "team",
          name: "Team",
          color: "#5b8cff",
          leaderId: "lead",
          deputyId: "lead",
          ownerIsUser: true,
          collapsed: false,
        },
      ],
      edges: [],
      tasks: [],
      messages: { team: [] },
      events: [],
      viewport: { x: 0, y: 0, zoom: 1 },
      updatedAt: AT,
    },
    {
      groupId: "team",
      agentId: "lead",
      text: "@1 plan it",
      requestId: "req",
      at: AT,
      threadId: "t",
      turnMessageId: "m",
    },
  );
}

const reply = [
  "Plan:",
  "```tasks",
  "- @2: Write the spec",
  "@3: Build the form",
  "@9: nobody",
  "```",
].join("\n");

describe("deputy task assignments", () => {
  it("reads one task per @member line and skips unknown names", () => {
    expect(taskAssignments(reply, [member("two", "2"), member("three", "3")])).toEqual([
      { agentId: "two", title: "Write the spec" },
      { agentId: "three", title: "Build the form" },
    ]);
  });

  it("turns the deputy's tasks block into waiting tasks for each member", () => {
    let id = 0;
    const settled = settleGroupRequest(state(), {
      requestId: "req",
      succeeded: true,
      text: reply,
      at: AT,
      newId: () => `id-${(id += 1)}`,
    });
    const handed = settled.tasks.filter((task) => task.assignedBy === "lead");
    expect(handed.map((task) => [task.agentId, task.title, task.status])).toEqual([
      ["two", "Write the spec", "queued"],
      ["three", "Build the form", "queued"],
    ]);
  });

  it("keeps a waiting task queued when its member finishes something else", () => {
    let id = 0;
    const handed = settleGroupRequest(state(), {
      requestId: "req",
      succeeded: true,
      text: reply,
      at: AT,
      newId: () => `id-${(id += 1)}`,
    });
    const next = startGroupRequest(handed, {
      groupId: "team",
      agentId: "two",
      text: "@2 quick question",
      requestId: "req-2",
      at: AT,
      threadId: "t2",
      turnMessageId: "m2",
    });
    const done = settleGroupRequest(next, {
      requestId: "req-2",
      succeeded: true,
      text: "ok",
      at: AT,
      newId: () => `id-${(id += 1)}`,
    });
    expect(done.tasks.find((task) => task.title === "Write the spec")?.status).toBe("queued");
  });
});
