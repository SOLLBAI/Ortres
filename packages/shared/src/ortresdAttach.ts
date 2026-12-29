/**
 * Starts `ortresd --attach` for a parent that runs the Node server behind it: the desktop app and
 * `t3` itself. Protocol: rust/crates/ortresd/src/attach.rs.
 */
import type * as Cause from "effect/Cause";
import * as Deferred from "effect/Deferred";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import * as Queue from "effect/Queue";
import * as Schema from "effect/Schema";
import type * as Scope from "effect/Scope";
import * as Stream from "effect/Stream";
import { ChildProcess, ChildProcessSpawner } from "effect/process";

/** `1` turns ortresd on, `0` turns it off. */
export const SWITCH_ENV = "ORTRES_ORTRESD";

const ATTACH_ARG = "--attach";
const LOCK_ARG = "--lock";
const ATTACH_LINE = "ORTRESD_ATTACH ";
const READY_LINE = "ORTRESD_READY ";
const SIDECAR_PORT_ENV = "ORTRES_SIDECAR_PORT";
const SIDECAR_SECRET_ENV = "ORTRES_SIDECAR_SECRET";
const ORTRESD_URL_ENV = "ORTRES_ORTRESD_URL";

// ortresd exit codes (attach::Error::exit_code).
const EXIT_USAGE = 64;
const EXIT_MTLS = 65;
const EXIT_BIND = 66;
const EXIT_LOCKED = 67;

export const ATTACH_TIMEOUT = Duration.seconds(5);

/**
 * ortresd exits on stdin EOF, once it has stopped its paid device sessions; it is killed if it has
 * not after this. Node has as long (`DEFAULT_BACKEND_TERMINATE_GRACE`).
 */
const SHUTDOWN_GRACE = Duration.seconds(5);
const KILL_GRACE = Duration.seconds(5);

/** A crash after ready restarts ortresd and Node; a second one within this window falls back. */
export const CRASH_WINDOW = Duration.minutes(10);
export const CRASHES_BEFORE_FALLBACK = 2;

/**
 * Next to the binary: `{"version":"<ortresd version>"}`, written by the build that stages it. An
 * update replaces both together, so there is no separate updater; a mismatch with the attach line's
 * `version` falls back.
 */
export const VERSION_FILE = "ortresd-version.json";

const StartFailureReason = Schema.Literals([
  "spawn-failed",
  "attach-timeout",
  "attach-invalid",
  "exit-usage",
  "exit-mtls",
  "exit-bind",
  "exit-locked",
  "exit-early",
  "version-mismatch",
]);
export type StartFailureReason = typeof StartFailureReason.Type;

export interface OrtresdAttach {
  readonly internalPort: number;
  readonly ortresdUrl: string;
  readonly secret: string;
  /** Absent from binaries older than the version handshake. */
  readonly version?: string;
  /** Whether it can serve local mTLS; absent from binaries that never can. */
  readonly mtls?: boolean;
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
  /** The public port it named then; undefined from a line without a valid one. */
  readonly publicPort: Effect.Effect<number | undefined>;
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
  mtls: Schema.optionalKey(Schema.Boolean),
});
const decodeAttachHeader = Schema.decodeUnknownOption(Schema.fromJsonString(AttachHeader));

export const parseAttachLine = (line: string): Option.Option<OrtresdAttach> =>
  line.startsWith(ATTACH_LINE)
    ? decodeAttachHeader(line.slice(ATTACH_LINE.length).trim())
    : Option.none();

const ReadyLine = Schema.Struct({
  port: Schema.Int.check(Schema.isBetween({ minimum: 1, maximum: 65_535 })),
});
const decodeReadyLine = Schema.decodeUnknownOption(Schema.fromJsonString(ReadyLine));

const ExpectedVersion = Schema.Struct({ version: Schema.String.check(Schema.isMinLength(1)) });
const decodeExpectedVersion = Schema.decodeUnknownOption(Schema.fromJsonString(ExpectedVersion));

/** The version VERSION_FILE names, or none when it is not valid. */
export const parseExpectedVersion = (text: string): Option.Option<string> =>
  decodeExpectedVersion(text.trim()).pipe(Option.map((file) => file.version));

const nodeEnvFor = (attach: OrtresdAttach): Record<string, string> => ({
  [SIDECAR_PORT_ENV]: String(attach.internalPort),
  [SIDECAR_SECRET_ENV]: attach.secret,
  [ORTRESD_URL_ENV]: attach.ortresdUrl,
});

const earlyExitReason = (code: number | null): StartFailureReason => {
  if (code === EXIT_USAGE) return "exit-usage";
  if (code === EXIT_MTLS) return "exit-mtls";
  if (code === EXIT_BIND) return "exit-bind";
  if (code === EXIT_LOCKED) return "exit-locked";
  return "exit-early";
};

/** Why an exit of ortresd sends its parent back to Node alone. */
export const reasonForExit = (
  code: number | null,
  wasReady: boolean,
): StartFailureReason | "crashed" =>
  wasReady && code !== EXIT_USAGE && code !== EXIT_MTLS && code !== EXIT_BIND
    ? "crashed"
    : earlyExitReason(code);

export const binaryName = (platform: NodeJS.Platform): string =>
  platform === "win32" ? "ortresd.exe" : "ortresd";

const SWITCH_ON = new Set(["1", "true", "on"]);
const SWITCH_OFF = new Set(["0", "false", "off"]);

export const readSwitch = (value: string | undefined): "on" | "off" | undefined => {
  const normalized = value?.trim().toLowerCase() ?? "";
  if (SWITCH_ON.has(normalized)) return "on";
  if (SWITCH_OFF.has(normalized)) return "off";
  return undefined;
};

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
export const start = Effect.fn("ortresd.start")(function* (
  binaryPath: string,
  options: {
    readonly attachTimeout?: Duration.Duration;
    /** When set, an attach line with another (or no) version stops ortresd. */
    readonly expectedVersion?: string | undefined;
    /** Each stderr line of ortresd. */
    readonly onStderrLine: (line: string) => Effect.Effect<void>;
    readonly onWarning: (message: string) => Effect.Effect<void>;
    /** The whole environment of ortresd; the parent's own when absent. */
    readonly env?: NodeJS.ProcessEnv;
    /** ortresd holds this file's lock until its process is gone, and does not start without it. */
    readonly lockPath?: string;
    readonly shutdownGrace?: Duration.Duration;
  },
): Effect.fn.Return<
  OrtresdSession,
  OrtresdStartError,
  ChildProcessSpawner.ChildProcessSpawner | Scope.Scope
> {
  const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
  const args = [
    ATTACH_ARG,
    ...(options.lockPath === undefined ? [] : [LOCK_ARG, options.lockPath]),
  ];
  const input = yield* Queue.unbounded<Uint8Array, Cause.Done>();
  const handle = yield* spawner
    .spawn(
      ChildProcess.make(binaryPath, args, {
        stdin: Stream.fromQueue(input),
        stdout: "pipe",
        stderr: "pipe",
        ...(options.env === undefined
          ? { extendEnv: true }
          : { env: options.env, extendEnv: false }),
        killSignal: "SIGTERM",
        forceKillAfter: KILL_GRACE,
      }),
    )
    .pipe(Effect.mapError(() => new OrtresdStartError({ reason: "spawn-failed" })));

  const attached = yield* Deferred.make<OrtresdAttach, OrtresdStartError>();
  const ready = yield* Deferred.make<number | undefined>();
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
      if (line.startsWith(READY_LINE)) {
        const named = decodeReadyLine(line.slice(READY_LINE.length).trim());
        return Deferred.succeed(ready, Option.getOrUndefined(named)?.port);
      }
      return Effect.void;
    }),
    Effect.ignore,
    Effect.forkScoped,
  );
  yield* linesOf(handle.stderr).pipe(
    Stream.filter((line) => line.length > 0),
    Stream.runForEach(options.onStderrLine),
    Effect.ignore,
    Effect.forkScoped,
  );

  const shutdown = Effect.gen(function* () {
    yield* Queue.end(input);
    const done = yield* Deferred.await(exited).pipe(
      Effect.timeoutOption(options.shutdownGrace ?? SHUTDOWN_GRACE),
    );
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
      duration: options.attachTimeout ?? ATTACH_TIMEOUT,
      orElse: () => Effect.fail(new OrtresdStartError({ reason: "attach-timeout" })),
    }),
    Effect.tapError(() => shutdown),
  );
  if (outcome._tag === "Exited") {
    yield* shutdown;
    return yield* new OrtresdStartError({ reason: earlyExitReason(outcome.code) });
  }
  const expectedVersion = options.expectedVersion;
  if (expectedVersion !== undefined && outcome.header.version !== expectedVersion) {
    yield* options.onWarning(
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
    ready: Effect.asVoid(Deferred.await(ready)),
    publicPort: Deferred.await(ready),
    exited: Deferred.await(exited),
    isReady,
    shutdown,
  } satisfies OrtresdSession;
});
