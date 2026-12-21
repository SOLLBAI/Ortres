import { describe, expect, it } from "vite-plus/test";

import { agentSessionThreads, sessionTitleFromMessage } from "./agentSessions";
import { TEAM_SESSION_THREAD_TAG } from "./teamSessionTag";

const shell = (
  id: string,
  overrides: Partial<Parameters<typeof agentSessionThreads>[0][number]> = {},
) => ({
  id: id as never,
  agentProfileId: "profile-reviewer" as never,
  archivedAt: null,
  deletedAt: null,
  tags: [],
  lineage: { relationshipToParent: null } as never,
  latestUserMessageAt: null,
  updatedAt: "2026-12-20T10:00:00.000Z",
  ...overrides,
});

describe("agentSessionThreads", () => {
  it("lists the agent's own threads, newest first", () => {
    const sessions = agentSessionThreads(
      [
        shell("old", { latestUserMessageAt: "2026-12-19T10:00:00.000Z" }),
        shell("new", { latestUserMessageAt: "2026-12-21T10:00:00.000Z" }),
        shell("other", { agentProfileId: "profile-researcher" as never }),
      ],
      "profile-reviewer",
    );
    expect(sessions.map((session) => session.id)).toEqual(["new", "old"]);
  });

  it("leaves out team sessions, subagents, archived and deleted threads", () => {
    const sessions = agentSessionThreads(
      [
        shell("kept"),
        shell("team", { tags: [TEAM_SESSION_THREAD_TAG] }),
        shell("child", { lineage: { relationshipToParent: "subagent" } as never }),
        shell("archived", { archivedAt: "2026-12-20T11:00:00.000Z" }),
        shell("deleted", { deletedAt: "2026-12-20T11:00:00.000Z" }),
      ],
      "profile-reviewer",
    );
    expect(sessions.map((session) => session.id)).toEqual(["kept"]);
  });
});

describe("sessionTitleFromMessage", () => {
  it("takes the first line and shortens a long one", () => {
    expect(sessionTitleFromMessage("  Fix the login bug\nmore detail")).toBe("Fix the login bug");
    expect(sessionTitleFromMessage("x".repeat(100))).toHaveLength(80);
  });
});
