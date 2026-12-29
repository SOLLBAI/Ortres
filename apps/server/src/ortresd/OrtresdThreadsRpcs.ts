import {
  NonNegativeInt,
  OrchestrationV2CommandOutputError,
  OrchestrationV2CommandOutputFrame,
  OrchestrationV2PromptSuggestion,
  ProviderInstanceId,
  ProviderInteractionMode,
  RuntimeMode,
  ThreadId,
  TurnItemId,
  WorktreeSetupStreamEvent,
} from "@ortres/contracts";
import * as Schema from "effect/Schema";
import { Rpc, RpcGroup } from "effect/rpc";

import { OrtresdMcpSessionsRpcs } from "./OrtresdMcpSessionsRpcs.ts";
import { OrtresdWorkflowsRpcs } from "./OrtresdWorkflowsRpcs.ts";

/** What ortresd must know of this server to run ACP agents. */
export const AcpAgentsHost = {
  paths: Schema.Struct({
    cwd: Schema.String,
    baseDir: Schema.String,
    stateDir: Schema.String,
    providerStatusCacheDir: Schema.String,
    attachmentsDir: Schema.String,
  }),
  selfInvocation: Schema.Struct({
    command: Schema.String,
    entrypoint: Schema.optionalKey(Schema.String),
  }),
  legacySubagentThreadIds: Schema.Array(Schema.String),
  nativeEvents: Schema.Boolean,
};

/** The threads ortresd runs, once it took them over: see OrtresdThreads.ts. */
export class OrtresdThreadsRpcs extends RpcGroup.make(
  // Confirms the answer above: only then does ortresd write.
  Rpc.make("internal.orchestration.begin", {
    payload: {
      agents: Schema.Struct(AcpAgentsHost),
      worktreesDir: Schema.String,
      homeDirectory: Schema.String,
    },
    success: Schema.Null,
  }),
  // Leaves each run its continuation and ends every agent.
  Rpc.make("internal.orchestration.stop", { success: Schema.Null }),
  // What this server asks of the threads ortresd runs. OrtresdThreads.ts knows each method's types.
  Rpc.make("internal.orchestration.call", {
    payload: {
      method: Schema.String,
      input: Schema.Unknown,
      // The caller's DispatchModeLimit (node_limit.rs).
      limit: Schema.optionalKey(
        Schema.Struct({ runtimeMode: RuntimeMode, interactionMode: ProviderInteractionMode }),
      ),
    },
    success: Schema.Unknown,
    error: Schema.Json,
  }),
  // The last committed sequence, then again after each commit.
  Rpc.make("internal.orchestration.committed", { success: NonNegativeInt, stream: true }),
  Rpc.make("internal.orchestration.commandOutput", {
    payload: { threadId: ThreadId, itemId: TurnItemId },
    success: OrchestrationV2CommandOutputFrame,
    error: OrchestrationV2CommandOutputError,
    stream: true,
  }),
  Rpc.make("internal.orchestration.promptSuggestion", {
    payload: { threadId: ThreadId },
    success: OrchestrationV2PromptSuggestion,
    stream: true,
  }),
  // The setup card of a thread's worktree, then each change of it.
  Rpc.make("internal.orchestration.worktreeSetup", {
    payload: { threadId: ThreadId },
    success: WorktreeSetupStreamEvent,
    stream: true,
  }),
  Rpc.make("internal.orchestration.acceptUrlAuthentication", {
    payload: { instanceId: ProviderInstanceId, elicitationId: Schema.String },
    success: Schema.Boolean,
  }),
  // Before `begin` and after each change (node_instances.rs).
  Rpc.make("internal.orchestration.instances", {
    payload: {
      revision: Schema.Int,
      instances: Schema.Array(Schema.Unknown),
      providers: Schema.Array(Schema.Unknown),
    },
    success: Schema.Null,
  }),
  // A change of a feed that ortresd follows (OrtresdHostFeeds.ts), or its end.
  Rpc.make("internal.orchestration.hostEvent", {
    payload: { id: Schema.String, value: Schema.Unknown, ended: Schema.Boolean },
    // Whether ortresd follows the feed.
    success: Schema.Boolean,
  }),
).merge(OrtresdMcpSessionsRpcs, OrtresdWorkflowsRpcs) {}
