import type { AgentProfile, AgentProfileId } from "@t3tools/contracts";
import { describe, expect, it } from "vite-plus/test";

import {
  agentProfilePrefill,
  providerIgnoresAgentProfileInstructions,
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
  it("flags only the drivers that drop app context", () => {
    for (const driver of ["cursor", "muse", "omp", "opencode", "pi"]) {
      expect(providerIgnoresAgentProfileInstructions(driver)).toBe(true);
    }
    for (const driver of ["codex", "claudeAgent", "acp", "grok"]) {
      expect(providerIgnoresAgentProfileInstructions(driver)).toBe(false);
    }
  });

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
