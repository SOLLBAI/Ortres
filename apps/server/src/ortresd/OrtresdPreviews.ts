import {
  BrowserProfileId,
  type PreviewAutomationError,
  PreviewClearProfileError,
  type PreviewEvent,
  type PreviewReportProfilesInput,
  PreviewSessionSnapshot,
} from "@ortres/contracts";
import * as Cause from "effect/Cause";
import * as Context from "effect/Context";
import * as Deferred from "effect/Deferred";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as PubSub from "effect/PubSub";
import * as Schema from "effect/Schema";
import type * as Scope from "effect/Scope";
import * as Semaphore from "effect/Semaphore";
import * as Stream from "effect/Stream";
import type * as RpcClientError from "effect/rpc/RpcClientError";

import * as PreviewAutomationBroker from "../mcp/PreviewAutomationBroker.ts";
import * as PreviewManager from "../preview/Manager.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import type { BrowserProfileCatalog } from "./OrtresdPreviewsRpcs.ts";
import { wireInput } from "./OrtresdTables.ts";

/**
 * ortresd holds the preview sessions, the reported profiles and the broker of the agents' requests
 * when it started this server. The browser still runs here (ServerBrowser.ts): it follows ortresd's
 * events, reports its pages there, carries out the requests, unloads a page before its session goes,
 * and deletes a cleared profile's data.
 */

type BeforeClose = (snapshots: ReadonlyArray<PreviewSessionSnapshot>) => Effect.Effect<void>;
type ClearProfile = (profileId: string) => Effect.Effect<void, PreviewClearProfileError>;

/**
 * The preview manager is built above `layerVcs`, where ortresd's requests are served. `layerVcs`
 * provides this service empty and `layerManagerProxy` fills it.
 */
export class OrtresdPreviews extends Context.Service<
  OrtresdPreviews,
  {
    readonly register: (beforeClose: BeforeClose) => Effect.Effect<void>;
    readonly beforeClose: BeforeClose;
    readonly registerClearProfile: (clearProfile: ClearProfile) => Effect.Effect<void>;
    readonly clearProfile: ClearProfile;
  }
>()("ortres/ortresd/OrtresdPreviews") {}

export const layer = Layer.sync(OrtresdPreviews, () => {
  // Without a manager there is no page to unload.
  let registered: BeforeClose = () => Effect.void;
  // Until the browser is built ortresd's request fails, and ortresd forwards the client's.
  let registeredClear: ClearProfile = () => Effect.die(new Error("No server browser yet."));
  return {
    register: Effect.fn("OrtresdPreviews.register")(function* (beforeClose: BeforeClose) {
      yield* Effect.sync(() => {
        registered = beforeClose;
      });
    }),
    beforeClose: Effect.fn("OrtresdPreviews.beforeClose")(function* (snapshots) {
      yield* registered(snapshots);
    }),
    registerClearProfile: Effect.fn("OrtresdPreviews.registerClearProfile")(function* (
      clearProfile: ClearProfile,
    ) {
      yield* Effect.sync(() => {
        registeredClear = clearProfile;
      });
    }),
    clearProfile: Effect.fn("OrtresdPreviews.clearProfile")(function* (profileId) {
      yield* registeredClear(profileId);
    }),
  };
});

const decodeBeforeClose = Schema.decodeUnknownEffect(
  Schema.Struct({ snapshots: Schema.Array(PreviewSessionSnapshot) }),
);

const decodeClearProfile = Schema.decodeUnknownEffect(
  Schema.Struct({ profileId: BrowserProfileId }),
);
const encodeClearError = Schema.encodeEffect(Schema.toCodecJson(PreviewClearProfileError));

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
    previewClearProfile: Effect.fn("OrtresdPreviews.previewClearProfile")(function* (
      payload: unknown,
    ) {
      const { profileId } = yield* decodeClearProfile(payload).pipe(Effect.orDie);
      return yield* previews.clearProfile(profileId).pipe(
        Effect.as({}),
        Effect.catch((error) =>
          encodeClearError(error).pipe(
            Effect.orDie,
            Effect.map((encoded) => ({ error: encoded })),
          ),
        ),
      );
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

/** `PreviewAutomationBroker` over the one in ortresd, which the tools that run there use too. */
export const layerAutomationProxy = Layer.effect(
  PreviewAutomationBroker.PreviewAutomationBroker,
  Effect.gen(function* () {
    const ortresd = yield* OrtresdInternal.OrtresdInternal;
    // A later report of the live tabs must not pass an earlier one.
    const inOrder = yield* Semaphore.make(1);
    const invoke = Effect.fn("OrtresdPreviews.invoke")(function* <A = unknown>(
      request: PreviewAutomationBroker.PreviewAutomationInvokeInput,
    ): Effect.fn.Return<A, PreviewAutomationError> {
      const { scope, operation, input, tabId, timeoutMs, updateCurrentTab } = request;
      const { result, targetTabId } = yield* orDie(
        ortresd["internal.previewAutomation.invoke"](
          wireInput({
            environmentId: scope.environmentId,
            threadId: scope.thread.threadId,
            providerSessionId: scope.thread.providerSessionId,
            providerInstanceId: scope.thread.providerInstanceId,
            operation,
            input: input ?? null,
            ...(tabId === undefined ? {} : { tabId }),
            ...(timeoutMs === undefined ? {} : { timeoutMs }),
            ...(updateCurrentTab === undefined ? {} : { updateCurrentTab }),
          }),
        ),
      );
      request.onTargetTab?.(targetTabId);
      return result as A;
    });
    return PreviewAutomationBroker.PreviewAutomationBroker.of({
      connect: Effect.fn("OrtresdPreviews.connect")((host, options) =>
        Effect.succeed(
          ortresd["internal.previewAutomation.connect"]({
            ...wireInput(host),
            preferred: options?.preferred ?? false,
          }).pipe(Stream.orDie),
        ),
      ),
      focusHost: Effect.fn("OrtresdPreviews.focusHost")(function* (host) {
        yield* inOrder
          .withPermits(1)(ortresd["internal.previewAutomation.focusHost"](wireInput(host)))
          .pipe(Effect.ignore({ log: "Warn" }));
      }),
      respond: Effect.fn("OrtresdPreviews.respond")(function* (response) {
        yield* ortresd["internal.previewAutomation.respond"](wireInput(response)).pipe(
          Effect.ignore({ log: "Warn" }),
        );
      }),
      invoke,
    });
  }),
);

/** The broker in ortresd when it started this server, and in this server when it runs alone. */
export const layerAutomationBroker = Layer.unwrap(
  Effect.map(
    OrtresdInternal.OrtresdInternalConfig,
    Option.match({
      onNone: () => PreviewAutomationBroker.layer,
      onSome: () => layerAutomationProxy.pipe(Layer.provide(OrtresdInternal.layerFromConfig)),
    }),
  ),
);

/** The server browser's link to ortresd, when ortresd started this server. */
export class OrtresdBrowser extends Context.Service<
  OrtresdBrowser,
  {
    /** One client's reports, which end with its scope. */
    readonly profileReporter: Effect.Effect<
      (input: PreviewReportProfilesInput) => Effect.Effect<void>,
      never,
      Scope.Scope
    >;
    readonly profiles: Effect.Effect<BrowserProfileCatalog>;
    readonly registerClearProfile: (clearProfile: ClearProfile) => Effect.Effect<void>;
  }
>()("ortres/ortresd/OrtresdPreviews/OrtresdBrowser") {}

export const layerBrowserProxy = Layer.effect(
  OrtresdBrowser,
  Effect.gen(function* () {
    const ortresd = yield* OrtresdInternal.OrtresdInternal;
    const previews = yield* OrtresdPreviews;
    // A withdrawal must not pass the report before it.
    const inOrder = yield* Semaphore.make(1);
    let nextClient = 0;
    return OrtresdBrowser.of({
      profileReporter: Effect.acquireRelease(
        Effect.sync(() => ({ id: nextClient++, reported: false })),
        (client) =>
          client.reported
            ? inOrder
                .withPermits(1)(ortresd["internal.preview.withdrawProfiles"]({ client: client.id }))
                .pipe(Effect.ignore({ log: "Warn" }))
            : Effect.void,
      ).pipe(
        Effect.map((client) =>
          Effect.fn("OrtresdBrowser.reportProfiles")(function* (input) {
            client.reported = true;
            yield* inOrder
              .withPermits(1)(
                orDie(
                  ortresd["internal.preview.reportProfiles"]({
                    client: client.id,
                    ...wireInput(input),
                  }),
                ),
              )
              .pipe(Effect.uninterruptible);
          }),
        ),
      ),
      profiles: Effect.suspend(() => orDie(ortresd["internal.preview.profiles"]())),
      registerClearProfile: previews.registerClearProfile,
    });
  }),
);

/** `OrtresdBrowser` when ortresd started this server; nothing otherwise. */
export const layerBrowser = Layer.unwrap(
  Effect.map(
    OrtresdInternal.OrtresdInternalConfig,
    Option.match({
      onNone: () => Layer.empty,
      onSome: () =>
        layerBrowserProxy.pipe(
          Layer.provide(layer),
          Layer.provide(OrtresdInternal.layerFromConfig),
        ),
    }),
  ),
);
