/**
 * Opt-in `ortresd --attach` in front of the local Node backend; Node keeps its
 * fd 3–7 because the desktop still starts it. Protocol: rust/crates/ortresd/src/attach.rs.
 * A failure falls back to Node alone with a per-version marker; the first crash
 * after ready within CRASH_WINDOW restarts the pair instead.
 */
import * as HostProcess from "@ortres/shared/HostProcess";
import type * as Cause from "effect/Cause";
import * as Clock from "effect/Clock";
import * as Deferred from "effect/Deferred";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Option from "effect/Option";
import * as Queue from "effect/Queue";
import * as Ref from "effect/Ref";
import * as Schema from "effect/Schema";
import type * as Scope from "effect/Scope";
import * as Stream from "effect/Stream";
import { ChildProcess, ChildProcessSpawner } from "effect/process";

import * as DesktopEnvironment from "../app/DesktopEnvironment.ts";
import * as DesktopObservability from "../app/DesktopObservability.ts";

/** Set to `1` to run ortresd in front of the local backend. Off by default. */
export const OPT_IN_ENV = "ORTRES_EXPERIMENTAL_ORTRESD";

const ATTACH_ARG = "--attach";
const ATTACH_LINE = "ORTRESD_ATTACH ";
const READY_LINE = "ORTRESD_READY ";
const SIDECAR_PORT_ENV = "ORTRES_SIDECAR_PORT";
const SIDECAR_SECRET_ENV = "ORTRES_SIDECAR_SECRET";
const ORTRESD_URL_ENV = "ORTRES_ORTRESD_URL";

// ortresd exit codes (attach::Error::exit_code).
const EXIT_USAGE = 64;
const EXIT_MTLS = 65;
const EXIT_BIND = 66;

export const ATTACH_TIMEOUT = Duration.seconds(5);
/** After Node reports ready, how long ortresd may take to bind the public port. */
export const READY_TIMEOUT = Duration.seconds(10);
/** One request through ortresd to the public port must succeed within this. */
export const PROBE_TIMEOUT = Duration.seconds(5);
/** ortresd exits on stdin EOF; it is killed if it has not after this. */
const SHUTDOWN_GRACE = Duration.seconds(2);
const KILL_GRACE = Duration.seconds(5);

/** A crash after ready restarts ortresd and Node; a second one within this window falls back. */
export const CRASH_WINDOW = Duration.minutes(10);
export const CRASHES_BEFORE_FALLBACK = 2;

/**
 * Next to the binary: `{"version":"<ortresd version>"}`, written by the build that
 * stages it in the app's resources. Auto-update replaces both together, so there is
 * no separate updater; a mismatch with the attach line's `version` falls back.
 */
export const VERSION_FILE = "ortresd-version.json";

const { logWarning, logInfo } = DesktopObservability.makeComponentLogger("desktop-ortresd");

const StartFailureReason = Schema.Literals([
  "spawn-failed",
  "attach-timeout",
  "attach-invalid",
  "exit-usage",
  "exit-mtls",
  "exit-bind",
  "exit-early",
  "version-mismatch",
]);
type StartFailureReason = typeof StartFailureReason.Type;

/** Short codes for the log and the marker file; never a path or a secret. */
export type FallbackReason =
  | StartFailureReason
  | "crashed"
  | "ready-timeout"
  | "probe-failed"
  | "version-unknown";

/** What the local start config carries when ortresd is enabled for this launch. */
export interface OrtresdLaunch {
  readonly binaryPath: string;
  /**
   * The attach line must carry exactly this version. Undefined only for a dev
   * build (`rust/target/debug`) without VERSION_FILE: the check is skipped there.
   */
  readonly expectedVersion?: string;
  /** Records a fallback so this session and later launches of this app version run Node alone. */
  readonly onFallback: (reason: FallbackReason) => Effect.Effect<void>;
}

export interface OrtresdAttach {
  readonly internalPort: number;
  readonly ortresdUrl: string;
  readonly secret: string;
  /** Absent from binaries older than the version handshake. */
  readonly version?: string;
}

export class OrtresdStartError extends Schema.TaggedError<OrtresdStartError>()(
  "OrtresdStartError",
  { reason: StartFailureReason },
) {
  override get message(): string {
    return `ortresd did not attach: ${this.reason}`;
  }
}

/** A running `ortresd --attach` that has printed its attach line. */
export interface OrtresdSession {
  readonly pid: number;
  readonly attach: OrtresdAttach;
  /** Env added to Node's so it serves behind this ortresd. */
  readonly nodeEnv: Readonly<Record<string, string>>;
  /** Copies one chunk of Node's stdout to ortresd's stdin. */
  readonly feed: (chunk: Uint8Array) => Effect.Effect<void>;
  /** Completes once ortresd printed its ready line. */
  readonly ready: Effect.Effect<void>;
  /** Completes with the exit code (null when killed or unknown) once ortresd exits. */
  readonly exited: Effect.Effect<number | null>;
  readonly isReady: Effect.Effect<boolean>;
  /** Closes ortresd's stdin, waits briefly for it to exit, then kills it. Idempotent. */
  readonly shutdown: Effect.Effect<void>;
}

const AttachHeader = Schema.Struct({
  internalPort: Schema.Int.check(Schema.isBetween({ minimum: 1, maximum: 65_535 })),
  ortresdUrl: Schema.String.check(Schema.isPattern(/^ws:\/\/127\.0\.0\.1:\d+\//)),
  secret: Schema.String.check(Schema.isPattern(/^[0-9a-f]{64}$/)),
  version: Schema.optionalKey(Schema.String),
});
const decodeAttachHeader = Schema.decodeUnknownOption(Schema.fromJsonString(AttachHeader));

export const parseAttachLine = (line: string): Option.Option<OrtresdAttach> =>
  line.startsWith(ATTACH_LINE)
    ? decodeAttachHeader(line.slice(ATTACH_LINE.length).trim())
    : Option.none();

const ExpectedVersion = Schema.Struct({ version: Schema.String.check(Schema.isMinLength(1)) });
const decodeExpectedVersion = Schema.decodeUnknownOption(Schema.fromJsonString(ExpectedVersion));

/** The version VERSION_FILE names, or none when it is not valid. */
export const parseExpectedVersion = (text: string): Option.Option<string> =>
  decodeExpectedVersion(text.trim()).pipe(Option.map((file) => file.version));

/** Records one crash after ready; true once it is the CRASHES_BEFORE_FALLBACK-th within CRASH_WINDOW. */
export const recordCrash = Effect.fn("desktop.ortresd.recordCrash")(function* (
  history: Ref.Ref<ReadonlyArray<number>>,
) {
  const now = yield* Clock.currentTimeMillis;
  const windowMs = Duration.toMillis(CRASH_WINDOW);
  const recent = yield* Ref.updateAndGet(history, (crashes) => [
    ...crashes.filter((at) => now - at < windowMs),
    now,
  ]);
  return recent.length >= CRASHES_BEFORE_FALLBACK;
});

export const nodeEnvFor = (attach: OrtresdAttach): Record<string, string> => ({
  [SIDECAR_PORT_ENV]: String(attach.internalPort),
  [SIDECAR_SECRET_ENV]: attach.secret,
  [ORTRESD_URL_ENV]: attach.ortresdUrl,
});

const earlyExitReason = (code: number | null): StartFailureReason => {
  if (code === EXIT_USAGE) return "exit-usage";
  if (code === EXIT_MTLS) return "exit-mtls";
  if (code === EXIT_BIND) return "exit-bind";
  return "exit-early";
};

/** Why an exit of ortresd sends the desktop back to Node alone. */
export const reasonForExit = (code: number | null, wasReady: boolean): FallbackReason =>
  wasReady && code !== EXIT_USAGE && code !== EXIT_MTLS && code !== EXIT_BIND
    ? "crashed"
    : earlyExitReason(code);

export const binaryName = (platform: NodeJS.Platform): string =>
  platform === "win32" ? "ortresd.exe" : "ortresd";

export const isOptedIn = (env: NodeJS.ProcessEnv): boolean => {
  const value = env[OPT_IN_ENV]?.trim().toLowerCase();
  return value === "1" || value === "true";
};

const FALSE_VALUES = new Set(["", "0", "false", "no", "off", "n"]);

/**
 * The server turns on local mTLS from these env vars (apps/server/src/cli/config.ts);
 * the desktop passes its env through, so it can tell before starting anything.
 */
export const mtlsRequested = (env: NodeJS.ProcessEnv): boolean =>
  !FALSE_VALUES.has(env.ORTRES_MTLS?.trim().toLowerCase() ?? "") ||
  ["ORTRES_TLS_CERT", "ORTRES_TLS_KEY", "ORTRES_TLS_CA"].some(
    (name) => (env[name]?.length ?? 0) > 0,
  );

/** Stub for the remote kill switch, which a later cutover step adds. */
export const killSwitchEngaged: Effect.Effect<boolean> = Effect.succeed(false);

export const fallbackMarkerPath = (environment: DesktopEnvironment.DesktopEnvironment["Service"]) =>
  environment.path.join(environment.stateDir, `ortresd-fallback-${environment.appVersion}`);

/** Packaged: `resources/ortresd/ortresd[.exe]`. Otherwise the repo's debug build. */
export const resolveBinary = Effect.fn("desktop.ortresd.resolveBinary")(function* () {
  const environment = yield* DesktopEnvironment.DesktopEnvironment;
  const fileSystem = yield* FileSystem.FileSystem;
  const name = binaryName(environment.platform);
  const candidate = environment.isPackaged
    ? environment.path.join(environment.resourcesPath, "ortresd", name)
    : environment.path.join(environment.rootDir, "rust", "target", "debug", name);
  const exists = yield* fileSystem.exists(candidate).pipe(Effect.orElseSucceed(() => false));
  return exists ? Option.some(candidate) : Option.none<string>();
});

export type BackendKind = "local" | "wsl" | "ssh";

/**
 * The ortresd launch for this backend start, or none to start Node exactly as
 * before. `sessionFallback` is set by `onFallback` so a failed marker write
 * still keeps this session on Node alone.
 */
export const resolveLaunch = Effect.fn("desktop.ortresd.resolveLaunch")(function* (input: {
  readonly backend: BackendKind;
  readonly sessionFallback: Ref.Ref<boolean>;
}) {
  const env = yield* HostProcess.Environment;
  if (!isOptedIn(env)) return Option.none<OrtresdLaunch>();
  if (input.backend !== "local") return Option.none<OrtresdLaunch>();
  if (mtlsRequested(env)) return Option.none<OrtresdLaunch>();
  if (yield* killSwitchEngaged) return Option.none<OrtresdLaunch>();
  if (yield* Ref.get(input.sessionFallback)) return Option.none<OrtresdLaunch>();

  const environment = yield* DesktopEnvironment.DesktopEnvironment;
  const fileSystem = yield* FileSystem.FileSystem;
  const markerPath = fallbackMarkerPath(environment);
  if (yield* fileSystem.exists(markerPath).pipe(Effect.orElseSucceed(() => true))) {
    return Option.none<OrtresdLaunch>();
  }
  const binaryPath = yield* resolveBinary();
  if (Option.isNone(binaryPath)) return Option.none<OrtresdLaunch>();

  const onFallback = Effect.fn("desktop.ortresd.onFallback")(function* (reason: FallbackReason) {
    yield* Ref.set(input.sessionFallback, true);
    yield* logWarning(`ortresd fallback: ${reason}`);
    yield* fileSystem.makeDirectory(environment.stateDir, { recursive: true }).pipe(
      Effect.andThen(fileSystem.writeFileString(markerPath, `${reason}\n`)),
      Effect.catch(() => logWarning("could not write the ortresd fallback marker")),
    );
  });

  // Dev builds (rust/target/debug) have no VERSION_FILE until a build script
  // writes one, so its absence skips the check there. A packaged binary without
  // a readable one is never run: the app cannot tell it matches.
  const versionPath = environment.path.join(
    environment.path.dirname(binaryPath.value),
    VERSION_FILE,
  );
  const hasVersionFile = yield* fileSystem
    .exists(versionPath)
    .pipe(Effect.orElseSucceed(() => true));
  const expected = hasVersionFile
    ? yield* fileSystem.readFileString(versionPath).pipe(
        Effect.map(parseExpectedVersion),
        Effect.orElseSucceed(() => Option.none<string>()),
      )
    : Option.none<string>();
  if (Option.isNone(expected) && (hasVersionFile || environment.isPackaged)) {
    yield* onFallback("version-unknown");
    return Option.none<OrtresdLaunch>();
  }
  return Option.some<OrtresdLaunch>({
    binaryPath: binaryPath.value,
    onFallback,
    ...(Option.isSome(expected) ? { expectedVersion: expected.value } : {}),
  });
});

const linesOf = (stream: Stream.Stream<Uint8Array, unknown>) =>
  stream.pipe(
    Stream.decodeText(),
    Stream.splitLines,
    Stream.map((line) => line.replace(/\r$/, "")),
  );

/**
 * Spawns `ortresd --attach` in the current scope and waits for its attach line.
 * On failure ortresd is already stopped. Closing the scope stops it too, after
 * anything acquired later in the same sequential scope (Node), as required.
 */
export const start = Effect.fn("desktop.ortresd.start")(function* (
  binaryPath: string,
  options?: {
    readonly attachTimeout?: Duration.Duration;
    /** When set, an attach line with another (or no) version stops ortresd. */
    readonly expectedVersion?: string | undefined;
    /** Each stderr line of ortresd, for the backend output log. */
    readonly onStderrLine?: (line: string) => Effect.Effect<void>;
  },
): Effect.fn.Return<
  OrtresdSession,
  OrtresdStartError,
  ChildProcessSpawner.ChildProcessSpawner | Scope.Scope
> {
  const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
  const input = yield* Queue.unbounded<Uint8Array, Cause.Done>();
  const handle = yield* spawner
    .spawn(
      ChildProcess.make(binaryPath, [ATTACH_ARG], {
        stdin: Stream.fromQueue(input),
        stdout: "pipe",
        stderr: "pipe",
        extendEnv: true,
        killSignal: "SIGTERM",
        forceKillAfter: KILL_GRACE,
      }),
    )
    .pipe(Effect.mapError(() => new OrtresdStartError({ reason: "spawn-failed" })));

  const attached = yield* Deferred.make<OrtresdAttach, OrtresdStartError>();
  const ready = yield* Deferred.make<void>();
  const exited = yield* Deferred.make<number | null>();

  yield* handle.exitCode.pipe(
    Effect.map((code): number | null => Number(code)),
    Effect.orElseSucceed(() => null),
    Effect.flatMap((code) => Deferred.succeed(exited, code)),
    Effect.forkScoped,
  );
  // stdout carries only the two protocol lines (attach.rs).
  yield* linesOf(handle.stdout).pipe(
    Stream.runForEach((line) => {
      if (line.startsWith(ATTACH_LINE)) {
        return Option.match(parseAttachLine(line), {
          onNone: () =>
            Deferred.fail(attached, new OrtresdStartError({ reason: "attach-invalid" })),
          onSome: (header) => Deferred.succeed(attached, header),
        });
      }
      if (line.startsWith(READY_LINE)) return Deferred.succeed(ready, undefined);
      return Effect.void;
    }),
    Effect.ignore,
    Effect.forkScoped,
  );
  const onStderrLine = options?.onStderrLine ?? ((line: string) => logInfo(line));
  yield* linesOf(handle.stderr).pipe(
    Stream.filter((line) => line.length > 0),
    Stream.runForEach(onStderrLine),
    Effect.ignore,
    Effect.forkScoped,
  );

  const shutdown = Effect.gen(function* () {
    yield* Queue.end(input);
    const done = yield* Deferred.await(exited).pipe(Effect.timeoutOption(SHUTDOWN_GRACE));
    if (Option.isNone(done)) {
      yield* handle.kill({ killSignal: "SIGTERM", forceKillAfter: KILL_GRACE }).pipe(Effect.ignore);
    }
  });
  // Registered after the spawn, so it runs before the spawner's own kill.
  yield* Effect.addFinalizer(() => shutdown);

  const outcome = yield* Effect.raceFirst(
    Deferred.await(attached).pipe(Effect.map((header) => ({ _tag: "Attached", header }) as const)),
    Deferred.await(exited).pipe(Effect.map((code) => ({ _tag: "Exited", code }) as const)),
  ).pipe(
    Effect.timeoutOrElse({
      duration: options?.attachTimeout ?? ATTACH_TIMEOUT,
      orElse: () => Effect.fail(new OrtresdStartError({ reason: "attach-timeout" })),
    }),
    Effect.tapError(() => shutdown),
  );
  if (outcome._tag === "Exited") {
    yield* shutdown;
    return yield* new OrtresdStartError({ reason: earlyExitReason(outcome.code) });
  }
  const expectedVersion = options?.expectedVersion;
  if (expectedVersion !== undefined && outcome.header.version !== expectedVersion) {
    yield* logWarning(
      `ortresd version ${outcome.header.version ?? "(none)"} is not the expected ${expectedVersion}`,
    );
    yield* shutdown;
    return yield* new OrtresdStartError({ reason: "version-mismatch" });
  }

  const isReady = Deferred.isDone(ready);
  return {
    pid: Number(handle.pid),
    attach: outcome.header,
    nodeEnv: nodeEnvFor(outcome.header),
    feed: (chunk) => Queue.offer(input, chunk).pipe(Effect.asVoid),
    ready: Deferred.await(ready),
    exited: Deferred.await(exited),
    isReady,
    shutdown,
  } satisfies OrtresdSession;
});
