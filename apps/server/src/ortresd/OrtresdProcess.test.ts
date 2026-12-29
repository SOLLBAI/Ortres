// @effect-diagnostics nodeBuiltinImport:off -- Another process's lock is taken with SQLite itself.
import * as NodeSqlite from "node:sqlite";

import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, describe, it } from "@effect/vitest";
import * as HostProcess from "@ortres/shared/HostProcess";
import { VERSION_FILE } from "@ortres/shared/ortresdAttach";
import type * as Cause from "effect/Cause";
import * as ConfigProvider from "effect/ConfigProvider";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Fiber from "effect/Fiber";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Logger from "effect/Logger";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as PlatformError from "effect/PlatformError";
import * as Queue from "effect/Queue";
import * as Redacted from "effect/Redacted";
import * as Sink from "effect/Sink";
import * as Stream from "effect/Stream";
import * as TestClock from "effect/testing/TestClock";
import { ChildProcess, ChildProcessSpawner } from "effect/process";

import packageJson from "../../package.json" with { type: "json" };
import { ServiceLauncherHostProcess } from "../cloud/serviceLauncherClient.ts";
import {
  ORCHESTRATION_LOCK_FILE,
  ORTRESD_LOCK_FILE,
  SERVICE_LAUNCHER_CONTEXT_ENV,
  SERVICE_LAUNCHER_PROTOCOL,
} from "../cloud/serviceProtocol.ts";
import * as ProcessRunner from "../processRunner.ts";
import * as ServerOwnership from "../serverOwnership.ts";
import { SidecarConfig, SidecarHost, type SidecarListen } from "../sidecar.ts";
import * as OrtresdProcess from "./OrtresdProcess.ts";

const SECRET = "ab".repeat(32);
const attachLine = (version = "0.1.0", more = "") =>
  `ORTRESD_ATTACH {"internalPort":41001,"ortresdUrl":"ws://127.0.0.1:41002/internal","secret":"${SECRET}","version":"${version}"${more}}`;

const listen: SidecarListen = {
  host: "0.0.0.0",
  port: 0,
  privateNetworkOnly: false,
  mtls: false,
  tls: { certPath: null, keyPath: null, caPath: null },
  homeDir: "/h",
  stateDir: "/h/u",
  secretsDir: "/h/u/secrets",
  mtlsDir: "/h/u/mtls",
  dbPath: "/h/u/statev2.sqlite",
  migrationHead: 1,
  gitCommand: null,
  collationLocale: "en-US",
  managedPolicy: false,
  marketplaceLibraryDir: "/h/library",
  marketplaceCatalog: null,
  cwd: "/w",
  serverSelfUpdate: null,
  serverFacts: {
    mode: "web",
    development: false,
    tailscaleServeEnabled: false,
    tailscaleServePort: 443,
    desktopAppUpdate: false,
    version: "0.0.0",
    architecture: "x64",
    process: {
      executablePath: "/usr/bin/node",
      arguments: [],
      isExecutable: false,
      invokedAs: "",
      workingDirectory: "/w",
      homeDirectory: "/h",
    },
  },
};

interface Ortresd {
  readonly command: ChildProcess.StandardCommand;
  readonly out: Queue.Queue<string, Cause.Done>;
  readonly exit: Deferred.Deferred<ChildProcessSpawner.ExitCode>;
  stdin: string;
}

type Behavior = { readonly first: string } | { readonly exits: number } | "spawn-fails";

const makeHarness = Effect.fn(function* (options?: { readonly released?: boolean }) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const root = yield* fs.makeTempDirectoryScoped({ prefix: "ortres-ortresd-process-" });
  const stateDir = path.join(root, "userdata");
  yield* fs.makeDirectory(stateDir);
  const released = path.join(root, "released");
  const built = path.join(root, "built");
  const folder = options?.released === true ? released : built;
  yield* fs.makeDirectory(folder);
  yield* fs.writeFileString(path.join(folder, "ortresd"), "");
  const started: Array<Ortresd> = [];
  const spawned = yield* Queue.unbounded<Ortresd>();
  const logs: Array<string> = [];
  const state: { behavior: Behavior; env: NodeJS.ProcessEnv } = {
    behavior: { first: attachLine() },
    env: { ORTRES_ORTRESD: "1", PATH: "/bin" },
  };
  const spawn = Effect.fnUntraced(function* (command: ChildProcess.Command) {
    if (!ChildProcess.isStandardCommand(command)) return yield* Effect.die("unexpected command");
    const ortresd: Ortresd = {
      command,
      out: yield* Queue.unbounded<string, Cause.Done>(),
      exit: yield* Deferred.make<ChildProcessSpawner.ExitCode>(),
      stdin: "",
    };
    started.push(ortresd);
    const { behavior } = state;
    if (behavior === "spawn-fails") {
      return yield* PlatformError.systemError({
        _tag: "NotFound",
        module: "ChildProcess",
        method: "spawn",
      });
    }
    yield* Queue.offer(spawned, ortresd);
    if (typeof behavior === "object" && "first" in behavior) {
      yield* Queue.offer(ortresd.out, behavior.first);
    }
    if (typeof behavior === "object" && "exits" in behavior) {
      yield* Deferred.succeed(ortresd.exit, ChildProcessSpawner.ExitCode(behavior.exits));
    }
    const { stdin } = command.options;
    if (!Stream.isStream(stdin)) return yield* Effect.die("ortresd stdin must be a stream");
    yield* stdin.pipe(
      Stream.decodeText(),
      Stream.runForEach((text) =>
        Effect.sync(() => {
          ortresd.stdin += text;
        }),
      ),
      Effect.ignore,
      Effect.andThen(Deferred.succeed(ortresd.exit, ChildProcessSpawner.ExitCode(0))),
      Effect.forkScoped,
    );
    return ChildProcessSpawner.makeHandle({
      pid: ChildProcessSpawner.ProcessId(200),
      stdout: Stream.fromQueue(ortresd.out).pipe(
        Stream.map((line) => `${line}\n`),
        Stream.encodeText,
        Stream.interruptWhen(Deferred.await(ortresd.exit)),
      ),
      stderr: Stream.empty,
      all: Stream.empty,
      exitCode: Deferred.await(ortresd.exit),
      isRunning: Effect.succeed(true),
      kill: () => Effect.asVoid(Deferred.succeed(ortresd.exit, ChildProcessSpawner.ExitCode(143))),
      stdin: Sink.drain,
      getInputFd: () => Sink.drain,
      getOutputFd: () => Stream.empty,
      unref: Effect.succeed(Effect.void),
    });
  });
  const provide = <A, E, R>(effect: Effect.Effect<A, E, R>) =>
    effect.pipe(
      Effect.provideService(OrtresdProcess.OrtresdFolders, { released, built: [built] }),
      Effect.provideService(HostProcess.Environment, state.env),
      Effect.provideService(HostProcess.Platform, "linux"),
      Effect.provideService(ServiceLauncherHostProcess, {
        connected: true,
        send: () => true,
        on: () => undefined,
        off: () => undefined,
      }),
      Effect.provide([
        Layer.succeed(ChildProcessSpawner.ChildProcessSpawner, ChildProcessSpawner.make(spawn)),
        ConfigProvider.layer(ConfigProvider.fromEnv({ env: { ...state.env } as never })),
        Logger.layer([Logger.make((entry) => void logs.push(String(entry.message)))]),
      ]),
    );
  const config = {
    mode: "web" as const,
    stateDir,
    serverRuntimeStatePath: path.join(stateDir, "server-runtime.json"),
  };
  return {
    folder,
    stateDir,
    /** The next ortresd nobody asked for yet, once it is started. */
    spawned: Queue.take(spawned),
    started,
    logs,
    state,
    config,
    recordPath: path.join(stateDir, "ortresd-server.json"),
    run: <A, E, R>(
      serve: Effect.Effect<A, E, R>,
      changes?: Partial<Parameters<typeof OrtresdProcess.run>[0]>,
    ) => provide(OrtresdProcess.run({ ...config, ...changes }, serve, { exit: () => undefined })),
    preflight: () => provide(OrtresdProcess.startProblem()),
  };
});

/** What a server sees of an ortresd in front of it. */
const seen = Effect.map(SidecarConfig, ({ port, secret }) => ({
  port: Option.getOrUndefined(port),
  secret: Option.getOrUndefined(Option.map(secret, Redacted.value)),
}));
const alone = { port: undefined, secret: undefined };

/** Runs a server that serves until its ortresd is gone, and hands over once it listens. */
const runUntilLost = Effect.fn(function* (harness: Effect.Success<ReturnType<typeof makeHarness>>) {
  const listening = yield* Deferred.make<void>();
  const run = yield* harness
    .run(
      Effect.gen(function* () {
        yield* (yield* SidecarHost).listening(listen);
        yield* Deferred.succeed(listening, undefined);
        return yield* Effect.never;
      }),
    )
    .pipe(Effect.exit, Effect.forkChild);
  yield* Deferred.await(listening);
  return { run, ortresd: yield* harness.spawned };
});

const crash = Effect.fn(function* (harness: Effect.Success<ReturnType<typeof makeHarness>>) {
  const { run, ortresd } = yield* runUntilLost(harness);
  yield* Queue.offer(ortresd.out, 'ORTRESD_READY {"port":3773}');
  yield* Deferred.succeed(ortresd.exit, ChildProcessSpawner.ExitCode(101));
  const error = Exit.findErrorOption(yield* Fiber.join(run));
  return Option.getOrThrow(error) as OrtresdProcess.OrtresdLostError;
});

/** Lets the time pass in steps, so a wait that sleeps again and again never misses one. */
const joinWithTime = <A, E>(fiber: Fiber.Fiber<A, E>) =>
  Fiber.join(fiber).pipe(Effect.raceFirst(Effect.forever(TestClock.adjust("250 millis"))));

/** Holds a lock as another process would, until closed. */
const holdLock = (file: string) => {
  const db = new NodeSqlite.DatabaseSync(file);
  db.exec("BEGIN EXCLUSIVE");
  return db;
};

const trialContext = JSON.stringify({
  protocol: SERVICE_LAUNCHER_PROTOCOL,
  childVersion: packageJson.version,
  update: {
    id: "update-1",
    fromVersion: "0.0.1",
    targetVersion: packageJson.version,
    dbPath: "/h/u/statev2.sqlite",
    status: "pending",
  },
});

describe("OrtresdProcess.run", () => {
  it.layer(NodeServices.layer)((it) => {
    it.effect("starts no ortresd unless the switch turns it on", () =>
      Effect.gen(function* () {
        const harness = yield* makeHarness();
        for (const value of [undefined, "", "0", "off", "maybe"]) {
          harness.state.env = value === undefined ? {} : { ORTRES_ORTRESD: value };
          assert.deepStrictEqual(yield* harness.run(seen), alone);
        }
        assert.strictEqual(harness.started.length, 0);
        assert.deepStrictEqual(harness.logs, []);
      }),
    );

    it.effect("starts no second ortresd behind the one of a parent", () =>
      Effect.gen(function* () {
        const harness = yield* makeHarness();
        harness.state.env = {
          ...harness.state.env,
          ORTRES_SIDECAR_PORT: "5123",
          ORTRES_SIDECAR_SECRET: "parent",
        };
        assert.deepStrictEqual(yield* harness.run(seen), { port: 5123, secret: "parent" });
        assert.strictEqual(harness.started.length, 0);
      }),
    );

    it.effect("names the public port behind the ortresd of the desktop app, not its own", () =>
      Effect.gen(function* () {
        const harness = yield* makeHarness();
        const publicListener = (port: number) =>
          harness.run(
            Effect.gen(function* () {
              const host = yield* SidecarHost;
              yield* host.listening({ ...listen, port });
              return yield* host.publicListener;
            }),
            { mode: "desktop" },
          );
        assert.isUndefined(yield* publicListener(3773));
        harness.state.env = { ...harness.state.env, ORTRES_SIDECAR_PORT: "41001" };
        assert.deepStrictEqual(yield* publicListener(3773), { host: "0.0.0.0", port: 3773 });
        assert.isUndefined(yield* publicListener(0));
        assert.strictEqual(harness.started.length, 0);
      }),
    );

    it.effect("leaves a server of the desktop app alone, also after its fallback", () =>
      Effect.gen(function* () {
        const harness = yield* makeHarness();
        assert.deepStrictEqual(yield* harness.run(seen, { mode: "desktop" }), alone);
        assert.strictEqual(harness.started.length, 0);
      }),
    );

    it.effect("starts none beside a server that owns the home", () =>
      Effect.gen(function* () {
        const harness = yield* makeHarness();
        const path = yield* Path.Path;
        const owner = holdLock(path.join(harness.stateDir, "server-owner.sqlite"));
        const ortresd = holdLock(path.join(harness.stateDir, ORTRESD_LOCK_FILE));
        assert.deepStrictEqual(yield* harness.run(seen), alone);
        assert.strictEqual(harness.started.length, 0);
        ortresd.close();
        owner.close();
      }),
    );

    it.effect("serves behind one ortresd and ends it with the server", () =>
      Effect.gen(function* () {
        const harness = yield* makeHarness();
        const path = yield* Path.Path;
        harness.state.env = { ...harness.state.env, [SERVICE_LAUNCHER_CONTEXT_ENV]: trialContext };
        const served = yield* harness
          .run(
            Effect.gen(function* () {
              const host = yield* SidecarHost;
              yield* host.listening(listen);
              yield* host.ready;
              return { ...(yield* seen), listener: yield* host.publicListener };
            }),
          )
          .pipe(Effect.forkChild);
        const ortresd = yield* harness.spawned;
        assert.isUndefined(served.pollUnsafe());
        yield* Queue.offer(ortresd.out, 'ORTRESD_READY {"port":3774}');
        assert.deepStrictEqual(yield* Fiber.join(served), {
          port: 41001,
          secret: SECRET,
          listener: { host: "0.0.0.0", port: 3774 },
        });
        assert.strictEqual(harness.started.length, 1);
        assert.strictEqual(ortresd.stdin, `ORTRES_SIDECAR_LISTEN ${JSON.stringify(listen)}\n`);
        assert.strictEqual(yield* Deferred.await(ortresd.exit), 0);

        const { args, options } = ortresd.command;
        assert.deepStrictEqual(args, [
          "--attach",
          "--lock",
          path.join(harness.stateDir, ORTRESD_LOCK_FILE),
        ]);
        assert.deepStrictEqual(options.env, { ORTRES_ORTRESD: "1", PATH: "/bin" });
        assert.isFalse(options.extendEnv);
      }),
    );

    it.effect("runs a matching pair and a build without a version, and no other pair", () =>
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        const path = yield* Path.Path;
        const cases = [
          { released: false, file: undefined, printed: "0.1.0", runs: true },
          { released: false, file: "0.1.0", printed: "0.1.0", runs: true },
          { released: true, file: "0.1.0+abc", printed: "0.1.0+abc", runs: true },
          { released: true, file: "0.1.0+abc", printed: "0.1.0+def", runs: false },
          { released: true, file: "0.1.0+abc", printed: "0.1.0", runs: false },
          { released: true, file: undefined, printed: "0.1.0", runs: false },
        ];
        for (const { released, file, printed, runs } of cases) {
          const harness = yield* makeHarness({ released });
          harness.state.behavior = { first: attachLine(printed) };
          if (file !== undefined) {
            yield* fs.writeFileString(
              path.join(harness.folder, VERSION_FILE),
              JSON.stringify({ version: file }),
            );
          }
          const label = `${file} and ${printed}`;
          assert.strictEqual((yield* harness.run(seen)).port, runs ? 41001 : undefined, label);
        }
      }),
    );

    it.effect(
      "runs without ortresd when it does not start, says what is missing, tries again",
      () =>
        Effect.gen(function* () {
          const harness = yield* makeHarness();
          for (const behavior of [
            "spawn-fails",
            { exits: 1 },
            { first: "ORTRESD_ATTACH {" },
          ] as const) {
            harness.state.behavior = behavior;
            harness.logs.length = 0;
            assert.deepStrictEqual(yield* harness.run(seen), alone);
            assert.include(harness.logs.join("\n"), "Terminals, devices, local model engines");
          }
          harness.state.behavior = { first: attachLine() };
          assert.strictEqual((yield* harness.run(seen)).port, 41001);
        }),
    );

    it.effect("serves mTLS behind ortresd only when that one signs clients in", () =>
      Effect.gen(function* () {
        const harness = yield* makeHarness();
        const runMtls = harness.run(seen, { mtlsEnabled: true });
        assert.deepStrictEqual(yield* runMtls, alone);
        assert.strictEqual(harness.started.length, 0);

        harness.state.env = { ...harness.state.env, ORTRES_RUST_AUTH: "1" };
        for (const said of ["", ',"mtls":false']) {
          harness.state.behavior = { first: attachLine("0.1.0", said) };
          harness.logs.length = 0;
          assert.deepStrictEqual(yield* harness.run(seen, { tlsCertPath: "/c" }), alone);
          assert.include(harness.logs.join("\n"), "it cannot serve local mTLS yet");
          const exit = harness.started.at(-1)?.exit;
          assert.isTrue(exit !== undefined && (yield* Deferred.isDone(exit)), "it was ended");
        }
        harness.state.behavior = { first: attachLine("0.1.0", ',"mtls":true') };
        assert.strictEqual((yield* harness.run(seen, { mtlsEnabled: true })).port, 41001);
      }),
    );

    it.effect("ends after a crash, and runs without ortresd after the second in ten minutes", () =>
      Effect.gen(function* () {
        const harness = yield* makeHarness();
        const fs = yield* FileSystem.FileSystem;
        const first = yield* crash(harness);
        assert.strictEqual(first._tag, "OrtresdLostError");
        assert.include(first.message, "Start the server again.");
        assert.isFalse(first.fallback);
        yield* TestClock.adjust("11 minutes");
        assert.isFalse((yield* crash(harness)).fallback);
        assert.isTrue((yield* crash(harness)).fallback);

        const starts = harness.started.length;
        assert.deepStrictEqual(yield* harness.run(seen), alone);
        assert.strictEqual(harness.started.length, starts);
        assert.include(harness.logs.at(-1), "Terminals, devices, local model engines");
        assert.include(harness.logs.at(-1), "ORTRES_ORTRESD=0");
        const record = yield* fs.readFileString(harness.recordPath);
        assert.notInclude(record + harness.logs.join("\n"), SECRET);
      }),
    );

    it.effect("tries ortresd again with another version, and once the switch was off", () =>
      Effect.gen(function* () {
        const harness = yield* makeHarness();
        const fs = yield* FileSystem.FileSystem;
        const write = (version: string) =>
          fs.writeFileString(
            harness.recordPath,
            JSON.stringify({ version, failures: [0], fallback: "crashed" }),
          );
        yield* write(packageJson.version);
        assert.deepStrictEqual(yield* harness.run(seen), alone);
        yield* write("0.0.1");
        assert.strictEqual((yield* harness.run(seen)).port, 41001);

        yield* write(packageJson.version);
        const { env } = harness.state;
        harness.state.env = { ...env, ORTRES_ORTRESD: "0" };
        assert.deepStrictEqual(yield* harness.run(seen), alone);
        harness.state.env = env;
        assert.strictEqual((yield* harness.run(seen)).port, 41001);
      }),
    );

    it.effect("counts an ortresd that never opens the public port as lost", () =>
      Effect.gen(function* () {
        const harness = yield* makeHarness();
        const { run } = yield* runUntilLost(harness);
        yield* TestClock.adjust("30 seconds");
        const error = Option.getOrThrow(Exit.findErrorOption(yield* Fiber.join(run)));
        assert.include(error.message, "ready-timeout");
      }),
    );

    it.effect("stops with an ortresd that was told to stop, and records nothing", () =>
      Effect.gen(function* () {
        const harness = yield* makeHarness();
        const fs = yield* FileSystem.FileSystem;
        const { run, ortresd } = yield* runUntilLost(harness);
        yield* Deferred.succeed(ortresd.exit, ChildProcessSpawner.ExitCode(0));
        const exit = yield* Fiber.join(run);
        assert.isTrue(Exit.hasInterrupts(exit));
        assert.isFalse(yield* fs.exists(harness.recordPath));
      }),
    );

    it.effect("fails an update's first start instead of running it without ortresd", () =>
      Effect.gen(function* () {
        const harness = yield* makeHarness();
        const fs = yield* FileSystem.FileSystem;
        harness.state.env = { ...harness.state.env, [SERVICE_LAUNCHER_CONTEXT_ENV]: trialContext };
        harness.state.behavior = "spawn-fails";
        const error = yield* harness.run(seen).pipe(Effect.flip);
        assert.strictEqual(error._tag, "OrtresdTrialError");

        harness.state.behavior = { first: attachLine() };
        assert.isTrue((yield* crash(harness)).managed);
        assert.isFalse(yield* fs.exists(harness.recordPath));
      }),
    );

    it.effect("opens nothing while the last server's ortresd still runs", () =>
      Effect.gen(function* () {
        const harness = yield* makeHarness();
        const path = yield* Path.Path;
        const lockPath = path.join(harness.stateDir, ORTRESD_LOCK_FILE);
        // With the switch off too: the last server may have had it on.
        for (const value of ["1", "0"]) {
          harness.state.env = { ORTRES_ORTRESD: value };
          let served = false;
          const serve = Effect.sync(() => {
            served = true;
          });
          const last = holdLock(lockPath);
          const starts = harness.started.length;
          const patient = yield* harness.run(serve).pipe(Effect.forkChild);
          yield* TestClock.adjust("5 seconds");
          assert.isFalse(served);
          assert.strictEqual(harness.started.length, starts);
          last.close();
          yield* joinWithTime(patient);
          assert.isTrue(served);

          served = false;
          const stuck = holdLock(lockPath);
          const refused = yield* harness.run(serve).pipe(Effect.flip, Effect.forkChild);
          assert.strictEqual((yield* joinWithTime(refused))._tag, "OrtresdStillRunningError");
          assert.isFalse(served);
          stuck.close();
        }
      }),
    );

    it.effect("waits for both locks of the last ortresd, and for none of its own", () =>
      Effect.gen(function* () {
        const harness = yield* makeHarness();
        const path = yield* Path.Path;
        const ortresdLock = path.join(harness.stateDir, ORTRESD_LOCK_FILE);
        const threadsLock = path.join(harness.stateDir, ORCHESTRATION_LOCK_FILE);
        const steps: Array<string> = [];
        const last = [holdLock(ortresdLock), holdLock(threadsLock)] as const;
        const run = yield* harness
          .run(
            Effect.gen(function* () {
              // As the ortresd of this server does from its start on.
              const own = holdLock(ortresdLock);
              steps.push("started");
              yield* Effect.scoped(
                ServerOwnership.acquireServerOwnership(harness.config.serverRuntimeStatePath),
              );
              steps.push("owned");
              own.close();
            }).pipe(Effect.provide([ProcessRunner.layer, NodeCrypto.layer])),
          )
          .pipe(Effect.forkChild);
        yield* TestClock.adjust("2 seconds");
        assert.deepStrictEqual(steps, []);
        last[0].close();
        while (steps.length === 0) yield* TestClock.adjust("250 millis");
        yield* TestClock.adjust("2 seconds");
        assert.deepStrictEqual(steps, ["started"]);
        last[1].close();
        yield* joinWithTime(run);
        assert.deepStrictEqual(steps, ["started", "owned"]);
      }),
    );

    it.effect("lets a server of the desktop app wait for the ortresd of a last t3", () =>
      Effect.gen(function* () {
        const harness = yield* makeHarness();
        const path = yield* Path.Path;
        const last = holdLock(path.join(harness.stateDir, ORTRESD_LOCK_FILE));
        const run = yield* harness.run(seen, { mode: "desktop" }).pipe(Effect.forkChild);
        yield* TestClock.adjust("2 seconds");
        assert.isUndefined(run.pollUnsafe());
        last.close();
        assert.deepStrictEqual(yield* joinWithTime(run), alone);
        assert.strictEqual(harness.started.length, 0);
      }),
    );

    it.effect("does not serve alone when ortresd finds the lock taken", () =>
      Effect.gen(function* () {
        const harness = yield* makeHarness();
        harness.state.behavior = { exits: 67 };
        const error = yield* harness.run(seen).pipe(Effect.flip);
        assert.strictEqual(error._tag, "OrtresdStillRunningError");
      }),
    );
  });
});

describe("OrtresdProcess.startProblem", () => {
  it.layer(NodeServices.layer)((it) => {
    it.effect("names why the new version's ortresd does not start, without taking the lock", () =>
      Effect.gen(function* () {
        const harness = yield* makeHarness();
        assert.isUndefined(yield* harness.preflight());
        assert.deepStrictEqual(harness.started[0]?.command.args, ["--attach"]);
        harness.state.behavior = { exits: 127 };
        assert.strictEqual(yield* harness.preflight(), "exit-early");
        harness.state.env = {};
        assert.isUndefined(yield* harness.preflight());
        assert.strictEqual(harness.started.length, 2);
      }),
    );

    it.effect("has no objection to a build that does not include ortresd", () =>
      Effect.gen(function* () {
        const harness = yield* makeHarness();
        const fs = yield* FileSystem.FileSystem;
        yield* fs.remove(harness.folder, { recursive: true });
        assert.isUndefined(yield* harness.preflight());
      }),
    );
  });
});
