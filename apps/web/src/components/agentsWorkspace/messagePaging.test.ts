import { describe, expect, it } from "vite-plus/test";

import { busyConversationIds, INITIAL_MESSAGE_PAGE, trimToHotWindow } from "./messagePaging";
import type { AgentsWorkspaceState, WorkspaceMessage } from "./types";
import { seedWorkspace } from "./workspaceData";

function messages(count: number, prefix = "m"): WorkspaceMessage[] {
  return Array.from({ length: count }, (_, index) => ({
    id: `${prefix}${index}`,
    role: "user" as const,
    text: "x",
    at: "2026-12-09T10:00:00.000Z",
  }));
}

function withMessages(list: Record<string, ReadonlyArray<WorkspaceMessage>>): AgentsWorkspaceState {
  return { ...seedWorkspace("project", "/repo"), messages: list };
}

describe("the hot message window", () => {
  it("keeps only the opening page of a closed conversation once a save holds it", () => {
    const state = withMessages({ closed: messages(100), open: messages(100) });
    const { state: trimmed, trimmed: ids } = trimToHotWindow(state, state, new Set(["open"]));
    expect(ids).toEqual(["closed"]);
    expect(trimmed.messages.closed).toHaveLength(INITIAL_MESSAGE_PAGE);
    expect(trimmed.messages.closed?.at(-1)?.id).toBe("m99");
    expect(trimmed.messages.open).toHaveLength(100);
  });

  it("never drops a message the saved snapshot did not hold", () => {
    const saved = withMessages({ closed: messages(10) });
    const state = withMessages({ closed: [...messages(10), ...messages(90, "new")] });
    const { state: trimmed } = trimToHotWindow(state, saved, new Set());
    expect(trimmed.messages.closed).toHaveLength(90);
    expect(trimmed.messages.closed?.[0]?.id).toBe("new0");
  });

  it("returns the same state when nothing is over the window", () => {
    const state = withMessages({ closed: messages(INITIAL_MESSAGE_PAGE) });
    expect(trimToHotWindow(state, state, new Set()).state).toBe(state);
  });

  it("treats a team with a running request as busy", () => {
    const state: AgentsWorkspaceState = {
      ...withMessages({}),
      groupRequests: [
        {
          id: "r",
          groupId: "team",
          agentId: "member",
          messageId: "m",
          text: "x",
          status: "running",
          createdAt: "2026-12-09T10:00:00.000Z",
        },
      ],
    };
    expect(busyConversationIds(state).has("team")).toBe(true);
  });
});
