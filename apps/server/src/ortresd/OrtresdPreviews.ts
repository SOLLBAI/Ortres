import { type PreviewEvent, PreviewSessionSnapshot } from "@ortres/contracts";
import * as Cause from "effect/Cause";
import * as Context from "effect/Context";
import * as Deferred from "effect/Deferred";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as PubSub from "effect/PubSub";
import * as Schema from "effect/Schema";
import * as Semaphore from "effect/Semaphore";
import * as Stream from "effect/Stream";
import type * as RpcClientError from "effect/rpc/RpcClientError";

import * as PreviewManager from "../preview/Manager.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import { wireInput } from "./OrtresdTables.ts";

/**
 * ortresd holds the preview sessions when it started this server. The browser that draws the
 * server's tabs still runs here (ServerBrowser.ts): it follows ortresd's events, reports its pages'
 * status there, and unloads a page before ortresd removes its session.
 */

type BeforeClose = (snapshots: ReadonlyArray<PreviewSessionSnapshot>) => Effect.Effect<void>;

/**
 * The preview manager is built above `layerVcs`, where ortresd's requests are served. `layerVcs`
 * provides this service empty and `layerManagerProxy` fills it.
 */
export class OrtresdPreviews extends Context.Service<
  OrtresdPreviews,
  {
    readonly register: (beforeClose: BeforeClose) => Effect.Effect<void>;
    readonly beforeClose: BeforeClose;
  }
>()("ortres/ortresd/OrtresdPreviews") {}

export const layer = Layer.sync(OrtresdPreviews, () => {
  // Without a manager there is no page to unload.
  let registered: BeforeClose = () => Effect.void;
  return {
    register: Effect.fn("OrtresdPreviews.register")(function* (beforeClose: BeforeClose) {
      yield* Effect.sync(() => {
        registered = beforeClose;
      });
    }),
    beforeClose: Effect.fn("OrtresdPreviews.beforeClose")(function* (snapshots) {
      yield* registered(snapshots);
    }),
  };
});

const decodeBeforeClose = Schema.decodeUnknownEffect(
  Schema.Struct({ snapshots: Schema.Array(PreviewSessionSnapshot) }),
);

export const makeHandlers = Effect.gen(function* () {
  const previews = yield* OrtresdPreviews;
  return {
    previewBeforeClose: Effect.fn("OrtresdPreviews.previewBeforeClose")(function* (
      payload: unknown,
    ) {
      const { snapshots } = yield* decodeBeforeClose(payload).pipe(Effect.orDie);
      yield* previews.beforeClose(snapshots);
      return null;
    }),
  };
});

const SUBSCRIBE_TIMEOUT = Duration.seconds(10);
const RESUBSCRIBE_AFTER = Duration.seconds(1);

/** Without an answer from ortresd it dies: a session kept here would be a second one. */
const orDie = <A, E extends { readonly _tag: string }>(
  answer: Effect.Effect<A, E | RpcClientError.RpcClientError>,
) =>
  answer.pipe(
    Effect.catchIf(
      (error): error is RpcClientError.RpcClientError => error._tag === "RpcClientError",
      (error) => Effect.die(error),
    ),
  );

/** `PreviewManager` over the sessions in ortresd. */
export const layerManagerProxy = Layer.effect(
  PreviewManager.PreviewManager,
  Effect.gen(function* () {
    const ortresd = yield* OrtresdInternal.OrtresdInternal;
    const eventsPubSub = yield* PubSub.unbounded<PreviewEvent>();
    const beforeClose = new Set<BeforeClose>();
    yield* (yield* OrtresdPreviews).register((snapshots) =>
      Effect.forEach([...beforeClose], (handler) => handler(snapshots), { discard: true }),
    );

    // ortresd runs the requests of one socket side by side, so a later status could pass an
    // earlier one. `close` waits for pages to unload and must not hold up the others.
    const inOrder = yield* Semaphore.make(1);
    const change = <A, E extends { readonly _tag: string }>(
      answer: Effect.Effect<A, E | RpcClientError.RpcClientError>,
    ) => inOrder.withPermits(1)(orDie(answer));

    const subscribed = yield* Deferred.make<void>();
    yield* ortresd["internal.preview.events"]().pipe(
      Stream.runForEach((event) =>
        event === null
          ? Deferred.succeed(subscribed, undefined)
          : PubSub.publish(eventsPubSub, event),
      ),
      Effect.catchCause((cause) =>
        Cause.hasInterruptsOnly(cause)
          ? Effect.interrupt
          : Effect.logWarning("ortresd's preview events stopped; subscribing again", { cause }),
      ),
      Effect.andThen(Effect.sleep(RESUBSCRIBE_AFTER)),
      Effect.forever,
      Effect.forkScoped,
    );
    yield* Deferred.await(subscribed).pipe(Effect.timeoutOption(SUBSCRIBE_TIMEOUT));

    return PreviewManager.PreviewManager.of({
      open: Effect.fn("OrtresdPreviews.open")(function* ({ beforePublish, ...input }) {
        const snapshot = yield* orDie(ortresd["internal.preview.prepareOpen"](wireInput(input)));
        beforePublish?.(snapshot);
        yield* change(ortresd["internal.preview.publishOpen"]({ snapshot }));
        return snapshot;
      }),
      reportStatus: Effect.fn("OrtresdPreviews.reportStatus")(function* (input) {
        yield* change(ortresd["internal.preview.reportStatus"](wireInput(input)));
      }),
      markHeadless: Effect.fn("OrtresdPreviews.markHeadless")(function* ({ threadId, tabId }) {
        yield* change(ortresd["internal.preview.markHeadless"]({ threadId, tabId }));
      }),
      announce: Effect.fn("OrtresdPreviews.announce")(function* ({ threadId, tabId }) {
        yield* change(ortresd["internal.preview.announce"]({ threadId, tabId }));
      }),
      requestReveal: Effect.fn("OrtresdPreviews.requestReveal")(function* (input) {
        const { threadId, tabId, force } = input;
        yield* change(ortresd["internal.preview.requestReveal"]({ threadId, tabId, force }));
      }),
      resize: Effect.fn("OrtresdPreviews.resize")(function* (input) {
        return yield* change(ortresd["internal.preview.resize"](wireInput(input)));
      }),
      adjust: Effect.fn("OrtresdPreviews.adjust")(function* (input) {
        return yield* change(ortresd["internal.preview.adjust"](wireInput(input)));
      }),
      close: Effect.fn("OrtresdPreviews.close")(function* (input) {
        yield* orDie(ortresd["internal.preview.close"](wireInput(input)));
      }),
      registerBeforeClose: Effect.fn("OrtresdPreviews.registerBeforeClose")(function* (handler) {
        yield* Effect.acquireRelease(
          Effect.sync(() => beforeClose.add(handler)),
          () => Effect.sync(() => beforeClose.delete(handler)),
        );
      }),
      list: Effect.fn("OrtresdPreviews.list")(function* (input) {
        return yield* orDie(ortresd["internal.preview.list"](wireInput(input)));
      }),
      events: Stream.fromPubSub(eventsPubSub),
      subscribeEvents: PubSub.subscribe(eventsPubSub),
    });
  }),
);

/** The sessions in ortresd when it started this server, and in this server when it runs alone. */
export const layerManager = Layer.unwrap(
  Effect.map(
    OrtresdInternal.OrtresdInternalConfig,
    Option.match({
      onNone: () => PreviewManager.layer,
      onSome: () =>
        layerManagerProxy.pipe(
          Layer.provide(layer),
          Layer.provide(OrtresdInternal.layerFromConfig),
        ),
    }),
  ),
);
