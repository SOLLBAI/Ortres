import { assert, it } from "@effect/vitest";
import * as NodeHttpServer from "@effect/platform-node/NodeHttpServer";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Redacted from "effect/Redacted";
import * as Stream from "effect/Stream";
import { HttpRouter, HttpServer, HttpServerRequest, HttpServerResponse } from "effect/http";
import { RpcSerialization, RpcServer } from "effect/rpc";

import * as OrtresdInternal from "./OrtresdInternal.ts";

const SECRET = "sidecar-secret";

const handlers = OrtresdInternal.OrtresdInternalRpcs.toLayer({
  "internal.ping": () => Effect.succeed("pong" as const),
  "internal.ticks": ({ count }) => Stream.range(0, count - 1),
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

it.live("is refused without the sidecar secret", () =>
  Effect.gen(function* () {
    const client = yield* connect(yield* listen, "guess");
    const ping = yield* client["internal.ping"]().pipe(Effect.timeout("2 seconds"), Effect.exit);
    assert.isTrue(ping._tag === "Failure");
  }).pipe(Effect.scoped),
);
