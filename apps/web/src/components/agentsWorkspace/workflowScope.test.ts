import { describe, expect, it } from "vite-plus/test";

import type { AgentsWorkspaceState, WorkspaceGroup } from "./types";
import { createAgent } from "./workspaceData";
import { scopeWorkflowToConversation } from "./workflowScope";

const team: WorkspaceGroup = {
  id: "team-1",
  name: "Team One",
  color: "#5b8cff",
  collapsed: false,
};
const otherTeam: WorkspaceGroup = {
  id: "team-2",
  name: "Team Two",
  color: "#53d69a",
  collapsed: false,
};

function fixture(): {
  state: AgentsWorkspaceState;
  first: ReturnType<typeof createAgent>;
  second: ReturnType<typeof createAgent>;
  other: ReturnType<typeof createAgent>;
  child: ReturnType<typeof createAgent>;
} {
  const first = createAgent({ name: "First", groupId: team.id });
  const second = createAgent({ name: "Second", groupId: team.id });
  const other = createAgent({ name: "Other", groupId: otherTeam.id });
  const child = createAgent({ name: "Child", parentId: other.id });
  const state: AgentsWorkspaceState = {
    version: 1,
    projectId: "project-1",
    agents: [first, second, other, child],
    edges: [
      {
        id: "edge-1",
        source: first.id,
        target: second.id,
        kind: "delegation",
        condition: "always",
      },
      { id: "edge-2", source: first.id, target: other.id, kind: "delegation", condition: "always" },
      { id: "edge-3", source: other.id, target: child.id, kind: "delegation", condition: "always" },
    ],
    groups: [team, otherTeam],
    tasks: [],
    messages: {},
    events: [],
    viewport: { x: 0, y: 0, zoom: 1 },
    updatedAt: new Date(0).toISOString(),
  };
  return { state, first, second, other, child };
}

describe("scopeWorkflowToConversation", () => {
  it("keeps only the team's members, frame and internal edges", () => {
    const { state, first, second } = fixture();
    const scoped = scopeWorkflowToConversation(state, {
      group: team,
      agent: null,
      members: [first, second],
    });
    expect(scoped.agents.map((agent) => agent.id)).toEqual([first.id, second.id]);
    expect(scoped.groups.map((group) => group.id)).toEqual([team.id]);
    expect(scoped.edges.map((edge) => edge.id)).toEqual(["edge-1"]);
  });

  it("keeps an agent and its descendants", () => {
    const { state, other, child } = fixture();
    const scoped = scopeWorkflowToConversation(state, {
      group: null,
      agent: other,
      members: [],
    });
    expect(scoped.agents.map((agent) => agent.id)).toEqual([other.id, child.id]);
    expect(scoped.groups).toEqual([]);
    expect(scoped.edges.map((edge) => edge.id)).toEqual(["edge-3"]);
  });

  it("leaves the state alone without a conversation", () => {
    const { state } = fixture();
    expect(scopeWorkflowToConversation(state, { group: null, agent: null, members: [] })).toBe(
      state,
    );
  });
});
