import { describe, expect, it, vi } from "vite-plus/test";

import {
  inboxTurn,
  isGroupVisibleMessage,
  resumableTask,
  sessionTurnText,
  settleGroupRequest,
  startGroupRequest,
  stoppedTaskIds,
  takeoverTurnText,
  workspaceMessageText,
} from "./groupChat";
import {
  applyQueueOps,
  managerWakes,
  queueDispatch,
  queueWaits,
  queuedTasks,
  queuedTaskText,
  queueSummary,
  requestsToRetry,
  runQueueOps,
  takeQueuedTask,
  type QueueOp,
  unblocked,
} from "./taskQueue";
import { holdInterruptedRequest } from "./stoppedRecovery";
import { boardCards, withTaskCards } from "./taskCards";
import { applyTeamCancels } from "./teamCancel";
import { arriveReturnedCards, returnTeamCards } from "./teamReturn";
import type { TeamSend } from "./teamSend";
import { boardTasks } from "./teamTaskBoard";
import type {
  AgentsWorkspaceState,
  WorkspaceAgent,
  WorkspaceGroup,
  WorkspaceGroupRequest,
  WorkspaceTask,
} from "./types";

// The queue's own hand-out is switched off for now; these tests keep it working for when it is
// back. handOut.test.ts covers the team with it off.
vi.mock("@ortres/shared/teamWork", async (original) => ({
  ...(await original<typeof import("@ortres/shared/teamWork")>()),
  TEAM_AUTO_HANDOUT: true,
}));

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
    agents: [member("lead", "Manager"), member("fast", "Fast"), member("slow", "Slow")],
    groups: [team],
    edges: [],
    tasks: [],
    messages: { team: [] },
    events: [],
    viewport: { x: 0, y: 0, zoom: 1 },
    updatedAt: AT,
  };
}

function queue(
  state: AgentsWorkspaceState,
  ops: ReadonlyArray<QueueOp>,
  newId = ids(),
): { readonly state: AgentsWorkspaceState; readonly notes: ReadonlyArray<string> } {
  const result = applyQueueOps(state, {
    groupId: "team",
    managerId: "lead",
    ops,
    at: AT,
    newId,
    depth: 1,
  });
  return { state: { ...state, tasks: [...result.tasks] }, notes: result.notes };
}

/** A queued card any free member may take, unless the test says who (see manual cards below). */
const add = (key: string, extra: Partial<Extract<QueueOp, { kind: "add" }>> = {}): QueueOp => ({
  kind: "add",
  key,
  task: `do ${key}`,
  ...(extra.exclude === undefined ? { to: ["any"] } : {}),
  ...extra,
});

/** Runs a member's request for the task it took, then settles it as done. */
function work(state: AgentsWorkspaceState, agentId: string, taskId: string, newId = ids()) {
  const started = startGroupRequest(state, {
    groupId: "team",
    agentId,
    text: "task",
    requestId: `req-${taskId}`,
    at: AT,
    threadId: `t-${agentId}`,
    handoff: { fromAgentId: "lead", taskId },
    depth: 1,
  });
  return {
    started,
    done: (text = `${taskId} done`) =>
      settleGroupRequest(started, {
        requestId: `req-${taskId}`,
        succeeded: true,
        text,
        at: AT,
        newId,
      }),
  };
}

describe("paused members and excluded members", () => {
  it("never dispatches queued work to a member the user paused", () => {
    const { state } = queue(base(), [add("issue-531-retry", { task: "Fix issue #531" })]);
    const paused = {
      ...state,
      agents: state.agents.map((agent) =>
        agent.id === "fast" ? { ...agent, pausedByUser: true } : agent,
      ),
    };
    // Only Slow is free; the paused member is skipped, not picked first.
    expect(queueDispatch(paused, { groupId: "team", managerId: "lead" })).toEqual([
      expect.objectContaining({ agent: expect.objectContaining({ id: "slow" }) }),
    ]);
    // With every member paused, nothing dispatches.
    const allPaused = {
      ...paused,
      agents: paused.agents.map((agent) =>
        agent.id === "lead" ? agent : { ...agent, pausedByUser: true },
      ),
    };
    expect(queueDispatch(allPaused, { groupId: "team", managerId: "lead" })).toEqual([]);
  });

  it("never gives a task to a member it excludes, and stores the exclusion", () => {
    const { state, notes } = queue(base(), [
      add("anyone-but-fast", { task: "Do the thing", exclude: ["Fast"] }),
    ]);
    expect(notes).toEqual([]);
    const [queuedTask] = queuedTasks(state.tasks, "team");
    expect(queuedTask?.queue?.exclude).toEqual(["fast"]);
    expect(
      queueDispatch(state, { groupId: "team", managerId: "lead" }).map(({ agent }) => agent.id),
    ).toEqual(["slow"]);
  });

  it("edits the exclusion on a waiting task", () => {
    const { state } = queue(base(), [add("editable")]);
    const edited = applyQueueOps(state, {
      groupId: "team",
      managerId: "lead",
      ops: [{ kind: "edit", key: "editable", exclude: ["Slow"] }],
      at: AT,
      newId: ids(),
      depth: 1,
    });
    const [queuedTask] = queuedTasks(edited.tasks, "team");
    expect(queuedTask?.queue?.exclude).toEqual(["slow"]);
    expect(
      queueDispatch(
        edited.tasks.length === state.tasks.length ? state : { ...state, tasks: edited.tasks },
        {
          groupId: "team",
          managerId: "lead",
        },
      ).map(({ agent }) => agent.id),
    ).toEqual(["fast"]);
  });
});

describe("taking a queued task", () => {
  it("starts the task when the member takes it, not when it was queued", () => {
    const { state } = queue(base(), [add("later")]);
    const [waiting] = queuedTasks(state.tasks, "team");
    expect(waiting?.startedAt).toBe(AT);
    const takenAt = "2026-01-01T15:30:00.000Z";
    const [taken] = takeQueuedTask(state.tasks, waiting!.id, "fast", takenAt);
    expect(taken).toMatchObject({ agentId: "fast", status: "running", startedAt: takenAt });
  });
});

describe("a member whose model fails", () => {
  const MODEL_REJECTED = {
    class: "provider_error",
    code: null,
    message: 'The agent did not accept the model "free-model". Choose another model.',
  };
  const onModel = (state: AgentsWorkspaceState, agentId: string, model: string) => ({
    ...state,
    agents: state.agents.map((agent) =>
      agent.id === agentId ? { ...agent, providerInstanceId: "kilo", model } : agent,
    ),
  });
  /** Fast takes "first", and its run fails because the provider rejects its model. */
  function failedOnce() {
    const queued = queue(onModel(onModel(base(), "fast", "free-model"), "slow", "paid-model"), [
      add("first", { to: ["Fast"] }),
      add("second"),
      add("third"),
    ]).state;
    const [first] = queuedTasks(queued.tasks, "team");
    const taken = { ...queued, tasks: takeQueuedTask(queued.tasks, first!.id, "fast", AT) };
    const started = startGroupRequest(taken, {
      groupId: "team",
      agentId: "fast",
      text: "do first",
      requestId: "req-first",
      at: AT,
      threadId: "t-fast",
      handoff: { fromAgentId: "lead", taskId: first!.id },
      depth: 1,
    });
    return settleGroupRequest(started, {
      requestId: "req-first",
      succeeded: false,
      failure: MODEL_REJECTED,
      status: "failed",
      text: "",
      at: AT,
      newId: ids(),
    });
  }

  it("records the model the request failed on", () => {
    const failed = failedOnce();
    expect(failed.groupRequests?.find((request) => request.id === "req-first")).toMatchObject({
      status: "failed",
      failedOn: "kilo\u0000free-model",
    });
  });

  it("gives it no more queued work while it runs the same model", () => {
    const picks = queueDispatch(failedOnce(), { groupId: "team", managerId: "lead" });
    expect(picks.map(({ agent }) => agent.id)).toEqual(["slow"]);
  });

  it("gives it queued work again once its model changes", () => {
    const fixed = onModel(failedOnce(), "fast", "paid-model");
    const picks = queueDispatch(fixed, { groupId: "team", managerId: "lead" });
    expect(picks.map(({ agent }) => agent.id).toSorted()).toEqual(["fast", "slow"]);
  });

  it("does not hold a member whose run was stopped without a provider error", () => {
    const queued = queue(onModel(base(), "fast", "free-model"), [
      add("first", { to: ["Fast"] }),
    ]).state;
    const [first] = queuedTasks(queued.tasks, "team");
    const started = startGroupRequest(
      { ...queued, tasks: takeQueuedTask(queued.tasks, first!.id, "fast", AT) },
      {
        groupId: "team",
        agentId: "fast",
        text: "do first",
        requestId: "req-first",
        at: AT,
        threadId: "t-fast",
        handoff: { fromAgentId: "lead", taskId: first!.id },
        depth: 1,
      },
    );
    const stopped = settleGroupRequest(started, {
      requestId: "req-first",
      succeeded: false,
      status: "interrupted",
      text: "",
      at: AT,
      newId: ids(),
    });
    const again = queue(stopped, [add("second")]).state;
    expect(
      queueDispatch(again, { groupId: "team", managerId: "lead" }).map(({ agent }) => agent.id),
    ).toContain("fast");
  });
});

describe("cancel messages and stale leftovers", () => {
  it("refuses to queue a task that only cancels work", () => {
    const result = applyQueueOps(base(), {
      groupId: "team",
      managerId: "lead",
      ops: [
        add("cancel-565", { task: "HỦY task #565 — bỏ qua task này, đừng làm nữa" }),
        add("real-work", { task: "Fix issue #565: timeline minimap" }),
      ],
      at: AT,
      newId: ids(),
      depth: 1,
    });
    expect(queuedTasks(result.tasks, "team").map((task) => task.queue?.key)).toEqual(["real-work"]);
    expect(result.notes.join("\n")).toContain("team_cancel");
    expect(result.notes.join("\n")).toContain("team_queue_remove");
  });

  it("drops a waiting entry whose work a member already finished, with a note", () => {
    // The manager queued "issue-565-retry", then Fast took the same work by hand-off instead and
    // finished it. The waiting entry is now a leftover.
    const { state } = queue(base(), [
      add("issue-565-retry", { task: "card #5: Fix issue #565" }),
      add("other", { task: "Write the changelog" }),
    ]);
    const manual = applyQueueOps(
      {
        ...state,
        tasks: [
          ...state.tasks,
          {
            id: "manual-565",
            agentId: "fast",
            title: "Fix issue #565",
            card: 5,
            status: "completed" as const,
            progress: 100,
            startedAt: AT,
            finishedAt: AT,
            result: "done",
            assignedBy: "lead",
          },
        ],
      },
      {
        groupId: "team",
        managerId: "lead",
        ops: [{ kind: "reorder", key: "other" }],
        at: AT,
        newId: ids(),
        depth: 1,
      },
    );
    expect(queuedTasks(manual.tasks, "team").map((task) => task.queue?.key)).toEqual(["other"]);
    expect(manual.notes.join("\n")).toContain("Dropped issue-565-retry");
  });

  it("still lets the manager remove its own wrongly queued entries by hand", () => {
    const { state } = queue(base(), [add("wrong"), add("right")]);
    const result = applyQueueOps(state, {
      groupId: "team",
      managerId: "lead",
      ops: [{ kind: "remove", key: "wrong" }],
      at: AT,
      newId: ids(),
      depth: 1,
    });
    expect(queuedTasks(result.tasks, "team").map((task) => task.queue?.key)).toEqual(["right"]);
  });
});

describe("the team's task queue", () => {
  it("reads the manager's queue tool calls, whatever the harness calls them", () => {
    const tool = (toolName: string, input: unknown, status = "completed") => ({
      runId: "run-1",
      type: "dynamic_tool",
      status,
      toolName,
      input,
    });
    const ops = runQueueOps(
      {
        runs: [],
        messages: [],
        turnItems: [
          tool("t3-code.team_queue_add", {
            tasks: [
              { key: "a", task: "Write A", to: ["@Fast"], urgent: true },
              { key: "b", task: "Write B", after: ["a"] },
              { key: "", task: "no key" },
            ],
          }),
          tool("mcp__t3-code__team_queue_edit", { key: "b", to: [] }),
          tool("t3-code_team_queue_remove", { keys: ["c"] }),
          tool("t3-code.team_queue_send", { key: "b", to: "Slow" }),
          tool("t3-code_team_queue_send", {
            tasks: [
              { key: "a", to: "@Fast" },
              { key: "b", to: "Slow" },
              { key: "c", to: "" },
            ],
          }),
          tool("t3-code.team_queue_add", { tasks: [{ key: "x", task: "refused" }] }, "failed"),
        ],
      },
      "run-1",
    );
    expect(ops).toEqual([
      { kind: "add", key: "a", task: "Write A", to: ["Fast"], urgent: true },
      { kind: "add", key: "b", task: "Write B", after: ["a"] },
      { kind: "edit", key: "b", to: [] },
      { kind: "remove", key: "c" },
      { kind: "send", key: "b", to: "Slow" },
      { kind: "send", key: "a", to: "Fast" },
      { kind: "send", key: "b", to: "Slow" },
    ]);
  });

  it("does not make a card the server already made", () => {
    const ops = runQueueOps(
      {
        runs: [],
        messages: [],
        turnItems: [
          {
            runId: "run-1",
            type: "dynamic_tool",
            status: "completed",
            toolName: "team_queue_add",
            input: { tasks: [{ key: "a", task: "Write A" }] },
            output: { message: 'Card #4. "a" is card #4. The board is updated now.' },
          },
        ],
      },
      "run-1",
    );
    expect(ops).toEqual([{ kind: "add", key: "a", task: "Write A", card: 4, made: true }]);
    const before = base();
    const after = queue(before, ops);
    expect(after.state.tasks).toEqual(before.tasks);
    expect(after.notes).toEqual([]);
  });

  it("keeps the manager's choice of worktree on a queued task", () => {
    const ops = runQueueOps(
      {
        runs: [],
        messages: [],
        turnItems: [
          {
            runId: "run-1",
            type: "dynamic_tool",
            status: "completed",
            toolName: "t3-code_team_queue_add",
            input: {
              tasks: [
                { key: "review", task: "Review PR #213", worktree: false },
                { key: "fix", task: "Fix #212" },
              ],
            },
          },
        ],
      },
      "run-1",
    );
    expect(ops).toEqual([
      { kind: "add", key: "review", task: "Review PR #213", worktree: false },
      { kind: "add", key: "fix", task: "Fix #212" },
    ]);
    const queued = queue(base(), ops).state.tasks;
    expect(queued.map((task) => [task.queue?.key, task.worktree])).toEqual([
      ["review", false],
      ["fix", undefined],
    ]);
  });

  it("says so in the chat when a queue call arrived cut down, instead of dropping it (#727)", () => {
    const ops = runQueueOps(
      {
        runs: [],
        messages: [],
        turnItems: [
          {
            runId: "run-1",
            type: "dynamic_tool",
            status: "completed",
            toolName: "t3-code_team_queue_add",
            input: { summary: '{"tasks":[{"key":"issue-671"…', truncated: true },
          },
        ],
      },
      "run-1",
    );
    expect(ops).toEqual([{ kind: "unreadable", tool: "team_queue_add" }]);
    const { state, notes } = queue(base(), ops);
    expect(state.tasks.filter((task) => task.queue !== undefined)).toEqual([]);
    expect(notes).toHaveLength(1);
  });

  it("gives the next task to whichever member is free, so a fast member takes more", () => {
    const newId = ids();
    let { state } = queue(base(), [add("t1"), add("t2"), add("t3"), add("t4")], newId);
    // Both start: Fast takes t1, Slow takes t2.
    let picks = queueDispatch(state, { groupId: "team", managerId: "lead" });
    expect(picks.map(({ agent, task }) => [agent.id, task.queue?.key])).toEqual([
      ["fast", "t1"],
      ["slow", "t2"],
    ]);
    let tasks = state.tasks;
    for (const { agent, task } of picks) tasks = takeQueuedTask(tasks, task.id, agent.id, AT);
    state = { ...state, tasks: [...tasks] };
    const fastRun = work(state, "fast", picks[0]!.task.id, newId);
    state = work(fastRun.started, "slow", picks[1]!.task.id, newId).started;
    // Fast finishes while Slow is still on t2: Fast takes t3, then t4.
    state = settleGroupRequest(state, {
      requestId: `req-${picks[0]!.task.id}`,
      succeeded: true,
      text: "t1 done",
      at: AT,
      newId,
    });
    picks = queueDispatch(state, { groupId: "team", managerId: "lead" });
    expect(picks.map(({ agent, task }) => [agent.id, task.queue?.key])).toEqual([["fast", "t3"]]);
    // The manager hears Fast while Slow still works; t4 still waits for whoever is free.
    const wake = inboxTurn(state, "lead", "team");
    expect(wake?.text).toContain("still working: @Slow");
    expect(wake?.text).toContain("Queue: 2 task(s) waiting, in order (1. t3; 2. t4).");
    expect(wake?.text).toContain("Still working on: @Slow:");
  });

  it("follows `to`, `after` and urgent, and the manager's changes", () => {
    const newId = ids();
    const first = queue(
      base(),
      [
        add("later", { after: ["build"] }),
        add("build", { to: ["Slow"] }),
        add("hotfix", { urgent: true }),
        add("bad", { to: ["Nobody"] }),
        add("build"),
      ],
      newId,
    );
    expect(first.notes.map((note) => workspaceMessageText(note))).toEqual([
      "The queue has no member named @Nobody.",
      "The queue already has a task called build.",
    ]);
    let state = first.state;
    expect(queuedTasks(state.tasks, "team").map((task) => task.queue?.key)).toEqual([
      "hotfix",
      "later",
      "build",
      "bad",
    ]);
    // "later" waits for "build"; "build" is for Slow only. Urgent goes first.
    expect(
      queueDispatch(state, { groupId: "team", managerId: "lead" }).map(({ agent, task }) => [
        agent.id,
        task.queue?.key,
      ]),
    ).toEqual([
      ["fast", "hotfix"],
      ["slow", "build"],
    ]);
    // The manager edits, sends one to a member next, and removes one.
    const changed = queue(
      state,
      [
        { kind: "edit", key: "build", to: ["any"], task: "build it all" },
        { kind: "send", key: "bad", to: "Fast" },
        { kind: "remove", key: "hotfix" },
        { kind: "remove", key: "gone" },
      ],
      newId,
    );
    expect(changed.notes.map((note) => workspaceMessageText(note))).toEqual([
      "No task called gone is waiting in the queue.",
    ]);
    state = changed.state;
    const waiting = queuedTasks(state.tasks, "team");
    expect(waiting.map((task) => task.queue?.key)).toEqual(["bad", "later", "build"]);
    expect(waiting.find((task) => task.queue?.key === "build")?.title).toBe("build it all");
    expect(
      queueDispatch(state, { groupId: "team", managerId: "lead" }).map(({ agent, task }) => [
        agent.id,
        task.queue?.key,
      ]),
    ).toEqual([
      ["fast", "bad"],
      ["slow", "build"],
    ]);
  });

  it("sends a task the results of the tasks it waited for", () => {
    const newId = ids();
    let { state } = queue(base(), [add("schema"), add("api", { after: ["schema"] })], newId);
    const schema = queuedTasks(state.tasks, "team")[0]!;
    state = { ...state, tasks: [...takeQueuedTask(state.tasks, schema.id, "fast", AT)] };
    state = work(state, "fast", schema.id, newId).done("Tables: users, posts.");
    const api = queuedTasks(state.tasks, "team")[0]!;
    expect(queuedTaskText(api, state.tasks)).toBe(
      'do api\n\nResult of "schema":\nTables: users, posts.',
    );
  });

  it("does not satisfy an after key with an older completed task's result", () => {
    const newId = ids();
    // Yesterday's build is done.
    let { state } = queue(base(), [add("build")], newId);
    const oldBuild = queuedTasks(state.tasks, "team")[0]!;
    state = { ...state, tasks: [...takeQueuedTask(state.tasks, oldBuild.id, "fast", AT)] };
    state = work(state, "fast", oldBuild.id, newId).done("old build result");

    // Today's build and deploy are queued together; deploy waits for today's build.
    state = queue(state, [add("build"), add("deploy", { after: ["build"] })], newId).state;
    const pending = queuedTasks(state.tasks, "team");
    const build = pending.find((task) => task.queue?.key === "build")!;
    const deploy = pending.find((task) => task.queue?.key === "deploy")!;
    expect(deploy.queue?.afterIds).toEqual([build.id]);

    // Deploy must not go out with yesterday's result; only today's build is dispatched.
    let picks = queueDispatch(state, { groupId: "team", managerId: "lead" });
    expect(picks.map(({ task }) => task.queue?.key)).toEqual(["build"]);
    state = {
      ...state,
      tasks: [...takeQueuedTask(state.tasks, picks[0]!.task.id, picks[0]!.agent.id, AT)],
    };
    state = work(state, picks[0]!.agent.id, picks[0]!.task.id, newId).done("today build result");

    picks = queueDispatch(state, { groupId: "team", managerId: "lead" });
    const dispatched = picks.find(({ task }) => task.queue?.key === "deploy")!;
    const text = queuedTaskText(dispatched.task, state.tasks);
    expect(text).toContain("today build result");
    expect(text).not.toContain("old build result");
  });

  it("applies queue calls from the manager only, and wakes it when the queue is stuck", () => {
    const newId = ids();
    const managerRun = startGroupRequest(base(), {
      groupId: "team",
      agentId: "lead",
      text: "plan",
      requestId: "req-lead",
      at: AT,
      threadId: "t-lead",
      depth: 0,
    });
    const planned = settleGroupRequest(managerRun, {
      requestId: "req-lead",
      succeeded: true,
      text: "Queued.",
      queueOps: [add("a", { to: ["Slow"] }), add("b", { after: ["a"] })],
      at: AT,
      newId,
    });
    expect(queuedTasks(planned.tasks, "team").map((task) => task.queue?.key)).toEqual(["a", "b"]);

    const memberRun = startGroupRequest(base(), {
      groupId: "team",
      agentId: "fast",
      text: "go",
      requestId: "req-fast",
      at: AT,
      threadId: "t-fast",
      depth: 0,
    });
    const refused = settleGroupRequest(memberRun, {
      requestId: "req-fast",
      succeeded: true,
      text: "Queued.",
      queueOps: [add("x")],
      at: AT,
      newId,
    });
    expect(queuedTasks(refused.tasks, "team")).toEqual([]);
    expect(
      (refused.messages.team ?? []).map((message) => workspaceMessageText(message.text)),
    ).toContain("Only the team manager can queue tasks.");

    // "a" fails, so "b" can never start: once the reply is in, the manager hears the queue is stuck.
    const a = queuedTasks(planned.tasks, "team")[0]!;
    const taken = { ...planned, tasks: [...takeQueuedTask(planned.tasks, a.id, "slow", AT)] };
    const started = work(taken, "slow", a.id, newId).started;
    const failed = settleGroupRequest(started, {
      requestId: `req-${a.id}`,
      succeeded: true,
      text: "Could not do it.",
      at: AT,
      newId,
    });
    const marked = {
      ...failed,
      tasks: failed.tasks.map((task) =>
        task.id === a.id ? { ...task, status: "failed" as const } : task,
      ),
    };
    expect(queueDispatch(marked, { groupId: "team", managerId: "lead" })).toEqual([]);
    const wake = inboxTurn(marked, "lead", "team");
    expect(wake?.stillWorking).toBe(false);
    expect(wake?.text).toContain("cards still wait in To do");
    expect(wake?.text).toContain("Waiting on tasks that are not done: b.");
  });

  it("refuses queued work past the hand-off limit, and does not dispatch it", () => {
    const queued = queue(base(), [add("follow")]).state;
    const deep = {
      ...queued,
      tasks: queued.tasks.map((task) => ({ ...task, depth: 3 })),
    };

    expect(queueDispatch(deep, { groupId: "team", managerId: "lead", handoffLimit: 2 })).toEqual(
      [],
    );
    expect(
      queueDispatch(deep, { groupId: "team", managerId: "lead", handoffLimit: 3 }).map(
        ({ task }) => task.queue?.key,
      ),
    ).toEqual(["follow"]);

    const refused = applyQueueOps(base(), {
      groupId: "team",
      managerId: "lead",
      ops: [add("follow")],
      at: AT,
      newId: ids(),
      depth: 3,
      handoffLimit: 2,
    });
    expect(refused.tasks).toEqual([]);
    expect(refused.notes[0]).toMatch(/^Stopped handing out/);
  });
});

describe("when replies to queued tasks wake the manager", () => {
  /** Fast finished a queued task while Slow is still on another, with `left` tasks still waiting. */
  function fastFinished(
    review: boolean,
    left: number,
    failed = false,
    restFor?: string[],
    slowHeld = false,
  ) {
    const newId = ids();
    const keys = ["a", "b", ...Array.from({ length: left }, (_, index) => `rest-${index}`)];
    let { state } = queue(
      base(),
      keys.map((key) =>
        add(key, {
          ...(key === "a" && review ? { review: true } : {}),
          ...(key.startsWith("rest-") && restFor !== undefined ? { to: restFor } : {}),
        }),
      ),
      newId,
    );
    const [a, b] = queuedTasks(state.tasks, "team");
    let tasks = takeQueuedTask(state.tasks, a!.id, "fast", AT);
    tasks = takeQueuedTask(tasks, b!.id, "slow", AT);
    state = { ...state, tasks: [...tasks] };
    state = work(work(state, "fast", a!.id, newId).started, "slow", b!.id, newId).started;
    state = settleGroupRequest(state, {
      requestId: `req-${a!.id}`,
      succeeded: !failed,
      text: "a done",
      at: AT,
      newId,
    });
    if (slowHeld) {
      state = holdInterruptedRequest(state, {
        requestId: `req-${b!.id}`,
        status: "interrupted",
        workSoFar: "",
        worktree: undefined,
        at: AT,
        newId,
      });
    }
    return (involvement: "low" | "balanced" | "high") =>
      managerWakes(state, { requestId: `req-${a!.id}`, managerId: "lead", involvement });
  }

  it("wakes for every reply only when set to high", () => {
    const wakes = fastFinished(false, 3);
    expect(wakes("high")).toBe(true);
    expect(wakes("balanced")).toBe(false);
    expect(wakes("low")).toBe(false);
  });

  it("wakes for a task it asked to review, and a queue about to run dry, when balanced", () => {
    expect(fastFinished(true, 3)("balanced")).toBe(true);
    expect(fastFinished(true, 3)("low")).toBe(false);
    expect(fastFinished(false, 1)("balanced")).toBe(true);
  });

  it("wakes when balanced and the queue has nothing the member that finished may take", () => {
    // Three tasks wait, all for Slow, which is busy: Fast would sit idle without the manager.
    expect(fastFinished(false, 3, false, ["Slow"])("balanced")).toBe(true);
    expect(fastFinished(false, 3, false, ["Slow"])("low")).toBe(false);
    // Work Fast may take still waits: the queue gives it out, the manager stays asleep.
    expect(fastFinished(false, 3, false, ["Fast", "Slow"])("balanced")).toBe(false);
  });

  it("always wakes when the only other run waits for Continue", () => {
    expect(fastFinished(false, 3, false, undefined, true)("low")).toBe(true);
    expect(fastFinished(false, 3, false, undefined, true)("balanced")).toBe(true);
  });

  it("always wakes for a failed task", () => {
    expect(fastFinished(false, 3, true)("low")).toBe(true);
  });
});

describe("one member per task", () => {
  const issue = "card #5: Fix GitHub issue #565: Timeline minimap shows every prompt";
  /** The manager handed the issue to Fast, which is working on it now. */
  function fastOnIssue() {
    const newId = ids();
    const asked = startGroupRequest(base(), {
      groupId: "team",
      agentId: "lead",
      text: "hand out the issues",
      requestId: "req-lead",
      at: AT,
      threadId: "t-lead",
    });
    const handed = settleGroupRequest(asked, {
      requestId: "req-lead",
      succeeded: true,
      text: "Handed out.",
      sends: [{ message: `@Fast: ${issue}` }],
      at: AT,
      newId,
    });
    const task = handed.tasks.find((candidate) => candidate.agentId === "fast")!;
    return { state: work(handed, "fast", task.id, newId).started, newId };
  }

  it("does not queue work a member already does, nor the same work twice", () => {
    const { state, newId } = fastOnIssue();
    const running = queue(state, [add("issue-565-retry", { task: issue, to: ["Fast"] })], newId);
    expect(running.notes.join(" ")).toContain("@Fast is already working on issue-565-retry");
    expect(queuedTasks(running.state.tasks, "team")).toHaveLength(0);
    const twice = queue(base(), [
      add("a", { task: "card #7: Write A" }),
      add("b", { task: "Card #7 write a" }),
    ]);
    expect(twice.notes.join(" ")).toContain("b is the same work as a");
    expect(queuedTasks(twice.state.tasks, "team").map((task) => task.queue?.key)).toEqual(["a"]);
  });

  /** Fast's run on the issue, stopped by the user and held for Continue. */
  function fastStopped() {
    const { state, newId } = fastOnIssue();
    const held = {
      ...state,
      groupRequests: (state.groupRequests ?? []).map((request) =>
        request.agentId === "fast"
          ? { ...request, interrupted: { status: "interrupted", workSoFar: "" } }
          : request,
      ),
    };
    return { state: held, newId };
  }

  it("lets the manager queue again the work of a member the user stopped", () => {
    const { state, newId } = fastStopped();
    const asked = startGroupRequest(state, {
      groupId: "team",
      agentId: "lead",
      text: "one task each",
      requestId: "req-lead-2",
      at: AT,
      threadId: "t-lead",
    });
    const settled = settleGroupRequest(asked, {
      requestId: "req-lead-2",
      succeeded: true,
      text: "Queued.",
      queueOps: [add("issue-565", { task: issue, to: ["Fast"] })],
      at: AT,
      newId,
    });
    const log = (settled.messages.team ?? []).map((message) => workspaceMessageText(message.text));
    expect(log.join(" ")).not.toContain("already working on");
    expect(queuedTasks(settled.tasks, "team").map((task) => task.queue?.key)).toEqual([
      "issue-565",
    ]);
  });

  it("tells the manager a stopped member's task waits for the user, not that it runs", () => {
    const { state } = fastStopped();
    const lead = state.agents.find((agent) => agent.id === "lead")!;
    const turn = sessionTurnText({
      agent: lead,
      group: state.groups[0]!,
      members: state.agents,
      edges: state.edges,
      tasks: state.tasks,
      stoppedTaskIds: stoppedTaskIds(state),
      text: "next",
      firstTurn: false,
    });
    expect(turn.text).toContain("@Fast (stopped, waits for the user to press Continue or Dismiss)");
    expect(turn.text).not.toContain("@Fast (running)");
  });

  it("gives the manager the provider's error when a member's run failed", () => {
    const text = takeoverTurnText({
      stoppedName: "Fast",
      task: issue,
      workSoFar: "",
      failure: {
        class: "provider_error",
        message: "Internal error: Service temporarily unavailable. Please try again later.",
        code: "-32603",
      },
    });
    expect(text).toContain("its provider failed: Internal error: Service temporarily unavailable");
    expect(text).toContain("The provider is overloaded or unavailable right now");
    expect(text).not.toContain("out of quota");
  });

  it("keeps queued work a member is already doing from going to a second member", () => {
    const { state } = fastOnIssue();
    // Queued before Fast took the same issue directly.
    const queued = {
      ...state,
      tasks: [
        ...state.tasks,
        {
          id: "q-1",
          agentId: "lead",
          title: `Continue card #5`,
          status: "queued" as const,
          progress: 0,
          startedAt: AT,
          finishedAt: null,
          result: "",
          assignedBy: "lead",
          depth: 1,
          queue: { groupId: "team", key: "issue-565-retry" },
        },
      ],
    };
    expect(queueDispatch(queued, { groupId: "team", managerId: "lead" })).toEqual([]);
    expect(queueSummary(queued, { groupId: "team", managerId: "lead" })).toContain(
      "issue-565-retry (@Fast is already doing this work",
    );
  });

  it("refuses a hand-off of work another member runs, and the same work twice in one reply", () => {
    const { state, newId } = fastOnIssue();
    const asked = startGroupRequest(state, {
      groupId: "team",
      agentId: "lead",
      text: "replies came in",
      requestId: "req-lead-2",
      at: AT,
      threadId: "t-lead",
      statusWake: true,
    });
    const settled = settleGroupRequest(asked, {
      requestId: "req-lead-2",
      succeeded: true,
      text: "Slow takes #565 too.",
      sends: [{ message: `@Slow: ${issue}. Branch fix/issue-565.` }],
      at: AT,
      newId,
    });
    expect(settled.tasks.filter((task) => task.agentId === "slow")).toHaveLength(0);
    const log = settled.messages.team ?? [];
    expect(
      log.some((message) =>
        workspaceMessageText(message.text).includes("@Fast is already working on"),
      ),
    ).toBe(true);
    // Only a turn that wrote nothing stays out of the chat: this reply is posted.
    expect(log.find((message) => message.text === "Slow takes #565 too.")?.visibility).toBe(
      "group",
    );
  });

  it("posts a wake that hands out work or asks the user something", () => {
    const { state, newId } = fastOnIssue();
    const wake = (requestId: string, text: string, sends = [] as Array<{ message: string }>) =>
      settleGroupRequest(
        startGroupRequest(state, {
          groupId: "team",
          agentId: "lead",
          text: "replies came in",
          requestId,
          at: AT,
          threadId: "t-lead",
          statusWake: true,
        }),
        { requestId, succeeded: true, text, sends, at: AT, newId },
      ).messages.team ?? [];
    const asks = wake("w-1", "Should Slow review it?");
    expect(asks.find((message) => message.text === "Should Slow review it?")?.visibility).toBe(
      "group",
    );
    // A question with no "?" and a report the user needs are posted too.
    const decide = wake("w-3", "Billing is locked; options A, B, C. Cần m quyết.");
    expect(decide.find((message) => message.text.startsWith("Billing"))?.visibility).toBe("group");
    const hands = wake("w-2", "Slow takes the docs.", [{ message: "@Slow: Write the docs" }]);
    expect(hands.find((message) => message.text === "Slow takes the docs.")?.visibility).toBe(
      "group",
    );
  });
});

describe("the user's queue edits", () => {
  it("reorders waiting tasks through the same ops the manager uses", () => {
    const { state } = queue(base(), [add("a"), add("b"), add("c")]);
    const first = applyQueueOps(state, {
      groupId: "team",
      managerId: "lead",
      ops: [{ kind: "reorder", key: "c", before: "a" }],
      at: AT,
      newId: ids(),
      depth: 1,
    });
    expect(queuedTasks(first.tasks, "team").map((task) => task.queue?.key)).toEqual([
      "c",
      "a",
      "b",
    ]);

    const last = applyQueueOps(
      { ...state, tasks: first.tasks },
      {
        groupId: "team",
        managerId: "lead",
        ops: [{ kind: "reorder", key: "c" }],
        at: AT,
        newId: ids(),
        depth: 1,
      },
    );
    expect(queuedTasks(last.tasks, "team").map((task) => task.queue?.key)).toEqual(["a", "b", "c"]);
  });

  it("adds, edits, sends and removes with the manager's QueueOps", () => {
    let { state } = queue(base(), [add("a"), add("b")]);
    state = queue(state, [
      { kind: "edit", key: "b", task: "changed b", urgent: true, to: ["Slow"] },
    ]).state;
    const [urgent, second] = queuedTasks(state.tasks, "team");
    expect(urgent?.queue?.key).toBe("b");
    expect(urgent?.title).toBe("changed b");
    expect(urgent?.queue?.urgent).toBe(true);
    expect(urgent?.queue?.pool).toEqual(["slow"]);
    expect(second?.queue?.key).toBe("a");

    state = queue(state, [{ kind: "send", key: "a", to: "Fast" }]).state;
    expect(queuedTasks(state.tasks, "team").map((task) => task.queue?.key)).toEqual(["a", "b"]);
    expect(queuedTasks(state.tasks, "team")[0]?.queue).toMatchObject({
      next: true,
      pool: ["fast"],
    });

    state = queue(state, [{ kind: "remove", key: "b" }]).state;
    expect(queuedTasks(state.tasks, "team").map((task) => task.queue?.key)).toEqual(["a"]);
  });
});

describe("the manager's final report", () => {
  it("lists every task's result, and merges the members' branches when they used worktrees", () => {
    const newId = ids();
    let { state } = queue(base(), [add("a"), add("b")], newId);
    const [a, b] = queuedTasks(state.tasks, "team");
    let tasks = takeQueuedTask(state.tasks, a!.id, "fast", AT);
    tasks = takeQueuedTask(tasks, b!.id, "slow", AT);
    state = { ...state, tasks: [...tasks] };
    state = work(work(state, "fast", a!.id, newId).started, "slow", b!.id, newId).started;
    for (const [id, text] of [
      [a!.id, "Login works.\nDetails below."],
      [b!.id, "Tests pass on branch qa."],
    ] as const) {
      state = settleGroupRequest(state, {
        requestId: `req-${id}`,
        succeeded: true,
        text,
        at: AT,
        newId,
      });
    }
    const report = inboxTurn(state, "lead", "team", { worktrees: true });
    expect(report?.stillWorking).toBe(false);
    expect(report?.text).toContain(
      "Tasks: 2 done.\n- done a (@Fast): Login works.\n- done b (@Slow): Tests pass on branch qa.",
    );
    // The manager merged 13 branches nobody asked it to merge, settling each conflict with
    // `git checkout --theirs`, which dropped earlier branches' changes.
    expect(report?.text).toContain("Do not merge those branches unless the user asked you to");
    expect(report?.text).toContain("which branch holds each task");
    expect(report?.text).toContain("never settle a conflict by taking one side's whole file");
    const plain = inboxTurn(state, "lead", "team");
    expect(plain?.text).not.toContain("merge");
    expect(plain?.text).toContain("sum up instead of copying them");
  });
});

describe("pool-first team work", () => {
  const manual = (key: string): QueueOp => ({ kind: "add", key, task: `do ${key}` });

  it("keeps a card queued without `to` in To do until someone hands it out", () => {
    const { state } = queue(base(), [manual("plan")]);
    const [card] = queuedTasks(state.tasks, "team");
    expect(card?.queue?.manual).toBe(true);
    expect(queueDispatch(state, { groupId: "team", managerId: "lead" })).toEqual([]);
    expect(queueSummary(state, { groupId: "team", managerId: "lead" })).toContain(
      "plan, waits for you",
    );
    // "any" lets the queue hand it out; `to: []` makes it manual again.
    const any = queue(state, [{ kind: "edit", key: "plan", to: ["any"] }]).state;
    expect(
      queueDispatch(any, { groupId: "team", managerId: "lead" }).map((pick) => pick.agent.id),
    ).toEqual(["fast"]);
    const back = queue(any, [{ kind: "edit", key: "plan", to: [] }]).state;
    expect(queueDispatch(back, { groupId: "team", managerId: "lead" })).toEqual([]);
    // Sending it to a member hands it out.
    const sent = queue(state, [{ kind: "send", key: "plan", to: "Slow" }]).state;
    expect(
      queueDispatch(sent, { groupId: "team", managerId: "lead" }).map((pick) => pick.agent.id),
    ).toEqual(["slow"]);
  });

  it("never gives queued work to a member whose last task the user stopped", () => {
    const { state } = queue(base(), [add("next")]);
    const stopped = {
      ...state,
      tasks: [
        {
          id: "old",
          agentId: "fast",
          title: "half done",
          status: "stopped" as const,
          progress: 0,
          startedAt: AT,
          finishedAt: AT,
          result: "",
          assignedBy: "lead",
        },
        ...state.tasks,
      ],
    };
    expect(
      queueDispatch(stopped, { groupId: "team", managerId: "lead" }).map((pick) => pick.agent.id),
    ).toEqual(["slow"]);
  });

  it("hands a pool card out by `card #N`: the member gets its text, and it leaves the pool", () => {
    const pooled = withTaskCards(
      queue(base(), [{ kind: "add", key: "login", task: "Fix the login form\nKeep the API." }])
        .state,
    );
    const number = queuedTasks(pooled.tasks, "team")[0]?.card;
    expect(number).toBe(1);
    const asked = startGroupRequest(pooled, {
      groupId: "team",
      agentId: "lead",
      text: "hand it out",
      requestId: "req-lead",
      at: AT,
      threadId: "t-lead",
    });
    const handed = withTaskCards(
      settleGroupRequest(asked, {
        requestId: "req-lead",
        succeeded: true,
        text: "Handed out.",
        sends: [{ message: "start with the error text", tasks: [{ card: 1, to: "Fast" }] }],
        at: AT,
        newId: ids(),
      }),
    );
    expect(queuedTasks(handed.tasks, "team")).toEqual([]);
    const task = handed.tasks.find((candidate) => candidate.agentId === "fast");
    expect(task?.card).toBe(1);
    expect(task?.title).toContain("Fix the login form\nKeep the API.");
    expect(task?.title).toContain("start with the error text");
  });
});

describe("handing out and returning cards by number", () => {
  const idsFor = (prefix: string) => {
    let id = 0;
    return () => `${prefix}-${(id += 1)}`;
  };
  const pooled = () =>
    withTaskCards(queue(base(), [{ kind: "add", key: "login", task: "Fix the login form" }]).state);
  const settleLead = (
    state: AgentsWorkspaceState,
    sends: ReadonlyArray<TeamSend>,
    requestId = "req-lead",
  ) =>
    withTaskCards(
      settleGroupRequest(
        startGroupRequest(state, {
          groupId: "team",
          agentId: "lead",
          text: "go",
          requestId,
          at: AT,
          threadId: "t-lead",
        }),
        { requestId, succeeded: true, text: "", sends, at: AT, newId: idsFor(requestId) },
      ),
    );

  it("hands a card out with team_send `tasks`, once, without mentioning the member again", () => {
    const handed = settleLead(pooled(), [
      { message: "@Fast start with the error text", tasks: [{ card: 1, to: "Fast" }] },
    ]);
    expect(queuedTasks(handed.tasks, "team")).toEqual([]);
    const mine = handed.tasks.filter((task) => task.agentId === "fast");
    expect(mine).toHaveLength(1);
    expect(mine[0]?.card).toBe(1);
    expect(mine[0]?.title).toContain("Fix the login form");
    expect(mine[0]?.title).toContain("start with the error text");
    expect(handed.agents.find((agent) => agent.id === "fast")?.pendingReplies ?? []).toEqual([]);
  });

  it("takes a card back to To do, then hands it to another member with the work so far", () => {
    const handed = settleLead(pooled(), [{ message: "go", tasks: [{ card: 1, to: "Fast" }] }]);
    const fastTask = handed.tasks.find((task) => task.agentId === "fast")!;
    // Fast failed on it with some work done.
    const failed = {
      ...handed,
      tasks: handed.tasks.map((task) =>
        task.id === fastTask.id
          ? { ...task, status: "failed" as const, workSoFar: "Found the bug in validate()." }
          : task,
      ),
    };
    const back = returnTeamCards(failed, {
      groupId: "team",
      returns: [{ cards: [1], reason: "Fast keeps failing" }],
      by: "Manager",
      at: AT,
      newId: ids(),
    });
    expect(back.cancels).toEqual([]);
    expect(boardCards(back.state, "team").get(1)?.stage).toBe("todo");
    // Fast is free for other work: a returned card does not hold it as stopped.
    const withMore = queue(back.state, [add("other")]).state;
    expect(
      queueDispatch(withMore, { groupId: "team", managerId: "lead" }).map((pick) => pick.agent.id),
    ).toEqual(["fast"]);
    const again = settleLead(
      back.state,
      [{ message: "take over", tasks: [{ card: 1, to: "Slow" }] }],
      "req-lead-2",
    );
    const slowTask = again.tasks.find((task) => task.agentId === "slow")!;
    expect(slowTask.card).toBe(1);
    expect(slowTask.title).toContain("Fix the login form");
    expect(slowTask.title).toContain("Found the bug in validate().");
    expect(boardCards(again, "team").get(1)?.stage).not.toBe("todo");
  });

  /** Card #1 handed to Fast, whose run is going. */
  const running = () => {
    const handed = settleLead(pooled(), [{ message: "go", tasks: [{ card: 1, to: "Fast" }] }]);
    const task = handed.tasks.find((candidate) => candidate.agentId === "fast")!;
    return { task, state: work(handed, "fast", task.id).started };
  };
  const takeBack = (state: AgentsWorkspaceState, extra: object = {}) => {
    const back = returnTeamCards(state, {
      groupId: "team",
      returns: [{ cards: [1], reason: "wrong member", ...extra }],
      by: "Manager",
      at: AT,
      newId: idsFor("back"),
    });
    return applyTeamCancels(back.state, {
      groupId: "team",
      managerId: "lead",
      cancels: back.cancels,
      at: AT,
      newId: idsFor("cancel"),
    }).state;
  };
  const endRun = (state: AgentsWorkspaceState, taskId: string, succeeded = false) =>
    arriveReturnedCards(
      withTaskCards(
        settleGroupRequest(state, {
          requestId: `req-${taskId}`,
          succeeded,
          text: succeeded ? "All done." : "",
          ...(succeeded ? {} : { workSoFar: "Found the bug.", status: "interrupted" }),
          at: AT,
          newId: idsFor("end"),
        }),
      ),
    );
  const stage = (state: AgentsWorkspaceState) => boardCards(state, "team").get(1)?.stage;

  it("keeps a returned card in Working until its run has ended, then queues it as asked", () => {
    const { task, state } = running();
    const withOther = queue(state, [add("other")], idsFor("other")).state;
    const stopping = arriveReturnedCards(
      takeBack(withOther, { task: "Fix the signup form", to: ["Slow"], position: 1 }),
    );
    expect(stage(stopping)).toBe("working");
    // One line in the chat, not a second one saying the run was cancelled.
    expect(stopping.messages.team?.filter((message) => message.role === "system")).toHaveLength(1);
    expect(queuedTasks(stopping.tasks, "team").map((entry) => entry.queue?.key)).toEqual(["other"]);

    const ended = endRun(stopping, task.id);
    expect(stage(ended)).toBe("todo");
    const [first, second] = queuedTasks(ended.tasks, "team");
    expect(first).toMatchObject({
      card: 1,
      title: "Fix the signup form",
      workSoFar: "Found the bug.",
      supersedes: task.id,
      queue: { pool: ["slow"] },
    });
    expect(second?.queue?.key).toBe("other");
    // Another window ending the same return makes the same card, not a second one.
    expect(endRun(stopping, task.id).tasks.map((entry) => entry.id)).toEqual(
      ended.tasks.map((entry) => entry.id),
    );
    const picks = queueDispatch(ended, { groupId: "team", managerId: "lead" });
    expect(picks.map((pick) => [pick.agent.id, pick.task.id])).toEqual([
      ["slow", first!.id],
      ["fast", second!.id],
    ]);
    expect(queuedTaskText(first!, ended.tasks)).toContain("Found the bug.");
  });

  it("leaves a returned card Done when its member finished before the stop", () => {
    const { task, state } = running();
    const ended = endRun(takeBack(state), task.id, true);
    expect(stage(ended)).toBe("done");
    expect(queuedTasks(ended.tasks, "team")).toEqual([]);
  });

  it("rests a cancelled card in Working until it is taken back or removed", () => {
    const { task, state } = running();
    const cancelled = endRun(
      applyTeamCancels(state, {
        groupId: "team",
        managerId: "lead",
        cancels: [{ members: ["Fast"], reason: "not needed" }],
        at: AT,
        newId: ids(),
      }).state,
      task.id,
    );
    expect(stage(cancelled)).toBe("working");
    expect(queuedTasks(cancelled.tasks, "team")).toEqual([]);
    expect(stage(takeBack(cancelled))).toBe("todo");
    const removed = queue(cancelled, [{ kind: "remove", key: "card #1" }]);
    expect(removed.notes).toEqual([]);
    expect(boardCards(removed.state, "team").has(1)).toBe(false);
  });

  it("removes a finished or stopped card, and one taken back leaves nothing behind", () => {
    const { task, state } = running();
    const remove: ReadonlyArray<QueueOp> = [{ kind: "remove", key: "card #1" }];
    const refused = queue(state, remove);
    expect(refused.state.tasks).toEqual(state.tasks);
    expect(refused.notes).toHaveLength(1);

    for (const ended of [endRun(state, task.id, true), endRun(state, task.id)]) {
      const removed = queue(ended, remove);
      expect(removed.notes).toEqual([]);
      expect(boardTasks(removed.state.tasks)).toEqual([]);
    }

    const returned = endRun(takeBack(state), task.id);
    expect(stage(returned)).toBe("todo");
    const removed = queue(returned, remove);
    expect(removed.notes).toEqual([]);
    expect(boardTasks(removed.state.tasks)).toEqual([]);
  });

  /** Fast stopped on card #1 and the manager's turn that tells it so is running. */
  const toldManager = () => {
    const { task, state } = running();
    return withTaskCards(
      startGroupRequest(endRun(state, task.id), {
        groupId: "team",
        agentId: "lead",
        text: "[@Fast stopped before finishing: it ended its turn without writing anything]",
        requestId: "req-told",
        at: AT,
        threadId: "t-lead",
        hidden: true,
        takeover: true,
        supersedesTaskId: task.id,
      }),
    );
  };
  const settleTold = (state: AgentsWorkspaceState, sends: ReadonlyArray<TeamSend> = []) =>
    withTaskCards(
      settleGroupRequest(state, {
        requestId: "req-told",
        succeeded: true,
        text: "Noted.",
        sends,
        at: AT,
        newId: idsFor("told"),
      }),
    );

  it("takes a stopped card back without stopping the manager that is only told about it", () => {
    const back = returnTeamCards(toldManager(), {
      groupId: "team",
      returns: [{ cards: [1], reason: "" }],
      by: null,
      at: AT,
      newId: idsFor("back"),
    });
    expect(back.cancels).toEqual([]);
    expect(stage(back.state)).toBe("todo");
    expect(stage(settleTold(back.state))).toBe("todo");
  });

  it("removes a stopped card while the manager is only told about it", () => {
    const removed = queue(toldManager(), [{ kind: "remove", key: "card #1" }]);
    expect(removed.notes).toEqual([]);
    const after = settleTold(removed.state);
    expect(boardCards(after, "team").has(1)).toBe(false);
    expect(after.messages.team?.at(-1)?.text).toContain("Noted.");
  });

  it("leaves nothing of a card that was taken back and then removed", () => {
    const back = returnTeamCards(settleTold(toldManager()), {
      groupId: "team",
      returns: [{ cards: [1], reason: "" }],
      by: null,
      at: AT,
      newId: idsFor("back"),
    });
    const removed = queue(back.state, [{ kind: "remove", key: "card #1" }]);
    expect(boardCards(removed.state, "team").has(1)).toBe(false);
  });

  /** The user's message about card #1 to the manager, whose turn on it is running. */
  const askManager = (state: AgentsWorkspaceState, text: string) =>
    withTaskCards(
      startGroupRequest(state, {
        groupId: "team",
        agentId: "lead",
        text,
        requestId: "req-asked",
        at: AT,
        threadId: "t-lead",
      }),
    );
  const settleAsked = (state: AgentsWorkspaceState, queueOps: ReadonlyArray<QueueOp> = []) =>
    withTaskCards(
      settleGroupRequest(state, {
        requestId: "req-asked",
        succeeded: true,
        text: "Did it.",
        queueOps,
        at: AT,
        newId: idsFor("asked"),
      }),
    );
  const stoppedCard = () => {
    const { task, state } = running();
    return endRun(state, task.id);
  };

  it.each([
    ["stopped", stoppedCard],
    ["waiting", pooled],
  ] as const)("removes a %s card when the user names it to the manager", (_name, start) => {
    const asked = askManager(start(), "@Manager remove card #1");
    const after = settleAsked(asked, [{ kind: "remove", key: "card #1" }]);
    expect(boardCards(after, "team").has(1)).toBe(false);
    expect(after.messages.team?.map((message) => message.text).join()).not.toContain("Not removed");
  });

  it.each([
    ["running", () => running().state, ["Fast"], "working"],
    ["stopped", stoppedCard, [], "todo"],
  ] as const)(
    "takes a %s card back from its member when the user names it to the manager",
    (_name, start, stopped, where) => {
      const back = returnTeamCards(askManager(start(), "@Manager take card #1 back from Fast"), {
        groupId: "team",
        returns: [{ cards: [1], reason: "wrong member" }],
        by: "Manager",
        at: AT,
        newId: idsFor("back"),
      });
      expect(back.cancels.flatMap((cancel) => cancel.members)).toEqual(stopped);
      expect(back.state.messages.team?.at(-1)?.text).toContain("card #1 back from @Fast");
      expect(stage(settleAsked(back.state))).toBe(where);
    },
  );

  it("does not remove a card whose run waits for Continue", () => {
    const { task, state } = running();
    const held = holdInterruptedRequest(state, {
      requestId: `req-${task.id}`,
      status: "cancelled",
      workSoFar: "half",
      worktree: undefined,
      at: AT,
      newId: idsFor("held"),
    });
    expect(held.tasks.find((entry) => entry.id === task.id)?.status).toBe("stopped");
    const removed = queue(held, [{ kind: "remove", key: "card #1" }]);
    expect(removed.notes).toHaveLength(1);
    expect(removed.state.tasks).toEqual(held.tasks);
  });

  it.each([
    ["completed", ["plan"], true],
    ["failed", ["login", "plan"], false],
  ] as const)(
    "lets a card go on without the %s card it waited for once that is removed",
    (status, after, goes) => {
      const waiting = queue(base(), [
        add("login"),
        add("plan"),
        add("tests", { after: ["login", "plan"], to: ["Slow"] }),
      ]).state;
      const [login, plan] = queuedTasks(waiting.tasks, "team");
      const ended =
        (id: string | undefined, how: WorkspaceTask["status"]) => (task: WorkspaceTask) =>
          task.id === id ? { ...task, agentId: "fast", status: how, finishedAt: AT } : task;
      const state = withTaskCards({
        ...waiting,
        tasks: waiting.tasks.map(ended(login?.id, status)),
      });
      const removed = queue(state, [{ kind: "remove", key: "card #1" }]).state;
      const left = queuedTasks(removed.tasks, "team").find((task) => task.queue?.key === "tests")!;
      expect(left.queue?.after).toEqual(after);
      expect(left.queue?.afterIds).toHaveLength(after.length);
      // The card it still waits for finishes.
      const tasks = removed.tasks.map(ended(plan?.id, "completed"));
      expect(unblocked(left, tasks)).toBe(goes);
    },
  );

  it("leaves a card with the manager it was handed to", () => {
    const told = toldManager();
    const state = {
      ...told,
      tasks: told.tasks.map((task) =>
        task.agentId === "lead" && task.status === "running"
          ? { ...task, assignedBy: "fast" }
          : task,
      ),
    };
    expect(queue(state, [{ kind: "remove", key: "card #1" }]).notes).toHaveLength(1);
    const back = returnTeamCards(state, {
      groupId: "team",
      returns: [{ cards: [1], reason: "" }],
      by: null,
      at: AT,
      newId: idsFor("back"),
    });
    expect(back.cancels.map((cancel) => cancel.members)).toEqual([["Manager"]]);
  });

  it("hands a stopped card on with its text and the work so far, in that turn or a later one", () => {
    const sends = [{ message: "Go on", tasks: [{ card: 1, to: "Slow" }] }];
    const inTurn = settleTold(toldManager(), sends);
    const later = settleLead(settleTold(toldManager()), sends, "req-later");
    const slow = (state: AgentsWorkspaceState) =>
      state.tasks.find((task) => task.agentId === "slow")?.title;
    expect(slow(inTurn)).toContain("Fix the login form");
    expect(slow(inTurn)).toContain("Found the bug.");
    expect(slow(later)).toContain("Fix the login form");
    expect(slow(later)).toContain("Found the bug.");
  });

  it("takes back the stopped hand-off the board shows, not a later answer about the card", () => {
    const { task, state } = running();
    const stopped = endRun(state, task.id);
    const answer: WorkspaceTask = {
      ...stopped.tasks.find((entry) => entry.id === task.id)!,
      id: "answer",
      status: "completed",
      assignedBy: undefined,
    } as never;
    const withAnswer = { ...stopped, tasks: [...stopped.tasks, answer] };
    expect(boardTasks(withAnswer.tasks).map((entry) => entry.id)).toEqual([task.id]);
    const back = takeBack(withAnswer);
    expect(boardTasks(back.tasks)).toEqual([
      expect.objectContaining({ card: 1, status: "queued" }),
    ]);
  });

  it("hands out a card in the turn that made it, by the number the server answered", () => {
    const view = {
      runs: [],
      messages: [],
      turnItems: [
        {
          runId: "run",
          type: "dynamic_tool",
          toolName: "t3-code.team_queue_add",
          input: {
            tasks: [
              { key: "a", task: "Do A" },
              { key: "b", task: "Do B" },
            ],
          },
          output: [{ type: "text", text: '{"message":"Cards #7 to #8. \\"a\\" is card #7"}' }],
        },
        {
          runId: "run",
          type: "dynamic_tool",
          toolName: "team_queue_move",
          input: { cards: [8], position: 1 },
        },
      ],
    };
    const settle = (state: AgentsWorkspaceState) =>
      withTaskCards(
        settleGroupRequest(
          startGroupRequest(state, {
            groupId: "team",
            agentId: "lead",
            text: "go",
            requestId: "req",
            at: AT,
            threadId: "t-lead",
          }),
          {
            requestId: "req",
            succeeded: true,
            text: "",
            queueOps: runQueueOps(view, "run"),
            sends: [{ message: "start now", tasks: [{ card: 7, to: "Fast" }] }],
            at: AT,
            newId: idsFor("same"),
          },
        ),
      );
    const handed = settle(base());
    expect(handed.tasks.find((task) => task.agentId === "fast")?.title).toContain("card #7: Do A");
    expect(queuedTasks(handed.tasks, "team").map((task) => task.card)).toEqual([8]);

    // The user added card #7 meanwhile: the manager's card gets the next number and still goes out.
    const userCard = queue(base(), [add("mine", { card: 7 })], idsFor("user")).state;
    const clashed = settle(userCard);
    expect(clashed.tasks.find((task) => task.agentId === "fast")?.title).toContain("Do A");
    expect(queuedTasks(clashed.tasks, "team").map((task) => task.queue?.key)).toEqual([
      "b",
      "mine",
    ]);
  });

  it("lets work that waits for a card go on after that card was handed out by number", () => {
    const start = withTaskCards(
      queue(base(), [
        { kind: "add", key: "first", task: "First" },
        add("second", { after: ["first"] }),
      ]).state,
    );
    expect(queueWaits(start, "team").get(queuedTasks(start.tasks, "team")[1]!.id)).toEqual({
      kind: "after",
      tasks: ["#1"],
    });
    const handed = settleLead(start, [{ message: "go", tasks: [{ card: 1, to: "Fast" }] }]);
    const task = handed.tasks.find((candidate) => candidate.agentId === "fast")!;
    const done = work(handed, "fast", task.id).done();
    expect(
      queueDispatch(done, { groupId: "team", managerId: "lead" }).map((pick) => pick.task.card),
    ).toEqual([2]);
  });

  it("shows each hand-off once: as the message to the member, not also as the call's own", () => {
    const shown = (sends: ReadonlyArray<TeamSend>) => {
      const settled = settleLead(base(), sends);
      const sent = settled.tasks
        .filter((task) => task.assignedBy === "lead" && task.agentId !== "lead")
        .reduce(
          (state, task) =>
            startGroupRequest(state, {
              groupId: "team",
              agentId: task.agentId,
              text: task.title,
              requestId: `req-${task.id}`,
              at: AT,
              threadId: `t-${task.agentId}`,
              handoff: { fromAgentId: "lead", taskId: task.id },
            }),
          settled,
        );
      return (sent.messages.team ?? [])
        .filter((message) => message.role === "agent" && isGroupVisibleMessage(message))
        .map((message) => message.text);
    };
    expect(shown([{ message: "@Fast: Fix the login form" }])).toEqual(["@Fast Fix the login form"]);
    // A shared brief is shown with the first hand-off only.
    expect(shown([{ message: "Reply in English.\n@Fast: Do A\n@Slow: Do B" }])).toEqual([
      "@Fast Do A\n\nReply in English.",
      "@Slow Do B",
    ]);
    // A line that reaches nobody keeps the message, so nothing it says is lost.
    expect(shown([{ message: "@Fast: Do A\n@Ghost: Do B" }])).toContain(
      "@Fast: Do A\n@Ghost: Do B",
    );
  });
});

describe("the order of To do", () => {
  const keys = (state: AgentsWorkspaceState) =>
    queuedTasks(state.tasks, "team").map((task) => task.queue?.key);
  const three = () => withTaskCards(queue(base(), [add("a"), add("b"), add("c")]).state);

  it("moves a card to a number or before another, by card number", () => {
    expect(keys(queue(three(), [{ kind: "reorder", key: "card #3", position: 1 }]).state)).toEqual([
      "c",
      "a",
      "b",
    ]);
    expect(keys(queue(three(), [{ kind: "reorder", key: "a", position: 2 }]).state)).toEqual([
      "b",
      "a",
      "c",
    ]);
    expect(keys(queue(three(), [{ kind: "reorder", key: "a", position: 99 }]).state)).toEqual([
      "b",
      "c",
      "a",
    ]);
    expect(
      keys(queue(three(), [{ kind: "reorder", key: "card #3", before: "card #2" }]).state),
    ).toEqual(["a", "c", "b"]);
  });

  it("puts urgent cards on top, where a later move can still go above them", () => {
    const urgent = queue(three(), [{ kind: "edit", key: "c", urgent: true }]).state;
    expect(keys(urgent)).toEqual(["c", "a", "b"]);
    expect(keys(queue(urgent, [{ kind: "reorder", key: "b", position: 1 }]).state)).toEqual([
      "b",
      "c",
      "a",
    ]);
  });

  it("says which busy member a card waits for, and gives out the next card meanwhile", () => {
    const state = queue(base(), [add("for-fast", { to: ["Fast"] }), add("any")]).state;
    const busy = startGroupRequest(state, {
      groupId: "team",
      agentId: "fast",
      text: "something else",
      requestId: "req-busy",
      at: AT,
      threadId: "t-fast",
    });
    const [forFast, any] = queuedTasks(busy.tasks, "team");
    const waits = queueWaits(busy, "team");
    expect(waits.get(forFast!.id)).toEqual({ kind: "busy", names: ["Fast"] });
    expect(waits.has(any!.id)).toBe(false);
    // A team nobody has started since the app opened says so on the cards that could go out.
    expect(queueWaits(busy, "team", true).get(any!.id)).toEqual({ kind: "held" });
    expect(
      queueDispatch(busy, { groupId: "team", managerId: "lead" }).map((pick) => pick.task.id),
    ).toEqual([any!.id]);
  });
});

describe("a member that stopped keeps its own card", () => {
  const at = (minute: number) => `2026-12-22T03:${String(minute).padStart(2, "0")}:00.000Z`;
  const picked = (state: AgentsWorkspaceState) =>
    queueDispatch(state, { groupId: "team", managerId: "lead" }).map(({ agent }) => agent.id);

  /** Fast took a card from the queue and is running it; another card waits. */
  function runningFromQueue() {
    const queued = withTaskCards(
      queue(base(), [add("first", { to: ["Fast"] }), add("second", { to: ["Fast"] })]).state,
    );
    const first = queuedTasks(queued.tasks, "team")[0]!;
    const state = startGroupRequest(
      { ...queued, tasks: takeQueuedTask(queued.tasks, first.id, "fast", at(1)) },
      {
        groupId: "team",
        agentId: "fast",
        text: "do first",
        requestId: "req-first",
        at: at(1),
        threadId: "t-fast",
        handoff: { fromAgentId: "lead", taskId: first.id },
        depth: 1,
      },
    );
    return { state, taskId: first.id, card: first.card! };
  }
  const end = (state: AgentsWorkspaceState, mark: Partial<WorkspaceGroupRequest>) =>
    settleGroupRequest(
      {
        ...state,
        groupRequests: (state.groupRequests ?? []).map((request) => ({ ...request, ...mark })),
      },
      {
        requestId: "req-first",
        succeeded: false,
        status: "interrupted",
        text: "half done",
        at: at(2),
        newId: ids(),
      },
    );

  it("gives no second card to a member the user stopped on a card from the queue", () => {
    const { state, taskId } = runningFromQueue();
    const stopped = end(state, { stopRequested: true });
    expect(stopped.tasks.find((task) => task.id === taskId)?.status).toBe("stopped");
    expect(picked(stopped)).toEqual([]);
  });

  it("gives a member the manager cancelled its next card", () => {
    const { state } = runningFromQueue();
    const cancelled = end(state, {
      stopRequested: true,
      cancelledBy: { agentId: "lead", reason: "" },
    });
    expect(picked(cancelled)).toEqual(["fast"]);
  });

  it("returns a card that came from the queue, which frees its member", () => {
    const { state, taskId, card } = runningFromQueue();
    const { state: back } = returnTeamCards(end(state, { stopRequested: true }), {
      groupId: "team",
      returns: [{ cards: [card], reason: "" }],
      by: null,
      at: at(3),
      newId: ids(),
    });
    expect(back.tasks.find((task) => task.id === taskId)?.returned).toBe(true);
    expect(picked(back)).toEqual(["fast"]);
  });

  it("continues the card the member started last, whatever order the cards were added in", () => {
    const { state, taskId } = runningFromQueue();
    const stopped = end(state, { stopRequested: true });
    const earlier = {
      id: "earlier",
      agentId: "fast",
      title: "done before",
      status: "completed" as const,
      progress: 100,
      startedAt: at(0),
      finishedAt: at(0),
      result: "done",
      assignedBy: "lead",
    };
    expect(resumableTask({ ...stopped, tasks: [...stopped.tasks, earlier] }, "fast")?.id).toBe(
      taskId,
    );
  });

  describe("after a provider error and a model change", () => {
    function failedThenFixed() {
      const { state, taskId, card } = runningFromQueue();
      const failed = settleGroupRequest(state, {
        requestId: "req-first",
        succeeded: false,
        failure: { class: "provider_error", code: "402", message: "Insufficient balance." },
        status: "failed",
        text: "",
        at: at(2),
        newId: ids(),
      });
      const fixed = {
        ...failed,
        agents: failed.agents.map((agent) =>
          agent.id === "fast" ? { ...agent, model: "another-model" } : agent,
        ),
      };
      return { failed, fixed, taskId, card };
    }

    it("goes back to its own card instead of taking a new one", () => {
      const { failed, fixed } = failedThenFixed();
      expect(requestsToRetry(failed, "team", "lead")).toEqual([]);
      expect(requestsToRetry(fixed, "team", "lead").map((request) => request.id)).toEqual([
        "req-first",
      ]);
      expect(picked(fixed)).toEqual([]);
    });

    it("takes new work when someone else has its card", () => {
      const { fixed, card } = failedThenFixed();
      const passedOn = {
        ...fixed,
        tasks: [
          ...fixed.tasks,
          {
            id: "taken-over",
            agentId: "slow",
            title: "the same card",
            status: "running" as const,
            progress: 0,
            startedAt: at(3),
            finishedAt: null,
            result: "",
            assignedBy: "lead",
            card,
          },
        ],
      };
      expect(requestsToRetry(passedOn, "team", "lead")).toEqual([]);
      expect(picked(passedOn)).toEqual(["fast"]);
    });
  });
});
