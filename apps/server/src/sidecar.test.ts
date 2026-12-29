// @effect-diagnostics nodeBuiltinImport:off -- Exercises the raw server and its sockets.
import * as NodeHttp from "node:http";
import type * as NodeNet from "node:net";

import { assert, describe, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import * as Redacted from "effect/Redacted";

import { isE2eeEndedBySidecar, requireSidecar } from "./sidecar.ts";

const SECRET = "ab".repeat(32);

/** The status of the answer, or undefined when the connection was cut without one. */
const ask = (port: number, headers: NodeHttp.OutgoingHttpHeaders) =>
  Effect.promise(
    () =>
      new Promise<number | undefined>((resolve) => {
        const request = NodeHttp.get({ host: "127.0.0.1", port, headers, agent: false });
        request.on("response", (response) => {
          response.resume();
          resolve(response.statusCode);
        });
        request.on("upgrade", (response, socket) => {
          socket.destroy();
          resolve(response.statusCode);
        });
        request.on("error", () => resolve(undefined));
      }),
  );

const listening = (secret: Option.Option<Redacted.Redacted<string>>) =>
  Effect.acquireRelease(
    Effect.promise(async () => {
      const server = requireSidecar(NodeHttp.createServer(), secret);
      const seen: Array<string> = [];
      server.on("request", (request, response) => {
        seen.push(request.url ?? "");
        response.end();
      });
      server.on("upgrade", (_request, socket) => {
        seen.push("upgrade");
        socket.end("HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: x\r\n\r\n");
      });
      await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
      return { server, seen, port: (server.address() as NodeNet.AddressInfo).port };
    }),
    ({ server }) =>
      Effect.promise(
        () =>
          new Promise<void>((resolve) => {
            server.close(() => resolve());
            server.closeAllConnections();
          }),
      ),
  );

describe("isE2eeEndedBySidecar", () => {
  it("believes only ortresd", () => {
    const secret = Option.some(Redacted.make(SECRET));
    const ended = { "x-ortres-sidecar-e2ee": "1" };
    assert.isTrue(isE2eeEndedBySidecar({ ...ended, "x-ortres-sidecar": SECRET }, secret));
    assert.isFalse(isE2eeEndedBySidecar({ "x-ortres-sidecar": SECRET }, secret));
    assert.isFalse(isE2eeEndedBySidecar(ended, secret));
    assert.isFalse(isE2eeEndedBySidecar({ ...ended, "x-ortres-sidecar": "cd".repeat(32) }, secret));
    assert.isFalse(isE2eeEndedBySidecar({ ...ended, "x-ortres-sidecar": SECRET }, Option.none()));
  });
});

describe("requireSidecar", () => {
  it.effect("cuts off whoever reaches the server past ortresd", () =>
    Effect.gen(function* () {
      const { port, seen } = yield* listening(Option.some(Redacted.make(SECRET)));
      const upgrade = { connection: "Upgrade", upgrade: "x" };
      const forwarded = { "x-ortres-sidecar": SECRET };
      for (const headers of [{}, { "x-ortres-sidecar": "cd".repeat(32) }]) {
        assert.isUndefined(yield* ask(port, headers));
        assert.isUndefined(yield* ask(port, { ...headers, ...upgrade }));
      }
      assert.deepStrictEqual(seen, []);
      assert.strictEqual(yield* ask(port, forwarded), 200);
      assert.strictEqual(yield* ask(port, { ...forwarded, ...upgrade }), 101);
      assert.deepStrictEqual(seen, ["/", "upgrade"]);
    }).pipe(Effect.scoped),
  );

  it.effect("admits nobody without a secret", () =>
    Effect.gen(function* () {
      const { port, seen } = yield* listening(Option.none());
      assert.isUndefined(yield* ask(port, { "x-ortres-sidecar": "" }));
      assert.deepStrictEqual(seen, []);
    }).pipe(Effect.scoped),
  );
});
