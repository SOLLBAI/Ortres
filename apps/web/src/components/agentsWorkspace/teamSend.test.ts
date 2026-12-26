import { findTeamMessageByRef, teamMessageRef, teamSendTasks } from "@ortres/shared/teamWork";
import { describe, expect, it } from "vite-plus/test";

import {
  inboxTurn,
  mentionTurns,
  repliesBlock,
  reportBackTurn,
  settleGroupRequest,
  startGroupRequest,
  workspaceMessageText,
  type SessionTurnView,
} from "./groupChat";
import { runSends } from "./teamSend";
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

/** The manager "lead" is linked to "two"; "two" to "three"; "four" is linked to nobody. */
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
const pending = (state: AgentsWorkspaceState, id: string) =>
  state.agents.find((agent) => agent.id === id)?.pendingReplies;

describe("team message ids", () => {
  it("shows a message by a short id and finds it again with or without #", () => {
    const messages = [{ id: "agent-mxm1p66i-12-t891f" }, { id: "agent-mxm1p66i-13-a2b3c" }];
    expect(teamMessageRef(messages[0]!.id)).toBe("m2t891f");
    expect(findTeamMessageByRef(messages, "m2t891f")).toBe(messages[0]);
    expect(findTeamMessageByRef(messages, "#M2T891F")).toBe(messages[0]);
    expect(findTeamMessageByRef(messages, "m000000")).toBeNull();
  });
});

describe("reading team_send calls", () => {
  it("keeps the calls the server accepted, with their reply ids", () => {
    const view: SessionTurnView = {
      runs: [],
      messages: [],
      turnItems: [
        {
          runId: "r",
          type: "dynamic_tool",
          status: "completed",
          toolName: "t3-code_team_send",
          input: { message: " @3 please review ", reply: "m2t891f" },
        },
        {
          runId: "r",
          type: "dynamic_tool",
          status: "failed",
          toolName: "mcp__t3-code__team_send",
          input: { message: "refused" },
        },
        {
          runId: "other",
          type: "dynamic_tool",
          status: "completed",
          toolName: "t3-code.team_send",
          input: { message: "another run" },
        },
      ],
    };
    expect(runSends(view, "r")).toEqual([{ message: "@3 please review", reply: "m2t891f" }]);
  });

  it("reads the board cards a team_send hands out by number, dropping malformed ones", () => {
    const view = {
      turnItems: [
        {
          runId: "r",
          type: "dynamic_tool",
          status: "completed",
          toolName: "t3-code_team_send",
          input: {
            message: "do these",
            tasks: [
              { card: 3, to: "@Dev" },
              { card: "4", to: "Dev" },
              { card: 0, to: "Dev" },
              { card: 5, to: " " },
            ],
          },
        },
      ],
    } as unknown as Parameters<typeof runSends>[0];
    expect(runSends(view, "r")).toEqual([{ message: "do these", tasks: [{ card: 3, to: "Dev" }] }]);
  });
});

describe("routing team_send messages by @mention", () => {
  it("tells linked members it mentions and says who it could not reach", () => {
    const settled = settleGroupRequest(running("two"), {
      requestId: "req",
      succeeded: true,
      text: "",
      sends: [{ message: "@3 please review the branch, @4 too" }],
      at: AT,
      newId: ids(),
    });

    const posted = (settled.messages.team ?? []).find(
      (message) => message.role === "agent" && message.text.startsWith("@3 please"),
    );
    expect(posted).toMatchObject({ senderId: "two", visibility: "group" });
    expect(pending(settled, "three")).toEqual([
      {
        fromName: "2",
        text: "@3 please review the branch, @4 too",
        messageId: posted!.id,
        mention: { depth: 1 },
      },
    ]);
    expect(pending(settled, "four")).toBeUndefined();
    expect(notes(settled)).toEqual(["Not told: @2 is not linked to @4 in the team workflow."]);
    // A run that only sent messages keeps its empty last message in its session.
    const final = (settled.messages.team ?? []).find((message) => message.final);
    expect(final?.visibility).toBe("session");
  });

  it("lets the manager reach every member with @all", () => {
    const settled = settleGroupRequest(running("lead"), {
      requestId: "req",
      succeeded: true,
      text: "",
      sends: [{ message: "@all the release is frozen until Friday" }],
      at: AT,
      newId: ids(),
    });
    for (const id of ["two", "three", "four"]) {
      expect(pending(settled, id)).toHaveLength(1);
    }
    expect(pending(settled, "lead")).toBeUndefined();
    expect(notes(settled)).toEqual([]);
  });

  it("keeps the manager's answer to the user in the chat, and its @names are not mentions", () => {
    const settled = settleGroupRequest(running("lead"), {
      requestId: "req",
      succeeded: true,
      text: "Asked @2 to check the branch; @3 already reviewed it.",
      sends: [{ message: "@2 check fix/csv builds" }],
      at: AT,
      newId: ids(),
    });
    const final = (settled.messages.team ?? []).find((message) => message.final);
    expect(final?.visibility).toBe("group");
    expect(pending(settled, "two")).toHaveLength(1);
    expect(pending(settled, "three")).toBeUndefined();
  });

  it("ignores @all from a member that is not the manager", () => {
    const settled = settleGroupRequest(running("two"), {
      requestId: "req",
      succeeded: true,
      text: "",
      sends: [{ message: "@all hello" }],
      at: AT,
      newId: ids(),
    });
    expect(pending(settled, "three")).toBeUndefined();
    expect(pending(settled, "four")).toBeUndefined();
  });

  it("quotes the message it answers and tells its sender", () => {
    const asked = settleGroupRequest(running("lead"), {
      requestId: "req",
      succeeded: true,
      text: "",
      sends: [{ message: "@2 which branch has the fix?" }],
      at: AT,
      newId: ids(),
    });
    const question = (asked.messages.team ?? []).find((message) =>
      message.text.startsWith("@2 which"),
    )!;
    const answering = startGroupRequest(asked, {
      groupId: "team",
      agentId: "two",
      text: "answer it",
      requestId: "req-2",
      at: AT,
      threadId: "t2",
      hidden: true,
    });
    const answered = settleGroupRequest(answering, {
      requestId: "req-2",
      succeeded: true,
      text: "",
      sends: [{ message: "fix/csv-export", reply: `#${teamMessageRef(question.id)}` }],
      at: AT,
      newId: () => `answer-${Math.random().toString(36).slice(2)}`,
    });
    const reply = (answered.messages.team ?? []).find(
      (message) => message.text === "fix/csv-export",
    );
    expect(reply).toMatchObject({ replyToId: question.id, recipientId: "lead" });
    expect(pending(answered, "lead")).toEqual([
      expect.objectContaining({ text: "fix/csv-export", messageId: reply!.id }),
    ]);
  });

  it("reports a hand-off through team_send and still posts the run's last message", () => {
    const handed = settleGroupRequest(running("lead"), {
      requestId: "req",
      succeeded: true,
      text: "```tasks\n@2: fix the export\n```",
      at: AT,
      newId: ids(),
    });
    const task = handed.tasks.find((candidate) => candidate.assignedBy === "lead")!;
    const working = startGroupRequest(handed, {
      groupId: "team",
      agentId: "two",
      text: task.title,
      requestId: "req-2",
      at: AT,
      threadId: "t2",
      handoff: { fromAgentId: "lead", taskId: task.id },
      depth: 1,
    });
    const done = settleGroupRequest(working, {
      requestId: "req-2",
      succeeded: true,
      text: "Let me write the summary now.",
      sends: [
        { message: "Export fixed on fix/csv, commit abc123.", reply: teamMessageRef("req-2") },
      ],
      at: AT,
      newId: () => `done-${Math.random().toString(36).slice(2)}`,
    });

    expect(done.tasks.find((candidate) => candidate.id === task.id)).toMatchObject({
      status: "completed",
      result: "Export fixed on fix/csv, commit abc123.\n\nLet me write the summary now.",
    });
    expect(pending(done, "lead")).toEqual([
      expect.objectContaining({
        fromName: "2",
        text: "Export fixed on fix/csv, commit abc123.\n\nLet me write the summary now.",
      }),
    ]);
    const final = (done.messages.team ?? []).find(
      (message) => message.requestId === "req-2" && message.final,
    );
    expect(final?.visibility).toBe("group");
  });

  it("still forwards the last message when no team_send reports to whoever asked", () => {
    const handed = settleGroupRequest(running("lead"), {
      requestId: "req",
      succeeded: true,
      text: "```tasks\n@2: fix the export\n```",
      at: AT,
      newId: ids(),
    });
    const task = handed.tasks.find((candidate) => candidate.assignedBy === "lead")!;
    const working = startGroupRequest(handed, {
      groupId: "team",
      agentId: "two",
      text: task.title,
      requestId: "req-2",
      at: AT,
      threadId: "t2",
      handoff: { fromAgentId: "lead", taskId: task.id },
      depth: 1,
    });
    const done = settleGroupRequest(working, {
      requestId: "req-2",
      succeeded: true,
      text: "Fixed on fix/csv.",
      sends: [{ message: "@3 can you review fix/csv?" }],
      at: AT,
      newId: () => `done-${Math.random().toString(36).slice(2)}`,
    });
    expect(pending(done, "lead")).toEqual([expect.objectContaining({ text: "Fixed on fix/csv." })]);
    expect(pending(done, "three")).toEqual([
      expect.objectContaining({ text: "@3 can you review fix/csv?" }),
    ]);
    const final = (done.messages.team ?? []).find(
      (message) => message.requestId === "req-2" && message.final,
    );
    expect(final?.visibility).toBe("group");
  });

  it("reports the messages of a run that wrote nothing else and named nobody who asked", () => {
    const handed = settleGroupRequest(running("lead"), {
      requestId: "req",
      succeeded: true,
      text: "```tasks\n@2: fix the export\n```",
      at: AT,
      newId: ids(),
    });
    const task = handed.tasks.find((candidate) => candidate.assignedBy === "lead")!;
    const working = startGroupRequest(handed, {
      groupId: "team",
      agentId: "two",
      text: task.title,
      requestId: "req-2",
      at: AT,
      threadId: "t2",
      handoff: { fromAgentId: "lead", taskId: task.id },
      depth: 1,
    });
    const done = settleGroupRequest(working, {
      requestId: "req-2",
      succeeded: true,
      silent: true,
      text: "",
      sends: [{ message: "Export fixed on fix/csv, commit abc123." }],
      at: AT,
      newId: () => `done-${Math.random().toString(36).slice(2)}`,
    });
    expect(done.tasks.find((candidate) => candidate.id === task.id)?.result).toBe(
      "Export fixed on fix/csv, commit abc123.",
    );
    expect(pending(done, "lead")).toEqual([
      expect.objectContaining({ text: "Export fixed on fix/csv, commit abc123." }),
    ]);
    expect(reportBackTurn(done, "req-2")?.agentId).toBe("lead");
  });

  it("does not wake mentioned members past the team's hand-off limit", () => {
    const settled = settleGroupRequest(running("two", 99), {
      requestId: "req",
      succeeded: true,
      text: "",
      sends: [{ message: "@3 again" }],
      at: AT,
      newId: ids(),
    });
    expect(pending(settled, "three")).toBeUndefined();
    expect(notes(settled).some((note) => note.startsWith("Not told: this request"))).toBe(true);
  });
});

describe("waking a mentioned member", () => {
  it("wakes a free member with the mention and its message id", () => {
    const settled = settleGroupRequest(running("two"), {
      requestId: "req",
      succeeded: true,
      text: "",
      sends: [{ message: "@3 please review" }],
      at: AT,
      newId: ids(),
    });
    const turns = mentionTurns(settled, "req");
    expect(turns).toEqual([
      expect.objectContaining({ agentId: "three", depth: 1, stillWorking: false }),
    ]);
    expect(turns[0]!.text).toMatch(/^\[@2 mentioned you in the team chat\]/);
    expect(inboxTurn(settled, "three", "team")?.agentId).toBe("three");
    const replies = pending(settled, "three")!;
    expect(repliesBlock(replies)).toContain(`#${teamMessageRef(replies[0]!.messageId!)} @2:`);
  });
});

describe("answering a message from the manager", () => {
  const start = (state: AgentsWorkspaceState, turn: ReturnType<typeof inboxTurn>, id: string) =>
    startGroupRequest(state, { ...turn!, hidden: true, requestId: id, at: AT });
  /** The manager wrote `@all`; member "two" is woken for it. */
  const woken = () => {
    const told = settleGroupRequest(running("lead"), {
      requestId: "req",
      succeeded: true,
      text: "",
      sends: [{ message: "@all go on with your work, do not build locally" }],
      at: AT,
      newId: ids(),
    });
    return start(told, inboxTurn(told, "two", "team"), "woken");
  };

  it("wakes the manager with the member's answer, also when it does not write @manager", () => {
    const settled = settleGroupRequest(woken(), {
      requestId: "woken",
      succeeded: true,
      text: "#2705 is done: PR 3872. Ready for the next task.",
      at: AT,
      newId: ids(),
    });
    expect(pending(settled, "lead")).toEqual([
      expect.objectContaining({
        fromName: "2",
        text: "#2705 is done: PR 3872. Ready for the next task.",
        mention: { depth: 0, report: true },
      }),
    ]);
    const turns = mentionTurns(settled, "woken").filter((turn) => turn.agentId === "lead");
    expect(turns).toEqual([expect.objectContaining({ depth: 0 })]);
    expect(turns[0]!.text).toMatch(/^\[@2 answered your message in the team chat\]/);
    expect(turns[0]!.answersManager).toBeUndefined();
  });

  it("still wakes the manager when a late reply to a reported round came in with it", () => {
    const settled = settleGroupRequest(woken(), {
      requestId: "woken",
      succeeded: true,
      text: "#2705 is done: PR 3872.",
      at: AT,
      newId: ids(),
    });
    const late = {
      ...settled,
      tasks: [
        { id: "old", agentId: "three", title: "Old", status: "completed", assignedBy: "lead" },
      ] as unknown as AgentsWorkspaceState["tasks"],
      agents: settled.agents.map((agent) =>
        agent.id === "lead"
          ? {
              ...agent,
              reportedTaskIds: ["old"],
              pendingReplies: [...agent.pendingReplies!, { fromName: "3", text: "Late reply" }],
            }
          : agent,
      ),
    };
    expect(inboxTurn(late, "lead", "team")?.text).toMatch(/^\[@2 answered your message/);
  });

  it("tells the manager once when the member also wrote @manager", () => {
    const settled = settleGroupRequest(woken(), {
      requestId: "woken",
      succeeded: true,
      text: "Reported.",
      sends: [{ message: "@1 #2705 is done: PR 3872" }],
      at: AT,
      newId: ids(),
    });
    expect(pending(settled, "lead")).toHaveLength(1);
    expect(pending(settled, "lead")![0]!.text).toContain("@1 #2705 is done: PR 3872");
  });

  it("stays quiet when the member had nothing to say", () => {
    const settled = settleGroupRequest(woken(), {
      requestId: "woken",
      succeeded: true,
      silent: true,
      text: "",
      at: AT,
      newId: ids(),
    });
    expect(pending(settled, "lead")).toBeUndefined();
  });

  it("does not send the manager's own answer back to the members", () => {
    const answered = settleGroupRequest(woken(), {
      requestId: "woken",
      succeeded: true,
      text: "Done.",
      at: AT,
      newId: ids(),
    });
    const lead = start(answered, inboxTurn(answered, "lead", "team"), "lead-turn");
    const settled = settleGroupRequest(lead, {
      requestId: "lead-turn",
      succeeded: true,
      text: "@2 finished; nothing is left.",
      at: AT,
      newId: ids(),
    });
    expect(mentionTurns(settled, "lead-turn").map((turn) => turn.agentId)).not.toContain("two");
  });

  it("does not wake the manager for a message from another member", () => {
    const told = settleGroupRequest(running("two"), {
      requestId: "req",
      succeeded: true,
      text: "",
      sends: [{ message: "@3 which port does the server use?" }],
      at: AT,
      newId: ids(),
    });
    const settled = settleGroupRequest(start(told, inboxTurn(told, "three", "team"), "q"), {
      requestId: "q",
      succeeded: true,
      text: "Port 3773.",
      at: AT,
      newId: ids(),
    });
    expect(pending(settled, "lead")).toBeUndefined();
  });
});

describe("handing out work with team_send", () => {
  it("reads one task per @name: line, each with the shared brief", () => {
    expect(
      teamSendTasks(
        [
          "Fix each issue on its own branch, open a PR, and report its link.",
          "@Kilo Code 2: #12 'CSV export drops rows'",
          "- @Kilo Code 3: #13 'Login loops'",
          "@all: nothing here is a task",
          "```",
          "@4: inside a code block",
          "```",
        ].join("\n"),
      ),
    ).toEqual({
      brief:
        "Fix each issue on its own branch, open a PR, and report its link.\n@all: nothing here is a task\n```\n@4: inside a code block\n```",
      tasks: [
        expect.objectContaining({ to: "Kilo Code 2" }),
        expect.objectContaining({ to: "Kilo Code 3" }),
      ],
    });
    const { tasks } = teamSendTasks("Report the PR link.\n@2: #12 'CSV export'");
    expect(tasks).toEqual([{ to: "2", task: "#12 'CSV export'\n\nReport the PR link." }]);
    expect(teamSendTasks("@2 can you look?").tasks).toEqual([]);
  });

  it("hands each line to its member as a task, without also telling them as a mention", () => {
    const settled = settleGroupRequest(running("lead"), {
      requestId: "req",
      succeeded: true,
      text: "",
      sends: [{ message: "Open a PR for each and report its link.\n@2: #12 'CSV export'" }],
      at: AT,
      newId: ids(),
    });
    expect(settled.tasks.filter((task) => task.assignedBy === "lead")).toEqual([
      expect.objectContaining({
        agentId: "two",
        title: "#12 'CSV export'\n\nOpen a PR for each and report its link.",
      }),
    ]);
    expect(pending(settled, "two")).toBeUndefined();
    expect(notes(settled)).toEqual([]);
  });

  it("refuses a line for a member the sender is not linked to", () => {
    const settled = settleGroupRequest(running("two"), {
      requestId: "req",
      succeeded: true,
      text: "",
      sends: [{ message: "Be brief.\n@3: write the tests\n@4: review it" }],
      at: AT,
      newId: ids(),
    });
    expect(settled.tasks.filter((task) => task.assignedBy === "two")).toEqual([
      expect.objectContaining({ agentId: "three" }),
    ]);
    expect(notes(settled)).toEqual([
      "Not handed out: @2 is not linked to @4 in the team workflow.",
    ]);
  });
});
