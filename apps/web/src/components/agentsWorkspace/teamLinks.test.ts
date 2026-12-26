import { cardWork, teamMemberModelKey, teamMessageRef } from "@ortres/shared/teamWork";
import { describe, expect, it } from "vite-plus/test";

import {
  chainAbove,
  handoffTurnText,
  inboxTurn,
  markStopRequested,
  nextStepMembers,
  repliesTurnText,
  reportBackTurn,
  stoppedWorkTakenBy,
  taskAssignments,
  freeMemberNames,
  teamStatusLines,
  takeoverTurnText,
  turnHeading,
  sessionTurnText,
  sessionTurnOutcome,
  settleGroupRequest,
  startGroupRequest,
  withoutTaskBlocks,
  workingMembers,
  workspaceMessageText,
} from "./groupChat";
import { MANAGER_DEFAULTS, managerSettings } from "./managerPackage";
import { failureKey, noReportFailure } from "./stoppedRecovery";
import type { AgentsWorkspaceState, WorkspaceAgent, WorkspaceEdge, WorkspaceGroup } from "./types";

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
const link = (source: string, target: string) =>
  ({
    id: `${source}-${target}`,
    source,
    target,
    kind: "delegation",
    condition: "always",
  }) as WorkspaceEdge;
const team: WorkspaceGroup = {
  id: "team",
  name: "Team",
  color: "#5b8cff",
  leaderId: "lead",
  deputyId: "lead",
  ownerIsUser: true,
  collapsed: false,
};

/** Member "two" is linked to "three" only; "four" is linked to nobody. */
function running(agentId: string, depth = 0): AgentsWorkspaceState {
  return startGroupRequest(
    {
      version: 1,
      projectId: "p",
      agents: [member("lead", "1"), member("two", "2"), member("three", "3"), member("four", "4")],
      groups: [team],
      edges: [link("lead", "two"), link("two", "three")],
      tasks: [],
      messages: { team: [] },
      events: [],
      viewport: { x: 0, y: 0, zoom: 1 },
      updatedAt: AT,
    },
    { groupId: "team", agentId, text: "go", requestId: "req", at: AT, threadId: "t", depth },
  );
}

function ids() {
  let id = 0;
  return () => `id-${(id += 1)}`;
}

const notes = (state: AgentsWorkspaceState) =>
  (state.messages.team ?? [])
    .filter((message) => message.role === "system")
    .map((message) => workspaceMessageText(message.text));

describe("talking along workflow links", () => {
  it("lets a member hand work only to members it is linked to", () => {
    const settled = settleGroupRequest(running("two"), {
      requestId: "req",
      succeeded: true,
      text: "```tasks\n@3: write the tests\n@4: review it\n```",
      at: AT,
      newId: ids(),
    });

    expect(settled.tasks.filter((task) => task.assignedBy === "two")).toEqual([
      expect.objectContaining({ agentId: "three", depth: 1 }),
    ]);
    expect(notes(settled)).toEqual([
      "Not handed out: @2 is not linked to @4 in the team workflow.",
    ]);
  });

  it("stops a chain of hand-offs at the limit and marks the agent waiting", () => {
    const settled = settleGroupRequest(running("two", MANAGER_DEFAULTS.handoffLimit), {
      requestId: "req",
      succeeded: true,
      text: "```tasks\n@3: one more\n```",
      at: AT,
      newId: ids(),
    });

    expect(settled.tasks.some((task) => task.assignedBy === "two")).toBe(false);
    expect(notes(settled)[0]).toMatch(/^Stopped handing out/);
    expect(settled.agents.find((agent) => agent.id === "two")?.status).toBe("waiting");
  });

  it("posts a member's answer as a reply to whoever asked, heard with the asker's next turn", () => {
    const handed = settleGroupRequest(running("two"), {
      requestId: "req",
      succeeded: true,
      text: "Asked @3.\n\n```tasks\n@3: write the tests\n```",
      at: AT,
      newId: ids(),
    });
    const task = handed.tasks.find((candidate) => candidate.assignedBy === "two")!;
    const working = startGroupRequest(handed, {
      groupId: "team",
      agentId: "three",
      text: task.title,
      requestId: "req-3",
      at: AT,
      threadId: "t3",
      handoff: { fromAgentId: "two", taskId: task.id },
      depth: 1,
    });
    const handOff = (working.messages.team ?? []).find((message) => message.id === "req-3");
    expect(handOff).toMatchObject({
      role: "agent",
      senderId: "two",
      recipientId: "three",
      text: "@3 write the tests",
    });
    expect(handOff?.kind).toBeUndefined();

    const done = settleGroupRequest(working, {
      requestId: "req-3",
      succeeded: true,
      text: "Tests written: 4 passing.",
      at: AT,
      newId: ids(),
    });
    const reply = (done.messages.team ?? []).find(
      (message) => message.requestId === "req-3" && message.final,
    );
    expect(reply).toMatchObject({ senderId: "three", recipientId: "two", replyToId: "req-3" });
    expect(reply?.kind).toBeUndefined();
    const asker = done.agents.find((agent) => agent.id === "two")!;
    expect(asker.pendingReplies).toEqual([
      { fromName: "3", text: "Tests written: 4 passing.", messageId: reply!.id },
    ]);
    expect(repliesTurnText(asker.pendingReplies, "next question")).toBe(
      `[Replies to you in the team chat since your last turn]\n\n#${teamMessageRef(reply!.id)} @3:\nTests written: 4 passing.\n\nnext question`,
    );

    // Its next request hears them and clears the inbox.
    const next = startGroupRequest(done, {
      groupId: "team",
      agentId: "two",
      text: "next question",
      requestId: "req-4",
      at: AT,
      threadId: "t",
    });
    expect(next.agents.find((agent) => agent.id === "two")?.pendingReplies).toBeUndefined();
  });

  it("hands a stopped member's work so far to whoever asked it, unless the team turned that off", () => {
    const handed = settleGroupRequest(running("two"), {
      requestId: "req",
      succeeded: true,
      text: "```tasks\n@3: write the tests\n```",
      at: AT,
      newId: ids(),
    });
    const task = handed.tasks.find((candidate) => candidate.assignedBy === "two")!;
    const working = startGroupRequest(handed, {
      groupId: "team",
      agentId: "three",
      text: task.title,
      requestId: "req-3",
      at: AT,
      threadId: "t3",
      handoff: { fromAgentId: "two", taskId: task.id },
      depth: 1,
    });
    const request = { agentId: "three", handoffTaskId: task.id };

    expect(stoppedWorkTakenBy(working, team, request, false)?.id).toBe("two");
    expect(stoppedWorkTakenBy(working, team, request, true)).toBeNull();
    // A member the user paused is left alone; the manager keeps it until Resume.
    const paused = (...ids: ReadonlyArray<string>) => ({
      ...working,
      agents: working.agents.map((member) =>
        ids.includes(member.id) ? { ...member, pausedByUser: true } : member,
      ),
    });
    expect(stoppedWorkTakenBy(paused("two"), team, request, false)?.id).toBe("lead");
    expect(stoppedWorkTakenBy(paused("two", "lead"), team, request, false)?.id).toBe("lead");
    expect(
      stoppedWorkTakenBy(working, { ...team, takeOverStopped: false }, request, false),
    ).toBeNull();
    // Work the user sent straight to a member goes to the manager.
    expect(stoppedWorkTakenBy(working, team, { agentId: "three" }, false)?.id).toBe("lead");
    // The manager stopping has nobody above it.
    expect(stoppedWorkTakenBy(working, team, { agentId: "lead" }, false)).toBeNull();

    const stopped = settleGroupRequest(working, {
      requestId: "req-3",
      succeeded: false,
      text: "Wrote 2 of 4 tests",
      at: AT,
      newId: ids(),
    });
    expect(notes(stopped).some((note) => note.includes("@3 stopped before finishing"))).toBe(true);

    const turn = takeoverTurnText({
      stoppedName: "3",
      task: task.title,
      workSoFar: "  ",
      freeNames: ["2", "4"],
    });
    expect(turn).toContain("Its task:\nwrite the tests");
    expect(turn).toContain("(nothing yet)");
    expect(turn).toContain("Free members you can hand it to: @2, @4.");
    expect(turn).toContain("Do not edit files, run commands, commit or push yourself");
  });

  it("counts a crashed or finished member as free, and says the stopped one can work again (#732)", () => {
    const member = (id: string, status: WorkspaceAgent["status"], extra = {}) =>
      ({ id, name: id, groupId: "team", status, ...extra }) as unknown as WorkspaceAgent;
    const state = {
      agents: [
        member("lead", "completed"),
        member("crashed", "failed"),
        member("done", "completed"),
        member("busy", "running"),
        member("paused", "idle", { pausedByUser: true }),
        member("stopped", "failed"),
        member("other-team", "idle", { groupId: "else" }),
      ],
      groupRequests: [{ id: "r", agentId: "busy", status: "running" }],
      tasks: [],
    } as unknown as Pick<AgentsWorkspaceState, "agents" | "groupRequests" | "tasks">;
    expect(freeMemberNames(state, "team", ["lead", "stopped"])).toEqual(["crashed", "done"]);

    const turn = takeoverTurnText({
      stoppedName: "stopped",
      task: "fix #664",
      workSoFar: "",
      freeNames: ["crashed", "done"],
      failure: {
        class: "provider",
        message: "The provider process exited with code 3221226505.",
        code: null,
      },
    });
    expect(turn).toContain("@stopped is free again");
    expect(turn).toContain("Free members you can hand it to: @crashed, @done.");
  });

  it("fills in the manager's defaults for older teams", () => {
    expect(managerSettings(team)).toEqual(MANAGER_DEFAULTS);
    expect(managerSettings({ ...team, handoffLimit: 0 }).handoffLimit).toBe(
      MANAGER_DEFAULTS.handoffLimit,
    );
  });

  it("uses the team's own hand-off limit", () => {
    const state = running("two", 3);
    const strict = { ...state, groups: [{ ...team, handoffLimit: 3 }] };
    const settled = settleGroupRequest(strict, {
      requestId: "req",
      succeeded: true,
      text: "```tasks\n@3: one more\n```",
      at: AT,
      newId: ids(),
    });
    expect(settled.tasks.some((task) => task.assignedBy === "two")).toBe(false);
  });

  it("refuses queued work past the hand-off limit", () => {
    const settled = settleGroupRequest(running("lead", MANAGER_DEFAULTS.handoffLimit), {
      requestId: "req",
      succeeded: true,
      text: "",
      queueOps: [{ kind: "add", key: "follow", task: "one more" }],
      at: AT,
      newId: ids(),
    });
    expect(settled.tasks.some((task) => task.queue?.key === "follow")).toBe(false);
    expect(notes(settled)[0]).toMatch(/^Stopped handing out/);
  });

  it("does not announce a takeover past the hand-off limit", () => {
    const handed = settleGroupRequest(running("two"), {
      requestId: "req",
      succeeded: true,
      text: "```tasks\n@3: write the tests\n```",
      at: AT,
      newId: ids(),
    });
    const task = handed.tasks.find((candidate) => candidate.assignedBy === "two")!;
    const working = startGroupRequest(handed, {
      groupId: "team",
      agentId: "three",
      text: task.title,
      requestId: "req-3",
      at: AT,
      threadId: "t3",
      handoff: { fromAgentId: "two", taskId: task.id },
      depth: MANAGER_DEFAULTS.handoffLimit,
    });
    const stopped = settleGroupRequest(working, {
      requestId: "req-3",
      succeeded: false,
      text: "Wrote 2 of 4 tests",
      at: AT,
      newId: ids(),
    });
    expect(notes(stopped).some((note) => note.includes("takes over"))).toBe(false);
  });

  it("has each asker report back up the chain once everyone it asked has replied", () => {
    const newId = ids();
    const answer = (
      state: AgentsWorkspaceState,
      requestId: string,
      text: string,
    ): AgentsWorkspaceState =>
      settleGroupRequest(state, { requestId, succeeded: true, text, at: AT, newId });
    const ask = (
      state: AgentsWorkspaceState,
      agentId: string,
      requestId: string,
      fromAgentId: string,
      depth: number,
    ): AgentsWorkspaceState => {
      const task = state.tasks.find(
        (candidate) => candidate.agentId === agentId && candidate.assignedBy === fromAgentId,
      )!;
      return startGroupRequest(state, {
        groupId: "team",
        agentId,
        text: task.title,
        requestId,
        at: AT,
        threadId: `t-${agentId}`,
        handoff: { fromAgentId, taskId: task.id },
        depth,
      });
    };

    // The user asks the manager (1), who asks 2, who asks 3.
    const managerAsked = answer(running("lead"), "req", "```tasks\n@2: write and test it\n```");
    const twoWorking = ask(managerAsked, "two", "req-2", "lead", 1);
    // Nothing to report while 2 is still out.
    expect(reportBackTurn(twoWorking, "req")).toBeNull();
    const twoAsked = answer(twoWorking, "req-2", "```tasks\n@3: write the tests\n```");
    const toManager = twoAsked.tasks.find((task) => task.assignedBy === "lead")!;
    const toThree = twoAsked.tasks.find((task) => task.assignedBy === "two")!;
    expect(toThree.parentTaskId).toBe(toManager.id);
    // 2 only passed the work on: the manager has nothing to hear or report yet.
    expect(twoAsked.agents.find((agent) => agent.id === "lead")?.pendingReplies).toBeUndefined();
    expect(reportBackTurn(twoAsked, "req-2")).toBeNull();

    const threeDone = answer(ask(twoAsked, "three", "req-3", "two", 2), "req-3", "4 tests pass.");
    const twoReports = reportBackTurn(threeDone, "req-3");
    expect(twoReports).toMatchObject({ agentId: "two", continuesTaskId: toManager.id, depth: 1 });
    expect(twoReports?.text).toContain("Tell @1 how it went");

    // 2's report is a reply to the manager, which then reports to the user.
    const reporting = startGroupRequest(threeDone, {
      ...twoReports!,
      requestId: "req-2b",
      at: AT,
      threadId: "t-two",
      hidden: true,
    });
    expect(reporting.agents.find((agent) => agent.id === "two")?.pendingReplies).toBeUndefined();
    const reported = answer(reporting, "req-2b", "Done: written and tested, 4 pass.");
    const reply = (reported.messages.team ?? []).find(
      (message) => message.requestId === "req-2b" && message.final,
    );
    expect(reply).toMatchObject({ senderId: "two", recipientId: "lead" });
    const managerReports = reportBackTurn(reported, "req-2b");
    expect(managerReports).toMatchObject({ agentId: "lead" });
    expect(managerReports?.continuesTaskId).toBeUndefined();
    expect(managerReports?.text).toContain("Tell the user how it went");
  });

  it("wakes the asker on each reply, even while others it asked are still working", () => {
    // From a real run: 3 answered the manager while 2 was still out, and the manager heard
    // nothing until the user wrote again.
    const newId = ids();
    const handed = settleGroupRequest(running("lead"), {
      requestId: "req",
      succeeded: true,
      text: "```tasks\n@2: write it\n@3: test it\n```",
      at: AT,
      newId,
    });
    const start = (state: AgentsWorkspaceState, agentId: string, requestId: string) =>
      startGroupRequest(state, {
        groupId: "team",
        agentId,
        text: "task",
        requestId,
        at: AT,
        threadId: `t-${agentId}`,
        handoff: {
          fromAgentId: "lead",
          taskId: state.tasks.find((task) => task.agentId === agentId)!.id,
        },
        depth: 1,
      });
    const bothWorking = start(start(handed, "two", "req-2"), "three", "req-3");
    const threeDone = settleGroupRequest(bothWorking, {
      requestId: "req-3",
      succeeded: true,
      text: "Which framework?",
      at: AT,
      newId,
    });
    const wake = reportBackTurn(threeDone, "req-3");
    expect(wake).toMatchObject({ agentId: "lead", depth: 0 });
    expect(wake?.continuesTaskId).toBeUndefined();
    expect(wake?.text).toContain("still working: @2");
    // While others still work, the wake can wait for more replies, and may stay out of the chat.
    expect(wake?.stillWorking).toBe(true);
    expect(wake?.text).toContain("end your turn without writing anything");

    // Woken, the manager only hands out more work: its note stays in its session.
    const leadNoting = startGroupRequest(threeDone, {
      groupId: "team",
      agentId: "lead",
      text: wake!.text,
      hidden: true,
      requestId: "req-wake",
      at: AT,
      threadId: "t",
      depth: 1,
    });
    const silent = settleGroupRequest(leadNoting, {
      requestId: "req-wake",
      succeeded: true,
      text: "Waiting on @2.",
      silent: true,
      at: AT,
      newId,
    });
    const note = silent.messages.team!.find((message) => message.text === "Waiting on @2.");
    expect(note?.visibility).toBe("session");

    // A busy agent hears its replies when its run ends instead.
    const leadBusy = startGroupRequest(threeDone, {
      groupId: "team",
      agentId: "lead",
      text: "more",
      requestId: "req-lead",
      at: AT,
      threadId: "t",
      depth: 0,
    });
    const twoDone = settleGroupRequest(leadBusy, {
      requestId: "req-2",
      succeeded: true,
      text: "Written.",
      at: AT,
      newId,
    });
    expect(reportBackTurn(twoDone, "req-2")).toBeNull();
    const leadDone = settleGroupRequest(twoDone, {
      requestId: "req-lead",
      succeeded: true,
      text: "Noted.",
      at: AT,
      newId,
    });
    const missed = inboxTurn(leadDone, "lead", "team");
    expect(missed?.text).toContain("Tell the user how it went");
    // The last reply wakes it right away, to report.
    expect(missed?.stillWorking).toBe(false);
  });

  it("keeps a silent member's answer from whoever asked, but not a stopped one's", () => {
    const newId = ids();
    const handed = settleGroupRequest(running("lead"), {
      requestId: "req",
      succeeded: true,
      text: "```tasks\n@2: write it\n```",
      at: AT,
      newId,
    });
    const working = startGroupRequest(handed, {
      groupId: "team",
      agentId: "two",
      text: "write it",
      requestId: "req-2",
      at: AT,
      threadId: "t-two",
      handoff: { fromAgentId: "lead", taskId: handed.tasks.find((t) => t.agentId === "two")!.id },
      depth: 1,
    });
    const quiet = settleGroupRequest(working, {
      requestId: "req-2",
      succeeded: true,
      text: "thinking out loud",
      silent: true,
      at: AT,
      newId,
    });
    expect(quiet.agents.find((agent) => agent.id === "lead")?.pendingReplies).toBeUndefined();
    const failed = settleGroupRequest(working, {
      requestId: "req-2",
      succeeded: false,
      text: "half done",
      silent: true,
      at: AT,
      newId,
    });
    const shown = failed.messages.team!.find((message) => message.text === "half done");
    expect(shown?.visibility).toBe("group");
  });

  it("stops a member the user stopped, and tells whoever asked it, without a take-over", () => {
    const newId = ids();
    const handed = settleGroupRequest(running("two"), {
      requestId: "req",
      succeeded: true,
      text: "```tasks\n@3: write the tests\n```",
      at: AT,
      newId,
    });
    const task = handed.tasks.find((candidate) => candidate.assignedBy === "two")!;
    const working = startGroupRequest(handed, {
      groupId: "team",
      agentId: "three",
      text: task.title,
      requestId: "req-3",
      at: AT,
      threadId: "t3",
      handoff: { fromAgentId: "two", taskId: task.id },
      depth: 1,
    });
    expect(workingMembers(working, team)).toMatchObject([
      { requestId: "req-3", agent: { id: "three" }, isManager: false, stopping: false },
    ]);

    const stopping = markStopRequested(working, "req-3");
    expect(workingMembers(stopping, team)[0]?.stopping).toBe(true);
    const request = stopping.groupRequests!.find((candidate) => candidate.id === "req-3")!;
    expect(stoppedWorkTakenBy(stopping, team, request, false)).toBeNull();

    const stopped = settleGroupRequest(stopping, {
      requestId: "req-3",
      succeeded: false,
      text: "Wrote 2 of 4 tests",
      at: AT,
      newId,
    });
    expect(notes(stopped)).toContain("You stopped @3; @2 was told.");
    expect(notes(stopped).some((note) => note.includes("takes over"))).toBe(false);
    const asker = stopped.agents.find((agent) => agent.id === "two")!;
    expect(asker.pendingReplies).toEqual([
      {
        fromName: "3",
        text: "[The user stopped this run before it finished; do not restart it unless the user asks]\nWork so far:\nWrote 2 of 4 tests",
      },
    ]);
    expect(workingMembers(stopped, team)).toEqual([]);
  });

  it("tells the manager too when Stop all stops a member another member asked", () => {
    const newId = ids();
    const handed = settleGroupRequest(running("two"), {
      requestId: "req",
      succeeded: true,
      text: "```tasks\n@3: write the tests\n```",
      at: AT,
      newId,
    });
    const task = handed.tasks.find((candidate) => candidate.assignedBy === "two")!;
    const working = startGroupRequest(handed, {
      groupId: "team",
      agentId: "three",
      text: task.title,
      requestId: "req-3",
      at: AT,
      threadId: "t3",
      handoff: { fromAgentId: "two", taskId: task.id },
      depth: 1,
    });
    const stopped = settleGroupRequest(markStopRequested(working, "req-3", { teamStop: true }), {
      requestId: "req-3",
      succeeded: false,
      text: "Wrote 2 of 4 tests",
      at: AT,
      newId,
    });
    const heard = (id: string) =>
      stopped.agents.find((agent) => agent.id === id)?.pendingReplies?.map((reply) => reply.text);
    expect(heard("two")?.[0]).toContain("The user stopped this run");
    expect(heard("lead")).toEqual([
      "[The user stopped this run before it finished; do not restart it unless the user asks]\nWork so far:\nWrote 2 of 4 tests",
    ]);
  });

  it("leaves a session whose worktree could not be made, so the next task starts a new one", () => {
    const failure = {
      class: "validation_error",
      code: "workspace_preparation_failed",
      message: "Workspace preparation failed during provision worktree: git worktree add failed",
    };
    const failed = settleGroupRequest(running("three"), {
      requestId: "req",
      succeeded: false,
      text: "",
      failure,
      at: AT,
      newId: ids(),
    });
    const three = failed.agents.find((agent) => agent.id === "three")!;
    expect(three.threadId).toBeUndefined();
    expect(three.pastSessions?.map((session) => session.threadId)).toEqual(["t"]);

    const otherFailure = settleGroupRequest(running("three"), {
      requestId: "req",
      succeeded: false,
      text: "",
      failure: { ...failure, class: "provider_error", code: "-32603" },
      at: AT,
      newId: ids(),
    });
    expect(otherFailure.agents.find((agent) => agent.id === "three")?.threadId).toBe("t");
  });

  it("stops the manager's own run without telling anyone else", () => {
    const stopped = settleGroupRequest(markStopRequested(running("lead"), "req"), {
      requestId: "req",
      succeeded: false,
      text: "",
      at: AT,
      newId: ids(),
    });
    expect(notes(stopped)).toContain("You stopped @1.");
    expect(stopped.agents.every((agent) => agent.pendingReplies === undefined)).toBe(true);
    // A finished request cannot be stopped.
    expect(markStopRequested(stopped, "req")).toBe(stopped);
  });

  it("keeps a hand-off's details on the lines below it, up to the next hand-off", () => {
    // From a real run: the decisions under the first line were dropped, so the member got
    // "with these 4 decisions:" and nothing else.
    const reply = [
      "Giao tiếp cho 3.",
      "",
      "```tasks",
      "@3: Implement issue #149 với 4 quyết định sau:",
      "",
      "1. **Schema**: dùng JSON hiện tại.",
      "2. **Task store**: `agent_tasks`.",
      "",
      "- @mention trong danh sách vẫn là chi tiết",
      "@4: Review PR #150",
      "```",
    ].join("\n");
    const members = [
      { id: "three", name: "3" },
      { id: "four", name: "4" },
    ];
    expect(taskAssignments(reply, members)).toEqual([
      {
        agentId: "three",
        title:
          "Implement issue #149 với 4 quyết định sau:\n1. **Schema**: dùng JSON hiện tại.\n2. **Task store**: `agent_tasks`.\n\n- @mention trong danh sách vẫn là chi tiết",
      },
      { agentId: "four", title: "Review PR #150" },
    ]);
    // A task line with nothing after the colon takes its details from the lines below.
    expect(taskAssignments("```tasks\n@3:\nwrite the tests\n```", members)).toEqual([
      { agentId: "three", title: "write the tests" },
    ]);
    expect(withoutTaskBlocks(reply)).toBe("Giao tiếp cho 3.");
  });

  it("hands out the @name: lines of team_send, with or without a tasks block", () => {
    const settled = settleGroupRequest(running("lead"), {
      requestId: "req",
      succeeded: true,
      text: "Asked 2.\n\n```tasks\n@3: test it\n```",
      sends: [{ message: "@2: Write it\n\n- keep the schema" }, { message: "@Nobody: lost" }],
      at: AT,
      newId: ids(),
    });
    expect(
      settled.tasks
        .filter((task) => task.assignedBy === "lead")
        .map((task) => [task.agentId, task.title]),
    ).toEqual([
      ["two", "Write it\n\n- keep the schema"],
      ["three", "test it"],
    ]);
    expect(notes(settled).some((note) => note.includes("no team member is named @Nobody"))).toBe(
      true,
    );
  });

  it("hands a member one task per reply and says the rest were not sent", () => {
    const settled = settleGroupRequest(running("lead"), {
      requestId: "req",
      succeeded: true,
      text: "Asked 2 and 3.",
      sends: [
        { message: "@2: Issue #203" },
        { message: "@3: Issue #205" },
        { message: "@2: Issue #204" },
      ],
      at: AT,
      newId: ids(),
    });
    expect(
      settled.tasks
        .filter((task) => task.assignedBy === "lead")
        .map((task) => [task.agentId, task.title]),
    ).toEqual([
      ["two", "Issue #203"],
      ["three", "Issue #205"],
    ]);
    expect(notes(settled).some((note) => note.includes("@2 already got a task"))).toBe(true);
  });

  it("drops hand-off blocks from the text shown in the chat, keeping other code", () => {
    expect(withoutTaskBlocks("Asked @3.\n\n```\n@Kilo Code 3: solve it\n```")).toBe("Asked @3.");
    expect(withoutTaskBlocks("```ts\nconst a = 1;\n```")).toBe("```ts\nconst a = 1;\n```");
  });

  it("tells each agent whom it may hand work to, and to skip small talk", () => {
    const state = running("two");
    const agents = state.agents;
    const turn = (id: string) =>
      sessionTurnText({
        agent: agents.find((agent) => agent.id === id)!,
        group: team,
        members: agents.filter((agent) => agent.id !== id),
        edges: state.edges,
        text: "hi",
        firstTurn: true,
      }).text;

    // A member hears only who it can talk to: the manager, always, and its linked members.
    expect(turn("two")).toContain("You may hand work only to: @1, @3.");
    expect(turn("two")).toContain("Who you can talk to:");
    expect(turn("two")).toContain("- @1 (team manager)");
    expect(turn("two")).not.toContain("- @4");
    expect(turn("two")).not.toContain("```mermaid");
    // Linked to no one, it does the work itself; it is not handed the manager by default.
    expect(turn("four")).toContain("There is no one you can hand work to");
    // The manager sees the whole team and its workflow.
    expect(turn("lead")).toContain("You may hand work to any member.");
    expect(turn("lead")).toContain("- @4");
    expect(turn("lead")).toContain("```mermaid");
    expect(turn("two")).toContain("do not do it yourself in the same reply");
    expect(turn("two")).toContain("No greetings, thanks, acknowledgements or status pings");
  });

  it("tells each member what its contacts do, from their descriptions", () => {
    const state = running("two");
    const agents = state.agents.map((agent) =>
      agent.id === "three"
        ? { ...agent, role: "Tester", description: "Writes and runs the\n  integration tests." }
        : agent.id === "lead"
          ? { ...agent, role: "Lead", description: "lead" }
          : agent,
    );
    const two = agents.find((agent) => agent.id === "two")!;
    const turn = sessionTurnText({
      agent: two,
      group: team,
      members: agents.filter((agent) => agent.id !== "two"),
      edges: state.edges,
      text: "hi",
      firstTurn: true,
    }).text;
    expect(turn).toContain("- @3 (Tester): Writes and runs the integration tests.");
    // Its own description opens its first turn, so it knows what it is there for.
    const three = agents.find((agent) => agent.id === "three")!;
    const own = sessionTurnText({
      agent: three,
      group: team,
      members: agents.filter((agent) => agent.id !== "three"),
      edges: state.edges,
      text: "hi",
      firstTurn: true,
    }).text;
    expect(own).toContain(
      'You are @3, Tester, in the team "Team". Your part: Writes and runs the integration tests.',
    );
    expect(own).toContain("- @3 (Tester) (you)\n");

    // Only a session started in its own worktree hears how to share it.
    expect(own).not.toContain("Your workspace:");
    const inWorktree = sessionTurnText({
      agent: three,
      group: team,
      members: agents.filter((agent) => agent.id !== "three"),
      edges: state.edges,
      text: "hi",
      firstTurn: true,
      worktreeOf: "/repo",
    }).text;
    expect(inWorktree).toContain("Commit your work before you hand it on");
    expect(inWorktree).toContain("Never create another worktree or clone");
    expect(inWorktree).toContain("The app keeps your worktree across tasks");
    expect(inWorktree).not.toContain("git worktree remove");
    const fresh = sessionTurnText({
      agent: three,
      group: team,
      members: agents.filter((agent) => agent.id !== "three"),
      edges: state.edges,
      text: "next task",
      firstTurn: false,
      newWorktree: {
        path: "/wt/t3-abcd1234",
        branch: "t3/abcd1234",
        previousBranch: "t3/abcd0000",
      },
    }).text;
    expect(fresh).toContain("worktree at /wt/t3-abcd1234, on the new branch t3/abcd1234");
    // The new branch starts from the project folder, so the last branch is named for a merge.
    expect(fresh).toContain("its branch t3/abcd0000 stays");
    expect(fresh).toContain("Merge t3/abcd0000 into this branch if the new task builds on");
    const later = sessionTurnText({
      agent: three,
      group: team,
      members: agents.filter((agent) => agent.id !== "three"),
      edges: state.edges,
      text: "next",
      firstTurn: false,
      previousRosterKey: sessionTurnText({
        agent: three,
        group: team,
        members: agents.filter((agent) => agent.id !== "three"),
        edges: state.edges,
        text: "hi",
        firstTurn: true,
      }).rosterKey,
    }).text;
    expect(later).toBe('[You are @3 in the team "Team"]\nnext');
    // A description that only repeats the role adds nothing.
    expect(turn).toContain("- @1 (Lead) (team manager)\n");
  });

  it("follows the workflow, but lets a member take a problem straight up its task's chain", () => {
    const newId = ids();
    const answer = (state: AgentsWorkspaceState, requestId: string, text: string) =>
      settleGroupRequest(state, { requestId, succeeded: true, text, at: AT, newId });
    const ask = (state: AgentsWorkspaceState, agentId: string, requestId: string, from: string) => {
      const task = state.tasks.find((t) => t.agentId === agentId && t.assignedBy === from)!;
      return startGroupRequest(state, {
        groupId: "team",
        agentId,
        text: task.title,
        requestId,
        at: AT,
        threadId: `t-${agentId}`,
        handoff: { fromAgentId: from, taskId: task.id },
        depth: 1,
      });
    };
    const handedBy = (state: AgentsWorkspaceState, from: string) =>
      state.tasks.filter((task) => task.assignedBy === from).map((task) => task.agentId);

    // 4 is linked to no one: it cannot hand work to the manager out of the blue.
    expect(handedBy(answer(running("four"), "req", "```tasks\n@1: help\n```"), "four")).toEqual([]);
    // The manager goes straight to anyone.
    expect(handedBy(answer(running("lead"), "req", "```tasks\n@4: fix it\n```"), "lead")).toEqual([
      "four",
    ]);

    // The manager (1) asks 2, who asks 3. 3 is not linked to 1, but 1 is up its task's chain.
    const twoWorking = ask(
      answer(running("lead"), "req", "```tasks\n@2: build it\n```"),
      "two",
      "req-2",
      "lead",
    );
    const threeWorking = ask(
      answer(twoWorking, "req-2", "```tasks\n@3: test it\n```"),
      "three",
      "req-3",
      "two",
    );
    const toThree = threeWorking.tasks.find((task) => task.agentId === "three")!;
    expect(chainAbove(threeWorking, toThree.id).map((member) => member.name)).toEqual(["2", "1"]);
    const raised = answer(threeWorking, "req-3", "```tasks\n@1: the spec contradicts itself\n```");
    expect(handedBy(raised, "three")).toEqual(["lead"]);
    expect(handoffTurnText("2", "test it", false, ["1"])).toContain(
      "you may go straight to someone further up this task: @1.",
    );
  });

  it("tells a member who leads the team, who manages it, and who is asking", () => {
    const state = running("two");
    const two = state.agents.find((agent) => agent.id === "two")!;
    const first = sessionTurnText({
      agent: two,
      group: team,
      members: state.agents.filter((agent) => agent.id !== "two"),
      edges: state.edges,
      text: handoffTurnText("1", "write the tests", true),
      firstTurn: true,
      heading: turnHeading({ fromName: "1", hidden: false }),
    }).text;

    expect(first).toContain("- the user (team leader, writes in the team chat)");
    expect(first).toContain("- @1 (team manager)");
    expect(first).toContain("only to raise a problem in earlier work");
    expect(first).toContain("Message from @1 in the team chat:");
    expect(first).not.toContain("Message from the user:");
    expect(first).toContain("[@1, the team manager, asked you in the team chat]");
    expect(turnHeading({ fromName: undefined, hidden: false })).toBeUndefined();
  });
});

describe("take-over turns", () => {
  it("marks a scripted take-over request so its turn can be checked", () => {
    const state = startGroupRequest(
      {
        version: 1,
        projectId: "p",
        agents: [member("lead", "1"), member("two", "2")],
        groups: [team],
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
        text: "take over",
        requestId: "req-takeover",
        at: AT,
        threadId: "t",
        takeover: true,
      },
    );
    expect(state.groupRequests?.[0]?.takeover).toBe(true);
  });

  const view = (
    items: ReadonlyArray<{
      readonly type: string;
      readonly status?: string;
      readonly toolName?: string | null;
      readonly input?: unknown;
      readonly title?: string | null;
    }>,
  ) => ({
    runs: [{ id: "run-1", userMessageId: "msg-1", status: "completed" }],
    messages: [{ runId: "run-1", role: "assistant", text: "Done.", streaming: false }],
    turnItems: items.map((item) => ({ runId: "run-1", ...item })),
  });

  it("counts a scripted hand-off as handing the work on", () => {
    const outcome = sessionTurnOutcome(
      view([
        {
          type: "dynamic_tool",
          toolName: "mcp__t3-code__team_send",
          status: "completed",
          input: { message: "@3: finish it" },
        },
      ]),
      "msg-1",
      { takeover: true },
    );
    expect(outcome.kind).toBe("answered");
    if (outcome.kind !== "answered") return;
    expect(outcome.sends).toHaveLength(1);
    expect(outcome.overstepped).toBeUndefined();
  });

  it("counts a scripted queue insertion as handing the work on", () => {
    const outcome = sessionTurnOutcome(
      view([
        {
          type: "dynamic_tool",
          toolName: "t3-code_team_queue_add",
          status: "completed",
          input: { tasks: [{ key: "next", task: "finish it" }] },
        },
      ]),
      "msg-1",
      { takeover: true },
    );
    expect(outcome.kind).toBe("answered");
    if (outcome.kind !== "answered") return;
    expect(outcome.queueOps).toHaveLength(1);
    expect(outcome.overstepped).toBeUndefined();
  });

  it("catches a take-over turn that edits files or commits instead", () => {
    for (const item of [
      { type: "file_change", status: "completed", title: "src/feature.ts" },
      { type: "command_execution", status: "completed", title: "git commit -m fix" },
      { type: "command_execution", status: "completed", title: "git push origin branch" },
    ]) {
      const outcome = sessionTurnOutcome(view([item]), "msg-1", { takeover: true });
      expect(outcome.kind).toBe("answered");
      if (outcome.kind !== "answered") continue;
      expect(outcome.overstepped).toBe(true);
    }
  });

  it("notes a take-over turn that did the work itself", () => {
    const working = running("lead");
    const settled = settleGroupRequest(working, {
      requestId: "req",
      succeeded: true,
      text: "I fixed it myself.",
      at: AT,
      newId: ids(),
      overstepped: true,
    });
    expect(
      notes(settled).some((note) =>
        note.includes("took over a stopped member's work and did it itself"),
      ),
    ).toBe(true);
  });
});

describe("the team's state in a wake (#775)", () => {
  it("lists free members, failed ones with their error, and paused ones", () => {
    const member = (id: string, status: WorkspaceAgent["status"], extra = {}) =>
      ({ id, name: id, groupId: "team", status, ...extra }) as unknown as WorkspaceAgent;
    const state = {
      agents: [
        member("lead", "running"),
        member("busy", "running"),
        member("done", "completed"),
        member("crashed", "failed"),
        member("paused", "idle", { pausedByUser: true }),
      ],
      groupRequests: [
        { id: "r1", agentId: "busy", status: "running", createdAt: "2026-01-01T10:00:00Z" },
        {
          id: "r2",
          agentId: "crashed",
          status: "failed",
          createdAt: "2026-01-01T10:00:00Z",
          lastFailure: "provider_error|-32603|Internal error: request timed out",
        },
      ],
      tasks: [],
    } as unknown as Pick<AgentsWorkspaceState, "agents" | "groupRequests" | "tasks">;
    const lines = teamStatusLines(state, "team", "lead").join("\n");
    expect(lines).toContain("Free now: @done, @crashed.");
    expect(lines).toContain(
      "@crashed (provider_error, code -32603, Internal error: request timed out)",
    );
    expect(lines).toContain("Paused by the user (do not hand them work): @paused.");
    expect(lines).not.toContain("@busy");
  });

  it("writes no wake about replies that counts as work on a card it names", () => {
    const work = (status: string, extra = {}) => ({
      id: status,
      agentId: "dev",
      title: "Fix login",
      status,
      assignedBy: "lead",
      ...extra,
    });
    const waiting = work("queued", { agentId: "lead", queue: { groupId: "team", key: "k" } });
    const wake = (tasks: ReadonlyArray<object>, reply: object = {}) =>
      inboxTurn(
        {
          agents: [
            {
              id: "lead",
              name: "Lead",
              groupId: "team",
              pendingReplies: [{ text: "x", ...reply }],
            },
            { id: "dev", name: "Dev", groupId: "team" },
          ],
          tasks,
          groupRequests: [],
        } as never,
        "lead",
        "team",
      )?.text;
    const failed = { title: "Fix login", assignedBy: "lead" };
    const texts = [
      wake([work("running")]),
      wake([work("completed"), waiting]),
      wake([work("completed")]),
      wake([], { fromName: "Dev", mention: { report: true } }),
      wake([], { fromName: "Dev", mention: {} }),
    ];
    expect(new Set(texts).size).toBe(texts.length);
    expect(texts.map((title) => cardWork([failed, { title: title ?? "" }]))).toEqual(
      texts.map(() => [failed]),
    );
  });

  it("says of a member that wrote nothing what the turn about its card said", () => {
    const dev = { id: "dev", name: "Dev", groupId: "team", status: "failed" };
    const model = { providerInstanceId: "kilo", model: "kilo" };
    const state = {
      agents: [{ ...dev, ...model }],
      groupRequests: [
        {
          id: "r1",
          agentId: "dev",
          status: "failed",
          createdAt: AT,
          failedOn: teamMemberModelKey(model),
          lastFailure: failureKey(noReportFailure("Dev")),
        },
      ],
      tasks: [],
    } as unknown as Pick<AgentsWorkspaceState, "agents" | "groupRequests" | "tasks">;
    const lines = teamStatusLines(state, "team", "lead").join("\n");
    expect(lines).toContain("until you hand them work with team_send: @Dev.");
    expect(lines).not.toContain("changes their model");
  });
});

describe("handing finished work on along the workflow", () => {
  const withReviewer = (): AgentsWorkspaceState => ({
    ...running("lead"),
    agents: [member("lead", "1"), member("two", "2"), member("rev", "Reviewer")],
    edges: [link("lead", "two"), { ...link("two", "lead"), kind: "result" }, link("two", "rev")],
  });

  it("names the linked reviewer as a member's next step, not the manager or whoever asked", () => {
    expect(nextStepMembers(withReviewer(), "two").map((agent) => agent.id)).toEqual(["rev"]);
    expect(nextStepMembers(withReviewer(), "two", ["rev"])).toEqual([]);
    expect(nextStepMembers(withReviewer(), "lead")).toEqual([]);
  });

  it("tells the member to hand its result on to the next step, then report back", () => {
    const text = handoffTurnText("1", "Fix #12", true, [], undefined, ["Reviewer"]);
    expect(text).toContain("the workflow's next step is @Reviewer");
    expect(text).toContain("team_send");
    expect(text).toContain("then reply to @1 with the result only.");
    expect(handoffTurnText("1", "Fix #12", true)).toContain("Reply to @1 with the result only.");
  });
});
