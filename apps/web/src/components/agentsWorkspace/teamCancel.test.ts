import { describe, expect, it } from "vite-plus/test";

import { settleGroupRequest, startGroupRequest, workspaceMessageText } from "./groupChat";
import { applyTeamCancels, runCancels } from "./teamCancel";
import type { AgentsWorkspaceState, WorkspaceAgent, WorkspaceGroup } from "./types";

const AT = "2026-01-01T10:00:00.000Z";
const member = (id: string, name: string) =>
  ({
    id,
    name,
    role: "",
    groupId: "team",
    status: "idle",
    progress: 0,
    currentTask: "",
    parentId: null,
    instructions: "",
  }) as unknown as WorkspaceAgent;
const team: WorkspaceGroup = {
  id: "team",
  name: "Team",
  color: "#5b8cff",
  leaderId: "lead",
  deputyId: "lead",
  ownerIsUser: true,
  collapsed: false,
};

function ids() {
  let id = 0;
  return () => `id-${(id += 1)}`;
}

function base(): AgentsWorkspaceState {
  return {
    version: 1,
    projectId: "p",
    agents: [member("lead", "Manager"), member("k1", "Kilo 1"), member("k2", "Kilo 2")],
    groups: [team],
    edges: [],
    tasks: [],
    messages: { team: [] },
    events: [],
    viewport: { x: 0, y: 0, zoom: 1 },
    updatedAt: AT,
  };
}

/** The manager handed the same issue to both members, which are now working on it. */
function bothWorking() {
  const newId = ids();
  const asked = startGroupRequest(base(), {
    groupId: "team",
    agentId: "lead",
    text: "fix the issue",
    requestId: "req-lead",
    at: AT,
    threadId: "t-lead",
  });
  let state = settleGroupRequest(asked, {
    requestId: "req-lead",
    succeeded: true,
    text: "Handed out.",
    handoffs: [
      { to: "Kilo 1", task: "Fix issue 565" },
      { to: "Kilo 2", task: "Docs for issue 565" },
    ],
    at: AT,
    newId,
  });
  for (const agentId of ["k1", "k2"]) {
    const task = state.tasks.find((candidate) => candidate.agentId === agentId)!;
    state = startGroupRequest(state, {
      groupId: "team",
      agentId,
      text: task.title,
      requestId: `req-${agentId}`,
      at: AT,
      threadId: `t-${agentId}`,
      handoff: { fromAgentId: "lead", taskId: task.id },
      depth: 1,
    });
  }
  return { state, newId };
}

describe("team_cancel", () => {
  it("reads the manager's accepted cancel calls, whatever the harness calls them", () => {
    const tool = (toolName: string, input: unknown, status = "completed") => ({
      runId: "run-1",
      type: "dynamic_tool",
      status,
      toolName,
      input,
    });
    const cancels = runCancels(
      {
        runs: [],
        messages: [],
        turnItems: [
          tool("t3-code_team_cancel", { members: ["@Kilo 2", ""], reason: " Duplicate " }),
          tool("mcp__t3-code__team_cancel", { members: ["Kilo 1"], reason: "x" }, "failed"),
          tool("t3-code.team_cancel", { members: [], reason: "none" }),
        ],
      },
      "run-1",
    );
    expect(cancels).toEqual([{ members: ["@Kilo 2"], reason: "Duplicate" }]);
  });

  it("stops the named member's run and tells the group why", () => {
    const { state, newId } = bothWorking();
    const result = applyTeamCancels(state, {
      groupId: "team",
      managerId: "lead",
      cancels: [{ members: ["@kilo 2"], reason: "Kilo 1 already has this issue." }],
      at: AT,
      newId,
    });
    expect(result.stop.map((request) => request.id)).toEqual(["req-k2"]);
    expect(result.held).toEqual([]);
    const k2 = result.state.groupRequests?.find((request) => request.id === "req-k2");
    expect(k2?.stopRequested).toBe(true);
    expect(k2?.cancelledBy).toEqual({ agentId: "lead", reason: "Kilo 1 already has this issue." });
    expect(workspaceMessageText(result.state.messages.team?.at(-1)?.text ?? "")).toBe(
      "@Manager cancelled @Kilo 2's run: Kilo 1 already has this issue.",
    );
    // A member that is not the manager cancels nothing.
    expect(
      applyTeamCancels(state, {
        groupId: "team",
        managerId: "k1",
        cancels: [{ members: ["Kilo 2"], reason: "" }],
        at: AT,
        newId,
      }).stop,
    ).toEqual([]);
  });

  it("settles a cancelled run without a stopped reply for the manager", () => {
    const { state, newId } = bothWorking();
    const cancelled = applyTeamCancels(state, {
      groupId: "team",
      managerId: "lead",
      cancels: [{ members: ["Kilo 2"], reason: "Duplicate." }],
      at: AT,
      newId,
    }).state;
    const settled = settleGroupRequest(cancelled, {
      requestId: "req-k2",
      succeeded: false,
      text: "half done",
      workSoFar: "half done",
      status: "interrupted",
      at: AT,
      newId,
    });
    expect(settled.groupRequests?.find((request) => request.id === "req-k2")?.status).not.toBe(
      "running",
    );
    const manager = settled.agents.find((agent) => agent.id === "lead");
    expect(manager?.pendingReplies ?? []).toEqual([]);
    expect(
      settled.messages.team?.some((message) =>
        workspaceMessageText(message.text).startsWith("You stopped"),
      ),
    ).toBe(false);
    // Kilo 1 is untouched.
    expect(settled.groupRequests?.find((request) => request.id === "req-k1")?.status).toBe(
      "running",
    );
  });
});
