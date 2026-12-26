import {
  ClaudeSettings,
  CodexSettings,
  ProviderInstanceId,
  type TerminalAttachInput,
  type TerminalAttachStreamEvent,
  type TerminalClearInput,
  type TerminalCloseInput,
  type TerminalCwdNotFoundError,
  type TerminalError,
  type TerminalEvent,
  type TerminalMetadataStreamEvent,
  type TerminalObserveInput,
  type TerminalOpenInput,
  TerminalProviderEnvironmentError,
  TerminalProviderInstanceNotFoundError,
  type TerminalResizeInput,
  type TerminalSessionSnapshot,
  type TerminalWriteInput,
} from "@ortres/contracts";
import { mergeProviderInstanceEnvironment } from "@ortres/provider-core/server/instanceEnvironment";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Schema from "effect/Schema";
import type * as Stream from "effect/Stream";

import { makeClaudeEnvironment } from "../provider/Drivers/ClaudeHome.ts";
import { resolveCodexHomeLayout } from "../provider/Drivers/CodexHomeLayout.ts";
import type { deriveProviderInstanceConfigMap } from "../provider/ProviderInstanceRegistryHydration.ts";
import type * as ServerSettings from "../serverSettings.ts";

const decodeClaudeSettings = Schema.decodeUnknownOption(ClaudeSettings);
const decodeCodexSettings = Schema.decodeUnknownOption(CodexSettings);

/** The recovery of a launch whose folder nobody can restore. */
export const noCwdRecovery = (error: TerminalCwdNotFoundError) => Effect.fail(error);

export class TerminalCwdRecovery extends Context.Reference<
  (error: TerminalCwdNotFoundError) => Effect.Effect<void, TerminalCwdNotFoundError>
>("t3/terminal/TerminalCwdRecovery", { defaultValue: () => noCwdRecovery }) {}

/** ortresd owns the shells; see OrtresdTerminals.ts. */
export class TerminalManager extends Context.Service<
  TerminalManager,
  {
    readonly open: (
      input: TerminalOpenInput,
    ) => Effect.Effect<TerminalSessionSnapshot, TerminalError>;

    readonly getShell: (input: TerminalObserveInput) => Effect.Effect<string, TerminalError>;

    /**
     * The `terminal.attach` RPC stream. Overflow recovery swaps the inner subscription, so
     * `viewerId` and the size it reported stay attached until the whole stream ends.
     */
    readonly attachOutputStream: (
      input: TerminalAttachInput,
      viewerId: string,
    ) => Stream.Stream<TerminalAttachStreamEvent, TerminalError>;

    /** The `terminal.observe` RPC stream. */
    readonly observeOutputStream: (
      input: TerminalObserveInput,
    ) => Stream.Stream<TerminalAttachStreamEvent, TerminalError>;

    /**
     * Attached viewers share one reply owner per PTY until it detaches. Marked replies
     * from other or detached viewer IDs are dropped; identity-free writes do not claim ownership.
     */
    readonly write: (
      input: TerminalWriteInput,
      viewerId?: string,
    ) => Effect.Effect<void, TerminalError>;

    readonly resize: (
      input: TerminalResizeInput,
      viewerId?: string,
    ) => Effect.Effect<void, TerminalError>;

    readonly clear: (input: TerminalClearInput) => Effect.Effect<void, TerminalError>;

    /** Omit terminalId to close all sessions for the thread. */
    readonly close: (input: TerminalCloseInput) => Effect.Effect<void, TerminalError>;

    readonly closeOnSettle: (input: { readonly threadId: string }) => Effect.Effect<void>;

    readonly closeIdle: (input: {
      readonly threadId: string;
      readonly terminalId?: string;
    }) => Effect.Effect<void>;

    readonly hasActiveSubprocess: (input: { readonly threadId: string }) => Effect.Effect<boolean>;

    /** Events of other terminals than `only` may still come: it saves sending those of a remote one. */
    readonly subscribe: (
      listener: (event: TerminalEvent) => Effect.Effect<void>,
      registerCleanup?: (stop: () => void) => void,
      only?: { readonly threadId: string; readonly terminalId: string },
    ) => Effect.Effect<() => void>;

    readonly subscribeMetadata: (
      listener: (event: TerminalMetadataStreamEvent) => Effect.Effect<void>,
    ) => Effect.Effect<() => void>;
  }
>()("ortres/terminal/Manager/TerminalManager") {}

export const resolveProviderInstanceTerminalEnvironment = Effect.fn(
  "terminal.resolveProviderInstanceTerminalEnvironment",
)(function* (input: {
  readonly deriveProviderInstanceConfigMap: typeof deriveProviderInstanceConfigMap;
  readonly serverSettings: ServerSettings.ServerSettingsService["Service"];
  readonly path: Path.Path;
  readonly rawProviderInstanceId: string;
  readonly env: Record<string, string> | undefined;
}) {
  const providerInstanceId = ProviderInstanceId.make(input.rawProviderInstanceId);
  const settings = yield* input.serverSettings.getSettings.pipe(
    Effect.mapError((cause) => new TerminalProviderEnvironmentError({ providerInstanceId, cause })),
  );
  const instance = input.deriveProviderInstanceConfigMap(settings)[providerInstanceId];
  if (instance === undefined) {
    return yield* new TerminalProviderInstanceNotFoundError({ providerInstanceId });
  }

  let resolved = yield* mergeProviderInstanceEnvironment(instance.environment, input.env ?? {});
  if (instance.driver === "codex") {
    const config = decodeCodexSettings(instance.config ?? {});
    if (Option.isSome(config)) {
      const layout = yield* resolveCodexHomeLayout(config.value).pipe(
        Effect.provideService(Path.Path, input.path),
      );
      if (layout.effectiveHomePath)
        resolved = { ...resolved, CODEX_HOME: layout.effectiveHomePath };
    }
  } else if (instance.driver === "claudeAgent") {
    const config = decodeClaudeSettings(instance.config ?? {});
    if (Option.isSome(config)) {
      resolved = yield* makeClaudeEnvironment(config.value, resolved).pipe(
        Effect.provideService(Path.Path, input.path),
      );
    }
  }

  return Object.fromEntries(
    Object.entries(resolved).filter((entry): entry is [string, string] => entry[1] !== undefined),
  );
});
