import type { AgentProfile, AgentProfileId } from "@t3tools/contracts";
import { describe, expect, it } from "vite-plus/test";

import { selectableAgentProfiles } from "./agentProfiles.ts";

function profile(id: string, archivedAt: string | null = null): AgentProfile {
  return {
    id: id as AgentProfileId,
    name: id,
    instructions: "",
    archivedAt,
    revision: "1",
    instructionsVisible: true,
    instructionsLength: 0,
    createdAt: "2026-01-01T00:00:00.000Z",
    updatedAt: "2026-01-01T00:00:00.000Z",
  } as AgentProfile;
}

describe("selectableAgentProfiles", () => {
  it("offers only unarchived profiles, and none before the list arrives", () => {
    const active = profile("reviewer");
    const archived = profile("old", "2026-02-01T00:00:00.000Z");
    expect(selectableAgentProfiles([active, archived])).toEqual([active]);
    expect(selectableAgentProfiles(null)).toEqual([]);
  });
});
