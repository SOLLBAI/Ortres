import { assert, it } from "@effect/vitest";
import {
  type PreviewEvent,
  PreviewSessionLookupError,
  type PreviewSessionSnapshot,
  ThreadId,
} from "@ortres/contracts";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as PubSub from "effect/PubSub";
import * as Queue from "effect/Queue";
import * as Scope from "effect/Scope";
import * as Stream from "effect/Stream";
import { TestClock } from "effect/testing";
import { type Rpc, type RpcGroup, RpcTest } from "effect/rpc";

import * as PreviewManager from "../preview/Manager.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import * as OrtresdInternalTestkit from "./OrtresdInternalTestkit.ts";
import * as OrtresdPreviews from "./OrtresdPreviews.ts";

const threadId = ThreadId.make("thread");
const snapshot: PreviewSessionSnapshot = {
  threadId,
  tabId: "tab_1",
  navStatus: { _tag: "Idle" },
  canGoBack: false,
  canGoForward: false,
  updatedAt: "2026-01-01T00:00:00.000Z",
};
const opened: PreviewEvent = {
  type: "opened",
  threadId,
  tabId: "tab_1",
  createdAt: snapshot.updatedAt,
  serverEpoch: "epoch",
  revision: 1,
  snapshot,
};
const status = (canGoBack: boolean) => ({
  threadId,
  tabId: "tab_1",
  navStatus: { _tag: "Idle" as const },
  canGoBack,
  canGoForward: false,
});

const deferrals = {
  ...OrtresdInternalTestkit.tableDeferrals,
  ...OrtresdInternalTestkit.vcsDeferrals,
  "internal.preview.events": () => Stream.concat(Stream.succeed(null), Stream.never),
};
const ortresdWith = OrtresdInternal.OrtresdInternalRpcs.toLayer.bind(
  OrtresdInternal.OrtresdInternalRpcs,
);
type Ortresd = Layer.Layer<
  Rpc.ToHandler<RpcGroup.Rpcs<typeof OrtresdInternal.OrtresdInternalRpcs>>
>;

/** The proxy and the handlers, over a made-up ortresd. */
const make = Effect.fn("test.make")(function* (ortresd: Ortresd) {
  const client = yield* RpcTest.makeClient(OrtresdInternal.OrtresdInternalRpcs, {
    disableFatalDefects: true,
  }).pipe(Effect.provide(ortresd));
  const context = yield* Layer.build(
    OrtresdPreviews.layerManagerProxy.pipe(
      Layer.provideMerge(OrtresdPreviews.layer),
      Layer.provide(Layer.succeed(OrtresdInternal.OrtresdInternal, client)),
    ),
  );
  return yield* Effect.all({
    manager: PreviewManager.PreviewManager,
    handlers: OrtresdPreviews.makeHandlers,
  }).pipe(Effect.provide(context));
});

it.effect("lets the browser reserve a tab before ortresd publishes it", () =>
  Effect.gen(function* () {
    const steps: Array<unknown> = [];
    const published = yield* Queue.unbounded<PreviewEvent>();
    const { manager } = yield* make(
      ortresdWith({
        ...deferrals,
        "internal.preview.prepareOpen": (input) =>
          Effect.sync(() => {
            steps.push(input);
            return snapshot;
          }),
        "internal.preview.publishOpen": (input) =>
          Effect.sync(() => steps.push(input)).pipe(
            Effect.andThen(Queue.offer(published, opened)),
            Effect.as(null),
          ),
        "internal.preview.events": () =>
          Stream.concat(Stream.succeed(null), Stream.fromQueue(published)),
      }),
    );
    const events = yield* manager.subscribeEvents;
    const answer = yield* manager.open({
      threadId,
      runtime: "server",
      url: undefined,
      automationOwner: "agent",
      beforePublish: (reserved) => steps.push(`reserve ${reserved.tabId}`),
    });
    assert.deepStrictEqual(answer, snapshot);
    assert.deepStrictEqual(steps, [
      { threadId, runtime: "server", automationOwner: "agent" },
      "reserve tab_1",
      { snapshot },
    ]);
    assert.deepStrictEqual(yield* PubSub.take(events), opened);
  }).pipe(Effect.scoped),
);

it.effect("sends one change at a time, in the order they were made", () =>
  Effect.gen(function* () {
    const received = yield* Queue.unbounded<boolean>();
    const answer = yield* Deferred.make<void>();
    const { manager } = yield* make(
      ortresdWith({
        ...deferrals,
        "internal.preview.reportStatus": ({ canGoBack }) =>
          Queue.offer(received, canGoBack).pipe(
            Effect.andThen(canGoBack ? Deferred.await(answer) : Effect.void),
            Effect.as(null),
          ),
        "internal.preview.announce": ({ tabId }) =>
          Effect.fail(new PreviewSessionLookupError({ threadId, tabId })),
      }),
    );
    const first = yield* Effect.forkChild(manager.reportStatus(status(true)));
    assert.isTrue(yield* Queue.take(received));
    const second = yield* Effect.forkChild(manager.reportStatus(status(false)));
    yield* TestClock.adjust("1 second");
    assert.strictEqual(yield* Queue.size(received), 0);
    yield* Deferred.succeed(answer, undefined);
    yield* Fiber.join(first);
    yield* Fiber.join(second);
    assert.isFalse(yield* Queue.take(received));

    // A refusal reaches the caller and does not hold up what comes next.
    const refused = yield* Effect.flip(manager.announce({ threadId, tabId: "gone" }));
    assert.deepStrictEqual(refused, new PreviewSessionLookupError({ threadId, tabId: "gone" }));
    yield* manager.reportStatus(status(false));
  }).pipe(Effect.scoped),
);

it.effect("dies when ortresd does not answer, so no session is kept here", () =>
  Effect.gen(function* () {
    const { manager } = yield* make(ortresdWith(deferrals));
    assert.isTrue(Exit.hasDies(yield* Effect.exit(manager.open({ threadId }))));
    assert.isTrue(Exit.hasDies(yield* Effect.exit(manager.list({ threadId }))));
  }).pipe(Effect.scoped),
);

it.effect("unloads the browser's pages when ortresd is about to close their tabs", () =>
  Effect.gen(function* () {
    const { manager, handlers } = yield* make(ortresdWith(deferrals));
    const unloaded: Array<string> = [];
    const browser = yield* Scope.make();
    yield* manager
      .registerBeforeClose((snapshots) =>
        Effect.sync(() => {
          unloaded.push(...snapshots.map(({ tabId }) => tabId));
        }),
      )
      .pipe(Scope.provide(browser));
    assert.isNull(yield* handlers.previewBeforeClose({ snapshots: [snapshot] }));
    assert.deepStrictEqual(unloaded, ["tab_1"]);
    yield* Scope.close(browser, Exit.void);
    yield* handlers.previewBeforeClose({ snapshots: [snapshot] });
    assert.deepStrictEqual(unloaded, ["tab_1"]);
  }).pipe(Effect.scoped),
);

it.effect("follows the events again after the subscription ends", () =>
  Effect.gen(function* () {
    let subscriptions = 0;
    const { manager } = yield* make(
      ortresdWith({
        ...deferrals,
        "internal.preview.events": () => {
          subscriptions += 1;
          return subscriptions === 1
            ? Stream.succeed(null)
            : Stream.concat(Stream.make(null, opened), Stream.never);
        },
      }),
    );
    const events = yield* manager.subscribeEvents;
    yield* TestClock.adjust("1 second");
    assert.deepStrictEqual(yield* PubSub.take(events), opened);
  }).pipe(Effect.scoped),
);
