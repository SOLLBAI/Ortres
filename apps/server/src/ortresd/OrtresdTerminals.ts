import {
  TerminalCwdNotFoundError,
  TerminalError,
  TerminalsUnavailableError,
  type TerminalMetadataStreamEvent,
  type TerminalOpenInput,
  type TerminalResizeInput,
  type TerminalWriteInput,
  TrimmedNonEmptyString,
} from "@ortres/contracts";
import * as Context from "effect/Context";
import * as Deferred from "effect/Deferred";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import { constant } from "effect/Function";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Result from "effect/Result";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";
import type * as RpcClientError from "effect/rpc/RpcClientError";

import * as ServerConfig from "../config.ts";
import * as ThreadManagementService from "../orchestration-v2/ThreadManagementService.ts";
import * as PortScanner from "../preview/PortScanner.ts";
import type { deriveProviderInstanceConfigMap } from "../provider/ProviderInstanceRegistryHydration.ts";
import * as ServerSettings from "../serverSettings.ts";
import * as TerminalManager from "../terminal/Manager.ts";
import { makePrepareTerminalLaunch } from "../workspace/restoreMissingWorktree.ts";
import { withWorkspaceLease } from "../workspace/workspaceLease.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import { wireInput } from "./OrtresdTables.ts";

/**
 * Terminals run in ortresd when it started this server: it alone owns the shells and their history
 * files. This server keeps what a launch needs of its own: the workspace leases, the restore of a
 * missing worktree, the provider settings with their secrets, and the port scanner.
 */

const LaunchInput = Schema.Struct({
  threadId: TrimmedNonEmptyString,
  cwd: Schema.optionalKey(Schema.String),
  worktreePath: Schema.optionalKey(Schema.NullOr(Schema.String)),
});
const ProviderEnvironmentInput = Schema.Struct({
  providerInstanceId: Schema.String,
  env: Schema.Record(Schema.String, Schema.String),
});
const PortsInput = Schema.Struct({
  threadId: Schema.String,
  terminalId: Schema.String,
  /** The terminal's processes; missing once it ended. */
  processIds: Schema.optionalKey(Schema.Array(Schema.Int)),
});

interface Processes {
  readonly providerEnvironment: (
    input: typeof ProviderEnvironmentInput.Type,
  ) => Effect.Effect<Record<string, string>, TerminalError>;
  readonly ports: (input: typeof PortsInput.Type) => Effect.Effect<void>;
}

interface Launches {
  /** `null` when the input stays as it is. */
  readonly prepare: (
    input: typeof LaunchInput.Type,
  ) => Effect.Effect<{ readonly worktreePath: string } | null>;
  /** Whether the thread's missing worktree was restored. */
  readonly restore: (input: typeof LaunchInput.Type) => Effect.Effect<boolean>;
}

/**
 * What the terminals need is built above `layerVcs`, where ortresd's requests are served.
 * `layerVcs` provides this service empty; `layerManagerProxy` and `layerRegister` fill it.
 */
export class OrtresdTerminals extends Context.Service<
  OrtresdTerminals,
  {
    readonly registerProcesses: (processes: Processes) => Effect.Effect<void>;
    readonly registerLaunches: (launches: Launches) => Effect.Effect<void>;
    /** Both die while nothing is registered. */
    readonly processes: Effect.Effect<Processes>;
    readonly launches: Effect.Effect<Launches>;
  }
>()("ortres/ortresd/OrtresdTerminals") {}

const makeSlot = <A>(name: string) => {
  let registered: A | null = null;
  return {
    register: (value: A) =>
      Effect.sync(() => {
        registered = value;
      }),
    get: Effect.suspend(() =>
      registered === null
        ? Effect.die(`${name} are not registered yet`)
        : Effect.succeed(registered),
    ),
  };
};

export const layer = Layer.sync(OrtresdTerminals, () => {
  const processes = makeSlot<Processes>("The terminal processes");
  const launches = makeSlot<Launches>("The terminal launches");
  return {
    registerProcesses: processes.register,
    registerLaunches: launches.register,
    processes: processes.get,
    launches: launches.get,
  };
});

/** Gives ortresd `makePrepareTerminalLaunch`, as ws.ts uses it for `terminal.open`. */
export const layerRegister = Layer.effectDiscard(
  Effect.gen(function* () {
    const terminals = yield* OrtresdTerminals;
    const path = yield* Path.Path;
    const threads = yield* ThreadManagementService.ThreadManagementService;
    const prepareLaunch = yield* makePrepareTerminalLaunch(threads.getThreadShell);
    yield* terminals.registerLaunches({
      prepare: (input) =>
        prepareLaunch(input).pipe(
          Effect.map((launch) => {
            const worktreePath = launch.input.worktreePath;
            return launch.input === input || typeof worktreePath !== "string"
              ? null
              : { worktreePath };
          }),
        ),
      restore: (input) =>
        prepareLaunch(input).pipe(
          Effect.flatMap((launch) => {
            const cwd = launch.input.worktreePath ?? input.cwd;
            if (launch.input === input || cwd === undefined) return Effect.succeed(false);
            return withWorkspaceLease(
              path.resolve(cwd),
              launch.recover(new TerminalCwdNotFoundError({ cwd })),
            ).pipe(
              Effect.as(true),
              Effect.orElseSucceed(() => false),
            );
          }),
        ),
    });
  }),
);

const decodeLaunch = Schema.decodeUnknownEffect(LaunchInput);
const decodeProviderEnvironment = Schema.decodeUnknownEffect(ProviderEnvironmentInput);
const decodePorts = Schema.decodeUnknownEffect(PortsInput);
const encodeTerminalError = Schema.encodeEffect(TerminalError);

export const makeHandlers = Effect.gen(function* () {
  const terminals = yield* OrtresdTerminals;
  return {
    terminalPrepareLaunch: Effect.fn("OrtresdTerminals.prepareLaunch")(function* (
      payload: unknown,
    ) {
      const input = yield* decodeLaunch(payload).pipe(Effect.orDie);
      return yield* (yield* terminals.launches).prepare(input);
    }),
    terminalRestoreWorktree: Effect.fn("OrtresdTerminals.restoreWorktree")(function* (
      payload: unknown,
    ) {
      const input = yield* decodeLaunch(payload).pipe(Effect.orDie);
      return yield* (yield* terminals.launches).restore(input);
    }),
    // The answer holds the instance's secrets: never log it.
    terminalProviderEnvironment: Effect.fn("OrtresdTerminals.providerEnvironment")(function* (
      payload: unknown,
    ) {
      const input = yield* decodeProviderEnvironment(payload).pipe(
        Effect.mapError(() => new Error("Invalid provider environment request")),
        Effect.orDie,
      );
      const { providerEnvironment } = yield* terminals.processes;
      const resolved = yield* Effect.result(providerEnvironment(input));
      return Result.isSuccess(resolved)
        ? { env: resolved.success }
        : { error: yield* encodeTerminalError(resolved.failure).pipe(Effect.orDie) };
    }),
    terminalPorts: Effect.fn("OrtresdTerminals.ports")(function* (payload: unknown) {
      const input = yield* decodePorts(payload).pipe(Effect.orDie);
      yield* (yield* terminals.processes).ports(input);
      return null;
    }),
  };
});

const RESUBSCRIBE_AFTER = Duration.seconds(1);

/** `TerminalManager` over ortresd's. A request it does not answer dies: no shell may start here. */
const makeManagerProxy = Effect.gen(function* () {
  const ortresd = yield* OrtresdInternal.OrtresdInternal;
  const scope = yield* Effect.scope;

  /** Without an answer it dies. */
  const pass =
    <Input, A, E extends { readonly _tag: string }>(
      there: (input: Input) => Effect.Effect<A, E | RpcClientError.RpcClientError>,
    ) =>
    (input: Input) =>
      there(wireInput(input)).pipe(
        Effect.catchIf(
          (error): error is RpcClientError.RpcClientError => error._tag === "RpcClientError",
          (error) => Effect.die(error),
        ),
      );

  /** Without an answer it is `otherwise`. */
  const passOr =
    <Input, A>(
      there: (input: Input) => Effect.Effect<A, RpcClientError.RpcClientError>,
      otherwise: A,
    ) =>
    (input: Input) =>
      there(wireInput(input)).pipe(
        Effect.catchCause((cause) =>
          Effect.logWarning("ortresd did not answer for the terminals", { cause }).pipe(
            Effect.as(otherwise),
          ),
        ),
      );

  const withViewer = <Input>(input: Input, viewerId: string | undefined) =>
    viewerId === undefined ? { input } : { input, viewerId };

  /** ws.ts gives a launch in the thread's own worktree a recovery, which is `Launches.restore`. */
  const restores = Effect.map(
    TerminalManager.TerminalCwdRecovery,
    (recover) => recover !== TerminalManager.noCwdRecovery,
  );

  /** Subscribed once this returns, and again after a lost connection. */
  const listen = Effect.fn("OrtresdTerminals.listen")(function* <A>(
    events: Stream.Stream<A | null, RpcClientError.RpcClientError>,
    listener: (event: A) => Effect.Effect<void>,
    registerCleanup?: (stop: () => void) => void,
  ) {
    const subscribed = yield* Deferred.make<void>();
    let stopped = false;
    const fiber = yield* events.pipe(
      Stream.runForEach((event) =>
        Effect.suspend(() => {
          if (stopped) return Effect.void;
          if (event === null) return Effect.asVoid(Deferred.succeed(subscribed, undefined));
          return listener(event);
        }),
      ),
      Effect.catchCause((cause) =>
        Effect.logWarning("ortresd's terminal events stopped; subscribing again", { cause }),
      ),
      Effect.andThen(Effect.sleep(RESUBSCRIBE_AFTER)),
      Effect.forever,
      Effect.forkIn(scope),
    );
    const stop = () => {
      stopped = true;
      fiber.interruptUnsafe();
    };
    registerCleanup?.(stop);
    yield* Deferred.await(subscribed).pipe(Effect.onInterrupt(() => Effect.sync(stop)));
    return stop;
  });

  const open = pass((input: { input: TerminalOpenInput; restores: boolean }) =>
    ortresd["internal.terminal.open"](input),
  );
  const write = pass((input: { input: TerminalWriteInput; viewerId?: string }) =>
    ortresd["internal.terminal.write"](input),
  );
  const resize = pass((input: { input: TerminalResizeInput; viewerId?: string }) =>
    ortresd["internal.terminal.resize"](input),
  );

  return TerminalManager.TerminalManager.of({
    open: Effect.fn("OrtresdTerminals.open")(function* (input) {
      return yield* open({ input, restores: yield* restores });
    }),
    getShell: pass((input) => ortresd["internal.terminal.getShell"](input)),
    attachOutputStream: (input, viewerId) =>
      Stream.unwrap(
        Effect.map(restores, (restores) =>
          ortresd["internal.terminal.attach"]({ input: wireInput(input), viewerId, restores }),
        ),
      ).pipe(Stream.catchTag("RpcClientError", (error) => Stream.die(error))),
    observeOutputStream: (input) =>
      ortresd["internal.terminal.observe"](wireInput(input)).pipe(
        Stream.catchTag("RpcClientError", (error) => Stream.die(error)),
      ),
    write: Effect.fn("OrtresdTerminals.write")(function* (input, viewerId) {
      yield* write(withViewer(input, viewerId));
    }),
    resize: Effect.fn("OrtresdTerminals.resize")(function* (input, viewerId) {
      yield* resize(withViewer(input, viewerId));
    }),
    clear: pass((input) => Effect.asVoid(ortresd["internal.terminal.clear"](input))),
    close: pass((input) => Effect.asVoid(ortresd["internal.terminal.close"](input))),
    closeOnSettle: passOr(
      (input) => Effect.asVoid(ortresd["internal.terminal.closeOnSettle"](input)),
      undefined,
    ),
    closeIdle: passOr(
      (input) => Effect.asVoid(ortresd["internal.terminal.closeIdle"](input)),
      undefined,
    ),
    // Unknown counts as busy: that keeps the thread open, and a later sweep asks again.
    hasActiveSubprocess: passOr(
      (input) => ortresd["internal.terminal.hasActiveSubprocess"](input),
      true,
    ),
    subscribe: Effect.fn("OrtresdTerminals.subscribe")(function* (listener, registerCleanup, only) {
      const events = ortresd["internal.terminal.events"](wireInput(only ?? {}));
      return yield* listen(events, listener, registerCleanup);
    }),
    subscribeMetadata: Effect.fn("OrtresdTerminals.subscribeMetadata")(function* (listener) {
      const events = ortresd["internal.terminal.metadata"]().pipe(
        // The snapshot must reach the listener before the subscription counts as there.
        Stream.flatMap((event) =>
          Stream.fromIterable<TerminalMetadataStreamEvent | null>(
            event.type === "snapshot" ? [event, null] : [event],
          ),
        ),
      );
      return yield* listen(events, listener);
    }),
  });
});

/** Without ortresd no shell runs. Cleanup of threads and projects goes on: there is nothing to end. */
const layerUnavailable = Layer.sync(TerminalManager.TerminalManager, () => {
  const refused = new TerminalsUnavailableError({
    reason: "Terminals need Ortres's Rust server, which is not running here.",
  });
  const refuse = () => Effect.fail(refused);
  const nothing = () => Effect.void;
  const notSubscribed = Effect.succeed(() => undefined);
  return TerminalManager.TerminalManager.of({
    open: refuse,
    getShell: refuse,
    attachOutputStream: () => Stream.fail(refused),
    observeOutputStream: () => Stream.fail(refused),
    write: refuse,
    resize: refuse,
    clear: refuse,
    close: nothing,
    closeOnSettle: nothing,
    closeIdle: nothing,
    hasActiveSubprocess: constant(Effect.succeed(false)),
    subscribe: constant(notSubscribed),
    subscribeMetadata: Effect.fn("OrtresdTerminals.subscribeMetadata")(function* (listener) {
      yield* listener({ type: "snapshot", terminals: [] });
      return () => undefined;
    }),
  });
});

export const layerManagerProxy = (deriveConfigMap: typeof deriveProviderInstanceConfigMap) =>
  Layer.unwrap(
    Effect.gen(function* () {
      const terminals = yield* OrtresdTerminals;
      const ortresd = yield* OrtresdInternal.OrtresdInternal;
      const { terminalLogsDir, providerStatusCacheDir, baseDir } = yield* ServerConfig.ServerConfig;
      const serverSettings = yield* ServerSettings.ServerSettingsService;
      const portDiscovery = yield* PortScanner.PortDiscovery;
      const path = yield* Path.Path;
      yield* terminals.registerProcesses({
        providerEnvironment: ({ providerInstanceId, env }) =>
          TerminalManager.resolveProviderInstanceTerminalEnvironment({
            deriveProviderInstanceConfigMap: deriveConfigMap,
            serverSettings,
            path,
            rawProviderInstanceId: providerInstanceId,
            env,
          }),
        ports: ({ threadId, terminalId, processIds }) =>
          processIds === undefined
            ? portDiscovery.unregisterTerminal({ threadId, terminalId })
            : portDiscovery.registerTerminalProcesses({ threadId, terminalId, processIds }),
      });
      const started = yield* ortresd["internal.terminal.start"]({
        logsDir: terminalLogsDir,
        managedBinaryCacheDir: providerStatusCacheDir,
        managedBinaryToolsDir: path.join(baseDir, "tools"),
      }).pipe(Effect.orDie);
      return started
        ? Layer.effect(TerminalManager.TerminalManager, makeManagerProxy)
        : layerUnavailable;
    }),
  );

export const layerManager = (deriveConfigMap: typeof deriveProviderInstanceConfigMap) =>
  Layer.unwrap(
    Effect.map(
      OrtresdInternal.OrtresdInternalConfig,
      Option.match({
        onNone: () => layerUnavailable,
        onSome: () =>
          layerManagerProxy(deriveConfigMap).pipe(
            Layer.provide(layer),
            Layer.provide(OrtresdInternal.layerFromConfig),
          ),
      }),
    ),
  );
