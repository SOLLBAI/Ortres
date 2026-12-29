// @effect-diagnostics nodeBuiltinImport:off -- Only this says whether this is a packaged executable.
/**
 * Starts ortresd in front of this server when nothing in front of it did: for `t3 serve`, the
 * background service and SSH hosts. Off unless SWITCH_ENV turns it on. This process stays the
 * service launcher's child, whose IPC channel an update needs, and ortresd ends when its stdin
 * closes, so however this process goes, ortresd follows.
 */
import * as NodeSea from "node:sea";

import { writeFileStringAtomically } from "@ortres/shared/atomicWrite";
import * as HostProcess from "@ortres/shared/HostProcess";
import * as OrtresdAttach from "@ortres/shared/ortresdAttach";
import { SERVER_EXIT_CODE_STATE_DIR_OWNED } from "@ortres/contracts";
import * as Clock from "effect/Clock";
import * as Console from "effect/Console";
import * as Context from "effect/Context";
import * as Deferred from "effect/Deferred";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Ref from "effect/Ref";
import * as Runtime from "effect/Runtime";
import * as Schema from "effect/Schema";

import packageJson from "../../package.json" with { type: "json" };
import { isMtlsEnabled } from "../auth/MtlsServer.ts";
import { resolveServiceLauncherMode } from "../cloud/serviceLauncherClient.ts";
import { ORTRESD_LOCK_FILE, SERVICE_LAUNCHER_CONTEXT_ENV } from "../cloud/serviceProtocol.ts";
import type * as ServerConfig from "../config.ts";
import { isLockHeld, isServerOwnershipHeld } from "../serverOwnership.ts";
import {
  SidecarConfig,
  SidecarHost,
  type SidecarListen,
  sidecarListenLine,
  wantsOrtresdSignIn,
} from "../sidecar.ts";
import { layerSidecarEnv } from "../sidecarEnv.ts";

export const SWITCH_ENV = OrtresdAttach.SWITCH_ENV;
const RECORD_FILE = "ortresd-server.json";

// A server can start while the whole machine does.
const ATTACH_TIMEOUT = Duration.seconds(20);
const READY_TIMEOUT = Duration.seconds(30);
/** ortresd gives the agents, devices and engines it runs 10 s, and its own threads 2 s more. */
const ORTRESD_STOP_LIMIT = Duration.seconds(15);
const SERVER_STOP_LIMIT = Duration.seconds(10);

const NO_MTLS = "it cannot serve local mTLS yet";

/** What `Record.fallback` and the log name; never a path or a secret. */
type LossReason = ReturnType<typeof OrtresdAttach.reasonForExit> | "ready-timeout";

/** Why the last ortresd processes behind this version ended, kept across restarts of the server. */
const Record = Schema.Struct({
  version: Schema.String,
  failures: Schema.Array(Schema.Number),
  /** Set once this version runs without ortresd. */
  fallback: Schema.NullOr(Schema.String),
});
type Record = typeof Record.Type;
const RecordJson = Schema.fromJsonString(Record);
const decodeRecord = Schema.decodeUnknownOption(RecordJson);
const encodeRecord = Schema.encodeEffect(RecordJson);

/** ortresd of the last server still has the database open. Nothing was opened here. */
export class OrtresdStillRunningError extends Schema.TaggedError<OrtresdStillRunningError>()(
  "OrtresdStillRunningError",
  { stateDir: Schema.String },
) {
  // The service launcher waits on this code and tries again, rather than end or roll back.
  override readonly [Runtime.errorExitCode] = SERVER_EXIT_CODE_STATE_DIR_OWNED;

  override get message(): string {
    return `The Rust server (ortresd) of the last Ortres server on ${this.stateDir} is still stopping. Try again in a moment.`;
  }
}

export class OrtresdTrialError extends Schema.TaggedError<OrtresdTrialError>()(
  "OrtresdTrialError",
  { reason: Schema.String },
) {
  override get message(): string {
    return `The updated server cannot start its Rust server (${this.reason}), so the update is undone.`;
  }
}

export class OrtresdLostError extends Schema.TaggedError<OrtresdLostError>()("OrtresdLostError", {
  reason: Schema.String,
  managed: Schema.Boolean,
  fallback: Schema.Boolean,
}) {
  override get message(): string {
    return [
      `Ortres's Rust server (ortresd) stopped (${this.reason}), and this server cannot go on without it.`,
      this.fallback
        ? `That happened ${OrtresdAttach.CRASHES_BEFORE_FALLBACK} times within ${Duration.toMinutes(OrtresdAttach.CRASH_WINDOW)} minutes, so t3@${packageJson.version} starts without it from now on.`
        : undefined,
      this.managed ? "The background service starts it again." : "Start the server again.",
    ]
      .filter((sentence) => sentence !== undefined)
      .join(" ");
  }
}

interface Binary {
  readonly path: string;
  /** Undefined only for a build from this repository without VERSION_FILE, which skips the check. */
  readonly expectedVersion: string | undefined;
}

/** Folders that may hold ortresd: beside `t3` in a release, else this repository's builds. */
export const OrtresdFolders = Context.Reference<{
  readonly released: string;
  readonly built: ReadonlyArray<string>;
}>("ortres/ortresd/OrtresdProcess/Folders", {
  defaultValue: () => ({
    released: `${import.meta.dirname}/ortresd`,
    // From apps/server/src/ortresd, and from the bundle in apps/server/dist.
    built: NodeSea.isSea()
      ? []
      : ["../../../..", "../../.."].flatMap((root) =>
          ["release", "debug"].map(
            (profile) => `${import.meta.dirname}/${root}/rust/target/${profile}`,
          ),
        ),
  }),
});

const findBinary = Effect.fn("OrtresdProcess.findBinary")(function* (): Effect.fn.Return<
  Binary | "not-included" | "version-unknown",
  never,
  FileSystem.FileSystem | Path.Path
> {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const environment = yield* HostProcess.Environment;
  const name = OrtresdAttach.binaryName(yield* HostProcess.Platform);
  const { released, built } = yield* OrtresdFolders;
  const override = environment.ORTRES_ORTRESD_PATH?.trim();
  const candidates = [
    ...(override ? [{ file: path.resolve(override), released: false }] : []),
    { file: path.resolve(released, name), released: true },
    ...built.map((folder) => ({ file: path.resolve(folder, name), released: false })),
  ];
  for (const candidate of candidates) {
    if (!(yield* fs.exists(candidate.file).pipe(Effect.orElseSucceed(() => false)))) continue;
    const versionFile = path.join(path.dirname(candidate.file), OrtresdAttach.VERSION_FILE);
    const hasVersion = yield* fs.exists(versionFile).pipe(Effect.orElseSucceed(() => true));
    if (!hasVersion && !candidate.released) {
      return { path: candidate.file, expectedVersion: undefined };
    }
    const expected = yield* fs.readFileString(versionFile).pipe(
      Effect.map(OrtresdAttach.parseExpectedVersion),
      Effect.orElseSucceed(() => Option.none<string>()),
    );
    return Option.isNone(expected)
      ? "version-unknown"
      : { path: candidate.file, expectedVersion: expected.value };
  }
  return "not-included";
});

const startBinary = Effect.fn("OrtresdProcess.startBinary")(function* (
  binary: Binary,
  options: {
    readonly lockPath?: string;
    readonly onWarning: (message: string) => Effect.Effect<void>;
  },
) {
  // The launcher's context is this process's alone.
  const { [SERVICE_LAUNCHER_CONTEXT_ENV]: _, ...env } = yield* HostProcess.Environment;
  return yield* OrtresdAttach.start(binary.path, {
    env,
    attachTimeout: ATTACH_TIMEOUT,
    shutdownGrace: ORTRESD_STOP_LIMIT,
    expectedVersion: binary.expectedVersion,
    ...options,
    onStderrLine: (line) => Console.error(`[ortresd] ${line}`),
  });
});

const switchedOn = Effect.map(
  HostProcess.Environment,
  (environment) => OrtresdAttach.readSwitch(environment[SWITCH_ENV]) === "on",
);

/**
 * For the preflight of an update: why this version's ortresd does not run on this machine, or
 * undefined when it does, is not wanted or is not part of this build. It opens no public port and
 * no database, so it may run beside the live server.
 */
export const startProblem = Effect.fn("OrtresdProcess.startProblem")(function* () {
  if (!(yield* switchedOn)) return undefined;
  const binary = yield* findBinary();
  if (binary === "not-included") return undefined;
  if (binary === "version-unknown") return binary;
  // Stdout is for the answer alone.
  return yield* startBinary(binary, { onWarning: (message) => Console.error(message) }).pipe(
    Effect.as(undefined),
    Effect.catchTags({ OrtresdStartError: (error) => Effect.succeed(error.reason) }),
    Effect.scoped,
  );
});

const readRecord = Effect.fn("OrtresdProcess.readRecord")(function* (recordPath: string) {
  const fs = yield* FileSystem.FileSystem;
  const text = yield* fs.readFileString(recordPath).pipe(Effect.option);
  return Option.flatMap(text, decodeRecord).pipe(
    // Another version gets its own chances.
    Option.filter((record) => record.version === packageJson.version),
    Option.getOrElse((): Record => ({
      version: packageJson.version,
      failures: [],
      fallback: null,
    })),
  );
});

/** Records that ortresd was lost; true once this version is to run without it. */
const recordLoss = Effect.fn("OrtresdProcess.recordLoss")(
  function* (recordPath: string, reason: LossReason) {
    const now = yield* Clock.currentTimeMillis;
    const earlier = (yield* readRecord(recordPath)).failures.filter(
      (at) => now - at < Duration.toMillis(OrtresdAttach.CRASH_WINDOW),
    );
    const failures = [...earlier, now];
    const fallback = failures.length >= OrtresdAttach.CRASHES_BEFORE_FALLBACK;
    yield* writeFileStringAtomically({
      filePath: recordPath,
      contents: `${yield* encodeRecord({
        version: packageJson.version,
        failures,
        fallback: fallback ? reason : null,
      })}\n`,
    });
    return fallback;
  },
  Effect.catch((cause) =>
    Effect.logWarning("Could not record that ortresd stopped", { cause }).pipe(Effect.as(false)),
  ),
);

const logWithout = (reason: string, retry?: string) =>
  Effect.logWarning(
    [
      `Running without Ortres's Rust server (${reason}).`,
      "Terminals, devices, local model engines, the resource monitor and the list of running dev servers are not available.",
      ...(retry === undefined ? [] : [retry]),
    ].join(" "),
  );

/** The last server's ortresd can outlive it by some seconds, and still write to the database. */
const awaitPreviousOrtresd = Effect.fn("OrtresdProcess.awaitPreviousOrtresd")(function* (
  lockPath: string,
  stateDir: string,
) {
  const held = Effect.sync(() => isLockHeld(lockPath));
  if (!(yield* held)) return;
  const waitUntil = (yield* Clock.currentTimeMillis) + Duration.toMillis(ORTRESD_STOP_LIMIT);
  while (yield* held) {
    if ((yield* Clock.currentTimeMillis) >= waitUntil) {
      return yield* new OrtresdStillRunningError({ stateDir });
    }
    // On Windows, SQLite blocks this thread for some 30 ms to look at a locked file.
    yield* Effect.sleep("250 millis");
  }
});

type RunConfig = Pick<
  ServerConfig.ServerConfig["Service"],
  | "mode"
  | "stateDir"
  | "serverRuntimeStatePath"
  | "mtlsEnabled"
  | "tlsCertPath"
  | "tlsKeyPath"
  | "tlsCaPath"
>;

/**
 * Behind an ortresd that the parent started, its listener is the one this server asked for: the
 * parent runs no pair whose ortresd could not bind it.
 */
const serveBehindParent = Effect.fn("OrtresdProcess.serveBehindParent")(function* <A, E, R>(
  serve: Effect.Effect<A, E, R>,
) {
  const parent = yield* SidecarHost;
  const asked = yield* Ref.make<SidecarListen | undefined>(undefined);
  return yield* serve.pipe(
    Effect.provideService(SidecarHost, {
      ...parent,
      listening: (listen) => Ref.set(asked, listen).pipe(Effect.andThen(parent.listening(listen))),
      publicListener: Effect.map(Ref.get(asked), (listen) =>
        // Only ortresd knows which port it got for 0.
        listen === undefined || listen.port === 0
          ? undefined
          : { host: listen.host, port: listen.port },
      ),
    }),
  );
});

/** Runs `serve`, behind an ortresd of this process when one is wanted and starts. */
export const run = Effect.fn("OrtresdProcess.run")(function* <A, E, R>(
  config: RunConfig,
  serve: Effect.Effect<A, E, R>,
  options?: { readonly exit?: () => void },
) {
  // `serve` says who owns this home; that server's ortresd is not ours to wait for.
  if (isServerOwnershipHeld(config.serverRuntimeStatePath)) return yield* serve;

  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const lockPath = path.join(config.stateDir, ORTRESD_LOCK_FILE);
  yield* awaitPreviousOrtresd(lockPath, config.stateDir);
  // The desktop app decides for the servers it starts, also when it wants none. Its ortresd takes
  // no ORTRESD_LOCK_FILE, so the wait above is never for that one.
  if (Option.isSome((yield* SidecarConfig).port)) return yield* serveBehindParent(serve);
  if (config.mode === "desktop") return yield* serve;

  const recordPath = path.join(config.stateDir, RECORD_FILE);
  if (!(yield* switchedOn)) {
    yield* fs.remove(recordPath, { force: true }).pipe(Effect.ignore);
    return yield* serve;
  }
  const mtls = isMtlsEnabled(config);
  // Only an ortresd that signs clients in serves mTLS.
  if (mtls && !(yield* wantsOrtresdSignIn)) {
    yield* logWithout(NO_MTLS);
    return yield* serve;
  }
  const { fallback } = yield* readRecord(recordPath);
  if (fallback !== null) {
    yield* logWithout(
      `it kept stopping: ${fallback}`,
      `Another version tries it again. To try it with this one, start once with ${SWITCH_ENV}=0 and then with ${SWITCH_ENV}=1.`,
    );
    return yield* serve;
  }

  const { managed, trial } = yield* resolveServiceLauncherMode();
  const binary = yield* findBinary();
  if (binary === "not-included") {
    yield* logWithout("this build does not include it");
    return yield* serve;
  }
  yield* fs.makeDirectory(config.stateDir, { recursive: true }).pipe(Effect.ignore);
  const started =
    binary === "version-unknown"
      ? binary
      : yield* startBinary(binary, {
          lockPath,
          onWarning: (message) => Effect.logWarning(message),
        }).pipe(Effect.catchTags({ OrtresdStartError: (error) => Effect.succeed(error.reason) }));
  if (typeof started === "string") {
    if (started === "exit-locked") {
      return yield* new OrtresdStillRunningError({ stateDir: config.stateDir });
    }
    if (trial) return yield* new OrtresdTrialError({ reason: started });
    yield* logWithout(started, "The next start tries it again.");
    return yield* serve;
  }

  if (mtls && started.attach.mtls !== true) {
    yield* started.shutdown;
    yield* logWithout(NO_MTLS);
    return yield* serve;
  }

  const listening = yield* Deferred.make<SidecarListen>();
  const publicListener = Effect.gen(function* () {
    const { host, port } = yield* Deferred.await(listening);
    // Port 0 is settled by ortresd.
    return { host, port: (yield* started.publicPort) ?? port };
  });
  const neverReady = Deferred.await(listening).pipe(
    Effect.andThen(started.ready),
    Effect.andThen(Effect.never),
    Effect.raceFirst(
      Deferred.await(listening).pipe(
        Effect.andThen(Effect.sleep(READY_TIMEOUT)),
        Effect.andThen(started.isReady),
        Effect.flatMap((ready) =>
          ready ? Effect.never : Effect.succeed<LossReason>("ready-timeout"),
        ),
      ),
    ),
  );
  const ended = Effect.gen(function* () {
    const code = yield* started.exited;
    // It ends well only when told to, as by a Ctrl-C that reached both processes.
    if (code === 0) return "stopped" as const;
    return OrtresdAttach.reasonForExit(code, yield* started.isReady);
  });
  const lost = Effect.raceFirst(neverReady, ended).pipe(
    Effect.tap(() =>
      // Its calls to ortresd fail now; one that hangs must not keep this home's lock.
      Effect.sleep(SERVER_STOP_LIMIT).pipe(
        Effect.andThen(Effect.sync(options?.exit ?? (() => process.exit(1)))),
        Effect.forkDetach,
      ),
    ),
  );
  const outcome = yield* Effect.raceFirst(
    serve.pipe(
      Effect.provideService(SidecarHost, {
        listening: (listen) =>
          started
            .feed(new TextEncoder().encode(`${sidecarListenLine(listen)}\n`))
            .pipe(Effect.andThen(Deferred.succeed(listening, listen)), Effect.asVoid),
        ready: started.ready,
        publicListener,
      }),
      Effect.provide(layerSidecarEnv({ ...started.nodeEnv })),
      Effect.map((value) => ({ served: true, value }) as const),
    ),
    Effect.map(lost, (reason) => ({ served: false, reason }) as const),
  );
  if (outcome.served) return outcome.value;
  if (outcome.reason === "stopped") return yield* Effect.interrupt;
  // The launcher undoes the update, and a later attempt starts anew.
  const fellBack = trial ? false : yield* recordLoss(recordPath, outcome.reason);
  return yield* new OrtresdLostError({ reason: outcome.reason, managed, fallback: fellBack });
}, Effect.scoped);
