import { describe, expect, it } from "vite-plus/test";

import {
  buildTeamFromDraft,
  newHarnessMember,
  normalizeDeputy,
  teamDraftProblems,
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
  it("makes the user the leader and routes the team through the AI manager", () => {
    const existing = createAgent({ name: "Reviewer", role: "QA Engineer", harness: "Claude Code" });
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
    const created = agents.find((agent) => agent.id === deputyId)!;
    expect(created.role).toBe("Manager");
    expect(copied.role).toBe("QA Engineer");
    expect(created.skills).toEqual([]);
    expect(created.mcpServers).toEqual([]);
  });

  it("applies the settings edited on a member to the created agents", () => {
    const existing = createAgent({ name: "Reviewer", role: "QA Engineer", harness: "Claude Code" });
    const coordinator = harness("Coordinator", 0);
    const team = buildTeamFromDraft(
      draft({
        members: [
          {
            ...coordinator,
            settings: {
              name: "Architect",
              role: "Architect",
              description: "Owns the design.",
              avatar: "robot",
              skills: ["skills/review"],
              mcpServers: ["mcp/github"],
            },
          },
          {
            key: "picked",
            kind: "existing",
            agentId: existing.id,
            settings: { role: "Lead QA", description: "Checks the work." },
          },
        ],
        deputyKey: coordinator.key,
      }),
      [existing],
    );

    const created = team!.agents.find((agent) => agent.name === "Architect")!;
    expect(created.role).toBe("Architect");
    expect(created.description).toBe("Owns the design.");
    expect(created.avatar).toBe("robot");
    expect(created.skills).toEqual(["skills/review"]);
    expect(created.mcpServers).toEqual(["mcp/github"]);

    const copied = team!.agents.find((agent) => agent.name === "Reviewer")!;
    expect(copied.role).toBe("Lead QA");
    expect(copied.description).toBe("Checks the work.");
  });
  it("refuses to build a team without a deputy", () => {
    expect(buildTeamFromDraft(draft(), [])).toBeNull();
  });

  it("packs the manager's defaults into a new team and keeps what the form changed", () => {
    const deputy = harness("Coordinator", 0);
    const plain = buildTeamFromDraft(draft({ members: [deputy], deputyKey: deputy.key }), []);
    expect(plain!.group).toMatchObject({
      replyDelaySeconds: MANAGER_DEFAULTS.replyDelaySeconds,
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
