import { describe, expect, it } from "vite-plus/test";

import {
  buildMembersForTeam,
  buildTeamFromDraft,
  memberNameTaken,
  newHarnessMember,
  nextFreeMemberName,
  suggestMemberName,
  normalizeDeputy,
  teamDraftProblems,
  teamNameProblem,
  uniqueMemberName,
  type TeamDraft,
} from "./teamDraft";
import { MANAGER_DEFAULTS } from "./managerPackage";
import { createAgent } from "./workspaceData";

const harness = (name: string, index: number) =>
  newHarnessMember({
    name,
    providerInstanceId: "codex",
    providerLabel: "Codex",
    model: "gpt",
    index,
  });

function draft(overrides: Partial<TeamDraft> = {}): TeamDraft {
  return {
    name: "Dev Team",
    description: "",
    color: "#3b82f6",
    members: [],
    deputyKey: null,
    ...overrides,
  };
}

describe("teamDraftProblems", () => {
  it("requires a name and an AI deputy", () => {
    expect(teamDraftProblems(draft({ name: " " }))).toEqual(["missing-name", "missing-deputy"]);
    const member = harness("Backend", 0);
    expect(teamDraftProblems(draft({ members: [member], deputyKey: member.key }))).toEqual([]);
  });

  it("rejects a name another team already uses, ignoring case and padding", () => {
    const teams = [
      { id: "team-1", name: "Development Team" },
      { id: "team-2", name: "Design Team" },
    ];
    expect(teamNameProblem("  development team ", teams)).toBe("duplicate-name");
    expect(teamNameProblem("Design Team", teams, "team-2")).toBeNull();
    expect(teamNameProblem("  ", teams)).toBe("missing-name");
  });

  it("puts a duplicate name in the draft problems when teams are known", () => {
    const member = harness("Backend", 0);
    const teams = [{ id: "team-1", name: "Dev Team" }];
    expect(teamDraftProblems(draft({ members: [member], deputyKey: member.key }), teams)).toEqual([
      "duplicate-name",
    ]);
  });

  it("reserves a deleted team's name until its undo window ends", () => {
    const deletedAt = "2026-01-01T00:00:00.000Z";
    const deletedAtMs = Date.parse(deletedAt);
    const teams = [{ id: "team-1", name: "Development Team", deletedAt }];
    expect(teamNameProblem("  development team ", teams, undefined, deletedAtMs + 1_000)).toBe(
      "deleted-name",
    );
    expect(
      teamNameProblem("Development Team", teams, undefined, deletedAtMs + 60 * 60 * 1000),
    ).toBeNull();
  });

  it("reports an active team before a deleted team with the same name", () => {
    const teams = [
      { id: "team-1", name: "Dev Team" },
      { id: "team-2", name: "Dev Team", deletedAt: "2026-01-01T00:00:00.000Z" },
    ];
    expect(teamNameProblem("Dev Team", teams)).toBe("duplicate-name");
  });

  it("does not accept a deputy that is no longer a member", () => {
    const member = harness("Backend", 0);
    expect(teamDraftProblems(draft({ members: [member], deputyKey: "gone" }))).toEqual([
      "missing-deputy",
    ]);
  });
});

describe("normalizeDeputy", () => {
  it("keeps the chosen deputy or falls back to the first member", () => {
    const first = harness("A", 0);
    const second = harness("B", 1);
    expect(normalizeDeputy([first, second], second.key)).toBe(second.key);
    expect(normalizeDeputy([first, second], "removed")).toBe(first.key);
    expect(normalizeDeputy([], first.key)).toBeNull();
  });
});

describe("buildTeamFromDraft", () => {
  it("makes the user the leader and routes the team through the AI deputy", () => {
    const existing = {
      ...createAgent({ name: "Reviewer", role: "QA Engineer", harness: "Claude Code" }),
      threadId: "thread-1",
      sessionRosterKey: "roster-1",
      sessionTagged: true,
      worktreeRemoved: true,
      pendingReplies: [{ fromName: "Deputy", text: "Old request" }],
      profileId: "reviewer",
      worktree: "/tmp/reviewer",
      artifacts: ["report.md"],
    };
    const deputy = harness("Coordinator", 0);
    const team = buildTeamFromDraft(
      draft({
        members: [deputy, { key: "picked", kind: "existing", agentId: existing.id }],
        deputyKey: deputy.key,
      }),
      [existing],
    );
    expect(team).not.toBeNull();
    const { group, agents, deputyId } = team!;
    expect(group.ownerIsUser).toBe(true);
    expect(group.deputyId).toBe(deputyId);
    expect(group.leaderId).toBe(deputyId);
    expect(agents).toHaveLength(2);
    const copied = agents.find((agent) => agent.name === "Reviewer")!;
    // Existing agents join as copies so their own conversation stays intact.
    expect(copied.id).not.toBe(existing.id);
    expect(copied.parentId).toBe(deputyId);
    // A copy must not share the standalone agent's session, saved profile or worktree.
    expect(copied.threadId).toBeUndefined();
    expect(copied.sessionRosterKey).toBeUndefined();
    expect(copied.sessionTagged).toBeUndefined();
    expect(copied.worktreeRemoved).toBeUndefined();
    expect(copied.pendingReplies).toBeUndefined();
    expect(copied.profileId).toBeUndefined();
    expect(copied.worktree).toBe("");
    expect(copied.artifacts).toEqual([]);
    const created = agents.find((agent) => agent.id === deputyId)!;
    expect(created.role).toBe("Manager");
    expect(copied.role).toBe("QA Engineer");
    expect(created.skills).toEqual([]);
    expect(created.mcpServers).toEqual([]);
  });

  it("places the manager and every member at a distinct canvas position", () => {
    const deputy = harness("Coordinator", 0);
    const backend = harness("Backend", 1);
    const frontend = harness("Frontend", 2);
    const team = buildTeamFromDraft(
      draft({ members: [deputy, backend, frontend], deputyKey: deputy.key }),
      [],
    )!;
    const manager = team.agents.find((agent) => agent.id === team.deputyId)!;
    const members = team.agents.filter((agent) => agent.id !== team.deputyId);
    expect(members).toHaveLength(2);
    for (const member of members) {
      expect(member.x).toBeGreaterThan(manager.x);
    }
    const positions = new Set(team.agents.map((agent) => `${agent.x}:${agent.y}`));
    expect(positions.size).toBe(team.agents.length);
  });

  it("starts a new team below existing work instead of on top of it", () => {
    const existing = { ...createAgent({ name: "Reviewer" }), x: 40, y: 510 };
    const deputy = harness("Coordinator", 0);
    const team = buildTeamFromDraft(draft({ members: [deputy], deputyKey: deputy.key }), [
      existing,
    ])!;
    for (const agent of team.agents) {
      expect(agent.y).toBeGreaterThan(existing.y);
    }
  });

  it("refuses to build a team without a deputy", () => {
    expect(buildTeamFromDraft(draft(), [])).toBeNull();
  });

  it("packs the manager's defaults into a new team and keeps what the form changed", () => {
    const deputy = harness("Coordinator", 0);
    const plain = buildTeamFromDraft(draft({ members: [deputy], deputyKey: deputy.key }), []);
    expect(plain!.group).toMatchObject({
      replyDelaySeconds: MANAGER_DEFAULTS.replyDelaySeconds,
      managerWakeDelaySeconds: 0,
      handoffLimit: MANAGER_DEFAULTS.handoffLimit,
      takeOverStopped: true,
    });
    const tuned = buildTeamFromDraft(
      draft({
        members: [deputy],
        deputyKey: deputy.key,
        manager: { handoffLimit: 3, takeOverStopped: false },
      }),
      [],
    );
    expect(tuned!.group).toMatchObject({ handoffLimit: 3, takeOverStopped: false });
  });

  it("defaults the deputy to asking when unsure and records the policy", () => {
    const deputy = harness("Coordinator", 0);
    const team = buildTeamFromDraft(draft({ members: [deputy], deputyKey: deputy.key }), []);
    expect(team!.group.decidePolicy).toBe("balanced");
    // The rule travels with the team context, so it is not frozen into the instructions.
    const coordinator = team!.agents.find((agent) => agent.id === team!.deputyId)!;
    expect(coordinator.instructions).not.toContain("Batch every pending question");
  });

  it("honours a decide or ask policy and keeps an existing agent's instructions", () => {
    const existing = createAgent({
      name: "Coordinator",
      role: "Project Manager",
      instructions: "Own the plan.",
    });
    const team = buildTeamFromDraft(
      draft({
        members: [{ key: "picked", kind: "existing", agentId: existing.id }],
        deputyKey: "picked",
        decidePolicy: "ask",
      }),
      [existing],
    );
    expect(team!.group.decidePolicy).toBe("ask");
    const coordinator = team!.agents.find((agent) => agent.id === team!.deputyId)!;
    expect(coordinator.instructions).toBe("Own the plan.");
  });
});

describe("member names", () => {
  it("picks the first free number, skipping the ones the team already uses", () => {
    expect(nextFreeMemberName("Kilo Code", ["Kilo Code 1", "Kilo Code 2", "Kilo Code 3"])).toBe(
      "Kilo Code 4",
    );
  });

  it("fills the lowest gap rather than counting past it", () => {
    expect(nextFreeMemberName("Kilo Code", ["Kilo Code 1", "Kilo Code 3"])).toBe("Kilo Code 2");
  });

  it("suggests a first name nobody holds, then falls back to a number", () => {
    expect(suggestMemberName("Kilo Code", ["alex"])).toBe("Sam");
    const all = "Alex Sam Robin Kim Jordan Casey Morgan Riley Taylor Jamie Avery Quinn".split(" ");
    expect(suggestMemberName("Kilo Code", all)).toBe("Kilo Code 1");
  });

  it("compares names ignoring case and padding", () => {
    expect(memberNameTaken("  kilo code 2 ", ["Kilo Code 2"])).toBe(true);
    expect(uniqueMemberName("  kilo code 2 ", ["Kilo Code 2"])).toBe("kilo code 2 2");
  });

  it("suffixes a typed name that a member already holds", () => {
    expect(uniqueMemberName("Alex", ["Alex", "Alex 2"])).toBe("Alex 3");
    expect(uniqueMemberName("Alex", ["Sam"])).toBe("Alex");
  });

  it("keeps two quick adds from landing on one name in buildMembersForTeam", () => {
    const entries = [harness("Kilo Code 4", 0), harness("Kilo Code 4", 1)];
    const built = buildMembersForTeam(entries, [], null, [
      "Kilo Code 1",
      "Kilo Code 2",
      "Kilo Code 3",
    ]);
    expect(built.map((agent) => agent.name)).toEqual(["Kilo Code 4", "Kilo Code 4 2"]);
  });
});

describe("members added to an existing team", () => {
  it("are placed in the column after the manager, below the members already there", () => {
    const manager = { ...createAgent({ name: "Lead" }), x: 80, y: 60, groupId: "team" };
    const first = {
      ...createAgent({ name: "First" }),
      x: 380,
      y: 60,
      groupId: "team",
      parentId: manager.id,
    };
    const added = buildMembersForTeam(
      [1, 2, 3].map((index) => ({
        key: `new-${index}`,
        kind: "harness" as const,
        name: `New ${index}`,
        providerInstanceId: "kilo",
        providerLabel: "Kilo Code",
        model: "model",
        color: "#000000",
      })),
      [manager, first],
      manager.id,
    );
    expect(added.map((agent) => [agent.x, agent.y])).toEqual([
      [380, 230],
      [380, 400],
      [380, 570],
    ]);
    expect(new Set(added.map((agent) => agent.parentId))).toEqual(new Set([manager.id]));
  });

  it("wraps into the next column once the manager's column holds four members (#958)", () => {
    const manager = { ...createAgent({ name: "Lead" }), x: 80, y: 60, groupId: "team" };
    const existing = [60, 230, 400, 570].map((y, index) => ({
      ...createAgent({ name: `Member ${index}` }),
      x: 380,
      y,
      groupId: "team",
      parentId: manager.id,
    }));
    const added = buildMembersForTeam(
      [1, 2].map((index) => ({
        key: `new-${index}`,
        kind: "harness" as const,
        name: `New ${index}`,
        providerInstanceId: "kilo",
        providerLabel: "Kilo Code",
        model: "model",
        color: "#000000",
      })),
      [manager, ...existing],
      manager.id,
    );
    expect(added.map((agent) => [agent.x, agent.y])).toEqual([
      [680, 60],
      [680, 230],
    ]);
  });

  it("start next to a manager that has no members yet, never at the canvas origin", () => {
    const manager = { ...createAgent({ name: "Lead" }), x: 80, y: 500, groupId: "team" };
    const added = buildMembersForTeam(
      [1, 2].map((index) => ({
        key: `new-${index}`,
        kind: "harness" as const,
        name: `New ${index}`,
        providerInstanceId: "kilo",
        providerLabel: "Kilo Code",
        model: "model",
        color: "#000000",
      })),
      [manager],
      manager.id,
    );
    expect(added.map((agent) => [agent.x, agent.y])).toEqual([
      [380, 500],
      [380, 670],
    ]);
  });
});
