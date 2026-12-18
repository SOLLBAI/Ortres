import { describe, expect, it } from "vite-plus/test";

import {
  createTeamStartupHold,
  heldTeamHasWork,
  isTeamHeldSinceStart,
  startupHoldScope,
} from "./teamStartupHold";
import type { AgentsWorkspaceState, WorkspaceAgent, WorkspaceTask } from "./types";

const AT = "2026-01-01T10:00:00.000Z";

function agent(id: string, overrides: Partial<WorkspaceAgent> = {}): WorkspaceAgent {
  return {
    id,
    name: id,
    groupId: "team",
    status: "idle",
    progress: 0,
    currentTask: "",
    parentId: null,
    ...overrides,
  } as unknown as WorkspaceAgent;
}

function queued(id: string): WorkspaceTask {
  return {
    id,
    agentId: "lead",
    title: `Fix issue ${id}`,
    status: "queued",
    progress: 0,
    startedAt: AT,
    finishedAt: null,
    result: "",
    assignedBy: "lead",
    depth: 1,
    queue: { groupId: "team", key: id },
  };
}

function team(overrides: Partial<AgentsWorkspaceState> = {}): AgentsWorkspaceState {
  return {
    version: 1,
    projectId: "project",
    agents: [agent("lead"), agent("dev")],
    groups: [
      {
        id: "team",
        name: "Team",
        color: "#5b8cff",
        leaderId: "lead",
        deputyId: "lead",
        collapsed: false,
      },
    ],
    edges: [],
    tasks: [],
    messages: { team: [] },
    events: [],
    viewport: { x: 0, y: 0, zoom: 1 },
    updatedAt: AT,
    ...overrides,
  };
}

describe("teamStartupHold", () => {
  const scope = startupHoldScope("env", "project");

  it("holds every team that exists when the app starts until it is let go", () => {
    const hold = createTeamStartupHold();
    const state = team();
    expect(isTeamHeldSinceStart(hold, scope, state, "team")).toBe(true);
    expect(hold.release(scope, "team")).toBe(true);
    expect(isTeamHeldSinceStart(hold, scope, state, "team")).toBe(false);
    // Letting it go again changes nothing.
    expect(hold.release(scope, "team")).toBe(false);
  });

  it("keeps each project's teams apart and never holds a standalone agent or a deleted team", () => {
    const hold = createTeamStartupHold();
    hold.release(startupHoldScope("env", "other"), "team");
    expect(isTeamHeldSinceStart(hold, scope, team(), "team")).toBe(true);
    // A standalone agent's chat uses its own id, which is no team.
    expect(isTeamHeldSinceStart(hold, scope, team(), "dev")).toBe(false);
    const deleted = team({ groups: [{ ...team().groups[0]!, deletedAt: AT }] });
    expect(isTeamHeldSinceStart(hold, scope, deleted, "team")).toBe(false);
  });

  it("tells listeners when a team is let go", () => {
    const hold = createTeamStartupHold();
    let calls = 0;
    const unsubscribe = hold.subscribe(() => {
      calls += 1;
    });
    const before = hold.version();
    hold.release(scope, "team");
    hold.release(scope, "team");
    expect(calls).toBe(1);
    expect(hold.version()).not.toBe(before);
    unsubscribe();
    hold.release(scope, "other");
    expect(calls).toBe(1);
  });
});

describe("heldTeamHasWork", () => {
  const group = { id: "team" };

  it("is false for a held team with nothing waiting, so no bar shows", () => {
    expect(heldTeamHasWork(team(), group)).toBe(false);
  });

  it("is true for queued tasks alone, with no interrupted member", () => {
    expect(heldTeamHasWork(team({ tasks: [queued("1974")] }), group)).toBe(true);
  });

  it("is true for unread replies, waiting messages, a run still out or held follow-ups", () => {
    expect(
      heldTeamHasWork(
        team({
          agents: [
            agent("lead", { pendingReplies: [{ fromName: "dev", text: "done" }] }),
            agent("dev"),
          ],
        }),
        group,
      ),
    ).toBe(true);
    expect(
      heldTeamHasWork(
        team({
          messages: {
            team: [
              {
                id: "m1",
                role: "user",
                text: "hi",
                at: AT,
                recipientId: "lead",
                pending: true,
              },
            ],
          } as unknown as AgentsWorkspaceState["messages"],
        }),
        group,
      ),
    ).toBe(true);
    expect(
      heldTeamHasWork(
        team({
          groupRequests: [
            {
              id: "r1",
              groupId: "team",
              agentId: "dev",
              text: "Fix",
              status: "running",
              createdAt: AT,
            },
          ] as unknown as NonNullable<AgentsWorkspaceState["groupRequests"]>,
        }),
        group,
      ),
    ).toBe(true);
    expect(heldTeamHasWork(team(), group, 2)).toBe(true);
  });
});
