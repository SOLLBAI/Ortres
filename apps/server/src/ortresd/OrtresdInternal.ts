import * as NodeSocket from "@effect/platform-node/NodeSocket";
import * as Cause from "effect/Cause";
import * as Config from "effect/Config";
import * as Context from "effect/Context";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Predicate from "effect/Predicate";
import * as Redacted from "effect/Redacted";
import * as Schema from "effect/Schema";
import { Rpc, RpcClient, RpcGroup, RpcSerialization } from "effect/rpc";
import {
  ServerLifecycleLegacyThreadMigrationPayload,
  ServerLifecycleReadyPayload,
  ServerLifecycleWelcomePayload,
  ProjectId,
  OrchestrationV2DomainEventJson,
  OrchestrationV2StoredEvent,
  ThreadId,
  TaskAssignmentInput,
  TaskClaimInput,
  TaskConfirmInput,
  TaskCreateInput,
  TaskDeleteInput,
  TaskDeleteResult,
  TaskError,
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
  VcsBranchStatus,
  VcsRefreshStatusResult,
  VcsStatusInput,
  VcsStatusLocalResult,
  VcsStatusRemoteResult,
  VcsStatusResult,
  VcsStatusStreamEvent,
  VcsStatusSubscriptionInput,
} from "@ortres/contracts";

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
const ThreadCreatePlanInput = Schema.Struct({
  command: Schema.Unknown,
  occurredAt: Schema.String,
  eventId: Schema.String,
});

/**
 * Methods ortresd (rust/crates/ortresd/src/internal.rs) serves to this server
 * alone. They are not part of the client contract in `@ortres/contracts`.
 */
export class OrtresdInternalRpcs extends RpcGroup.make(
  Rpc.make("internal.ping", { success: Schema.Literal("pong") }),
  Rpc.make("internal.orchestration.planThreadCreate", {
    payload: ThreadCreatePlanInput,
    success: OrchestrationV2DomainEventJson,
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

/** One socket for the whole process; it reconnects by itself if ortresd drops it. */
export const layer = (options: {
  readonly url: string;
  readonly secret: Redacted.Redacted<string>;
}) =>
  Layer.effect(
    OrtresdInternal,
    Effect.gen(function* () {
      const client = yield* makeClient;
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
        RpcSerialization.layerJson,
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
