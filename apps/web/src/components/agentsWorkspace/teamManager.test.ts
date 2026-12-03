import { describe, expect, it } from "vite-plus/test";

import { enforceTeamManagers, normalizeTeamManagers } from "./teamManager";
import type { AgentsWorkspaceState, WorkspaceAgent, WorkspaceGroup } from "./types";

const group = (overrides: Partial<WorkspaceGroup> = {}): WorkspaceGroup => ({
  id: "team",
  name: "Team",
  color: "#5b8cff",
  collapsed: false,
  leaderId: "a",
  deputyId: "a",
  ...overrides,
});
const member = (id: string, groupId = "team") => ({ id, groupId });
const onlyTeam = (
  groups: ReadonlyArray<WorkspaceGroup>,
  agents: ReadonlyArray<{ id: string; groupId: string | null }>,
): WorkspaceGroup => {
  const [team] = normalizeTeamManagers(groups, agents);
  if (team === undefined) throw new Error("expected a team");
  return team;
};

describe("normalizeTeamManagers", () => {
  it("leaves a team with one manager alone", () => {
    const groups = [group()];
    expect(normalizeTeamManagers(groups, [member("a"), member("b")])).toBe(groups);
  });

  it("promotes the manager when the two ids disagree", () => {
    const team = onlyTeam([group({ leaderId: "b", deputyId: "a" })], [member("a"), member("b")]);
    expect(team.leaderId).toBe("a");
    expect(team.deputyId).toBe("a");
  });

  it("reassigns the manager when the manager is removed", () => {
    const team = onlyTeam([group()], [member("b"), member("c")]);
    expect(team.deputyId).toBe("b");
    expect(team.leaderId).toBe("b");
  });

  it("falls back to the old leader before the first member", () => {
    const team = onlyTeam([group({ leaderId: "c", deputyId: "gone" })], [member("b"), member("c")]);
    expect(team.deputyId).toBe("c");
  });

  it("repairs ids that point at non-members", () => {
    const team = onlyTeam([group({ leaderId: "x", deputyId: "y" })], [member("b")]);
    expect(team.leaderId).toBe("b");
    expect(team.deputyId).toBe("b");
  });

  it("keeps an empty team without a manager", () => {
    const team = onlyTeam([group()], []);
    expect(team.leaderId).toBeNull();
    expect(team.deputyId).toBeNull();
  });
});

describe("enforceTeamManagers", () => {
  const state = (groups: WorkspaceGroup[], agents: WorkspaceAgent[]): AgentsWorkspaceState => ({
    version: 1,
    projectId: "project",
    agents,
    groups,
    edges: [],
    tasks: [],
    messages: {},
    events: [],
    viewport: { x: 0, y: 0, zoom: 1 },
    updatedAt: "2026-01-01T00:00:00.000Z",
  });
  const agent = (id: string) =>
    ({ id, groupId: "team", parentId: null, name: id }) as unknown as WorkspaceAgent;

  it("returns the same state when the rule already holds", () => {
    const current = state([group()], [agent("a")]);
    expect(enforceTeamManagers(current)).toBe(current);
  });

  it("repairs the team through a normal write", () => {
    const current = state([group({ deputyId: "gone" })], [agent("b")]);
    const next = enforceTeamManagers(current);
    expect(next).not.toBe(current);
    expect(next.groups[0]?.deputyId).toBe("b");
  });
});
