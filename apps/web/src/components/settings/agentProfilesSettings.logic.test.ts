import type { AgentProfile } from "@t3tools/contracts";
import { describe, expect, it } from "vite-plus/test";

import {
  EMPTY_AGENT_PROFILE_DRAFT,
  agentProfileDraftProblem,
  draftToFields,
  profileToDraft,
  splitAgentProfiles,
} from "./agentProfilesSettings.logic";

function profile(overrides: Partial<AgentProfile> & { name: string }): AgentProfile {
  return {
    id: overrides.name.toLowerCase(),
    instructions: "Be brief.",
    createdAt: "2026-01-01T00:00:00.000Z",
    updatedAt: "2026-01-01T00:00:00.000Z",
    archivedAt: null,
    revision: "r1",
    instructionsVisible: true,
    instructionsLength: 9,
    ...overrides,
  } as AgentProfile;
}

describe("agent profile draft", () => {
  it("requires a name and bounds instructions", () => {
    expect(agentProfileDraftProblem(EMPTY_AGENT_PROFILE_DRAFT)).toBe("name-required");
    expect(agentProfileDraftProblem({ ...EMPTY_AGENT_PROFILE_DRAFT, name: "  Rev " })).toBeNull();
    expect(
      agentProfileDraftProblem({
        ...EMPTY_AGENT_PROFILE_DRAFT,
        name: "Rev",
        instructions: "x".repeat(16_001),
      }),
    ).toBe("instructions-too-long");
  });

  it("omits empty optional fields", () => {
    expect(
      draftToFields({ ...EMPTY_AGENT_PROFILE_DRAFT, name: " Rev ", description: " " }),
    ).toEqual({ name: "Rev", instructions: "" });
  });

  it("keeps the stored model and accent color when editing", () => {
    const stored = profile({
      name: "Rev",
      accentColor: "#fff",
      modelSelection: { instanceId: "codex", model: "gpt" } as AgentProfile["modelSelection"],
    });
    const fields = draftToFields({ ...profileToDraft(stored), runtimeMode: "auto" });
    expect(fields.modelSelection).toEqual(stored.modelSelection);
    expect(fields.accentColor).toBe("#fff");
    expect(fields.runtimeMode).toBe("auto");
  });

  it("splits active from archived, sorted by name", () => {
    const result = splitAgentProfiles([
      profile({ name: "b" }),
      profile({ name: "a", archivedAt: "2026-02-01T00:00:00.000Z" }),
      profile({ name: "A2" }),
    ]);
    expect(result.active.map((entry) => entry.name)).toEqual(["A2", "b"]);
    expect(result.archived.map((entry) => entry.name)).toEqual(["a"]);
  });
});
