import { ProviderDriverKind, ProviderInstanceId, type ServerProvider } from "@t3tools/contracts";
import { describe, expect, it } from "vite-plus/test";
import { deriveProviderInstanceEntries } from "../../providerInstances";
import { hasDismissedResumeCompaction } from "@t3tools/client-runtime/state/context-window";
import {
  hasAvailableCompactionProvider,
  manualCompactionUnavailableReason,
} from "./compaction.logic";

function claudeProvider(input: {
  instanceId: string;
  continuationGroupKey: string;
  enabled?: boolean;
}): ServerProvider {
  return {
    instanceId: ProviderInstanceId.make(input.instanceId),
    driver: ProviderDriverKind.make("claudeAgent"),
    continuation: { groupKey: input.continuationGroupKey },
    enabled: input.enabled ?? true,
    installed: true,
    version: null,
    status: "ready",
    auth: { status: "authenticated" },
    checkedAt: "2026-08-24T12:00:00.000Z",
    models: [],
    slashCommands: [{ name: "compact", description: "" }],
    skills: [],
  };
}

describe("hasAvailableCompactionProvider", () => {
  const originalInstanceId = ProviderInstanceId.make("claude_original");

  it("rejects a fallback in a different locked continuation group", () => {
    const providers = deriveProviderInstanceEntries([
      claudeProvider({
        instanceId: originalInstanceId,
        continuationGroupKey: "claude:home:/original",
        enabled: false,
      }),
      claudeProvider({
        instanceId: "claude_other",
        continuationGroupKey: "claude:home:/other",
      }),
    ]);

    expect(
      hasAvailableCompactionProvider({
        providers,
        driverKind: ProviderDriverKind.make("claudeAgent"),
        instanceId: originalInstanceId,
        lockedInstanceId: originalInstanceId,
      }),
    ).toBe(false);
  });

  it("accepts an enabled fallback in the locked continuation group", () => {
    const providers = deriveProviderInstanceEntries([
      claudeProvider({
        instanceId: originalInstanceId,
        continuationGroupKey: "claude:home:/original",
        enabled: false,
      }),
      claudeProvider({
        instanceId: "claude_fallback",
        continuationGroupKey: "claude:home:/original",
      }),
    ]);

    expect(
      hasAvailableCompactionProvider({
        providers,
        driverKind: ProviderDriverKind.make("claudeAgent"),
        instanceId: originalInstanceId,
        lockedInstanceId: originalInstanceId,
      }),
    ).toBe(true);
  });
});

describe("hasDismissedResumeCompaction", () => {
  it("recognizes the native resume dialog's permanent dismissal", () => {
    expect(
      hasDismissedResumeCompaction([
        {
          kind: "user-input.resolved",
          payload: {
            answers: {
              "This session is 2h 0m old and uses 250,000 tokens. Compact it before continuing?":
                "Don't ask again",
            },
          },
        },
      ]),
    ).toBe(true);
  });

  it("ignores unrelated questions that end with Claude's compaction prompt", () => {
    expect(
      hasDismissedResumeCompaction([
        {
          kind: "user-input.resolved",
          payload: {
            answers: {
              "The build cache is large. Compact it before continuing?": "Don't ask again",
            },
          },
        },
      ]),
    ).toBe(false);
  });
});

describe("manualCompactionUnavailableReason", () => {
  const available = {
    canOperateThread: true,
    hasThread: true,
    hasCompactableConversation: true,
    hasProject: true,
    isServerThread: true,
    providerAvailable: true,
    isWorking: false,
    isRevertingCheckpoint: false,
    threadDetailLoading: false,
    isPreparingWorktree: false,
    environmentUnavailable: false,
    pendingApprovals: 0,
    pendingUserInputs: 0,
  } as const;

  it("returns null when compaction can run now", () => {
    expect(manualCompactionUnavailableReason(available)).toBeNull();
  });

  it("explains an unsupported provider instead of doing nothing", () => {
    expect(
      manualCompactionUnavailableReason({
        ...available,
        providerAvailable: false,
      }),
    ).toBe("This provider does not support compaction.");
  });

  it("asks the reader to wait while the turn or a request is active", () => {
    expect(manualCompactionUnavailableReason({ ...available, isWorking: true })).toBe(
      "Wait for the current turn to finish before compacting.",
    );
    expect(manualCompactionUnavailableReason({ ...available, pendingApprovals: 1 })).toBe(
      "Answer the pending request before compacting.",
    );
    expect(manualCompactionUnavailableReason({ ...available, pendingUserInputs: 1 })).toBe(
      "Answer the pending request before compacting.",
    );
  });

  it("explains when there is nothing to compact yet", () => {
    expect(
      manualCompactionUnavailableReason({
        ...available,
        hasCompactableConversation: false,
      }),
    ).toBe("This thread has no earlier conversation to compact yet.");
  });

  it("keeps drafts and threads without a project out of the command", () => {
    expect(manualCompactionUnavailableReason({ ...available, hasThread: false })).toBe(
      "Start a conversation before compacting.",
    );
    expect(manualCompactionUnavailableReason({ ...available, hasProject: false })).toBe(
      "Start a conversation before compacting.",
    );
  });
});
