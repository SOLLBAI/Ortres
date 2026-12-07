import { describe, expect, it } from "vite-plus/test";

import { inboxTurn, settleGroupRequest, startGroupRequest } from "./groupChat";
import type { AgentsWorkspaceState, WorkspaceAgent } from "./types";

const AT = "2026-12-06T18:40:00.000Z";

function member(id: string, name: string): WorkspaceAgent {
  return {
    id,
    name,
    groupId: "team",
    status: "idle",
    progress: 0,
    currentTask: "No active task",
    parentId: null,
  } as unknown as WorkspaceAgent;
}

function teamState(): AgentsWorkspaceState {
  return {
    version: 1,
    projectId: "project",
    agents: [member("lead", "Lead"), member("dev", "Dev")],
    groups: [
      {
        id: "team",
        name: "Team",
        color: "#5b8cff",
        leaderId: "lead",
        deputyId: "lead",
        collapsed: false,
        handoffLimit: 6,
      } as AgentsWorkspaceState["groups"][number],
    ],
    edges: [],
    tasks: [],
    messages: { team: [] },
    events: [],
    viewport: { x: 0, y: 0, zoom: 1 },
    updatedAt: AT,
  };
}

let counter = 0;
const newId = () => `id-${(counter += 1)}`;

/** The manager's turn hands one task to Dev; Dev does it and replies. */
function round(
  state: AgentsWorkspaceState,
  turn: { readonly text: string; readonly depth?: number },
  n: number,
): AgentsWorkspaceState {
  const leadTurn = startGroupRequest(state, {
    groupId: "team",
    agentId: "lead",
    text: turn.text,
    requestId: `lead-${n}`,
    at: AT,
    threadId: "t-lead",
    ...(turn.depth === undefined ? {} : { depth: turn.depth }),
  });
  const handed = settleGroupRequest(leadTurn, {
    requestId: `lead-${n}`,
    succeeded: true,
    text: `Handed out task ${n}.`,
    handoffs: [{ to: "Dev", task: `Task ${n}` }],
    at: AT,
    newId,
  });
  const task = handed.tasks.find((t) => t.agentId === "dev" && t.status === "queued");
  expect(task, `round ${n} handed nothing out`).toBeDefined();
  const devTurn = startGroupRequest(handed, {
    groupId: "team",
    agentId: "dev",
    text: task!.title,
    requestId: `dev-${n}`,
    at: AT,
    threadId: "t-dev",
    handoff: { fromAgentId: "lead", taskId: task!.id },
    depth: task!.depth ?? 1,
  });
  return settleGroupRequest(devTurn, {
    requestId: `dev-${n}`,
    succeeded: true,
    text: `Task ${n} done.`,
    at: AT,
    newId,
  });
}

describe("hand-off depth", () => {
  it("lets a manager hand out task after task as replies come in, past the limit", () => {
    let state = round(teamState(), { text: "Fix the issues one by one" }, 0);
    for (let n = 1; n <= 10; n += 1) {
      const next = inboxTurn(state, "lead", "team");
      expect(next?.depth).toBe(0);
      state = round(state, next!, n);
    }
    const devTasks = state.tasks.filter((task) => task.agentId === "dev");
    expect(devTasks).toHaveLength(11);
    expect(devTasks.every((task) => task.depth === 1)).toBe(true);
    const notes = (state.messages.team ?? []).filter((message) => message.role === "system");
    expect(notes).toEqual([]);
  });

  it("says in the chat when the server refused a hand-off", () => {
    const leadTurn = startGroupRequest(teamState(), {
      groupId: "team",
      agentId: "lead",
      text: "go",
      requestId: "lead-r",
      at: AT,
      threadId: "t-lead",
    });
    const settled = settleGroupRequest(leadTurn, {
      requestId: "lead-r",
      succeeded: true,
      text: "Handed out the next task.",
      refusedHandoffs: [{ to: "@Dev", task: "Task 1" }],
      at: AT,
      newId,
    });
    expect(settled.tasks.filter((task) => task.agentId === "dev")).toEqual([]);
    const note = (settled.messages.team ?? []).find((message) => message.role === "system");
    expect(note?.text).toContain("Not handed out");
    expect(note?.text).toContain("@Dev");
  });
});
