import { type CommandOptions, MspError, type ProcessExit } from "@muse-code/sdk";
import * as Cause from "effect/Cause";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Fiber from "effect/Fiber";
import type * as FileSystem from "effect/FileSystem";
import type * as Layer from "effect/Layer";
import type * as Path from "effect/Path";
import * as Schema from "effect/Schema";
import * as Stdio from "effect/Stdio";
import * as Stream from "effect/Stream";

import {
  createMuseSdkHost,
  createMuseSdkHostEffect,
  MuseSdkError,
  type MuseSdkHost,
  type MuseSdkHostOptions,
} from "./sdk.ts";

/** One line of stdin. A host is named by the id of the request that opened it. */
export type MuseWorkerRequest =
  | {
      readonly type: "open";
      readonly id: number;
      readonly options: Omit<MuseSdkHostOptions, "signal" | "onProcessExit">;
    }
  | {
      readonly type: "request";
      readonly id: number;
      readonly hostId: number;
      readonly method: string;
      readonly params: Record<string, unknown>;
    }
  | {
      readonly type: "command";
      readonly id: number;
      readonly hostId: number;
      readonly method: string;
      readonly params: Record<string, unknown>;
      readonly options: Pick<CommandOptions, "commandId" | "maxAttempts">;
    }
  | { readonly type: "closeHost"; readonly id: number; readonly hostId: number }
  | {
      readonly type: "serverResponse";
      readonly id: number;
      readonly result?: Record<string, unknown>;
      readonly error?: string;
    }
  | { readonly type: "close"; readonly id: number };

type HostExit = ProcessExit & { readonly stderrTail: ReadonlyArray<string> };

/** One line of stdout. */
export type MuseWorkerMessage =
  | { readonly type: "response"; readonly id: number; readonly ok: true; readonly result: unknown }
  | {
      readonly type: "response";
      readonly id: number;
      readonly ok: false;
      readonly error: {
        readonly message: string;
        readonly code?: number;
        readonly kind?: string;
      };
    }
  | {
      readonly type: "notification";
      readonly hostId: number;
      readonly method: string;
      readonly params: unknown;
    }
  | { readonly type: "protocolError"; readonly hostId: number; readonly message: string }
  | {
      readonly type: "serverRequest";
      readonly id: number;
      readonly hostId: number;
      readonly method: string;
    }
  | { readonly type: "closed"; readonly hostId: number }
  /** Also sent for a host that is still starting. */
  | ({ readonly type: "processExit"; readonly hostId: number } & HostExit)
  | ({ readonly type: "exited"; readonly hostId: number } & HostExit);

const isMuseSdkError = Schema.is(MuseSdkError);

function serializeError(error: unknown) {
  const cause = isMuseSdkError(error) ? error.cause : error;
  return {
    message: cause instanceof Error ? cause.message : String(cause),
    ...(cause instanceof MspError ? { code: cause.code, kind: cause.kind } : {}),
  };
}

/** Hosts Muse SDK connections for another process until `close`, or until its lines end. */
export const runMuseSdkWorkerLoop = Effect.fn("MuseSdkWorker.run")(function* (options: {
  readonly lines: Stream.Stream<string, unknown>;
  readonly write: (message: MuseWorkerMessage) => void;
  readonly createHost?: typeof createMuseSdkHost;
}) {
  const { write } = options;
  const scope = yield* Effect.scope;
  const closing = yield* Deferred.make<void>();
  const hosts = new Map<number, Fiber.Fiber<MuseSdkHost, MuseSdkError>>();
  const asked = new Map<
    number,
    ReturnType<typeof Promise.withResolvers<Record<string, unknown>>>
  >();
  let nextServerRequest = 1;

  const answer = <A>(id: number, effect: Effect.Effect<A, MuseSdkError>) =>
    effect.pipe(
      Effect.exit,
      Effect.map((exit) =>
        write(
          Exit.isSuccess(exit)
            ? { type: "response", id, ok: true, result: exit.value ?? null }
            : { type: "response", id, ok: false, error: serializeError(Cause.squash(exit.cause)) },
        ),
      ),
    );

  /** Waits for Muse to end, also when it is still starting. */
  const closeHost = Effect.fn("MuseSdkWorker.closeHost")(function* (hostId: number) {
    const opening = hosts.get(hostId);
    if (opening === undefined) return;
    hosts.delete(hostId);
    yield* Fiber.interrupt(opening);
    const opened = yield* Fiber.await(opening);
    if (Exit.isSuccess(opened)) {
      yield* Effect.tryPromise({
        try: () => opened.value.close(),
        catch: (cause) => new MuseSdkError({ operation: "close", cause }),
      });
    }
  });
  const closeAll = Effect.suspend(() =>
    Effect.forEach([...hosts.keys()], (hostId) => Effect.ignore(closeHost(hostId)), {
      concurrency: "unbounded",
      discard: true,
    }),
  );

  const forward = (hostId: number, host: MuseSdkHost) => {
    const { connection } = host;
    connection.onNotification(({ method, params }) =>
      write({ type: "notification", hostId, method, params }),
    );
    connection.onProtocolError(({ message }) => write({ type: "protocolError", hostId, message }));
    connection.onServerRequest(({ method }) => {
      const id = nextServerRequest++;
      const response = Promise.withResolvers<Record<string, unknown>>();
      asked.set(id, response);
      write({ type: "serverRequest", id, hostId, method });
      return response.promise;
    });
    void connection.closed.finally(() => write({ type: "closed", hostId })).catch(() => {});
    void host.exited
      .then((exit) =>
        write({ type: "exited", hostId, ...exit, stderrTail: host.stderrTail?.() ?? [] }),
      )
      .catch(() => {});
  };

  const call = (hostId: number, run: (host: MuseSdkHost) => Promise<unknown>) => {
    const opening = hosts.get(hostId);
    return opening === undefined
      ? Effect.fail(
          new MuseSdkError({ operation: "call", cause: new Error("This Muse host is not open.") }),
        )
      : Fiber.join(opening).pipe(
          Effect.flatMap((host) =>
            Effect.tryPromise({
              try: () => run(host),
              catch: (cause) => new MuseSdkError({ operation: "call", cause }),
            }),
          ),
        );
  };

  const handle = Effect.fnUntraced(function* (request: MuseWorkerRequest) {
    switch (request.type) {
      case "open": {
        const { id } = request;
        let started: MuseSdkHost | undefined;
        const opening = yield* createMuseSdkHostEffect(
          {
            ...request.options,
            onProcessExit: ({ code, signal }) =>
              write({
                type: "processExit",
                hostId: id,
                code,
                signal,
                stderrTail: started?.stderrTail?.() ?? [],
              }),
          },
          options.createHost,
        ).pipe(Effect.forkIn(scope));
        hosts.set(id, opening);
        const opened = Fiber.join(opening).pipe(
          Effect.map((host) => {
            started = host;
            forward(id, host);
            const { grantedCapabilities } = host.initializeResult;
            return { grantedCapabilities };
          }),
          Effect.tapCause(() => Effect.sync(() => hosts.delete(id))),
        );
        yield* Effect.forkIn(answer(id, opened), scope);
        return;
      }
      case "request": {
        const { method, params } = request;
        const called = call(request.hostId, ({ connection }) => connection.request(method, params));
        yield* Effect.forkIn(answer(request.id, called), scope);
        return;
      }
      case "command": {
        const { method, params, options } = request;
        const called = call(request.hostId, ({ connection }) =>
          connection.command(method, params, options),
        );
        yield* Effect.forkIn(answer(request.id, called), scope);
        return;
      }
      case "closeHost":
        yield* Effect.forkIn(answer(request.id, closeHost(request.hostId)), scope);
        return;
      case "serverResponse": {
        const response = asked.get(request.id);
        asked.delete(request.id);
        if (request.error === undefined) response?.resolve(request.result ?? {});
        else response?.reject(new Error(request.error));
        return;
      }
      case "close":
        yield* answer(request.id, closeAll);
        yield* Deferred.succeed(closing, undefined);
        return;
    }
  });

  yield* options.lines.pipe(
    Stream.interruptWhen(Deferred.await(closing)),
    Stream.filter((line) => line.trim() !== ""),
    Stream.runForEach((line) => handle(JSON.parse(line) as MuseWorkerRequest)),
    Effect.ignoreCause,
  );
  yield* closeAll;
});

/** The process that `__muse-sdk-worker` runs. */
export async function runMuseSdkWorker(
  platformLayer: Layer.Layer<FileSystem.FileSystem | Path.Path | Stdio.Stdio>,
): Promise<void> {
  // Only frames may reach fd 1; whatever else is printed goes to stderr.
  const writeFrames = process.stdout.write.bind(process.stdout);
  process.stdout.on("error", () => {});
  process.stderr.on("error", () => {});
  process.stdout.write = process.stderr.write.bind(process.stderr) as typeof process.stdout.write;
  console.log = console.info = console.debug = console.warn = console.error;

  const program = Effect.gen(function* () {
    const stopped = yield* Deferred.make<void>();
    const stop = () => {
      Deferred.doneUnsafe(stopped, Exit.void);
    };
    process.on("SIGTERM", stop);
    process.on("SIGINT", stop);
    const stdio = yield* Stdio.Stdio;
    yield* runMuseSdkWorkerLoop({
      lines: stdio.stdin.pipe(
        Stream.interruptWhen(Deferred.await(stopped)),
        Stream.decodeText(),
        Stream.splitLines,
      ),
      write: (message) => {
        writeFrames(`${JSON.stringify(message)}\n`);
      },
    });
  }).pipe(Effect.scoped, Effect.provide(platformLayer));
  await Effect.runPromise(program);
  await new Promise<void>((resolve) => writeFrames("", () => resolve()));
  process.exit(0);
}
