import { describe, expect, it } from "vite-plus/test";

import { addTeamToState, agentRemovalBlock, removeAgentFromTeamInState } from "./teamWorkspace";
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

    // The team's first event records its creation, members and manager.
    expect(next.events).toHaveLength(1);
    expect(next.events[0]?.groupId).toBe(team.group.id);
    expect(next.events[0]?.text).toContain('Team "Dev Team" created with 2 members');
    expect(next.events[0]?.text).toContain("manager: Coordinator");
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

  it("adds a second and third team when every agent already belongs to one", () => {
    const first = buildTeamFromDraft(draft(), [])!;
    const withFirst = addTeamToState(emptyState(), first.group, first.agents, first.deputyId);
    // No standalone agents remain: each later team is built from harness members only.
    const second = buildTeamFromDraft({ ...draft(), name: "Second Team" }, withFirst.agents)!;
    const withSecond = addTeamToState(withFirst, second.group, second.agents, second.deputyId);
    const third = buildTeamFromDraft({ ...draft(), name: "Third Team" }, withSecond.agents)!;
    const all = addTeamToState(withSecond, third.group, third.agents, third.deputyId);

    expect(all.groups.map((group) => group.name)).toEqual([
      "Dev Team",
      "Second Team",
      "Third Team",
    ]);
    for (const team of [first, second, third]) {
      const members = all.agents.filter((agent) => agent.groupId === team.group.id);
      expect(members).toHaveLength(2);
      expect(all.groups.find((group) => group.id === team.group.id)?.deputyId).toBe(team.deputyId);
    }
  });
});

function teamWithTwoMembers() {
  const team = buildTeamFromDraft(draft(), [])!;
  const state = addTeamToState(emptyState(), team.group, team.agents, team.deputyId);
  const member = state.agents.find((agent) => agent.id !== team.deputyId)!;
  return { team, state, memberId: member.id, deputyId: team.deputyId };
}

function withAgent(
  state: AgentsWorkspaceState,
  agentId: string,
  patch: Partial<WorkspaceAgent>,
): AgentsWorkspaceState {
  return {
    ...state,
    agents: state.agents.map((agent) => (agent.id === agentId ? { ...agent, ...patch } : agent)),
  };
}

describe("removeAgentFromTeamInState", () => {
  it("kicks an idle member out of the team without deleting it", () => {
    const { state, memberId, team } = teamWithTwoMembers();
    const result = removeAgentFromTeamInState(state, memberId);

    expect(result.blocked).toBeNull();
    const kicked = result.state.agents.find((agent) => agent.id === memberId)!;
    expect(kicked.groupId).toBeNull();
    expect(kicked.parentId).toBeNull();
    // The agent itself is kept, and the team (with its deputy) stays.
    expect(result.state.agents).toHaveLength(2);
    expect(result.state.groups).toHaveLength(1);
    expect(result.state.groups[0]?.deputyId).toBe(team.deputyId);
    // Every link touching it is gone; the team's other data is untouched.
    expect(result.state.edges).toHaveLength(0);
    expect(result.state.messages).toEqual(state.messages);
  });

  it("blocks a team only while a member has work still to do", () => {
    const { state, memberId } = teamWithTwoMembers();
    const withTask = (status: AgentsWorkspaceState["tasks"][number]["status"]) =>
      ({
        ...state,
        tasks: [
          {
            id: "task-1",
            agentId: memberId,
            title: "Ship it",
            status,
            progress: status === "completed" ? 100 : 0,
            startedAt: "2026-01-01T00:00:00.000Z",
          } as AgentsWorkspaceState["tasks"][number],
        ],
      }) satisfies AgentsWorkspaceState;
    for (const status of ["queued", "running"] as const) {
      expect(removeAgentFromTeamInState(withTask(status), memberId)).toEqual({
        state: withTask(status),
        blocked: "team-has-tasks",
      });
    }
    // Finished and failed tasks are history: they no longer hold the team.
    for (const status of ["completed", "failed"] as const) {
      expect(removeAgentFromTeamInState(withTask(status), memberId).blocked).toBeNull();
    }
  });

  it("blocks a team with a working member", () => {
    const { state, memberId } = teamWithTwoMembers();
    for (const status of ["running", "planning", "waiting", "blocked"] as const) {
      // The status can be on any member, not only the one being removed.
      const busy = withAgent(state, memberId, { status });
      expect(removeAgentFromTeamInState(busy, memberId).blocked).toBe("team-active");
    }
  });

  it("protects the leader and the deputy", () => {
    const { state, deputyId } = teamWithTwoMembers();
    expect(removeAgentFromTeamInState(state, deputyId).blocked).toBe("is-manager");
    expect(
      agentRemovalBlock({
        group: state.groups[0]!,
        members: state.agents,
        tasks: [],
        agentId: deputyId,
      }),
    ).toBe("is-manager");
  });

  it("refuses an agent that is not a team member", () => {
    const { state } = teamWithTwoMembers();
    const standalone: AgentsWorkspaceState = {
      ...state,
      agents: [...state.agents, { ...state.agents[0]!, id: "solo", groupId: null }],
    };
    expect(removeAgentFromTeamInState(standalone, "solo").blocked).toBe("not-in-team");
    expect(removeAgentFromTeamInState(standalone, "missing").blocked).toBe("missing-agent");
  });

  it("survives a reload with the agent standalone and no links", () => {
    const { state, memberId } = teamWithTwoMembers();
    const saved = JSON.stringify(removeAgentFromTeamInState(state, memberId).state);
    const reloaded = parseWorkspaceState(saved, "project")!;
    const kicked = reloaded.agents.find((agent) => agent.id === memberId)!;
    expect(kicked.groupId).toBeNull();
    expect(reloaded.edges).toHaveLength(0);
    expect(reloaded.groups).toHaveLength(1);
  });
});
