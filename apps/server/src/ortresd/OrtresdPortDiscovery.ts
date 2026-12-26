import { type DiscoveredLocalServer, PreviewStopLocalServerError } from "@ortres/contracts";
import * as Cause from "effect/Cause";
import * as Context from "effect/Context";
import * as Deferred from "effect/Deferred";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import { constant } from "effect/Function";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Queue from "effect/Queue";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";

import * as PortScanner from "../preview/PortScanner.ts";
import * as ProcessLauncher from "../process/ProcessLauncher.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";

interface Registered {
  readonly watchers: ReadonlySet<PortScanner.AgentCommandStopWatcher>;
  readonly launcherPid: Effect.Effect<number | undefined>;
}

/**
 * The port scanner is built above `layerVcs`, where ortresd's requests are served. `layerVcs`
 * provides this service empty and `layerPortDiscoveryProxy` fills it.
 */
export class OrtresdPortDiscovery extends Context.Service<
  OrtresdPortDiscovery,
  {
    readonly register: (registered: Registered) => Effect.Effect<void>;
    /** Dies while nothing is registered, so that ortresd stops no server. */
    readonly registered: Effect.Effect<Registered>;
  }
>()("ortres/ortresd/OrtresdPortDiscovery") {}

export const layer = Layer.sync(OrtresdPortDiscovery, () => {
  let current: Registered | null = null;
  return {
    register: Effect.fn("OrtresdPortDiscovery.register")(function* (registered: Registered) {
      yield* Effect.sync(() => {
        current = registered;
      });
    }),
    registered: Effect.suspend(() =>
      current === null
        ? Effect.die("The port discovery is not registered yet")
        : Effect.succeed(current),
    ),
  };
});

const decodeCommandStop = Schema.decodeUnknownEffect(
  Schema.Struct({
    event: Schema.Literals(["stopping", "abandoned"]),
    commands: Schema.Array(Schema.Struct({ variable: Schema.String, command: Schema.String })),
  }),
);

/** What ortresd's scanner needs of this server, whose children the Claude and Codex CLIs are. */
export const makeHandlers = Effect.gen(function* () {
  const portDiscovery = yield* OrtresdPortDiscovery;
  return {
    previewServerState: Effect.fn("OrtresdPortDiscovery.previewServerState")(function* (
      _payload: unknown,
    ) {
      const { watchers, launcherPid } = yield* portDiscovery.registered;
      const launcher = yield* launcherPid;
      return {
        pids: launcher === undefined ? [process.pid] : [process.pid, launcher],
        commandVariables: [...new Set([...watchers].map((watcher) => watcher.variable))],
      };
    }),
    previewCommandStop: Effect.fn("OrtresdPortDiscovery.previewCommandStop")(function* (
      payload: unknown,
    ) {
      const { event, commands } = yield* decodeCommandStop(payload).pipe(Effect.orDie);
      const { watchers } = yield* portDiscovery.registered;
      for (const { variable, command } of commands) {
        for (const watcher of [...watchers].filter((each) => each.variable === variable)) {
          yield* event === "stopping" ? watcher.onStop(command) : watcher.onStopAbandoned(command);
        }
      }
      return null;
    }),
  };
});

const REGISTER_TIMEOUT = Duration.seconds(10);
const RETAIN_TIMEOUT = Duration.seconds(10);
/** Past the commands of one scan. */
const SCAN_TIMEOUT = Duration.seconds(30);
/** Past the time a server has to end before it is killed. */
const STOP_TIMEOUT = Duration.seconds(60);
const RETRY_BASE_MS = 500;
const RETRY_MAX_MS = 10_000;

const retryDelay = (failures: number) =>
  Duration.millis(Math.min(RETRY_BASE_MS * 2 ** Math.min(failures, 10), RETRY_MAX_MS));

const terminalKey = (terminal: { readonly threadId: string; readonly terminalId: string }) =>
  `${terminal.threadId}\u0000${terminal.terminalId}`;

const isStopError = Schema.is(PreviewStopLocalServerError);

/**
 * `PortDiscovery` in ortresd, which alone scans. Terminals and agents that run here are registered
 * there as a whole snapshot, so a lost send is repaired by the next. When ortresd does not answer,
 * no server is listed or stopped: a scanner here would be a second one.
 */
export const layerPortDiscoveryProxy = Layer.effect(
  PortScanner.PortDiscovery,
  Effect.gen(function* () {
    const ortresd = yield* OrtresdInternal.OrtresdInternal;
    const { currentPid } = yield* ProcessLauncher.ProcessLauncher;
    const terminals = new Map<
      string,
      {
        readonly threadId: string;
        readonly terminalId: string;
        readonly processIds: ReadonlyArray<number>;
      }
    >();
    const watchers = new Set<PortScanner.AgentCommandStopWatcher>();
    let runningAgents = 0;
    let endedAgents = 0;
    // Holds one send at most, which reads the state when it starts.
    const sends = yield* Queue.sliding<void>(1);
    const send = () => {
      Queue.offerUnsafe(sends, undefined);
    };

    const sendRegistrations = Effect.gen(function* () {
      let failures = 0;
      while (true) {
        const sent = yield* Effect.suspend(() =>
          ortresd["internal.previewPorts.register"]({
            terminals: [...terminals.values()],
            runningAgents,
            endedAgents,
          }),
        ).pipe(
          Effect.timeout(REGISTER_TIMEOUT),
          Effect.as(true),
          Effect.catchCause((cause) =>
            Cause.hasInterruptsOnly(cause)
              ? Effect.interrupt
              : Effect.logDebug("Could not register with ortresd's port scanner", { cause }).pipe(
                  Effect.as(false),
                ),
          ),
        );
        if (sent) return;
        yield* Effect.sleep(retryDelay(failures));
        failures += 1;
      }
    });
    yield* Queue.take(sends).pipe(
      Effect.andThen(sendRegistrations),
      Effect.forever,
      Effect.forkScoped,
    );

    /** Drains `open` until the scope closes. `onValue` runs for each value of every stream. */
    const keepOpen = Effect.fn("OrtresdPortDiscovery.keepOpen")(function* <A, E>(
      name: string,
      open: () => Stream.Stream<A, E>,
      onValue: (value: A) => Effect.Effect<void>,
    ) {
      let failures = 0;
      const drain = Stream.suspend(open).pipe(
        Stream.runForEach((value) =>
          Effect.suspend(() => {
            failures = 0;
            return onValue(value);
          }),
        ),
        Effect.catchCause((cause) =>
          Cause.hasInterruptsOnly(cause)
            ? Effect.interrupt
            : Effect.logDebug("ortresd's port scanner stream failed", { name, cause }),
        ),
      );
      yield* Effect.gen(function* () {
        while (true) {
          yield* drain;
          yield* Effect.sleep(retryDelay(failures));
          failures += 1;
          // The ortresd that answers next may not have what the last one had.
          send();
        }
      }).pipe(Effect.forkScoped);
    });

    yield* (yield* OrtresdPortDiscovery).register({ watchers, launcherPid: currentPid });

    return PortScanner.PortDiscovery.of({
      scan: Effect.fn("OrtresdPortDiscovery.scan")(function* (configuredUrls = []) {
        return yield* ortresd["internal.previewPorts.scan"]({ configuredUrls }).pipe(
          Effect.timeout(SCAN_TIMEOUT),
          Effect.catchCause((cause) =>
            Cause.hasInterruptsOnly(cause)
              ? Effect.interrupt
              : Effect.logWarning("ortresd did not scan for local servers", { cause }).pipe(
                  Effect.as<ReadonlyArray<DiscoveredLocalServer>>([]),
                ),
          ),
        );
      }),
      retain: Effect.gen(function* () {
        const retained = yield* Deferred.make<void>();
        yield* keepOpen(
          "retain",
          () => ortresd["internal.previewPorts.retain"](),
          () => Deferred.succeed(retained, undefined).pipe(Effect.asVoid),
        );
        yield* Deferred.await(retained).pipe(Effect.timeoutOption(RETAIN_TIMEOUT));
      }),
      subscribe: Effect.fn("OrtresdPortDiscovery.subscribe")(function* (
        { configuredUrls, initialSnapshot },
        listener,
      ) {
        let last = initialSnapshot;
        yield* keepOpen(
          "subscribe",
          () =>
            ortresd["internal.previewPorts.subscribe"]({ configuredUrls, initialSnapshot: last }),
          (servers) => {
            last = servers;
            return listener(servers);
          },
        );
      }),
      registerTerminalProcesses: Effect.fn("OrtresdPortDiscovery.registerTerminalProcesses")(
        function* (input) {
          const pids = [...new Set(input.processIds)].filter(
            (pid) => Number.isSafeInteger(pid) && pid > 0,
          );
          yield* Effect.sync(() => {
            const known = terminals.get(terminalKey(input))?.processIds ?? [];
            if (known.length === pids.length && known.every((pid, index) => pid === pids[index])) {
              return;
            }
            const { threadId, terminalId } = input;
            if (pids.length === 0) terminals.delete(terminalKey(input));
            else terminals.set(terminalKey(input), { threadId, terminalId, processIds: pids });
            send();
          });
        },
      ),
      unregisterTerminal: Effect.fn("OrtresdPortDiscovery.unregisterTerminal")(function* (input) {
        yield* Effect.sync(() => {
          if (terminals.delete(terminalKey(input))) send();
        });
      }),
      trackAgent: () => {
        runningAgents += 1;
        send();
        let released = false;
        return () => {
          if (released) return;
          released = true;
          runningAgents -= 1;
          endedAgents += 1;
          send();
        };
      },
      watchAgentCommandStops: Effect.fn("OrtresdPortDiscovery.watchAgentCommandStops")(
        function* (watcher) {
          yield* Effect.acquireRelease(
            Effect.sync(() => {
              watchers.add(watcher);
            }),
            () => Effect.sync(() => watchers.delete(watcher)),
          );
        },
      ),
      stopServer: Effect.fn("OrtresdPortDiscovery.stopServer")(function* (input) {
        yield* ortresd["internal.previewPorts.stop"](input).pipe(
          Effect.timeout(STOP_TIMEOUT),
          Effect.catchCause((cause) => {
            if (Cause.hasInterruptsOnly(cause)) return Effect.interrupt;
            const error = Cause.findErrorOption(cause);
            if (Option.isSome(error) && isStopError(error.value)) return Effect.fail(error.value);
            return Effect.logWarning("ortresd did not stop a local server", { cause }).pipe(
              Effect.andThen(new PreviewStopLocalServerError({ reason: "signal-failed" })),
            );
          }),
        );
      }),
    });
  }),
);

const layerFromOrtresd = layerPortDiscoveryProxy.pipe(
  Layer.provide(OrtresdInternal.layerFromConfig),
);

/** Without ortresd no server is found, so none can be stopped either. */
const nothing = () => Effect.void;
const scanned = Effect.succeed([]);
const notFound = Effect.fail(new PreviewStopLocalServerError({ reason: "not-found" }));

export const layerUnavailable = Layer.succeed(
  PortScanner.PortDiscovery,
  PortScanner.PortDiscovery.of({
    scan: constant(scanned),
    subscribe: nothing,
    retain: Effect.void,
    registerTerminalProcesses: nothing,
    unregisterTerminal: nothing,
    trackAgent: () => () => undefined,
    watchAgentCommandStops: nothing,
    stopServer: constant(notFound),
  }),
);

/** The scanner in ortresd, when it started this server. */
export const layerPortDiscovery = Layer.unwrap(
  Effect.map(
    OrtresdInternal.OrtresdInternalConfig,
    Option.match({
      onNone: (): Layer.Layer<
        PortScanner.PortDiscovery,
        Layer.Error<typeof layerFromOrtresd>,
        Layer.Services<typeof layerFromOrtresd>
      > => layerUnavailable,
      onSome: () => layerFromOrtresd,
    }),
  ),
);
