import type { AgentProfile, AgentProfileId } from "@ortres/contracts";
import { describe, expect, it } from "vite-plus/test";

import {
  agentProfileChangedSince,
  agentProfilePrefill,
  resolveAgentProfileHint,
  selectableAgentProfiles,
} from "./agentProfiles.logic";

function profile(id: string, overrides: Partial<AgentProfile> = {}): AgentProfile {
  return {
    id: id as AgentProfileId,
    name: id,
    instructions: "",
    archivedAt: null,
    revision: "1",
    instructionsVisible: true,
    instructionsLength: 0,
    createdAt: "2026-01-01T00:00:00.000Z",
    updatedAt: "2026-01-01T00:00:00.000Z",
    ...overrides,
  } as AgentProfile;
}

describe("agent profile helpers", () => {
  it("lists only unarchived profiles", () => {
    const active = profile("reviewer");
    const archived = profile("old", { archivedAt: "2026-02-01T00:00:00.000Z" } as never);
    expect(selectableAgentProfiles([active, archived])).toEqual([active]);
    expect(selectableAgentProfiles(null)).toEqual([]);
  });

  it("prefills only what the profile defines", () => {
    expect(agentProfilePrefill(profile("bare"))).toEqual({});
    expect(
      agentProfilePrefill(
        profile("full", { runtimeMode: "full-access", interactionMode: "plan" } as never),
      ),
    ).toEqual({ runtimeMode: "full-access", interactionMode: "plan" });
  });

  it("resolves a deleted profile to its id, and waits for the list before judging", () => {
    const known = profile("reviewer");
    expect(resolveAgentProfileHint(known.id, [known])).toEqual({ kind: "profile", profile: known });
    expect(resolveAgentProfileHint("gone" as AgentProfileId, [known])).toEqual({
      kind: "missing",
      id: "gone",
    });
    expect(resolveAgentProfileHint("gone" as AgentProfileId, null)).toBeNull();
  });
});

describe("agentProfileChangedSince", () => {
  it("is true only for an edit after the thread's last message", () => {
    const profile = { updatedAt: "2026-12-21T10:00:00.000Z" };
    expect(agentProfileChangedSince(profile, "2026-12-21T09:59:00.000Z")).toBe(true);
    expect(agentProfileChangedSince(profile, "2026-12-21T10:01:00.000Z")).toBe(false);
  });
});
