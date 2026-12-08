import { describe, expect, it } from "vite-plus/test";

import { groupActivityEvents } from "./teamActivity";
import type { WorkspaceEvent } from "./types";

const at = "2026-01-01T10:00:00.000Z";
const event = (id: string, patch: Partial<WorkspaceEvent>): WorkspaceEvent => ({
  id,
  at,
  agentId: null,
  text: id,
  tone: "info",
  ...patch,
});

describe("groupActivityEvents", () => {
  const events = [
    event("seed", { text: "Workspace created with a starter delivery team." }),
    event("team-a", { groupId: "a", text: "Team A created." }),
    event("member-a", { agentId: "a-1", text: "Member A worked." }),
    event("team-b", { groupId: "b", text: "Team B created." }),
    event("member-b", { agentId: "b-1", text: "Member B worked." }),
  ];

  it("shows a team's own events and its members', never the workspace seed", () => {
    expect(groupActivityEvents(events, "a", new Set(["a-1"])).map((entry) => entry.id)).toEqual([
      "team-a",
      "member-a",
    ]);
  });

  it("does not show another team's launch or members", () => {
    expect(groupActivityEvents(events, "b", new Set(["b-1"])).map((entry) => entry.id)).toEqual([
      "team-b",
      "member-b",
    ]);
  });
});
