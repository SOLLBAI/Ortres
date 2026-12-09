import { scopedThreadKey } from "@t3tools/client-runtime/environment";
import { describe, expect, it } from "vite-plus/test";

import { TEAM_SESSION_THREAD_TAG } from "./agentsWorkspace/teamSessionTag";
import { isChatSidebarThread, resolveLastVisitedChatThread } from "./chatSidebarThread";

const thread = (id: string, overrides: Record<string, unknown> = {}) => ({
  environmentId: "environment-1" as never,
  id: id as never,
  archivedAt: null,
  tags: [] as ReadonlyArray<string>,
  ...overrides,
});

const key = (id: string) =>
  scopedThreadKey({ environmentId: "environment-1" as never, threadId: id as never });

describe("resolveLastVisitedChatThread", () => {
  it("skips a team member's session even when it is the most recently visited", () => {
    const teamThread = thread("team-member", { tags: [TEAM_SESSION_THREAD_TAG] });
    const chatThread = thread("chat");
    const lastVisitedAtById = {
      [key("team-member")]: "2026-12-09T12:00:00.000Z",
      [key("chat")]: "2026-12-09T11:00:00.000Z",
    };

    expect(resolveLastVisitedChatThread([teamThread, chatThread], lastVisitedAtById)?.id).toBe(
      "chat",
    );
  });

  it("returns no chat thread when only a team session was visited", () => {
    const teamThread = thread("team-member", { tags: [TEAM_SESSION_THREAD_TAG] });

    expect(
      resolveLastVisitedChatThread([teamThread], {
        [key("team-member")]: "2026-12-09T12:00:00.000Z",
      }),
    ).toBeNull();
  });

  it("uses the last visit, not activity, so a busy unvisited thread does not win", () => {
    const visited = thread("visited", { updatedAt: "2026-12-09T10:00:00.000Z" });
    const busy = thread("busy", { updatedAt: "2026-12-09T12:00:00.000Z" });

    expect(
      resolveLastVisitedChatThread([visited, busy], {
        [key("visited")]: "2026-12-09T11:00:00.000Z",
      })?.id,
    ).toBe("visited");
  });

  it("picks the most recently visited chat thread", () => {
    const older = thread("older");
    const newer = thread("newer");

    expect(
      resolveLastVisitedChatThread([older, newer], {
        [key("older")]: "2026-12-09T11:00:00.000Z",
        [key("newer")]: "2026-12-09T12:00:00.000Z",
      })?.id,
    ).toBe("newer");
  });

  it("skips archived threads", () => {
    const archived = thread("archived", { archivedAt: "2026-12-09T12:00:00.000Z" });

    expect(
      resolveLastVisitedChatThread([archived], {
        [key("archived")]: "2026-12-09T12:00:00.000Z",
      }),
    ).toBeNull();
  });

  it("returns null when no thread the chat sidebar shows was visited", () => {
    expect(resolveLastVisitedChatThread([thread("chat")], {})).toBeNull();
  });
});

describe("isChatSidebarThread", () => {
  it("rejects archived threads and team sessions", () => {
    expect(isChatSidebarThread(thread("chat"))).toBe(true);
    expect(
      isChatSidebarThread(thread("archived", { archivedAt: "2026-12-09T00:00:00.000Z" })),
    ).toBe(false);
    expect(isChatSidebarThread(thread("team", { tags: [TEAM_SESSION_THREAD_TAG] }))).toBe(false);
  });
});
