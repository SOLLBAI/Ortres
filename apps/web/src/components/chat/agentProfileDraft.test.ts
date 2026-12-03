import { scopedProjectKey, scopeProjectRef } from "@t3tools/client-runtime/environment";
import {
  type AgentProfile,
  type AgentProfileId,
  EnvironmentId,
  ProjectId,
  ProviderInstanceId,
  ThreadId,
} from "@t3tools/contracts";
import { describe, expect, it, vi } from "vite-plus/test";

import { DraftId, useComposerDraftStore } from "../../composerDraftStore";
import { applyAgentProfileToDraft } from "./agentProfileDraft";

const CODEX = ProviderInstanceId.make("codex");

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

function seedDraft(name: string) {
  useComposerDraftStore.setState(useComposerDraftStore.getInitialState(), true);
  const projectRef = scopeProjectRef(EnvironmentId.make("local"), ProjectId.make("acme"));
  const draftId = DraftId.make(name);
  useComposerDraftStore
    .getState()
    .setLogicalProjectDraftThreadId(scopedProjectKey(projectRef), projectRef, draftId, {
      threadId: ThreadId.make(`${name}-thread`),
    });
  return draftId;
}

describe("applyAgentProfileToDraft", () => {
  it("starts the draft as the profile with its mode, and its model only where the instance exists", () => {
    const reviewer = profile("reviewer", {
      interactionMode: "plan",
      runtimeMode: "approval-required",
      modelSelection: { instanceId: CODEX, model: "gpt-5" },
    });
    for (const [name, instances, model] of [
      ["with-instance", [{ instanceId: CODEX }], "gpt-5"],
      ["without-instance", [], undefined],
    ] as const) {
      const draftId = seedDraft(name);
      const onRuntimeModeChange = vi.fn();

      applyAgentProfileToDraft({ draftId, profile: reviewer, instances, onRuntimeModeChange });

      const state = useComposerDraftStore.getState();
      expect(state.getDraftSession(draftId)).toMatchObject({
        agentProfileId: reviewer.id,
        interactionMode: "plan",
      });
      expect(state.getComposerDraft(draftId)?.interactionMode).toBe("plan");
      expect(state.getComposerDraft(draftId)?.modelSelectionByProvider[CODEX]?.model).toBe(model);
      expect(onRuntimeModeChange).toHaveBeenCalledWith("approval-required");
    }
  });

  it("clears the profile when none is chosen", () => {
    const draftId = seedDraft("cleared");
    const noop = { instances: [], onRuntimeModeChange: () => {} };
    applyAgentProfileToDraft({ draftId, profile: profile("reviewer"), ...noop });

    applyAgentProfileToDraft({ draftId, profile: undefined, ...noop });

    expect(useComposerDraftStore.getState().getDraftSession(draftId)?.agentProfileId).toBe(
      undefined,
    );
  });
});
