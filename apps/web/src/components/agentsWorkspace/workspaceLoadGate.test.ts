import { describe, expect, it } from "vite-plus/test";

import { applyQueueOps, queueDispatch } from "./taskQueue";
import { settledWorkspaceState } from "./workspaceLoadGate";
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

function base(): AgentsWorkspaceState {
  return {
    version: 1,
    projectId: "p",
    agents: [member("lead", "Manager"), member("fast", "Fast")],
    groups: [team],
    edges: [],
    tasks: [],
    messages: { team: [] },
    events: [],
    viewport: { x: 0, y: 0, zoom: 1 },
    updatedAt: AT,
  };
}

/** A browser copy and a server copy that each hold a different queued task. */
function withQueuedTask(title: string): AgentsWorkspaceState {
  const state = base();
  const result = applyQueueOps(state, {
    groupId: "team",
    managerId: "lead",
    ops: [{ kind: "add", key: title, task: title }],
    at: AT,
    newId: () => `task-${title}`,
    depth: 1,
  });
  return { ...state, tasks: [...result.tasks] };
}

describe("workspace load gate", () => {
  it("does not let a reload dispatch from the localStorage copy", () => {
    const localCopy = withQueuedTask("stale task");
    const serverCopy = withQueuedTask("server task");

    // Either answer missing: the sweep gets nothing to dispatch.
    expect(
      settledWorkspaceState({ serverReady: false, gitStatusReady: true, state: serverCopy }),
    ).toBeNull();
    expect(
      settledWorkspaceState({ serverReady: true, gitStatusReady: false, state: serverCopy }),
    ).toBeNull();

    // Settled: the sweep sees the server copy, so the stale local task never leaves.
    const settled = settledWorkspaceState({
      serverReady: true,
      gitStatusReady: true,
      state: serverCopy,
    });
    expect(settled).not.toBeNull();
    const picks =
      settled === null ? [] : queueDispatch(settled, { groupId: "team", managerId: "lead" });
    expect(picks.map((pick) => pick.task.title)).toEqual(["server task"]);
    expect(queueDispatch(localCopy, { groupId: "team", managerId: "lead" })[0]?.task.title).toBe(
      "stale task",
    );
  });
});
