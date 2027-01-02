import { describe, expect, it } from "vite-plus/test";

import { memberUsage, teamTokens } from "./agentUsage";

describe("agent usage", () => {
  it("sums usage across a member's current and earlier sessions", () => {
    const threads = new Map([
      [
        "current",
        {
          providerThreads: [
            {
              id: "pt-1",
              contextUsage: { usedTokens: 20_000, maxTokens: 100_000 },
            },
          ],
          activeProviderThreadId: "pt-1",
        },
      ],
      [
        "earlier",
        {
          providerTurns: [
            {
              tokenUsage: {
                usedTokens: 40_000,
                maxTokens: 100_000,
                updatedAt: "2026-12-28T15:00:00.000Z",
              },
            },
          ],
        },
      ],
    ]);
    const member = {
      threadId: "current",
      pastSessions: [
        { threadId: "earlier", task: "Old work", endedAt: "2026-12-28T15:05:00.000Z" },
        { threadId: "current", task: "Again", endedAt: "2026-12-28T16:05:00.000Z" },
      ],
    };
    expect(memberUsage(member, (id) => threads.get(id))).toEqual({
      usedTokens: 60_000,
      maxTokens: 200_000,
    });
    expect(teamTokens([member], (id) => threads.get(id))).toBe(20_000);
  });
});
