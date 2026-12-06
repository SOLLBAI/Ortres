import { describe, expect, it } from "vite-plus/test";

import {
  inboxTurn,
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

describe("replaced and late tasks", () => {
  /** The manager's two handed-out tasks, each running on the member it named. */
  function handedOut() {
    let id = 0;
    const newId = () => `id-${(id += 1)}`;
    const planned = settleGroupRequest(state(), {
      requestId: "req",
      succeeded: true,
      text: "```tasks\n@2: Task A\n@3: Task B\n```",
      at: AT,
      newId,
    });
    const [a, b] = planned.tasks.filter((task) => task.assignedBy === "lead");
    return { newId, planned, a: a!, b: b! };
  }

  function running(
    planned: AgentsWorkspaceState,
    agentId: string,
    taskId: string,
    requestId: string,
    threadId: string,
  ) {
    return startGroupRequest(planned, {
      groupId: "team",
      agentId,
      text: "do it",
      requestId,
      at: AT,
      threadId,
      handoff: { fromAgentId: "lead", taskId },
    });
  }

  it("counts a taken-over task as done once the taker finishes", () => {
    const { newId, planned, a, b } = handedOut();
    let state = running(planned, "two", a.id, "req-a", "t-two");
    state = running(state, "three", b.id, "req-b", "t-three");
    state = settleGroupRequest(state, {
      requestId: "req-b",
      succeeded: true,
      text: "Task B done.",
      at: AT,
      newId,
    });
    state = settleGroupRequest(state, {
      requestId: "req-a",
      succeeded: false,
      text: "Task A failed.",
      at: AT,
      newId,
    });
    expect(state.tasks.find((task) => task.id === a.id)?.status).toBe("failed");

    // The manager hands the failed work to the other member, linked to the failed task.
    state = startGroupRequest(state, {
      groupId: "team",
      agentId: "three",
      text: "Continue Task A.",
      requestId: "req-takeover",
      at: AT,
      threadId: "t-takeover",
      supersedesTaskId: a.id,
    });
    state = settleGroupRequest(state, {
      requestId: "req-takeover",
      succeeded: true,
      text: "Task A done on take-over.",
      at: AT,
      newId,
    });

    // The Tasks tab reads task status: the replaced task is done.
    expect(state.tasks.find((task) => task.id === a.id)?.status).toBe("completed");

    state = {
      ...state,
      agents: state.agents.map((agent) =>
        agent.id === "lead"
          ? { ...agent, pendingReplies: [{ fromName: "2", text: "Task B done." }] }
          : agent,
      ),
    };
    const report = inboxTurn(state, "lead", "team");
    expect(report?.stillWorking).toBe(false);
    expect(report?.text).toContain("Tasks: 2 done.");
    expect(report?.text).toContain("- done Task A (@2, by @3): Task A done on take-over.");
  });

  it("moves a failed task to done when its run answers late", () => {
    const { newId, planned, a, b } = handedOut();
    let state = running(planned, "two", a.id, "req-a", "t-two");
    state = running(state, "three", b.id, "req-b", "t-three");
    state = settleGroupRequest(state, {
      requestId: "req-a",
      succeeded: false,
      text: "Session ended early.",
      at: AT,
      newId,
    });
    expect(state.tasks.find((task) => task.id === a.id)?.status).toBe("failed");

    // The same run reports after it was marked failed: the task and request move to done.
    state = settleGroupRequest(state, {
      requestId: "req-a",
      succeeded: true,
      text: "Task A finished after all.",
      at: AT,
      newId,
    });
    expect(state.tasks.find((task) => task.id === a.id)?.status).toBe("completed");
    expect(state.groupRequests?.find((request) => request.id === "req-a")?.status).toBe("done");

    state = settleGroupRequest(state, {
      requestId: "req-b",
      succeeded: true,
      text: "Task B done.",
      at: AT,
      newId,
    });
    const report = inboxTurn(state, "lead", "team");
    expect(report?.text).toContain("Tasks: 2 done.");
    expect(report?.text).not.toContain("failed");
  });
});
