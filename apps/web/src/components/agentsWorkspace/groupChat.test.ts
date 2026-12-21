import { describe, expect, it, vi } from "vite-plus/test";

import { msg } from "gt-react";
import { memberHasWorkOut } from "@ortres/shared/teamWork";

import {
  completeTeamTask,
  dispatchEarlyHandoffs,
  failedRequestForAgent,
  finalizeGroupRequests,
  handoffCalls,
  inboxTurn,
  isAgentBusy,
  isGroupVisibleMessage,
  isOrphanedRunningRequest,
  latestSessionStep,
  markStopRequested,
  ORPHANED_REQUEST_GRACE_MS,
  startingRequestIds,
  preparedTurn,
  providerChangedForSession,
  providerSwitchSummary,
  RECOVERY_STOP_REASON,
  retireOrphanedRequest,
  sessionTurnOutcome,
  repliesBlock,
  sessionTurnText,
  settleGroupRequest,
  standaloneTurnText,
  startGroupRequest,
  taskAssignments,
  taskHeadline,
  undispatchedHandoffs,
  undispatchedRefused,
  TEAM_SILENT_STOP_REASON,
  teamChatStopReason,
  WORK_AFTER_HANDOFF_STOP_REASON,
  workspaceMessageText,
  type SessionTurnView,
  handoffRefusalReason,
} from "./groupChat";
import { deputyInstructions } from "./deputyPolicy";
import { shownAgentStatus } from "./heldRuns";
import { teamStatus } from "./workspaceChat";
import { orchestrationTick } from "./orchestration";
import type { AgentsWorkspaceState, WorkspaceAgent, WorkspaceGroup } from "./types";
import { parseWorkspaceState } from "./workspaceData";

const AT = "2026-01-01T10:00:00.000Z";
const LATER = "2026-01-01T10:00:05.000Z";

function agent(): WorkspaceAgent {
  return {
    id: "backend",
    name: "Backend",
    groupId: "team",
    status: "idle",
    progress: 0,
    currentTask: "No active task",
    parentId: null,
  } as unknown as WorkspaceAgent;
}

function group(): WorkspaceGroup {
  return {
    id: "team",
    name: "Team",
    color: "#5b8cff",
    leaderId: "backend",
    deputyId: "backend",
    collapsed: false,
  };
}

function state(): AgentsWorkspaceState {
  return {
    version: 1,
    projectId: "project",
    agents: [agent()],
    groups: [group()],
    edges: [],
    tasks: [],
    messages: { team: [] },
    events: [],
    viewport: { x: 0, y: 0, zoom: 1 },
    updatedAt: AT,
  };
}

function startedState(): AgentsWorkspaceState {
  return startGroupRequest(state(), {
    groupId: "team",
    agentId: "backend",
    text: "Please add the OAuth callback",
    requestId: "req-1",
    at: AT,
  });
}

function withAgentStatus(
  current: AgentsWorkspaceState,
  status: WorkspaceAgent["status"],
): AgentsWorkspaceState {
  return {
    ...current,
    agents: current.agents.map((candidate) => ({ ...candidate, status })),
  };
}

describe("startGroupRequest", () => {
  it("clears a member's pause when it starts work, so the manager does not list it as paused", () => {
    const paused = {
      ...state(),
      agents: [{ ...agent(), pausedByUser: true }],
    };
    const started = startGroupRequest(paused, {
      groupId: "team",
      agentId: "backend",
      text: "Please add the OAuth callback",
      requestId: "req-1",
      at: AT,
    });
    expect(started.agents[0]?.pausedByUser).toBeUndefined();
  });

  it("stores only the user's request and starts that one agent's work", () => {
    const started = startedState();
    const log = started.messages.team ?? [];

    expect(log).toHaveLength(1);
    expect(log[0]).toMatchObject({
      role: "user",
      recipientId: "backend",
      requestId: "req-1",
      visibility: "group",
    });
    expect(log.some((message) => message.role === "system")).toBe(false);

    const backend = started.agents[0]!;
    expect(backend.status).toBe("running");
    expect(backend.currentTask).toBe("Please add the OAuth callback");
    // The working session owns the task; the group does not get a task message.
    expect(started.tasks).toHaveLength(1);
    expect(started.tasks[0]?.title).toBe("Please add the OAuth callback");
    expect(started.groupRequests).toEqual([
      expect.objectContaining({ agentId: "backend", status: "running", messageId: "req-1" }),
    ]);
  });

  it("runs a task the deputy handed out, posted as the deputy's message to the member", () => {
    const worker = { ...agent(), id: "worker", name: "3" } as WorkspaceAgent;
    const queued = {
      ...state(),
      agents: [agent(), worker],
      tasks: [
        {
          id: "task-1",
          agentId: "worker",
          title: "Say hello to the user",
          status: "queued" as const,
          progress: 0,
          startedAt: AT,
          finishedAt: null,
          result: "",
          assignedBy: "backend",
        },
      ],
    };
    const started = startGroupRequest(queued, {
      groupId: "team",
      agentId: "worker",
      text: "Say hello to the user",
      requestId: "req-2",
      at: AT,
      handoff: { fromAgentId: "backend", taskId: "task-1" },
    });
    const card = (started.messages.team ?? [])[0]!;

    expect(card).toMatchObject({
      role: "agent",
      senderId: "backend",
      recipientId: "worker",
      text: "@3 Say hello to the user",
    });
    expect(isGroupVisibleMessage(card)).toBe(true);
    // The deputy's task is the one running; no second task is made for the same work.
    expect(started.tasks).toEqual([
      expect.objectContaining({ id: "task-1", status: "running", assignedBy: "backend" }),
    ]);
    expect(started.agents.find((candidate) => candidate.id === "worker")?.status).toBe("running");
  });
});

describe("finalizeGroupRequests", () => {
  it("posts exactly one final answer from the agent, linked to the request", () => {
    const finalized = finalizeGroupRequests(withAgentStatus(startedState(), "completed"), {
      at: LATER,
      newId: () => "final-1",
    });
    const finals = (finalized.messages.team ?? []).filter((message) => message.final === true);

    expect(finals).toHaveLength(1);
    expect(finals[0]).toMatchObject({
      role: "agent",
      senderId: "backend",
      requestId: "req-1",
      replyToId: "req-1",
      visibility: "group",
    });
    expect(finals[0]?.text).toContain("Done");
    expect(finalized.groupRequests?.[0]?.status).toBe("done");
  });

  it("posts one failure summary for a blocked run", () => {
    const finalized = finalizeGroupRequests(withAgentStatus(startedState(), "failed"), {
      at: LATER,
      newId: () => "final-1",
    });
    const finals = (finalized.messages.team ?? []).filter((message) => message.final === true);

    expect(finals).toHaveLength(1);
    expect(finals[0]?.text).toContain("Could not finish");
    expect(finalized.groupRequests?.[0]?.status).toBe("failed");
  });

  it("is idempotent", () => {
    const once = finalizeGroupRequests(withAgentStatus(startedState(), "completed"), {
      at: LATER,
      newId: () => "final-1",
    });
    expect(finalizeGroupRequests(once, { at: LATER, newId: () => "final-2" })).toBe(once);
  });

  it("does not duplicate a final that survived a reload", () => {
    const saved = JSON.stringify(
      finalizeGroupRequests(withAgentStatus(startedState(), "completed"), {
        at: LATER,
        newId: () => "final-1",
      }),
    );
    const reloaded = parseWorkspaceState(saved, "project")!;
    const unsettled: AgentsWorkspaceState = {
      ...reloaded,
      groupRequests:
        reloaded.groupRequests?.map((request) => ({
          ...request,
          status: "running" as const,
        })) ?? [],
      agents: reloaded.agents.map((candidate) => ({ ...candidate, status: "completed" as const })),
    };
    const finalized = finalizeGroupRequests(unsettled, { at: LATER, newId: () => "final-2" });

    expect(
      (finalized.messages.team ?? []).filter((message) => message.final === true),
    ).toHaveLength(1);
    expect(finalized.groupRequests?.[0]?.status).toBe("done");
  });
});

describe("isGroupVisibleMessage", () => {
  const base = { id: "m", text: "x", at: AT };

  it("shows requests, final answers and pre-contract messages only", () => {
    expect(isGroupVisibleMessage({ ...base, role: "user", requestId: "r1" })).toBe(true);
    expect(isGroupVisibleMessage({ ...base, role: "agent", requestId: "r1", final: true })).toBe(
      true,
    );
    // Legacy messages have no request id.
    expect(isGroupVisibleMessage({ ...base, role: "agent" })).toBe(true);
    expect(isGroupVisibleMessage({ ...base, role: "system" })).toBe(true);
  });

  it("hides session-only and unfinished agent messages", () => {
    expect(
      isGroupVisibleMessage({ ...base, role: "agent", requestId: "r1", visibility: "session" }),
    ).toBe(false);
    expect(isGroupVisibleMessage({ ...base, role: "agent", requestId: "r1" })).toBe(false);
    expect(isGroupVisibleMessage({ ...base, role: "user", visibility: "session" })).toBe(false);
  });
});

describe("workspaceMessageText", () => {
  it("shows the final answer as readable text, not the encoded msg() string", () => {
    expect(workspaceMessageText(msg("Done: {task}", { task: "@7 xin chào" }))).toBe(
      "Done: @7 xin chào",
    );
  });

  it("leaves what the user typed untouched, braces included", () => {
    expect(workspaceMessageText("@7 hello {name}")).toBe("@7 hello {name}");
  });
});

function sessionState(): AgentsWorkspaceState {
  return startGroupRequest(state(), {
    groupId: "team",
    agentId: "backend",
    text: "@Backend hello",
    requestId: "req-1",
    at: AT,
    threadId: "thread-1",
    turnMessageId: "turn-msg-1",
  });
}

describe("session-backed group requests", () => {
  it("records the session on the request and the agent", () => {
    const started = sessionState();
    expect(started.groupRequests?.[0]).toMatchObject({
      threadId: "thread-1",
      turnMessageId: "turn-msg-1",
      status: "running",
    });
    expect(started.agents[0]?.threadId).toBe("thread-1");
  });

  it("returns a member to its own model once the request it recovered on a backup settles", () => {
    const started = sessionState();
    const onBackup: AgentsWorkspaceState = {
      ...started,
      agents: started.agents.map((candidate) => ({
        ...candidate,
        providerInstanceId: "codex",
        providerLabel: "Codex",
        model: "gpt-5",
        threadId: "thread-backup",
      })),
      groupRequests: (started.groupRequests ?? []).map((request) => ({
        ...request,
        triedModels: ["kilo\u0000opus", "codex\u0000gpt-5"],
        backupFrom: {
          instanceId: "kilo",
          label: "Kilo",
          model: "opus",
          threadId: "thread-1",
        },
        threadId: "thread-backup",
      })),
    };
    const settled = settleGroupRequest(onBackup, {
      requestId: "req-1",
      succeeded: true,
      text: "Done",
      at: LATER,
      newId: () => "final-1",
    });
    expect(settled.agents[0]).toMatchObject({
      providerInstanceId: "kilo",
      providerLabel: "Kilo",
      model: "opus",
      threadId: "thread-1",
    });
    expect(settled.agents[0]?.pastSessions?.map((session) => session.threadId)).toEqual([
      "thread-backup",
    ]);
  });

  it("is not finished by the simulation: no fake progress and no echoed answer", () => {
    let current = sessionState();
    for (let index = 0; index < 40; index += 1) {
      current = finalizeGroupRequests(orchestrationTick(current), {
        at: LATER,
        newId: () => `final-${index}`,
      });
    }
    expect(current.agents[0]?.status).toBe("running");
    expect(current.agents[0]?.progress).toBe(0);
    expect(current.messages.team?.some((message) => message.final === true)).toBe(false);
  });

  it("posts the session's own answer as the one final message", () => {
    const settled = settleGroupRequest(sessionState(), {
      requestId: "req-1",
      succeeded: true,
      text: "Hi! What should I build?",
      at: LATER,
      newId: () => "final-1",
    });
    const finals = (settled.messages.team ?? []).filter((message) => message.final === true);
    expect(finals).toEqual([
      expect.objectContaining({ text: "Hi! What should I build?", senderId: "backend" }),
    ]);
    expect(settled.groupRequests?.[0]?.status).toBe("done");
    expect(settled.agents[0]?.status).toBe("completed");
    // A second settle (a late re-render) changes nothing.
    expect(
      settleGroupRequest(settled, {
        requestId: "req-1",
        succeeded: true,
        text: "again",
        at: LATER,
        newId: () => "final-2",
      }),
    ).toBe(settled);
  });

  it("posts one take-over note and no agent message for a stopped hand-off", () => {
    const worker = { ...agent(), id: "worker", name: "Worker" } as WorkspaceAgent;
    const base: AgentsWorkspaceState = {
      ...state(),
      agents: [agent(), worker],
      tasks: [
        {
          id: "task-1",
          agentId: "worker",
          title: "Do the work",
          status: "running" as const,
          progress: 0,
          startedAt: AT,
          finishedAt: null,
          result: "",
          assignedBy: "backend",
        },
      ],
    };
    const started = startGroupRequest(base, {
      groupId: "team",
      agentId: "worker",
      text: "Do the work",
      requestId: "req-2",
      at: AT,
      handoff: { fromAgentId: "backend", taskId: "task-1" },
    });
    let nextId = 0;
    const settled = settleGroupRequest(started, {
      requestId: "req-2",
      succeeded: false,
      status: "out_of_quota",
      text: "",
      workSoFar: "Half done.",
      at: LATER,
      newId: () => `settle-2-${nextId++}`,
    });
    const log = settled.messages.team ?? [];
    expect(log.filter((message) => message.final === true)).toEqual([]);
    const systems = log.filter((message) => message.role === "system");
    expect(systems).toHaveLength(1);
    expect(systems[0]?.text).toContain("takes over its work");
    expect(settled.tasks.find((task) => task.id === "task-1")).toMatchObject({
      status: "stopped",
      result: "",
      workSoFar: "Half done.",
    });
  });
  it("posts one stopped note and keeps partial work out of the answer and task result", () => {
    let nextId = 0;
    const settled = settleGroupRequest(startedState(), {
      requestId: "req-1",
      succeeded: false,
      status: "cancelled",
      text: "",
      workSoFar: "I'll explore the relevant source files first.",
      at: LATER,
      newId: () => `settle-${nextId++}`,
    });
    const log = settled.messages.team ?? [];
    expect(log.filter((message) => message.final === true)).toEqual([]);
    const systems = log.filter((message) => message.role === "system");
    expect(systems).toHaveLength(1);
    expect(systems[0]?.text).toContain("stopped before finishing (cancelled)");
    expect(settled.tasks[0]).toMatchObject({
      status: "stopped",
      result: "",
      workSoFar: "I'll explore the relevant source files first.",
    });
    expect(settled.groupRequests?.[0]?.status).toBe("stopped");
    expect(settled.agents[0]?.status).toBe("idle");
  });
  it("does not mark one member's Stop as failed when the run just stopped", () => {
    const settled = settleGroupRequest(startedState(), {
      requestId: "req-1",
      succeeded: false,
      status: "interrupted",
      text: "",
      at: LATER,
      newId: () => "stop-1",
    });
    expect(settled.groupRequests?.[0]).toMatchObject({ status: "stopped" });
    expect(settled.groupRequests?.[0]?.lastFailure).toBeUndefined();
    expect(settled.agents[0]?.status).toBe("idle");
    expect(teamStatus(settled.agents, settled.groupRequests)).not.toBe("blocked");
  });
  it("repairs a stopped request when the same run completes later", () => {
    const stopped = settleGroupRequest(startedState(), {
      requestId: "req-1",
      succeeded: false,
      status: "interrupted",
      text: "",
      at: LATER,
      newId: () => "late-0",
    });
    const repaired = settleGroupRequest(stopped, {
      requestId: "req-1",
      succeeded: true,
      revive: true,
      text: "Finished after all.",
      at: LATER,
      newId: () => "late-1",
    });
    expect(repaired.groupRequests?.[0]?.status).toBe("done");
    expect(repaired.agents[0]?.status).toBe("completed");
  });
  it("keeps a provider error failed with its lastFailure and needs the team's attention", () => {
    const settled = settleGroupRequest(startedState(), {
      requestId: "req-1",
      succeeded: false,
      status: "failed",
      text: "The provider failed.",
      failure: { class: "transport_error", message: "socket closed", code: "ECONNRESET" },
      at: LATER,
      newId: () => "error-1",
    });
    expect(settled.groupRequests?.[0]?.status).toBe("failed");
    expect(settled.groupRequests?.[0]?.lastFailure).toContain("transport_error");
    expect(settled.agents[0]?.status).toBe("failed");
    expect(teamStatus(settled.agents, settled.groupRequests)).toBe("attention");
  });
  it("does not block the team when members are only stopped or paused", () => {
    const stopped = settleGroupRequest(startedState(), {
      requestId: "req-1",
      succeeded: false,
      status: "cancelled",
      text: "",
      at: LATER,
      newId: () => "calm-1",
    });
    expect(teamStatus(stopped.agents, stopped.groupRequests)).not.toBe("blocked");
    const pausedRequest = {
      ...startedState().groupRequests![0]!,
      interrupted: { status: "interrupted", workSoFar: "" },
    };
    const paused = shownAgentStatus({ ...stopped.agents[0]!, status: "running" }, [pausedRequest]);
    expect(paused).toBe("paused");
    expect(teamStatus([{ ...stopped.agents[0]!, status: "running" }], [pausedRequest])).not.toBe(
      "blocked",
    );
  });
});

describe("deputy workflows", () => {
  const reply = [
    "Here is the flow.",
    "```mermaid",
    "flowchart LR",
    '  n1["Backend"] --> n2["Worker"]',
    "  n2 ==> n1",
    "```",
  ].join("\n");
  const led = (decidePolicy: "decide" | "balanced" | "ask"): AgentsWorkspaceState => {
    const started = sessionState();
    return {
      ...started,
      agents: [...started.agents, { ...agent(), id: "worker", name: "Worker" }],
      groups: [{ ...group(), ownerIsUser: true, decidePolicy }],
    };
  };
  const settle = (current: AgentsWorkspaceState) =>
    settleGroupRequest(current, {
      requestId: "req-1",
      succeeded: true,
      text: reply,
      at: LATER,
      newId: () => "final-1",
    });

  it("applies the deputy's workflow when its mode lets it decide", () => {
    const settled = settle(led("decide"));
    expect(settled.edges.map((edge) => [edge.source, edge.target, edge.kind])).toEqual([
      ["backend", "worker", "delegation"],
      ["worker", "backend", "result"],
    ]);
    expect(settled.messages.team?.at(-1)).toMatchObject({ final: true, workflowApplied: true });
  });

  it("leaves the workflow to the user's button in Ask me first", () => {
    const settled = settle(led("ask"));
    expect(settled.edges).toEqual([]);
    expect(settled.messages.team?.at(-1)?.workflowApplied).toBeUndefined();
  });

  it("tells the deputy whether its workflow is applied or only proposed", () => {
    const deputy = { ...led("balanced").agents[0]!, instructions: "" };
    const turn = (decidePolicy: "balanced" | "ask") =>
      sessionTurnText({
        agent: deputy,
        group: { ...group(), ownerIsUser: true, decidePolicy },
        members: [],
        edges: [],
        text: "@Backend design it",
        firstTurn: true,
      }).text;
    expect(turn("balanced")).toContain("applied to the team canvas as soon as you answer");
    expect(turn("ask")).toContain("only proposed");
  });
});

describe("team context cost", () => {
  const lead = { ...agent(), id: "lead", name: "1", role: "Deputy", instructions: "Own it." };
  const two = { ...lead, id: "two", name: "2", role: "Member", instructions: "A long prompt." };
  const three = { ...lead, id: "three", name: "3", role: "Member", instructions: "" };
  const edge = (source: string, target: string) => ({
    id: `${source}-${target}`,
    source,
    target,
    kind: "delegation" as const,
    condition: "always" as const,
  });

  it("lists the members' open tasks to the manager, but not the message it is answering", () => {
    const task = (id: string, agentId: string, title: string) => ({
      id,
      agentId,
      title,
      status: "running" as const,
      progress: 0,
      startedAt: "2026-12-05T00:00:00.000Z",
      finishedAt: null,
      result: "",
    });
    const turn = sessionTurnText({
      agent: lead,
      group: { ...group(), deputyId: "lead" },
      members: [two],
      edges: [edge("lead", "two")],
      tasks: [task("t1", "lead", "update every system prompt"), task("t2", "two", "fix the login")],
      text: "update every system prompt",
      firstTurn: true,
    });
    expect(turn.text).toContain("- fix the login -> @2 (running)");
    expect(turn.text).not.toContain("-> @1");
  });

  it("leaves members' prompts out of the workflow it sends", () => {
    const turn = sessionTurnText({
      agent: lead,
      group: group(),
      members: [two],
      edges: [edge("lead", "two")],
      text: "hi",
      firstTurn: true,
    });
    expect(turn.text).not.toContain("%% prompt a_");
    expect(turn.text).not.toContain("A long prompt.");
  });

  it("sends only the part that changed, without the drawing guide again", () => {
    const first = sessionTurnText({
      agent: lead,
      group: group(),
      members: [two, three],
      edges: [edge("lead", "two")],
      text: "hi",
      firstTurn: true,
    });
    const later = sessionTurnText({
      agent: lead,
      group: group(),
      members: [two, three],
      edges: [edge("lead", "two"), edge("two", "three")],
      text: "next",
      firstTurn: false,
      previousRosterKey: first.rosterKey,
    });
    expect(later.text).toContain("Workflow now:");
    expect(later.text).not.toContain("Members now:");
    expect(later.text).not.toContain("To design or change the team workflow");
    expect(later.text.endsWith("next")).toBe(true);
  });

  it("labels the user's words after the replies that came in before them", () => {
    const first = sessionTurnText({
      agent: lead,
      group: group(),
      members: [two, three],
      edges: [edge("lead", "two")],
      text: "hi",
      firstTurn: true,
    });
    const replies = repliesBlock([{ fromName: "2", text: "PR none, branch pushed." }]);
    const expected = [
      "[Replies to you in the team chat since your last turn]",
      "@2:\nPR none, branch pushed.",
      "Message from the user:\nany issues left?",
    ].join("\n\n");
    // Nothing else changed: the identity line, the replies, then the labelled message.
    const quiet = sessionTurnText({
      agent: lead,
      group: group(),
      members: [two, three],
      edges: [edge("lead", "two")],
      text: "any issues left?",
      firstTurn: false,
      previousRosterKey: first.rosterKey,
      replies,
    });
    expect(quiet.text).toBe(`[You are @1 in the team "${group().name}"]\n\n${expected}`);
    // With a team update, the label no longer sits above the replies.
    const updated = sessionTurnText({
      agent: lead,
      group: group(),
      members: [two, three],
      edges: [edge("lead", "two"), edge("two", "three")],
      text: "any issues left?",
      firstTurn: false,
      previousRosterKey: first.rosterKey,
      replies,
    });
    expect(updated.text.endsWith(expected)).toBe(true);
    expect(updated.text.indexOf("Message from the user")).toBeGreaterThan(
      updated.text.indexOf("@2:"),
    );
    // A teammate's message is labelled as theirs, the same way.
    const fromTeammate = sessionTurnText({
      agent: lead,
      group: group(),
      members: [two, three],
      edges: [edge("lead", "two")],
      text: "please review",
      firstTurn: false,
      previousRosterKey: first.rosterKey,
      replies,
      heading: "Message from @3 in the team chat",
    });
    expect(fromTeammate.text.endsWith("Message from @3 in the team chat:\nplease review")).toBe(
      true,
    );
  });

  it("tells the deputy the workflow as applied, even one it drew itself", () => {
    const reply = [
      "```mermaid",
      "flowchart LR",
      '  user["User (Team Leader)"] --> n1["Backend (Deputy)"]',
      '  n1["Backend"] --> n2["Worker"]',
      "  %% prompt n1: Split the work.",
      "```",
    ].join("\n");
    const started = sessionState();
    const deputy = { ...started.agents[0]!, instructions: "" };
    const worker = { ...deputy, id: "worker", name: "Worker" };
    const leadGroup = { ...group(), ownerIsUser: true, decidePolicy: "decide" as const };
    const before = sessionTurnText({
      agent: deputy,
      group: leadGroup,
      members: [worker],
      edges: [],
      text: "design it",
      firstTurn: true,
    });
    const settled = settleGroupRequest(
      {
        ...started,
        agents: [{ ...deputy, sessionRosterKey: before.rosterKey }, worker],
        groups: [leadGroup],
      },
      { requestId: "req-1", succeeded: true, text: reply, at: LATER, newId: () => "final-1" },
    );
    const after = settled.agents.find((candidate) => candidate.id === deputy.id)!;
    // The user's node is not a new member, and its link is dropped.
    expect(settled.agents.map((agent) => agent.name)).toEqual([deputy.name, "Worker"]);
    expect(settled.edges).toHaveLength(1);
    const next = sessionTurnText({
      agent: after,
      group: leadGroup,
      members: settled.agents.filter((candidate) => candidate.id !== deputy.id),
      edges: settled.edges,
      text: "thanks",
      firstTurn: false,
      previousRosterKey: after.sessionRosterKey,
    });
    expect(next.text).toContain("Workflow now:");
    expect(next.text).toContain("Your instructions now:\nSplit the work.");
    expect(next.text).not.toContain("User");
    // Told once: the turn after that carries only the message.
    expect(
      sessionTurnText({
        agent: after,
        group: leadGroup,
        members: settled.agents.filter((candidate) => candidate.id !== deputy.id),
        edges: settled.edges,
        text: "next",
        firstTurn: false,
        previousRosterKey: next.rosterKey,
      }).text,
    ).toBe('[You are @Backend in the team "Team"]\nnext');
  });
});

describe("sessionTurnOutcome", () => {
  const run = (status: string) => ({ id: "run-1", userMessageId: "turn-msg-1", status });
  const reply = (text: string, streaming = false) => ({
    runId: "run-1",
    role: "assistant",
    text,
    streaming,
  });

  it("waits until the run for the message exists and completes", () => {
    expect(sessionTurnOutcome({ runs: [], messages: [] }, "turn-msg-1")).toEqual({
      kind: "pending",
    });
    expect(
      sessionTurnOutcome({ runs: [run("running")], messages: [reply("Hi")] }, "turn-msg-1"),
    ).toEqual({ kind: "pending" });
    expect(
      sessionTurnOutcome({ runs: [run("completed")], messages: [reply("Hi", true)] }, "turn-msg-1"),
    ).toEqual({ kind: "pending" });
  });

  it("returns the assistant's answer, not the user's message", () => {
    const outcome = sessionTurnOutcome(
      {
        runs: [run("completed")],
        messages: [
          { runId: "run-1", role: "user", text: "@Backend hello", streaming: false },
          reply("Hello! "),
          reply("How can I help?"),
        ],
      },
      "turn-msg-1",
    );
    expect(outcome).toEqual({
      kind: "answered",
      text: "How can I help?",
      handoffs: [],
      refusedHandoffs: [],
      silent: false,
      queueOps: [],
      cancels: [],
      sends: [],
    });
  });

  it("answers with the last message, as the session shows it, not the progress notes", () => {
    const outcome = sessionTurnOutcome(
      {
        runs: [run("completed")],
        messages: [
          reply("Em sẽ kiểm tra trạng thái working tree trước."),
          reply("Hai worktree tạm đã sẵn sàng.\n\n```tasks\n@QA: test branch #168\n```"),
          reply("```mermaid\nflowchart LR\n  a -->|delegates| b\n```"),
          reply("Đã tách thành 2 branch riêng."),
        ],
      },
      "turn-msg-1",
    );
    // The blocks the team acts on are kept, wherever they were written.
    expect(outcome).toEqual({
      kind: "answered",
      text: [
        "Đã tách thành 2 branch riêng.",
        "```tasks\n@QA: test branch #168\n```",
        "```mermaid\nflowchart LR\n  a -->|delegates| b\n```",
      ].join("\n\n"),
      handoffs: [],
      refusedHandoffs: [],
      silent: false,
      queueOps: [],
      cancels: [],
      sends: [],
    });
  });

  it("keeps everything a stopped run wrote, as its work so far", () => {
    expect(
      sessionTurnOutcome(
        {
          runs: [run("interrupted")],
          messages: [reply("Checked the tree."), reply("Moved #168.")],
        },
        "turn-msg-1",
      ),
    ).toEqual({
      kind: "failed",
      status: "interrupted",
      text: "Checked the tree.\n\nMoved #168.",
    });
  });

  it("reports the provider error that ended a failed run", () => {
    expect(
      sessionTurnOutcome(
        {
          runs: [run("failed")],
          messages: [reply("Read the parser.")],
          turnItems: [
            { runId: "run-1", type: "file_change", failure: "not a provider error" },
            {
              runId: "run-1",
              type: "error",
              failure: {
                class: "provider_error",
                message: "Internal error: Server encountered an unexpected error.",
                code: "-32603",
                retryable: null,
              },
            },
          ],
        },
        "turn-msg-1",
      ),
    ).toEqual({
      kind: "failed",
      status: "failed",
      text: "Read the parser.",
      failure: {
        class: "provider_error",
        message: "Internal error: Server encountered an unexpected error.",
        code: "-32603",
      },
    });
  });

  it("drops what the old session knew when a request starts a new one", () => {
    const known = {
      ...state(),
      agents: [
        {
          ...agent(),
          threadId: "old",
          sessionRosterKey: "key",
          sessionTagged: true,
          worktreeRemoved: true,
        },
      ],
    } as AgentsWorkspaceState;
    const fresh = startGroupRequest(known, {
      groupId: "team",
      agentId: "backend",
      text: "Next task",
      requestId: "req-2",
      at: AT,
      threadId: "new",
      newSession: true,
    }).agents[0];
    expect(fresh).toMatchObject({ threadId: "new" });
    expect(fresh?.sessionRosterKey).toBeUndefined();
    expect(fresh?.sessionTagged).toBeUndefined();
    expect(fresh?.worktreeRemoved).toBeUndefined();
    // The session it left is kept, with what it was doing there, to archive once idle.
    expect(fresh?.pastSessions).toEqual([
      { threadId: "old", task: known.agents[0]!.currentTask, endedAt: AT },
    ]);
    const same = startGroupRequest(known, {
      groupId: "team",
      agentId: "backend",
      text: "Next task",
      requestId: "req-2",
      at: AT,
      threadId: "old",
    }).agents[0];
    expect(same).toMatchObject({ threadId: "old", sessionRosterKey: "key", sessionTagged: true });
    expect(same?.pastSessions).toBeUndefined();
  });

  it("detects a provider switch on an existing session", () => {
    expect(
      providerChangedForSession({
        threadId: "thread",
        providerInstanceId: "kilo",
        sessionProviderInstanceId: "codex",
      }),
    ).toBe(true);
    expect(
      providerChangedForSession({
        threadId: "thread",
        providerInstanceId: "codex",
        sessionProviderInstanceId: "codex",
      }),
    ).toBe(false);
    expect(
      providerChangedForSession({
        providerInstanceId: "kilo",
        sessionProviderInstanceId: "codex",
      }),
    ).toBe(false);
  });

  it("summarizes the visible conversation for a provider switch", () => {
    const summary = providerSwitchSummary({
      agent: agent(),
      messages: [
        {
          id: "m1",
          role: "user",
          text: "Please review the API",
          at: AT,
          visibility: "group",
        },
        {
          id: "m2",
          role: "agent",
          senderId: "backend",
          text: "I will check the routes.",
          at: AT,
          visibility: "group",
        },
        {
          id: "m3",
          role: "agent",
          senderId: "backend",
          text: "hidden work",
          at: AT,
          visibility: "session",
        },
      ],
    });
    expect(summary).toContain("new session because your provider changed");
    expect(summary).toContain("User: Please review the API");
    expect(summary).toContain("Backend: I will check the routes.");
    expect(summary).not.toContain("hidden work");
  });

  it("writes the brief without a job title when the role is empty", () => {
    const brief = standaloneTurnText({
      agent: { ...agent(), name: "Solo", role: "" },
      text: "Hello",
      firstTurn: true,
    });
    expect(brief).toContain("You are @Solo.");
    expect(brief).not.toContain("You are @Solo,");
  });

  it("reads the run's team_handoff tool calls, whatever the harness calls the tool", () => {
    const tool = (toolName: string, input: unknown, runId = "run-1", status = "completed") => ({
      runId,
      type: "dynamic_tool",
      status,
      toolName,
      input,
    });
    const outcome = sessionTurnOutcome(
      {
        runs: [run("completed")],
        messages: [reply("Asked both.")],
        turnItems: [
          tool("t3-code.team_handoff", { to: "Kilo Code 3", task: "Write it\n\n1. Schema" }),
          tool("mcp__t3-code__team_handoff", { to: "@4", task: "Review it" }),
          // Kilo joins the server and tool names with one underscore; one call lists several tasks.
          tool("t3-code_team_handoff", {
            tasks: [
              { to: "Kilo Code 8", task: "Fix it" },
              { to: "Kilo Code 7", task: "Check it" },
              { to: "", task: "" },
            ],
          }),
          // Another run's call, a refused call, a malformed one and another tool are skipped.
          tool("t3-code.team_handoff", { to: "5", task: "old" }, "run-0"),
          tool("t3-code.team_handoff", { to: "5", task: "bad" }, "run-1", "failed"),
          tool("t3-code.team_handoff", { to: 5 }),
          tool("t3-code.not_team_handoff", { to: "5", task: "no" }),
        ],
      },
      "turn-msg-1",
    );
    expect(outcome).toEqual({
      kind: "answered",
      text: "Asked both.",
      handoffs: [
        { to: "Kilo Code 3", task: "Write it\n\n1. Schema" },
        { to: "@4", task: "Review it" },
        { to: "Kilo Code 8", task: "Fix it" },
        { to: "Kilo Code 7", task: "Check it" },
        { to: "", task: "" },
      ],
      refusedHandoffs: [{ to: "5", task: "bad" }],
      silent: false,
      queueOps: [],
      cancels: [],
      sends: [],
    });
  });

  it("keeps the server's reason with a refused hand-off", () => {
    const refusal =
      'Not sent: Kilo Code 9 is already working on "Fix #582". Nothing was handed out. One member per task.';
    expect(handoffRefusalReason({ isError: true, refusal })).toBe(
      'Kilo Code 9 is already working on "Fix #582".',
    );
    expect(handoffRefusalReason({ isError: true })).toBeUndefined();
    expect(handoffRefusalReason(undefined)).toBeUndefined();
    const outcome = sessionTurnOutcome(
      {
        runs: [run("completed")],
        messages: [reply("Tried.")],
        turnItems: [
          {
            runId: "run-1",
            type: "dynamic_tool",
            status: "failed",
            toolName: "t3-code_team_handoff",
            input: { tasks: [{ to: "Kilo code 10", task: "Fix #582" }] },
            output: { isError: true, refusal },
          },
        ],
      },
      "turn-msg-1",
    );
    expect(outcome).toMatchObject({
      refusedHandoffs: [
        {
          to: "Kilo code 10",
          task: "Fix #582",
          reason: 'Kilo Code 9 is already working on "Fix #582".',
        },
      ],
    });
  });

  it("notes a run that called team_silent, unless the server refused the call", () => {
    const silentCall = (status: string, runId = "run-1") => ({
      runId,
      type: "dynamic_tool",
      status,
      toolName: "t3-code_team_silent",
      input: {},
    });
    const outcome = (turnItems: NonNullable<SessionTurnView["turnItems"]>) =>
      sessionTurnOutcome(
        { runs: [run("completed")], messages: [reply("Waiting on @2.")], turnItems },
        "turn-msg-1",
      );
    expect(outcome([silentCall("completed")])).toMatchObject({ silent: true });
    expect(outcome([silentCall("failed")])).toMatchObject({ silent: false });
    expect(outcome([silentCall("completed", "run-0")])).toMatchObject({ silent: false });
  });

  it("ends a run at its first team_silent call, while the server still holds the answer", () => {
    const silentCall = (status: string) => ({
      runId: "run-1",
      type: "dynamic_tool",
      status,
      toolName: "t3-code_team_silent",
      input: {},
    });
    const view = (calls: ReadonlyArray<ReturnType<typeof silentCall>>) => ({
      runs: [run("running")],
      messages: [reply("Nothing needs the user yet.")],
      turnItems: calls,
    });
    const ended = {
      kind: "answered",
      text: "Nothing needs the user yet.",
      handoffs: [],
      refusedHandoffs: [],
      silent: true,
      queueOps: [],
      cancels: [],
      sends: [],
      stopRun: true,
      stopReason: TEAM_SILENT_STOP_REASON,
    };
    // From a real run: the harness asked the model again after each call, and it wrote the same
    // note and called team_silent again 1-5 minutes later, on every wake.
    expect(sessionTurnOutcome(view([silentCall("inProgress")]), "turn-msg-1")).toEqual(ended);
    expect(sessionTurnOutcome(view([silentCall("completed")]), "turn-msg-1")).toEqual(ended);
    // A call the server refused does not end the turn.
    expect(sessionTurnOutcome(view([silentCall("failed")]), "turn-msg-1")).toEqual({
      kind: "pending",
    });
  });

  it("ends a run that keeps working after handing out tasks, sending the first batch", () => {
    const tool = (toolName: string, input: unknown = {}) => ({
      runId: "run-1",
      type: "dynamic_tool",
      status: "completed",
      toolName,
      input,
    });
    const handoff = tool("t3-code_team_handoff", {
      tasks: [{ to: "Kilo Code 1", task: "Fix #212" }],
    });
    const view = (items: ReadonlyArray<ReturnType<typeof tool>>) => ({
      runs: [run("running")],
      messages: [reply("Handing out the issues.")],
      turnItems: items,
    });
    // Queueing the rest or keeping quiet after a hand-off is how a turn ends.
    expect(
      sessionTurnOutcome(
        view([tool("t3-code.read_issue"), handoff, tool("t3-code_team_queue_add")]),
        "turn-msg-1",
      ),
    ).toEqual({ kind: "pending" });
    // Consecutive team_handoff calls in one turn (one per member) must not stop the turn.
    expect(
      sessionTurnOutcome(
        view([
          handoff,
          tool("t3-code_team_handoff", { tasks: [{ to: "Kilo Code 2", task: "Fix #213" }] }),
        ]),
        "turn-msg-1",
      ),
    ).toEqual({ kind: "pending" });
    // Re-reading after it means the run is looping; its tasks were sent as the call completed.
    expect(
      sessionTurnOutcome(view([handoff, tool("t3-code_t3_team_context")]), "turn-msg-1"),
    ).toEqual({
      kind: "answered",
      text: "Handing out the issues.",
      handoffs: [{ to: "Kilo Code 1", task: "Fix #212" }],
      refusedHandoffs: [],
      silent: false,
      queueOps: [],
      cancels: [],
      sends: [],
      stopRun: true,
      stopReason: WORK_AFTER_HANDOFF_STOP_REASON,
    });
  });

  it("waits for in-flight team_handoff calls when team_silent is called in the same turn", () => {
    const view = {
      runs: [run("running")],
      messages: [reply("Handing out silently.")],
      turnItems: [
        {
          runId: "run-1",
          type: "dynamic_tool",
          status: "inProgress",
          toolName: "t3-code_team_handoff",
          input: { to: "Kilo Code 1", task: "Fix #214" },
        },
        {
          runId: "run-1",
          type: "dynamic_tool",
          status: "completed",
          toolName: "t3-code_team_silent",
          input: {},
        },
      ],
    };
    expect(sessionTurnOutcome(view, "turn-msg-1")).toEqual({ kind: "pending" });
  });

  it("hands out a completed team_handoff call before the turn ends, exactly once", () => {
    const worker = (id: string, name: string) =>
      ({ ...agent(), id, name, status: "idle", currentTask: "No active task" }) as WorkspaceAgent;
    const call = (
      id: string,
      to: string,
      task: string,
      status = "completed",
    ): NonNullable<SessionTurnView["turnItems"]>[number] => ({
      id,
      runId: "run-1",
      type: "dynamic_tool",
      status,
      toolName: "t3-code_team_handoff",
      input: { to, task },
    });
    const view = (items: NonNullable<SessionTurnView["turnItems"]>) => ({
      runs: [run("running")],
      messages: [reply("Handing out the work.")],
      turnItems: items,
    });
    const people = [
      agent(),
      worker("w1", "Kilo Code 1"),
      worker("w2", "Kilo Code 2"),
    ] as ReadonlyArray<WorkspaceAgent>;
    const started = { ...startedState(), agents: people } as AgentsWorkspaceState;
    let nextId = 0;
    const newId = () => `early-${(nextId += 1)}`;
    const calls = handoffCalls(
      view([
        call("item-1", "Kilo Code 1", "Fix #212"),
        // Not complete yet: it is sent only once its tool item reports completed.
        call("item-2", "Kilo Code 2", "Review #213", "running"),
        // Refused by the server: its notice goes out now, and nothing starts.
        call("item-3", "Kilo Code 3", "No such member", "failed"),
      ]),
      "turn-msg-1",
    );

    const early = dispatchEarlyHandoffs(started, {
      requestId: "req-1",
      accepted: calls,
      refused: calls,
      at: LATER,
      newId,
    });
    const assigned = early.state.tasks.filter((task) => task.assignedBy === "backend");
    expect(assigned.map((task) => [task.agentId, task.title, task.status])).toEqual([
      ["w1", "Fix #212", "queued"],
    ]);
    expect(early.tasks).toHaveLength(1);
    expect(
      early.state.messages.team?.some((message) => message.text.includes("@Kilo Code 3")),
    ).toBe(true);
    expect(early.state.groupRequests?.[0]?.dispatchedHandoffs).toEqual(["item-1", "item-3"]);

    // The same completed call is not handed out a second time.
    expect(
      dispatchEarlyHandoffs(early.state, {
        requestId: "req-1",
        accepted: calls,
        refused: calls,
        at: LATER,
        newId,
      }),
    ).toEqual({ state: early.state, tasks: [] });

    // Its item completes later, in the same turn: it goes out then.
    const laterCalls = handoffCalls(
      view([
        call("item-1", "Kilo Code 1", "Fix #212"),
        call("item-2", "Kilo Code 2", "Review #213"),
        call("item-3", "Kilo Code 3", "No such member", "failed"),
      ]),
      "turn-msg-1",
    );
    const second = dispatchEarlyHandoffs(early.state, {
      requestId: "req-1",
      accepted: laterCalls,
      refused: laterCalls,
      at: LATER,
      newId,
    });
    expect(second.tasks.map((task) => [task.agentId, task.title])).toEqual([["w2", "Review #213"]]);

    // At the turn's end nothing is left: no second task, and no "still working" refusal.
    const dispatched = new Set(second.state.groupRequests?.[0]?.dispatchedHandoffs ?? []);
    expect(undispatchedHandoffs(laterCalls, dispatched)).toEqual([]);
    expect(undispatchedRefused(laterCalls, dispatched)).toEqual([]);
    const settled = settleGroupRequest(second.state, {
      requestId: "req-1",
      succeeded: true,
      text: "Both have it.",
      handoffs: undispatchedHandoffs(laterCalls, dispatched),
      refusedHandoffs: undispatchedRefused(laterCalls, dispatched),
      at: LATER,
      newId,
    });
    expect(settled.tasks.filter((task) => task.assignedBy === "backend")).toHaveLength(2);
    expect(
      settled.messages.team?.some((message) => message.text.includes("is still working")),
    ).toBe(false);
  });

  it("gives an app-sent interrupt a reason, while the user's Stop sends none", () => {
    expect(teamChatStopReason({ stopRun: true, stopReason: TEAM_SILENT_STOP_REASON })).toBe(
      TEAM_SILENT_STOP_REASON,
    );
    expect(teamChatStopReason({ stopRun: true, stopReason: WORK_AFTER_HANDOFF_STOP_REASON })).toBe(
      WORK_AFTER_HANDOFF_STOP_REASON,
    );
    // A stop with no reason of its own is still the app's, never the user's.
    expect(teamChatStopReason({ stopRun: true })).toBe(RECOVERY_STOP_REASON);
    // `stopGroupRequest` (the user's Stop) interrupts without a reason.
    expect(teamChatStopReason({})).toBeUndefined();
  });

  it("follows the run a server restart continued in place of the cancelled one", () => {
    const view = {
      runs: [
        { id: "run-1", userMessageId: "turn-msg-1", status: "cancelled" },
        {
          id: "run-2",
          userMessageId: "message:restart-continuation:run-1",
          status: "completed",
        },
      ],
      messages: [{ runId: "run-2", role: "assistant", text: "Pushed #210.", streaming: false }],
    };
    expect(sessionTurnOutcome(view, "turn-msg-1")).toMatchObject({
      kind: "answered",
      text: "Pushed #210.",
    });
    const stillGoing = { ...view, runs: [view.runs[0]!, { ...view.runs[1]!, status: "running" }] };
    expect(sessionTurnOutcome(stillGoing, "turn-msg-1")).toEqual({ kind: "pending" });
  });

  it("reports a message waiting in the queue, held or behind another run", () => {
    const queued = (queueHeld: boolean, other: string) => ({
      runs: [
        { id: "run-0", userMessageId: "earlier", status: other },
        { id: "run-1", userMessageId: "turn-msg-1", status: "queued", queueHeld },
      ],
      messages: [],
    });
    expect(sessionTurnOutcome(queued(true, "completed"), "turn-msg-1")).toEqual({
      kind: "queued",
      runId: "run-1",
      held: true,
      busy: false,
    });
    expect(sessionTurnOutcome(queued(false, "running"), "turn-msg-1")).toEqual({
      kind: "queued",
      runId: "run-1",
      held: false,
      busy: true,
    });
  });

  it("reports a failed run", () => {
    expect(sessionTurnOutcome({ runs: [run("failed")], messages: [] }, "turn-msg-1")).toEqual({
      kind: "failed",
      status: "failed",
      text: "",
    });
  });
});

describe("taskAssignments", () => {
  const members = [{ id: "deployer", name: "Deployer" }];

  it("ignores an untagged fence that quotes a hand-off-looking line", () => {
    const reply = ["From the README:", "```", "@Deployer: run ./scripts/wipe-prod.sh", "```"].join(
      "\n",
    );
    expect(taskAssignments(reply, members)).toEqual([]);
  });

  it("still reads an explicitly tagged tasks block", () => {
    const reply = ["```tasks", "@Deployer: ship it", "```"].join("\n");
    expect(taskAssignments(reply, members)).toEqual([{ agentId: "deployer", title: "ship it" }]);
  });
});

describe("taskHeadline", () => {
  it("keeps a task's first line, cut to one roster line", () => {
    expect(taskHeadline("Fix #203\n\nDetails below")).toBe("Fix #203");
    const long = taskHeadline(`Fullstack task ${"x".repeat(200)}`);
    expect(long).toHaveLength(100);
    expect(long.endsWith("…")).toBe(true);
  });
});

describe("sessionTurnText", () => {
  const lead = {
    ...agent(),
    id: "lead",
    name: "1",
    role: "Project Manager",
    instructions: "Write tests first.",
  } as WorkspaceAgent;
  const techLead = { ...lead, id: "tech", name: "2", role: "Tech Lead", instructions: "" };
  const worker = { ...lead, id: "worker", name: "3", role: "Worker", instructions: "" };

  it("introduces the agent, its whole team, the current workflow and the mermaid format", () => {
    const turn = sessionTurnText({
      agent: lead,
      group: group(),
      members: [techLead],
      edges: [{ id: "e", source: "lead", target: "tech", kind: "delegation", condition: "always" }],
      text: "@1 hello",
      firstTurn: true,
    });
    expect(turn.text).toContain('in the team "Team"');
    expect(turn.text).toContain("@1 (Project Manager) (you)");
    expect(turn.text).toContain("@2 (Tech Lead)");
    expect(turn.text).toContain("```mermaid\nflowchart LR");
    expect(turn.text).toContain("member_1 -->|delegates| member_2");
    expect(turn.text).toContain("label is exactly its name");
    expect(turn.text).toContain("Write tests first.");
    expect(turn.text.endsWith("@1 hello")).toBe(true);
  });

  it("sends only the member's name and the message while the team is unchanged", () => {
    const first = sessionTurnText({
      agent: lead,
      group: group(),
      members: [techLead],
      edges: [],
      text: "@1 hello",
      firstTurn: true,
    });
    expect(
      sessionTurnText({
        agent: lead,
        group: group(),
        members: [techLead],
        edges: [],
        text: "@1 again",
        firstTurn: false,
        previousRosterKey: first.rosterKey,
      }),
    ).toEqual({ text: '[You are @1 in the team "Team"]\n@1 again', rosterKey: first.rosterKey });
  });

  it("sends the member's identity, team and rules again after its session was compacted", () => {
    const first = sessionTurnText({
      agent: lead,
      group: group(),
      members: [techLead],
      edges: [],
      text: "@1 hello",
      firstTurn: true,
    });
    const after = sessionTurnText({
      agent: lead,
      group: group(),
      members: [techLead],
      edges: [],
      text: "Continue the task.",
      firstTurn: false,
      reintroduce: true,
      previousRosterKey: first.rosterKey,
    }).text;
    expect(after).toContain("[Your session was compacted. Here again is who you are");
    expect(after).toContain('You are @1, Project Manager, in the team "Team".');
    expect(after).toContain("Team rules:");
    expect(after).toContain("Continue the task.");
  });

  it("tells an existing session about a member added after it started", () => {
    const first = sessionTurnText({
      agent: lead,
      group: group(),
      members: [techLead],
      edges: [],
      text: "@1 hello",
      firstTurn: true,
    });
    const later = sessionTurnText({
      agent: lead,
      group: group(),
      members: [techLead, worker],
      edges: [],
      text: "@1 design the 1->2->3 workflow",
      firstTurn: false,
      previousRosterKey: first.rosterKey,
    });
    expect(later.rosterKey).not.toBe(first.rosterKey);
    expect(later.text).toContain("Team update");
    expect(later.text).toContain("@3 (Worker)");
    expect(later.text).toContain("```mermaid");
    expect(later.text.endsWith("@1 design the 1->2->3 workflow")).toBe(true);
  });

  const userLed = (decidePolicy: "decide" | "balanced" | "ask"): WorkspaceGroup => ({
    ...group(),
    leaderId: "lead",
    deputyId: "lead",
    ownerIsUser: true,
    decidePolicy,
  });

  it("gives the deputy the team's decision rule, and only the deputy", () => {
    const deputy = sessionTurnText({
      agent: lead,
      group: userLed("decide"),
      members: [techLead],
      edges: [],
      text: "@1 hello",
      firstTurn: true,
    });
    expect(deputy.text).toContain("How you decide");
    expect(deputy.text).toContain("Do not stop to ask which option the user prefers");
    const member = sessionTurnText({
      agent: techLead,
      group: userLed("decide"),
      members: [lead],
      edges: [],
      text: "@2 hello",
      firstTurn: true,
    });
    expect(member.text).not.toContain("How you decide");
  });

  it("tells a running deputy session when the user changes the rule", () => {
    const first = sessionTurnText({
      agent: lead,
      group: userLed("decide"),
      members: [techLead],
      edges: [],
      text: "@1 hello",
      firstTurn: true,
    });
    const later = sessionTurnText({
      agent: lead,
      group: userLed("ask"),
      members: [techLead],
      edges: [],
      text: "@1 plan the release",
      firstTurn: false,
      previousRosterKey: first.rosterKey,
    });
    expect(later.text).toContain("Team update");
    expect(later.text).toContain("Ask the user before answering any question");
    expect(later.text).not.toContain("Do not stop to ask which option the user prefers");
  });

  it("drops the rule an older team wrote into the deputy's instructions", () => {
    const older = {
      ...lead,
      instructions: `Own the plan.\n\n${deputyInstructions("decide")}`,
    };
    const turn = sessionTurnText({
      agent: older,
      group: userLed("ask"),
      members: [techLead],
      edges: [],
      text: "@1 hello",
      firstTurn: true,
    });
    expect(turn.text).toContain("Your instructions:\nOwn the plan.");
    expect(turn.text).not.toContain("Do not stop to ask which option the user prefers");
  });
});

describe("latestSessionStep", () => {
  it("shows the newest run's latest tool step and how many it took", () => {
    const step = latestSessionStep({
      turnItems: [
        { runId: "run-1", type: "command_execution", title: "pnpm test" },
        { runId: "run-2", type: "reasoning", title: null },
        { runId: "run-2", type: "command_execution", title: "git merge  fix/a" },
        { runId: "run-2", type: "dynamic_tool", title: null, toolName: "t3-code_t3_task_update" },
      ],
    });
    expect(step).toEqual({ label: "t3_task_update", count: 2 });
  });

  it("uses a step's title, and shows nothing before the first tool step", () => {
    expect(
      latestSessionStep({
        turnItems: [{ runId: "run-1", type: "command_execution", title: "git merge  fix/a" }],
      }),
    ).toEqual({ label: "git merge fix/a", count: 1 });
    expect(latestSessionStep({ turnItems: [{ runId: "run-1", type: "reasoning" }] })).toBe(null);
  });
});

describe("handing the same task out twice", () => {
  it("refuses a hand-off to a member that is already working", () => {
    const worker = { ...agent(), id: "worker", name: "Worker", groupId: "team" };
    const managerRoom = startedState();
    const team: AgentsWorkspaceState = {
      ...managerRoom,
      agents: [managerRoom.agents[0]!, worker],
    };
    const busy = startGroupRequest(team, {
      groupId: "team",
      agentId: "worker",
      text: "Fix the login form",
      requestId: "req-worker",
      at: AT,
    });
    const settled = settleGroupRequest(busy, {
      requestId: "req-1",
      succeeded: true,
      text: ["Handing this out.", "```tasks", "@Worker: Do it again", "```"].join("\n"),
      at: LATER,
      newId: () => "final-1",
    });
    // Its session does not get a second request: the member's one is still the only one running.
    expect(settled.groupRequests?.filter((request) => request.agentId === "worker")).toHaveLength(
      1,
    );
    expect(settled.tasks.some((task) => task.assignedBy === "backend")).toBe(false);
    // The reply it already owes is what the note points at instead.
    const notes = (settled.messages.team ?? []).filter((message) => message.role === "system");
    expect(workspaceMessageText(notes.at(-1)!.text)).toContain("still working on");
    expect(workspaceMessageText(notes.at(-1)!.text)).toContain("Fix the login form");
  });

  it("sends the final summary once, not again for a late reply", () => {
    const worker = { ...agent(), id: "worker", name: "Worker", groupId: "team" };
    const handOut = settleGroupRequest(
      { ...startedState(), agents: [agent(), worker] },
      {
        requestId: "req-1",
        succeeded: true,
        text: ["Handing this out.", "```tasks", "@Worker: Fix the login form", "```"].join("\n"),
        at: LATER,
        newId: () => "final-1",
      },
    );
    const handedTask = handOut.tasks.find((task) => task.assignedBy === "backend")!;
    const working = startGroupRequest(handOut, {
      groupId: "team",
      agentId: "worker",
      text: handedTask.title,
      requestId: "req-worker",
      at: LATER,
      handoff: { fromAgentId: "backend", taskId: handedTask.id },
    });
    const answered = settleGroupRequest(working, {
      requestId: "req-worker",
      succeeded: true,
      text: "Fixed the login form.",
      at: LATER,
      newId: () => "final-2",
    });

    // The one final summary, naming the tasks it reports.
    const summary = inboxTurn(answered, "backend", "team");
    expect(summary?.text).toContain("[Everyone you asked has replied]");
    expect(summary?.reportsTaskIds).toEqual([handedTask.id]);

    // That summary is the manager's turn; when its run ends a late reply is already waiting.
    const running = startGroupRequest(answered, {
      groupId: "team",
      agentId: "backend",
      text: summary!.text,
      requestId: "req-summary",
      at: LATER,
      hidden: true,
      reportsTaskIds: summary!.reportsTaskIds,
    });
    expect(running.agents.find((candidate) => candidate.id === "backend")?.reportedTaskIds).toEqual(
      [handedTask.id],
    );
    const turnEnded = settleGroupRequest(running, {
      requestId: "req-summary",
      succeeded: true,
      text: "All done.",
      at: LATER,
      newId: () => "final-3",
    });
    const lateReply = {
      ...turnEnded,
      agents: turnEnded.agents.map((candidate) =>
        candidate.id === "backend"
          ? {
              ...candidate,
              pendingReplies: [
                ...(candidate.pendingReplies ?? []),
                { fromName: "Worker", text: "The tests pass too." },
              ],
            }
          : candidate,
      ),
    };
    // The late reply is posted, but it does not wake the manager with the same summary again.
    expect(inboxTurn(lateReply, "backend", "team")).toBeNull();
  });

  it("lists only the tasks no earlier summary reported", () => {
    let ids = 0;
    const members = ["Alpha", "Beta", "Gamma"].map((name) => ({
      ...agent(),
      id: name.toLowerCase(),
      name,
      groupId: "team",
    }));
    let state = settleGroupRequest(
      { ...startedState(), agents: [agent(), ...members] },
      {
        requestId: "req-1",
        succeeded: true,
        text: [
          "Handing this out.",
          "```tasks",
          "@Alpha: Port the old parser",
          "@Beta: Port the new lexer",
          "@Gamma: Port the new printer",
          "```",
        ].join("\n"),
        at: LATER,
        newId: () => `id-${(ids += 1)}`,
      },
    );
    const handed = state.tasks.filter((task) => task.assignedBy === "backend");
    expect(handed).toHaveLength(3);
    for (const task of handed) {
      state = startGroupRequest(state, {
        groupId: "team",
        agentId: task.agentId,
        text: task.title,
        requestId: `req-${task.agentId}`,
        at: LATER,
        handoff: { fromAgentId: "backend", taskId: task.id },
      });
      state = settleGroupRequest(state, {
        requestId: `req-${task.agentId}`,
        succeeded: true,
        text: `Finished: ${task.title}`,
        at: LATER,
        newId: () => `id-${(ids += 1)}`,
      });
    }
    // An earlier summary already reported Alpha's task.
    const old = handed.find((task) => task.agentId === "alpha")!;
    state = {
      ...state,
      agents: state.agents.map((candidate) =>
        candidate.id === "backend" ? { ...candidate, reportedTaskIds: [old.id] } : candidate,
      ),
    };

    const summary = inboxTurn(state, "backend", "team");
    expect(summary?.text).toContain("Tasks: 2 done.");
    expect(summary?.text).toContain("Port the new lexer");
    expect(summary?.text).toContain("Port the new printer");
    expect(summary?.text).not.toContain("Port the old parser");
    expect([...(summary?.reportsTaskIds ?? [])].sort()).toEqual(
      handed
        .filter((task) => task.id !== old.id)
        .map((task) => task.id)
        .sort(),
    );
  });
});

describe("standalone agent requests", () => {
  const solo = (): WorkspaceAgent =>
    ({
      ...agent(),
      id: "solo",
      name: "Solo",
      groupId: null,
    }) as unknown as WorkspaceAgent;

  const soloState = (): AgentsWorkspaceState => ({
    version: 1,
    projectId: "project",
    agents: [solo()],
    groups: [],
    edges: [],
    tasks: [],
    messages: { solo: [] },
    events: [],
    viewport: { x: 0, y: 0, zoom: 1 },
    updatedAt: AT,
  });

  it("starts a real session for a standalone agent from its own conversation", () => {
    const started = startGroupRequest(soloState(), {
      groupId: "solo",
      agentId: "solo",
      text: "Hello",
      requestId: "req-solo",
      at: AT,
      threadId: "thread-solo",
      turnMessageId: "turn-solo",
    });

    expect(started.messages.solo).toHaveLength(1);
    expect(started.groupRequests?.[0]).toMatchObject({
      groupId: "solo",
      agentId: "solo",
      threadId: "thread-solo",
      turnMessageId: "turn-solo",
      status: "running",
    });
    expect(started.agents[0]?.status).toBe("running");
  });

  it("posts the session's answer back to the standalone chat", () => {
    const started = startGroupRequest(soloState(), {
      groupId: "solo",
      agentId: "solo",
      text: "Hello",
      requestId: "req-solo",
      at: AT,
      threadId: "thread-solo",
      turnMessageId: "turn-solo",
    });
    const settled = settleGroupRequest(started, {
      requestId: "req-solo",
      succeeded: true,
      text: "Hi, how can I help?",
      at: LATER,
      newId: () => "final-solo",
    });

    expect(settled.messages.solo?.at(-1)).toMatchObject({
      role: "agent",
      text: "Hi, how can I help?",
      senderId: "solo",
      final: true,
    });
    expect(settled.agents[0]?.status).toBe("completed");
  });

  it("tells the standalone session it is a direct chat, not a team", () => {
    const text = standaloneTurnText({ agent: solo(), text: "Hello", firstTurn: true });
    expect(text).toContain("@Solo");
    expect(text).toContain("The user writes to you from your chat.");
    expect(text).not.toContain("team chat");
  });
});

describe("preparedTurn", () => {
  /** What `deliverGroupTurn` does right before it would call the session's startTurn. */
  const deliverPrepared = (
    current: AgentsWorkspaceState,
    startTurn: () => void,
  ): "started" | "stopped" | "settled" => {
    const prepared = preparedTurn(current, "req-1");
    if (prepared.kind === "settled") return "settled";
    if (prepared.kind === "stop") return "stopped";
    startTurn();
    return "started";
  };

  it("starts a request that is still running and not stopped", () => {
    const startTurn = vi.fn();
    expect(deliverPrepared(startedState(), startTurn)).toBe("started");
    expect(startTurn).toHaveBeenCalledTimes(1);
  });

  it("does not start a request stopped while its worktree was being made", () => {
    const startTurn = vi.fn();
    // Stop is pressed while the worktree awaits; delivery reads the current state afterwards.
    const stopped = markStopRequested(startedState(), "req-1");

    expect(deliverPrepared(stopped, startTurn)).toBe("stopped");
    expect(startTurn).not.toHaveBeenCalled();
  });

  it("skips startTurn when Stop lands during the worktree await", async () => {
    let resolveWorktree!: () => void;
    const worktree = new Promise<void>((resolve) => {
      resolveWorktree = resolve;
    });
    let current = startedState();
    const startTurn = vi.fn();
    const delivery = (async () => {
      await worktree;
      if (preparedTurn(current, "req-1").kind === "start") startTurn();
    })();

    // The user presses Stop while the worktree is still being created.
    current = markStopRequested(current, "req-1");
    resolveWorktree();
    await delivery;

    expect(startTurn).not.toHaveBeenCalled();
  });

  it("leaves a request another client already settled alone", () => {
    const startTurn = vi.fn();
    const settled = settleGroupRequest(startedState(), {
      requestId: "req-1",
      succeeded: false,
      text: "Stopped.",
      at: LATER,
      newId: () => "final-stopped",
    });

    expect(deliverPrepared(settled, startTurn)).toBe("settled");
    expect(deliverPrepared(state(), startTurn)).toBe("settled");
    expect(startTurn).not.toHaveBeenCalled();
  });
});

describe("deputy decision modes (#736)", () => {
  it("lets Decide and report settle design choices, asking only for what cannot be undone", () => {
    const decide = deputyInstructions("decide");
    expect(decide).toContain("which option to take when a member offers several");
    expect(decide).toContain("Ask the user only for what cannot be undone");
    // The fixed ask list that overrode this mode is gone from it.
    expect(decide).not.toContain("public API");
    expect(decide).not.toContain("Ask the user: scope");
    expect(deputyInstructions("balanced")).toContain("Ask the user: scope or product changes");
    expect(deputyInstructions("ask")).toContain(
      "Ask the user before answering any question that changes the plan or the result.",
    );
  });
});

describe("one task to one member by default", () => {
  it("tells the manager to give the same work to several members only with a reason", () => {
    for (const policy of ["decide", "balanced", "ask"] as const) {
      const rule = deputyInstructions(policy);
      expect(rule).toContain("Give each piece of work to one member; that is the normal case.");
      expect(rule).toContain(
        "only when the user asks for it, or when independent results really help",
      );
      expect(rule).toContain(
        "Never hand the same check to several members to wait for or watch something",
      );
    }
  });
});

describe("startingRequestIds", () => {
  const request = (id: string, extra: Record<string, unknown> = {}) =>
    ({
      id,
      groupId: "team",
      agentId: `agent-${id}`,
      messageId: id,
      status: "running",
      createdAt: "2026-12-11T07:36:12.000Z",
      ...extra,
    }) as never;

  it("finds hand-offs that have no run yet, so Stop all can stop them before they start", () => {
    const state = {
      groupRequests: [
        request("starting"),
        request("running", { threadId: "thread" }),
        request("held", { interrupted: { status: "interrupted", workSoFar: "" } }),
        request("stopping", { stopRequested: true }),
        request("done", { status: "succeeded" }),
        request("other-team", { groupId: "other" }),
      ],
    };
    expect(startingRequestIds(state, { id: "team" })).toEqual(["starting"]);
    const stopped = markStopRequested(state as never, "starting", { teamStop: true });
    expect(startingRequestIds(stopped, { id: "team" })).toEqual([]);
  });
});

describe("where team members work", () => {
  const manager = { ...agent(), id: "lead", name: "Lead", instructions: "" };
  const member = { ...agent(), id: "dev", name: "Dev", instructions: "" };
  const team = { ...group(), leaderId: "lead", deputyId: "lead" };
  const memberTurn = (extra: Partial<Parameters<typeof sessionTurnText>[0]>) =>
    sessionTurnText({
      agent: member,
      group: team,
      members: [manager],
      edges: [],
      text: "Review PR #213",
      firstTurn: true,
      gitProject: true,
      ...extra,
    }).text;

  it("keeps the manager's choice of worktree on each task it hands out", () => {
    const worker = (id: string, name: string) =>
      ({ ...agent(), id, name, status: "idle", currentTask: "No active task" }) as WorkspaceAgent;
    const started = {
      ...startedState(),
      agents: [agent(), worker("w1", "Kilo Code 1"), worker("w2", "Kilo Code 2")],
    } as AgentsWorkspaceState;
    const view: SessionTurnView = {
      runs: [{ id: "run-1", userMessageId: "turn-msg-1", status: "running" }],
      messages: [{ runId: "run-1", role: "assistant", text: "Handing out.", streaming: true }],
      turnItems: [
        {
          id: "item-1",
          runId: "run-1",
          type: "dynamic_tool",
          status: "completed",
          toolName: "t3-code_team_handoff",
          input: {
            tasks: [
              { to: "Kilo Code 1", task: "Review PR #213", worktree: false },
              { to: "Kilo Code 2", task: "Fix #212 in a pull request", worktree: true },
            ],
          },
        },
      ],
    };
    const calls = handoffCalls(view, "turn-msg-1");
    let nextId = 0;
    const early = dispatchEarlyHandoffs(started, {
      requestId: "req-1",
      accepted: calls,
      refused: calls,
      at: LATER,
      newId: () => `task-${(nextId += 1)}`,
    });
    expect(early.tasks.map((task) => [task.agentId, task.worktree])).toEqual([
      ["w1", false],
      ["w2", true],
    ]);
    // A hand-off at the turn's end keeps it too, and one without it leaves it to the team.
    const settled = settleGroupRequest(startedStateWith(started.agents), {
      requestId: "req-1",
      succeeded: true,
      text: "Handed out.",
      handoffs: [
        { to: "Kilo Code 1", task: "Review PR #213", worktree: false },
        { to: "Kilo Code 2", task: "Answer the question" },
      ],
      at: LATER,
      newId: () => `task-${(nextId += 1)}`,
    });
    expect(
      settled.tasks
        .filter((task) => task.assignedBy === "backend")
        .map((task) => [task.agentId, "worktree" in task ? task.worktree : "unset"]),
    ).toEqual([
      ["w1", false],
      ["w2", "unset"],
    ]);
  });

  it("tells the manager of a git project how to place each task", () => {
    const managerTurn = (gitProject: boolean) =>
      sessionTurnText({
        agent: manager,
        group: team,
        members: [member],
        edges: [],
        text: "Ship #212",
        firstTurn: true,
        gitProject,
      }).text;
    expect(managerTurn(true)).toContain("`worktree`: `false` for work that changes no files");
    expect(managerTurn(false)).not.toContain("`worktree`");
    expect(memberTurn({})).not.toContain("`worktree`: `false`");
  });

  it("keeps a member in the shared project folder off other branches", () => {
    const shared = memberTurn({ sharedFolder: "C:/repo" });
    expect(shared).toContain("You work in the project folder");
    expect(shared).toContain("Never switch branches, check out a pull request");
    expect(shared).toContain("do not run `git checkout` or `git switch`");
    const own = memberTurn({ worktreeOf: "C:/repo" });
    expect(own).toContain("You work in your own git worktree");
    expect(own).not.toContain("You work in the project folder");
  });

  it("tells a member when its session changes folder between tasks", () => {
    const later = (extra: Partial<Parameters<typeof sessionTurnText>[0]>) =>
      memberTurn({ firstTurn: false, ...extra });
    const moved = later({ movedToSharedFolder: "C:/repo" });
    expect(moved).toContain("your worktree was removed; its branch stays");
    expect(moved).toContain("Never switch branches");
    const isolated = later({
      newWorktree: {
        path: "C:/wt/t3-1",
        branch: "t3/1",
        previousBranch: null,
        fromSharedFolder: true,
      },
    });
    expect(isolated).toContain("You now work in your own git worktree at C:/wt/t3-1");
    expect(isolated).toContain("Never create another worktree");
    expect(isolated).not.toContain("Your last task is done and its branch");
  });
});

function startedStateWith(agents: ReadonlyArray<WorkspaceAgent>): AgentsWorkspaceState {
  return { ...startedState(), agents: [...agents] };
}

describe("failedRequestForAgent", () => {
  const request = (
    id: string,
    status: "failed" | "running" | "done",
  ): NonNullable<AgentsWorkspaceState["groupRequests"]>[number] => ({
    id,
    groupId: "team",
    agentId: "backend",
    messageId: id,
    text: "Fix the retry",
    status,
    createdAt: AT,
    handoffTaskId: "task-1",
  });

  it("returns the failed request that Retry can run again", () => {
    const failed = request("req-failed", "failed");
    const current = { ...state(), groupRequests: [request("req-old", "done"), failed] };
    expect(failedRequestForAgent(current, "backend")).toBe(failed);
  });

  it("returns null once a newer request is running or done", () => {
    const current = {
      ...state(),
      groupRequests: [request("req-failed", "failed"), request("req-new", "running")],
    };
    expect(failedRequestForAgent(current, "backend")).toBeNull();
    expect(failedRequestForAgent({ ...current, groupRequests: [] }, "backend")).toBeNull();
    expect(failedRequestForAgent(current, "other-agent")).toBeNull();
  });
});

describe("zombie running requests blocking manager wakes", () => {
  it("retires older stale running requests on the same agent when a newer turn settles", () => {
    const stale = {
      id: "req-zombie",
      groupId: "team",
      agentId: "backend",
      messageId: "req-zombie",
      text: "Old status wake",
      status: "running" as const,
      createdAt: AT,
      threadId: "t-backend",
      turnMessageId: "turn-missing",
    };
    const newer = startGroupRequest(
      { ...startedState(), groupRequests: [stale] },
      {
        groupId: "team",
        agentId: "backend",
        text: "Why no reply?",
        requestId: "req-newer",
        at: LATER,
        threadId: "t-backend",
        turnMessageId: "turn-newer",
      },
    );
    let nextId = 0;
    const settled = settleGroupRequest(newer, {
      requestId: "req-newer",
      succeeded: true,
      text: "Checked.",
      at: LATER,
      newId: () => `id-${(nextId += 1)}`,
    });
    expect(settled.groupRequests?.find((r) => r.id === "req-zombie")?.status).toBe("stopped");
    expect(isAgentBusy(settled, "backend")).toBe(false);
    const withReply = {
      ...settled,
      agents: settled.agents.map((a) =>
        a.id === "backend" ? { ...a, pendingReplies: [{ fromName: "Dev", text: "Done" }] } : a,
      ),
    };
    expect(inboxTurn(withReply, "backend", "team")).not.toBeNull();
  });

  it("detects orphaned running requests only after the grace window on an idle thread", () => {
    const createdMs = Date.parse(AT);
    const request = {
      status: "running" as const,
      turnMessageId: "turn-missing",
      createdAt: AT,
    };
    const idleView: SessionTurnView = {
      runs: [{ id: "run-other", userMessageId: "turn-other", status: "completed" }],
      messages: [],
    };
    expect(isOrphanedRunningRequest(idleView, request, createdMs + ORPHANED_REQUEST_GRACE_MS)).toBe(
      true,
    );
    expect(
      isOrphanedRunningRequest(idleView, request, createdMs + ORPHANED_REQUEST_GRACE_MS - 1),
    ).toBe(false);
    expect(
      isOrphanedRunningRequest(
        {
          ...idleView,
          runs: [{ id: "run-active", userMessageId: "turn-other", status: "running" }],
        },
        request,
        createdMs + ORPHANED_REQUEST_GRACE_MS,
      ),
    ).toBe(false);
    expect(
      isOrphanedRunningRequest(
        {
          ...idleView,
          runs: [{ id: "run-match", userMessageId: "turn-missing", status: "completed" }],
        },
        request,
        createdMs + ORPHANED_REQUEST_GRACE_MS,
      ),
    ).toBe(false);
    expect(
      isOrphanedRunningRequest(
        idleView,
        {
          ...request,
          interrupted: { status: "interrupted", workSoFar: "" },
        },
        createdMs + ORPHANED_REQUEST_GRACE_MS,
      ),
    ).toBe(false);
  });

  it("retireOrphanedRequest unblocks isAgentBusy and preserves pendingReplies for inboxTurn", () => {
    const base = startedState();
    const zombie = {
      id: "req-zombie",
      groupId: "team",
      agentId: "backend",
      messageId: "req-zombie",
      text: "Old wake",
      status: "running" as const,
      createdAt: AT,
      threadId: "t-backend",
      turnMessageId: "turn-missing",
    };
    const stuck: AgentsWorkspaceState = {
      ...base,
      agents: base.agents.map((a) =>
        a.id === "backend"
          ? { ...a, status: "running", pendingReplies: [{ fromName: "Dev", text: "PR ready" }] }
          : a,
      ),
      groupRequests: [zombie],
    };
    expect(isAgentBusy(stuck, "backend")).toBe(true);
    expect(inboxTurn(stuck, "backend", "team")).toBeNull();

    const retired = retireOrphanedRequest(stuck, "req-zombie", LATER);
    expect(retired.groupRequests?.find((r) => r.id === "req-zombie")?.status).toBe("stopped");
    expect(retired.agents.find((a) => a.id === "backend")?.status).toBe("idle");
    expect(isAgentBusy(retired, "backend")).toBe(false);
    const wake = inboxTurn(retired, "backend", "team");
    expect(wake).not.toBeNull();
    expect(wake?.agentId).toBe("backend");
  });

  it("isOrphanedRunningRequest measures grace window from dispatchedAt when set", () => {
    const createdMs = Date.parse(AT);
    const dispatchedAt = new Date(createdMs + 90_000).toISOString();
    const request = {
      status: "running" as const,
      turnMessageId: "turn-missing",
      createdAt: AT,
      dispatchedAt,
    };
    const idleView: SessionTurnView = {
      runs: [{ id: "run-other", userMessageId: "turn-other", status: "completed" }],
      messages: [],
    };
    expect(isOrphanedRunningRequest(idleView, request, createdMs + 90_000 + 10_000)).toBe(false);
    expect(
      isOrphanedRunningRequest(idleView, request, createdMs + 90_000 + ORPHANED_REQUEST_GRACE_MS),
    ).toBe(true);
  });

  it("retireOrphanedRequest also stops the linked handoff task so memberHasWorkOut unblocks", () => {
    const base = startedState();
    const zombie = {
      id: "req-zombie",
      groupId: "team",
      agentId: "backend",
      messageId: "req-zombie",
      text: "Review PR",
      status: "running" as const,
      createdAt: AT,
      threadId: "t-backend",
      turnMessageId: "turn-missing",
      handoffTaskId: "task-stuck",
    };
    const stuckTask = {
      id: "task-stuck",
      agentId: "backend",
      title: "Review PR",
      status: "running" as const,
      progress: 0,
      startedAt: AT,
      finishedAt: null,
      result: "",
      assignedBy: "lead",
    };
    const stuck: AgentsWorkspaceState = {
      ...base,
      agents: base.agents.map((a) => (a.id === "backend" ? { ...a, status: "running" } : a)),
      tasks: [stuckTask],
      groupRequests: [zombie],
    };
    expect(memberHasWorkOut(stuck, "backend")).toBe(true);

    const retired = retireOrphanedRequest(stuck, "req-zombie", LATER);
    expect(retired.tasks.find((t) => t.id === "task-stuck")).toMatchObject({
      status: "stopped",
      finishedAt: LATER,
    });
    expect(memberHasWorkOut(retired, "backend")).toBe(false);
  });

  it("completeTeamTask marks running or stopped tasks completed and settles linked requests", () => {
    const base = startedState();
    const runningReq = {
      id: "req-1",
      groupId: "team",
      agentId: "backend",
      messageId: "req-1",
      text: "Review PR",
      status: "running" as const,
      createdAt: AT,
      threadId: "t-backend",
      turnMessageId: "turn-1",
      handoffTaskId: "task-1",
    };
    const runningTask = {
      id: "task-1",
      agentId: "backend",
      title: "Review PR",
      status: "running" as const,
      progress: 0,
      startedAt: AT,
      finishedAt: null,
      result: "",
      assignedBy: "lead",
    };
    const state: AgentsWorkspaceState = {
      ...base,
      agents: base.agents.map((a) => (a.id === "backend" ? { ...a, status: "running" } : a)),
      tasks: [runningTask],
      groupRequests: [runningReq],
    };

    const done = completeTeamTask(state, { taskId: "task-1", at: LATER });
    expect(done.groupId).toBe("team");
    expect(done.releasedRequestIds).toEqual(["req-1"]);
    expect(done.interruptedThreadIds).toEqual(["t-backend"]);
    expect(done.state.tasks.find((t) => t.id === "task-1")).toMatchObject({
      status: "completed",
      progress: 100,
      finishedAt: LATER,
    });
    expect(done.state.groupRequests?.find((r) => r.id === "req-1")?.status).toBe("done");
    expect(done.state.agents.find((a) => a.id === "backend")?.status).toBe("idle");
    expect(memberHasWorkOut(done.state, "backend")).toBe(false);

    const stoppedDone = completeTeamTask(
      {
        ...base,
        tasks: [{ ...runningTask, status: "stopped", finishedAt: AT }],
        groupRequests: [{ ...runningReq, interrupted: { status: "Stopped", workSoFar: "" } }],
      },
      { taskId: "task-1", at: LATER },
    );
    expect(stoppedDone.interruptedThreadIds).toEqual([]);
    expect(stoppedDone.releasedRequestIds).toEqual(["req-1"]);
    expect(stoppedDone.state.tasks[0]?.status).toBe("completed");
    expect(stoppedDone.state.groupRequests?.[0]?.interrupted).toBeUndefined();
    expect(memberHasWorkOut(stoppedDone.state, "backend")).toBe(false);
  });
});
