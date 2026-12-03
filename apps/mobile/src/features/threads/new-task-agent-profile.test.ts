import type { AgentProfile, AgentProfileId } from "@t3tools/contracts";
import { describe, expect, it } from "vite-plus/test";

import { resolveNewTaskAgentProfilePicker } from "./new-task-agent-profile";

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

const reviewer = profile("reviewer", { name: "Reviewer", icon: "🔍" });
const archived = profile("old", {
  archivedAt: "2026-02-01T00:00:00.000Z",
} as Partial<AgentProfile>);

describe("resolveNewTaskAgentProfilePicker", () => {
  it("hides the picker until the environment offers a profile, unless one is chosen", () => {
    for (const input of [
      { profiles: null, failed: false },
      { profiles: null, failed: true },
      { profiles: [], failed: false },
      { profiles: [archived], failed: false },
    ]) {
      expect(resolveNewTaskAgentProfilePicker({ ...input, selectedId: undefined }).visible).toBe(
        false,
      );
      expect(resolveNewTaskAgentProfilePicker({ ...input, selectedId: reviewer.id }).visible).toBe(
        true,
      );
    }
    expect(
      resolveNewTaskAgentProfilePicker({
        profiles: [reviewer],
        failed: false,
        selectedId: undefined,
      }),
    ).toEqual({
      visible: true,
      selectedLabel: null,
      rows: { kind: "ready", profiles: [reviewer] },
    });
  });

  it("offers unarchived profiles and names the chosen one, or its id once it is gone", () => {
    const ready = resolveNewTaskAgentProfilePicker({
      profiles: [reviewer, archived],
      failed: false,
      selectedId: reviewer.id,
    });
    expect(ready.rows).toEqual({ kind: "ready", profiles: [reviewer] });
    expect(ready.selectedLabel).toBe("🔍 Reviewer");
    expect(
      resolveNewTaskAgentProfilePicker({
        profiles: [reviewer],
        failed: false,
        selectedId: "deleted" as AgentProfileId,
      }).selectedLabel,
    ).toBe("deleted");
  });

  it("tells loading apart from an unavailable list", () => {
    expect(
      resolveNewTaskAgentProfilePicker({ profiles: null, failed: false, selectedId: reviewer.id })
        .rows,
    ).toEqual({ kind: "loading" });
    expect(
      resolveNewTaskAgentProfilePicker({ profiles: null, failed: true, selectedId: reviewer.id })
        .rows,
    ).toEqual({ kind: "unavailable" });
  });
});
