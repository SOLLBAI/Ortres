import type { AgentProfile, RuntimeMode } from "@t3tools/contracts";

import { type DraftId, useComposerDraftStore } from "../../composerDraftStore";
import { agentProfilePrefill } from "./agentProfiles.logic";

/** Starts the draft as the profile, or as none; the profile's model applies only if its instance exists. */
export function applyAgentProfileToDraft(input: {
  readonly draftId: DraftId;
  readonly profile: AgentProfile | undefined;
  readonly instances: ReadonlyArray<{ readonly instanceId: string }>;
  readonly onRuntimeModeChange: (mode: RuntimeMode) => void;
}): void {
  const { draftId, profile } = input;
  const store = useComposerDraftStore.getState();
  const prefill = profile ? agentProfilePrefill(profile) : {};
  store.setDraftThreadContext(draftId, {
    agentProfileId: profile ? profile.id : null,
    ...(prefill.interactionMode ? { interactionMode: prefill.interactionMode } : {}),
  });
  if (prefill.interactionMode) store.setInteractionMode(draftId, prefill.interactionMode);
  if (
    prefill.modelSelection &&
    input.instances.some((entry) => entry.instanceId === prefill.modelSelection?.instanceId)
  ) {
    store.setModelSelection(draftId, prefill.modelSelection, {
      explicit: true,
      replaceOptions: true,
    });
  }
  if (prefill.runtimeMode) input.onRuntimeModeChange(prefill.runtimeMode);
}
