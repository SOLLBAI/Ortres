import { describe, expect, it } from "vite-plus/test";

import {
  buildTeamFromDraft,
  newHarnessMember,
  normalizeDeputy,
  teamDraftProblems,
  type TeamDraft,
} from "./teamDraft";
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
  it("makes the user the leader and routes the team through the AI deputy", () => {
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
    expect(created.role).toBe("Deputy");
    expect(copied.role).toBe("QA Engineer");
    expect(created.skills).toEqual([]);
    expect(created.mcpServers).toEqual([]);
  });

  it("refuses to build a team without a deputy", () => {
    expect(buildTeamFromDraft(draft(), [])).toBeNull();
  });
});
