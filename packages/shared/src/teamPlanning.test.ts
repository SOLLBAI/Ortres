import { describe, expect, it } from "vite-plus/test";

import {
  buildTeamBrief,
  memberAllowedContacts,
  validateTaskPlan,
  type TaskPlanItem,
  type TeamBriefEdge,
  type TeamBriefMember,
} from "./teamPlanning.ts";

const members: ReadonlyArray<TeamBriefMember> = [
  {
    id: "mgr",
    name: "Deputy",
    role: "Project Manager",
    skills: ["planning"],
    status: "idle",
    instructions: "Plan the team's work and hand tasks out.",
  },
  { id: "a", name: "Backend", role: "Engineer", skills: ["oauth"], status: "running" },
  { id: "b", name: "Frontend", role: "Engineer", skills: ["react"], status: "idle" },
  { id: "c", name: "QA", role: "Reviewer", skills: ["testing"], status: "waiting" },
];

const edges: ReadonlyArray<TeamBriefEdge> = [
  { id: "e1", source: "mgr", target: "a", kind: "delegation" },
  { id: "e2", source: "mgr", target: "b", kind: "delegation" },
  { id: "e3", source: "a", target: "c", kind: "communication" },
  // Any link counts, either way: a dependency edge still lets the two members work together.
  { id: "e4", source: "b", target: "a", kind: "dependency" },
  { id: "e5", source: "a", target: "gone", kind: "delegation" },
];

const basePlan = (overrides: Partial<TaskPlanItem>): TaskPlanItem => ({
  key: "t1",
  title: "Implement it",
  assigneeId: "a",
  priority: "medium",
  ...overrides,
});

function validate(plan: ReadonlyArray<TaskPlanItem>, callerMemberId: string | null = "mgr") {
  return validateTaskPlan({
    plan,
    members,
    edges,
    managerId: "mgr",
    callerMemberId,
    maxDelegationDepth: 3,
  });
}

describe("team brief", () => {
  it("derives manager and member allowed contacts from the team's edges", () => {
    expect(memberAllowedContacts({ memberId: "mgr", managerId: "mgr", members, edges })).toEqual([
      "a",
      "b",
      "c",
    ]);
    // Members follow any link between them, in either direction.
    expect(memberAllowedContacts({ memberId: "a", managerId: "mgr", members, edges })).toEqual([
      "mgr",
      "b",
      "c",
    ]);
    expect(memberAllowedContacts({ memberId: "b", managerId: "mgr", members, edges })).toEqual([
      "mgr",
      "a",
    ]);
  });

  it("returns the canonical brief for one team only", () => {
    const brief = buildTeamBrief({
      team: { id: "team", name: "Team", ownerIsUser: true, managerId: "mgr" },
      members,
      edges,
      tasks: [{ id: "task", title: "Work", status: "running", assigneeId: "a" }],
      todos: [{ id: "todo", title: "Goal", status: "todo" }],
      workflowMermaid: "flowchart LR\n  mgr --> a",
      workflowNodeIds: { mgr: "mgr", a: "a", b: "b", c: "c" },
      validationIssues: [],
      constraints: { maxDelegationDepth: 3, executionMode: "autonomous", approvalRequired: true },
    });

    expect(brief.team).toMatchObject({ id: "team", managerId: "mgr", ownerIsUser: true });
    expect(brief.members.map((member) => member.id)).toEqual(["mgr", "a", "b", "c"]);
    expect(brief.members.find((member) => member.id === "mgr")?.instructions).toBe(
      "Plan the team's work and hand tasks out.",
    );
    expect(brief.tasks).toHaveLength(1);
    expect(brief.todos).toHaveLength(1);
    expect(brief.constraints.approvalRequired).toBe(true);
    expect(brief.workflowNodeIds).toEqual({ mgr: "mgr", a: "a", b: "b", c: "c" });
    expect(brief.allowedContacts).toEqual({
      mgr: ["a", "b", "c"],
      a: ["mgr", "b", "c"],
      b: ["mgr", "a"],
      c: ["a"],
    });
  });
});

describe("task plans", () => {
  it("accepts a valid plan for the manager and creates nothing before validation", () => {
    const result = validate([
      basePlan({ key: "schema", title: "Design schema" }),
      basePlan({ key: "api", title: "Build API", dependsOn: ["schema"] }),
    ]);
    expect(result).toEqual({ ok: true, issues: [] });
  });

  it("rejects an empty plan", () => {
    expect(validate([]).issues.map((issue) => issue.code)).toEqual(["empty-plan"]);
  });

  it("rejects unknown members and missing titles or assignees", () => {
    const issues = validate([
      basePlan({ key: "one", assigneeId: "stranger" }),
      basePlan({ key: "two", title: "  " }),
      basePlan({ key: "three", assigneeId: " " }),
    ]).issues.map((issue) => issue.code);
    expect(issues).toContain("unknown-member");
    expect(issues).toContain("missing-title");
    expect(issues).toContain("missing-assignee");
  });

  it("rejects an assignee a member caller may not contact", () => {
    // "c" is linked to "a" only; assigning to "b" is out of scope for that member.
    const result = validate([basePlan({ assigneeId: "b" })], "c");
    expect(result.ok).toBe(false);
    expect(result.issues.map((issue) => issue.code)).toContain("unauthorized-assignee");
    // The same assignee is fine for the manager and for the user.
    expect(validate([basePlan({ assigneeId: "b" })], "mgr").ok).toBe(true);
    expect(validate([basePlan({ assigneeId: "b" })], null).ok).toBe(true);
  });

  it("rejects duplicate keys, unknown dependencies and self-dependencies", () => {
    const issues = validate([
      basePlan({ key: "same" }),
      basePlan({ key: "same" }),
      basePlan({ key: "dep", dependsOn: ["missing"] }),
      basePlan({ key: "self", dependsOn: ["self"] }),
    ]).issues.map((issue) => issue.code);
    expect(issues).toContain("duplicate-key");
    expect(issues).toContain("unknown-dependency");
    expect(issues).toContain("self-dependency");
  });

  it("rejects a dependency cycle", () => {
    const result = validate([
      basePlan({ key: "one", dependsOn: ["two"] }),
      basePlan({ key: "two", dependsOn: ["one"] }),
    ]);
    expect(result.issues.map((issue) => issue.code)).toContain("cycle");
  });

  it("enforces the delegation depth limit", () => {
    const chain = [
      basePlan({ key: "one" }),
      basePlan({ key: "two", dependsOn: ["one"] }),
      basePlan({ key: "three", dependsOn: ["two"] }),
    ];
    expect(
      validateTaskPlan({
        plan: chain,
        members,
        edges,
        managerId: "mgr",
        callerMemberId: "mgr",
        maxDelegationDepth: 2,
      }).issues.map((issue) => issue.code),
    ).toContain("depth-exceeded");
    expect(
      validateTaskPlan({
        plan: chain,
        members,
        edges,
        managerId: "mgr",
        callerMemberId: "mgr",
        maxDelegationDepth: 3,
      }).ok,
    ).toBe(true);
  });

  it("rejects an unknown priority", () => {
    const result = validate([basePlan({ priority: "urgent" as TaskPlanItem["priority"] })]);
    expect(result.issues.map((issue) => issue.code)).toContain("invalid-priority");
  });
});
