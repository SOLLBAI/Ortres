import { describe, expect, it } from "vite-plus/test";

import { createAgent } from "./workspaceData";
import type { AgentsWorkspaceState, WorkspaceGroup } from "./types";
import {
  RECENT_AGENT_LIMIT,
  RECENT_TEAM_LIMIT,
  recentWorkspaceItems,
  searchWorkspace,
} from "./workspaceSearch";

function team(id: string, name: string, extra: Partial<WorkspaceGroup> = {}): WorkspaceGroup {
  return {
    id,
    name,
    color: "#5b8cff",
    collapsed: false,
    ...extra,
  };
}

function state(input: {
  readonly groups: ReadonlyArray<WorkspaceGroup>;
  readonly agents: ReadonlyArray<AgentsWorkspaceState["agents"][number]>;
  readonly messages?: AgentsWorkspaceState["messages"];
}): AgentsWorkspaceState {
  return {
    version: 1,
    projectId: "project-1",
    agents: input.agents,
    edges: [],
    groups: input.groups,
    tasks: [],
    messages: input.messages ?? {},
    events: [],
    viewport: { x: 0, y: 0, zoom: 1 },
    updatedAt: "2026-01-01T00:00:00.000Z",
  };
}

const project = { id: "project-1", environmentId: "local" };

describe("recentWorkspaceItems", () => {
  it("shows the most recently used teams and agents, then pinned ones", () => {
    const dev = team("dev", "Development Team", { favorite: true });
    const frontend = team("fe", "Frontend Team");
    const design = team("design", "Design Team");
    const older = team("older", "Older Team");
    const backend = createAgent({ name: "Backend Reviewer", role: "Code reviewer" });
    const manager = createAgent({
      name: "Kilo Code 8",
      role: "Manager",
      groupId: dev.id,
    });
    const workspace = state({
      groups: [dev, frontend, design, older],
      agents: [backend, manager],
      messages: {
        fe: [{ id: "m1", role: "agent", text: "hi", at: "2026-01-03T10:00:00.000Z" }],
        design: [{ id: "m2", role: "agent", text: "hi", at: "2026-01-02T10:00:00.000Z" }],
        [manager.id]: [{ id: "m3", role: "agent", text: "hi", at: "2026-01-04T10:00:00.000Z" }],
      },
    });

    const recent = recentWorkspaceItems([{ project, state: workspace }]);

    expect(recent.teams.map((item) => item.group.name)).toEqual([
      "Frontend Team",
      "Design Team",
      "Development Team",
    ]);
    expect(recent.agents.map((item) => item.agent.name)).toEqual([
      "Kilo Code 8",
      "Backend Reviewer",
    ]);
    expect(recent.teams).toHaveLength(RECENT_TEAM_LIMIT);
    expect(recent.agents.length).toBeLessThanOrEqual(RECENT_AGENT_LIMIT);
  });

  it("leaves out a deleted team and its members, and keeps its standalone agents", () => {
    const deleted = team("gone", "Gone Team", { deletedAt: "2026-01-05T10:00:00.000Z" });
    const member = createAgent({ name: "Hidden Member", groupId: deleted.id });
    const standalone = createAgent({ name: "Visible Agent" });

    const recent = recentWorkspaceItems([
      {
        project,
        state: state({ groups: [deleted], agents: [member, standalone] }),
      },
    ]);

    expect(recent.teams).toEqual([]);
    expect(recent.agents.map((item) => item.agent.name)).toEqual(["Visible Agent"]);
  });
});

describe("searchWorkspace", () => {
  const manager = createAgent({
    name: "Kilo Code 8",
    role: "Manager",
    description: "Runs the team",
    groupId: "dev",
  });
  const dev = team("dev", "Development Team", {
    leaderId: manager.id,
    deputyId: manager.id,
  });
  const frontend = team("fe", "Frontend Team");
  const backend = createAgent({
    name: "Backend Reviewer",
    role: "Code reviewer",
    providerLabel: "Kilo Code",
    model: "kilo-1",
  });
  const workspace = state({
    groups: [dev, frontend],
    agents: [manager, backend],
  });
  const sources = [{ project, state: workspace }];

  it("matches teams on their name", () => {
    expect(searchWorkspace(sources, "dev").teams.map((item) => item.group.name)).toEqual([
      "Development Team",
    ]);
  });

  it("matches agents on name, role, description and provider label", () => {
    expect(searchWorkspace(sources, "kilo code 8").agents.map((item) => item.agent.name)).toEqual([
      "Kilo Code 8",
    ]);
    expect(searchWorkspace(sources, "reviewer").agents.map((item) => item.agent.name)).toEqual([
      "Backend Reviewer",
    ]);
    expect(searchWorkspace(sources, "runs the team").agents.map((item) => item.agent.name)).toEqual(
      ["Kilo Code 8"],
    );
    expect(searchWorkspace(sources, "kilo-1").agents.map((item) => item.agent.name)).toEqual([
      "Backend Reviewer",
    ]);
  });

  it("carries the team and manager role on a member, none for a standalone agent", () => {
    const [member] = searchWorkspace(sources, "kilo code 8").agents;
    expect(member?.team?.name).toBe("Development Team");
    expect(member?.manager).toBe(true);
    const [solo] = searchWorkspace(sources, "reviewer").agents;
    expect(solo?.team).toBeNull();
    expect(solo?.manager).toBe(false);
  });

  it("ranks a name prefix above a description match", () => {
    const described = team("described", "Platform Team", {
      description: "Owns the frontend framework",
    });
    const named = team("named", "Frontend Team");
    const ranked = searchWorkspace(
      [{ project, state: state({ groups: [described, named], agents: [] }) }],
      "frontend",
    );
    expect(ranked.teams.map((item) => item.group.name)).toEqual(["Frontend Team", "Platform Team"]);
  });

  it("returns nothing for an empty query, and skips deleted teams", () => {
    expect(searchWorkspace(sources, "   ")).toEqual({ teams: [], agents: [] });
    const deleted = team("gone", "Gone Development", {
      deletedAt: "2026-01-05T10:00:00.000Z",
    });
    const member = createAgent({ name: "Gone Member", groupId: deleted.id });
    const result = searchWorkspace(
      [{ project, state: state({ groups: [deleted], agents: [member] }) }],
      "gone",
    );
    expect(result).toEqual({ teams: [], agents: [] });
  });
});

describe("team status in search results", () => {
  it("reports attention and the failed count the Agents header shows", () => {
    const dev = team("dev", "Development Team");
    const failed = {
      ...createAgent({ name: "Broken", role: "Engineer", groupId: dev.id }),
      status: "failed" as const,
    };
    const idle = createAgent({ name: "Waiting", role: "Engineer", groupId: dev.id });
    const [result] = recentWorkspaceItems([
      { project, state: state({ groups: [dev], agents: [failed, idle] }) },
    ]).teams;

    expect(result?.status).toBe("attention");
    expect(result?.failedCount).toBe(1);
  });

  it("reports running while a member is running", () => {
    const dev = team("dev", "Development Team");
    const running = {
      ...createAgent({ name: "Busy", role: "Engineer", groupId: dev.id }),
      status: "running" as const,
    };
    const [result] = recentWorkspaceItems([
      { project, state: state({ groups: [dev], agents: [running] }) },
    ]).teams;

    expect(result?.status).toBe("running");
    expect(result?.failedCount).toBe(0);
  });
});
