import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, describe, it } from "@effect/vitest";
import { DesktopHostControlMessage } from "@ortres/contracts";
import * as HostProcess from "@ortres/shared/HostProcess";
import type * as Cause from "effect/Cause";
import * as Deferred from "effect/Deferred";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as PlatformError from "effect/PlatformError";
import * as Queue from "effect/Queue";
import * as Ref from "effect/Ref";
import * as Schema from "effect/Schema";
import * as Sink from "effect/Sink";
import * as Stream from "effect/Stream";
import * as TestClock from "effect/testing/TestClock";
import { HttpClient, HttpClientResponse } from "effect/http";
import { ChildProcess, ChildProcessSpawner } from "effect/process";

import * as DesktopConfig from "../app/DesktopConfig.ts";
import * as DesktopEnvironment from "../app/DesktopEnvironment.ts";
import * as DesktopBackendManager from "./DesktopBackendManager.ts";
import * as DesktopOrtresd from "./DesktopOrtresd.ts";

const SECRET = "ab".repeat(32);
const ATTACH = `ORTRESD_ATTACH {"internalPort":41001,"ortresdUrl":"ws://127.0.0.1:41002/internal","secret":"${SECRET}"}`;
const ATTACH_WITH_VERSION = ATTACH.replace(/}$/, ',"version":"0.1.0+abc1234"}');
const LISTEN = 'ORTRES_SIDECAR_LISTEN {"host":null,"port":3773,"mtls":false}';
const ORTRESD_BIN = "/resources/ortresd/ortresd";

const EXPECTED_VERSION = "0.1.0+abc1234";
const VERSION_JSON = JSON.stringify({ version: EXPECTED_VERSION });

const withEnvironment = <A, E>(
  env: NodeJS.ProcessEnv,
  options: {
    readonly binary: boolean;
    /** Contents of ortresd-version.json next to the binary; null for none. */
    readonly versionFile?: string | null;
    readonly isPackaged?: boolean;
  },
  body: (context: {
    readonly sessionFallback: Ref.Ref<boolean>;
    readonly resourcesPath: string;
    readonly binaryPath: string;
  }) => Effect.Effect<
    A,
    E,
    DesktopEnvironment.DesktopEnvironment | FileSystem.FileSystem | Path.Path
  >,
) =>
  Effect.gen(function* () {
    const fileSystem = yield* FileSystem.FileSystem;
    const path = yield* Path.Path;
    const baseDir = yield* fileSystem.makeTempDirectoryScoped({ prefix: "t3-desktop-ortresd-" });
    const resourcesPath = path.join(baseDir, "resources");
    const isPackaged = options.isPackaged ?? true;
    const binaryDir = isPackaged
      ? path.join(resourcesPath, "ortresd")
      : path.join(baseDir, "rust", "target", "debug");
    const binaryPath = path.join(binaryDir, "ortresd");
    if (options.binary) {
      yield* fileSystem.makeDirectory(binaryDir, { recursive: true });
      yield* fileSystem.writeFileString(binaryPath, "");
      const versionFile = options.versionFile === undefined ? VERSION_JSON : options.versionFile;
      if (versionFile !== null) {
        yield* fileSystem.writeFileString(
          path.join(binaryDir, DesktopOrtresd.VERSION_FILE),
          versionFile,
        );
      }
    }
    const sessionFallback = yield* Ref.make(false);
    return yield* body({ sessionFallback, resourcesPath, binaryPath }).pipe(
      Effect.provideService(HostProcess.Environment, env),
      Effect.provide(
        DesktopEnvironment.layer({
          dirname: path.join(baseDir, "apps", "desktop", "src"),
          homeDirectory: baseDir,
          platform: "darwin",
          processArch: "x64",
          appVersion: "1.2.3",
          appPath: "/repo",
          isPackaged,
          resourcesPath,
          runningUnderArm64Translation: false,
        }).pipe(
          Layer.provide(
            Layer.mergeAll(
              NodeServices.layer,
              NodeCrypto.layer,
              DesktopConfig.layerTest({ ORTRES_HOME: baseDir }),
            ),
          ),
        ),
      ),
    );
  }).pipe(Effect.scoped, Effect.provide(NodeServices.layer));

const OPTED_IN = { [DesktopOrtresd.OPT_IN_ENV]: "1" };

describe("DesktopOrtresd.resolveLaunch", () => {
  it.effect("is off without the opt-in, even with the binary present", () =>
    withEnvironment({}, { binary: true }, ({ sessionFallback }) =>
      Effect.gen(function* () {
        const launch = yield* DesktopOrtresd.resolveLaunch({ backend: "local", sessionFallback });
        assert.isTrue(Option.isNone(launch));
      }),
    ),
  );

  it.effect("uses the packaged binary when opted in on a local backend", () =>
    withEnvironment(OPTED_IN, { binary: true }, ({ sessionFallback, resourcesPath }) =>
      Effect.gen(function* () {
        const path = yield* Path.Path;
        const launch = yield* DesktopOrtresd.resolveLaunch({ backend: "local", sessionFallback });
        assert.equal(
          Option.getOrThrow(launch).binaryPath,
          path.join(resourcesPath, "ortresd", "ortresd"),
        );
        assert.equal(Option.getOrThrow(launch).expectedVersion, EXPECTED_VERSION);
      }),
    ),
  );

  it.effect("falls back when a packaged binary has no version file", () =>
    withEnvironment(OPTED_IN, { binary: true, versionFile: null }, ({ sessionFallback }) =>
      Effect.gen(function* () {
        const environment = yield* DesktopEnvironment.DesktopEnvironment;
        const fileSystem = yield* FileSystem.FileSystem;
        const launch = yield* DesktopOrtresd.resolveLaunch({ backend: "local", sessionFallback });
        assert.isTrue(Option.isNone(launch));
        assert.isTrue(yield* Ref.get(sessionFallback));
        assert.equal(
          yield* fileSystem.readFileString(DesktopOrtresd.fallbackMarkerPath(environment)),
          "version-unknown\n",
        );
      }),
    ),
  );

  it.effect("falls back when the version file is not valid, also in a dev build", () =>
    Effect.gen(function* () {
      for (const isPackaged of [true, false]) {
        for (const versionFile of ["not json", "{}", '{"version":""}']) {
          yield* withEnvironment(
            OPTED_IN,
            { binary: true, versionFile, isPackaged },
            ({ sessionFallback }) =>
              DesktopOrtresd.resolveLaunch({ backend: "local", sessionFallback }).pipe(
                Effect.map((launch) => {
                  assert.isTrue(Option.isNone(launch), `${isPackaged} ${versionFile}`);
                }),
              ),
          );
        }
      }
    }),
  );

  it.effect("a dev build without a version file skips the version check", () =>
    withEnvironment(
      OPTED_IN,
      { binary: true, versionFile: null, isPackaged: false },
      ({ sessionFallback, binaryPath }) =>
        Effect.gen(function* () {
          const launch = Option.getOrThrow(
            yield* DesktopOrtresd.resolveLaunch({ backend: "local", sessionFallback }),
          );
          assert.equal(launch.binaryPath, binaryPath);
          assert.isUndefined(launch.expectedVersion);
          assert.isFalse(yield* Ref.get(sessionFallback));
        }),
    ),
  );

  it.effect("a dev build with a version file checks it", () =>
    withEnvironment(OPTED_IN, { binary: true, isPackaged: false }, ({ sessionFallback }) =>
      Effect.gen(function* () {
        const launch = yield* DesktopOrtresd.resolveLaunch({ backend: "local", sessionFallback });
        assert.equal(Option.getOrThrow(launch).expectedVersion, EXPECTED_VERSION);
      }),
    ),
  );

  it.effect("is off for WSL and SSH backends", () =>
    withEnvironment(OPTED_IN, { binary: true }, ({ sessionFallback }) =>
      Effect.gen(function* () {
        for (const backend of ["wsl", "ssh"] as const) {
          const launch = yield* DesktopOrtresd.resolveLaunch({ backend, sessionFallback });
          assert.isTrue(Option.isNone(launch), backend);
        }
      }),
    ),
  );

  it.effect("is off when the server would serve local mTLS", () =>
    Effect.gen(function* () {
      for (const env of [
        { ORTRES_MTLS: "1" },
        { ORTRES_MTLS: "true" },
        { ORTRES_TLS_CERT: "/certs/server.pem" },
        { ORTRES_TLS_CA: "/certs/ca.pem" },
      ]) {
        yield* withEnvironment({ ...OPTED_IN, ...env }, { binary: true }, ({ sessionFallback }) =>
          DesktopOrtresd.resolveLaunch({ backend: "local", sessionFallback }).pipe(
            Effect.map((launch) => assert.isTrue(Option.isNone(launch), JSON.stringify(env))),
          ),
        );
      }
      yield* withEnvironment(
        { ...OPTED_IN, ORTRES_MTLS: "false" },
        { binary: true },
        ({ sessionFallback }) =>
          DesktopOrtresd.resolveLaunch({ backend: "local", sessionFallback }).pipe(
            Effect.map((launch) => assert.isTrue(Option.isSome(launch))),
          ),
      );
    }),
  );

  it.effect("is off when the binary is missing", () =>
    withEnvironment(OPTED_IN, { binary: false }, ({ sessionFallback }) =>
      Effect.gen(function* () {
        const launch = yield* DesktopOrtresd.resolveLaunch({ backend: "local", sessionFallback });
        assert.isTrue(Option.isNone(launch));
      }),
    ),
  );

  it.effect("a fallback writes the per-version marker and turns ortresd off", () =>
    withEnvironment(OPTED_IN, { binary: true }, ({ sessionFallback }) =>
      Effect.gen(function* () {
        const environment = yield* DesktopEnvironment.DesktopEnvironment;
        const fileSystem = yield* FileSystem.FileSystem;
        const launch = Option.getOrThrow(
          yield* DesktopOrtresd.resolveLaunch({ backend: "local", sessionFallback }),
        );
        yield* launch.onFallback("exit-bind");

        const markerPath = environment.path.join(environment.stateDir, "ortresd-fallback-1.2.3");
        assert.equal(yield* fileSystem.readFileString(markerPath), "exit-bind\n");
        assert.isTrue(yield* Ref.get(sessionFallback));
        assert.isTrue(
          Option.isNone(yield* DesktopOrtresd.resolveLaunch({ backend: "local", sessionFallback })),
        );
        // A new session (fresh in-memory flag) still sees the marker.
        const freshSession = yield* Ref.make(false);
        assert.isTrue(
          Option.isNone(
            yield* DesktopOrtresd.resolveLaunch({
              backend: "local",
              sessionFallback: freshSession,
            }),
          ),
        );
      }),
    ),
  );
});

describe("DesktopOrtresd helpers", () => {
  it("parses only a well-formed attach line", () => {
    assert.deepEqual(Option.getOrThrow(DesktopOrtresd.parseAttachLine(ATTACH)), {
      internalPort: 41001,
      ortresdUrl: "ws://127.0.0.1:41002/internal",
      secret: SECRET,
    });
    assert.isTrue(Option.isNone(DesktopOrtresd.parseAttachLine("ORTRESD_ATTACH {}")));
    assert.isTrue(Option.isNone(DesktopOrtresd.parseAttachLine("ORTRESD_ATTACH not json")));
    assert.isTrue(Option.isNone(DesktopOrtresd.parseAttachLine("hello")));
    assert.equal(
      Option.getOrThrow(DesktopOrtresd.parseAttachLine(ATTACH_WITH_VERSION)).version,
      EXPECTED_VERSION,
    );
  });

  it("reads the expected version file", () => {
    assert.equal(
      Option.getOrThrow(DesktopOrtresd.parseExpectedVersion(`${VERSION_JSON}\n`)),
      EXPECTED_VERSION,
    );
    assert.isTrue(Option.isNone(DesktopOrtresd.parseExpectedVersion("{}")));
    assert.isTrue(Option.isNone(DesktopOrtresd.parseExpectedVersion('{"version":""}')));
    assert.isTrue(Option.isNone(DesktopOrtresd.parseExpectedVersion("0.1.0")));
  });

  it.effect("counts crashes within ten minutes", () =>
    Effect.gen(function* () {
      const history = yield* Ref.make<ReadonlyArray<number>>([]);
      assert.isFalse(yield* DesktopOrtresd.recordCrash(history));
      yield* TestClock.adjust(Duration.minutes(10));
      // The first crash is now outside the window.
      assert.isFalse(yield* DesktopOrtresd.recordCrash(history));
      yield* TestClock.adjust(Duration.minutes(9));
      assert.isTrue(yield* DesktopOrtresd.recordCrash(history));
    }),
  );

  it("maps exit codes to fallback reasons", () => {
    assert.equal(DesktopOrtresd.reasonForExit(64, false), "exit-usage");
    assert.equal(DesktopOrtresd.reasonForExit(65, false), "exit-mtls");
    assert.equal(DesktopOrtresd.reasonForExit(66, true), "exit-bind");
    assert.equal(DesktopOrtresd.reasonForExit(1, false), "exit-early");
    assert.equal(DesktopOrtresd.reasonForExit(null, false), "exit-early");
    assert.equal(DesktopOrtresd.reasonForExit(0, true), "crashed");
    assert.equal(DesktopOrtresd.reasonForExit(null, true), "crashed");
  });
});

const encodeControl = Schema.encodeSync(Schema.fromJsonString(DesktopHostControlMessage));
const serverReadyLine = `${encodeControl({ version: 1, type: "serverReady" })}\n`;

const nodeConfig: DesktopBackendManager.DesktopBackendStartConfig = {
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
    desktopBrowserFd: 6,
    desktopBrowserControlFd: 7,
  },
  bootstrapDelivery: "fd3",
  extendEnv: true,
  httpBaseUrl: new URL("http://127.0.0.1:3773"),
  captureOutput: true,
  preflightFailure: Option.none(),
};

type OrtresdBehavior =
  | { readonly _tag: "SpawnFails" }
  /** Like the real binary, exits once its stdin closes unless `ignoresEof`. */
  | { readonly _tag: "Runs"; readonly ignoresEof?: boolean };

interface Fakes {
  readonly commands: Ref.Ref<ReadonlyArray<ChildProcess.StandardCommand>>;
  /** Lines ortresd prints on stdout. */
  readonly ortresdOut: Queue.Queue<string, Cause.Done>;
  readonly ortresdExit: Deferred.Deferred<ChildProcessSpawner.ExitCode>;
  readonly ortresdStdin: Ref.Ref<string>;
  readonly ortresdStdinClosed: Deferred.Deferred<void>;
  readonly nodeOut: Queue.Queue<string, Cause.Done>;
  readonly nodeReady: Deferred.Deferred<void>;
  readonly nodeExit: Deferred.Deferred<ChildProcessSpawner.ExitCode>;
  readonly nodeKilled: Ref.Ref<boolean>;
  readonly fallbacks: Ref.Ref<ReadonlyArray<DesktopOrtresd.FallbackReason>>;
  readonly launch: DesktopOrtresd.OrtresdLaunch;
}

const makeFakes = Effect.gen(function* () {
  const fallbacks = yield* Ref.make<ReadonlyArray<DesktopOrtresd.FallbackReason>>([]);
  return {
    commands: yield* Ref.make<ReadonlyArray<ChildProcess.StandardCommand>>([]),
    ortresdOut: yield* Queue.unbounded<string, Cause.Done>(),
    ortresdExit: yield* Deferred.make<ChildProcessSpawner.ExitCode>(),
    ortresdStdin: yield* Ref.make(""),
    ortresdStdinClosed: yield* Deferred.make<void>(),
    nodeOut: yield* Queue.unbounded<string, Cause.Done>(),
    nodeReady: yield* Deferred.make<void>(),
    nodeExit: yield* Deferred.make<ChildProcessSpawner.ExitCode>(),
    nodeKilled: yield* Ref.make(false),
    fallbacks,
    launch: {
      binaryPath: ORTRESD_BIN,
      onFallback: (reason) => Ref.update(fallbacks, (all) => [...all, reason]),
    },
  } satisfies Fakes;
});

const linesStream = (queue: Queue.Queue<string, Cause.Done>) =>
  Stream.fromQueue(queue).pipe(
    Stream.map((line) => `${line}\n`),
    Stream.encodeText,
  );

const layerFakeSpawner = (fakes: Fakes, behavior: OrtresdBehavior = { _tag: "Runs" }) =>
  Layer.succeed(
    ChildProcessSpawner.ChildProcessSpawner,
    ChildProcessSpawner.make(
      Effect.fnUntraced(function* (command) {
        if (!ChildProcess.isStandardCommand(command)) {
          return yield* Effect.die("expected a standard command");
        }
        yield* Ref.update(fakes.commands, (all) => [...all, command]);
        if (command.command === ORTRESD_BIN) {
          if (behavior._tag === "SpawnFails") {
            return yield* PlatformError.systemError({
              _tag: "NotFound",
              module: "ChildProcess",
              method: "spawn",
            });
          }
          const stdin = command.options.stdin;
          if (!Stream.isStream(stdin)) return yield* Effect.die("ortresd stdin must be a stream");
          yield* stdin.pipe(
            Stream.decodeText(),
            Stream.runForEach((text) => Ref.update(fakes.ortresdStdin, (all) => all + text)),
            Effect.ignore,
            Effect.andThen(Deferred.succeed(fakes.ortresdStdinClosed, undefined)),
            Effect.andThen(
              behavior.ignoresEof === true
                ? Effect.void
                : Deferred.succeed(fakes.ortresdExit, ChildProcessSpawner.ExitCode(0)),
            ),
            Effect.forkScoped,
          );
          return ChildProcessSpawner.makeHandle({
            pid: ChildProcessSpawner.ProcessId(200),
            stdout: linesStream(fakes.ortresdOut).pipe(
              Stream.interruptWhen(Deferred.await(fakes.ortresdExit)),
            ),
            stderr: Stream.empty,
            all: Stream.empty,
            exitCode: Deferred.await(fakes.ortresdExit),
            isRunning: Effect.succeed(true),
            kill: () =>
              Deferred.succeed(fakes.ortresdExit, ChildProcessSpawner.ExitCode(143)).pipe(
                Effect.asVoid,
              ),
            stdin: Sink.drain,
            getInputFd: () => Sink.drain,
            getOutputFd: () => Stream.empty,
            unref: Effect.succeed(Effect.void),
          });
        }
        return ChildProcessSpawner.makeHandle({
          pid: ChildProcessSpawner.ProcessId(100),
          stdout: linesStream(fakes.nodeOut).pipe(
            Stream.interruptWhen(Deferred.await(fakes.nodeExit)),
          ),
          stderr: Stream.empty,
          all: Stream.empty,
          exitCode: Deferred.await(fakes.nodeExit),
          isRunning: Effect.succeed(true),
          kill: () =>
            Ref.set(fakes.nodeKilled, true).pipe(
              Effect.andThen(Deferred.succeed(fakes.nodeExit, ChildProcessSpawner.ExitCode(143))),
              Effect.asVoid,
            ),
          stdin: Sink.drain,
          getInputFd: () => Sink.drain,
          getOutputFd: (fd) =>
            fd === 5
              ? Stream.fromEffect(Deferred.await(fakes.nodeReady)).pipe(
                  Stream.flatMap(() => Stream.encodeText(Stream.make(serverReadyLine))),
                )
              : Stream.empty,
          unref: Effect.succeed(Effect.void),
        });
      }),
    ),
  );

const layerHttp = (status: number) =>
  Layer.succeed(
    HttpClient.HttpClient,
    HttpClient.make((request) =>
      Effect.succeed(HttpClientResponse.fromWeb(request, new Response("{}", { status }))),
    ),
  );

const runWithFakes = (
  fakes: Fakes,
  options?: {
    readonly behavior?: OrtresdBehavior;
    readonly httpStatus?: number;
    readonly onReady?: Deferred.Deferred<void>;
    readonly withOrtresd?: boolean;
    readonly expectedVersion?: string;
    readonly ortresdCrashes?: Ref.Ref<ReadonlyArray<number>>;
  },
) =>
  DesktopBackendManager.runBackendProcess({
    ...nodeConfig,
    ...(options?.withOrtresd === false
      ? {}
      : {
          ortresd:
            options?.expectedVersion === undefined
              ? fakes.launch
              : { ...fakes.launch, expectedVersion: options.expectedVersion },
        }),
    ...(options?.ortresdCrashes === undefined ? {} : { ortresdCrashes: options.ortresdCrashes }),
    desktopHostStream: Stream.never,
    desktopBrowserStream: Stream.never,
    onDesktopBrowserCommand: () => Effect.void,
    ...(options?.onReady === undefined
      ? {}
      : {
          onReady: () => Deferred.succeed(options.onReady!, undefined).pipe(Effect.asVoid),
        }),
  }).pipe(
    Effect.scoped,
    Effect.provide(
      Layer.merge(
        layerFakeSpawner(fakes, options?.behavior),
        layerHttp(options?.httpStatus ?? 200),
      ),
    ),
    Effect.forkChild,
  );

const commandsOf = (fakes: Fakes) => Ref.get(fakes.commands);
const nodeCommands = (fakes: Fakes) =>
  commandsOf(fakes).pipe(
    Effect.map((all) => all.filter((command) => command.command === nodeConfig.executablePath)),
  );

/** What must not change when ortresd fronts Node: everything but the three sidecar vars. */
const spawnShape = (command: ChildProcess.StandardCommand) => ({
  command: command.command,
  args: command.args,
  cwd: command.options.cwd,
  extendEnv: command.options.extendEnv,
  stdin: typeof command.options.stdin === "string" ? command.options.stdin : "stream",
  stdout: command.options.stdout,
  stderr: command.options.stderr,
  killSignal: command.options.killSignal,
  forceKillAfter: command.options.forceKillAfter,
  additionalFds: Object.fromEntries(
    Object.entries(command.options.additionalFds ?? {}).map(([fd, config]) => [fd, config.type]),
  ),
});

const yieldMany = Effect.forEach(Array.from({ length: 20 }), () => Effect.yieldNow, {
  discard: true,
});

describe("runBackendProcess with ortresd", () => {
  it.effect("wires env, pipes Node stdout to ortresd and is ready through ortresd", () =>
    Effect.gen(function* () {
      const plain = yield* makeFakes;
      const plainRun = yield* runWithFakes(plain, { withOrtresd: false });
      yield* yieldMany;
      const [plainNode] = yield* nodeCommands(plain);
      yield* Deferred.succeed(plain.nodeExit, ChildProcessSpawner.ExitCode(0));
      yield* Fiber.join(plainRun);

      const fakes = yield* makeFakes;
      const ready = yield* Deferred.make<void>();
      yield* Queue.offer(fakes.ortresdOut, ATTACH);
      const run = yield* runWithFakes(fakes, { onReady: ready });
      yield* yieldMany;

      const commands = yield* commandsOf(fakes);
      assert.deepEqual(
        commands.map((command) => [command.command, command.args]),
        [
          [ORTRESD_BIN, ["--attach"]],
          [nodeConfig.executablePath, nodeConfig.args],
        ],
      );
      const node = commands[1]!;
      assert.deepEqual(node.options.env, {
        ...nodeConfig.env,
        ORTRES_SIDECAR_PORT: "41001",
        ORTRES_SIDECAR_SECRET: SECRET,
        ORTRES_ORTRESD_URL: "ws://127.0.0.1:41002/internal",
      });
      // fd 3–7, args and stdio are the same as without ortresd.
      assert.deepEqual(spawnShape(node), spawnShape(plainNode!));
      assert.deepEqual(Object.keys(node.options.additionalFds ?? {}).toSorted(), [
        "fd3",
        "fd4",
        "fd5",
        "fd6",
        "fd7",
      ]);

      yield* Queue.offer(fakes.nodeOut, "booting");
      yield* Queue.offer(fakes.nodeOut, LISTEN);
      yield* yieldMany;
      assert.equal(yield* Ref.get(fakes.ortresdStdin), `booting\n${LISTEN}\n`);

      // Node's own ready signal is not enough: ortresd must also be ready.
      yield* Deferred.succeed(fakes.nodeReady, undefined);
      yield* yieldMany;
      assert.isFalse(yield* Deferred.isDone(ready));
      yield* Queue.offer(fakes.ortresdOut, 'ORTRESD_READY {"port":3773}');
      yield* Deferred.await(ready);

      // Node exits: ortresd's stdin closes and the run reports Node's exit.
      yield* Deferred.succeed(fakes.nodeExit, ChildProcessSpawner.ExitCode(0));
      yield* Deferred.await(fakes.ortresdStdinClosed);
      const exit = yield* Fiber.join(run);
      assert.deepEqual(exit, { code: Option.some(0), reason: "code=0" });
      assert.deepEqual(yield* Ref.get(fakes.fallbacks), []);
    }),
  );

  const startFailures: ReadonlyArray<{
    readonly name: string;
    readonly reason: DesktopOrtresd.FallbackReason;
    readonly behavior?: OrtresdBehavior;
    readonly act: (fakes: Fakes) => Effect.Effect<void>;
  }> = [
    {
      name: "the binary cannot be spawned",
      reason: "spawn-failed",
      behavior: { _tag: "SpawnFails" },
      act: () => Effect.void,
    },
    {
      name: "it prints a bad attach line",
      reason: "attach-invalid",
      act: (fakes) => Queue.offer(fakes.ortresdOut, "ORTRESD_ATTACH {}").pipe(Effect.asVoid),
    },
    {
      name: "it exits 64 (usage)",
      reason: "exit-usage",
      act: (fakes) => Deferred.succeed(fakes.ortresdExit, ChildProcessSpawner.ExitCode(64)),
    },
    {
      name: "it exits 65 (mTLS)",
      reason: "exit-mtls",
      act: (fakes) => Deferred.succeed(fakes.ortresdExit, ChildProcessSpawner.ExitCode(65)),
    },
    {
      name: "it exits 66 (port bind)",
      reason: "exit-bind",
      act: (fakes) => Deferred.succeed(fakes.ortresdExit, ChildProcessSpawner.ExitCode(66)),
    },
    {
      name: "it exits 1",
      reason: "exit-early",
      act: (fakes) => Deferred.succeed(fakes.ortresdExit, ChildProcessSpawner.ExitCode(1)),
    },
    {
      name: "no attach line arrives in 5 s",
      reason: "attach-timeout",
      act: () => TestClock.adjust(DesktopOrtresd.ATTACH_TIMEOUT),
    },
  ];

  it.effect.each(startFailures)("starts Node alone, unchanged, when $name", (failure) =>
    Effect.gen(function* () {
      const fakes = yield* makeFakes;
      const run = yield* runWithFakes(
        fakes,
        failure.behavior === undefined ? {} : { behavior: failure.behavior },
      );
      yield* yieldMany;
      yield* failure.act(fakes);
      yield* yieldMany;

      assert.deepEqual(yield* Ref.get(fakes.fallbacks), [failure.reason]);
      const [node] = yield* nodeCommands(fakes);
      assert.isDefined(node, "Node must start");
      // Same object as the config's env: no sidecar variables at all.
      assert.strictEqual(node!.options.env, nodeConfig.env);
      if (failure.behavior === undefined) {
        // ortresd was told to stop (stdin closed) before Node started.
        assert.isTrue(yield* Deferred.isDone(fakes.ortresdStdinClosed));
      }

      yield* Deferred.succeed(fakes.nodeExit, ChildProcessSpawner.ExitCode(0));
      const exit = yield* Fiber.join(run);
      assert.deepEqual(exit, { code: Option.some(0), reason: "code=0" });
    }),
  );

  const runningFailures: ReadonlyArray<{
    readonly name: string;
    readonly reason: DesktopOrtresd.FallbackReason;
    readonly httpStatus?: number;
    readonly act: (fakes: Fakes) => Effect.Effect<void>;
  }> = [
    {
      name: "ortresd exits 66 after Node listens",
      reason: "exit-bind",
      act: (fakes) => Deferred.succeed(fakes.ortresdExit, ChildProcessSpawner.ExitCode(66)),
    },
    {
      name: "ortresd exits 65 after Node listens",
      reason: "exit-mtls",
      act: (fakes) => Deferred.succeed(fakes.ortresdExit, ChildProcessSpawner.ExitCode(65)),
    },
    {
      name: "ortresd crashes after it is ready",
      reason: "crashed",
      act: (fakes) =>
        Queue.offer(fakes.ortresdOut, 'ORTRESD_READY {"port":3773}').pipe(
          Effect.andThen(Deferred.succeed(fakes.nodeReady, undefined)),
          Effect.andThen(yieldMany),
          Effect.andThen(Deferred.succeed(fakes.ortresdExit, ChildProcessSpawner.ExitCode(1))),
          Effect.asVoid,
        ),
    },
    {
      name: "ortresd never says ready",
      reason: "ready-timeout",
      act: (fakes) =>
        Deferred.succeed(fakes.nodeReady, undefined).pipe(
          Effect.andThen(yieldMany),
          Effect.andThen(TestClock.adjust(DesktopOrtresd.READY_TIMEOUT)),
        ),
    },
    {
      name: "the public port does not answer through ortresd",
      reason: "probe-failed",
      httpStatus: 503,
      act: (fakes) =>
        Queue.offer(fakes.ortresdOut, 'ORTRESD_READY {"port":3773}').pipe(
          Effect.andThen(Deferred.succeed(fakes.nodeReady, undefined)),
          Effect.andThen(yieldMany),
          Effect.andThen(
            TestClock.adjust(Duration.sum(DesktopOrtresd.PROBE_TIMEOUT, Duration.seconds(1))),
          ),
        ),
    },
  ];

  it.effect.each(runningFailures)(
    "falls back and stops Node, then ortresd, when $name",
    (failure) =>
      Effect.gen(function* () {
        const fakes = yield* makeFakes;
        yield* Queue.offer(fakes.ortresdOut, ATTACH);
        const run = yield* runWithFakes(
          fakes,
          failure.httpStatus === undefined ? {} : { httpStatus: failure.httpStatus },
        );
        yield* yieldMany;
        yield* Queue.offer(fakes.nodeOut, LISTEN);
        yield* yieldMany;
        yield* failure.act(fakes);

        const exit = yield* Fiber.join(run);
        assert.deepEqual(exit, {
          code: Option.none(),
          reason: `ortresd fallback: ${failure.reason}`,
        });
        assert.deepEqual(yield* Ref.get(fakes.fallbacks), [failure.reason]);
        assert.isTrue(yield* Ref.get(fakes.nodeKilled), "Node must be stopped");
        assert.isTrue(yield* Deferred.isDone(fakes.ortresdStdinClosed));
      }),
  );

  it.effect("kills an ortresd that ignores stdin EOF after the grace period", () =>
    Effect.gen(function* () {
      const fakes = yield* makeFakes;
      yield* Queue.offer(fakes.ortresdOut, ATTACH);
      const run = yield* runWithFakes(fakes, { behavior: { _tag: "Runs", ignoresEof: true } });
      yield* yieldMany;
      yield* Deferred.succeed(fakes.nodeExit, ChildProcessSpawner.ExitCode(0));
      yield* Deferred.await(fakes.ortresdStdinClosed);
      yield* yieldMany;
      assert.isFalse(yield* Deferred.isDone(fakes.ortresdExit));
      yield* TestClock.adjust("3 seconds");
      const exit = yield* Fiber.join(run);
      assert.deepEqual(exit, { code: Option.some(0), reason: "code=0" });
      assert.equal(yield* Deferred.await(fakes.ortresdExit), 143);
    }),
  );

  it.effect("a Node crash is not blamed on ortresd", () =>
    Effect.gen(function* () {
      const fakes = yield* makeFakes;
      yield* Queue.offer(fakes.ortresdOut, ATTACH);
      const run = yield* runWithFakes(fakes);
      yield* yieldMany;
      yield* Deferred.succeed(fakes.nodeExit, ChildProcessSpawner.ExitCode(1));
      // ortresd exits on stdin EOF before the listen line.
      yield* Deferred.await(fakes.ortresdStdinClosed);
      const exit = yield* Fiber.join(run);
      assert.deepEqual(exit, { code: Option.some(1), reason: "code=1" });
      assert.deepEqual(yield* Ref.get(fakes.fallbacks), []);
    }),
  );

  it.effect.each([
    { name: "has no version", line: ATTACH },
    { name: "has another version", line: ATTACH_WITH_VERSION.replace("abc1234", "def5678") },
  ])("starts Node alone when the attach line $name", ({ line }) =>
    Effect.gen(function* () {
      const fakes = yield* makeFakes;
      yield* Queue.offer(fakes.ortresdOut, line);
      const run = yield* runWithFakes(fakes, { expectedVersion: EXPECTED_VERSION });
      yield* yieldMany;

      assert.deepEqual(yield* Ref.get(fakes.fallbacks), ["version-mismatch"]);
      assert.isTrue(yield* Deferred.isDone(fakes.ortresdStdinClosed));
      const [node] = yield* nodeCommands(fakes);
      assert.strictEqual(node!.options.env, nodeConfig.env);
      yield* Deferred.succeed(fakes.nodeExit, ChildProcessSpawner.ExitCode(0));
      assert.deepEqual(yield* Fiber.join(run), { code: Option.some(0), reason: "code=0" });
    }),
  );

  it.effect("runs behind ortresd when the attach line has the expected version", () =>
    Effect.gen(function* () {
      const fakes = yield* makeFakes;
      yield* Queue.offer(fakes.ortresdOut, ATTACH_WITH_VERSION);
      const run = yield* runWithFakes(fakes, { expectedVersion: EXPECTED_VERSION });
      yield* yieldMany;

      assert.deepEqual(yield* Ref.get(fakes.fallbacks), []);
      const [node] = yield* nodeCommands(fakes);
      assert.equal(node!.options.env?.ORTRES_SIDECAR_PORT, "41001");
      yield* Deferred.succeed(fakes.nodeExit, ChildProcessSpawner.ExitCode(0));
      yield* Fiber.join(run);
    }),
  );

  const crashAfterReady = (fakes: Fakes) =>
    Effect.gen(function* () {
      yield* Queue.offer(fakes.nodeOut, LISTEN);
      yield* Queue.offer(fakes.ortresdOut, 'ORTRESD_READY {"port":3773}');
      yield* Deferred.succeed(fakes.nodeReady, undefined);
      yield* yieldMany;
      yield* Deferred.succeed(fakes.ortresdExit, ChildProcessSpawner.ExitCode(1));
    });

  it.effect("the first crash after ready stops the pair without falling back", () =>
    Effect.gen(function* () {
      const crashes = yield* Ref.make<ReadonlyArray<number>>([]);
      const first = yield* makeFakes;
      yield* Queue.offer(first.ortresdOut, ATTACH);
      const firstRun = yield* runWithFakes(first, { ortresdCrashes: crashes });
      yield* yieldMany;
      yield* crashAfterReady(first);
      assert.deepEqual(yield* Fiber.join(firstRun), {
        code: Option.none(),
        reason: "ortresd crashed; restarting the pair",
      });
      assert.deepEqual(yield* Ref.get(first.fallbacks), []);
      assert.isTrue(yield* Ref.get(first.nodeKilled), "Node must be stopped");

      // The second crash within ten minutes falls back.
      yield* TestClock.adjust(Duration.minutes(9));
      const second = yield* makeFakes;
      yield* Queue.offer(second.ortresdOut, ATTACH);
      const secondRun = yield* runWithFakes(second, { ortresdCrashes: crashes });
      yield* yieldMany;
      yield* crashAfterReady(second);
      assert.deepEqual(yield* Fiber.join(secondRun), {
        code: Option.none(),
        reason: "ortresd fallback: crashed",
      });
      assert.deepEqual(yield* Ref.get(second.fallbacks), ["crashed"]);
    }),
  );
});
