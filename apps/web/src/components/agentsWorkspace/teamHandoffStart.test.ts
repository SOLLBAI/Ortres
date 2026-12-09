import { decodeOptions } from "gt-react";
import { describe, expect, it } from "vite-plus/test";

import { failStrandedHandoffs, failUnstartedTask } from "./groupChat";
import type { AgentsWorkspaceState, WorkspaceAgent, WorkspaceTask } from "./types";

const AT = "2026-01-01T10:00:00.000Z";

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

function queuedTask(overrides: Partial<WorkspaceTask> = {}): WorkspaceTask {
  return {
    id: "t1",
    agentId: "dev",
    title: "Fix issue #535",
    status: "queued",
    progress: 0,
    startedAt: AT,
    finishedAt: null,
    result: "",
    assignedBy: "lead",
    depth: 1,
    ...overrides,
  };
}

function teamState(
  tasks: ReadonlyArray<WorkspaceTask>,
  groupRequests: AgentsWorkspaceState["groupRequests"] = [],
): AgentsWorkspaceState {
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
    groupRequests,
  };
}

let ids = 0;
const newId = () => `id-${++ids}`;

describe("failUnstartedTask", () => {
  it("fails a handed-out task whose session never started and tells the team", () => {
    const next = failUnstartedTask(teamState([queuedTask()]), { taskId: "t1", at: AT, newId });

    expect(next.tasks[0]?.status).toBe("failed");
    expect(next.tasks[0]?.finishedAt).toBe(AT);
    const note = next.messages.team?.at(-1);
    expect(note?.role).toBe("system");
    const text = decodeOptions(note?.text ?? "") as { name?: string } | null;
    expect(text?.name).toBe("Dev");
  });

  it("leaves a task alone once its request runs, or when it is no longer queued", () => {
    const running = teamState(
      [queuedTask()],
      [
        {
          id: "r1",
          groupId: "team",
          agentId: "dev",
          text: "Fix issue #535",
          status: "running",
          startedAt: AT,
          handoffTaskId: "t1",
        } as unknown as NonNullable<AgentsWorkspaceState["groupRequests"]>[number],
      ],
    );
    expect(failUnstartedTask(running, { taskId: "t1", at: AT, newId })).toBe(running);

    const done = teamState([queuedTask({ status: "completed" })]);
    expect(failUnstartedTask(done, { taskId: "t1", at: AT, newId })).toBe(done);
    const missing = teamState([]);
    expect(failUnstartedTask(missing, { taskId: "t1", at: AT, newId })).toBe(missing);
  });
});

describe("failStrandedHandoffs", () => {
  it("fails hand-offs a closed app left queued with no request", () => {
    const next = failStrandedHandoffs(
      teamState([queuedTask(), queuedTask({ id: "t2", agentId: "lead", assignedBy: "dev" })]),
      { at: AT, newId },
    );
    expect(next.tasks.map((task) => task.status)).toEqual(["failed", "failed"]);
    expect(next.messages.team).toHaveLength(2);
  });

  it("keeps queue tasks, tasks a request holds, and a workspace with nothing stranded", () => {
    const held = teamState(
      [
        queuedTask(),
        queuedTask({ id: "q", agentId: "lead", queue: { groupId: "team", key: "next" } }),
      ],
      [
        {
          id: "r1",
          groupId: "team",
          agentId: "dev",
          status: "done",
          text: "",
          depth: 1,
          handoffTaskId: "t1",
        } as never,
      ],
    );
    expect(failStrandedHandoffs(held, { at: AT, newId })).toBe(held);
    const done = teamState([queuedTask({ status: "completed" })]);
    expect(failStrandedHandoffs(done, { at: AT, newId })).toBe(done);
  });
});
