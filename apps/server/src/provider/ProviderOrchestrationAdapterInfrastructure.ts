import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";

import * as ClaudeAdapterV2 from "../orchestration-v2/Adapters/ClaudeAdapterV2.ts";
import * as CodexAdapterV2 from "../orchestration-v2/Adapters/CodexAdapterV2.ts";
import * as ProviderProcesses from "../process/providerProcesses.ts";
import type * as CursorAgentSdk from "@ortres/provider-cursor/server/CursorAgentSdk";
import * as CursorAgentSdkProcessRunner from "@ortres/provider-cursor/server/CursorAgentSdkProcessRunner";
import * as CursorSdk from "@ortres/provider-cursor/server/CursorSdk";
import * as IdAllocator from "@ortres/provider-core/server/IdAllocator";
import * as ProviderContinuationRequests from "@ortres/provider-core/server/ProviderContinuationRequests";
import * as HostProcess from "@ortres/shared/HostProcess";
import { readLegacySubagentThreadIds } from "./legacySubagentThreadIds.ts";

export type ProviderOrchestrationAdapterInfrastructure =
  | ClaudeAdapterV2.ClaudeAgentSdkQueryRunner
  | CodexAdapterV2.CodexAppServerClientFactory
  | CursorAgentSdk.CursorAgentSdkRunner
  | CursorSdk.CursorSdk
  | IdAllocator.IdAllocatorV2;

export const layerIdAllocator = Layer.unwrap(
  Effect.map(readLegacySubagentThreadIds, (threadIds) =>
    IdAllocator.layerWithLegacySubagentThreads(new Set(threadIds)),
  ),
);

/** How this server starts itself as the worker that hosts a provider's JavaScript SDK. */
export const sdkWorkerLaunch = Effect.fn("sdkWorkerLaunch")(function* (
  argument: "__cursor-sdk-worker" | "__muse-sdk-worker",
) {
  const path = yield* Path.Path;
  const command = yield* HostProcess.ExecutablePath;
  const isExecutable = yield* HostProcess.IsExecutable;
  // In a bundle import.meta.url is bin.mjs; development and tests use this source module.
  const entry = yield* path
    .fromFileUrl(
      new URL(import.meta.url.endsWith(".ts") ? "../bin.ts" : "./bin.mjs", import.meta.url),
    )
    .pipe(Effect.orDie);
  return { command, args: [...(isExecutable ? [] : [entry]), argument] };
});

const resolveCursorWorkerLaunch = Effect.gen(function* () {
  const providerProcesses = yield* ProviderProcesses.ProviderProcesses;
  return {
    ...(yield* sdkWorkerLaunch("__cursor-sdk-worker")),
    ...(providerProcesses.register === undefined
      ? {}
      : { registerProcess: providerProcesses.register }),
  };
});

/** Reuse the continuation worker's exact layer reference so memoization shares one queue. */
export const layer = Layer.mergeAll(
  ClaudeAdapterV2.layerQueryRunner,
  CodexAdapterV2.layerAppServerClientFactory,
  Layer.unwrap(
    Effect.gen(function* () {
      const path = yield* Path.Path;
      return CursorAgentSdkProcessRunner.layer(
        resolveCursorWorkerLaunch.pipe(Effect.provideService(Path.Path, path)),
      );
    }),
  ),
  CursorSdk.layer,
  layerIdAllocator,
  ProviderContinuationRequests.layer,
);
