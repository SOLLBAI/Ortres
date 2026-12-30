// @effect-diagnostics nodeBuiltinImport:off -- Hashing a large file in parts has no Effect equivalent.
import * as NodeCrypto from "node:crypto";
import * as NodeOS from "node:os";

import { currentDesktopBootstrapToken } from "@ortres/shared/desktopBootstrapToken";
import {
  DESKTOP_READINESS_CHALLENGE_PARAM,
  DESKTOP_READINESS_PROOF_PATH,
  isValidDesktopReadinessProof,
} from "@ortres/shared/desktopReadinessProof";
import * as HostProcess from "@ortres/shared/HostProcess";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as SecureRandom from "effect/crypto/SecureRandom";
import * as Mac from "effect/crypto/Mac";
import * as Effect from "effect/Effect";
import * as Hex from "effect/encoding/Hex";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as PlatformError from "effect/PlatformError";
import * as Ref from "effect/Ref";
import * as Stream from "effect/Stream";
import * as SynchronizedRef from "effect/SynchronizedRef";

import * as DesktopBackendManager from "./DesktopBackendManager.ts";
import * as DesktopOrtresd from "./DesktopOrtresd.ts";
import * as DesktopCliShim from "../app/DesktopCliShim.ts";
import * as DesktopEnvironment from "../app/DesktopEnvironment.ts";
import * as DesktopState from "../app/DesktopState.ts";
import * as DesktopServerExposure from "./DesktopServerExposure.ts";
import * as DesktopShellEnvironment from "../shell/DesktopShellEnvironment.ts";
import * as DesktopAppSettings from "../settings/DesktopAppSettings.ts";
import * as DesktopWslEnvironment from "../wsl/DesktopWslEnvironment.ts";

export class DesktopBackendConfiguration extends Context.Service<
  DesktopBackendConfiguration,
  {
    readonly resolvePrimary: Effect.Effect<
      DesktopBackendManager.DesktopBackendStartConfig,
      PlatformError.PlatformError
    >;
    readonly resolveWsl: (input: {
      readonly port: number;
      readonly distro: string | null;
    }) => Effect.Effect<
      DesktopBackendManager.DesktopBackendStartConfig,
      PlatformError.PlatformError
    >;
    readonly resolvePrimaryLabel: Effect.Effect<string>;
    readonly currentBootstrapToken: Effect.Effect<string, PlatformError.PlatformError>;
  }
>()("@ortres/desktop/backend/DesktopBackendConfiguration") {}

const DESKTOP_BACKEND_ENV_NAMES = [
  "ORTRES_PORT",
  "ORTRES_MODE",
  "ORTRES_NO_BROWSER",
  "ORTRES_HOST",
  "ORTRES_DESKTOP_WS_URL",
  "ORTRES_DESKTOP_LAN_HOST",
  "ORTRES_DESKTOP_HTTPS_ENDPOINTS",
  "ORTRES_TAILSCALE_SERVE",
  "ORTRES_TAILSCALE_SERVE_PORT",
  // Of the renderer. ortresd refuses to start with it.
  "VITE_DEV_SERVER_URL",
  // Set below for the local server only: it names this app's Electron.
  "ORTRES_FALLBACK_NODE_PATH",
] as const;

// Windows forwards these variables into WSL only through WSLENV.
const WSL_FORWARDED_ENV_NAMES = [
  "OPENAI_API_KEY",
  "ANTHROPIC_API_KEY",
  "ORTRES_GITHUB_APP_CLIENT_ID",
] as const;

const WSL_SERVER_SYSTEM_PATH = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

const backendChildEnvPatch = (): Record<string, string | undefined> =>
  Object.fromEntries(DESKTOP_BACKEND_ENV_NAMES.map((name) => [name, undefined]));

const getWslEnvEntryName = (entry: string): string => {
  const slashIndex = entry.indexOf("/");
  return slashIndex === -1 ? entry : entry.slice(0, slashIndex);
};

const mergeWslEnv = (
  existingWslEnv: string | undefined,
  forwardedEnvNames: ReadonlyArray<string>,
): string | undefined => {
  const existing = existingWslEnv?.trim() ?? "";

  const seenNames = new Set(
    existing
      .split(":")
      .map((entry) => getWslEnvEntryName(entry.trim()))
      .filter((name) => name.length > 0),
  );

  const additions = forwardedEnvNames.filter((name) => !seenNames.has(name));

  // Preserve empty segments and duplicates in the user's WSLENV; only append required variables.
  const parts = [existing, ...additions].filter((part) => part.length > 0);
  return parts.length > 0 ? parts.join(":") : undefined;
};

function resourceMonitorBinaryName(platform: NodeJS.Platform): string {
  return platform === "win32" ? "t3-resource-monitor.exe" : "t3-resource-monitor";
}

const resolveResourceMonitorPath = Effect.fn(
  "desktop.backendConfiguration.resolveResourceMonitorPath",
)(function* () {
  const environment = yield* DesktopEnvironment.DesktopEnvironment;
  const fileSystem = yield* FileSystem.FileSystem;
  const binaryName = resourceMonitorBinaryName(environment.platform);
  const candidates = environment.isDevelopment
    ? [
        environment.path.join(
          environment.rootDir,
          "native/resource-monitor/target/release",
          binaryName,
        ),
        environment.path.join(
          environment.rootDir,
          "native/resource-monitor/target/debug",
          binaryName,
        ),
      ]
    : environment.isPackaged
      ? [environment.path.join(environment.resourcesPath, "resource-monitor", binaryName)]
      : environment.resolveResourcePathCandidates(
          environment.path.join("resource-monitor", binaryName),
        );

  for (const candidate of candidates) {
    if (yield* fileSystem.exists(candidate).pipe(Effect.orElseSucceed(() => false))) {
      return Option.some(candidate);
    }
  }

  return Option.none<string>();
});

interface SharedBootstrapInput {
  readonly bootstrapToken: string;
  readonly bootstrapSecret: string;
  readonly hostScope: string;
}

// Matches the server's DESKTOP_HOST_SCOPE_ENV.
const DESKTOP_HOST_SCOPE_ENV = "ORTRES_DESKTOP_HOST_SCOPE";
const HOST_SCOPE_FILE_NAME = "desktop-host-scope";
const HOST_SCOPE_PATTERN = /^[0-9a-f]{32}$/;

/**
 * Not a credential: it only tells this install's Windows and WSL servers that
 * they run on one machine, so usage both read from one Windows directory counts
 * once. Persisted so summaries from earlier launches still match.
 */
const readOrCreateHostScope = Effect.gen(function* () {
  const fileSystem = yield* FileSystem.FileSystem;
  const environment = yield* DesktopEnvironment.DesktopEnvironment;
  const random = yield* SecureRandom.SecureRandom;
  const scopePath = environment.path.join(environment.stateDir, HOST_SCOPE_FILE_NAME);
  const existing = (yield* fileSystem
    .readFileString(scopePath)
    .pipe(Effect.orElseSucceed(() => ""))).trim();
  if (HOST_SCOPE_PATTERN.test(existing)) return existing;
  const scope = Hex.encode(yield* random.randomBytes(16).pipe(Effect.orDie));
  yield* fileSystem.makeDirectory(environment.stateDir, { recursive: true }).pipe(
    Effect.andThen(fileSystem.writeFileString(scopePath, scope)),
    Effect.catch((cause) =>
      Effect.logWarning("Could not persist the desktop host scope.", { cause }),
    ),
  );
  return scope;
});

interface WslPreflightSuccess {
  readonly _tag: "Ready";
  readonly runningDistro: string;
  readonly entryPath: string;
  readonly staticDir: Option.Option<string>;
  readonly resolvedPath: string;
  readonly t3Home: string;
  readonly runtimeId: string;
}

interface WslPreflightFailure {
  readonly _tag: "Failed";
  readonly reason: string;
  readonly fatal: boolean;
  readonly retryLimit?: number;
}

const WSL_TRANSIENT_PREFLIGHT_RETRY_LIMIT = 12;

const hashFile = Effect.fn("desktop.backendConfiguration.hashFile")(function* (path: string) {
  const fileSystem = yield* FileSystem.FileSystem;
  const hash = NodeCrypto.createHash("sha256");
  yield* fileSystem
    .stream(path)
    .pipe(Stream.runForEach((chunk) => Effect.sync(() => hash.update(chunk))));
  return hash.digest("hex");
});

const runWslPreflight = Effect.fn("desktop.backendConfiguration.wslPreflight")(function* (input: {
  readonly distro: string | null;
  readonly binary: DesktopOrtresd.OrtresdBinary;
}): Effect.fn.Return<
  WslPreflightSuccess | WslPreflightFailure,
  never,
  | DesktopEnvironment.DesktopEnvironment
  | DesktopWslEnvironment.DesktopWslEnvironment
  | FileSystem.FileSystem
> {
  const environment = yield* DesktopEnvironment.DesktopEnvironment;
  const wslEnv = yield* DesktopWslEnvironment.DesktopWslEnvironment;
  const fileSystem = yield* FileSystem.FileSystem;

  const wslAvailable = yield* wslEnv.isAvailable;
  if (!wslAvailable) {
    return {
      _tag: "Failed",
      reason: "WSL is not available on this system",
      fatal: false,
    } as const;
  }

  const distroProbe = yield* wslEnv.probeDistros.pipe(
    Effect.map((distros) => ({ _tag: "Success", distros }) as const),
    Effect.catch((error) => Effect.succeed({ _tag: "Failure", error } as const)),
  );
  if (distroProbe._tag === "Failure") {
    return {
      _tag: "Failed",
      reason: `Unable to list WSL distributions: ${distroProbe.error.message}`,
      fatal: false,
    } as const;
  }

  const installedDistros = distroProbe.distros;
  const runningDistro = input.distro
    ? (installedDistros.find(
        (installed) => installed.name.toLowerCase() === input.distro?.toLowerCase(),
      )?.name ?? null)
    : (installedDistros.find((installed) => installed.isDefault)?.name ?? null);
  if (runningDistro === null) {
    return {
      _tag: "Failed",
      reason: input.distro
        ? `WSL distro is not installed: ${input.distro}`
        : installedDistros.length === 0
          ? "WSL has no installed distributions"
          : "WSL has no default distribution",
      fatal: true,
    } as const;
  }

  const binaryExists = yield* fileSystem
    .exists(input.binary.path)
    .pipe(Effect.orElseSucceed(() => false));
  if (!binaryExists) {
    return { _tag: "Failed", reason: input.binary.missingReason, fatal: true } as const;
  }

  // Probe first: the runtime cache lives under the home of the login shell.
  const probe = yield* wslEnv.probeRuntime(runningDistro);
  if (!probe.ok) {
    return { _tag: "Failed", reason: probe.reason, fatal: false } as const;
  }
  const t3Home =
    probe.t3Home ?? (environment.isDevelopment ? `${probe.defaultHome}/dev` : probe.defaultHome);

  const sha256 = yield* hashFile(input.binary.path).pipe(Effect.option);
  if (Option.isNone(sha256)) {
    return {
      _tag: "Failed",
      reason: `Could not read the WSL server at ${input.binary.path}`,
      fatal: false,
    } as const;
  }
  const runtimeId = `sha256-${sha256.value}`;
  const runtime = yield* wslEnv.prepareRuntime(
    runningDistro,
    { windowsPath: input.binary.path, runtimeId, sha256: sha256.value },
    t3Home,
  );
  if (!runtime.ok) {
    return {
      _tag: "Failed",
      reason: `WSL runtime unavailable: ${runtime.reason}`,
      fatal: true,
    } as const;
  }

  return {
    _tag: "Ready",
    runningDistro,
    entryPath: `${runtime.linuxAppRoot}/t3`,
    // Only browsers need these files, so a distro without drive mounts still gets a server.
    staticDir: yield* wslEnv.windowsToWslPath(runningDistro, environment.clientAssetsDir),
    resolvedPath: probe.resolvedPath,
    t3Home,
    runtimeId,
  } as const;
});

// In WSL2 mirrored mode, eth0 matches a host IP; use loopback for the renderer.
const isLocalHostIpv4 = (ip: string): boolean => {
  const interfaces = NodeOS.networkInterfaces();
  for (const list of Object.values(interfaces)) {
    if (!list) continue;
    for (const entry of list) {
      const family = String(entry.family);
      if ((family === "IPv4" || family === "4") && entry.address === ip) return true;
    }
  }
  return false;
};

const resolvePrimaryStartConfig = Effect.fn("desktop.backendConfiguration.resolvePrimary")(
  function* (
    input: SharedBootstrapInput & {
      readonly resourceMonitorPath: Option.Option<string>;
      readonly cliPath: Option.Option<string>;
      readonly shellEnvironmentPrepared: boolean;
      readonly desktopAppUpdate: boolean;
      readonly ortresd: DesktopOrtresd.OrtresdBinary;
    },
  ): Effect.fn.Return<
    DesktopBackendManager.DesktopBackendStartConfig,
    never,
    DesktopEnvironment.DesktopEnvironment | DesktopServerExposure.DesktopServerExposure
  > {
    const environment = yield* DesktopEnvironment.DesktopEnvironment;
    const serverExposure = yield* DesktopServerExposure.DesktopServerExposure;
    const backendExposure = yield* serverExposure.backendConfig;
    const executablePath = yield* HostProcess.ExecutablePath;

    const bootstrap = {
      mode: "desktop" as const,
      noBrowser: true,
      port: backendExposure.port,
      t3Home: environment.baseDir,
      host: backendExposure.bindHost,
      desktopBootstrapToken: input.bootstrapToken,
      desktopBootstrapSecret: input.bootstrapSecret,
      shellEnvironmentPrepared: input.shellEnvironmentPrepared,
      tailscaleServeEnabled: backendExposure.tailscaleServeEnabled,
      tailscaleServePort: backendExposure.tailscaleServePort,
      desktopHostFd: 4,
      desktopHostControlFd: 5,
      desktopAppUpdate: input.desktopAppUpdate,
      desktopBrowserFd: 6,
      desktopBrowserControlFd: 7,
      ...Option.match(input.resourceMonitorPath, {
        onNone: () => ({}),
        onSome: (resourceMonitorPath) => ({ resourceMonitorPath }),
      }),
    };

    return {
      executablePath: input.ortresd.path,
      args: ["--without-node", "--bootstrap-fd", "3", "--static-dir", environment.clientAssetsDir],
      entryPath: input.ortresd.path,
      missingEntryReason: input.ortresd.missingReason,
      cwd: environment.backendCwd,
      env: {
        ...backendChildEnvPatch(),
        ORTRES_DESKTOP_SHELL_DISCOVERY_PENDING: "1",
        ORTRES_CLI_PATH: Option.getOrUndefined(input.cliPath),
        // For a user without Node.js: Electron runs as one.
        ORTRES_FALLBACK_NODE_PATH: executablePath,
        [DESKTOP_HOST_SCOPE_ENV]: input.hostScope,
      },
      extendEnv: true,
      bootstrap,
      bootstrapDelivery: "fd3",
      httpBaseUrl: backendExposure.httpBaseUrl,
      captureOutput: true,
      preflightFailure: Option.none(),
    } satisfies DesktopBackendManager.DesktopBackendStartConfig;
  },
);

interface LaunchReadiness {
  readonly secret: string;
  readonly probe: Effect.Effect<DesktopBackendManager.BackendReadinessProbe>;
}

const resolveWslStartConfig = Effect.fn("desktop.backendConfiguration.resolveWsl")(function* (
  input: SharedBootstrapInput & {
    readonly port: number;
    readonly distro: string | null;
    readonly readiness: LaunchReadiness;
  },
): Effect.fn.Return<
  DesktopBackendManager.DesktopBackendStartConfig,
  never,
  | DesktopEnvironment.DesktopEnvironment
  | DesktopWslEnvironment.DesktopWslEnvironment
  | FileSystem.FileSystem
> {
  const environment = yield* DesktopEnvironment.DesktopEnvironment;
  const wslEnvironment = yield* DesktopWslEnvironment.DesktopWslEnvironment;
  const env = yield* HostProcess.Environment;

  // wslhost loopback forwarding is unreliable on some Windows hosts; advertise the WSL IP instead.
  const wslBindHost = "0.0.0.0";

  const bootstrap = {
    mode: "desktop" as const,
    noBrowser: true,
    port: input.port,
    // Omit t3Home to keep the Linux backend from sharing the primary's Windows SQLite file.
    host: wslBindHost,
    desktopBootstrapToken: input.bootstrapToken,
    desktopBootstrapSecret: input.bootstrapSecret,
    desktopReadinessSecret: input.readiness.secret,
    // PortSchema rejects 0 even when Tailscale Serve is disabled.
    tailscaleServeEnabled: false,
    tailscaleServePort: 443,
  };

  const binary = yield* DesktopOrtresd.resolveLinuxBinary();
  const preflight = yield* runWslPreflight({ distro: input.distro, binary });

  // Pin the preflight distro so a default change cannot race backend startup.
  const runningDistro = preflight._tag === "Ready" ? preflight.runningDistro : null;
  const distroForConfig = runningDistro ?? input.distro;

  const distroIp = yield* wslEnvironment.getDistroIp(distroForConfig);
  const usesSharedNetworkStack = Option.match(distroIp, {
    onNone: () => false,
    onSome: (ip) => isLocalHostIpv4(ip),
  });
  const rendererHost = usesSharedNetworkStack
    ? "127.0.0.1"
    : Option.getOrElse(distroIp, () => "127.0.0.1");
  const httpBaseUrl = new URL(`http://${rendererHost}:${input.port}`);

  const distroArgs = distroForConfig ? ["-d", distroForConfig] : [];
  const forwardedEnv: Record<string, string> = { [DESKTOP_HOST_SCOPE_ENV]: input.hostScope };
  const forwardedEnvNames: string[] = [DESKTOP_HOST_SCOPE_ENV];
  for (const name of WSL_FORWARDED_ENV_NAMES) {
    const value = env[name];
    if (value !== undefined && value.length > 0) {
      forwardedEnv[name] = value;
      forwardedEnvNames.push(name);
    }
  }

  const parentEnvWithoutT3Home: Record<string, string | undefined> = {};
  for (const [key, value] of Object.entries(env)) {
    if (key === "T3CODE_HOME" || key === "ORTRES_HOME") continue;
    parentEnvWithoutT3Home[key] = value;
  }
  const wslEnv = mergeWslEnv(parentEnvWithoutT3Home.WSLENV, forwardedEnvNames);

  const baseConfig = {
    executablePath: "wsl.exe",
    entryPath: binary.path,
    missingEntryReason: binary.missingReason,
    cwd: environment.backendCwd,
    env: {
      ...parentEnvWithoutT3Home,
      ...backendChildEnvPatch(),
      ...forwardedEnv,
      ...(wslEnv !== undefined ? { WSLENV: wslEnv } : {}),
    },
    // env already excludes ORTRES_HOME; merging the host env would restore it.
    extendEnv: false,
    bootstrap,
    bootstrapDelivery: "stdin" as const,
    httpBaseUrl,
    // wsl.exe carries no control channel, so the backend proves over HTTP that it is this launch.
    readinessProbe: input.readiness.probe,
    captureOutput: true,
    ...(runningDistro !== null ? { runningDistro } : {}),
  };

  if (preflight._tag === "Failed") {
    const retryLimit =
      preflight.retryLimit ?? (preflight.fatal ? undefined : WSL_TRANSIENT_PREFLIGHT_RETRY_LIMIT);
    return {
      ...baseConfig,
      args: [...distroArgs, "--", "true"],
      preflightFailure: Option.some({
        reason: preflight.reason,
        fatal: preflight.fatal,
        ...(retryLimit === undefined ? {} : { retryLimit }),
      }),
    } satisfies DesktopBackendManager.DesktopBackendStartConfig;
  }

  return {
    ...baseConfig,
    args: [
      ...distroArgs,
      // WSL otherwise inherits the Windows-mounted desktop working directory.
      "--cd",
      "~",
      "--exec",
      "env",
      // wsl.exe --exec omits the login-shell PATH needed to find provider CLIs and npm.
      `PATH=${WSL_SERVER_SYSTEM_PATH}:${preflight.resolvedPath}`,
      `ORTRES_HOME=${preflight.t3Home}`,
      `T3CODE_HOME=${preflight.t3Home}`,
      preflight.entryPath,
      "--without-node",
      "--bootstrap-fd",
      "0",
      ...Option.match(preflight.staticDir, {
        onNone: () => [],
        onSome: (staticDir) => ["--static-dir", staticDir],
      }),
    ],
    preflightFailure: Option.none(),
    wslRuntimeId: preflight.runtimeId,
    wslT3Home: preflight.t3Home,
  } satisfies DesktopBackendManager.DesktopBackendStartConfig;
});

/** @public */
export const make = Effect.gen(function* () {
  const environment = yield* DesktopEnvironment.DesktopEnvironment;
  const shellEnvironment = yield* DesktopShellEnvironment.DesktopShellEnvironment;
  const fileSystem = yield* FileSystem.FileSystem;
  const serverExposure = yield* DesktopServerExposure.DesktopServerExposure;
  const wslEnvironment = yield* DesktopWslEnvironment.DesktopWslEnvironment;
  const settings = yield* DesktopAppSettings.DesktopAppSettings;
  const desktopState = yield* DesktopState.DesktopState;
  const mac = yield* Mac.Mac;
  const random = yield* SecureRandom.SecureRandom;
  // Random generation yields; serialize it so concurrent backends cannot capture distinct bootstrap secrets.
  const secretRef = yield* SynchronizedRef.make(Option.none<string>());
  const hostScope = yield* Effect.cached(
    readOrCreateHostScope.pipe(
      Effect.provideService(FileSystem.FileSystem, fileSystem),
      Effect.provideService(DesktopEnvironment.DesktopEnvironment, environment),
      Effect.provideService(SecureRandom.SecureRandom, random),
    ),
  );
  const getOrCreateBootstrapSecret = SynchronizedRef.modifyEffect(secretRef, (current) =>
    Option.match(current, {
      onSome: (secret) => Effect.succeed([secret, current] as const),
      onNone: () =>
        random.randomBytes(32).pipe(
          Effect.map((bytes) => {
            const secret = Hex.encode(bytes);
            return [secret, Option.some(secret)] as const;
          }),
        ),
    }),
  );

  // A secret per launch: only the backend started with it can pass that launch's probe.
  const makeLaunchReadiness = Effect.gen(function* () {
    const secret = Hex.encode(yield* random.randomBytes(32));
    const probe = Effect.gen(function* () {
      const challenge = Hex.encode(yield* random.randomBytes(16).pipe(Effect.orDie));
      return {
        path: `${DESKTOP_READINESS_PROOF_PATH}?${DESKTOP_READINESS_CHALLENGE_PARAM}=${challenge}`,
        accept: (body: string) =>
          isValidDesktopReadinessProof(secret, challenge, body).pipe(
            Effect.provideService(Mac.Mac, mac),
          ),
      };
    });
    return { secret, probe } satisfies LaunchReadiness;
  });

  const sharedInputs = Effect.gen(function* () {
    const bootstrapSecret = yield* getOrCreateBootstrapSecret;
    const bootstrapToken = yield* currentDesktopBootstrapToken(
      bootstrapSecret,
      yield* Clock.currentTimeMillis,
    ).pipe(Effect.provideService(Mac.Mac, mac));
    return {
      bootstrapToken,
      bootstrapSecret,
      hostScope: yield* hostScope,
    } satisfies SharedBootstrapInput;
  });

  const buildWslPrimaryConfig = Effect.gen(function* () {
    const backendExposure = yield* serverExposure.backendConfig;
    const persistedSettings = yield* settings.get;
    const shared = yield* sharedInputs;
    yield* wslEnvironment.preWarm(persistedSettings.wslDistro);
    return yield* resolveWslStartConfig({
      ...shared,
      port: backendExposure.port,
      distro: persistedSettings.wslDistro,
      readiness: yield* makeLaunchReadiness,
    }).pipe(
      Effect.provideService(DesktopEnvironment.DesktopEnvironment, environment),
      Effect.provideService(DesktopWslEnvironment.DesktopWslEnvironment, wslEnvironment),
      Effect.provideService(FileSystem.FileSystem, fileSystem),
    );
  });

  const buildWindowsPrimaryConfig = Effect.gen(function* () {
    const shared = yield* sharedInputs;
    const resourceMonitorPath = yield* resolveResourceMonitorPath().pipe(
      Effect.provideService(FileSystem.FileSystem, fileSystem),
      Effect.provideService(DesktopEnvironment.DesktopEnvironment, environment),
    );
    const cliPath = yield* DesktopCliShim.install.pipe(
      Effect.provideService(FileSystem.FileSystem, fileSystem),
      Effect.provideService(DesktopEnvironment.DesktopEnvironment, environment),
    );
    const shellEnvironmentPrepared = yield* shellEnvironment.installIntoProcess;
    const ortresd = yield* DesktopOrtresd.resolveBinary().pipe(
      Effect.provideService(DesktopEnvironment.DesktopEnvironment, environment),
    );
    return yield* resolvePrimaryStartConfig({
      ...shared,
      resourceMonitorPath,
      cliPath,
      shellEnvironmentPrepared,
      desktopAppUpdate: yield* Ref.get(desktopState.canInstallUpdates),
      ortresd,
    }).pipe(
      Effect.provideService(DesktopEnvironment.DesktopEnvironment, environment),
      Effect.provideService(DesktopServerExposure.DesktopServerExposure, serverExposure),
    );
  });

  // Resolve on each restart so toggling wsl-only takes effect without recreating the pool.
  const describePrimary = Effect.gen(function* () {
    const persistedSettings = yield* settings.get;
    const wslRequested = persistedSettings.wslOnly && persistedSettings.wslBackendEnabled;
    // When WSL is unavailable its controls are hidden; fall back to Windows to keep recovery possible.
    const useWsl = wslRequested && (yield* wslEnvironment.isAvailable);
    return { useWsl, wslRequested, distro: persistedSettings.wslDistro };
  });

  const currentBootstrapToken = Effect.gen(function* () {
    const secret = yield* getOrCreateBootstrapSecret;
    return yield* currentDesktopBootstrapToken(secret, yield* Clock.currentTimeMillis).pipe(
      Effect.provideService(Mac.Mac, mac),
    );
  });

  return DesktopBackendConfiguration.of({
    currentBootstrapToken,
    resolvePrimary: Effect.gen(function* () {
      const { useWsl, wslRequested } = yield* describePrimary;
      if (useWsl) {
        return yield* buildWslPrimaryConfig;
      }
      if (wslRequested) {
        yield* Effect.logWarning(
          "WSL-only backend requested but WSL is unavailable; starting the Windows primary instead.",
        );
      }
      return yield* buildWindowsPrimaryConfig;
    }).pipe(Effect.withSpan("desktop.backendConfiguration.resolvePrimary")),
    resolvePrimaryLabel: Effect.gen(function* () {
      const { useWsl, distro } = yield* describePrimary;
      if (!useWsl) {
        return environment.platform === "win32" ? "Windows" : "Local environment";
      }
      return distro ? `WSL (${distro})` : "WSL";
    }).pipe(Effect.withSpan("desktop.backendConfiguration.resolvePrimaryLabel")),
    // The span options depend on each request's port and distro.
    resolveWsl: Effect.fnUntraced(
      function* (input) {
        const shared = yield* sharedInputs;
        const readiness = yield* makeLaunchReadiness;
        return yield* resolveWslStartConfig({ ...shared, ...input, readiness }).pipe(
          Effect.provideService(DesktopEnvironment.DesktopEnvironment, environment),
          Effect.provideService(DesktopWslEnvironment.DesktopWslEnvironment, wslEnvironment),
          Effect.provideService(FileSystem.FileSystem, fileSystem),
        );
      },
      (effect, input) =>
        effect.pipe(
          Effect.withSpan("desktop.backendConfiguration.resolveWsl", {
            attributes: { port: input.port, distro: input.distro ?? null },
          }),
        ),
    ),
  });
});

export const layer = Layer.effect(DesktopBackendConfiguration, make);
