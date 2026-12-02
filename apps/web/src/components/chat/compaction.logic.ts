import type { ProviderDriverKind, ProviderInstanceId } from "@t3tools/contracts";
import { msg } from "gt-react";

import { getActiveLocale, m, type MessageResolver } from "../../i18n/messages";
import {
  resolveSelectableProviderInstanceEntry,
  type ProviderInstanceEntry,
} from "../../providerInstances";

function providerSupportsManualCompaction(
  provider: ProviderInstanceEntry | null | undefined,
): boolean {
  return provider?.snapshot.slashCommands.some((command) => command.name === "compact") ?? false;
}

export function hasAvailableCompactionProvider(input: {
  readonly providers: ReadonlyArray<ProviderInstanceEntry>;
  readonly driverKind: ProviderDriverKind;
  readonly instanceId: ProviderInstanceId | null;
  readonly lockedInstanceId: ProviderInstanceId | null;
}): boolean {
  const driverProviders = input.providers.filter(
    (provider) => provider.driverKind === input.driverKind,
  );
  const lockedContinuationGroupKey = input.lockedInstanceId
    ? driverProviders.find((provider) => provider.instanceId === input.lockedInstanceId)
        ?.continuationGroupKey
    : undefined;
  const compatibleProviders = lockedContinuationGroupKey
    ? driverProviders.filter(
        (provider) => provider.continuationGroupKey === lockedContinuationGroupKey,
      )
    : driverProviders;

  return providerSupportsManualCompaction(
    resolveSelectableProviderInstanceEntry(compatibleProviders, input.instanceId ?? undefined),
  );
}

export function formatContextWindowCompactionMessage(
  autoCompactThreshold?: number | null,
  resolve: MessageResolver = m,
  locale: string = getActiveLocale(),
): string {
  if (typeof autoCompactThreshold === "number" && autoCompactThreshold > 0) {
    return resolve(
      msg("Compacts automatically at about {tokens} tokens.", {
        tokens: autoCompactThreshold.toLocaleString(locale),
      }),
    );
  }
  return resolve(msg("Context compacts automatically when needed."));
}

/** Why `/compact` cannot run now, or null when it can. */
export function manualCompactionUnavailableReason(
  input: {
    readonly canOperateThread: boolean;
    readonly hasThread: boolean;
    readonly hasCompactableConversation: boolean;
    readonly hasProject: boolean;
    readonly isServerThread: boolean;
    readonly providerAvailable: boolean;
    readonly isWorking: boolean;
    readonly isRevertingCheckpoint: boolean;
    readonly threadDetailLoading: boolean;
    readonly isPreparingWorktree: boolean;
    readonly environmentUnavailable: boolean;
    readonly pendingApprovals: number;
    readonly pendingUserInputs: number;
  },
  resolve: MessageResolver = m,
): string | null {
  if (!input.canOperateThread) {
    return resolve(msg("You don't have permission to compact this thread."));
  }
  if (!input.hasThread || !input.hasProject) {
    return resolve(msg("Start a conversation before compacting."));
  }
  if (!input.isServerThread) {
    return resolve(msg("Only threads running on the server can be compacted."));
  }
  if (!input.providerAvailable) {
    return resolve(msg("This provider does not support compaction."));
  }
  if (!input.hasCompactableConversation) {
    return resolve(msg("This thread has no earlier conversation to compact yet."));
  }
  if (input.isWorking) {
    return resolve(msg("Wait for the current turn to finish before compacting."));
  }
  if (input.pendingApprovals > 0 || input.pendingUserInputs > 0) {
    return resolve(msg("Answer the pending request before compacting."));
  }
  if (input.isRevertingCheckpoint) {
    return resolve(msg("Wait for the checkpoint revert to finish."));
  }
  if (input.threadDetailLoading) {
    return resolve(msg("Wait for the thread to finish loading."));
  }
  if (input.isPreparingWorktree) {
    return resolve(msg("Wait for the worktree to finish preparing."));
  }
  if (input.environmentUnavailable) {
    return resolve(msg("Reconnect the environment before compacting."));
  }
  return null;
}
