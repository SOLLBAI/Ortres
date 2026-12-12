import { describe, expect, it } from "vite-plus/test";

import { moveTeamBetweenDocuments, teamSummaries } from "./teamMove.ts";

const now = "2026-12-12T05:00:00.000Z";

const source = () => ({
  version: 1,
  projectId: "project-a",
  groups: [
    { id: "team", name: "Hackathon" },
    { id: "other", name: "Other" },
  ],
  agents: [
    {
      id: "manager",
      groupId: "team",
      status: "completed",
      threadId: "thread-a",
      sessionRosterKey: "k",
      keptWorktree: { path: "C:/a/wt", finished: true },
      worktree: "C:/a/wt",
    },
    { id: "member", groupId: "team", status: "failed" },
    { id: "solo", groupId: null, status: "idle", worktree: "C:/solo/wt" },
  ],
  edges: [
    { id: "e1", source: "manager", target: "member" },
    { id: "e2", source: "solo", target: "solo" },
  ],
  tasks: [
    { id: "t1", agentId: "member" },
    { id: "t2", agentId: "solo" },
  ],
  proposals: [{ id: "p1", createdBy: "manager" }],
  groupRequests: [{ id: "r1", groupId: "team", agentId: "member", status: "failed" }],
  events: [
    { id: "ev1", groupId: "team", agentId: null },
    { id: "ev2", agentId: "solo" },
  ],
  messages: { team: [{ id: "m1" }], manager: [{ id: "m2" }], solo: [{ id: "m3" }] },
  viewport: { x: 0, y: 0, zoom: 1 },
  updatedAt: now,
});

const ids = (value: unknown) => (value as ReadonlyArray<{ id: string }>).map((item) => item.id);

describe("moveTeamBetweenDocuments", () => {
  it("moves the team, its members and everything of theirs to the other project", () => {
    const result = moveTeamBetweenDocuments({
      from: source(),
      to: null,
      groupId: "team",
      toProjectId: "project-b",
      now,
    });
    if ("failure" in result) throw new Error(result.failure);
    const { from, to } = result;

    expect(ids(to.groups)).toEqual(["team"]);
    expect(ids(to.agents)).toEqual(["manager", "member"]);
    expect(ids(to.edges)).toEqual(["e1"]);
    expect(ids(to.tasks)).toEqual(["t1"]);
    expect(ids(to.proposals)).toEqual(["p1"]);
    expect(ids(to.groupRequests)).toEqual(["r1"]);
    expect(ids(to.events)).toEqual(["ev1"]);
    expect(Object.keys(to.messages as object).toSorted()).toEqual(["manager", "team"]);
    expect(to.projectId).toBe("project-b");

    expect(ids(from.groups)).toEqual(["other"]);
    expect(ids(from.agents)).toEqual(["solo"]);
    expect(ids(from.edges)).toEqual(["e2"]);
    expect(Object.keys(from.messages as object)).toEqual(["solo"]);
    expect(from.tombstones).toMatchObject({
      groups: ["team"],
      agents: ["manager", "member"],
      edges: ["e1"],
      proposals: ["p1"],
    });
  });

  it("starts each member's next turn in a fresh session in the new folder", () => {
    const result = moveTeamBetweenDocuments({
      from: source(),
      to: null,
      groupId: "team",
      toProjectId: "project-b",
      now,
    });
    if ("failure" in result) throw new Error(result.failure);
    const manager = (result.to.agents as ReadonlyArray<Record<string, unknown>>)[0]!;
    expect(manager.threadId).toBeUndefined();
    expect(manager.sessionRosterKey).toBeUndefined();
    expect(manager.keptWorktree).toBeUndefined();
    expect(manager.worktree).toBe("");
    // An agent outside the team keeps its own checkout.
    const solo = (result.from.agents as ReadonlyArray<Record<string, unknown>>).find(
      (agent) => agent.id === "solo",
    )!;
    expect(solo.worktree).toBe("C:/solo/wt");
    expect(manager.pastSessions).toEqual([
      { threadId: "thread-a", task: "Worked in the previous project", endedAt: now },
    ]);
  });

  it("joins the target workspace's own teams and lifts an old tombstone for the team", () => {
    const result = moveTeamBetweenDocuments({
      from: source(),
      to: {
        projectId: "project-b",
        groups: [{ id: "b-team" }],
        agents: [{ id: "b-agent", groupId: "b-team" }],
        messages: { "b-team": [{ id: "x" }] },
        tombstones: { groups: ["team", "gone"] },
      },
      groupId: "team",
      toProjectId: "project-b",
      now,
    });
    if ("failure" in result) throw new Error(result.failure);
    expect(ids(result.to.groups)).toEqual(["b-team", "team"]);
    expect(ids(result.to.agents)).toEqual(["b-agent", "manager", "member"]);
    expect(Object.keys(result.to.messages as object)).toContain("b-team");
    expect((result.to.tombstones as { groups: string[] }).groups).toEqual(["gone"]);
  });

  it("refuses while a member is running, and when the team is not there", () => {
    const running = source();
    running.groupRequests = [{ id: "r2", groupId: "team", agentId: "member", status: "running" }];
    expect(
      moveTeamBetweenDocuments({ from: running, to: null, groupId: "team", toProjectId: "b", now }),
    ).toEqual({ failure: "team-running" });
    expect(
      moveTeamBetweenDocuments({
        from: source(),
        to: null,
        groupId: "nope",
        toProjectId: "b",
        now,
      }),
    ).toEqual({ failure: "missing-team" });
  });
});

describe("teamSummaries", () => {
  it("lists a project's live teams with their member counts", () => {
    const doc = {
      groups: [
        { id: "a", name: "Alpha", color: "#f00" },
        { id: "b", name: "Gone", deletedAt: now },
      ],
      agents: [
        { id: "1", groupId: "a" },
        { id: "2", groupId: "a" },
        { id: "3", groupId: "b" },
      ],
    };
    expect(teamSummaries(doc, "project-a")).toEqual([
      { projectId: "project-a", groupId: "a", name: "Alpha", color: "#f00", memberCount: 2 },
    ]);
  });
});
