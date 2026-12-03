import { describe, expect, it } from "vite-plus/test";

import {
  DELETED_TEAM_TTL_MS,
  purgeDeletedGroups,
  restoreGroup,
  softDeleteGroup,
} from "./teamDeletion";
import type { AgentsWorkspaceState, WorkspaceAgent, WorkspaceEdge, WorkspaceGroup } from "./types";
import { parseWorkspaceState } from "./workspaceData";

const NOW = Date.parse("2026-01-01T12:00:00.000Z");
const iso = (offsetMs: number) => new Date(NOW + offsetMs).toISOString();

function agent(
  id: string,
  groupId: string | null,
  status: WorkspaceAgent["status"] = "idle",
): WorkspaceAgent {
  return {
    id,
    name: id,
    groupId,
    parentId: null,
    status,
    progress: 50,
    currentTask: "Work",
  } as unknown as WorkspaceAgent;
}

function group(id: string, deletedAt?: string): WorkspaceGroup {
  return {
    id,
    name: id,
    color: "#5b8cff",
    leaderId: `${id}-deputy`,
    deputyId: `${id}-deputy`,
    collapsed: false,
    ...(deletedAt === undefined ? {} : { deletedAt }),
  } as WorkspaceGroup;
}

function edge(id: string, source: string, target: string): WorkspaceEdge {
  return { id, source, target, kind: "delegation", condition: "always" };
}

function fixture(): AgentsWorkspaceState {
  return {
    version: 1,
    projectId: "project",
    agents: [
      agent("deputy", "team"),
      agent("member", "team"),
      agent("other", "other-team"),
      agent("solo", null),
    ],
    groups: [group("team"), group("other-team")],
    edges: [edge("e1", "deputy", "member"), edge("e2", "other", "solo")],
    tasks: [
      {
        id: "t1",
        agentId: "member",
        title: "Work",
        status: "completed",
        progress: 100,
        startedAt: iso(0),
        finishedAt: iso(0),
        result: "Done",
      },
      {
        id: "t2",
        agentId: "other",
        title: "Work",
        status: "completed",
        progress: 100,
        startedAt: iso(0),
        finishedAt: iso(0),
        result: "Done",
      },
    ],
    messages: {
      team: [],
      deputy: [],
      member: [],
      other: [],
      solo: [],
    },
    events: [
      { id: "ev1", at: iso(0), agentId: "member", text: "x", tone: "info" },
      { id: "ev2", at: iso(0), agentId: null, text: "team", tone: "info" },
      { id: "ev3", at: iso(0), agentId: "other", text: "y", tone: "info" },
    ],
    viewport: { x: 0, y: 0, zoom: 1 },
    updatedAt: iso(0),
  };
}

function deletedTeamFixture(deletedAt: string): AgentsWorkspaceState {
  const state = fixture();
  return {
    ...state,
    groups: state.groups.map((candidate) =>
      candidate.id === "team" ? { ...candidate, deletedAt } : candidate,
    ),
  };
}

describe("purgeDeletedGroups", () => {
  it("keeps a team that is one second short of the window", () => {
    const state = deletedTeamFixture(iso(-(DELETED_TEAM_TTL_MS - 1_000)));
    expect(purgeDeletedGroups(state, NOW)).toBe(state);
  });

  it("purges an expired team, its agents, edges, tasks, messages and events", () => {
    const state = deletedTeamFixture(iso(-DELETED_TEAM_TTL_MS));
    const purged = purgeDeletedGroups(state, NOW);

    expect(purged.groups.map((candidate) => candidate.id)).toEqual(["other-team"]);
    // No member is left behind as a standalone agent.
    expect(purged.agents.map((candidate) => candidate.id)).toEqual(["other", "solo"]);
    expect(purged.edges.map((candidate) => candidate.id)).toEqual(["e2"]);
    expect(purged.tasks.map((candidate) => candidate.id)).toEqual(["t2"]);
    expect(Object.keys(purged.messages)).toEqual(["other", "solo"]);
    // Events for purged agents go; team-level and unrelated events stay.
    expect(purged.events.map((candidate) => candidate.id)).toEqual(["ev2", "ev3"]);
  });

  it("leaves unrelated teams, standalone agents and their data untouched", () => {
    const state = deletedTeamFixture(iso(-DELETED_TEAM_TTL_MS));
    const purged = purgeDeletedGroups(state, NOW);
    expect(purged.agents.find((candidate) => candidate.id === "solo")).toEqual(
      state.agents.find((candidate) => candidate.id === "solo"),
    );
    expect(purged.groups.find((candidate) => candidate.id === "other-team")).toEqual(
      state.groups.find((candidate) => candidate.id === "other-team"),
    );
  });

  it("is idempotent", () => {
    const state = deletedTeamFixture(iso(-DELETED_TEAM_TTL_MS));
    const once = purgeDeletedGroups(state, NOW);
    expect(purgeDeletedGroups(once, NOW)).toBe(once);
  });

  it("purges on the next load after the app was closed past the deadline", () => {
    const saved = JSON.stringify(deletedTeamFixture(iso(-DELETED_TEAM_TTL_MS - 60_000)));
    const reloaded = parseWorkspaceState(saved, "project")!;
    const purged = purgeDeletedGroups(reloaded, NOW);
    expect(purged.groups).toHaveLength(1);
    expect(purged.agents.some((candidate) => candidate.groupId === "team")).toBe(false);
  });

  it("removes an agent that points at a group that no longer exists", () => {
    const state = fixture();
    const orphaned: AgentsWorkspaceState = {
      ...state,
      groups: state.groups.filter((candidate) => candidate.id !== "team"),
    };
    const purged = purgeDeletedGroups(orphaned, NOW);
    expect(purged.agents.map((candidate) => candidate.id)).toEqual(["other", "solo"]);
  });
});

describe("soft delete and undo", () => {
  it("keeps members attached but stops their work", () => {
    const state = fixture();
    const soft = softDeleteGroup(state, "team", NOW);

    expect(soft.groups.find((candidate) => candidate.id === "team")?.deletedAt).toBe(iso(0));
    expect(soft.agents.filter((candidate) => candidate.groupId === "team")).toHaveLength(2);
    expect(soft.agents.find((candidate) => candidate.id === "member")?.status).toBe("idle");
  });

  it("keeps the original deadline when deleted twice", () => {
    const soft = softDeleteGroup(fixture(), "team", NOW);
    const again = softDeleteGroup(soft, "team", NOW + 60_000);
    expect(again).toBe(soft);
  });

  it("undoes before the deadline and restores the exact team", () => {
    const soft = softDeleteGroup(fixture(), "team", NOW);
    const restored = restoreGroup(soft, "team", NOW + 30_000);

    expect(restored.groups.find((candidate) => candidate.id === "team")?.deletedAt).toBeUndefined();
    // With no deadline left, purging at any later time keeps everything.
    expect(purgeDeletedGroups(restored, NOW + DELETED_TEAM_TTL_MS * 2)).toBe(restored);
    expect(restored.agents.filter((candidate) => candidate.groupId === "team")).toHaveLength(2);
  });
});
