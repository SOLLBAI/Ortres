import { describe, expect, it } from "vite-plus/test";

import {
  addTasksToDocument,
  applyWorkflowPreview,
  buildBrief,
  buildMemberBrief,
  cancelRefusal,
  handoffDuplicateRefusal,
  missingCardRefusal,
  removeRefusal,
  returnRefusal,
  handoffRefusal,
  handoffTargetRefusal,
  planTasks,
  previewWorkflow,
  resolveTeamExecutionMode,
  taskPlanProposal,
  upsertProposal,
  type TeamDocument,
  type TeamDocumentAgent,
  type TeamDocumentGroup,
} from "./teamDocument.ts";

const at = "2026-12-05T00:00:00.000Z";

const agent = (
  id: string,
  name: string,
  overrides: Partial<TeamDocumentAgent> = {},
): TeamDocumentAgent => ({
  id,
  name,
  role: "Member",
  providerInstanceId: "codex",
  providerLabel: "Codex",
  harness: "Codex",
  model: "gpt-5",
  skills: [],
  status: "idle",
  currentTask: "",
  progress: 0,
  parentId: null,
  groupId: "team-1",
  instructions: "",
  maxDelegationDepth: 3,
  executionMode: "manual",
  x: 0,
  y: 0,
  ...overrides,
});

const group: TeamDocumentGroup = {
  id: "team-1",
  name: "Delivery",
  description: "Builds the thing",
  leaderId: "m",
  deputyId: "m",
  ownerIsUser: false,
};

const worker = agent("w", "Worker", { parentId: "m", instructions: "Build the backend." });
const other = agent("o", "Other", { parentId: "m", instructions: "Review the work." });

const baseDoc = (overrides: Partial<TeamDocument> = {}): TeamDocument => ({
  version: 1,
  projectId: "project-1",
  agents: [
    agent("m", "Manager", { role: "Manager", parentId: null, instructions: "Manage the team." }),
    worker,
    other,
  ],
  edges: [
    { id: "e1", source: "m", target: "w", kind: "delegation", condition: "always" },
    { id: "e2", source: "m", target: "o", kind: "delegation", condition: "always" },
  ],
  groups: [group],
  tasks: [
    {
      id: "task-1",
      agentId: "w",
      title: "Existing",
      status: "queued",
      progress: 0,
      startedAt: at,
      finishedAt: null,
      result: "",
      assignedBy: "m",
    },
  ],
  proposals: [],
  updatedAt: at,
  ...overrides,
});

describe("team brief", () => {
  it("includes only the team's members, their links and their tasks", () => {
    const doc = baseDoc({
      agents: [...baseDoc().agents, agent("x", "Elsewhere", { groupId: "team-2" })],
      edges: [
        ...baseDoc().edges,
        { id: "e3", source: "m", target: "x", kind: "delegation", condition: "always" },
      ],
      tasks: [
        ...baseDoc().tasks,
        {
          id: "task-2",
          agentId: "x",
          title: "Other team",
          status: "queued",
          progress: 0,
          startedAt: at,
          finishedAt: null,
          result: "",
        },
      ],
    });
    const brief = buildBrief({ doc, group, todos: [] });

    expect(brief.members.map((member) => member.id)).toEqual(["m", "w", "o"]);
    expect(brief.edges.map((edge) => edge.id)).toEqual(["e1", "e2"]);
    expect(brief.tasks.map((task) => task.id)).toEqual(["task-1"]);
    expect(brief.allowedContacts.m).toEqual(["w", "o"]);
    expect(brief.allowedContacts.w).toEqual(["m"]);
    expect(brief.workflowMermaid).toContain("Manager");
    expect(brief.members.find((member) => member.id === "m")?.instructions).toBe(
      "Manage the team.",
    );
    expect(brief.members.find((member) => member.id === "w")?.instructions).toBe(
      "Build the backend.",
    );
    expect(brief.workflowNodeIds).toEqual({ m: "manager", w: "worker", o: "other" });
  });

  it("gives a member only itself, its tasks and the contacts it may reach", () => {
    const brief = buildMemberBrief({ doc: baseDoc(), group, memberId: "w" });
    expect(brief?.member.id).toBe("w");
    expect(brief?.member.instructions).toBe("Build the backend.");
    expect(brief?.tasks.map((task) => task.id)).toEqual(["task-1"]);
    expect(brief?.allowedContacts).toEqual({ w: ["m"] });
    expect(brief?.contacts.map((contact) => contact.id)).toEqual(["m"]);
  });
});

describe("task plans", () => {
  it("creates queued tasks with dependencies and links to a project todo", () => {
    const planned = planTasks({
      doc: baseDoc(),
      group,
      callerMemberId: "m",
      goal: "Ship it",
      plan: [
        {
          key: "api",
          title: "Build the API",
          assigneeId: "w",
          priority: "high",
          parentTodoId: "task-1",
        },
        {
          key: "ui",
          title: "Build the UI",
          assigneeId: "o",
          priority: "medium",
          dependsOn: ["api"],
        },
      ],
      at,
    });

    expect(planned.ok).toBe(true);
    expect(planned.tasks).toHaveLength(2);
    expect(planned.tasks[0]).toMatchObject({
      agentId: "w",
      status: "queued",
      assignedBy: "m",
      parentTodoId: "task-1",
    });
    expect(planned.tasks[1]?.dependsOn).toEqual([planned.tasks[0]?.id]);
    const next = addTasksToDocument(baseDoc(), planned.tasks, at);
    expect(next.tasks).toHaveLength(3);
  });

  it("rejects an unknown member, a cycle and an unauthorized assignee", () => {
    const unknown = planTasks({
      doc: baseDoc(),
      group,
      callerMemberId: "m",
      goal: "Ship it",
      plan: [{ key: "a", title: "A", assigneeId: "nobody", priority: "low" }],
      at,
    });
    expect(unknown.ok).toBe(false);
    expect(unknown.issues.map((issue) => issue.code)).toContain("unknown-member");

    const cycle = planTasks({
      doc: baseDoc(),
      group,
      callerMemberId: "m",
      goal: "Ship it",
      plan: [
        { key: "a", title: "A", assigneeId: "w", priority: "low", dependsOn: ["b"] },
        { key: "b", title: "B", assigneeId: "w", priority: "low", dependsOn: ["a"] },
      ],
      at,
    });
    expect(cycle.ok).toBe(false);
    expect(cycle.issues.map((issue) => issue.code)).toContain("cycle");

    const memberPlan = planTasks({
      doc: baseDoc(),
      group,
      callerMemberId: "w",
      goal: "Ship it",
      plan: [{ key: "a", title: "A", assigneeId: "o", priority: "low" }],
      at,
    });
    expect(memberPlan.ok).toBe(false);
    expect(memberPlan.issues.map((issue) => issue.code)).toContain("unauthorized-assignee");
  });

  it("retrying the same plan creates nothing twice", () => {
    const input = {
      doc: baseDoc(),
      group,
      callerMemberId: "m",
      goal: "Ship it",
      plan: [{ key: "a", title: "A", assigneeId: "w", priority: "medium" as const }],
      at,
    };
    const first = planTasks(input);
    const withTasks = addTasksToDocument(input.doc, first.tasks, at);
    const retry = planTasks({ ...input, doc: withTasks });
    expect(retry.tasks).toEqual([]);
    expect(retry.signature).toBe(first.signature);
    expect(addTasksToDocument(withTasks, retry.tasks, at).tasks).toHaveLength(2);
  });

  it("stores a plan as a proposal when the team requires approval", () => {
    const planned = planTasks({
      doc: baseDoc(),
      group,
      callerMemberId: "m",
      goal: "Ship it",
      plan: [{ key: "a", title: "A", assigneeId: "w", priority: "medium" }],
      at,
    });
    const proposal = taskPlanProposal({
      group: { ...group, requireApproval: true },
      managerId: "m",
      goal: "Ship it",
      tasks: planned.tasks,
      signature: planned.signature,
      at,
    });
    const first = upsertProposal(baseDoc(), proposal, at);
    const again = upsertProposal(first.doc, proposal, at);
    expect(first.existing).toBe(false);
    expect(again.existing).toBe(true);
    expect(again.doc.proposals).toHaveLength(1);
  });
});

describe("workflow", () => {
  it("validates against existing members and reports unknown nodes", () => {
    const preview = previewWorkflow({
      doc: baseDoc(),
      group,
      source: `flowchart LR
        m["Manager"] -->|delegates| w["Worker"]
        m -->|delegates| ghost["Ghost"]`,
    });
    expect(preview.ok).toBe(false);
    expect(preview.issues.some((issue) => issue.includes("Unknown members: Ghost"))).toBe(true);
  });

  it("applies valid links and retrying replaces them instead of duplicating", () => {
    const source = `flowchart LR
      m["Manager"] -->|delegates| w["Worker"]
      m -->|delegates| o["Other"]`;
    const preview = previewWorkflow({ doc: baseDoc(), group, source });
    expect(preview.ok).toBe(true);
    const applied = applyWorkflowPreview(baseDoc(), group, preview, at);
    expect(applied.edges.map((edge) => `${edge.source}>${edge.target}`)).toEqual(["m>w", "m>o"]);
    const retried = applyWorkflowPreview(applied, group, preview, at);
    expect(retried.edges.map((edge) => `${edge.source}>${edge.target}`)).toEqual(["m>w", "m>o"]);
  });

  it("accepts a delegate and reports-to pair without a cap", () => {
    const preview = previewWorkflow({
      doc: baseDoc(),
      group,
      source: `flowchart LR
        m["Manager"] -->|delegates| w["Worker"]
        w -->|reports to| m`,
    });
    expect(preview.ok).toBe(true);
  });

  it("still refuses an uncapped loop when another loop in the group is capped", () => {
    const preview = previewWorkflow({
      doc: baseDoc(),
      group,
      source: `flowchart LR
        m["Manager"] -->|delegates max 3| w["Worker"]
        w -->|delegates| m
        m -->|delegates| o["Other"]
        o -->|delegates| m`,
    });
    expect(preview.ok).toBe(false);
    const issue = preview.issues.find((candidate) => candidate.startsWith("unbounded-loop:"));
    expect(issue).toBeDefined();
    expect(issue).toContain("Manager");
    expect(issue).toContain("Other");
  });

  it("refuses an uncapped loop", () => {
    const preview = previewWorkflow({
      doc: baseDoc(),
      group,
      source: `flowchart LR
        m["Manager"] -->|delegates| w["Worker"]
        w -->|delegates| m`,
    });
    expect(preview.ok).toBe(false);
    expect(preview.issues.some((issue) => issue.startsWith("unbounded-loop:"))).toBe(true);
  });
});

describe("hand-off limit", () => {
  const request = (depth: number, overrides: Record<string, unknown> = {}) => ({
    id: `r-${depth}`,
    groupId: "team-1",
    agentId: "m",
    threadId: "thread-m",
    status: "running",
    depth,
    ...overrides,
  });

  it("refuses a hand-off past the team's limit, so the manager knows nothing went out", () => {
    const doc = baseDoc({ groupRequests: [request(6)] });
    expect(handoffRefusal(doc, group, "m", "thread-m")).toContain("Not sent");
    expect(handoffRefusal(baseDoc({ groupRequests: [request(5)] }), group, "m", "thread-m")).toBe(
      null,
    );
  });

  it("uses the team's own limit", () => {
    const doc = baseDoc({ groupRequests: [request(2)] });
    expect(
      handoffRefusal(doc, { ...group, handoffLimit: 2 } as TeamDocumentGroup, "m", "thread-m"),
    ).not.toBe(null);
    expect(
      handoffRefusal(doc, { ...group, handoffLimit: 3 } as TeamDocumentGroup, "m", "thread-m"),
    ).toBe(null);
  });

  it("lets the hand-off through when no running request is known", () => {
    expect(handoffRefusal(baseDoc(), group, "m", "thread-m")).toBe(null);
    const finished = baseDoc({ groupRequests: [request(9, { status: "done" })] });
    expect(handoffRefusal(finished, group, "m", "thread-m")).toBe(null);
  });
});

describe("team access levels", () => {
  it("resolves a following member to the team default and keeps explicit choices", () => {
    expect(
      resolveTeamExecutionMode(
        { executionMode: "supervised", followsTeamAccess: true },
        { defaultExecutionMode: "autonomous" },
      ),
    ).toBe("autonomous");
    expect(
      resolveTeamExecutionMode(
        { executionMode: "manual", followsTeamAccess: false },
        { defaultExecutionMode: "autonomous" },
      ),
    ).toBe("manual");
    expect(resolveTeamExecutionMode({ executionMode: "manual", followsTeamAccess: true }, {})).toBe(
      "manual",
    );
  });
});

describe("one task at a time per member", () => {
  const running = (agentId: string) => ({
    id: `r-${agentId}`,
    groupId: "team-1",
    agentId,
    threadId: `thread-${agentId}`,
    status: "running",
    depth: 0,
  });

  it("refuses a call that gives one member two tasks", () => {
    const refusal = handoffTargetRefusal(baseDoc(), group, "m", ["Worker", "Other", "@worker"]);
    expect(refusal).toContain("Not sent");
    expect(refusal).toContain("Worker");
    expect(refusal).not.toContain("Other");
  });

  it("refuses a member the user paused, with the pause named", () => {
    const doc = baseDoc({
      agents: [
        { id: "m", name: "Manager", groupId: "team-1" },
        { id: "w", name: "Worker", groupId: "team-1", pausedByUser: true },
        { id: "o", name: "Other", groupId: "team-1" },
      ] as never,
    });
    const refusal = handoffTargetRefusal(doc, group, "m", ["Worker"]);
    expect(refusal).toContain("Worker is paused by the user");
    expect(refusal).toContain("give the work to another member");
    expect(handoffTargetRefusal(doc, group, "m", ["Other"])).toBe(null);
  });

  it("refuses a member still working on a task, and lets free members through", () => {
    const doc = baseDoc({ groupRequests: [running("m"), running("w")] });
    const refusal = handoffTargetRefusal(doc, group, "m", ["Worker"]);
    expect(refusal).toContain("Worker still works");
    // A correction cannot queue behind the run it corrects: team_cancel stops it first.
    expect(refusal).toContain("team_cancel");
    expect(refusal).toContain("hand it out when the reply comes back");
    expect(handoffTargetRefusal(doc, group, "m", ["Other"])).toBe(null);
    const done = baseDoc({ groupRequests: [{ ...running("w"), status: "done" }], tasks: [] });
    expect(handoffTargetRefusal(done, group, "m", ["Worker"])).toBe(null);
  });

  it("refuses a member with a task still waiting for it, like the browser does", () => {
    const task = {
      id: "t-w",
      agentId: "w",
      title: "Fix the build",
      status: "queued" as const,
      progress: 0,
      startedAt: "2026-01-01T00:00:00.000Z",
      finishedAt: null,
      result: "",
    };
    const doc = baseDoc({ tasks: [task] });
    expect(handoffTargetRefusal(doc, group, "m", ["Worker"])).toContain("Worker still works");
    const failed = baseDoc({ tasks: [{ ...task, status: "failed" as const }] });
    expect(handoffTargetRefusal(failed, group, "m", ["Worker"])).toBe(null);
  });
});

describe("one member per task", () => {
  const running = (agentId: string, text: string, extra: Record<string, unknown> = {}) => ({
    id: `r-${agentId}`,
    groupId: "team-1",
    agentId,
    threadId: `thread-${agentId}`,
    status: "running",
    depth: 1,
    text,
    ...extra,
  });
  const issue = "Fix GitHub issue #565: Timeline minimap shows every prompt";
  const card = (agentId: string, status: "running" | "queued" | "completed" = "running") => ({
    id: `t-${agentId}`,
    agentId,
    title: issue,
    status,
    progress: 0,
    startedAt: at,
    finishedAt: null,
    result: "",
    card: 5,
  });

  it("refuses handing a card another member holds, but never look-alike work", () => {
    const doc = baseDoc({ tasks: [card("w")] });
    const refusal = handoffDuplicateRefusal(doc, group, "m", [
      { to: "Other", task: "Continue card #5 on branch fix/issue-565." },
    ]);
    expect(refusal).toContain("Worker already holds card #5");
    expect(refusal).toContain("end your turn without writing anything");
    // The same issue without naming the card is a card of its own.
    expect(handoffDuplicateRefusal(doc, group, "m", [{ to: "Other", task: issue }])).toBe(null);
    // The member holding it may get it again.
    expect(
      handoffDuplicateRefusal(doc, group, "m", [{ to: "Worker", task: "card #5: go on" }]),
    ).toBe(null);
  });

  it("lets a held run's card go to someone else, and a finished one", () => {
    const held = baseDoc({
      tasks: [card("w")],
      groupRequests: [running("w", issue, { interrupted: { status: "interrupted" } })],
    });
    expect(handoffDuplicateRefusal(held, group, "m", [{ to: "Other", task: "card #5" }])).toBe(
      null,
    );
    const done = baseDoc({ tasks: [card("w", "completed")] });
    expect(handoffDuplicateRefusal(done, group, "m", [{ to: "Other", task: "card #5" }])).toBe(
      null,
    );
  });

  it("lets a manager hand on the card its own take-over holds", () => {
    const doc = baseDoc({ tasks: [card("m")] });
    expect(handoffDuplicateRefusal(doc, group, "m", [{ to: "Worker", task: "card #5" }])).toBe(
      null,
    );
  });

  it("refuses one call that gives one card to two members", () => {
    const refusal = handoffDuplicateRefusal(baseDoc(), group, "m", [
      { to: "Worker", task: "card #5: the fix" },
      { to: "Other", task: "card #5: the same fix" },
    ]);
    expect(refusal).toContain("gives card #5");
    expect(refusal).toContain("more than one member");
    // Five members each building a UI variant are five cards.
    expect(
      handoffDuplicateRefusal(baseDoc(), group, "m", [
        { to: "Worker", task: "Build a landing page variant" },
        { to: "Other", task: "Build a landing page variant" },
      ]),
    ).toBe(null);
  });
});

describe("the manager cancels a member's run", () => {
  const running = (agentId: string) => ({
    id: `r-${agentId}`,
    groupId: "team-1",
    agentId,
    threadId: `thread-${agentId}`,
    status: "running",
    depth: 1,
  });

  it("lets the manager cancel a working member", () => {
    const doc = baseDoc({ groupRequests: [running("w")] });
    expect(cancelRefusal(doc, group, "m", ["@worker"])).toBe(null);
  });

  it("refuses others, unknown names, and members with nothing running", () => {
    const doc = baseDoc({ groupRequests: [running("w")] });
    expect(cancelRefusal(doc, group, "w", ["Other"])).toContain("Only the team manager");
    expect(cancelRefusal(doc, group, "m", ["Nobody"])).toContain("not a member you can cancel");
    expect(cancelRefusal(doc, group, "m", ["Manager"])).toContain("not a member you can cancel");
    expect(cancelRefusal(doc, group, "m", ["Worker", "Other"])).toContain("Other has no run going");
  });
});

describe("board cards handed out and returned by number", () => {
  const onCard = (
    id: string,
    agentId: string,
    card: number,
    extra: Partial<TeamDocument["tasks"][number]> = {},
  ) => ({
    id,
    agentId,
    title: "Fix the login",
    status: "running" as const,
    progress: 0,
    startedAt: at,
    finishedAt: null,
    result: "",
    card,
    ...extra,
  });

  it("refuses a card that is not on the team's board", () => {
    const doc = baseDoc({ tasks: [onCard("t1", "w", 3)] });
    expect(missingCardRefusal(doc, group, "hand", [3])).toBe(null);
    expect(missingCardRefusal(doc, group, "hand", [3, 9])).toContain("card #9 is not on");
  });

  it.each(["running", "completed"] as const)(
    "goes by a card's work, not by the manager's %s turn about it",
    (status) => {
      const failed = onCard("t1", "w", 3, { status: "failed", assignedBy: "m" });
      const told = onCard("turn", "m", 3, { status, takeover: true });
      const doc = baseDoc({ tasks: [failed, told] });
      expect(removeRefusal(doc, group, ["card #3"], new Map())).toBe(null);
      expect(returnRefusal(doc, group, "m", [3])).toBe(null);
      const handedToManager = baseDoc({ tasks: [failed, { ...told, assignedBy: "w" }] });
      expect(
        [
          removeRefusal(handedToManager, group, ["card #3"], new Map()),
          returnRefusal(handedToManager, group, "m", [3]),
        ].filter((refusal) => refusal !== null),
      ).toHaveLength(1);
    },
  );

  it("does not remove a card while a member works on it for the user, or its run waits", () => {
    const failed = onCard("t1", "w", 3, { status: "failed", assignedBy: "m" });
    const asked = onCard("asked", "o", 3, { title: "@o finish card #3" });
    const remove = (doc: TeamDocument) => removeRefusal(doc, group, ["card #3"], new Map());
    expect(remove(baseDoc({ tasks: [failed, asked] }))).toContain("still working on: card #3");
    const run = { id: "r1", agentId: "w", handoffTaskId: "t1", status: "running" };
    const held = { ...baseDoc({ tasks: [failed] }), groupRequests: [{ ...run, interrupted: {} }] };
    expect(remove(held)).toContain("still working on: card #3");
  });

  it("does not take the manager's own turn about a card for work on it", () => {
    const asked = onCard("asked", "m", 3, { title: "@m remove card #3" });
    const about = (card: Partial<TeamDocument["tasks"][number]>) =>
      baseDoc({ tasks: [onCard("t1", "w", 3, { assignedBy: "m", ...card }), asked] });
    const remove = (doc: TeamDocument) => removeRefusal(doc, group, ["card #3"], new Map());
    const giveBack = (doc: TeamDocument) => returnRefusal(doc, group, "m", [3]);
    const waiting = about({ status: "queued", queue: { groupId: group.id, key: "k" } as never });
    expect(remove(about({ status: "failed" }))).toBe(null);
    expect(remove(waiting)).toBe(null);
    expect(remove(about({}))).toContain("still working on: card #3");
    expect(giveBack(about({}))).toBe(null);
    expect(giveBack(waiting)).toContain("already in To do");
    expect(giveBack(about({ status: "completed" }))).toContain("card #3 is Done");
    // Nobody else is on this card: the manager's turn is all there is to it.
    expect(remove(baseDoc({ tasks: [asked] }))).toContain("still working on: card #3");
  });

  it("lets only the manager return a card a member holds, not one already in To do", () => {
    const doc = baseDoc({
      tasks: [
        onCard("t1", "w", 3),
        onCard("t2", "o", 4, { returned: true, status: "failed" }),
        onCard("t3", "o", 6, { returned: true, status: "completed" }),
        onCard("q1", "m", 5, {
          status: "queued",
          queue: { groupId: group.id, key: "later" } as never,
        }),
      ],
    });
    expect(returnRefusal(doc, group, "m", [3])).toBe(null);
    expect(returnRefusal(doc, group, "w", [3])).toBe("Only the team manager can return a card.");
    expect(returnRefusal(doc, group, "m", [4])).toContain("already in To do");
    expect(returnRefusal(doc, group, "m", [5])).toContain("already in To do");
    expect(returnRefusal(doc, group, "m", [6])).toContain("card #6 is Done");
    expect(returnRefusal(doc, group, "m", [8])).toContain("card #8 is not on");
  });
});
