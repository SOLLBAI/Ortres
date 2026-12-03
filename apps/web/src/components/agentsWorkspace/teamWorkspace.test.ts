import { describe, expect, it } from "vite-plus/test";

import { addTeamToState } from "./teamWorkspace";
import { buildTeamFromDraft, newHarnessMember, type TeamDraft } from "./teamDraft";
import type { AgentsWorkspaceState, WorkspaceAgent } from "./types";
import { parseWorkspaceState } from "./workspaceData";

const draft = (): TeamDraft => {
  const deputy = newHarnessMember({
    name: "Coordinator",
    providerInstanceId: "codex",
    providerLabel: "Codex",
    model: "gpt-5",
    index: 0,
  });
  const member = newHarnessMember({
    name: "Reviewer",
    providerInstanceId: "claude",
    providerLabel: "Claude",
    model: "sonnet",
    index: 1,
  });
  return {
    name: "Dev Team",
    description: "",
    color: "#3b82f6",
    members: [deputy, member],
    deputyKey: deputy.key,
  };
};

const emptyState = (): AgentsWorkspaceState => ({
  version: 1,
  projectId: "project",
  agents: [] as WorkspaceAgent[],
  groups: [],
  edges: [],
  tasks: [],
  messages: {},
  events: [],
  viewport: { x: 0, y: 0, zoom: 1 },
  updatedAt: "2026-01-01T00:00:00.000Z",
});

describe("addTeamToState", () => {
  it("adds the team once with every member in the group", () => {
    const team = buildTeamFromDraft(draft(), [])!;
    const next = addTeamToState(emptyState(), team.group, team.agents, team.deputyId);

    expect(next.groups).toHaveLength(1);
    expect(next.agents).toHaveLength(2);
    expect(next.edges).toHaveLength(1);
    expect(next.groups[0]?.leaderId).toBe(team.deputyId);
    expect(next.groups[0]?.deputyId).toBe(team.deputyId);
    for (const agent of next.agents) expect(agent.groupId).toBe(team.group.id);
  });

  it("is idempotent for a double submit", () => {
    const team = buildTeamFromDraft(draft(), [])!;
    const once = addTeamToState(emptyState(), team.group, team.agents, team.deputyId);
    const twice = addTeamToState(once, team.group, team.agents, team.deputyId);
    expect(twice.groups).toHaveLength(1);
    expect(twice.agents).toHaveLength(2);
  });

  it("survives a reload round-trip without dropping the manager", () => {
    const team = buildTeamFromDraft(draft(), [])!;
    const saved = JSON.stringify(
      addTeamToState(emptyState(), team.group, team.agents, team.deputyId),
    );
    const reloaded = parseWorkspaceState(saved, "project")!;

    expect(reloaded.groups).toHaveLength(1);
    expect(reloaded.groups[0]?.deputyId).toBe(team.deputyId);
    expect(reloaded.groups[0]?.leaderId).toBe(team.deputyId);
    expect(reloaded.agents.filter((agent) => agent.groupId === team.group.id)).toHaveLength(2);
  });
});
