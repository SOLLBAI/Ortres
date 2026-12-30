import { describe, expect, it } from "vite-plus/test";

import {
  inboxTurn,
  resumableTask,
  sessionTurnText,
  settleGroupRequest,
  startGroupRequest,
  taskAssignments,
  takeoversNotHandedOn,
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

  it("ignores an untagged fence, even when it names a member with spaces", () => {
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
    expect(taskAssignments(untagged, members)).toEqual([]);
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

  /** The manager's take-over turn for a failed task, as the app starts it. */
  function takeOver(current: AgentsWorkspaceState, failedTaskId: string) {
    return startGroupRequest(current, {
      groupId: "team",
      agentId: "lead",
      text: "[@2 stopped before finishing: its provider failed]",
      requestId: "req-takeover",
      at: AT,
      threadId: "t",
      supersedesTaskId: failedTaskId,
    });
  }

  it("keeps a failed task open when the manager's take-over hands nothing on", () => {
    const { newId, planned, a, b } = handedOut();
    let state = running(planned, "two", a.id, "req-a", "t-two");
    state = running(state, "three", b.id, "req-b", "t-three");
    state = settleGroupRequest(state, {
      requestId: "req-a",
      succeeded: false,
      text: "Internal error: OpenCode service failure",
      at: AT,
      newId,
    });
    // Nobody is free, so the manager only says it will hand the work out later.
    state = takeOver(state, a.id);
    state = settleGroupRequest(state, {
      requestId: "req-takeover",
      succeeded: true,
      text: "No member is free; I will hand Task A out once someone finishes.",
      at: AT,
      newId,
    });
    expect(state.tasks.find((task) => task.id === a.id)?.status).toBe("failed");
    expect(takeoversNotHandedOn(state.tasks).map((task) => task.id)).toEqual([a.id]);
    // The manager's next turn still lists the work, so it can hand it out.
    const { text: manager } = sessionTurnText({
      agent: state.agents.find((agent) => agent.id === "lead")!,
      group: state.groups[0]!,
      members: state.agents,
      edges: state.edges,
      tasks: state.tasks,
      text: "[Team update]",
      firstTurn: true,
    });
    expect(manager).toContain("Task A -> @2 (failed, not handed on yet");
    // And the user writing to the member puts it back on that task.
    expect(resumableTask(state, "two")?.id).toBe(a.id);
  });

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

    // The manager takes the failed work over and hands it to the other member.
    state = takeOver(state, a.id);
    state = settleGroupRequest(state, {
      requestId: "req-takeover",
      succeeded: true,
      text: "```tasks\n@3: Continue Task A.\n```",
      at: AT,
      newId,
    });
    // The manager only handed it on: the failed task waits for the member's answer.
    expect(state.tasks.find((task) => task.id === a.id)?.status).toBe("failed");
    const handed = state.tasks.find((task) => task.title === "Continue Task A.")!;
    state = running(state, "three", handed.id, "req-retry", "t-retry");
    state = settleGroupRequest(state, {
      requestId: "req-retry",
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
      revive: true,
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
