import { describe, expect, it } from "vite-plus/test";

import {
  settleGroupRequest,
  startGroupRequest,
  taskAssignments,
  unknownTaskNames,
  workspaceMessageText,
} from "./groupChat";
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

  it("reads names with spaces and a block whose language tag was dropped", () => {
    const untagged = [
      "Đã giao cho Kilo Code 2 tính và báo cáo lại.",
      "```",
      "@Kilo Code 2: Giải phương trình x² = 4 và báo cáo kết quả",
      "```",
      "```mermaid",
      "flowchart TD",
      "  a[@3: not a task] --> b",
      "```",
    ].join("\n");
    const members = [member("two", "Kilo Code 2"), member("three", "3")];
    expect(taskAssignments(untagged, members)).toEqual([
      { agentId: "two", title: "Giải phương trình x² = 4 và báo cáo kết quả" },
    ]);
    expect(unknownTaskNames(untagged, members)).toEqual([]);
    expect(unknownTaskNames(reply, [member("two", "2"), member("three", "3")])).toEqual(["9"]);
  });

  it("says in the chat when a hand-off line names nobody in the team", () => {
    const settled = settleGroupRequest(state(), {
      requestId: "req",
      succeeded: true,
      text: reply,
      at: AT,
      newId: (() => {
        let id = 0;
        return () => `n-${(id += 1)}`;
      })(),
    });
    const notes = (settled.messages.team ?? []).filter((message) => message.role === "system");
    expect(notes).toHaveLength(1);
    expect(workspaceMessageText(notes[0]!.text)).toBe(
      "Not handed out: no team member is named @9.",
    );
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
