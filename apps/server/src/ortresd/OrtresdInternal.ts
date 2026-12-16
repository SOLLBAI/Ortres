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
import { VcsBranchStatus, VcsStatusInput, VcsStatusLocalResult } from "@ortres/contracts";

/** `GitRemoteStatusDetails` (apps/server/src/vcs/GitVcsDriver.ts), in its key order. */
const GitRemoteStatusDetails = Schema.Struct({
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

/**
 * Methods ortresd (rust/crates/ortresd/src/internal.rs) serves to this server
 * alone. They are not part of the client contract in `@ortres/contracts`.
 */
export class OrtresdInternalRpcs extends RpcGroup.make(
  Rpc.make("internal.ping", { success: Schema.Literal("pong") }),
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
