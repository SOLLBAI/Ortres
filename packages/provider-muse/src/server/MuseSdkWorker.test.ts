import { it } from "@effect/vitest";
import { MspError } from "@muse-code/sdk";
import * as Cause from "effect/Cause";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Queue from "effect/Queue";
import * as Stream from "effect/Stream";
import { expect, vi } from "vite-plus/test";

import {
  runMuseSdkWorkerLoop,
  type MuseWorkerMessage,
  type MuseWorkerRequest,
} from "./MuseSdkWorker.ts";
import type { createMuseSdkHost, MuseSdkHost } from "./sdk.ts";

function fakeHost() {
  const ended = Promise.withResolvers<void>();
  let notify: Parameters<MuseSdkHost["connection"]["onNotification"]>[0] = () => {};
  let ask: Parameters<MuseSdkHost["connection"]["onServerRequest"]>[0] = async () => ({});
  const close = vi.fn(async () => ended.resolve());
  const command = vi.fn<MuseSdkHost["connection"]["command"]>(async (method, params) => ({
    method,
    ...params,
  }));
  const host: MuseSdkHost = {
    connection: {
      mintCommandId: () => "unused",
      request: async (method) => {
        throw method === "session/read"
          ? new MspError({
              code: -32_004,
              message: "No such session",
              data: { kind: "sessionNotFound" },
            })
          : new Error("connection closed");
      },
      command,
      onNotification: (handler) => {
        notify = handler;
      },
      onProtocolError: () => {},
      onServerRequest: (handler) => {
        ask = handler;
      },
      closed: ended.promise,
    },
    initializeResult: { grantedCapabilities: ["sessionMcp"] },
    exited: ended.promise.then(() => ({ code: 3, signal: null })),
    stderrTail: () => ["last words"],
    close,
  };
  return {
    host,
    close,
    command,
    notify: (method: string) => notify({ jsonrpc: "2.0", method, params: { sessionId: "one" } }),
    ask: (method: string) => ask({ jsonrpc: "2.0", id: 1, method, params: {} }),
  };
}

const startWorker = Effect.fnUntraced(function* (createHost: typeof createMuseSdkHost) {
  const lines = yield* Queue.unbounded<string, Cause.Done>();
  const messages = yield* Queue.unbounded<MuseWorkerMessage>();
  const worker = yield* runMuseSdkWorkerLoop({
    lines: Stream.fromQueue(lines),
    write: (message) => {
      Queue.offerUnsafe(messages, message);
    },
    createHost,
  }).pipe(Effect.forkScoped);
  return {
    worker,
    lines,
    send: (request: MuseWorkerRequest) => Queue.offer(lines, JSON.stringify(request)),
    next: Queue.take(messages),
  };
});

const open = (id: number): MuseWorkerRequest => ({
  type: "open",
  id,
  options: { binaryPath: "muse", launch: { command: "muse", args: [] } },
});

it.effect("carries a host's calls, notifications and server requests until it is closed", () =>
  Effect.gen(function* () {
    const fake = fakeHost();
    const { send, next, lines } = yield* startWorker(async () => fake.host);
    yield* send(open(1));
    expect(yield* next).toEqual({
      type: "response",
      id: 1,
      ok: true,
      result: { grantedCapabilities: ["sessionMcp"] },
    });

    fake.notify("turn/started");
    expect(yield* next).toEqual({
      type: "notification",
      hostId: 1,
      method: "turn/started",
      params: { sessionId: "one" },
    });

    const options = { commandId: "command-1", maxAttempts: 1 };
    yield* send({
      type: "command",
      id: 2,
      hostId: 1,
      method: "turn/start",
      params: { a: 1 },
      options,
    });
    expect(yield* next).toMatchObject({ id: 2, ok: true, result: { method: "turn/start", a: 1 } });
    expect(fake.command).toHaveBeenCalledWith("turn/start", { a: 1 }, options);

    yield* send({ type: "request", id: 3, hostId: 1, method: "session/read", params: {} });
    expect(yield* next).toEqual({
      type: "response",
      id: 3,
      ok: false,
      error: { message: "No such session", code: -32_004, kind: "sessionNotFound" },
    });
    yield* send({ type: "request", id: 4, hostId: 1, method: "model/list", params: {} });
    expect(yield* next).toMatchObject({ id: 4, error: { message: "connection closed" } });
    yield* send({ type: "request", id: 5, hostId: 9, method: "model/list", params: {} });
    expect(yield* next).toMatchObject({ id: 5, ok: false });

    const allowed = fake.ask("approval/request");
    expect(yield* next).toEqual({
      type: "serverRequest",
      id: 1,
      hostId: 1,
      method: "approval/request",
    });
    yield* send({ type: "serverResponse", id: 1, result: {} });
    expect(yield* Effect.promise(() => allowed)).toEqual({});
    const refused = fake.ask("other").catch((error: Error) => error.message);
    yield* next;
    yield* send({ type: "serverResponse", id: 2, error: "Unsupported" });
    expect(yield* Effect.promise(() => refused)).toBe("Unsupported");

    yield* send({ type: "closeHost", id: 6, hostId: 1 });
    const last = [yield* next, yield* next, yield* next];
    expect(last).toContainEqual({ type: "closed", hostId: 1 });
    expect(last).toContainEqual({
      type: "exited",
      hostId: 1,
      code: 3,
      signal: null,
      stderrTail: ["last words"],
    });
    expect(last).toContainEqual({ type: "response", id: 6, ok: true, result: null });
    yield* Queue.end(lines);
  }).pipe(Effect.scoped),
);

it.effect("stops a host that is still starting, and says why one did not start", () =>
  Effect.gen(function* () {
    let aborted = false;
    const starting = Promise.withResolvers<void>();
    const { send, next } = yield* startWorker(async ({ signal, onProcessExit, launchArgs }) => {
      if (launchArgs !== undefined) {
        onProcessExit?.({ code: 1, signal: null });
        throw new Error("Muse ended.");
      }
      return new Promise((_resolve, reject) => {
        signal?.addEventListener("abort", () => {
          aborted = true;
          reject(new Error("aborted"));
        });
        starting.resolve();
      });
    });
    yield* send(open(1));
    // Linux probes `env` before it spawns; a close sent earlier has no host to abort.
    yield* Effect.promise(() => starting.promise);
    yield* send({ type: "closeHost", id: 2, hostId: 1 });
    const ended = [yield* next, yield* next];
    expect(ended).toContainEqual({ type: "response", id: 2, ok: true, result: null });
    expect(ended).toContainEqual(expect.objectContaining({ id: 1, ok: false }));
    expect(aborted).toBe(true);

    yield* send({
      type: "open",
      id: 3,
      options: {
        binaryPath: "muse",
        launch: { command: "muse", args: [] },
        launchArgs: ["--broken"],
      },
    });
    expect(yield* next).toEqual({
      type: "processExit",
      hostId: 3,
      code: 1,
      signal: null,
      stderrTail: [],
    });
    expect(yield* next).toEqual({
      type: "response",
      id: 3,
      ok: false,
      error: { message: "Muse ended." },
    });
  }).pipe(Effect.scoped),
);

it.effect.each(["close", "end of input"])("closes every host on %s", (reason) =>
  Effect.gen(function* () {
    const fakes = [fakeHost(), fakeHost()];
    let started = 0;
    const { send, next, lines, worker } = yield* startWorker(async () => fakes[started++]!.host);
    yield* send(open(1));
    yield* send(open(2));
    yield* next;
    yield* next;
    yield* reason === "close" ? send({ type: "close", id: 3 }) : Queue.end(lines);
    yield* Fiber.await(worker);
    for (const fake of fakes) expect(fake.close).toHaveBeenCalledOnce();
  }).pipe(Effect.scoped),
);
