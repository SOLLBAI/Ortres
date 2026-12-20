import {
  SERVER_EXIT_CODE_MANAGED_POLICY,
  SERVER_EXIT_CODE_STATE_DIR_OWNED,
  DesktopBackendBootstrap,
  type DesktopBackendBootstrap as DesktopBackendBootstrapValue,
  DesktopHostControlMessage,
} from "@ortres/contracts";
import {
  DATABASE_MIGRATION_PROGRESS_MESSAGE,
  DATABASE_MIGRATIONS_FINISHED_MESSAGE,
  DATABASE_MIGRATIONS_STARTED_MESSAGE,
} from "@ortres/shared/databaseMigrationLog";
import { assert, describe, it } from "@effect/vitest";
import * as Clock from "effect/Clock";
import * as Deferred from "effect/Deferred";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as PlatformError from "effect/PlatformError";
import * as Queue from "effect/Queue";
import * as Ref from "effect/Ref";
import * as Schema from "effect/Schema";
import * as Sink from "effect/Sink";
import * as Scope from "effect/Scope";
import * as Stream from "effect/Stream";
import * as TestClock from "effect/testing/TestClock";
import { HttpClient, HttpClientRequest, HttpClientResponse } from "effect/http";
import { ChildProcess, ChildProcessSpawner } from "effect/process";

import * as DesktopBackendManager from "./DesktopBackendManager.ts";
import * as DesktopObservability from "../app/DesktopObservability.ts";
import * as DesktopHostMonitor from "../hostMonitor/DesktopHostMonitor.ts";
import * as DesktopBrowserHost from "../preview/DesktopBrowserHost.ts";
import * as DesktopWslEnvironment from "../wsl/DesktopWslEnvironment.ts";

const decodeDesktopBackendBootstrap = Schema.decodeEffect(
  Schema.fromJsonString(DesktopBackendBootstrap),
);
const encodeDesktopHostControl = Schema.encodeSync(
  Schema.fromJsonString(DesktopHostControlMessage),
);

const baseConfig: DesktopBackendManager.DesktopBackendStartConfig = {
  executablePath: "/electron",
  args: ["/server/bin.mjs", "--bootstrap-fd", "3"],
  entryPath: "/server/bin.mjs",
  cwd: "/server",
  env: { ELECTRON_RUN_AS_NODE: "1" },
  bootstrap: {
    mode: "desktop",
    noBrowser: true,
    port: 3773,
    t3Home: "/tmp/t3",
    host: "127.0.0.1",
    desktopBootstrapToken: "token",
    tailscaleServeEnabled: false,
    tailscaleServePort: 443,
    desktopHostFd: 4,
    desktopHostControlFd: 5,
  },
  bootstrapDelivery: "fd3",
  extendEnv: true,
  httpBaseUrl: new URL("http://127.0.0.1:3773"),
  captureOutput: true,
  preflightFailure: Option.none(),
};

const configWithObservability: DesktopBackendBootstrapValue = {
  ...baseConfig.bootstrap,
  tailscaleServeEnabled: true,
  desktopHostFd: 4,
};

const readyLine = encodeDesktopHostControl({ version: 1, type: "serverReady" });
const readyControlChannel: ChildProcessSpawner.ChildProcessHandle["getOutputFd"] = (fd) =>
  fd === 5 ? Stream.encodeText(Stream.make(`${readyLine}\n`)) : Stream.empty;

// WSL backends get their bootstrap on stdin and have no control channel, so readiness is polled.
const { desktopHostFd: _controlFd, ...pollingBootstrap } = baseConfig.bootstrap;
const pollingConfig: DesktopBackendManager.DesktopBackendStartConfig = {
  ...baseConfig,
  bootstrap: pollingBootstrap,
  bootstrapDelivery: "stdin",
};

function makeProcess(options?: {
  readonly stdout?: Stream.Stream<Uint8Array, PlatformError.PlatformError>;
  readonly stderr?: Stream.Stream<Uint8Array, PlatformError.PlatformError>;
  readonly exitCode?: Effect.Effect<ChildProcessSpawner.ExitCode, PlatformError.PlatformError>;
  readonly kill?: ChildProcessSpawner.ChildProcessHandle["kill"];
  readonly getOutputFd?: ChildProcessSpawner.ChildProcessHandle["getOutputFd"];
}): ChildProcessSpawner.ChildProcessHandle {
  return ChildProcessSpawner.makeHandle({
    pid: ChildProcessSpawner.ProcessId(123),
    stdout: options?.stdout ?? Stream.empty,
    stderr: options?.stderr ?? Stream.empty,
    all: Stream.merge(options?.stdout ?? Stream.empty, options?.stderr ?? Stream.empty),
    exitCode: options?.exitCode ?? Effect.succeed(ChildProcessSpawner.ExitCode(0)),
    isRunning: Effect.succeed(false),
    kill: options?.kill ?? (() => Effect.void),
    stdin: Sink.drain,
    getInputFd: () => Sink.drain,
    getOutputFd: options?.getOutputFd ?? readyControlChannel,
    unref: Effect.succeed(Effect.void),
  });
}

function responseForRequest(
  request: HttpClientRequest.HttpClientRequest,
  status: number,
): HttpClientResponse.HttpClientResponse {
  return HttpClientResponse.fromWeb(request, new Response(null, { status }));
}

function layerHttpClient(
  handler: (
    request: HttpClientRequest.HttpClientRequest,
  ) => Effect.Effect<HttpClientResponse.HttpClientResponse>,
) {
  return Layer.succeed(
    HttpClient.HttpClient,
    HttpClient.make((request) => handler(request)),
  );
}

const layerHealthyHttpClient = layerHttpClient((request) =>
  Effect.succeed(responseForRequest(request, 200)),
);

function decodeBootstrap(raw: string) {
  return decodeDesktopBackendBootstrap(raw);
}

interface MakeInstanceInput {
  readonly spawnerLayer: Layer.Layer<ChildProcessSpawner.ChildProcessSpawner>;
  readonly httpClientLayer?: Layer.Layer<HttpClient.HttpClient>;
  readonly backendOutputLog?: Partial<DesktopObservability.DesktopBackendOutputLogShape>;
  readonly onReady?: Effect.Effect<void>;
  readonly onShutdown?: Effect.Effect<void>;
  readonly onStateDirOwned?: Effect.Effect<void>;
  readonly onStartupFailure?: (
    failure: DesktopBackendManager.BackendStartupFailure,
  ) => Effect.Effect<void>;
  readonly onPreflightFailed?: (
    failure: DesktopBackendManager.PreflightFailure,
  ) => Effect.Effect<boolean>;
  readonly config?: DesktopBackendManager.DesktopBackendStartConfig;
  readonly configResolve?: Effect.Effect<
    DesktopBackendManager.DesktopBackendStartConfig,
    PlatformError.PlatformError
  >;
  readonly desktopHostStream?: Stream.Stream<Uint8Array>;
  readonly desktopHostMonitor?: Partial<DesktopHostMonitor.DesktopHostMonitor["Service"]>;
  readonly pruneRuntimes?: (distro: string | null, runtimeId: string) => Effect.Effect<void>;
}

function makeTestInstance(input: MakeInstanceInput) {
  const stubLog: DesktopObservability.DesktopBackendOutputLogShape = {
    beginSession: () => Effect.void,
    writeOutputChunk: () => Effect.void,
    persistFailureSnapshot: () => Effect.void,
    persistFailure: () => Effect.void,
    discardSession: Effect.void,
    ...input.backendOutputLog,
  };
  const layerServices = Layer.mergeAll(
    FileSystem.layerNoop({
      exists: () => Effect.succeed(true),
    }),
    input.spawnerLayer,
    input.httpClientLayer ?? layerHealthyHttpClient,
    Layer.succeed(DesktopObservability.DesktopBackendOutputLogFactory, {
      forInstance: () => Effect.succeed(stubLog),
    } satisfies DesktopObservability.DesktopBackendOutputLogFactory["Service"]),
    Layer.succeed(DesktopHostMonitor.DesktopHostMonitor, {
      latest: Effect.succeedNone,
      changes: Stream.empty,
      latestMemoryPressure: Effect.succeedNone,
      memoryPressure: Stream.empty,
      encoded: input.desktopHostStream ?? Stream.empty,
      handleControlForSource: () => Effect.void,
      removeControlSource: () => Effect.void,
      publishUpdateReport: () => Effect.void,
      updateRequests: Stream.empty,
      updateCommits: Stream.empty,
      updateCancellations: Stream.empty,
      ...input.desktopHostMonitor,
    }),
    DesktopBrowserHost.layer,
    DesktopWslEnvironment.layerTest(
      input.pruneRuntimes === undefined ? {} : { pruneRuntimes: input.pruneRuntimes },
    ),
  );

  const instance = DesktopBackendManager.makeBackendInstance({
    id: DesktopBackendManager.PRIMARY_INSTANCE_ID,
    label: Effect.succeed("Windows"),
    configResolve: input.configResolve ?? Effect.succeed(input.config ?? baseConfig),
    ...(input.onReady ? { onReady: () => input.onReady! } : {}),
    ...(input.onShutdown ? { onShutdown: () => input.onShutdown! } : {}),
    ...(input.onStateDirOwned ? { onStateDirOwned: () => input.onStateDirOwned! } : {}),
    ...(input.onPreflightFailed ? { onPreflightFailed: input.onPreflightFailed } : {}),
    ...(input.onStartupFailure ? { onStartupFailure: input.onStartupFailure } : {}),
  });

  return instance.pipe(Effect.provide(layerServices));
}

describe("DesktopBackendManager", () => {
  it.effect("notifies readiness waiters on HTTP readiness and stop without clock advancement", () =>
    Effect.gen(function* () {
      const probe = yield* Deferred.make<void>();
      const ready = yield* Deferred.make<void>();
      const exit = yield* Deferred.make<ChildProcessSpawner.ExitCode>();
      const instance = yield* makeTestInstance({
        config: pollingConfig,
        spawnerLayer: Layer.succeed(
          ChildProcessSpawner.ChildProcessSpawner,
          ChildProcessSpawner.make(() =>
            Effect.acquireRelease(
              Effect.succeed(
                makeProcess({
                  exitCode: Deferred.await(exit),
                  kill: () =>
                    Deferred.succeed(exit, ChildProcessSpawner.ExitCode(0)).pipe(Effect.asVoid),
                }),
              ),
              () => Deferred.succeed(exit, ChildProcessSpawner.ExitCode(0)),
            ),
          ),
        ),
        httpClientLayer: Layer.succeed(
          HttpClient.HttpClient,
          HttpClient.make((request) =>
            Deferred.succeed(probe, undefined).pipe(
              Effect.andThen(Deferred.await(ready)),
              Effect.as(HttpClientResponse.fromWeb(request, new Response("{}"))),
            ),
          ),
        ),
      });
      yield* instance.start;
      yield* Deferred.await(probe);
      const waiter = yield* instance.waitForReady(Duration.seconds(15)).pipe(Effect.forkChild);
      yield* Deferred.succeed(ready, undefined);
      assert.isTrue(yield* Fiber.join(waiter));
      yield* instance.stop();
      assert.isFalse(yield* instance.waitForReady(Duration.seconds(15)));
    }),
  );

  it.effect("a polled backend is ready only once its listener answers as this launch", () =>
    Effect.gen(function* () {
      const answersAsLaunch = yield* Ref.make(false);
      const probedUrls = yield* Ref.make<ReadonlyArray<string>>([]);
      const ready = yield* Deferred.make<void>();
      const exit = yield* Deferred.make<ChildProcessSpawner.ExitCode>();
      const instance = yield* makeTestInstance({
        config: {
          ...pollingConfig,
          readinessProbe: Effect.succeed({
            path: "/launch-proof?challenge=abc",
            accept: (body: string) => Effect.succeed(body === "proof-for-abc"),
          }),
        },
        onReady: Deferred.succeed(ready, undefined).pipe(Effect.asVoid),
        spawnerLayer: Layer.succeed(
          ChildProcessSpawner.ChildProcessSpawner,
          ChildProcessSpawner.make(() =>
            Effect.acquireRelease(
              Effect.succeed(makeProcess({ exitCode: Deferred.await(exit) })),
              () => Deferred.succeed(exit, ChildProcessSpawner.ExitCode(0)),
            ),
          ),
        ),
        httpClientLayer: layerHttpClient((request) =>
          Ref.update(probedUrls, (urls) => [...urls, request.url]).pipe(
            Effect.andThen(Ref.get(answersAsLaunch)),
            Effect.map((asLaunch) =>
              HttpClientResponse.fromWeb(
                request,
                new Response(asLaunch ? "proof-for-abc" : "{}", { status: 200 }),
              ),
            ),
          ),
        ),
      });
      yield* instance.start;
      yield* TestClock.adjust(Duration.seconds(5));

      assert.isFalse(yield* Deferred.isDone(ready));
      assert.isFalse((yield* instance.snapshot).ready);
      assert.deepStrictEqual(
        [...new Set(yield* Ref.get(probedUrls))],
        ["http://127.0.0.1:3773/launch-proof?challenge=abc"],
      );

      yield* Ref.set(answersAsLaunch, true);
      yield* TestClock.adjust(Duration.seconds(1));

      assert.isTrue(yield* Deferred.isDone(ready));
      yield* instance.stop();
    }),
  );

  it.effect("notices a WSL backend soon after it listens despite slow refused connects", () =>
    Effect.gen(function* () {
      const ready = yield* Deferred.make<void>();
      const exit = yield* Deferred.make<ChildProcessSpawner.ExitCode>();
      const instance = yield* makeTestInstance({
        config: { ...pollingConfig, httpBaseUrl: new URL("http://172.20.84.98:3773") },
        onReady: Deferred.succeed(ready, undefined).pipe(Effect.asVoid),
        spawnerLayer: Layer.succeed(
          ChildProcessSpawner.ChildProcessSpawner,
          ChildProcessSpawner.make(() =>
            Effect.acquireRelease(
              Effect.succeed(makeProcess({ exitCode: Deferred.await(exit) })),
              () => Deferred.succeed(exit, ChildProcessSpawner.ExitCode(0)),
            ),
          ),
        ),
        // Before the server listens at 300 ms, each refused connect takes a second to fail.
        httpClientLayer: layerHttpClient((request) =>
          Clock.currentTimeMillis.pipe(
            Effect.flatMap((now) =>
              now < 300
                ? Effect.sleep(Duration.seconds(1)).pipe(
                    Effect.as(responseForRequest(request, 503)),
                  )
                : Effect.succeed(responseForRequest(request, 200)),
            ),
          ),
        ),
      });
      yield* instance.start;
      yield* TestClock.adjust(Duration.millis(600));

      assert.isTrue(yield* Deferred.isDone(ready));
      yield* instance.stop();
    }),
  );

  it.effect("spawns the backend with fd3 bootstrap and fd4 host channel", () =>
    Effect.gen(function* () {
      let spawnedCommand: ChildProcess.Command | undefined;
      let bootstrapJson = "";
      let hostChannelJson = "";
      let readyCount = 0;
      const ready = yield* Deferred.make<void>();
      const exited = yield* Queue.unbounded<void>();

      const layerSpawner = Layer.succeed(
        ChildProcessSpawner.ChildProcessSpawner,
        ChildProcessSpawner.make((command) =>
          Effect.gen(function* () {
            spawnedCommand = command;
            if (command._tag === "StandardCommand") {
              const fd3 = command.options.additionalFds?.fd3;
              if (fd3?.type === "input" && fd3.stream) {
                bootstrapJson = yield* fd3.stream.pipe(Stream.decodeText(), Stream.mkString);
              }
              const fd4 = command.options.additionalFds?.fd4;
              if (fd4?.type === "input" && fd4.stream) {
                hostChannelJson = yield* fd4.stream.pipe(Stream.decodeText(), Stream.mkString);
              }
            }

            return makeProcess({
              exitCode: Deferred.await(ready).pipe(Effect.as(ChildProcessSpawner.ExitCode(0))),
            });
          }),
        ),
      );

      const instance = yield* makeTestInstance({
        config: {
          ...baseConfig,
          bootstrap: configWithObservability,
        },
        spawnerLayer: layerSpawner,
        desktopHostStream: Stream.encodeText(
          Stream.make('{"version":1,"type":"desktopHostHello","electronPid":123}\n'),
        ),
        onReady: Effect.sync(() => {
          readyCount += 1;
        }).pipe(Effect.andThen(Deferred.succeed(ready, void 0)), Effect.asVoid),
        backendOutputLog: {
          persistFailure: () => Queue.offer(exited, void 0).pipe(Effect.asVoid),
        },
      });

      yield* instance.start;
      yield* Queue.take(exited);

      assert.equal(readyCount, 1);
      assert.isDefined(spawnedCommand);
      if (spawnedCommand._tag !== "StandardCommand") {
        throw new Error("Expected backend to spawn a standard command.");
      }

      assert.equal(spawnedCommand.command, "/electron");
      assert.deepEqual(spawnedCommand.args, ["/server/bin.mjs", "--bootstrap-fd", "3"]);
      assert.equal(spawnedCommand.options.cwd, "/server");
      assert.equal(spawnedCommand.options.extendEnv, true);
      assert.equal(spawnedCommand.options.stdout, "pipe");
      assert.equal(spawnedCommand.options.stderr, "pipe");
      assert.equal(spawnedCommand.options.killSignal, "SIGTERM");
      assert.isDefined(spawnedCommand.options.forceKillAfter);
      assert.equal(spawnedCommand.options.additionalFds?.fd4?.type, "input");
      assert.equal(spawnedCommand.options.additionalFds?.fd5?.type, "output");
      assert.equal(
        Duration.toMillis(Duration.fromInputUnsafe(spawnedCommand.options.forceKillAfter)),
        5_000,
      );

      assert.deepEqual(yield* decodeBootstrap(bootstrapJson), configWithObservability);
      assert.equal(hostChannelJson, '{"version":1,"type":"desktopHostHello","electronPid":123}\n');
    }),
  );

  it.effect("delivers fd3 bootstrap while ownership recording is pending", () =>
    Effect.gen(function* () {
      const recording = yield* Deferred.make<void>();
      const finishRecording = yield* Deferred.make<void>();
      const receivedBootstrap = yield* Deferred.make<Option.Option<string>>();
      const exitObserved = yield* Deferred.make<void>();
      const childExit = yield* Deferred.make<ChildProcessSpawner.ExitCode>();
      const forgotten = yield* Ref.make(false);
      const layerSpawner = Layer.succeed(
        ChildProcessSpawner.ChildProcessSpawner,
        ChildProcessSpawner.make(
          Effect.fnUntraced(function* (command) {
            if (!ChildProcess.isStandardCommand(command)) {
              return yield* Effect.die("Expected a standard local backend command");
            }
            const fd = command.options.additionalFds?.fd3;
            if (fd?.type !== "input" || fd.stream === undefined) {
              return yield* Effect.die("Expected a bootstrap stream on fd 3");
            }
            yield* fd.stream.pipe(
              Stream.decodeText(),
              Stream.mkString,
              Effect.timeoutOption(Duration.seconds(1)),
              Effect.flatMap((payload) => Deferred.succeed(receivedBootstrap, payload)),
              Effect.forkScoped,
            );
            return makeProcess({ exitCode: Deferred.await(childExit) });
          }),
        ),
      );
      const run = yield* DesktopBackendManager.runBackendProcess({
        ...baseConfig,
        desktopHostStream: Stream.empty,
        onExitObserved: () => Deferred.succeed(exitObserved, undefined).pipe(Effect.asVoid),
        trackProcess: () =>
          Deferred.succeed(recording, undefined).pipe(
            Effect.andThen(Deferred.await(finishRecording)),
            Effect.as(Ref.set(forgotten, true)),
          ),
      }).pipe(Effect.provide(Layer.merge(layerSpawner, layerHealthyHttpClient)), Effect.forkChild);

      yield* Deferred.await(recording);
      yield* TestClock.adjust(Duration.seconds(2));
      const payload = yield* Deferred.await(receivedBootstrap);
      assert.isTrue(Option.isSome(payload), "desktop bootstrap missed the reader deadline");
      assert.deepEqual(yield* decodeBootstrap(Option.getOrThrow(payload)), baseConfig.bootstrap);
      yield* Deferred.succeed(childExit, ChildProcessSpawner.ExitCode(0));
      yield* Deferred.await(exitObserved);
      assert.isFalse(yield* Ref.get(forgotten));
      yield* Deferred.succeed(finishRecording, undefined);
      yield* Fiber.join(run);
      assert.isTrue(yield* Ref.get(forgotten));
    }),
  );

  it.effect("reports a SIGKILL exit without an exit code", () =>
    Effect.gen(function* () {
      const exitCause = PlatformError.systemError({
        _tag: "Unknown",
        module: "ChildProcess",
        method: "exitCode",
        cause: new Error("Process interrupted due to receipt of signal: 'SIGKILL'"),
      });
      const layerSpawner = Layer.succeed(
        ChildProcessSpawner.ChildProcessSpawner,
        ChildProcessSpawner.make(() =>
          Effect.succeed(makeProcess({ exitCode: Effect.fail(exitCause) })),
        ),
      );

      const exit = yield* DesktopBackendManager.runBackendProcess({
        ...baseConfig,
        desktopHostStream: Stream.empty,
      }).pipe(Effect.scoped, Effect.provide(Layer.merge(layerSpawner, layerHealthyHttpClient)));

      assert.deepEqual(exit, { code: Option.none(), reason: "killed by SIGKILL" });
    }),
  );

  it.effect("reports child exit before waiting for trailing output to drain", () =>
    Effect.gen(function* () {
      const exitObserved = yield* Deferred.make<void>();
      const finishOutputDrain = yield* Deferred.make<void>();
      const layerSpawner = Layer.succeed(
        ChildProcessSpawner.ChildProcessSpawner,
        ChildProcessSpawner.make(() =>
          Effect.succeed(
            makeProcess({
              stdout: Stream.fromEffect(
                Deferred.await(finishOutputDrain).pipe(
                  Effect.as(new TextEncoder().encode("trailing output\n")),
                ),
              ),
              exitCode: Effect.succeed(ChildProcessSpawner.ExitCode(1)),
            }),
          ),
        ),
      );

      const runFiber = yield* DesktopBackendManager.runBackendProcess({
        ...baseConfig,
        desktopHostStream: Stream.empty,
        onExitObserved: () => Deferred.succeed(exitObserved, void 0).pipe(Effect.asVoid),
      }).pipe(Effect.provide(Layer.merge(layerSpawner, layerHealthyHttpClient)), Effect.forkChild);

      yield* Deferred.await(exitObserved);
      assert.isUndefined(runFiber.pollUnsafe());

      yield* Deferred.succeed(finishOutputDrain, void 0);
      assert.equal((yield* Fiber.join(runFiber)).code.pipe(Option.getOrUndefined), 1);
    }),
  );

  it.effect("a backend with a control channel is ready only once it says so there", () =>
    Effect.gen(function* () {
      const announce = yield* Deferred.make<void>();
      const exit = yield* Deferred.make<ChildProcessSpawner.ExitCode>();
      const instance = yield* makeTestInstance({
        spawnerLayer: Layer.succeed(
          ChildProcessSpawner.ChildProcessSpawner,
          ChildProcessSpawner.make(() =>
            Effect.succeed(
              makeProcess({
                getOutputFd: (fd) =>
                  fd === 5
                    ? Stream.fromEffect(Deferred.await(announce)).pipe(
                        Stream.flatMap(() => readyControlChannel(fd)),
                      )
                    : Stream.empty,
                exitCode: Deferred.await(exit),
                kill: () =>
                  Deferred.succeed(exit, ChildProcessSpawner.ExitCode(0)).pipe(Effect.asVoid),
              }),
            ),
          ),
        ),
        // An HTTP answer on the port is not the backend's own ready signal.
        httpClientLayer: layerHealthyHttpClient,
      });

      yield* instance.start;
      const early = yield* instance.waitForReady(Duration.seconds(15)).pipe(Effect.forkChild);
      yield* TestClock.adjust(Duration.seconds(15));
      assert.isFalse(yield* Fiber.join(early));

      yield* Deferred.succeed(announce, undefined);
      assert.isTrue(yield* instance.waitForReady(Duration.seconds(15)));
    }).pipe(Effect.scoped),
  );

  it.effect("continues routing desktop host channel control messages after an invalid line", () =>
    Effect.gen(function* () {
      const handled = yield* Deferred.make<boolean>();
      const controlMessage = encodeDesktopHostControl({
        version: 1,
        type: "setDiagnosticsDemand",
        enabled: true,
      });
      const layerSpawner = Layer.succeed(
        ChildProcessSpawner.ChildProcessSpawner,
        ChildProcessSpawner.make(() =>
          Effect.succeed(
            makeProcess({
              getOutputFd: (fd) =>
                fd === 5
                  ? Stream.encodeText(Stream.make(`not-json\n${controlMessage}\n`))
                  : Stream.empty,
              exitCode: Deferred.await(handled).pipe(Effect.as(ChildProcessSpawner.ExitCode(0))),
            }),
          ),
        ),
      );
      const instance = yield* makeTestInstance({
        spawnerLayer: layerSpawner,
        desktopHostMonitor: {
          handleControlForSource: (_sourceId, message) =>
            message.type === "setDiagnosticsDemand"
              ? Deferred.succeed(handled, message.enabled).pipe(Effect.asVoid)
              : Effect.void,
        },
      });

      yield* instance.start;
      assert.isTrue(yield* Deferred.await(handled));
    }),
  );

  it.effect("stops the scoped process with output still pending", () =>
    Effect.gen(function* () {
      let startCount = 0;
      let closedCount = 0;
      const closed = yield* Deferred.make<void>();
      const teardownStarted = yield* Deferred.make<void>();
      const finishTeardown = yield* Deferred.make<void>();
      const startedPids = yield* Queue.unbounded<number>();
      const ready = yield* Deferred.make<void>();
      const backendReadyFlag = yield* Ref.make(false);
      let shutdownCount = 0;
      let persistedFailureCount = 0;
      let discardedSessionCount = 0;
      let removedControlSources = 0;

      const layerSpawner = Layer.succeed(
        ChildProcessSpawner.ChildProcessSpawner,
        ChildProcessSpawner.make(() =>
          Effect.gen(function* () {
            const scope = yield* Scope.Scope;
            startCount += 1;
            yield* Queue.offer(startedPids, 123);
            const close = Deferred.succeed(teardownStarted, undefined).pipe(
              Effect.andThen(Deferred.await(finishTeardown)),
              Effect.andThen(
                Effect.sync(() => {
                  closedCount += 1;
                }),
              ),
              Effect.andThen(Deferred.succeed(closed, void 0)),
              Effect.asVoid,
            );

            yield* Scope.addFinalizer(scope, close);

            return makeProcess({
              stdout: Stream.never,
              exitCode: Deferred.await(closed).pipe(Effect.as(ChildProcessSpawner.ExitCode(0))),
              kill: () => close,
            });
          }),
        ),
      );

      const instance = yield* makeTestInstance({
        spawnerLayer: layerSpawner,
        onReady: Ref.set(backendReadyFlag, true).pipe(
          Effect.andThen(Deferred.succeed(ready, void 0)),
          Effect.asVoid,
        ),
        onShutdown: Ref.set(backendReadyFlag, false).pipe(
          Effect.andThen(
            Effect.sync(() => {
              shutdownCount += 1;
            }),
          ),
        ),
        backendOutputLog: {
          persistFailure: () =>
            Effect.sync(() => {
              persistedFailureCount += 1;
            }),
          discardSession: Effect.sync(() => {
            discardedSessionCount += 1;
          }),
        },
        desktopHostMonitor: {
          removeControlSource: () =>
            Effect.sync(() => {
              removedControlSources += 1;
            }),
        },
      });
      assert.isTrue(Option.isNone(yield* instance.currentConfig));

      yield* instance.start;
      assert.equal(yield* Queue.take(startedPids), 123);
      yield* Deferred.await(ready);
      assert.isTrue(yield* Ref.get(backendReadyFlag));
      assert.deepEqual(yield* instance.currentConfig, Option.some(baseConfig));

      const runningSnapshot = yield* instance.snapshot;
      assert.equal(runningSnapshot.ready, true);
      assert.deepEqual(runningSnapshot.activePid, Option.some(123));

      const stopFiber = yield* instance.stop().pipe(Effect.forkChild);
      yield* Deferred.await(teardownStarted).pipe(Effect.timeout("1 second"));
      assert.isFalse(yield* Ref.get(backendReadyFlag));
      assert.equal(shutdownCount, 1);
      yield* Deferred.succeed(finishTeardown, undefined);
      yield* Fiber.join(stopFiber).pipe(Effect.timeout("1 second"));
      assert.equal(startCount, 1);
      assert.equal(closedCount, 1);
      assert.equal(persistedFailureCount, 0);
      assert.equal(discardedSessionCount, 1);
      assert.equal(removedControlSources, 1);

      const stoppedSnapshot = yield* instance.snapshot;
      assert.isFalse(yield* Ref.get(backendReadyFlag));
      assert.equal(shutdownCount, 1);
      assert.equal(stoppedSnapshot.desiredRunning, false);
      assert.equal(stoppedSnapshot.ready, false);
      assert.equal(Option.isNone(stoppedSnapshot.activePid), true);
    }),
  );

  it.effect("restarts when start is requested during stop teardown", () =>
    Effect.gen(function* () {
      const starts = yield* Queue.unbounded<number>();
      const teardownStarted = yield* Deferred.make<void>();
      const finishTeardown = yield* Deferred.make<void>();
      let startCount = 0;

      const layerSpawner = Layer.succeed(
        ChildProcessSpawner.ChildProcessSpawner,
        ChildProcessSpawner.make(() =>
          Effect.gen(function* () {
            const scope = yield* Scope.Scope;
            const closed = yield* Deferred.make<void>();
            startCount += 1;
            yield* Queue.offer(starts, startCount);
            if (startCount === 1) {
              yield* Scope.addFinalizer(
                scope,
                Deferred.succeed(teardownStarted, undefined).pipe(
                  Effect.andThen(Deferred.await(finishTeardown)),
                  Effect.andThen(Deferred.succeed(closed, undefined)),
                  Effect.asVoid,
                ),
              );
            } else {
              yield* Scope.addFinalizer(
                scope,
                Deferred.succeed(closed, undefined).pipe(Effect.asVoid),
              );
            }
            return makeProcess({
              exitCode: Deferred.await(closed).pipe(Effect.as(ChildProcessSpawner.ExitCode(0))),
            });
          }),
        ),
      );

      const instance = yield* makeTestInstance({
        spawnerLayer: layerSpawner,
        httpClientLayer: layerHttpClient(() => Effect.never),
      });

      yield* instance.start;
      assert.equal(yield* Queue.take(starts), 1);

      const stopFiber = yield* instance.stop().pipe(Effect.forkChild);
      yield* Deferred.await(teardownStarted).pipe(Effect.timeout("1 second"));
      yield* instance.start;
      assert.equal((yield* instance.snapshot).desiredRunning, true);

      yield* Deferred.succeed(finishTeardown, undefined);
      yield* Fiber.join(stopFiber).pipe(Effect.timeout("1 second"));
      yield* TestClock.adjust(Duration.millis(500));

      assert.equal(yield* Queue.take(starts).pipe(Effect.timeout("1 second")), 2);
      const restarted = yield* instance.snapshot;
      assert.equal(restarted.desiredRunning, true);
      assert.deepEqual(restarted.activePid, Option.some(123));
    }).pipe(Effect.provide(TestClock.layer())),
  );

  it.effect("reports state-directory ownership once without scheduling another backend", () =>
    Effect.gen(function* () {
      let startCount = 0;
      const refused = yield* Deferred.make<void>();
      const instance = yield* makeTestInstance({
        spawnerLayer: Layer.succeed(
          ChildProcessSpawner.ChildProcessSpawner,
          ChildProcessSpawner.make(() =>
            Effect.sync(() => {
              startCount += 1;
              return makeProcess({
                exitCode: Effect.succeed(
                  ChildProcessSpawner.ExitCode(SERVER_EXIT_CODE_STATE_DIR_OWNED),
                ),
              });
            }),
          ),
        ),
        httpClientLayer: layerHttpClient(() => Effect.never),
        onStateDirOwned: Deferred.succeed(refused, undefined).pipe(Effect.asVoid),
      });
      yield* instance.start;
      yield* Deferred.await(refused);
      const snapshot = yield* instance.snapshot;
      assert.isFalse(snapshot.desiredRunning);
      assert.isFalse(snapshot.restartScheduled);
      yield* TestClock.adjust(Duration.minutes(1));
      assert.equal(startCount, 1);
    }).pipe(Effect.provide(TestClock.layer())),
  );

  // A policy refusal is reported on the first exit, since retrying cannot fix it.
  it.effect.each([
    { code: 1, exits: 3, managedPolicy: false },
    { code: SERVER_EXIT_CODE_MANAGED_POLICY, exits: 1, managedPolicy: true },
  ])(
    "reports exit $code with the server output after $exits exits",
    ({ code, exits, managedPolicy }) =>
      Effect.gen(function* () {
        const message = "Error: Cannot find module 'zod/v4' in /Users/René";
        let exitCount = 0;
        const firstExit = yield* Deferred.make<void>();
        const reports = yield* Queue.unbounded<{
          readonly exitCount: number;
          readonly failure: DesktopBackendManager.BackendStartupFailure;
        }>();
        const instance = yield* makeTestInstance({
          spawnerLayer: Layer.succeed(
            ChildProcessSpawner.ChildProcessSpawner,
            ChildProcessSpawner.make(() =>
              Effect.succeed(
                makeProcess({
                  // "é" split across chunks must not decode as U+FFFD, and the 4,000-char cut
                  // lands inside the emoji's surrogate pair.
                  stderr: Stream.make(
                    new TextEncoder().encode(
                      `😀${"x".repeat(3_999 - message.length)}${message.slice(0, -1)}`,
                    ),
                    new Uint8Array([0xc3]),
                    new Uint8Array([0xa9]),
                  ),
                  exitCode: Effect.succeed(ChildProcessSpawner.ExitCode(code)),
                }),
              ),
            ),
          ),
          httpClientLayer: layerHttpClient(() => Effect.never),
          backendOutputLog: {
            persistFailure: () => {
              exitCount += 1;
              return Deferred.succeed(firstExit, undefined).pipe(Effect.asVoid);
            },
          },
          onStartupFailure: (failure) =>
            Queue.offer(reports, { exitCount, failure }).pipe(Effect.asVoid),
        });
        yield* instance.start;
        yield* Deferred.await(firstExit);
        yield* TestClock.adjust(Duration.minutes(1));
        const { exitCount: exitsWhenReported, failure } = yield* Queue.take(reports);
        assert.equal(exitsWhenReported, exits);
        assert.equal(failure.reason, `The server could not start (code=${code}).`);
        assert.equal(failure.managedPolicy, managedPolicy);
        assert.isTrue(failure.output.endsWith(message));
        assert.isTrue(failure.output.isWellFormed());
      }).pipe(Effect.provide(TestClock.layer())),
  );

  it.effect("waits out a slow startup and reports one that never becomes ready", () =>
    Effect.gen(function* () {
      const reports = yield* Queue.unbounded<DesktopBackendManager.BackendStartupFailure>();
      const startInstance = (status: Ref.Ref<number>, onReady?: Effect.Effect<void>, stdout = "") =>
        makeTestInstance({
          config: pollingConfig,
          spawnerLayer: Layer.succeed(
            ChildProcessSpawner.ChildProcessSpawner,
            ChildProcessSpawner.make(() =>
              Effect.succeed(
                makeProcess({
                  exitCode: Effect.never,
                  stdout: Stream.make(new TextEncoder().encode(stdout)),
                }),
              ),
            ),
          ),
          httpClientLayer: layerHttpClient((request) =>
            Ref.get(status).pipe(Effect.map((code) => responseForRequest(request, code))),
          ),
          onStartupFailure: (failure) => Queue.offer(reports, failure).pipe(Effect.asVoid),
          ...(onReady ? { onReady } : {}),
        }).pipe(Effect.tap((instance) => instance.start));

      const slowStatus = yield* Ref.make(503);
      const ready = yield* Deferred.make<void>();
      yield* startInstance(slowStatus, Deferred.succeed(ready, undefined).pipe(Effect.asVoid));
      yield* TestClock.adjust(Duration.seconds(66));
      yield* Ref.set(slowStatus, 200);
      yield* TestClock.adjust(Duration.millis(100));
      yield* Deferred.await(ready);
      assert.isTrue(Option.isNone(yield* Queue.poll(reports)));

      const migratingStatus = yield* Ref.make(503);
      const migrated = yield* Deferred.make<void>();
      yield* startInstance(
        migratingStatus,
        Deferred.succeed(migrated, undefined).pipe(Effect.asVoid),
        // Enough progress lines that the start line scrolls out of the output tail.
        `INFO ${DATABASE_MIGRATIONS_STARTED_MESSAGE}\n` +
          Array.from(
            { length: 80 },
            (_, index) =>
              `INFO ${DATABASE_MIGRATION_PROGRESS_MESSAGE} migration=${index}_Migration progress="${index + 1} of 80"\n`,
          ).join(""),
      );
      yield* TestClock.adjust(Duration.minutes(10));
      assert.isTrue(Option.isNone(yield* Queue.poll(reports)));
      yield* Ref.set(migratingStatus, 200);
      yield* TestClock.adjust(Duration.millis(100));
      yield* Deferred.await(migrated);

      yield* startInstance(
        yield* Ref.make(503),
        undefined,
        `${DATABASE_MIGRATIONS_STARTED_MESSAGE}\n${DATABASE_MIGRATIONS_FINISHED_MESSAGE}\n`,
      );
      yield* TestClock.adjust(Duration.seconds(179));
      assert.isTrue(Option.isNone(yield* Queue.poll(reports)));
      yield* TestClock.adjust(Duration.seconds(1));
      const failure = yield* Queue.take(reports);
      assert.equal(failure.reason, "The server started but did not become ready in time.");
    }).pipe(Effect.provide(TestClock.layer())),
  );

  it.effect("the quit stop keeps waiting for a backend that outlasts its deadline", () =>
    Effect.gen(function* () {
      const spawned = yield* Deferred.make<void>();
      const teardownStarted = yield* Deferred.make<void>();
      const teardownFinished = yield* Deferred.make<void>();
      const instance = yield* makeTestInstance({
        spawnerLayer: Layer.succeed(
          ChildProcessSpawner.ChildProcessSpawner,
          ChildProcessSpawner.make(() =>
            Effect.gen(function* () {
              const scope = yield* Scope.Scope;
              yield* Deferred.succeed(spawned, undefined);
              yield* Scope.addFinalizer(
                scope,
                Deferred.succeed(teardownStarted, undefined).pipe(
                  Effect.andThen(Effect.sleep(Duration.seconds(10))),
                  Effect.andThen(Deferred.succeed(teardownFinished, undefined)),
                  Effect.asVoid,
                ),
              );
              return makeProcess({
                exitCode: Deferred.await(teardownFinished).pipe(
                  Effect.as(ChildProcessSpawner.ExitCode(0)),
                ),
              });
            }),
          ),
        ),
        httpClientLayer: layerHttpClient(() => Effect.never),
      });
      yield* instance.start;
      yield* Deferred.await(spawned);

      // App quit and the updater stop every backend with this deadline.
      const quitDone = yield* Deferred.make<void>();
      const quitFiber = yield* instance
        .stop({ timeout: DesktopBackendManager.BACKEND_QUIT_STOP_TIMEOUT })
        .pipe(Effect.andThen(Deferred.succeed(quitDone, undefined)), Effect.forkChild);

      yield* Deferred.await(teardownStarted);
      // Past the quit deadline, quit must still wait for the backend to exit.
      yield* TestClock.adjust(Duration.seconds(9));
      assert.isFalse(yield* Deferred.isDone(quitDone));

      yield* TestClock.adjust(Duration.seconds(1));
      yield* Fiber.join(quitFiber);
      assert.isTrue(yield* Deferred.isDone(teardownFinished));
    }).pipe(Effect.provide(TestClock.layer())),
  );

  it.effect("an ortresd failure restarts the backend as Node alone", () =>
    Effect.gen(function* () {
      const fellBack = yield* Ref.make<ReadonlyArray<string>>([]);
      const ortresdExit = yield* Deferred.make<ChildProcessSpawner.ExitCode>();
      const nodeExits = yield* Ref.make<
        ReadonlyArray<Deferred.Deferred<ChildProcessSpawner.ExitCode>>
      >([]);
      const spawned = yield* Ref.make<ReadonlyArray<ChildProcess.StandardCommand>>([]);
      const attachLine = `ORTRESD_ATTACH {"internalPort":41001,"ortresdUrl":"ws://127.0.0.1:41002/internal","secret":"${"cd".repeat(32)}"}\n`;
      const instance = yield* makeTestInstance({
        configResolve: Ref.get(fellBack).pipe(
          Effect.map((reasons) =>
            reasons.length > 0
              ? baseConfig
              : {
                  ...baseConfig,
                  ortresd: {
                    binaryPath: "/ortresd",
                    onFallback: (reason) => Ref.update(fellBack, (all) => [...all, reason]),
                  },
                },
          ),
        ),
        spawnerLayer: Layer.succeed(
          ChildProcessSpawner.ChildProcessSpawner,
          ChildProcessSpawner.make(
            Effect.fnUntraced(function* (command) {
              if (!ChildProcess.isStandardCommand(command)) {
                return yield* Effect.die("expected a standard command");
              }
              yield* Ref.update(spawned, (all) => [...all, command]);
              if (command.command === "/ortresd") {
                return makeProcess({
                  stdout: Stream.encodeText(Stream.make(attachLine)),
                  exitCode: Deferred.await(ortresdExit),
                  kill: () =>
                    Deferred.succeed(ortresdExit, ChildProcessSpawner.ExitCode(143)).pipe(
                      Effect.asVoid,
                    ),
                  getOutputFd: () => Stream.empty,
                });
              }
              const exit = yield* Deferred.make<ChildProcessSpawner.ExitCode>();
              const nodeRuns = yield* Ref.updateAndGet(nodeExits, (all) => [...all, exit]);
              // Closing the run's scope stops the process, as the real spawner does.
              yield* Effect.addFinalizer(() =>
                Deferred.succeed(exit, ChildProcessSpawner.ExitCode(0)),
              );
              return makeProcess({
                exitCode: Deferred.await(exit),
                kill: () =>
                  Deferred.succeed(exit, ChildProcessSpawner.ExitCode(143)).pipe(Effect.asVoid),
                // The first Node never reports ready: ortresd fails before that.
                getOutputFd: nodeRuns.length > 1 ? readyControlChannel : () => Stream.empty,
              });
            }),
          ),
        ),
      });

      const settle = Effect.forEach(Array.from({ length: 50 }), () => Effect.yieldNow, {
        discard: true,
      });
      yield* instance.start;
      yield* settle;
      // ortresd cannot bind the public port.
      yield* Deferred.succeed(ortresdExit, ChildProcessSpawner.ExitCode(66));
      for (let step = 0; step < 10; step += 1) {
        yield* settle;
        yield* TestClock.adjust(Duration.millis(200));
      }
      assert.isTrue((yield* instance.snapshot).ready);

      assert.deepEqual(yield* Ref.get(fellBack), ["exit-bind"]);
      const commands = yield* Ref.get(spawned);
      assert.deepEqual(
        commands.map((command) => command.command),
        ["/ortresd", "/electron", "/electron"],
      );
      assert.equal(commands[1]!.options.env?.ORTRES_SIDECAR_PORT, "41001");
      assert.strictEqual(commands[2]!.options.env, baseConfig.env);
      const [firstNode] = yield* Ref.get(nodeExits);
      assert.equal(yield* Deferred.await(firstNode!), 143);
      yield* instance.stop();
    }),
  );

  /** A fake ortresd + Node pair behind an instance, restartable any number of times. */
  const makePairHarness = Effect.fnUntraced(function* (options?: {
    readonly attachVersion?: string;
    readonly expectedVersion?: string;
  }) {
    const fellBack = yield* Ref.make<ReadonlyArray<string>>([]);
    const spawned = yield* Ref.make<ReadonlyArray<ChildProcess.StandardCommand>>([]);
    const ortresdRuns = yield* Ref.make<
      ReadonlyArray<{
        readonly exit: Deferred.Deferred<ChildProcessSpawner.ExitCode>;
        readonly stdinClosed: Deferred.Deferred<void>;
      }>
    >([]);
    const nodeRuns = yield* Ref.make<
      ReadonlyArray<Deferred.Deferred<ChildProcessSpawner.ExitCode>>
    >([]);
    const versionField =
      options?.attachVersion === undefined ? "" : `,"version":"${options.attachVersion}"`;
    const attachLine = `ORTRESD_ATTACH {"internalPort":41001,"ortresdUrl":"ws://127.0.0.1:41002/internal","secret":"${"cd".repeat(32)}"${versionField}}\n`;
    const instance = yield* makeTestInstance({
      configResolve: Ref.get(fellBack).pipe(
        Effect.map((reasons) =>
          reasons.length > 0
            ? baseConfig
            : {
                ...baseConfig,
                ortresd: {
                  binaryPath: "/ortresd",
                  onFallback: (reason) => Ref.update(fellBack, (all) => [...all, reason]),
                  ...(options?.expectedVersion === undefined
                    ? {}
                    : { expectedVersion: options.expectedVersion }),
                },
              },
        ),
      ),
      spawnerLayer: Layer.succeed(
        ChildProcessSpawner.ChildProcessSpawner,
        ChildProcessSpawner.make(
          Effect.fnUntraced(function* (command) {
            if (!ChildProcess.isStandardCommand(command)) {
              return yield* Effect.die("expected a standard command");
            }
            yield* Ref.update(spawned, (all) => [...all, command]);
            const exit = yield* Deferred.make<ChildProcessSpawner.ExitCode>();
            if (command.command === "/ortresd") {
              const stdinClosed = yield* Deferred.make<void>();
              yield* Ref.update(ortresdRuns, (all) => [...all, { exit, stdinClosed }]);
              const stdin = command.options.stdin;
              if (!Stream.isStream(stdin)) return yield* Effect.die("stdin must be a stream");
              // Like the real binary: exits 0 once its stdin closes.
              yield* stdin.pipe(
                Stream.runDrain,
                Effect.ignore,
                Effect.andThen(Deferred.succeed(stdinClosed, undefined)),
                Effect.andThen(Deferred.succeed(exit, ChildProcessSpawner.ExitCode(0))),
                Effect.forkScoped,
              );
              return makeProcess({
                stdout: Stream.encodeText(
                  Stream.make(`${attachLine}ORTRESD_READY {"port":3773}\n`),
                ),
                exitCode: Deferred.await(exit),
                kill: () =>
                  Deferred.succeed(exit, ChildProcessSpawner.ExitCode(143)).pipe(Effect.asVoid),
                getOutputFd: () => Stream.empty,
              });
            }
            yield* Ref.update(nodeRuns, (all) => [...all, exit]);
            yield* Effect.addFinalizer(() =>
              Deferred.succeed(exit, ChildProcessSpawner.ExitCode(0)),
            );
            return makeProcess({
              exitCode: Deferred.await(exit),
              kill: () =>
                Deferred.succeed(exit, ChildProcessSpawner.ExitCode(143)).pipe(Effect.asVoid),
            });
          }),
        ),
      ),
    });
    const settle = Effect.forEach(Array.from({ length: 50 }), () => Effect.yieldNow, {
      discard: true,
    });
    /** Lets the run end and the instance's restart (with backoff) come back up. */
    const recover = Effect.gen(function* () {
      for (let step = 0; step < 10; step += 1) {
        yield* settle;
        yield* TestClock.adjust(Duration.millis(200));
      }
    });
    const commandNames = Ref.get(spawned).pipe(
      Effect.map((all) => all.map((command) => command.command)),
    );
    const lastCommand = Ref.get(spawned).pipe(Effect.map((all) => all.at(-1)!));
    const crashOrtresd = (index: number) =>
      Ref.get(ortresdRuns).pipe(
        Effect.flatMap((all) =>
          Deferred.succeed(all[index]!.exit, ChildProcessSpawner.ExitCode(1)),
        ),
      );
    return {
      instance,
      fellBack,
      ortresdRuns,
      nodeRuns,
      settle,
      recover,
      commandNames,
      lastCommand,
      crashOrtresd,
    };
  });

  it.effect("an ortresd crash after ready restarts the pair", () =>
    Effect.gen(function* () {
      const pair = yield* makePairHarness();
      yield* pair.instance.start;
      yield* pair.recover;
      assert.isTrue((yield* pair.instance.snapshot).ready);

      yield* pair.crashOrtresd(0);
      yield* pair.recover;
      assert.isTrue((yield* pair.instance.snapshot).ready);
      assert.deepEqual(yield* Ref.get(pair.fellBack), []);
      assert.deepEqual(yield* pair.commandNames, [
        "/ortresd",
        "/electron",
        "/ortresd",
        "/electron",
      ]);
      // The first Node was stopped; the second runs behind the new ortresd.
      const [firstNode] = yield* Ref.get(pair.nodeRuns);
      assert.equal(yield* Deferred.await(firstNode!), 143);
      assert.equal((yield* pair.lastCommand).options.env?.ORTRES_SIDECAR_PORT, "41001");
      yield* pair.instance.stop();
    }),
  );

  it.effect("a second ortresd crash within 10 minutes falls back to Node alone", () =>
    Effect.gen(function* () {
      const pair = yield* makePairHarness();
      yield* pair.instance.start;
      yield* pair.recover;
      yield* pair.crashOrtresd(0);
      yield* pair.recover;
      yield* TestClock.adjust(Duration.minutes(9));
      yield* pair.crashOrtresd(1);
      yield* pair.recover;

      assert.isTrue((yield* pair.instance.snapshot).ready);
      assert.deepEqual(yield* Ref.get(pair.fellBack), ["crashed"]);
      assert.deepEqual(yield* pair.commandNames, [
        "/ortresd",
        "/electron",
        "/ortresd",
        "/electron",
        "/electron",
      ]);
      assert.strictEqual((yield* pair.lastCommand).options.env, baseConfig.env);
      yield* pair.instance.stop();
    }),
  );

  it.effect("ortresd crashes more than 10 minutes apart keep restarting the pair", () =>
    Effect.gen(function* () {
      const pair = yield* makePairHarness();
      yield* pair.instance.start;
      yield* pair.recover;
      yield* pair.crashOrtresd(0);
      yield* pair.recover;
      yield* TestClock.adjust(Duration.minutes(11));
      yield* pair.crashOrtresd(1);
      yield* pair.recover;

      assert.isTrue((yield* pair.instance.snapshot).ready);
      assert.deepEqual(yield* Ref.get(pair.fellBack), []);
      assert.deepEqual(yield* pair.commandNames, [
        "/ortresd",
        "/electron",
        "/ortresd",
        "/electron",
        "/ortresd",
        "/electron",
      ]);
      yield* pair.instance.stop();
    }),
  );

  it.effect("a Node crash restarts the pair", () =>
    Effect.gen(function* () {
      const pair = yield* makePairHarness();
      yield* pair.instance.start;
      yield* pair.recover;
      assert.isTrue((yield* pair.instance.snapshot).ready);

      const [firstNode] = yield* Ref.get(pair.nodeRuns);
      yield* Deferred.succeed(firstNode!, ChildProcessSpawner.ExitCode(1));
      yield* pair.recover;

      const [firstOrtresd] = yield* Ref.get(pair.ortresdRuns);
      // ortresd saw stdin EOF and exited on its own.
      assert.isTrue(yield* Deferred.isDone(firstOrtresd!.stdinClosed));
      assert.equal(yield* Deferred.await(firstOrtresd!.exit), 0);
      assert.isTrue((yield* pair.instance.snapshot).ready);
      assert.deepEqual(yield* Ref.get(pair.fellBack), []);
      assert.deepEqual(yield* pair.commandNames, [
        "/ortresd",
        "/electron",
        "/ortresd",
        "/electron",
      ]);
      yield* pair.instance.stop();
    }),
  );

  it.effect("an ortresd version mismatch falls back to Node alone", () =>
    Effect.gen(function* () {
      const pair = yield* makePairHarness({ attachVersion: "0.1.0", expectedVersion: "0.2.0" });
      yield* pair.instance.start;
      yield* pair.recover;

      assert.isTrue((yield* pair.instance.snapshot).ready);
      assert.deepEqual(yield* Ref.get(pair.fellBack), ["version-mismatch"]);
      assert.deepEqual(yield* pair.commandNames, ["/ortresd", "/electron"]);
      assert.strictEqual((yield* pair.lastCommand).options.env, baseConfig.env);
      const [ortresd] = yield* Ref.get(pair.ortresdRuns);
      assert.isTrue(yield* Deferred.isDone(ortresd!.stdinClosed));
      yield* pair.instance.stop();
    }),
  );

  it.effect("stopping the instance stops both processes", () =>
    Effect.gen(function* () {
      const pair = yield* makePairHarness();
      yield* pair.instance.start;
      yield* pair.recover;
      yield* pair.instance.stop({ timeout: DesktopBackendManager.BACKEND_QUIT_STOP_TIMEOUT });

      const [node] = yield* Ref.get(pair.nodeRuns);
      const [ortresd] = yield* Ref.get(pair.ortresdRuns);
      assert.isTrue(yield* Deferred.isDone(node!));
      assert.isTrue(yield* Deferred.isDone(ortresd!.exit));
      assert.deepEqual(yield* pair.commandNames, ["/ortresd", "/electron"]);
    }),
  );

  it.effect("without ortresd the backend spawn is exactly today's", () =>
    Effect.gen(function* () {
      const spawned = yield* Ref.make<ReadonlyArray<ChildProcess.StandardCommand>>([]);
      const layerSpawner = Layer.succeed(
        ChildProcessSpawner.ChildProcessSpawner,
        ChildProcessSpawner.make(
          Effect.fnUntraced(function* (command) {
            if (!ChildProcess.isStandardCommand(command)) {
              return yield* Effect.die("expected a standard command");
            }
            yield* Ref.update(spawned, (all) => [...all, command]);
            return makeProcess();
          }),
        ),
      );
      yield* DesktopBackendManager.runBackendProcess({
        ...baseConfig,
        desktopHostStream: Stream.empty,
      }).pipe(Effect.scoped, Effect.provide(Layer.merge(layerSpawner, layerHealthyHttpClient)));

      const [command, ...rest] = yield* Ref.get(spawned);
      assert.deepEqual(rest, []);
      assert.equal(command!.command, baseConfig.executablePath);
      assert.deepEqual(command!.args, baseConfig.args);
      assert.strictEqual(command!.options.env, baseConfig.env);
      assert.deepEqual(
        {
          cwd: command!.options.cwd,
          extendEnv: command!.options.extendEnv,
          stdin: command!.options.stdin,
          stdout: command!.options.stdout,
          stderr: command!.options.stderr,
          killSignal: command!.options.killSignal,
          forceKillAfter: command!.options.forceKillAfter,
          fds: Object.keys(command!.options.additionalFds ?? {}),
        },
        {
          cwd: baseConfig.cwd,
          extendEnv: true,
          stdin: "ignore",
          stdout: "pipe",
          stderr: "pipe",
          killSignal: "SIGTERM",
          forceKillAfter: Duration.seconds(5),
          fds: ["fd3", "fd4", "fd5"],
        },
      );
    }),
  );
});
