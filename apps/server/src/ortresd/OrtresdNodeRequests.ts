import * as Cause from "effect/Cause";
import * as Clock from "effect/Clock";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";
import { VcsStatusRemoteResult } from "@ortres/contracts";

import { GitManager } from "../git/GitManager.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";

/** What this server runs when ortresd asks, by request tag. On a failure ortresd hands the work back. */
export type NodeRequestHandlers = Readonly<
  Record<string, (payload: unknown) => Effect.Effect<unknown>>
>;

const CONCURRENCY = 8;
/** Past ortresd's own 35 s wait, so a stuck request cannot hold a slot for good. */
const HANDLER_TIMEOUT = Duration.seconds(40);
const RETRY_BASE = Duration.seconds(1);
const RETRY_MAX = Duration.seconds(30);
/** A subscription that lasted this long was healthy, so the next retry starts over. */
const HEALTHY_AFTER = Duration.seconds(10);

const retryDelay = (failures: number) =>
  Duration.min(
    Duration.millis(Duration.toMillis(RETRY_BASE) * 2 ** Math.max(0, failures - 1)),
    RETRY_MAX,
  );

const answerOf = (exit: Exit.Exit<unknown>): OrtresdInternal.NodeAnswerExit =>
  Exit.isSuccess(exit)
    ? { _tag: "Success", value: exit.value }
    : { _tag: "Failure", cause: [{ _tag: "Die", defect: Cause.pretty(exit.cause) }] };

/**
 * Answers ortresd's requests for as long as the scope lives. ortresd sends them
 * on a stream this server subscribes to; the subscription is renewed whenever
 * it ends, as when ortresd restarts the socket or another subscriber replaces it.
 */
export const serve = Effect.fn("OrtresdNodeRequests.serve")(function* (
  handlers: NodeRequestHandlers,
) {
  const ortresd = yield* OrtresdInternal.OrtresdInternal;
  const handle = (request: OrtresdInternal.NodeRequest) => {
    const handler = Object.hasOwn(handlers, request.tag) ? handlers[request.tag] : undefined;
    const run =
      handler === undefined
        ? Effect.die(`Unknown request from ortresd: ${request.tag}`)
        : Effect.suspend(() => handler(request.payload)).pipe(
            Effect.timeoutOrElse({
              duration: HANDLER_TIMEOUT,
              orElse: () => Effect.die(`${request.tag} did not finish in time`),
            }),
          );
    return Effect.exit(run).pipe(
      Effect.flatMap((exit) =>
        ortresd["internal.vcs.answer"]({ id: request.id, exit: answerOf(exit) }),
      ),
      Effect.catchCause((cause) =>
        Effect.logDebug("Could not answer ortresd", { tag: request.tag, cause }),
      ),
    );
  };
  const subscription = ortresd["internal.vcs.nodeRequests"]().pipe(
    Stream.mapEffect(handle, { concurrency: CONCURRENCY, unordered: true }),
    Stream.runDrain,
  );
  let failures = 0;
  while (true) {
    const started = yield* Clock.currentTimeMillis;
    const exit = yield* Effect.exit(subscription);
    const lasted = (yield* Clock.currentTimeMillis) - started;
    failures = lasted >= Duration.toMillis(HEALTHY_AFTER) ? 1 : failures + 1;
    if (Exit.isFailure(exit)) {
      yield* Effect.logDebug("ortresd's request stream failed", { cause: exit.cause });
    }
    yield* Effect.sleep(retryDelay(failures));
  }
});

const PullRequestStatusInput = Schema.Struct({
  cwd: Schema.String,
  details: OrtresdInternal.GitRemoteStatusDetails,
});
const decodePullRequestStatus = Schema.decodeUnknownEffect(PullRequestStatusInput);
const encodeRemoteStatus = Schema.encodeEffect(Schema.NullOr(VcsStatusRemoteResult));

/**
 * `pullRequestStatus`: ortresd read the remote details; this adds the pull
 * request and the merged-PR adjustment the way `GitManager.remoteStatus` does,
 * with the same lookup cache and backoff this server's own reads use.
 */
export const makeHandlers = Effect.gen(function* () {
  const git = yield* GitManager;
  return {
    pullRequestStatus: (payload) =>
      decodePullRequestStatus(payload).pipe(
        Effect.flatMap(({ cwd, details }) =>
          git.remoteStatus({ cwd }, { refreshUpstream: false, statusDetails: details }),
        ),
        Effect.flatMap(encodeRemoteStatus),
        Effect.orDie,
      ),
  } satisfies NodeRequestHandlers;
});

export const layer = Layer.effectDiscard(
  Effect.flatMap(makeHandlers, (handlers) => Effect.forkScoped(serve(handlers))),
);

/** `layer` when ortresd started this server; nothing otherwise. */
export const layerFromEnvironment = Layer.unwrap(
  Effect.map(
    OrtresdInternal.OrtresdInternalConfig,
    Option.match({
      onNone: () => Layer.empty,
      onSome: () => layer.pipe(Layer.provide(OrtresdInternal.layerFromConfig)),
    }),
  ),
);
