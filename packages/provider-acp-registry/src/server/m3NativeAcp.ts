import type * as Path from "effect/Path";

/**
 * `m3-native`: the bundled Rust ACP agent host (`native/agent-host`). One process serves
 * many sessions over one stdio connection, so it is the 1000-thread path. It is resolved the way
 * `ResourceMonitorBinary.ts` resolves the resource monitor: an explicit override, then the
 * packaged resources directory, then local Cargo output for development.
 */
export const M3_NATIVE_AGENT_ID = "m3-native";

/**
 * The host runs many `session/new` sessions on one connection (it advertises
 * `_meta.m3.multiSession`). Sharing one process across threads needs the multi-session ACP
 * runtime, so the adapter only passes this through as `supportsMultipleSessionsPerProcess`,
 * which that runtime reads; without it each thread keeps its own process, as today.
 */
export const M3_NATIVE_SUPPORTS_MULTIPLE_SESSIONS = true;

/** Environment variable that points at a specific `m3-agent-host` executable. */
export const M3_AGENT_HOST_PATH_ENV = "M3_AGENT_HOST_PATH";

export function m3AgentHostExecutableName(platform: NodeJS.Platform): string {
  return platform === "win32" ? "m3-agent-host.exe" : "m3-agent-host";
}

function m3AgentHostRustTarget(
  platform: NodeJS.Platform,
  architecture: NodeJS.Architecture,
): string | undefined {
  const arch = architecture === "arm64" ? "aarch64" : architecture === "x64" ? "x86_64" : undefined;
  if (arch === undefined) return undefined;
  if (platform === "darwin") return `${arch}-apple-darwin`;
  if (platform === "linux") return `${arch}-unknown-linux-gnu`;
  if (platform === "win32") return `${arch}-pc-windows-msvc`;
  return undefined;
}

export interface M3AgentHostCandidateInput {
  readonly path: Pick<Path.Path, "join" | "resolve">;
  readonly platform: NodeJS.Platform;
  readonly architecture: NodeJS.Architecture;
  readonly environment: NodeJS.ProcessEnv;
  /** `settings.commandPath`: an explicit executable wins over everything else. */
  readonly commandPath: string;
  /** Electron's `process.resourcesPath` when the server runs inside the packaged app. */
  readonly resourcesPath: string | undefined;
  /** Directory of the running module (`import.meta.dirname`). */
  readonly moduleDirectory: string;
}

/** Candidate executables, most specific first. */
export function m3AgentHostCandidates(input: M3AgentHostCandidateInput): ReadonlyArray<string> {
  const { path } = input;
  const executable = m3AgentHostExecutableName(input.platform);
  const overrides = [
    input.commandPath.trim(),
    input.environment[M3_AGENT_HOST_PATH_ENV]?.trim(),
  ].filter((candidate): candidate is string => Boolean(candidate));
  const bundled = [
    ...(input.resourcesPath ? [path.join(input.resourcesPath, "agent-host", executable)] : []),
    // Packaged server: resources/app.asar/apps/server/dist -> resources/agent-host.
    path.resolve(input.moduleDirectory, "../../../../agent-host", executable),
    path.resolve(input.moduleDirectory, "agent-host", executable),
  ];
  const rustTarget = m3AgentHostRustTarget(input.platform, input.architecture);
  const cargoDirectories = [
    ...(rustTarget ? [path.join("target", rustTarget, "release")] : []),
    path.join("target", "release"),
    path.join("target", "debug"),
  ];
  // packages/provider-acp-registry/src/server and apps/server/dist both sit below the repo root.
  const development = [
    path.resolve(input.moduleDirectory, "../../../../native/agent-host"),
    path.resolve(input.moduleDirectory, "../../../native/agent-host"),
  ].flatMap((crate) =>
    cargoDirectories.map((directory) => path.join(crate, directory, executable)),
  );
  return [...new Set([...overrides, ...bundled, ...development])];
}

export function currentResourcesPath(): string | undefined {
  const resourcesPath = (process as NodeJS.Process & { readonly resourcesPath?: string })
    .resourcesPath;
  return typeof resourcesPath === "string" && resourcesPath.length > 0 ? resourcesPath : undefined;
}
