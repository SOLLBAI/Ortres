import { assert, it } from "@effect/vitest";
import {
  type DiscoveredLocalServer,
  PreviewStopLocalServerError,
  ThreadId,
} from "@ortres/contracts";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as Queue from "effect/Queue";
import * as Scope from "effect/Scope";
import * as Stream from "effect/Stream";
import { TestClock } from "effect/testing";
import { type Rpc, type RpcGroup, RpcTest } from "effect/rpc";

import * as PortScanner from "../preview/PortScanner.ts";
import * as ProcessLauncher from "../process/ProcessLauncher.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import * as OrtresdInternalTestkit from "./OrtresdInternalTestkit.ts";
import * as OrtresdPortDiscovery from "./OrtresdPortDiscovery.ts";

const server = (port: number): DiscoveredLocalServer => ({
  host: "localhost",
  port,
  url: `http://localhost:${port}`,
  processName: "node",
  pid: 1234,
  terminal: null,
  agent: { threadId: ThreadId.make("thread") },
});

const deferrals = {
  ...OrtresdInternalTestkit.tableDeferrals,
  ...OrtresdInternalTestkit.vcsDeferrals,
};
const ortresdWith = OrtresdInternal.OrtresdInternalRpcs.toLayer.bind(
  OrtresdInternal.OrtresdInternalRpcs,
);
type Ortresd = Layer.Layer<
  Rpc.ToHandler<RpcGroup.Rpcs<typeof OrtresdInternal.OrtresdInternalRpcs>>
>;

/** The proxy and the handlers, over a made-up ortresd. */
const make = Effect.fn("test.make")(function* (ortresd: Ortresd, launcherPid?: number) {
  const client = yield* RpcTest.makeClient(OrtresdInternal.OrtresdInternalRpcs, {
    disableFatalDefects: true,
  }).pipe(Effect.provide(ortresd));
  const context = yield* Layer.build(
    OrtresdPortDiscovery.layerPortDiscoveryProxy.pipe(
      Layer.provideMerge(OrtresdPortDiscovery.layer),
      Layer.provide(Layer.succeed(OrtresdInternal.OrtresdInternal, client)),
      Layer.provide(
        Layer.succeed(ProcessLauncher.ProcessLauncher, {
          currentPid: Effect.succeed(launcherPid),
        }),
      ),
    ),
  );
  return yield* Effect.all({
    scanner: PortScanner.PortDiscovery,
    handlers: OrtresdPortDiscovery.makeHandlers,
  }).pipe(Effect.provide(context));
});

it.effect("dies until the proxy is there, so ortresd stops nothing", () =>
  Effect.gen(function* () {
    const handlers = yield* OrtresdPortDiscovery.makeHandlers;
    assert.isTrue(Exit.isFailure(yield* Effect.exit(handlers.previewServerState(null))));
    const stop = handlers.previewCommandStop({ event: "stopping", commands: [] });
    assert.isTrue(Exit.isFailure(yield* Effect.exit(stop)));
  }).pipe(Effect.provide(OrtresdPortDiscovery.layer)),
);

it.effect("sends each change of the terminals and agents until ortresd has it", () =>
  Effect.gen(function* () {
    const received = yield* Queue.unbounded<unknown>();
    let refusals = 1;
    const { scanner } = yield* make(
      ortresdWith({
        ...deferrals,
        "internal.previewPorts.register": (input) =>
          Queue.offer(received, input).pipe(
            Effect.andThen(
              Effect.suspend(() => (refusals-- > 0 ? Effect.die("no") : Effect.succeed(null))),
            ),
          ),
      }),
    );
    const terminal = { threadId: "t", terminalId: "x" };
    const state = { terminals: [], runningAgents: 0, endedAgents: 0 };
    const registered = { ...state, terminals: [{ ...terminal, processIds: [7, 8] }] };
    yield* scanner.registerTerminalProcesses({ ...terminal, processIds: [7, 0, 8, 7] });
    assert.deepStrictEqual(yield* Queue.take(received), registered);
    yield* TestClock.adjust("1 second");
    assert.deepStrictEqual(yield* Queue.take(received), registered);

    yield* scanner.registerTerminalProcesses({ ...terminal, processIds: [7, 8] });
    yield* scanner.unregisterTerminal({ ...terminal, terminalId: "other" });
    const release = scanner.trackAgent();
    assert.deepStrictEqual(yield* Queue.take(received), { ...registered, runningAgents: 1 });
    release();
    release();
    assert.deepStrictEqual(yield* Queue.take(received), { ...registered, endedAgents: 1 });
    yield* scanner.registerTerminalProcesses({ ...terminal, processIds: [0] });
    assert.deepStrictEqual(yield* Queue.take(received), { ...state, endedAgents: 1 });
  }).pipe(Effect.scoped),
);

it.effect("tells ortresd its processes and the CLIs' adapters which commands stop", () =>
  Effect.gen(function* () {
    const { scanner, handlers } = yield* make(ortresdWith(deferrals), 77);
    const told: Array<string> = [];
    const watch = (name: string, variable: string) =>
      scanner.watchAgentCommandStops({
        variable,
        onStop: (command) => Effect.sync(() => told.push(`${name} stop ${command}`)),
        onStopAbandoned: (command) => Effect.sync(() => told.push(`${name} abandon ${command}`)),
      });
    const left = yield* Scope.make();
    yield* watch("first", "CLAUDE");
    yield* watch("second", "CLAUDE").pipe(Scope.provide(left));
    yield* watch("third", "CODEX");
    assert.deepStrictEqual(yield* handlers.previewServerState(null), {
      pids: [process.pid, 77],
      commandVariables: ["CLAUDE", "CODEX"],
    });
    const commands = [{ variable: "CLAUDE", command: "a" }];
    assert.isNull(yield* handlers.previewCommandStop({ event: "stopping", commands }));
    yield* Scope.close(left, Exit.void);
    assert.isNull(yield* handlers.previewCommandStop({ event: "abandoned", commands }));
    assert.deepStrictEqual(told, ["first stop a", "second stop a", "first abandon a"]);
  }).pipe(Effect.scoped),
);

it.effect("subscribes again from the last list when the stream drops", () =>
  Effect.gen(function* () {
    const asked = yield* Queue.unbounded<ReadonlyArray<number>>();
    const heard = yield* Queue.unbounded<ReadonlyArray<number>>();
    const registered = yield* Queue.unbounded<void>();
    let drops = 1;
    const { scanner } = yield* make(
      ortresdWith({
        ...deferrals,
        "internal.previewPorts.register": () =>
          Queue.offer(registered, undefined).pipe(Effect.as(null)),
        "internal.previewPorts.subscribe": ({ configuredUrls, initialSnapshot }) => {
          assert.deepStrictEqual(configuredUrls, ["http://localhost:1/"]);
          const next = Stream.fromEffect(
            Queue.offer(
              asked,
              initialSnapshot.map(({ port }) => port),
            ).pipe(Effect.as([server(initialSnapshot.length + 1), ...initialSnapshot])),
          );
          return drops-- > 0 ? next : next.pipe(Stream.concat(Stream.never));
        },
      }),
    );
    const scope = yield* Scope.make();
    yield* scanner
      .subscribe({ configuredUrls: ["http://localhost:1/"], initialSnapshot: [] }, (servers) =>
        Queue.offer(
          heard,
          servers.map(({ port }) => port),
        ).pipe(Effect.asVoid),
      )
      .pipe(Scope.provide(scope));
    assert.deepStrictEqual(yield* Queue.take(asked), []);
    assert.deepStrictEqual(yield* Queue.take(heard), [1]);
    yield* TestClock.adjust("1 second");
    assert.deepStrictEqual(yield* Queue.take(asked), [1]);
    assert.deepStrictEqual(yield* Queue.take(heard), [2, 1]);
    yield* Queue.take(registered);
    yield* Scope.close(scope, Exit.void);
  }).pipe(Effect.scoped),
);

it.effect("holds ortresd's scanner until the scope closes", () =>
  Effect.gen(function* () {
    const released = yield* Deferred.make<void>();
    const { scanner } = yield* make(
      ortresdWith({
        ...deferrals,
        "internal.previewPorts.retain": () =>
          Stream.succeed(null).pipe(
            Stream.concat(Stream.never),
            Stream.ensuring(Deferred.succeed(released, undefined)),
          ),
      }),
    );
    const scope = yield* Scope.make();
    yield* scanner.retain.pipe(Scope.provide(scope));
    assert.isFalse(yield* Deferred.isDone(released));
    yield* Scope.close(scope, Exit.void);
    yield* Deferred.await(released);
  }).pipe(Effect.scoped),
);

it.effect("passes scans and stops on, and does neither here when ortresd does not answer", () =>
  Effect.gen(function* () {
    const refusal = new PreviewStopLocalServerError({
      reason: "signal-failed",
      cause: new Error("kill EPERM"),
    });
    const { scanner } = yield* make(
      ortresdWith({
        ...deferrals,
        "internal.previewPorts.scan": ({ configuredUrls }) =>
          Effect.succeed([server(configuredUrls.length)]),
        "internal.previewPorts.stop": ({ pid }) =>
          pid === 1 ? Effect.succeed(null) : Effect.fail(refusal),
      }),
    );
    assert.deepStrictEqual(yield* scanner.scan(["a", "b"]), [server(2)]);
    yield* scanner.stopServer({ pid: 1, port: 3000 });
    const refused = yield* Effect.flip(scanner.stopServer({ pid: 2, port: 3000 }));
    assert.strictEqual(refused.reason, "signal-failed");
    assert.strictEqual((refused.cause as Error).message, "kill EPERM");

    const silent = yield* make(ortresdWith(deferrals));
    assert.deepStrictEqual(yield* silent.scanner.scan(), []);
    const unanswered = yield* Effect.flip(silent.scanner.stopServer({ pid: 1, port: 3000 }));
    assert.strictEqual(unanswered.reason, "signal-failed");
    assert.isUndefined(unanswered.cause);
  }).pipe(Effect.scoped),
);

it.effect("finds no server without ortresd, and stops none", () =>
  Effect.gen(function* () {
    const scanner = yield* PortScanner.PortDiscovery;
    assert.deepStrictEqual(yield* scanner.scan(), []);
    const refused = yield* Effect.flip(scanner.stopServer({ pid: 1, port: 3000 }));
    assert.strictEqual(refused.reason, "not-found");
  }).pipe(Effect.provide(OrtresdPortDiscovery.layerUnavailable)),
);
