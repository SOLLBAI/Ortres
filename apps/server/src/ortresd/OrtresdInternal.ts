import * as NodeTls from "node:tls";

import * as NodeSocket from "@effect/platform-node/NodeSocket";
import * as HostProcess from "@ortres/shared/HostProcess";
import * as Cause from "effect/Cause";
import * as Config from "effect/Config";
import * as Context from "effect/Context";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as PubSub from "effect/PubSub";
import * as Predicate from "effect/Predicate";
import * as Redacted from "effect/Redacted";
import * as Schema from "effect/Schema";
import { Rpc, RpcClient, RpcGroup, RpcSerialization } from "effect/rpc";
import { AcpRegistrySettings } from "@ortres/provider-acp-registry/settings";
import {
  ProviderAdapterV2Error,
  ProviderAdapterV2Event,
} from "@ortres/provider-core/server/ProviderAdapter";
import {
  AcpRegistryAcceptUrlAuthInput,
  AcpRegistryProbeModel,
  AcpRegistryUrlAuthAction,
  AuthSessionId,
  BackgroundActivityProfile,
  BackgroundPolicySnapshot,
  BackgroundScope,
  ClientActivityReportInput,
  DiscoveredLocalServer,
  HostPowerSnapshot,
  LocalEngineControlInput,
  LocalEngineControlResult,
  LocalEngineError,
  LocalEngineGetLogsInput,
  LocalEngineGetLogsResult,
  LocalEngineManageModelInput,
  LocalEngineManageModelResult,
  LocalEngineSaveConfigInput,
  LocalEngineSaveConfigResult,
  LocalEnginesListInput,
  LocalEnginesListResult,
  LocalEngineUpdateInput,
  LocalEngineUpdateResult,
  MessageId,
  OrchestrationV2CommandOutputError,
  OrchestrationV2CommandOutputFrame,
  OrchestrationV2ConversationMessage,
  OrchestrationV2DomainEventJson,
  OrchestrationV2Notification,
  OrchestrationV2PromptSuggestion,
  OrchestrationV2ProviderSession,
  OrchestrationV2ProviderThread,
  OrchestrationV2RuntimeRequest,
  OrchestrationV2StoredEvent,
  PreviewStopLocalServerError,
  PreviewStopLocalServerInput,
  ProjectId,
  ProviderAuthInteraction,
  ProviderAuthResponse,
  ProviderDriverKind,
  ProviderInstanceId,
  ProviderOptionDescriptor,
  ProviderSessionId,
  ProviderSetupError,
  ProviderThreadId,
  RpcClientId,
  StorageCleanupReport,
  RunId,
  ServerLifecycleLegacyThreadMigrationPayload,
  ServerLifecycleReadyPayload,
  ServerLifecycleWelcomePayload,
  ServerProviderSkill,
  ServerProviderSlashCommand,
  TaskAssignmentInput,
  TaskClaimInput,
  TaskConfirmInput,
  TaskCreateInput,
  TaskDeleteInput,
  TaskDeleteResult,
  TaskError,
  TaskFolder,
  TaskFolderError,
  TaskMutationResult,
  TaskStatusInput,
  TaskUpdateActionInput,
  TaskUpdateInput,
  TeamWorkspaceClaimRequestInput,
  TeamWorkspaceClaimRequestResult,
  TeamWorkspaceError,
  TeamWorkspaceMoveTeamInput,
  TeamWorkspaceMoveTeamResult,
  TeamWorkspaceReleaseRequestInput,
  TeamWorkspaceReleaseRequestResult,
  TeamWorkspaceSaveInput,
  TeamWorkspaceSaveResult,
  TerminalAttachInput,
  TerminalAttachStreamEvent,
  TerminalClearInput,
  TerminalCloseInput,
  TerminalError,
  TerminalEvent,
  TerminalMetadataStreamEvent,
  TerminalObserveInput,
  TerminalOpenInput,
  TerminalResizeInput,
  TerminalSessionSnapshot,
  TerminalWriteInput,
  ThreadId,
  VcsBranchStatus,
  VcsRefreshStatusResult,
  VcsStatusInput,
  VcsStatusLocalResult,
  VcsStatusRemoteResult,
  VcsStatusResult,
  VcsStatusStreamEvent,
  VcsStatusSubscriptionInput,
  NonNegativeInt,
  TurnItemId,
} from "@ortres/contracts";

import { environmentRefreshes, readRepairedEnvironment } from "../os-jank.ts";
import { OrtresdResourceRpcs } from "./OrtresdResourceRpcs.ts";
import { OrtresdDatabaseStorageRpcs } from "./OrtresdDatabaseStorageRpcs.ts";
import { OrtresdDevicesRpcs } from "./OrtresdDevicesRpcs.ts";
import { OrtresdInferenceRpcs } from "./OrtresdInferenceRpcs.ts";
import { OrtresdPeerLinksRpcs } from "./OrtresdPeerLinksRpcs.ts";
import { OrtresdSecretsRpcs } from "./OrtresdSecretsRpcs.ts";
import { OrtresdUsageLimitsRpcs } from "./OrtresdUsageLimitsRpcs.ts";
import { OrtresdPreviewsRpcs } from "./OrtresdPreviewsRpcs.ts";
import { OrtresdProjectClonesRpcs } from "./OrtresdProjectClonesRpcs.ts";
import { OrtresdProviderAuthRpcs } from "./OrtresdProviderAuthRpcs.ts";
import { OrtresdProviderInstallRpcs } from "./OrtresdProviderInstallRpcs.ts";
import { OrtresdReviewGuidesRpcs } from "./OrtresdReviewGuidesRpcs.ts";
import { OrtresdScheduledTasksRpcs } from "./OrtresdScheduledTasksRpcs.ts";

/** `GitRemoteStatusDetails` (apps/server/src/vcs/GitVcsDriver.ts), in its key order. */
export const GitRemoteStatusDetails = Schema.Struct({
  isRepo: Schema.Boolean,
  hasPrimaryRemote: Schema.Boolean,
  defaultBranch: Schema.NullOr(Schema.String),
  isDefaultBranch: Schema.Boolean,
  branch: Schema.NullOr(Schema.String),
  upstreamRef: Schema.NullOr(Schema.String),
  hasUpstream: Schema.Boolean,
  aheadCount: Schema.Number,
  behindCount: Schema.Number,
  aheadOfDefaultCount: Schema.Number,
});

/** A call ortresd makes into this server (rust/crates/ortresd/src/node_calls.rs). */
export const NodeRequest = Schema.Struct({
  id: Schema.Number,
  tag: Schema.String,
  payload: Schema.Unknown,
});
export type NodeRequest = typeof NodeRequest.Type;

/** How a `NodeRequest` ended, encoded as ortresd reads an RPC `Exit`. */
export const NodeAnswerExit = Schema.Union([
  Schema.TaggedStruct("Success", { value: Schema.Unknown }),
  Schema.TaggedStruct("Failure", {
    cause: Schema.Array(Schema.TaggedStruct("Die", { defect: Schema.String })),
  }),
]);
export type NodeAnswerExit = typeof NodeAnswerExit.Type;

/** A lifecycle event before ortresd assigns its sequence. */
export const ServerLifecycleEventInput = Schema.Union([
  Schema.Struct({
    version: Schema.Literal(1),
    type: Schema.Literal("welcome"),
    payload: ServerLifecycleWelcomePayload,
  }),
  Schema.Struct({
    version: Schema.Literal(1),
    type: Schema.Literal("ready"),
    payload: ServerLifecycleReadyPayload,
  }),
  Schema.Struct({
    version: Schema.Literal(1),
    type: Schema.Literal("legacyThreadMigration"),
    payload: ServerLifecycleLegacyThreadMigrationPayload,
  }),
]);
export type ServerLifecycleEventInput = typeof ServerLifecycleEventInput.Type;

const taskWrite = { success: TaskMutationResult, error: TaskError } as const;
const terminalChange = { success: Schema.Null, error: TerminalError } as const;
const TerminalViewer = { viewerId: Schema.optionalKey(Schema.String) };
const ThreadCreatePlanInput = Schema.Struct({
  command: Schema.Unknown,
  occurredAt: Schema.String,
  eventId: Schema.String,
});

const SessionId = Schema.Struct({ providerSessionId: ProviderSessionId });
/** An input as its JSON text reads: see `wireJson` in OrtresdAcpSessions.ts. */
const SessionInput = Schema.Struct({ ...SessionId.fields, input: Schema.Unknown });
const ContinuationId = Schema.Struct({ id: Schema.Int });
const HtmlReference = Schema.Struct({
  attachmentId: Schema.String,
  title: Schema.String,
  height: Schema.Number,
  heights: Schema.optionalKey(Schema.Array(Schema.Tuple([Schema.Number, Schema.Number]))),
});
const AcpSession = Schema.Struct({
  providerSession: OrchestrationV2ProviderSession,
  canResumeAfterRestart: Schema.NullOr(Schema.Boolean),
  sharedProcessKey: Schema.NullOr(Schema.String),
  backgroundTasksEndWithProcess: Schema.NullOr(Schema.Boolean),
  /** Whether the session has these optional methods. */
  hasPendingBackgroundWork: Schema.Boolean,
  awaitsBackgroundTasks: Schema.Boolean,
});
const AcpThreadSnapshot = Schema.Struct({
  providerThread: OrchestrationV2ProviderThread,
  messages: Schema.Array(OrchestrationV2ConversationMessage),
  reasoningMessageIds: Schema.optionalKey(Schema.Array(MessageId)),
  runtimeRequests: Schema.Array(OrchestrationV2RuntimeRequest),
  providerPayload: Schema.optionalKey(Schema.Unknown),
});

/** What an ACP agent in ortresd tells this server. */
export const OrchestrationAgentEvent = Schema.Union([
  Schema.TaggedStruct("NativeEvent", {
    event: Schema.Unknown,
    threadId: Schema.NullOr(ThreadId),
  }),
  Schema.TaggedStruct("AvailableCommands", {
    instanceId: ProviderInstanceId,
    commands: Schema.Struct({
      slashCommands: Schema.Array(ServerProviderSlashCommand),
      skills: Schema.Array(ServerProviderSkill),
    }),
  }),
  Schema.TaggedStruct("LiveConfiguration", {
    instanceId: ProviderInstanceId,
    configuration: Schema.Struct({
      models: Schema.Array(AcpRegistryProbeModel),
      currentModelId: Schema.NullOr(Schema.String),
      configOptions: Schema.Array(ProviderOptionDescriptor),
      modelOptionIds: Schema.optionalKey(Schema.Array(Schema.String)),
      modelsFromModelSelect: Schema.optionalKey(Schema.Boolean),
    }),
  }),
  Schema.TaggedStruct("UrlAuthAction", {
    instanceId: ProviderInstanceId,
    action: Schema.NullOr(AcpRegistryUrlAuthAction),
  }),
]);
export type OrchestrationAgentEvent = typeof OrchestrationAgentEvent.Type;

/** How to start an ACP agent, which this server's catalog knows. */
export const OrchestrationAgentResolve = Schema.Struct({
  settings: AcpRegistrySettings,
  cwd: Schema.String,
  environment: Schema.Record(Schema.String, Schema.String),
});

/** What ortresd needs of this server while it runs ACP agents. */
export const AcpRegistryMessage = Schema.Union([
  Schema.TaggedStruct("Connected", {}),
  Schema.TaggedStruct("Resolve", {
    id: Schema.Int,
    settings: AcpRegistrySettings,
    cwd: Schema.String,
    environment: Schema.Record(Schema.String, Schema.String),
    /** The sign-in whose agent this is, and nothing for the agent of a session. */
    signInId: Schema.optionalKey(Schema.String),
  }),
  Schema.TaggedStruct("ContinuationRequest", {
    id: Schema.Int,
    threadId: ThreadId,
    providerThreadId: ProviderThreadId,
    driver: ProviderDriverKind,
    detail: Schema.NullOr(Schema.String),
    /** Which callbacks the request has. */
    dispatchIfCurrent: Schema.Boolean,
    clearIfCurrent: Schema.Boolean,
    onRunEndedWithoutStarting: Schema.Boolean,
    notification: Schema.optionalKey(OrchestrationV2Notification),
    delegatedCompletion: Schema.optionalKey(
      Schema.Struct({ parentRunId: RunId, generation: Schema.Number, messageId: MessageId }),
    ),
    delivery: Schema.optionalKey(Schema.Literals(["adapter_buffered", "message_text"])),
    messageId: Schema.optionalKey(MessageId),
  }),
  ...OrchestrationAgentEvent.members,
]);
export type AcpRegistryMessage = typeof AcpRegistryMessage.Type;

/** What ortresd must know of this server to run ACP agents. */
const AcpAgentsHost = {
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

const sessionCall = <const Name extends string, Success extends Schema.Top>(
  name: Name,
  success: Success,
) =>
  Rpc.make(`internal.acpRegistry.${name}`, {
    payload: SessionInput,
    success,
    error: ProviderAdapterV2Error,
  });

/**
 * The ACP Registry adapters in ortresd (rust/crates/ortresd/src/acp_registry_routes.rs). `connect`
 * comes first; the end of its stream stops every session.
 */
class OrtresdAcpRegistryRpcs extends RpcGroup.make(
  Rpc.make("internal.acpRegistry.connect", {
    payload: AcpAgentsHost,
    success: AcpRegistryMessage,
    stream: true,
  }),
  Rpc.make("internal.acpRegistry.resolved", {
    payload: {
      id: Schema.Int,
      agent: Schema.optionalKey(Schema.Unknown),
      error: Schema.optionalKey(Schema.Struct({ reason: Schema.String, detail: Schema.String })),
    },
    success: Schema.Null,
  }),
  Rpc.make("internal.acpRegistry.dispatchContinuation", {
    payload: ContinuationId,
    success: Schema.TaggedStruct("Current", {}),
    stream: true,
  }),
  Rpc.make("internal.acpRegistry.continuationDispatched", {
    payload: { id: Schema.Int, error: Schema.optionalKey(Schema.String) },
    success: Schema.Null,
  }),
  Rpc.make("internal.acpRegistry.clearContinuation", {
    payload: ContinuationId,
    success: Schema.Null,
  }),
  Rpc.make("internal.acpRegistry.continuationRunEndedWithoutStarting", {
    payload: ContinuationId,
    success: Schema.Null,
  }),
  Rpc.make("internal.acpRegistry.releaseContinuation", {
    payload: ContinuationId,
    success: Schema.Null,
  }),
  // `McpProviderSessionConfig` and tool contents: never log these payloads.
  Rpc.make("internal.acpRegistry.setMcpSession", {
    payload: Schema.Record(Schema.String, Schema.Unknown),
    success: Schema.Null,
  }),
  Rpc.make("internal.acpRegistry.clearMcpSession", {
    payload: { threadId: ThreadId },
    success: Schema.Null,
  }),
  Rpc.make("internal.acpRegistry.recordHtmlRender", {
    payload: {
      threadId: ThreadId,
      html: Schema.String,
      path: Schema.optionalKey(Schema.String),
      title: Schema.String,
      height: Schema.Number,
      reference: HtmlReference,
    },
    success: Schema.Null,
  }),
  Rpc.make("internal.acpRegistry.takeHtmlRender", {
    payload: { threadId: ThreadId, reference: HtmlReference },
    success: Schema.Null,
  }),
  Rpc.make("internal.acpRegistry.toolResultEpoch", {
    payload: { threadId: ThreadId },
    success: Schema.Int,
  }),
  Rpc.make("internal.acpRegistry.recordToolResult", {
    payload: {
      threadId: ThreadId,
      toolName: Schema.String,
      input: Schema.Unknown,
      output: Schema.Unknown,
      providerSessionId: Schema.optionalKey(Schema.String),
      epoch: Schema.optionalKey(Schema.Int),
    },
    success: Schema.Null,
  }),
  Rpc.make("internal.acpRegistry.acceptUrlAuthentication", {
    payload: AcpRegistryAcceptUrlAuthInput,
    success: Schema.Boolean,
  }),
  // Terminal input, codes and sign-in addresses pass through these: never log a payload or a step.
  Rpc.make("internal.acpRegistry.signIn", {
    payload: {
      signInId: Schema.String,
      instanceId: ProviderInstanceId,
      settings: AcpRegistrySettings,
      cwd: Schema.String,
      environment: Schema.Record(Schema.String, Schema.String),
      methodId: Schema.String,
    },
    success: Schema.Union([
      Schema.TaggedStruct("Interaction", { interaction: ProviderAuthInteraction }),
      Schema.TaggedStruct("Verifying", {}),
    ]),
    error: ProviderSetupError,
    stream: true,
  }),
  Rpc.make("internal.acpRegistry.signInRespond", {
    payload: {
      signInId: Schema.String,
      interactionId: Schema.String,
      response: ProviderAuthResponse,
    },
    success: Schema.Null,
    error: ProviderSetupError,
  }),
  /** Answers once the agent of the sign-in is gone. */
  Rpc.make("internal.acpRegistry.signInStop", {
    payload: { signInId: Schema.String },
    success: Schema.Null,
  }),
  Rpc.make("internal.acpRegistry.openSession", {
    payload: { instance: Schema.Unknown, input: Schema.Unknown },
    success: AcpSession,
    error: ProviderAdapterV2Error,
  }),
  Rpc.make("internal.acpRegistry.closeSession", { payload: SessionId, success: Schema.Boolean }),
  Rpc.make("internal.acpRegistry.events", {
    payload: SessionId,
    success: ProviderAdapterV2Event,
    error: ProviderAdapterV2Error,
    stream: true,
  }),
  Rpc.make("internal.acpRegistry.readSession", {
    payload: SessionId,
    success: AcpSession,
    error: ProviderAdapterV2Error,
  }),
  Rpc.make("internal.acpRegistry.hasPendingBackgroundWork", {
    payload: SessionId,
    success: Schema.NullOr(Schema.Boolean),
    error: ProviderAdapterV2Error,
  }),
  sessionCall("ensureThread", OrchestrationV2ProviderThread),
  sessionCall("resumeThread", OrchestrationV2ProviderThread),
  sessionCall("startTurn", Schema.Null),
  sessionCall("compactThread", Schema.Null),
  sessionCall("steerTurn", Schema.Null),
  sessionCall(
    "awaitBackgroundTasks",
    Schema.NullOr(Schema.Struct({ matched: Schema.Array(Schema.String) })),
  ),
  sessionCall("interruptTurn", Schema.Null),
  sessionCall("respondToRuntimeRequest", Schema.Null),
  sessionCall("readThreadSnapshot", AcpThreadSnapshot),
  sessionCall("rollbackThread", AcpThreadSnapshot),
  sessionCall("forkThread", OrchestrationV2ProviderThread),
) {}

/**
 * Methods ortresd (rust/crates/ortresd/src/internal.rs) serves to this server
 * alone. They are not part of the client contract in `@ortres/contracts`.
 */
export class OrtresdInternalRpcs extends RpcGroup.make(
  Rpc.make("internal.ping", { success: Schema.Literal("pong") }),
  // ortresd cannot repair its own PATH: see `fixPath` in os-jank.ts.
  Rpc.make("internal.host.environment", {
    payload: {
      variables: Schema.Record(Schema.String, Schema.String),
      /** PEM: what this process trusts beside the certificate authorities it ships. */
      certificates: Schema.String,
    },
    success: Schema.Null,
  }),
  Rpc.make("internal.orchestration.planThreadCreate", {
    payload: ThreadCreatePlanInput,
    success: OrchestrationV2DomainEventJson,
  }),
  // Answered before this server builds an orchestrator (OrtresdOrchestration.ts).
  Rpc.make("internal.orchestration.takeOver", {
    payload: { databasePath: Schema.String, migrationHead: Schema.Int },
    success: Schema.Union([
      Schema.Struct({ owner: Schema.Literal("node"), reason: Schema.String }),
      Schema.Struct({ owner: Schema.Literal("ortresd"), backup: Schema.String }),
    ]),
  }),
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
    payload: { method: Schema.String, input: Schema.Unknown },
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
  Rpc.make("internal.orchestration.acceptUrlAuthentication", {
    payload: { instanceId: ProviderInstanceId, elicitationId: Schema.String },
    success: Schema.Boolean,
  }),
  // Before `begin` and after each change (node_instances.rs).
  Rpc.make("internal.orchestration.instances", {
    payload: {
      revision: Schema.Int,
      instances: Schema.Array(Schema.Unknown),
      unavailable: Schema.Array(Schema.Unknown),
    },
    success: Schema.Null,
  }),
  // A change of a feed that ortresd follows (OrtresdHostFeeds.ts), or its end.
  Rpc.make("internal.orchestration.hostEvent", {
    payload: { id: Schema.String, value: Schema.Unknown, ended: Schema.Boolean },
    // Whether ortresd follows the feed.
    success: Schema.Boolean,
  }),
  Rpc.make("internal.orchestration.scheduleEffectWork", {
    success: Schema.Struct({ id: Schema.Int }),
    stream: true,
  }),
  Rpc.make("internal.orchestration.finishEffectAttempt", {
    payload: {
      id: Schema.Int,
      outcome: Schema.Literals(["worked", "idle", "failed"]),
      nextClaimableAt: Schema.NullOr(Schema.Int),
    },
    success: Schema.Null,
  }),
  Rpc.make("internal.orchestration.wakeEffectWork", { success: Schema.Null }),
  // No timeout: a sweep can take many minutes. See OrtresdStorageCleanup.ts.
  Rpc.make("internal.storageCleanup.sweep", {
    payload: { trigger: Schema.Literals(["automatic", "manual"]) },
    success: Schema.Struct({
      report: StorageCleanupReport,
      waiting: Schema.Boolean,
      kept: Schema.Array(Schema.String),
    }),
  }),
  Rpc.make("internal.orchestration.cleanupAttachments", {
    payload: { attachmentIds: Schema.Array(Schema.String) },
    success: Schema.Null,
    error: Schema.Struct({ attachmentId: Schema.String, message: Schema.String }),
  }),
  Rpc.make("internal.orchestration.replayThread", {
    payload: { threadId: ThreadId, afterSequence: Schema.Int, throughSequence: Schema.Int },
    success: Schema.NullOr(Schema.Array(OrchestrationV2StoredEvent)),
  }),
  Rpc.make("internal.orchestration.streamThread", {
    payload: { threadId: ThreadId, afterSequence: Schema.Int },
    success: OrchestrationV2StoredEvent,
    stream: true,
  }),
  Rpc.make("internal.orchestration.threadCommits", {
    payload: { threadIds: Schema.Array(ThreadId) },
    success: Schema.Null,
  }),
  Rpc.make("internal.ticks", {
    payload: { count: Schema.Int },
    success: Schema.Int,
    stream: true,
  }),
  Rpc.make("internal.vcs.streamBranchStatus", {
    payload: VcsStatusInput,
    success: VcsBranchStatus,
    stream: true,
  }),
  Rpc.make("internal.vcs.refreshBranchStatus", {
    payload: VcsStatusInput,
    success: VcsBranchStatus,
  }),
  Rpc.make("internal.vcs.streamBranchChanges", {
    success: Schema.Struct({ cwd: Schema.String, refName: Schema.NullOr(Schema.String) }),
    stream: true,
  }),
  Rpc.make("internal.vcs.readLocalStatus", {
    payload: { cwd: Schema.String, includeBranchChanges: Schema.Boolean },
    success: VcsStatusLocalResult,
  }),
  Rpc.make("internal.vcs.readRemoteDetails", {
    // What the branch lookup and fetch Node ran first read, so ortresd need not repeat them.
    payload: {
      cwd: Schema.String,
      includeAheadOfDefault: Schema.Boolean,
      branchRef: Schema.optionalKey(Schema.String),
      upstreamRemoteName: Schema.optionalKey(Schema.String),
    },
    success: GitRemoteStatusDetails,
  }),
  Rpc.make("internal.vcs.readRemoteStatus", {
    // Remote details read by ortresd, completed by this server's `pullRequestStatus`.
    payload: { cwd: Schema.String },
    success: Schema.NullOr(VcsStatusRemoteResult),
  }),
  // Detailed status, which ortresd owns: VcsStatusBroadcaster's methods.
  Rpc.make("internal.vcs.streamStatus", {
    payload: VcsStatusSubscriptionInput,
    success: VcsStatusStreamEvent,
    stream: true,
  }),
  Rpc.make("internal.vcs.getStatus", { payload: VcsStatusInput, success: VcsStatusResult }),
  Rpc.make("internal.vcs.refreshStatus", {
    payload: { ...VcsStatusInput.fields, localOnly: Schema.optionalKey(Schema.Boolean) },
    success: VcsRefreshStatusResult,
  }),
  Rpc.make("internal.vcs.refreshLocalStatus", {
    payload: VcsStatusInput,
    success: VcsStatusLocalResult,
  }),
  Rpc.make("internal.vcs.refreshPullRequestStatus", {
    payload: VcsStatusInput,
    success: Schema.NullOr(VcsStatusRemoteResult),
  }),
  Rpc.make("internal.vcs.refreshAfterCheckout", { payload: VcsStatusInput, success: Schema.Null }),
  /** ortresd resolves repository identities itself; it cannot see when Node finds one outdated. */
  Rpc.make("internal.projects.forgetRepositoryIdentities", {
    payload: { workspaceRoots: Schema.Array(Schema.String) },
    success: Schema.Null,
  }),
  /** Each revision of the pull request readers here, which clients follow in ortresd. */
  Rpc.make("internal.pullRequests.refreshed", {
    payload: {
      readers: Schema.Literals(["pullRequests", "linkedThreads"]),
      revision: Schema.Int,
    },
    success: Schema.Null,
  }),
  Rpc.make("internal.lifecycle.publish", {
    payload: ServerLifecycleEventInput,
    success: Schema.Null,
  }),
  Rpc.make("internal.vcs.nodeRequests", { success: NodeRequest, stream: true }),
  Rpc.make("internal.vcs.answer", {
    payload: { id: Schema.Number, exit: NodeAnswerExit },
    success: Schema.Null,
  }),
  // The task and team tables, which ortresd writes: see OrtresdTables.ts.
  Rpc.make("internal.tasks.streamChanges", {
    // One value once subscribed, then one after each write to the project's tasks.
    payload: { projectId: ProjectId },
    success: Schema.Null,
    stream: true,
  }),
  Rpc.make("internal.tasks.create", { payload: TaskCreateInput, ...taskWrite }),
  Rpc.make("internal.tasks.update", { payload: TaskUpdateInput, ...taskWrite }),
  Rpc.make("internal.tasks.setStatus", { payload: TaskStatusInput, ...taskWrite }),
  Rpc.make("internal.tasks.claim", { payload: TaskClaimInput, ...taskWrite }),
  Rpc.make("internal.tasks.confirm", { payload: TaskConfirmInput, ...taskWrite }),
  Rpc.make("internal.tasks.assign", { payload: TaskAssignmentInput, ...taskWrite }),
  Rpc.make("internal.tasks.addUpdate", { payload: TaskUpdateActionInput, ...taskWrite }),
  Rpc.make("internal.tasks.delete", {
    payload: TaskDeleteInput,
    success: TaskDeleteResult,
    error: TaskError,
  }),
  // The one background policy, which ortresd holds: see OrtresdBackgroundPolicy.ts.
  Rpc.make("internal.background.configure", {
    payload: {
      hostPower: HostPowerSnapshot,
      settings: Schema.Struct({
        profile: BackgroundActivityProfile,
        pauseWhenHostLocked: Schema.Boolean,
        pauseWhenHostLowPower: Schema.Boolean,
        pauseWhenClientLowPower: Schema.Boolean,
        pauseWhenOnBattery: Schema.Boolean,
      }),
    },
    success: Schema.Null,
  }),
  Rpc.make("internal.background.report", {
    payload: {
      sessionId: AuthSessionId,
      rpcClientId: RpcClientId,
      input: ClientActivityReportInput,
    },
    success: Schema.Null,
  }),
  Rpc.make("internal.background.removeClient", {
    payload: { sessionId: AuthSessionId, rpcClientId: RpcClientId },
    success: Schema.Null,
  }),
  Rpc.make("internal.background.snapshot", {
    payload: {},
    success: BackgroundPolicySnapshot,
  }),
  // Whether scope work may run, or opportunistic work without a scope.
  Rpc.make("internal.background.shouldRun", {
    payload: { scope: Schema.optionalKey(BackgroundScope) },
    success: Schema.Boolean,
  }),
  // The local engines, which run under ortresd: see OrtresdLocalEngines.ts.
  Rpc.make("internal.localEngines.list", {
    payload: LocalEnginesListInput,
    success: LocalEnginesListResult,
    error: LocalEngineError,
  }),
  Rpc.make("internal.localEngines.control", {
    payload: LocalEngineControlInput,
    success: LocalEngineControlResult,
    error: LocalEngineError,
  }),
  Rpc.make("internal.localEngines.update", {
    payload: LocalEngineUpdateInput,
    success: LocalEngineUpdateResult,
    error: LocalEngineError,
  }),
  Rpc.make("internal.localEngines.manageModel", {
    payload: LocalEngineManageModelInput,
    success: LocalEngineManageModelResult,
    error: LocalEngineError,
  }),
  Rpc.make("internal.localEngines.saveConfig", {
    payload: LocalEngineSaveConfigInput,
    success: LocalEngineSaveConfigResult,
    error: LocalEngineError,
  }),
  Rpc.make("internal.localEngines.getLogs", {
    payload: LocalEngineGetLogsInput,
    success: LocalEngineGetLogsResult,
    error: LocalEngineError,
  }),
  // The scanner of local servers, which runs in ortresd: see OrtresdPortDiscovery.ts.
  Rpc.make("internal.previewPorts.register", {
    payload: {
      terminals: Schema.Array(
        Schema.Struct({
          threadId: Schema.String,
          terminalId: Schema.String,
          processIds: Schema.Array(Schema.Int),
        }),
      ),
      runningAgents: Schema.Int,
      endedAgents: Schema.Int,
    },
    success: Schema.Null,
  }),
  Rpc.make("internal.previewPorts.scan", {
    payload: { configuredUrls: Schema.Array(Schema.String) },
    success: Schema.Array(DiscoveredLocalServer),
  }),
  Rpc.make("internal.previewPorts.retain", { success: Schema.Null, stream: true }),
  Rpc.make("internal.previewPorts.subscribe", {
    payload: {
      configuredUrls: Schema.Array(Schema.String),
      initialSnapshot: Schema.Array(DiscoveredLocalServer),
    },
    success: Schema.Array(DiscoveredLocalServer),
    stream: true,
  }),
  Rpc.make("internal.previewPorts.stop", {
    payload: PreviewStopLocalServerInput,
    success: Schema.Null,
    error: PreviewStopLocalServerError,
  }),
  // The terminals, which run under ortresd: see OrtresdTerminals.ts. `start` comes first.
  Rpc.make("internal.terminal.start", {
    payload: {
      logsDir: Schema.String,
      managedBinaryCacheDir: Schema.String,
      managedBinaryToolsDir: Schema.String,
    },
    // `false` when ortresd has no pseudo terminals: the terminals are this server's then.
    success: Schema.Boolean,
  }),
  // `restores`: ortresd may ask for the thread's missing worktree and open again.
  Rpc.make("internal.terminal.open", {
    payload: { input: TerminalOpenInput, restores: Schema.Boolean },
    success: TerminalSessionSnapshot,
    error: TerminalError,
  }),
  Rpc.make("internal.terminal.getShell", {
    payload: TerminalObserveInput,
    success: Schema.String,
    error: TerminalError,
  }),
  Rpc.make("internal.terminal.attach", {
    payload: { input: TerminalAttachInput, viewerId: Schema.String, restores: Schema.Boolean },
    success: TerminalAttachStreamEvent,
    error: TerminalError,
    stream: true,
  }),
  Rpc.make("internal.terminal.observe", {
    payload: TerminalObserveInput,
    success: TerminalAttachStreamEvent,
    error: TerminalError,
    stream: true,
  }),
  Rpc.make("internal.terminal.write", {
    payload: { input: TerminalWriteInput, ...TerminalViewer },
    ...terminalChange,
  }),
  Rpc.make("internal.terminal.resize", {
    payload: { input: TerminalResizeInput, ...TerminalViewer },
    ...terminalChange,
  }),
  Rpc.make("internal.terminal.clear", { payload: TerminalClearInput, ...terminalChange }),
  Rpc.make("internal.terminal.close", { payload: TerminalCloseInput, ...terminalChange }),
  Rpc.make("internal.terminal.closeOnSettle", {
    payload: { threadId: Schema.String },
    success: Schema.Null,
  }),
  Rpc.make("internal.terminal.closeIdle", {
    payload: { threadId: Schema.String, terminalId: Schema.optionalKey(Schema.String) },
    success: Schema.Null,
  }),
  Rpc.make("internal.terminal.hasActiveSubprocess", {
    payload: { threadId: Schema.String },
    success: Schema.Boolean,
  }),
  Rpc.make("internal.terminal.events", {
    // `null` once subscribed, then the events of every terminal, or of the one named.
    payload: {
      threadId: Schema.optionalKey(Schema.String),
      terminalId: Schema.optionalKey(Schema.String),
    },
    success: Schema.NullOr(TerminalEvent),
    stream: true,
  }),
  Rpc.make("internal.terminal.metadata", {
    success: TerminalMetadataStreamEvent,
    stream: true,
  }),
  Rpc.make("internal.teamWorkspace.save", {
    payload: { ...TeamWorkspaceSaveInput.fields, checkWorkflow: Schema.Boolean },
    success: TeamWorkspaceSaveResult,
    error: TeamWorkspaceError,
  }),
  Rpc.make("internal.teamWorkspace.claimRequest", {
    payload: TeamWorkspaceClaimRequestInput,
    success: TeamWorkspaceClaimRequestResult,
    error: TeamWorkspaceError,
  }),
  Rpc.make("internal.teamWorkspace.releaseRequest", {
    payload: TeamWorkspaceReleaseRequestInput,
    success: TeamWorkspaceReleaseRequestResult,
    error: TeamWorkspaceError,
  }),
  Rpc.make("internal.teamWorkspace.moveTeam", {
    payload: TeamWorkspaceMoveTeamInput,
    success: TeamWorkspaceMoveTeamResult,
    error: TeamWorkspaceError,
  }),
  Rpc.make("internal.taskFolders.put", {
    payload: TaskFolder,
    success: Schema.Null,
    error: TaskFolderError,
  }),
  Rpc.make("internal.taskFolders.remove", {
    payload: { root: Schema.String },
    success: Schema.Null,
    error: TaskFolderError,
  }),
).merge(
  OrtresdAcpRegistryRpcs,
  OrtresdResourceRpcs,
  OrtresdDevicesRpcs,
  OrtresdInferenceRpcs,
  OrtresdSecretsRpcs,
  OrtresdUsageLimitsRpcs,
  OrtresdPeerLinksRpcs,
  OrtresdPreviewsRpcs,
  OrtresdProjectClonesRpcs,
  OrtresdProviderAuthRpcs,
  OrtresdProviderInstallRpcs,
  OrtresdReviewGuidesRpcs,
  OrtresdScheduledTasksRpcs,
  OrtresdDatabaseStorageRpcs,
) {}

/** Node's 30 s git timeout plus a margin: ortresd answers by then or never will. */
const READ_TIMEOUT = Duration.seconds(35);

/**
 * Bounds a read through ortresd, so a stalled socket cannot hang status: `None`
 * after `READ_TIMEOUT`, for the caller to read here instead. Warns the first time.
 */
export const makeBoundedRead = Effect.sync(() => {
  let warned = false;
  return <A, E, R>(read: Effect.Effect<A, E, R>) =>
    read.pipe(
      Effect.timeoutOption(READ_TIMEOUT),
      Effect.tap((answer) => {
        if (Option.isSome(answer) || warned) return Effect.void;
        warned = true;
        return Effect.logWarning("ortresd did not answer a git status read in time", {
          timeout: Duration.format(READ_TIMEOUT),
        });
      }),
    );
});

/** The defect ortresd fails a request with when this server has to answer it. */
export const isDeferral = (cause: Cause.Cause<unknown>) =>
  cause.reasons.some(
    (reason) => Cause.isDieReason(reason) && Predicate.isTagged(reason.defect, "OrtresdDefer"),
  );

/**
 * Set by ortresd when it starts this server. Without it, as when this server
 * runs alone, everything ortresd could own stays here.
 */
export const OrtresdInternalConfig = Config.all({
  url: Config.String("ORTRES_ORTRESD_URL"),
  secret: Config.Redacted("ORTRES_SIDECAR_SECRET"),
}).pipe(Config.option);

const makeClient = RpcClient.make(OrtresdInternalRpcs);

export class OrtresdInternal extends Context.Service<
  OrtresdInternal,
  Effect.Success<typeof makeClient>
>()("ortres/ortresd/OrtresdInternal") {}

/** Same header as ortresd's forwarded requests (see `isSidecarRequest`). */
const SIDECAR_HEADER = "x-ortres-sidecar";

/**
 * A `JSON.parse` error quotes the text it failed on, which can be a secret, and every call that
 * waits on the socket fails with it.
 */
const layerSerialization = Layer.succeed(RpcSerialization.RpcSerialization, {
  ...RpcSerialization.json,
  makeUnsafe: () => {
    const parser = RpcSerialization.json.makeUnsafe();
    return {
      ...parser,
      decode: (data) => {
        try {
          return parser.decode(data);
        } catch {
          throw new Error("ortresd sent text that is not JSON");
        }
      },
    };
  },
});

/** Whether Node was told to trust certificate authorities beside the ones it ships. */
export const trustsOtherAuthorities = (env: NodeJS.ProcessEnv) =>
  Boolean(env.NODE_EXTRA_CA_CERTS) ||
  env.NODE_USE_SYSTEM_CA === "1" ||
  /--use-(system|openssl)-ca/.test(env.NODE_OPTIONS ?? "");

const otherAuthorities = (env: NodeJS.ProcessEnv) => {
  if (!trustsOtherAuthorities(env)) return "";
  // Certificates that were set at runtime come back with other line breaks.
  const withoutBreaks = (certificate: string) => certificate.replace(/\s/g, "");
  const bundled = new Set(NodeTls.getCACertificates("bundled").map(withoutBreaks));
  return NodeTls.getCACertificates("default")
    .filter((certificate) => !bundled.has(withoutBreaks(certificate)))
    .join("\n");
};

/** One socket for the whole process; it reconnects by itself if ortresd drops it. */
export const layer = (options: {
  readonly url: string;
  readonly secret: Redacted.Redacted<string>;
}) =>
  Layer.effect(
    OrtresdInternal,
    Effect.gen(function* () {
      const client = yield* makeClient;
      const env = yield* HostProcess.Environment;
      // Subscribed before the first send, so a refresh during it is not missed.
      const refreshes = yield* PubSub.subscribe(environmentRefreshes);
      yield* Effect.suspend(() =>
        client["internal.host.environment"]({
          variables: readRepairedEnvironment(env),
          certificates: otherAuthorities(env),
        }),
      ).pipe(
        Effect.timeout("10 seconds"),
        // The cause is not logged: it can hold the values.
        Effect.catchCause((cause) =>
          Cause.hasInterruptsOnly(cause)
            ? Effect.interrupt
            : Effect.logWarning("Could not send the repaired environment to ortresd"),
        ),
        Effect.andThen(PubSub.take(refreshes)),
        Effect.forever,
        Effect.forkScoped,
      );
      yield* client["internal.ping"]().pipe(
        Effect.timeout("10 seconds"),
        Effect.matchCauseEffect({
          onSuccess: () => Effect.logInfo("Connected to ortresd", { url: options.url }),
          onFailure: (cause) =>
            Effect.logWarning("Could not reach ortresd", { url: options.url, cause }),
        }),
        Effect.forkScoped,
      );
      return client;
    }),
  ).pipe(
    Layer.provide(Layer.effect(RpcClient.Protocol, RpcClient.makeProtocolSocket())),
    Layer.provide(
      Layer.mergeAll(
        NodeSocket.layerWebSocket(options.url, {
          headers: { [SIDECAR_HEADER]: Redacted.value(options.secret) },
        }),
        layerSerialization,
      ),
    ),
  );

/**
 * `layer` with `OrtresdInternalConfig`, for layers that only build behind
 * ortresd. A single value, so every user shares one socket.
 */
export const layerFromConfig = Layer.unwrap(
  Effect.map(
    OrtresdInternalConfig,
    Option.match({
      onNone: () => Layer.effect(OrtresdInternal, Effect.die("ortresd did not start this server")),
      onSome: layer,
    }),
  ),
);

/** `there` when ortresd started this server; `here` otherwise. */
export const whenOrtresd = <A, E, R, E2, R2>(
  there: Layer.Layer<A, E, R>,
  here: Layer.Layer<A, E2, R2>,
) =>
  Layer.unwrap(
    Effect.map(
      OrtresdInternalConfig,
      Option.match({
        onNone: (): Layer.Layer<A, E | E2, R | R2> => here,
        onSome: (): Layer.Layer<A, E | E2, R | R2> => there,
      }),
    ),
  );

export class OrtresdThreadCreatePlanner extends Context.Service<
  OrtresdThreadCreatePlanner,
  {
    readonly plan: (
      input: typeof ThreadCreatePlanInput.Type,
    ) => Effect.Effect<Option.Option<OrchestrationV2DomainEventJson>>;
  }
>()("ortres/ortresd/OrtresdInternal/OrtresdThreadCreatePlanner") {}

const layerThreadCreatePlanner = Layer.effect(
  OrtresdThreadCreatePlanner,
  Effect.map(OrtresdInternal, (client) => ({
    plan: (input: typeof ThreadCreatePlanInput.Type) =>
      client["internal.orchestration.planThreadCreate"](input).pipe(
        Effect.timeoutOption("500 millis"),
        Effect.catchCause((cause) =>
          Cause.hasInterruptsOnly(cause) ? Effect.interrupt : Effect.succeedNone,
        ),
      ),
  })),
).pipe(Layer.provide(layerFromConfig));

export const layerOptionalThreadCreatePlanner = Layer.unwrap(
  OrtresdInternalConfig.pipe(
    Effect.map(Option.match({ onNone: () => Layer.empty, onSome: () => layerThreadCreatePlanner })),
  ),
);

export const layerOptional = Layer.unwrap(
  OrtresdInternalConfig.pipe(
    Effect.map(Option.match({ onNone: () => Layer.empty, onSome: () => layerFromConfig })),
  ),
);
