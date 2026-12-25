import { describe, expect, it } from "vite-plus/test";

import type { WorkspaceAgent, WorkspaceEdge, WorkspaceGroup } from "./types";
import {
  shortModelLabel,
  activeMention,
  canAgentMessage,
  derivePipeline,
  formatElapsed,
  insertMentionAt,
  mentionCandidates,
  pipelineState,
  routeMention,
  routeUserMessage,
  teamLeader,
  teamSessions,
  teamStatus,
  teamTaskCount,
} from "./workspaceChat";
import { createAgent } from "./workspaceData";

function agent(id: string, name: string, role: string, status: WorkspaceAgent["status"]) {
  return {
    id,
    name,
    role,
    specialization: role,
    instructions: "",
    status,
    progress: 0,
    currentTask: "",
    providerInstanceId: "",
    providerLabel: "",
    model: "",
    harness: "ACP",
    tools: [],
    skills: [],
    memory: "session",
    executionMode: "supervised",
    maxDelegationDepth: 2,
    parentId: null,
    groupId: "team",
    worktree: "",
    artifacts: [],
    color: "#5b8cff",
    x: 0,
    y: 0,
    collapsed: false,
    createdAt: "2026-01-01T00:00:00.000Z",
  } satisfies WorkspaceAgent;
}

function edge(source: string, target: string): WorkspaceEdge {
  return { id: `${source}-${target}`, source, target, kind: "delegation", condition: "always" };
}

describe("workspace chat logic", () => {
  it("derives pipeline stages from workflow edges", () => {
    const lead = agent("lead", "Lead", "Project Manager", "running");
    const backend = agent("backend", "Backend Agent", "Backend Agent", "planning");
    const frontend = agent("frontend", "Frontend Agent", "Frontend Agent", "idle");
    const qa = agent("qa", "QA Agent", "QA Agent", "idle");
    const stages = derivePipeline(
      [lead, backend, frontend, qa],
      [edge("lead", "backend"), edge("lead", "frontend"), edge("backend", "qa")],
    );

    expect(stages.map((stage) => stage.agent.id)).toEqual(["lead", "backend", "frontend", "qa"]);
    expect(stages.map((stage) => stage.state)).toEqual(["working", "planning", "queued", "queued"]);
  });

  it("keeps every member when the workflow has a cycle", () => {
    const a = agent("a", "A", "A", "idle");
    const b = agent("b", "B", "B", "idle");
    const stages = derivePipeline([a, b], [edge("a", "b"), edge("b", "a")]);
    expect(stages.map((stage) => stage.agent.id)).toEqual(["a", "b"]);
  });

  it("routes the first mention, using the longest name at that @", () => {
    const lead = agent("lead", "Lead", "Project Manager", "idle");
    const backend = agent("backend", "Backend Agent", "Backend Agent", "idle");
    const backendOps = agent("ops", "Backend Agent Ops", "DevOps Agent", "idle");

    expect(
      routeMention("@Backend Agent Ops check the deploy", [lead, backend, backendOps], lead.id),
    ).toEqual({ targetAgentId: "ops", mention: "Backend Agent Ops" });
    expect(
      routeMention("@Backend Agent ship the API", [lead, backend, backendOps], lead.id),
    ).toEqual({ targetAgentId: "backend", mention: "Backend Agent" });
    const alpha = agent("alpha", "Alpha", "Backend Agent", "idle");
    const bravo = agent("bravo", "Bravo", "Frontend Agent", "idle");
    expect(routeMention("@Alpha then @Bravo", [alpha, bravo], lead.id)).toEqual({
      targetAgentId: "alpha",
      mention: "Alpha",
    });
    expect(routeMention("How is it going?", [lead, backend, backendOps], lead.id)).toEqual({
      targetAgentId: "lead",
      mention: null,
    });
  });

  it("routes the first mention even when a later name is longer", () => {
    const dev = agent("dev", "Dev", "Backend Agent", "idle");
    const devLead = agent("dev-lead", "Dev Lead", "Backend Agent", "idle");
    expect(routeMention("@Dev then @Dev Lead", [devLead, dev], null)).toEqual({
      targetAgentId: "dev",
      mention: "Dev",
    });
  });

  it("needs a non-word character before @ and after the name", () => {
    const qa = agent("qa", "QA", "QA Agent", "idle");
    const dev = agent("dev", "Dev", "Backend Agent", "idle");
    expect(routeMention("mail bob@qa.io", [qa], null)).toEqual({
      targetAgentId: null,
      mention: null,
    });
    expect(routeMention("x@Dev", [dev], null)).toEqual({ targetAgentId: null, mention: null });
    expect(routeMention("@DevOps", [dev], null)).toEqual({ targetAgentId: null, mention: null });
  });

  it("treats accented letters as word characters when checking the boundary", () => {
    const short = agent("t", "T", "QA Agent", "idle");
    const tuan = agent("tuan", "Tuấn", "QA Agent", "idle");
    expect(routeMention("@Tấn", [short], null)).toEqual({ targetAgentId: null, mention: null });
    expect(routeMention("@Tuấn please", [short, tuan], null)).toEqual({
      targetAgentId: "tuan",
      mention: "Tuấn",
    });
  });

  it("resolves duplicate names by the member picked in the mention picker", () => {
    const first = agent("dev-1", "Dev", "Backend Agent", "idle");
    const second = agent("dev-2", "Dev", "Backend Agent", "idle");
    expect(routeMention("@Dev hi", [first, second], null)).toEqual({
      targetAgentId: "dev-1",
      mention: "Dev",
    });
    expect(routeMention("@Dev hi", [first, second], null, "dev-2")).toEqual({
      targetAgentId: "dev-2",
      mention: "Dev",
    });
  });

  it("resolves the explicit leader or the root member", () => {
    const lead = agent("lead", "Lead", "Project Manager", "idle");
    const member = { ...agent("member", "Member", "Backend Agent", "idle"), parentId: lead.id };
    const group: WorkspaceGroup = {
      id: "team",
      name: "Team",
      color: "#fff",
      collapsed: false,
      leaderId: null,
    };
    expect(teamLeader(group, [member, lead])?.id).toBe("lead");
    expect(teamLeader({ ...group, leaderId: "member" }, [member, lead])?.id).toBe("member");
  });

  it("summarizes team status", () => {
    expect(teamStatus([agent("a", "A", "A", "completed"), agent("b", "B", "B", "planning")])).toBe(
      "running",
    );
    expect(teamStatus([agent("a", "A", "A", "completed")])).toBe("completed");
    expect(pipelineState("waiting")).toBe("pending");
  });

  it("treats a failed member nothing waits on as attention, not a blocked team (#866)", () => {
    const settled = [agent("a", "A", "A", "completed"), agent("b", "B", "B", "completed")];
    const failed = [...settled, agent("c", "C", "C", "failed")];
    expect(teamStatus(failed)).toBe("attention");
    // Blocked means work waits on something: a member blocked by its dependency still blocks.
    expect(teamStatus([...settled, agent("c", "C", "C", "blocked")])).toBe("blocked");
    expect(teamStatus([...failed, agent("d", "D", "D", "blocked")])).toBe("blocked");
  });

  it("does not report completed while tasks remain queued/running or replies are pending", () => {
    const done = [
      { ...agent("a", "A", "A", "completed"), groupId: "team" },
      { ...agent("b", "B", "B", "completed"), groupId: "team" },
    ];
    expect(teamStatus(done, undefined, [])).toBe("completed");
    expect(
      teamStatus(done, undefined, [
        {
          id: "t-queued",
          agentId: "b",
          title: "Next task",
          status: "queued",
          progress: 0,
          startedAt: "",
          finishedAt: null,
          result: "",
          queue: { groupId: "team", key: "k1" },
        },
      ]),
    ).toBe("waiting");
    expect(
      teamStatus(done, undefined, [
        {
          id: "t-running",
          agentId: "b",
          title: "Active task",
          status: "running",
          progress: 50,
          startedAt: "",
          finishedAt: null,
          result: "",
        },
      ]),
    ).toBe("running");
    expect(
      teamStatus([{ ...done[0]!, pendingReplies: [{ fromName: "B", text: "Done" }] }, done[1]!]),
    ).toBe("waiting");
  });
});

describe("chat mentions", () => {
  const member = (name: string, harness = "Codex") =>
    createAgent({ name, harness, model: "gpt-5" });

  it("detects the @ being typed at the caret", () => {
    expect(activeMention("hi @Ba", 6)).toEqual({ start: 3, query: "Ba" });
    expect(activeMention("@", 1)).toEqual({ start: 0, query: "" });
    expect(activeMention("mail a@b", 8)).toBeNull();
    expect(activeMention("no mention", 10)).toBeNull();
  });

  it("matches names ignoring case and accents, best first", () => {
    const members = [member("Quản lý"), member("Công nhân"), member("Reviewer", "Claude Code")];
    expect(mentionCandidates(members, "cong").map((agent) => agent.name)).toEqual(["Công nhân"]);
    expect(mentionCandidates(members, "claude").map((agent) => agent.name)).toEqual(["Reviewer"]);
    expect(mentionCandidates(members, "")).toHaveLength(3);
  });

  it("replaces the typed mention with the full name", () => {
    expect(insertMentionAt("hi @co please", { start: 3, query: "co" }, "Công nhân")).toEqual({
      text: "hi @Công nhân please",
      caret: 14,
    });
  });
});

describe("canAgentMessage", () => {
  it("lets agents talk only along links or manager lines", () => {
    const manager = { id: "m", parentId: null };
    const worker = { id: "w", parentId: "m" };
    const other = { id: "o", parentId: null };
    const agents = [manager, worker, other];
    const edges = [{ source: "o", target: "w" }];
    expect(canAgentMessage("w", "m", agents, edges)).toBe(true);
    expect(canAgentMessage("m", "w", agents, edges)).toBe(true);
    expect(canAgentMessage("w", "o", agents, edges)).toBe(true);
    expect(canAgentMessage("m", "o", agents, edges)).toBe(false);
    expect(canAgentMessage("m", "m", agents, edges)).toBe(false);
  });
});

describe("teamSessions", () => {
  it("lists every member, idle and done ones included, in the order added, with their task", () => {
    const running = {
      ...createAgent({
        name: "Backend",
        providerLabel: "Codex",
        harness: "Codex",
        model: "gpt-5",
      }),
      status: "running" as const,
      progress: 60,
    };
    const waiting = { ...createAgent({ name: "Frontend" }), status: "waiting" as const };
    const idle = createAgent({ name: "QA" });
    const done = { ...createAgent({ name: "Docs" }), status: "completed" as const };
    const tasks = [
      {
        id: "t",
        agentId: running.id,
        title: "API login",
        status: "running" as const,
        progress: 60,
        startedAt: "2026-12-01T10:00:00.000Z",
        finishedAt: null,
        result: "",
      },
    ];
    const sessions = teamSessions(
      [waiting, idle, running, { ...done, threadId: "thread-docs" }],
      tasks,
    );
    expect(sessions.map((session) => session.name)).toEqual(["Frontend", "QA", "Backend", "Docs"]);
    expect(sessions.find((session) => session.name === "Backend")).toMatchObject({
      runtime: "Codex · gpt-5",
      taskTitle: "API login",
      progress: 60,
      startedAt: "2026-12-01T10:00:00.000Z",
      threadId: null,
    });
    expect(sessions[3]?.threadId).toBe("thread-docs");
  });

  it("shows each member's role and puts the manager first with its badge", () => {
    const manager = {
      ...createAgent({ name: "Kilo Code 8", role: "Project Manager" }),
      status: "idle" as const,
    };
    const writer = {
      ...createAgent({ name: "Kilo Code 2", role: "Content writer" }),
      status: "running" as const,
    };
    const sessions = teamSessions([writer, manager], [], (agent) => agent.model, {
      deputyId: manager.id,
      leaderId: manager.id,
      ownerIsUser: true,
    });

    expect(sessions.map((session) => session.name)).toEqual(["Kilo Code 8", "Kilo Code 2"]);
    expect(sessions[0]).toMatchObject({ role: "Project Manager", badge: "manager" });
    expect(sessions[1]).toMatchObject({ role: "Content writer", badge: null });
  });

  it("keeps the manager first, then the order members were added, across status changes", () => {
    const manager = createAgent({ name: "Manager", role: "Project Manager" });
    const first = agent("first", "First", "Developer", "idle");
    const second = agent("second", "Second", "Developer", "running");
    const group = { deputyId: manager.id, leaderId: manager.id, ownerIsUser: true };
    const order = (statuses: ReadonlyArray<WorkspaceAgent["status"]>) =>
      teamSessions(
        [first, manager, second].map((member, index) => ({
          ...member,
          status: statuses[index]!,
        })),
        [],
        (member) => member.model,
        group,
      ).map((session) => session.name);

    expect(order(["idle", "idle", "running"])).toEqual(["Manager", "First", "Second"]);
    expect(order(["completed", "running", "idle"])).toEqual(["Manager", "First", "Second"]);
  });

  it("badges the AI leader when the user does not lead the team", () => {
    const leader = createAgent({ name: "Kilo Code 8", role: "Project Manager" });
    const member = createAgent({ name: "Kilo Code 2", role: "Reviewer" });
    const [first] = teamSessions([member, leader], [], (agent) => agent.model, {
      deputyId: null,
      leaderId: leader.id,
      ownerIsUser: false,
    });

    expect(first).toMatchObject({ name: "Kilo Code 8", badge: "leader" });
  });

  it("shows the provider's name, not a stale harness label", () => {
    const cline = {
      ...createAgent({
        name: "Agent A Test",
        role: "Project Manager",
        providerLabel: "Cline",
        harness: "ACP",
        model: "default",
      }),
      groupId: "team-1",
    };
    const [session] = teamSessions([cline], []);
    expect(session?.runtime).toBe("Cline · default");
  });

  it("formats elapsed time", () => {
    const start = "2026-12-01T10:00:00.000Z";
    const at = (seconds: number) => Date.parse(start) + seconds * 1000;
    expect(formatElapsed(start, at(45))).toBe("45s");
    expect(formatElapsed(start, at(12 * 60))).toBe("12m");
    expect(formatElapsed(start, at(125 * 60))).toBe("2h 5m");
  });
});

describe("teamTaskCount", () => {
  it("counts only work handed to members, not the manager's own request", () => {
    const members = [{ id: "manager" }, { id: "worker" }];
    expect(
      teamTaskCount(members, [
        { id: "own", agentId: "manager" },
        { id: "a", agentId: "worker", assignedBy: "manager" },
        { id: "b", agentId: "worker", assignedBy: "manager" },
        { id: "c", agentId: "outsider", assignedBy: "manager" },
        // A card taken back is still one piece of work.
        { id: "a2", agentId: "manager", assignedBy: "manager", supersedes: "a" },
      ]),
    ).toBe(2);
  });
});

describe("shortModelLabel", () => {
  it("keeps only the last part of a routed model id", () => {
    expect(shortModelLabel("Tokenrouter/deepseek/deepseek-v4")).toBe("deepseek-v4");
    expect(shortModelLabel("Claude Sonnet 4.6")).toBe("Claude Sonnet 4.6");
  });
});

describe("routeUserMessage", () => {
  const dev = { id: "dev", name: "Dev" } as WorkspaceAgent;

  it("sends the user's message to the lead, even when it names a member", () => {
    expect(routeUserMessage("@Dev fix it", [dev], "lead")).toEqual({
      targetAgentId: "lead",
      mention: null,
    });
  });

  it("still goes by @name in a team without a lead", () => {
    expect(routeUserMessage("@Dev fix it", [dev], null).targetAgentId).toBe("dev");
  });
});
