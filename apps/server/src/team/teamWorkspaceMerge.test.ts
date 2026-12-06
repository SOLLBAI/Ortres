import { describe, expect, it } from "vite-plus/test";

import { mergedState } from "./TeamWorkspaceService.ts";

const at = "2026-01-01T00:00:00.000Z";

describe("mergedState", () => {
  it("keeps conversations the incoming document does not include", () => {
    const existing = JSON.stringify({
      agents: [{ id: "a" }],
      messages: {
        "agent-1": [{ id: "old-1", at }],
        "agent-2": [{ id: "keep-me", at }],
      },
    });
    const incoming = JSON.stringify({
      agents: [{ id: "a" }],
      messages: { "agent-1": [{ id: "new-2", at: "2026-01-01T00:00:01.000Z" }] },
    });

    const messages = (
      JSON.parse(mergedState(existing, incoming)) as {
        messages: Record<string, ReadonlyArray<{ id: string }>>;
      }
    ).messages;
    expect(messages["agent-1"]?.map((message) => message.id)).toEqual(["old-1", "new-2"]);
    expect(messages["agent-2"]?.map((message) => message.id)).toEqual(["keep-me"]);
  });

  it("takes the incoming document as-is when either side has no messages field", () => {
    const incoming = JSON.stringify({ agents: [{ id: "a" }] });
    expect(mergedState(JSON.stringify({ agents: [], messages: {} }), incoming)).toBe(incoming);
  });
});
