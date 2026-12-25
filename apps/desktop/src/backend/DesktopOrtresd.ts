/**
 * `ortresd --attach` in front of the local Node backend, when `decide` turns it on;
 * Node keeps its fd 3–7 because the desktop still starts it. Protocol: rust/crates/ortresd/src/attach.rs.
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
import type { OrtresdSetting } from "../settings/DesktopAppSettings.ts";

/** `1` turns ortresd on, `0` turns it off, over the user setting and the build's default. */
export const SWITCH_ENV = "ORTRES_ORTRESD";
/** The opt-in of the first builds; read the same way, only when SWITCH_ENV is unset. */
export const LEGACY_SWITCH_ENV = "ORTRES_EXPERIMENTAL_ORTRESD";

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
 * Next to the binary: `{"version":"<ortresd version>"}`, written by the build that
 * stages it in the app's resources. Auto-update replaces both together, so there is
 * no separate updater; a mismatch with the attach line's `version` falls back.
 */
export const VERSION_FILE = "ortresd-version.json";

/**
 * Next to the binary: `{"defaultOn":<bool>,"forceOff":<bool>}`, written by
 * scripts/build-desktop-artifact.ts. defaultOn is true for preview builds only;
 * forceOff (`--ortresd-force-off`) keeps ortresd off whatever else is set.
 */
export const POLICY_FILE = "policy.json";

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

const SWITCH_ON = new Set(["1", "true", "on"]);
const SWITCH_OFF = new Set(["0", "false", "off"]);

const readSwitch = (value: string | undefined): "on" | "off" | undefined => {
  const normalized = value?.trim().toLowerCase() ?? "";
  if (SWITCH_ON.has(normalized)) return "on";
  if (SWITCH_OFF.has(normalized)) return "off";
  return undefined;
};

/** SWITCH_ENV, else LEGACY_SWITCH_ENV; undefined when neither holds a known value. */
export const envSwitch = (env: NodeJS.ProcessEnv): "on" | "off" | undefined =>
  readSwitch(env[SWITCH_ENV]) ?? readSwitch(env[LEGACY_SWITCH_ENV]);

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

export interface OrtresdPolicy {
  readonly defaultOn: boolean;
  readonly forceOff: boolean;
}

/** No POLICY_FILE (a dev build, or a build from before it): off unless turned on. */
export const MISSING_POLICY: OrtresdPolicy = { defaultOn: false, forceOff: false };

const PolicyDocument = Schema.Struct({ defaultOn: Schema.Boolean, forceOff: Schema.Boolean });
const decodePolicyDocument = Schema.decodeUnknownOption(Schema.fromJsonString(PolicyDocument));

export const parsePolicy = (text: string): Option.Option<OrtresdPolicy> =>
  decodePolicyDocument(text.trim());

/** Which rule of `decide` settled it; logged at each backend start. */
export type DecisionRule =
  | "force-off"
  | "policy-invalid"
  | "backend-wsl"
  | "backend-ssh"
  | "mtls"
  | "session-fallback"
  | "env"
  | "setting"
  | "fallback-marker"
  | "default";

export interface OrtresdDecision {
  readonly enabled: boolean;
  readonly rule: DecisionRule;
}

export type BackendKind = "local" | "wsl" | "ssh";

/**
 * Highest first: the build's forceOff (an unreadable POLICY_FILE counts as forceOff);
 * the cases ortresd cannot serve (a WSL or SSH backend, local mTLS); a fallback earlier
 * in this session, so the env var cannot restart into the same failure; the env var;
 * the user setting; the per-version fallback marker; the build's defaultOn.
 */
export const decide = (input: {
  readonly policy: Option.Option<OrtresdPolicy>;
  readonly backend: BackendKind;
  readonly mtls: boolean;
  readonly sessionFallback: boolean;
  readonly env: "on" | "off" | undefined;
  readonly setting: OrtresdSetting;
  readonly fallbackMarker: boolean;
}): OrtresdDecision => {
  if (Option.isNone(input.policy)) return { enabled: false, rule: "policy-invalid" };
  if (input.policy.value.forceOff) return { enabled: false, rule: "force-off" };
  if (input.backend === "wsl") return { enabled: false, rule: "backend-wsl" };
  if (input.backend === "ssh") return { enabled: false, rule: "backend-ssh" };
  if (input.mtls) return { enabled: false, rule: "mtls" };
  if (input.sessionFallback) return { enabled: false, rule: "session-fallback" };
  if (input.env !== undefined) return { enabled: input.env === "on", rule: "env" };
  if (input.setting !== "default") return { enabled: input.setting === "on", rule: "setting" };
  if (input.fallbackMarker) return { enabled: false, rule: "fallback-marker" };
  return { enabled: input.policy.value.defaultOn, rule: "default" };
};

/**
 * The diagnostics line, e.g. `ortresd on (rule: default)`, or
 * `ortresd off (rule: env, binary missing)` when it was on but there is no binary.
 * Codes only, never a path or a secret.
 */
export const decisionLogLine = (decision: OrtresdDecision, binaryMissing = false): string =>
  decision.enabled && binaryMissing
    ? `ortresd off (rule: ${decision.rule}, binary missing)`
    : `ortresd ${decision.enabled ? "on" : "off"} (rule: ${decision.rule})`;

export const fallbackMarkerPath = (environment: DesktopEnvironment.DesktopEnvironment["Service"]) =>
  environment.path.join(environment.stateDir, `ortresd-fallback-${environment.appVersion}`);

/** Packaged: `resources/ortresd/`. Otherwise the repo's debug build, which has no POLICY_FILE. */
const binaryDirectory = (environment: DesktopEnvironment.DesktopEnvironment["Service"]) =>
  environment.isPackaged
    ? environment.path.join(environment.resourcesPath, "ortresd")
    : environment.path.join(environment.rootDir, "rust", "target", "debug");

/** MISSING_POLICY without POLICY_FILE; none when it exists but cannot be read or parsed. */
export const readPolicy = Effect.fn("desktop.ortresd.readPolicy")(function* () {
  const environment = yield* DesktopEnvironment.DesktopEnvironment;
  const fileSystem = yield* FileSystem.FileSystem;
  const policyPath = environment.path.join(binaryDirectory(environment), POLICY_FILE);
  return yield* fileSystem.readFileString(policyPath).pipe(
    Effect.map(parsePolicy),
    Effect.catchIf(
      (cause) => cause.reason._tag === "NotFound",
      () => Effect.succeedSome(MISSING_POLICY),
    ),
    Effect.orElseSucceed(() => Option.none<OrtresdPolicy>()),
  );
});

/** Packaged: `resources/ortresd/ortresd[.exe]`. Otherwise the repo's debug build. */
export const resolveBinary = Effect.fn("desktop.ortresd.resolveBinary")(function* () {
  const environment = yield* DesktopEnvironment.DesktopEnvironment;
  const fileSystem = yield* FileSystem.FileSystem;
  const candidate = environment.path.join(
    binaryDirectory(environment),
    binaryName(environment.platform),
  );
  const exists = yield* fileSystem.exists(candidate).pipe(Effect.orElseSucceed(() => false));
  return exists ? Option.some(candidate) : Option.none<string>();
});

/**
 * The ortresd launch for this backend start, or none to start Node exactly as
 * before. `sessionFallback` is set by `onFallback` so a failed marker write
 * still keeps this session on Node alone. `setting` is the user's
 * `experimental.ortresd`. Logs the decision once (decisionLogLine).
 */
export const resolveLaunch = Effect.fn("desktop.ortresd.resolveLaunch")(function* (input: {
  readonly backend: BackendKind;
  readonly sessionFallback: Ref.Ref<boolean>;
  readonly setting: OrtresdSetting;
}) {
  const env = yield* HostProcess.Environment;
  const environment = yield* DesktopEnvironment.DesktopEnvironment;
  const fileSystem = yield* FileSystem.FileSystem;
  const markerPath = fallbackMarkerPath(environment);
  const decision = decide({
    policy: yield* readPolicy(),
    backend: input.backend,
    mtls: mtlsRequested(env),
    sessionFallback: yield* Ref.get(input.sessionFallback),
    env: envSwitch(env),
    setting: input.setting,
    fallbackMarker: yield* fileSystem.exists(markerPath).pipe(Effect.orElseSucceed(() => true)),
  });
  const binaryPath = decision.enabled ? yield* resolveBinary() : Option.none<string>();
  yield* logInfo(decisionLogLine(decision, decision.enabled && Option.isNone(binaryPath)));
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
