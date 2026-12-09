import { describe, expect, it } from "vite-plus/test";

import {
  inboxTurn,
  isAgentBusy,
  mergeDeferredTurns,
  resumableTask,
  settleGroupRequest,
  startGroupRequest,
} from "./groupChat";
import { holdInterruptedRequest } from "./stoppedRecovery";
import type { AgentsWorkspaceState, WorkspaceAgent, WorkspaceTask } from "./types";

const AT = "2026-01-01T10:00:00.000Z";
const LATER = "2026-01-01T10:05:00.000Z";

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

function failedTask(overrides: Partial<WorkspaceTask> = {}): WorkspaceTask {
  return {
    id: "t1",
    agentId: "dev",
    title: "Fix issue #276",
    status: "failed",
    progress: 10,
    startedAt: AT,
    finishedAt: AT,
    result: "",
    assignedBy: "lead",
    depth: 1,
    ...overrides,
  };
}

function teamState(tasks: ReadonlyArray<WorkspaceTask>): AgentsWorkspaceState {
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
      },
    ],
    edges: [],
    tasks,
    messages: { team: [] },
    events: [],
    viewport: { x: 0, y: 0, zoom: 1 },
    updatedAt: AT,
  };
}

describe("resumableTask", () => {
  it("finds a member's failed or stopped hand-off", () => {
    expect(resumableTask(teamState([failedTask()]), "dev")?.id).toBe("t1");
    expect(resumableTask(teamState([failedTask({ status: "stopped" })]), "dev")?.id).toBe("t1");
  });

  it("skips work the user started, finished work, and work someone else finished", () => {
    const { assignedBy: _assignedBy, ...byUser } = failedTask();
    expect(resumableTask(teamState([byUser]), "dev")).toBeNull();
    expect(resumableTask(teamState([failedTask({ status: "completed" })]), "dev")).toBeNull();
    const takenOver = failedTask({
      id: "t2",
      agentId: "lead",
      status: "completed",
      supersedes: "t1",
    });
    expect(resumableTask(teamState([failedTask(), takenOver]), "dev")).toBeNull();
  });
});

describe("a user's continue to a failed member", () => {
  const resumed = () =>
    startGroupRequest(teamState([failedTask()]), {
      groupId: "team",
      agentId: "dev",
      text: "continue",
      requestId: "req-dev",
      at: LATER,
      threadId: "thread-dev",
      resumesTaskId: "t1",
    });

  it("runs the failed task again and tells whoever handed it out", () => {
    const next = resumed();
    expect(next.tasks.find((task) => task.id === "t1")?.status).toBe("running");
    expect(next.tasks.filter((task) => task.agentId === "dev")).toHaveLength(1);
    expect(next.groupRequests?.at(-1)?.handoffTaskId).toBe("t1");
    const lead = next.agents.find((agent) => agent.id === "lead");
    expect(lead?.pendingReplies?.[0]?.text).toContain("do not hand it to anyone else");
    // The user's words stay the user's message, not a hand-off from the manager.
    expect(next.messages.team?.at(-1)?.role).toBe("user");
  });

  it("completes the task and routes the reply back to the manager", () => {
    const next = settleGroupRequest(resumed(), {
      requestId: "req-dev",
      succeeded: true,
      text: "Done, pushed fix/issue-276",
      at: LATER,
      newId: (() => {
        let n = 0;
        return () => `id-${(n += 1)}`;
      })(),
    });
    expect(next.tasks.find((task) => task.id === "t1")?.status).toBe("completed");
    const lead = next.agents.find((agent) => agent.id === "lead");
    expect(lead?.pendingReplies?.map((reply) => reply.text)).toContain(
      "Done, pushed fix/issue-276",
    );
  });
});

describe("turns for a busy agent", () => {
  it("sees a running request as busy, and holds the inbox until it ends", () => {
    const busy = startGroupRequest(teamState([]), {
      groupId: "team",
      agentId: "lead",
      text: "plan the work",
      requestId: "req-lead",
      at: AT,
      threadId: "thread-lead",
    });
    const withReply: AgentsWorkspaceState = {
      ...busy,
      agents: busy.agents.map((agent) =>
        agent.id === "lead"
          ? { ...agent, pendingReplies: [{ fromName: "Dev", text: "done" }] }
          : agent,
      ),
    };
    expect(isAgentBusy(withReply, "lead")).toBe(true);
    expect(inboxTurn(withReply, "lead", "team")).toBeNull();
  });

  it("wakes a manager whose earlier turn waits for Continue, so a member's reply still reaches it", () => {
    // The user stopped the manager mid-turn and wrote again; a member then finished.
    const asked = startGroupRequest(teamState([]), {
      groupId: "team",
      agentId: "lead",
      text: "stop the duplicates",
      requestId: "req-lead",
      at: AT,
      threadId: "thread-lead",
    });
    const held = holdInterruptedRequest(asked, {
      requestId: "req-lead",
      status: "interrupted",
      workSoFar: "Cancelling…",
      worktree: undefined,
      at: AT,
      newId: () => "note-1",
    });
    expect(
      held.groupRequests?.find((request) => request.id === "req-lead")?.interrupted,
    ).toBeDefined();
    const withReply: AgentsWorkspaceState = {
      ...held,
      agents: held.agents.map((agent) =>
        agent.id === "lead"
          ? { ...agent, pendingReplies: [{ fromName: "Dev", text: "#565 done" }] }
          : agent,
      ),
    };
    expect(isAgentBusy(withReply, "lead")).toBe(false);
    expect(inboxTurn(withReply, "lead", "team")).not.toBeNull();
  });

  it("merges held take-overs into one turn", () => {
    expect(mergeDeferredTurns([])).toBeNull();
    const merged = mergeDeferredTurns([
      { groupId: "team", agentId: "lead", text: "A stopped", depth: 2, supersedesTaskId: "t1" },
      { groupId: "team", agentId: "lead", text: "B stopped", depth: 4, supersedesTaskId: "t9" },
    ]);
    expect(merged).toEqual({
      groupId: "team",
      agentId: "lead",
      text: "A stopped\n\nB stopped",
      depth: 4,
      supersedesTaskId: "t1",
    });
  });
});
