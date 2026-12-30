/**
 * `ortresd --attach` in front of the local Node backend, when `decide` turns it on;
 * Node keeps its fd 3–7 because the desktop still starts it. Protocol: rust/crates/ortresd/src/attach.rs.
 * A failure falls back to Node alone with a per-version marker; the first crash
 * after ready within CRASH_WINDOW restarts the pair instead.
 */
import * as HostProcess from "@ortres/shared/HostProcess";
import * as OrtresdAttach from "@ortres/shared/ortresdAttach";
import * as Clock from "effect/Clock";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Option from "effect/Option";
import * as Ref from "effect/Ref";
import * as Schema from "effect/Schema";

import * as DesktopEnvironment from "../app/DesktopEnvironment.ts";
import * as DesktopObservability from "../app/DesktopObservability.ts";
import type { OrtresdSetting } from "../settings/DesktopAppSettings.ts";

/** Over the user setting and the build's default. */
export const SWITCH_ENV = OrtresdAttach.SWITCH_ENV;
export const {
  ATTACH_TIMEOUT,
  VERSION_FILE,
  parseAttachLine,
  parseExpectedVersion,
  reasonForExit,
} = OrtresdAttach;
export type OrtresdSession = OrtresdAttach.OrtresdSession;

/** The opt-in of the first builds; read the same way, only when SWITCH_ENV is unset. */
export const LEGACY_SWITCH_ENV = "ORTRES_EXPERIMENTAL_ORTRESD";

/** After Node reports ready, how long ortresd may take to bind the public port. */
export const READY_TIMEOUT = Duration.seconds(10);
/** One request through ortresd to the public port must succeed within this. */
export const PROBE_TIMEOUT = Duration.seconds(5);

/**
 * Next to the binary: `{"defaultOn":<bool>,"forceOff":<bool>,"withoutNode":<bool>}`, written by
 * scripts/build-desktop-artifact.ts. A release turns ortresd on; forceOff
 * (`--ortresd-force-off`) keeps it off whatever else is set. With withoutNode
 * (`--without-node`) ortresd is the whole server and no Node starts.
 */
export const POLICY_FILE = "policy.json";

const { logWarning, logInfo } = DesktopObservability.makeComponentLogger("desktop-ortresd");

/** Short codes for the log and the marker file; never a path or a secret. */
export type FallbackReason =
  | OrtresdAttach.StartFailureReason
  | "crashed"
  | "ready-timeout"
  | "probe-failed"
  | "version-unknown";

/** What the local start config carries when ortresd is enabled for this launch. */
export interface OrtresdLaunch {
  readonly binaryPath: string;
  /** ortresd is the server itself, instead of standing in front of Node. */
  readonly withoutNode?: { readonly webAppPath: string };
  /**
   * The attach line must carry exactly this version. Undefined only for a dev
   * build (`rust/target/debug`) without VERSION_FILE: the check is skipped there.
   */
  readonly expectedVersion?: string;
  /** Records a fallback so this session and later launches of this app version run Node alone. */
  readonly onFallback: (reason: FallbackReason) => Effect.Effect<void>;
}

/** Records one crash after ready; true once it is the CRASHES_BEFORE_FALLBACK-th within CRASH_WINDOW. */
export const recordCrash = Effect.fn("desktop.ortresd.recordCrash")(function* (
  history: Ref.Ref<ReadonlyArray<number>>,
) {
  const now = yield* Clock.currentTimeMillis;
  const windowMs = Duration.toMillis(OrtresdAttach.CRASH_WINDOW);
  const recent = yield* Ref.updateAndGet(history, (crashes) => [
    ...crashes.filter((at) => now - at < windowMs),
    now,
  ]);
  return recent.length >= OrtresdAttach.CRASHES_BEFORE_FALLBACK;
});

/** SWITCH_ENV, else LEGACY_SWITCH_ENV; undefined when neither holds a known value. */
export const envSwitch = (env: NodeJS.ProcessEnv): "on" | "off" | undefined =>
  OrtresdAttach.readSwitch(env[SWITCH_ENV]) ?? OrtresdAttach.readSwitch(env[LEGACY_SWITCH_ENV]);

const FALSE_VALUES = new Set(["", "0", "false", "no", "off", "n"]);

/**
 * The server turns on local mTLS from these env vars (apps/server/src/cli/config.ts);
 * the desktop passes its env through, so it can tell before starting anything.
 */
const mtlsRequested = (env: NodeJS.ProcessEnv): boolean =>
  !FALSE_VALUES.has(env.ORTRES_MTLS?.trim().toLowerCase() ?? "") ||
  ["ORTRES_TLS_CERT", "ORTRES_TLS_KEY", "ORTRES_TLS_CA"].some(
    (name) => (env[name]?.length ?? 0) > 0,
  );

export interface OrtresdPolicy {
  readonly defaultOn: boolean;
  readonly forceOff: boolean;
  readonly withoutNode?: boolean;
}

/** The web app for browsers, beside a binary that runs without Node: Node's is in an archive. */
const WEB_APP_DIRECTORY = "web";

/** No POLICY_FILE (a dev build, or a build from before it): off unless turned on. */
export const MISSING_POLICY: OrtresdPolicy = { defaultOn: false, forceOff: false };

const PolicyDocument = Schema.Struct({
  defaultOn: Schema.Boolean,
  forceOff: Schema.Boolean,
  withoutNode: Schema.optionalKey(Schema.Boolean),
});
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
const readPolicy = Effect.fn("desktop.ortresd.readPolicy")(function* () {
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
const resolveBinary = Effect.fn("desktop.ortresd.resolveBinary")(function* () {
  const environment = yield* DesktopEnvironment.DesktopEnvironment;
  const fileSystem = yield* FileSystem.FileSystem;
  const candidate = environment.path.join(
    binaryDirectory(environment),
    OrtresdAttach.binaryName(environment.platform),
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
  const policy = yield* readPolicy();
  const decision = decide({
    policy,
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
  const withoutNode = Option.exists(policy, (it) => it.withoutNode === true);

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
    ...(withoutNode
      ? {
          withoutNode: {
            webAppPath: environment.path.join(binaryDirectory(environment), WEB_APP_DIRECTORY),
          },
        }
      : {}),
    ...(Option.isSome(expected) ? { expectedVersion: expected.value } : {}),
  });
});

/** Starts ortresd in the current scope, logging as the desktop does. */
export const start = (
  binaryPath: string,
  options?: {
    readonly attachTimeout?: Duration.Duration;
    readonly expectedVersion?: string | undefined;
    /** Each stderr line of ortresd, for the backend output log. */
    readonly onStderrLine?: (line: string) => Effect.Effect<void>;
  },
) =>
  OrtresdAttach.start(binaryPath, {
    onStderrLine: (line) => logInfo(line),
    ...options,
    onWarning: (message) => logWarning(message),
  });
