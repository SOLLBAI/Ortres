import { assert, it } from "@effect/vitest";
import * as NodeHttpServer from "@effect/platform-node/NodeHttpServer";
import * as Cause from "effect/Cause";
import * as Context from "effect/Context";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Redacted from "effect/Redacted";
import * as Stream from "effect/Stream";
import { HttpRouter, HttpServer, HttpServerRequest, HttpServerResponse } from "effect/http";
import { RpcSerialization, RpcServer } from "effect/rpc";

import * as OrtresdInternal from "./OrtresdInternal.ts";
import * as OrtresdInternalTestkit from "./OrtresdInternalTestkit.ts";
import * as EffectWorker from "../orchestration-v2/EffectWorker.ts";

const SECRET = "sidecar-secret";
let completedAttempt: Deferred.Deferred<number> | undefined;

const handlers = OrtresdInternal.OrtresdInternalRpcs.toLayer({
  ...OrtresdInternalTestkit.tableDeferrals,
  "internal.orchestration.scheduleEffectWork": () =>
    Stream.concat(Stream.succeed({ id: 42 }), Stream.never),
  "internal.orchestration.finishEffectAttempt": ({ id }) =>
    completedAttempt === undefined
      ? Effect.succeed(null)
      : Deferred.succeed(completedAttempt, id).pipe(Effect.as(null)),
  "internal.ping": () => Effect.succeed("pong" as const),
  "internal.ticks": ({ count }) => Stream.range(0, count - 1),
  "internal.vcs.streamBranchStatus": () => Stream.make({ refName: "main", isRepo: true }),
  "internal.vcs.refreshBranchStatus": () => Effect.die({ _tag: "OrtresdDefer" }),
  "internal.vcs.streamBranchChanges": () => Stream.make({ cwd: "/repo", refName: "main" }),
  "internal.vcs.readLocalStatus": () => Effect.die({ _tag: "OrtresdDefer" }),
  "internal.vcs.readRemoteDetails": () => Effect.die({ _tag: "OrtresdDefer" }),
  "internal.vcs.readRemoteStatus": () => Effect.die({ _tag: "OrtresdDefer" }),
  "internal.vcs.streamStatus": () => Stream.die({ _tag: "OrtresdDefer" }),
  "internal.vcs.getStatus": () => Effect.die({ _tag: "OrtresdDefer" }),
  "internal.vcs.refreshStatus": () => Effect.die({ _tag: "OrtresdDefer" }),
  "internal.vcs.refreshLocalStatus": () => Effect.die({ _tag: "OrtresdDefer" }),
  "internal.vcs.refreshPullRequestStatus": () => Effect.die({ _tag: "OrtresdDefer" }),
  "internal.vcs.refreshAfterCheckout": () => Effect.die({ _tag: "OrtresdDefer" }),
  "internal.lifecycle.publish": () => Effect.succeed(null),
  "internal.vcs.nodeRequests": () => Stream.never,
  "internal.vcs.answer": () => Effect.succeed(null),
});

/** Stands in for ortresd's internal listener, secret check included. */
const fakeOrtresd = HttpRouter.add(
  "GET",
  "/internal",
  Effect.gen(function* () {
    const request = yield* HttpServerRequest.HttpServerRequest;
    if (request.headers["x-ortres-sidecar"] !== SECRET) {
      return HttpServerResponse.empty({ status: 401 });
    }
    const upgrade = yield* RpcServer.toHttpEffectWebsocket(OrtresdInternal.OrtresdInternalRpcs);
    return yield* upgrade;
  }).pipe(Effect.provide(Layer.mergeAll(handlers, RpcSerialization.layerJson))),
);

const listen = Effect.gen(function* () {
  const services = yield* Layer.build(
    HttpRouter.serve(fakeOrtresd, { disableListenLog: true }).pipe(
      Layer.provideMerge(NodeHttpServer.layerTest),
    ),
  );
  const origin = HttpServer.formatAddress(Context.get(services, HttpServer.HttpServer).address);
  return `${origin.replace(/^http/, "ws")}/internal`;
});

const connect = (url: string, secret: string) =>
  Layer.build(OrtresdInternal.layer({ url, secret: Redacted.make(secret) })).pipe(
    Effect.map((services) => Context.get(services, OrtresdInternal.OrtresdInternal)),
  );

it.live("calls ortresd's internal methods over one socket", () =>
  Effect.gen(function* () {
    const client = yield* connect(yield* listen, SECRET);
    assert.strictEqual(yield* client["internal.ping"](), "pong");
    const ticks = yield* Stream.runCollect(client["internal.ticks"]({ count: 3 }));
    assert.deepStrictEqual(Array.from(ticks), [0, 1, 2]);
  }).pipe(Effect.scoped),
);

it.live("executes and acknowledges the worker attempts scheduled by ortresd", () =>
  Effect.gen(function* () {
    const client = yield* connect(yield* listen, SECRET);
    const completed = yield* Deferred.make<number>();
    completedAttempt = completed;
    let calls = 0;
    const worker = Layer.mock(EffectWorker.OrchestrationEffectWorkerV2, {
      awaitWork: Effect.never,
      runOnce: (limits) =>
        Effect.sync(() => {
          assert.deepEqual(limits, { maxRunningTitleGenerations: 3 });
          calls += 1;
          return true;
        }),
    });
    yield* EffectWorker.runOrtresdDaemon.pipe(
      Effect.provide(worker),
      Effect.provideService(OrtresdInternal.OrtresdInternal, client),
      Effect.forkScoped,
    );
    assert.equal(yield* Deferred.await(completed).pipe(Effect.timeout("2 seconds")), 42);
    assert.equal(calls, 1);
  }).pipe(
    Effect.scoped,
    Effect.ensuring(
      Effect.sync(() => {
        completedAttempt = undefined;
      }),
    ),
  ),
);

it.live("tells a deferral from other failures", () =>
  Effect.gen(function* () {
    const client = yield* connect(yield* listen, SECRET);
    const branches = yield* Stream.runCollect(
      client["internal.vcs.streamBranchStatus"]({ cwd: "/repo" }),
    );
    assert.deepStrictEqual(Array.from(branches), [{ refName: "main", isRepo: true }]);
    const refreshed = yield* client["internal.vcs.refreshBranchStatus"]({ cwd: "/repo" }).pipe(
      Effect.exit,
    );
    assert.isTrue(refreshed._tag === "Failure" && OrtresdInternal.isDeferral(refreshed.cause));
    assert.isFalse(OrtresdInternal.isDeferral(Cause.die("other")));
  }).pipe(Effect.scoped),
);

it.live("is refused without the sidecar secret", () =>
  Effect.gen(function* () {
    const client = yield* connect(yield* listen, "guess");
    const ping = yield* client["internal.ping"]().pipe(Effect.timeout("2 seconds"), Effect.exit);
    assert.isTrue(ping._tag === "Failure");
  }).pipe(Effect.scoped),
);
