import { describe, expect, it } from "vite-plus/test";

import {
  adoptPastSessions,
  dropPastSessions,
  expiredPastSessions,
  markPastSessionsArchived,
  MAX_PAST_SESSIONS,
  ORPHAN_SESSION_GRACE_MS,
  orphanTeamSessions,
  PAST_SESSION_RETENTION_MS,
  pastSessionsNewestFirst,
  pastSessionsToArchive,
  retireSession,
  type TeamSessionShell,
} from "./retiredSessions";
import { purgedSessionThreadIds } from "./teamDeletion";
import type {
  AgentsWorkspaceState,
  WorkspaceAgent,
  WorkspaceGroupRequest,
  WorkspacePastSession,
} from "./types";

const AT = "2026-01-01T10:00:00.000Z";
const NOW = Date.parse(AT);

function member(id: string, extra: Partial<WorkspaceAgent> = {}): WorkspaceAgent {
  return { id, name: id, groupId: "team", ...extra } as unknown as WorkspaceAgent;
}

function stateWith(
  agents: ReadonlyArray<WorkspaceAgent>,
  groupRequests: ReadonlyArray<Partial<WorkspaceGroupRequest>> = [],
): AgentsWorkspaceState {
  return {
    version: 1,
    projectId: "p",
    agents,
    groups: [],
    edges: [],
    tasks: [],
    messages: {},
    events: [],
    viewport: { x: 0, y: 0, zoom: 1 },
    updatedAt: AT,
    groupRequests: groupRequests.map((request, index) => ({
      id: `req-${index}`,
      groupId: "team",
      agentId: "a",
      messageId: `m-${index}`,
      text: "task",
      status: "done",
      createdAt: AT,
      ...request,
    })),
  } as AgentsWorkspaceState;
}

const past = (threadId: string, extra: Partial<WorkspacePastSession> = {}) => ({
  threadId,
  task: `task ${threadId}`,
  endedAt: AT,
  ...extra,
});

const shell = (threadId: string, extra: Partial<TeamSessionShell> = {}): TeamSessionShell => ({
  threadId,
  createdAt: new Date(NOW - 2 * ORPHAN_SESSION_GRACE_MS).toISOString(),
  archivedAt: null,
  canArchive: true,
  ...extra,
});

describe("a member's past sessions", () => {
  it("records the session it leaves once, and never its current one", () => {
    const agent = member("a", { threadId: "t2", pastSessions: [past("t1")] });
    const retired = retireSession(agent, { threadId: "t1", task: "again", at: AT });
    expect(retired.pastSessions).toEqual([{ threadId: "t1", task: "again", endedAt: AT }]);
    expect(retireSession(agent, { threadId: undefined, task: "x", at: AT })).toBe(agent);
  });

  it("archives a past session only once no request runs or waits in it", () => {
    const state = stateWith(
      [member("a", { threadId: "t3", pastSessions: [past("t1"), past("t2")] })],
      [
        { threadId: "t1", status: "done" },
        // Held for Continue: it resumes in this session, so it stays open.
        { threadId: "t2", status: "running", interrupted: { status: "cancelled", workSoFar: "" } },
      ],
    );
    expect(pastSessionsToArchive(state, new Map())).toEqual({
      archive: ["t1"],
      alreadyArchived: [],
    });
  });

  it("waits while the client sees a run in it, and records one already archived", () => {
    const state = stateWith([member("a", { pastSessions: [past("t1"), past("t2"), past("t3")] })]);
    const shells = new Map([
      ["t1", shell("t1", { canArchive: false })],
      ["t2", shell("t2", { archivedAt: AT })],
    ]);
    expect(pastSessionsToArchive(state, shells)).toEqual({
      archive: ["t3"],
      alreadyArchived: ["t2"],
    });
  });

  it("never archives a thread that is another agent's current session", () => {
    const state = stateWith([
      member("a", { pastSessions: [past("shared")] }),
      member("b", { threadId: "shared" }),
    ]);
    expect(pastSessionsToArchive(state, new Map()).archive).toEqual([]);
  });

  it("marks archived sessions and leaves the state alone when nothing changes", () => {
    const state = stateWith([member("a", { pastSessions: [past("t1"), past("t2")] })]);
    const marked = markPastSessionsArchived(state, ["t1"], AT);
    expect(marked.agents[0]?.pastSessions).toEqual([past("t1", { archivedAt: AT }), past("t2")]);
    expect(markPastSessionsArchived(marked, ["t1"], AT)).toBe(marked);
    expect(markPastSessionsArchived(marked, [], AT)).toBe(marked);
  });

  it("deletes archived sessions after the retention window or beyond the cap", () => {
    const old = new Date(NOW - PAST_SESSION_RETENTION_MS - 1).toISOString();
    const state = stateWith([
      member("a", {
        pastSessions: [
          past("old", { archivedAt: old }),
          past("new", { archivedAt: AT }),
          past("open"),
        ],
      }),
    ]);
    expect(expiredPastSessions(state, NOW)).toEqual(["old"]);

    const many = Array.from({ length: MAX_PAST_SESSIONS + 2 }, (_, index) =>
      past(`s${index}`, { archivedAt: AT }),
    );
    expect(expiredPastSessions(stateWith([member("b", { pastSessions: many })]), NOW)).toEqual([
      "s0",
      "s1",
    ]);
    expect(
      dropPastSessions(state, ["old"]).agents[0]?.pastSessions?.map((s) => s.threadId),
    ).toEqual(["new", "open"]);
  });

  it("lists past sessions newest first", () => {
    const agent = member("a", {
      pastSessions: [past("b", { endedAt: "2026-01-02T00:00:00.000Z" }), past("a")],
    });
    expect(pastSessionsNewestFirst(agent).map((s) => s.threadId)).toEqual(["b", "a"]);
  });

  it("deletes a purged team's past sessions with its current ones", () => {
    const state = {
      ...stateWith([member("a", { threadId: "now", pastSessions: [past("before")] })]),
      groups: [{ id: "team", deletedAt: "2020-01-01T00:00:00.000Z", deleteSessions: true }],
    } as unknown as AgentsWorkspaceState;
    expect(purgedSessionThreadIds(state, NOW)).toEqual(["now", "before"]);
  });
});

describe("team sessions no member names any more", () => {
  it("adopts one a request names into that member's past sessions, archives the rest", () => {
    const state = stateWith(
      [member("a", { threadId: "current", pastSessions: [past("known")] })],
      [{ agentId: "a", threadId: "left", text: "Write the tests" }],
    );
    const shells = [
      shell("current"),
      shell("known"),
      shell("left"),
      shell("stray"),
      shell("busy", { canArchive: false }),
      shell("archived", { archivedAt: AT }),
      // Too new: another tab may have just started it.
      shell("young", { createdAt: new Date(NOW - 1000).toISOString() }),
    ];
    const orphans = orphanTeamSessions(state, shells, NOW);
    expect(orphans.archive).toEqual(["stray"]);
    expect(orphans.adopt).toEqual([
      { agentId: "a", threadId: "left", task: "Write the tests", endedAt: shells[2]!.createdAt },
    ]);
    const adopted = adoptPastSessions(state, orphans.adopt);
    expect(adopted.agents[0]?.pastSessions?.map((s) => s.threadId)).toEqual(["known", "left"]);
    expect(orphanTeamSessions(adopted, shells, NOW).adopt).toEqual([]);
  });
});
