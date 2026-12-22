import { decodeOptions } from "gt-react";
import { describe, expect, it } from "vite-plus/test";

import {
  COMPACTED_STATUS,
  backupInUse,
  continueTurnText,
  failureKey,
  continuesAfterProcessLoss,
  holdInterruptedRequest,
  joinUnfinishedReply,
  recoveryStep,
  releaseBackupModel,
  resumeStoppedRequest,
  sessionLooksTooLong,
  shouldNudgeCutOff,
  shouldNudgeUnfinished,
  unfinishedReason,
  waitsForContinue,
} from "./stoppedRecovery";
import { MANAGER_DEFAULTS } from "./managerPackage";
import { interruptedMembers } from "./groupChat";
import type { AgentsWorkspaceState, WorkspaceAgent, WorkspaceGroup, WorkspaceTask } from "./types";

const AT = "2026-01-01T10:00:00.000Z";
const team: WorkspaceGroup = {
  id: "team",
  name: "Team",
  color: "#5b8cff",
  leaderId: "lead",
  deputyId: "lead",
  ownerIsUser: true,
  collapsed: false,
  retryStopped: 1,
  backupModels: [
    { instanceId: "codex", label: "Codex", model: "gpt-5" },
    { instanceId: "kilo", label: "Kilo", model: "sonnet" },
  ],
};
const worker = {
  id: "three",
  name: "3",
  groupId: "team",
  providerInstanceId: "kilo",
  providerLabel: "Kilo",
  model: "opus",
  threadId: "thread-3",
  sessionRosterKey: "key",
} as unknown as WorkspaceAgent;

function stateWith(request: Partial<NonNullable<AgentsWorkspaceState["groupRequests"]>[number]>) {
  return {
    version: 1,
    projectId: "p",
    agents: [worker],
    groups: [team],
    edges: [],
    tasks: [],
    messages: { team: [] },
    events: [],
    viewport: { x: 0, y: 0, zoom: 1 },
    updatedAt: AT,
    groupRequests: [
      {
        id: "req",
        groupId: "team",
        agentId: "three",
        messageId: "req",
        text: "solve x^2 = 4",
        status: "running",
        createdAt: AT,
        threadId: "thread-3",
        turnMessageId: "turn-1",
        ...request,
      },
    ],
  } as unknown as AgentsWorkspaceState;
}

const ids = () => {
  let next = 0;
  return () => `id-${++next}`;
};

describe("getting a stopped member going again", () => {
  it("continues first, then tries each backup model once, then gives up", () => {
    const step = (request: { attempt?: number; triedModels?: ReadonlyArray<string> }) =>
      recoveryStep({ group: team, agent: worker, request, status: "failed" });

    expect(step({})).toEqual({ kind: "continue" });
    expect(step({ attempt: 1 })).toMatchObject({
      kind: "switch",
      instanceId: "codex",
      model: "gpt-5",
      newSession: true,
    });
    // Same harness, other model: it carries on in the same session.
    expect(step({ attempt: 2, triedModels: ["kilo\u0000opus", "codex\u0000gpt-5"] })).toMatchObject(
      {
        kind: "switch",
        instanceId: "kilo",
        model: "sonnet",
        newSession: false,
      },
    );
    expect(
      step({ attempt: 3, triedModels: ["kilo\u0000opus", "codex\u0000gpt-5", "kilo\u0000sonnet"] }),
    ).toBeNull();
  });

  it("leaves a run the user cancelled alone, and skips continuing when the team turned it off", () => {
    expect(
      recoveryStep({ group: team, agent: worker, request: {}, status: "cancelled" }),
    ).toBeNull();
    expect(
      recoveryStep({
        group: { ...team, retryStopped: 0 },
        agent: worker,
        request: {},
        status: "interrupted",
      }),
    ).toMatchObject({ kind: "switch", instanceId: "codex" });
  });

  it("keeps the request running under a new turn and says so in the chat", () => {
    const continued = resumeStoppedRequest(stateWith({}), {
      requestId: "req",
      step: { kind: "continue" },
      status: "failed",
      at: AT,
      turnMessageId: "turn-2",
      threadId: undefined,
      newId: ids(),
    })!;
    expect(continued.request).toMatchObject({
      status: "running",
      threadId: "thread-3",
      turnMessageId: "turn-2",
      attempt: 1,
    });
    expect(continued.newSession).toBe(false);
    expect(continued.state.messages.team?.[0]?.text).toContain("telling it to continue");

    const moved = resumeStoppedRequest(stateWith({ attempt: 1 }), {
      requestId: "req",
      step: {
        kind: "switch",
        instanceId: "codex",
        label: "Codex",
        model: "gpt-5",
        newSession: true,
      },
      status: "failed",
      at: AT,
      turnMessageId: "turn-3",
      threadId: "thread-new",
      newId: ids(),
    })!;
    expect(moved.newSession).toBe(true);
    expect(moved.agent).toMatchObject({
      providerInstanceId: "codex",
      providerLabel: "Codex",
      model: "gpt-5",
      threadId: "thread-new",
    });
    expect(moved.agent.sessionRosterKey).toBeUndefined();
    expect(moved.request.triedModels).toEqual(["kilo\u0000opus", "codex\u0000gpt-5"]);
    expect(moved.request.backupFrom).toEqual({
      instanceId: "kilo",
      label: "Kilo",
      model: "opus",
      threadId: "thread-3",
    });
    expect(moved.state.messages.team?.[0]?.text).toContain("Codex · gpt-5");
  });

  it("starts the backup model only for this request and returns to its own model when it settles", () => {
    const moved = resumeStoppedRequest(stateWith({ attempt: 1 }), {
      requestId: "req",
      step: {
        kind: "switch",
        instanceId: "codex",
        label: "Codex",
        model: "gpt-5",
        newSession: true,
      },
      status: "failed",
      at: AT,
      turnMessageId: "turn-3",
      threadId: "thread-new",
      newId: ids(),
    })!;
    const restored = releaseBackupModel(moved.agent, moved.request, AT);
    expect(restored).toMatchObject({
      providerInstanceId: "kilo",
      providerLabel: "Kilo",
      model: "opus",
      threadId: "thread-3",
    });
    // The session the backup ran in is kept as a past one; its own session is current again.
    expect(restored.pastSessions?.map((session) => session.threadId)).toEqual(["thread-new"]);
    expect(restored.sessionRosterKey).toBeUndefined();
    // The request is settled, so no badge shows a backup.
    expect(backupInUse({ ...moved.state, agents: [restored] }, "three")).toBeNull();
  });

  it("keeps a model the user picked after the switch", () => {
    const moved = resumeStoppedRequest(stateWith({ attempt: 1 }), {
      requestId: "req",
      step: {
        kind: "switch",
        instanceId: "codex",
        label: "Codex",
        model: "gpt-5",
        newSession: false,
      },
      status: "failed",
      at: AT,
      turnMessageId: "turn-3",
      threadId: undefined,
      newId: ids(),
    })!;
    const picked = { ...moved.agent, providerInstanceId: "kilo", model: "haiku" };
    expect(releaseBackupModel(picked, moved.request, AT)).toBe(picked);
  });

  it("shows the backup a running request keeps the member on", () => {
    const moved = resumeStoppedRequest(stateWith({ attempt: 1 }), {
      requestId: "req",
      step: {
        kind: "switch",
        instanceId: "codex",
        label: "Codex",
        model: "gpt-5",
        newSession: false,
      },
      status: "failed",
      at: AT,
      turnMessageId: "turn-3",
      threadId: undefined,
      newId: ids(),
    })!;
    expect(backupInUse(moved.state, "three")).toEqual({
      backup: { label: "Codex", model: "gpt-5" },
      original: { label: "Kilo", model: "opus" },
    });
    // A model the user picked is not a backup, so nothing is shown for it.
    const picked = {
      ...moved.state,
      agents: moved.state.agents.map((agent) => ({ ...agent, model: "haiku" })),
    };
    expect(backupInUse(picked, "three")).toBeNull();
  });

  it("tells a new session the task and what was done so far", () => {
    expect(
      continueTurnText({ status: "failed", task: "t", workSoFar: "", newSession: false }),
    ).toContain("Continue where you left off");
    const fresh = continueTurnText({
      status: "failed",
      task: "solve x^2 = 4",
      workSoFar: "x = 2 so far",
      newSession: true,
    });
    expect(fresh).toContain("The task:\nsolve x^2 = 4");
    expect(fresh).toContain("What was done so far:\nx = 2 so far");
  });
});

describe("a member that finished its turn with the task unfinished", () => {
  const task =
    "Implement GitHub issue #210 using git worktree. After completion, add, commit and push to remote branch named 'fix/issue-210'.";

  it("sees a turn an unstable provider cut off", () => {
    // From real runs: the whole answer was the first progress note, or tool-call text never run.
    expect(unfinishedReason({ task, reply: "I'll explore the relevant source files first." })).toBe(
      "cut off",
    );
    expect(
      unfinishedReason({
        task,
        reply:
          "Fix restored. Running the repo's changed-files check before committing. <parameter=think>",
      }),
    ).toBe("cut off");
    expect(unfinishedReason({ task, reply: "   " })).toBe("cut off");
  });

  it("sees a task that asked for a push the reply never mentions", () => {
    expect(unfinishedReason({ task, reply: "Implemented issue #210; the tests pass." })).toBe(
      "not pushed",
    );
    expect(
      unfinishedReason({
        task,
        reply: "Implemented issue #210 and pushed `fix/issue-210` at `bd0d162b`.",
      }),
    ).toBeNull();
    expect(unfinishedReason({ task: "Review PR #12.", reply: "Looks good, two nits." })).toBeNull();
  });

  it("does not ask to push when the reply says there was nothing new to push", () => {
    expect(
      unfinishedReason({
        task,
        reply: "Reran only the failed Ubuntu check; head unchanged at `9e8fb33`, CI now 3/3 green.",
      }),
    ).toBeNull();
    expect(
      unfinishedReason({ task, reply: "No new changes to commit; the branch is clean." }),
    ).toBeNull();
  });

  it("keeps the reply it held back and sends it with the one that finished the push", () => {
    const continued = resumeStoppedRequest(stateWith({}), {
      requestId: "req",
      step: { kind: "continue" },
      status: "not pushed",
      at: AT,
      turnMessageId: "turn-2",
      threadId: undefined,
      workSoFar: "Root cause: rustfmt drift. CI 3/3 green.",
      newId: ids(),
    })!;
    expect(continued.request.unfinishedReply).toBe("Root cause: rustfmt drift. CI 3/3 green.");
    expect(
      joinUnfinishedReply(continued.request.unfinishedReply, "Pushed `fix/x` at `30e81ed`."),
    ).toBe("Root cause: rustfmt drift. CI 3/3 green.\n\nPushed `fix/x` at `30e81ed`.");

    const failed = resumeStoppedRequest(stateWith({}), {
      requestId: "req",
      step: { kind: "continue" },
      status: "failed",
      at: AT,
      turnMessageId: "turn-2",
      threadId: undefined,
      workSoFar: "half done",
      newId: ids(),
    })!;
    expect(failed.request.unfinishedReply).toBeUndefined();
  });

  it("nudges handed-out tasks as often as the team's continue setting, not after a switch or a stop", () => {
    // The default team continues once.
    expect(shouldNudgeUnfinished(team, { handoffTaskId: "t1" })).toBe(true);
    expect(shouldNudgeUnfinished(team, { handoffTaskId: "t1", attempt: 1 })).toBe(false);
    const twice = { ...team, retryStopped: 2 };
    expect(shouldNudgeUnfinished(twice, { handoffTaskId: "t1", attempt: 1 })).toBe(true);
    expect(shouldNudgeUnfinished(twice, { handoffTaskId: "t1", attempt: 2 })).toBe(false);
    expect(shouldNudgeUnfinished({ ...team, retryStopped: 0 }, { handoffTaskId: "t1" })).toBe(
      false,
    );
    expect(shouldNudgeUnfinished(team, {})).toBe(false);
    expect(shouldNudgeUnfinished(team, { handoffTaskId: "t1", stopRequested: true })).toBe(false);
    expect(shouldNudgeUnfinished(team, { handoffTaskId: "t1", triedModels: ["a"] })).toBe(false);
  });

  it("nudges cut-off manager turns by default when retryStopped >= 1", () => {
    expect(MANAGER_DEFAULTS.retryStopped).toBe(1);
    const { retryStopped: _omit, ...defaultTeam } = team;
    expect(shouldNudgeCutOff(defaultTeam, {})).toBe(true);
    expect(shouldNudgeCutOff(defaultTeam, { attempt: 1 })).toBe(false);
    expect(shouldNudgeCutOff(defaultTeam, { stopRequested: true })).toBe(false);
    expect(shouldNudgeCutOff(defaultTeam, { triedModels: ["a"] })).toBe(false);
  });

  it("tells a member that did not push to commit and push", () => {
    const text = continueTurnText({ status: "not pushed", task, workSoFar: "", newSession: false });
    expect(text).toContain("commit them and push");
  });
});

describe("a member whose session grew too long for its model", () => {
  const zenmux = (id: string) => ({
    class: "provider_error",
    message: `Internal error: Server encountered an unexpected error. (request_id: ${id})`,
    code: "-32603",
  });

  it("sees a provider that says so, and the same error coming back after a continue", () => {
    expect(
      sessionLooksTooLong(
        {
          class: "provider_error",
          message: "This model's maximum context length is 128000 tokens",
          code: null,
        },
        {},
      ),
    ).toBe(true);
    expect(sessionLooksTooLong(zenmux("a"), {})).toBe(false);
    expect(sessionLooksTooLong(zenmux("b"), { lastFailure: failureKey(zenmux("a")) })).toBe(true);
    expect(
      sessionLooksTooLong({ class: "usage_limit", message: "context limit", code: null }, {}),
    ).toBe(false);
  });

  it("does not blame the session's length for a repeated error that names its cause", () => {
    const named = {
      class: "provider_error",
      message: "Internal error: Model deepseek-v4.1-flash is not enabled for this key",
      code: "-32603",
    };
    const step = (request: Parameters<typeof recoveryStep>[0]["request"]) =>
      recoveryStep({
        group: { ...team, backupModels: [] },
        agent: worker,
        request: { lastFailure: failureKey(named), ...request },
        status: "failed",
        failure: named,
      });
    expect(step({ attempt: 0 })).toEqual({ kind: "continue" });
    expect(step({ attempt: 99 })).toBeNull();
  });

  it("keeps the session of a member whose account has no balance", () => {
    const broke = (id: string) => ({
      class: "provider_error",
      message: `Internal error: Insufficient balance. (request id: ${id})`,
      code: "-32603",
    });
    const step = (group: WorkspaceGroup) =>
      recoveryStep({
        group,
        agent: worker,
        request: { attempt: 1, lastFailure: failureKey(broke("a")) },
        status: "failed",
        failure: broke("b"),
      });
    // Only another account helps; without a backup the manager hears why it stopped.
    expect(step(team)).toMatchObject({ kind: "switch", instanceId: "codex" });
    expect(step({ ...team, backupModels: [] })).toBeNull();
  });

  it("compacts once, then moves to a new session, then falls back to the usual steps", () => {
    const failure = zenmux("c");
    const step = (request: Parameters<typeof recoveryStep>[0]["request"]) =>
      recoveryStep({
        group: { ...team, backupModels: [] },
        agent: worker,
        request,
        status: "failed",
        failure,
      });
    // The first generic failure is continued; the repeat compacts.
    expect(step({})).toEqual({ kind: "continue" });
    expect(step({ attempt: 1, lastFailure: failureKey(zenmux("x")) })).toEqual({ kind: "compact" });
    expect(step({ attempt: 1, lastFailure: failureKey(failure), compaction: "done" })).toEqual({
      kind: "fresh",
    });
    expect(
      step({
        attempt: 2,
        lastFailure: failureKey(failure),
        compaction: "done",
        freshSession: true,
      }),
    ).toBeNull();
  });

  it("keeps the session a fresh start leaves as a past one, but not one it continues in", () => {
    const resume = (kind: "fresh" | "continue") =>
      resumeStoppedRequest(stateWith({ text: "Fix the parser" }), {
        requestId: "req",
        step: { kind },
        status: "failed",
        at: AT,
        turnMessageId: "turn-2",
        threadId: "thread-new",
        newId: () => "note",
      });
    expect(resume("fresh")?.agent).toMatchObject({
      threadId: "thread-new",
      pastSessions: [{ threadId: "thread-3", task: "Fix the parser", endedAt: AT }],
    });
    expect(resume("continue")?.agent.pastSessions).toBeUndefined();
  });

  it("compacts a provider error once before giving up when continuing is off", () => {
    const step = recoveryStep({
      group: { ...team, retryStopped: 0, backupModels: [] },
      agent: worker,
      request: {},
      status: "failed",
      failure: zenmux("d"),
    });
    expect(step).toEqual({ kind: "compact" });
  });

  it("keeps the work so far while compacting, then continues and starts fresh with it", () => {
    const compacting = resumeStoppedRequest(stateWith({ attempt: 1 }), {
      requestId: "req",
      step: { kind: "compact" },
      status: "failed",
      at: AT,
      turnMessageId: "turn-2",
      threadId: undefined,
      failure: zenmux("e"),
      workSoFar: "read the parser",
      newId: ids(),
    });
    expect(compacting?.request).toMatchObject({
      threadId: "thread-3",
      turnMessageId: "turn-2",
      attempt: 1,
      compaction: "running",
      stoppedWork: "read the parser",
      lastFailure: failureKey(zenmux("e")),
    });
    expect(compacting?.state.messages.team?.at(-1)?.text).toContain("compacting the session");

    const continued = resumeStoppedRequest(compacting!.state, {
      requestId: "req",
      step: { kind: "continue" },
      status: COMPACTED_STATUS,
      at: AT,
      turnMessageId: "turn-3",
      threadId: undefined,
      newId: ids(),
    });
    expect(continued?.request.compaction).toBe("done");
    expect(continued?.request.stoppedWork).toBeUndefined();
    expect(continued?.state.messages.team?.at(-1)?.text).toContain(
      "@3's session is compacted; telling it to continue.",
    );

    const fresh = resumeStoppedRequest(compacting!.state, {
      requestId: "req",
      step: { kind: "fresh" },
      status: "failed",
      at: AT,
      turnMessageId: "turn-3",
      threadId: "thread-new",
      newId: ids(),
    });
    expect(fresh?.newSession).toBe(true);
    expect(fresh?.request).toMatchObject({ threadId: "thread-new", freshSession: true });
    expect(fresh?.agent).toMatchObject({ threadId: "thread-new", model: "opus" });
    expect(fresh?.agent.sessionRosterKey).toBeUndefined();
  });

  it("tells a compacted session to carry on", () => {
    expect(
      continueTurnText({ status: COMPACTED_STATUS, task: "t", workSoFar: "", newSession: false }),
    ).toContain("compacted because it grew too long");
  });
});

describe("a member the user stopped", () => {
  it("waits for Continue or Dismiss instead of ending", () => {
    const held = holdInterruptedRequest(stateWith({ stopRequested: true }), {
      requestId: "req",
      status: "interrupted",
      workSoFar: "x = 2",
      worktree: undefined,
      at: AT,
      newId: ids(),
    });
    expect(held.groupRequests?.[0]).toMatchObject({
      status: "running",
      interrupted: { status: "interrupted", workSoFar: "x = 2" },
    });
    expect(held.groupRequests?.[0]?.stopRequested).toBeUndefined();
    expect(interruptedMembers(held, team).map((member) => member.requestId)).toEqual(["req"]);
  });

  it("tells the manager at once, so it does not count on the stopped member", () => {
    const lead = { ...worker, id: "lead", name: "Lead" } as WorkspaceAgent;
    const base = stateWith({ stopRequested: true });
    const held = holdInterruptedRequest(
      { ...base, agents: [...base.agents, lead] },
      {
        requestId: "req",
        status: "interrupted",
        workSoFar: "x = 2",
        worktree: undefined,
        at: AT,
        newId: ids(),
      },
    );
    const told = held.agents.find((agent) => agent.id === "lead");
    expect(told?.pendingReplies).toHaveLength(1);
    expect(told?.pendingReplies?.[0]?.fromName).toBe("3");
    expect(told?.pendingReplies?.[0]?.text).toContain("The user stopped this run");
    expect(told?.pendingReplies?.[0]?.text).toContain("x = 2");
    expect(held.groupRequests?.[0]?.interrupted?.toldManager).toBe(true);
    const note = decodeOptions(held.messages.team?.at(-1)?.text ?? "") as {
      manager?: string;
    } | null;
    expect(note?.manager).toBe("Lead");
  });

  it("shows its task as stopped while it waits, and running again after Continue", () => {
    const task: WorkspaceTask = {
      id: "t1",
      agentId: "three",
      title: "Solve x^2 = 4",
      status: "running",
      progress: 0,
      startedAt: AT,
      finishedAt: null,
      result: "",
      assignedBy: "lead",
    };
    const base: AgentsWorkspaceState = {
      ...stateWith({ stopRequested: true, handoffTaskId: "t1" }),
      tasks: [task],
    };
    const held = holdInterruptedRequest(base, {
      requestId: "req",
      status: "interrupted",
      workSoFar: "x = 2",
      worktree: undefined,
      at: AT,
      newId: ids(),
    });
    // A held run's task is stopped, so the Tasks tab does not count it as active.
    expect(held.tasks[0]).toMatchObject({
      status: "stopped",
      workSoFar: "x = 2",
      finishedAt: AT,
      result: "",
    });

    const continued = resumeStoppedRequest(held, {
      requestId: "req",
      step: { kind: "continue" },
      status: "interrupted",
      at: AT,
      turnMessageId: "turn-2",
      threadId: undefined,
      byUser: true,
      newId: ids(),
    })!;
    expect(continued.state.tasks[0]).toMatchObject({ status: "running", finishedAt: null });
    expect(continued.state.tasks[0]?.workSoFar).toBeUndefined();
  });

  it("does not tell the manager when the app, not the user, cut the run short", () => {
    const lead = { ...worker, id: "lead", name: "Lead" } as WorkspaceAgent;
    const base = stateWith({});
    const held = holdInterruptedRequest(
      { ...base, agents: [...base.agents, lead] },
      {
        requestId: "req",
        status: "interrupted",
        workSoFar: "",
        worktree: undefined,
        at: AT,
        newId: ids(),
      },
    );
    expect(held.agents.find((agent) => agent.id === "lead")?.pendingReplies).toBeUndefined();
    expect(held.groupRequests?.[0]?.interrupted?.toldManager).toBeUndefined();
  });
});

describe("a member run the app or its process cut short", () => {
  it("waits for Continue when cancelled or interrupted without a provider failure", () => {
    expect(waitsForContinue("cancelled", undefined)).toBe(true);
    expect(waitsForContinue("interrupted", undefined)).toBe(true);
    expect(
      waitsForContinue("cancelled", { class: "provider_error", message: "boom", code: null }),
    ).toBe(false);
    expect(waitsForContinue("failed", undefined)).toBe(false);
  });

  it("continues by itself when the server died under it, until it keeps happening", () => {
    const run = { processLost: true, heldTeam: false, request: {}, group: team };
    expect(continuesAfterProcessLoss(run)).toBe(true);
    expect(continuesAfterProcessLoss({ ...run, processLost: false })).toBe(false);
    expect(continuesAfterProcessLoss({ ...run, heldTeam: true })).toBe(false);
    expect(continuesAfterProcessLoss({ ...run, request: { stopRequested: true } })).toBe(false);
    expect(
      continuesAfterProcessLoss({ ...run, group: { ...team, retryStopped: 0 } as WorkspaceGroup }),
    ).toBe(false);

    let state = stateWith({});
    let continues = 0;
    while (continuesAfterProcessLoss({ ...run, request: state.groupRequests![0]! })) {
      state = resumeStoppedRequest(state, {
        requestId: "req",
        step: { kind: "continue" },
        status: "cancelled",
        at: AT,
        turnMessageId: `turn-${++continues}`,
        threadId: undefined,
        processLost: true,
        newId: ids(),
      })!.state;
    }
    expect(continues).toBe(5);
    // The member did not fail, so its own tries are all left.
    expect(state.groupRequests![0]!.attempt).toBe(0);
  });

  it("lists a member once, however many of its requests wait, with one note", () => {
    const base = stateWith({});
    const second = { ...base.groupRequests![0]!, id: "req-2", messageId: "req-2" };
    let state: AgentsWorkspaceState = { ...base, groupRequests: [...base.groupRequests!, second] };
    const newId = ids();
    for (const requestId of ["req", "req-2"]) {
      state = holdInterruptedRequest(state, {
        requestId,
        status: "cancelled",
        workSoFar: "",
        worktree: undefined,
        at: AT,
        newId,
      });
    }
    expect(interruptedMembers(state, team)).toEqual([
      { requestId: "req-2", requestIds: ["req", "req-2"], agent: worker },
    ]);
    expect(state.messages.team).toHaveLength(1);
  });
});

describe("a member whose provider refused the request at its gateway", () => {
  const blocked = {
    class: "provider_error",
    message:
      "Internal error: Forbidden: request was blocked by a gateway or proxy. You may not have permission to access this resource",
    code: "-32603",
  };

  it("moves straight to a backup model instead of continuing or compacting", () => {
    expect(
      recoveryStep({ group: team, agent: worker, request: {}, status: "failed", failure: blocked }),
    ).toMatchObject({ kind: "switch", instanceId: "codex", model: "gpt-5" });
    // Even when the same block came back: it is the network, not a session grown too long.
    expect(
      recoveryStep({
        group: team,
        agent: worker,
        request: { lastFailure: failureKey(blocked) },
        status: "failed",
        failure: blocked,
      }),
    ).toMatchObject({ kind: "switch" });
  });

  it("treats a broken connection the same way", () => {
    const tls = {
      class: "provider_error",
      message: "Internal error: self signed certificate in certificate chain",
      code: "-32603",
    };
    expect(
      recoveryStep({
        group: team,
        agent: worker,
        request: { lastFailure: failureKey(tls) },
        status: "failed",
        failure: tls,
      }),
    ).toMatchObject({ kind: "switch", instanceId: "codex" });
  });

  it("waits and tries again when the team has no backup left, then gives up", () => {
    const noBackups: WorkspaceGroup = { ...team, backupModels: [] };
    const step = (attempt: number) =>
      recoveryStep({
        group: noBackups,
        agent: worker,
        request: { attempt },
        status: "failed",
        failure: blocked,
      });
    expect(step(0)).toEqual({ kind: "continue", waitMs: 20_000 });
    expect(step(99)).toBeNull();
  });
});
