import { describe, expect, it } from "vite-plus/test";

import {
  MAX_HANDOFF_DEPTH,
  finishedRound,
  resultsTurnText,
  sessionTurnText,
  settleGroupRequest,
  startGroupRequest,
  workspaceMessageText,
} from "./groupChat";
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
      expect.objectContaining({ agentId: "three", roundId: "req", depth: 1 }),
    ]);
    expect(notes(settled)).toEqual([
      "Not handed out: @2 is not linked to @4 in the team workflow.",
    ]);
  });

  it("stops a chain of hand-offs at the limit", () => {
    const settled = settleGroupRequest(running("two", MAX_HANDOFF_DEPTH), {
      requestId: "req",
      succeeded: true,
      text: "```tasks\n@3: one more\n```",
      at: AT,
      newId: ids(),
    });

    expect(settled.tasks.some((task) => task.assignedBy === "two")).toBe(false);
    expect(notes(settled)[0]).toMatch(/^Stopped handing out/);
  });

  it("posts a member's answer to a hand-off as a folded result and closes the round", () => {
    const handed = settleGroupRequest(running("two"), {
      requestId: "req",
      succeeded: true,
      text: "```tasks\n@3: write the tests\n```",
      at: AT,
      newId: ids(),
    });
    const task = handed.tasks.find((candidate) => candidate.assignedBy === "two")!;
    expect(finishedRound(handed, "req")).toBeNull();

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
    const done = settleGroupRequest(working, {
      requestId: "req-3",
      succeeded: true,
      text: "Tests written: 4 passing.",
      at: AT,
      newId: ids(),
    });

    const result = (done.messages.team ?? []).find(
      (message) => message.requestId === "req-3" && message.final,
    );
    expect(result).toMatchObject({ kind: "result", senderId: "three" });
    expect(finishedRound(done, "req")).toEqual([
      expect.objectContaining({
        id: task.id,
        status: "completed",
        result: "Tests written: 4 passing.",
      }),
    ]);
    expect(resultsTurnText([{ name: "3", ok: true, text: "Tests written: 4 passing." }])).toContain(
      "@3:\nTests written: 4 passing.",
    );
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

    expect(turn("two")).toContain(
      "You may hand work only to the members linked to you in the workflow: @1, @3.",
    );
    expect(turn("four")).toContain("No one is linked to you in the workflow");
    expect(turn("lead")).toContain("As the deputy you may hand work to any member.");
    expect(turn("two")).toContain("No greetings, thanks, acknowledgements or status pings");
  });
});
