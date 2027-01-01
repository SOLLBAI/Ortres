import type { ScopedThreadRef } from "@ortres/contracts";
import { pendingDraftWork } from "../components/chat/pendingDraftWork";
import { countPreparingComposerImages } from "../components/chat/preparingComposerImages";
import {
  composerDraftHasUserContent,
  composerTargetKey,
  useComposerDraftStore,
} from "../composerDraftStore";

/** Whether a thread's composer still holds text, attachments, or work on its way out. */
export function draftHasUnsentWork(threadRef: ScopedThreadRef): boolean {
  const state = useComposerDraftStore.getState();
  const key = composerTargetKey(threadRef);
  return (
    composerDraftHasUserContent(state.getComposerDraft(threadRef)) ||
    countPreparingComposerImages(key) > 0 ||
    pendingDraftWork.has(key) ||
    state.backgroundSubmissionThreadKeys[key] === true
  );
}
