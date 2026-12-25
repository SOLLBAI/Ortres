import { describe, expect, it } from "vite-plus/test";

import {
  resumableTask,
  type SessionTurnView,
  settleGroupRequest,
  startGroupRequest,
} from "./groupChat";
import { boardCards } from "./taskCards";
import { applyQueueOps, queueDispatch, queueSummary, queueWaits, type QueueOp } from "./taskQueue";
import { runTaskMark } from "./teamTaskMark";
import type { AgentsWorkspaceState, WorkspaceAgent, WorkspaceTask } from "./types";

const AT = "2026-01-01T10:00:00.000Z";
const team = { groupId: "team", managerId: "lead" };
const ids = (prefix: string) => {
  let id = 0;
  return () => `${prefix}-${(id += 1)}`;
};
const agent = (id: string, name: string) =>
  ({
    id,
    name,
    role: "",
    groupId: "team",
    status: "idle",
    progress: 0,
  }) as unknown as WorkspaceAgent;
const base = (tasks: ReadonlyArray<WorkspaceTask> = []): AgentsWorkspaceState => ({
  version: 1,
  projectId: "p",
  agents: [agent("lead", "Manager"), agent("dev", "Dev"), agent("qa", "QA")],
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
  tasks: [...tasks],
  messages: { team: [] },
  events: [],
  viewport: { x: 0, y: 0, zoom: 1 },
  updatedAt: AT,
});
const stopped: WorkspaceTask = {
  id: "old",
  agentId: "dev",
  title: "Port issue #2705: triage",
  status: "stopped",
  progress: 0,
  startedAt: AT,
  finishedAt: AT,
  result: "",
  assignedBy: "lead",
  card: 19,
};
const apply = (state: AgentsWorkspaceState, ops: ReadonlyArray<QueueOp>, byUser: boolean) => ({
  ...state,
  tasks: [
    ...applyQueueOps(state, { ...team, ops, byUser, at: AT, newId: ids("q"), depth: 1 }).tasks,
  ],
});
const picks = (state: AgentsWorkspaceState) =>
  queueDispatch(state, team).map((pick) => [pick.agent.id, pick.task.queue?.key]);

describe("cards go out only by hand", () => {
  it("never gives out a waiting card by itself, whoever it is for", () => {
    const state = apply(
      base(),
      [
        { kind: "add", key: "any", task: "do any", to: ["any"] },
        { kind: "add", key: "dev", task: "do dev", to: ["Dev"] },
        { kind: "send", key: "dev", to: "Dev" },
      ],
      false,
    );
    expect(picks(state)).toEqual([]);
    expect(queueSummary(state, team)).toContain("waits for you");
    expect(queueWaits(state, "team", false).size).toBe(0);
  });

  it("sends the card the user hands out, also to a member the user stopped before", () => {
    const waiting = apply(base([stopped]), [{ kind: "add", key: "a", task: "do a" }], false);
    expect(picks(waiting)).toEqual([]);
    expect(picks(apply(waiting, [{ kind: "send", key: "a", to: "Dev" }], true))).toEqual([
      ["dev", "a"],
    ]);
  });
});

describe("a message to a member that stopped", () => {
  it("leaves the stopped card alone when it asks for another issue", () => {
    const state = base([stopped]);
    expect(resumableTask(state, "dev", "Port issue #2690: git text")).toBeNull();
    expect(resumableTask(state, "dev", "tiếp tục")?.id).toBe("old");
  });
});

describe("a run's last message", () => {
  const settle = (
    text: string,
    sends: ReadonlyArray<{ message: string }>,
    options: { handoff?: boolean; silent?: boolean } = {},
  ) => {
    const task: WorkspaceTask = { ...stopped, id: "t", status: "running", finishedAt: null };
    const started = startGroupRequest(base(options.handoff === false ? [] : [task]), {
      groupId: "team",
      agentId: "dev",
      text: "go",
      requestId: "r",
      at: AT,
      threadId: "thread",
      ...(options.handoff === false
        ? {}
        : { handoff: { fromAgentId: "lead", taskId: "t" }, depth: 1 }),
    });
    const next = settleGroupRequest(started, {
      requestId: "r",
      succeeded: true,
      text,
      sends,
      at: AT,
      newId: ids("m"),
      ...(options.silent === true ? { silent: true } : {}),
    });
    return { next, final: next.messages["team"]!.find((message) => message.final === true) };
  };

  it("is posted to the group also when the member reported with team_send", () => {
    const { next, final } = settle("BLOCKED on #2504", [{ message: "@Manager #2504 is open" }]);
    expect(final).toMatchObject({ visibility: "group", text: "BLOCKED on #2504" });
    expect(next.tasks.find((task) => task.id === "t")?.result).toContain("BLOCKED on #2504");
  });

  it("is not posted twice when it repeats the message sent", () => {
    expect(settle("@Manager done", [{ message: "@Manager done" }]).final?.visibility).toBe(
      "session",
    );
  });

  it("says so when the user asked in the chat and nothing was written", () => {
    const { final } = settle("Dev finished without a written answer.", [], {
      handoff: false,
      silent: true,
    });
    expect(final?.visibility).toBe("group");
  });
});

describe("how a card stands when its member's turn ends", () => {
  const end = (extra: Partial<Parameters<typeof settleGroupRequest>[1]>) => {
    const task: WorkspaceTask = { ...stopped, id: "t", status: "running", finishedAt: null };
    const started = startGroupRequest(base([task]), {
      groupId: "team",
      agentId: "dev",
      text: "go",
      requestId: "r",
      at: AT,
      threadId: "thread",
      handoff: { fromAgentId: "lead", taskId: "t" },
      depth: 1,
    });
    const next = settleGroupRequest(started, {
      requestId: "r",
      succeeded: true,
      text: "answer",
      at: AT,
      newId: ids("m"),
      ...extra,
    });
    return { task: next.tasks[0]!, stage: boardCards(next, "team").get(19)?.stage };
  };

  it("follows what the member marked, never Done for blocked or unfinished work", () => {
    expect(end({ mark: { status: "done" } }).stage).toBe("done");
    const blocked = end({ mark: { status: "blocked", note: "#2504 is still open" } });
    expect(blocked.stage).toBe("needs-you");
    expect(blocked.task.unfinished).toEqual({ kind: "blocked", note: "#2504 is still open" });
    expect(end({ mark: { status: "working" } }).stage).toBe("working");
  });

  it("is Done for an answer without a mark, but not for a run that answered nothing", () => {
    expect(end({}).stage).toBe("done");
    expect(end({ unanswered: true })).toMatchObject({
      stage: "needs-you",
      task: { status: "stopped", unfinished: { kind: "unanswered" } },
    });
  });

  it("reads the last mark the server accepted in the run", () => {
    const call = (status: string, extra: object = {}) => ({
      runId: "run",
      type: "dynamic_tool",
      status: "completed",
      toolName: "t3-code-abc_team_task_status",
      input: { status },
      ...extra,
    });
    const view = (turnItems: SessionTurnView["turnItems"]) =>
      ({ runs: [], messages: [], turnItems }) as SessionTurnView;
    expect(
      runTaskMark(
        view([call("working"), call("blocked"), call("done", { status: "failed" })]),
        "run",
      ),
    ).toEqual({ status: "blocked" });
    expect(runTaskMark(view([]), "run")).toBeNull();
  });
});
