import * as HostProcess from "@t3tools/shared/HostProcess";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Option from "effect/Option";
import * as Path from "effect/Path";

/**
 * `native/acp-mcp-bridge`: the stdio MCP bridge ACP agents spawn per session, as a
 * few-megabyte binary instead of a Node runtime each. Missing binary -> Node bridge.
 */
const ACP_MCP_BRIDGE_PATH_ENV = "T3_ACP_MCP_BRIDGE_PATH";

/** Setting the override to this value keeps the Node bridge. */
const NODE_ACP_MCP_BRIDGE = "node";

function acpMcpBridgeExecutableName(platform: NodeJS.Platform): string {
  return platform === "win32" ? "t3-acp-mcp-bridge.exe" : "t3-acp-mcp-bridge";
}

export interface AcpMcpBridgeCandidateInput {
  readonly path: Pick<Path.Path, "join" | "resolve" | "dirname">;
  readonly platform: NodeJS.Platform;
  readonly executablePath: string;
  /** Electron's `process.resourcesPath`, when the server runs inside the app. */
  readonly resourcesPath: string | undefined;
  /** Directory of the running module (`import.meta.dirname`). */
  readonly moduleDirectory: string;
}

/** Candidate executables, most specific first. */
export function acpMcpBridgeCandidates(input: AcpMcpBridgeCandidateInput): ReadonlyArray<string> {
  const { path } = input;
  const executable = acpMcpBridgeExecutableName(input.platform);
  const bundled = [
    ...(input.resourcesPath ? [path.join(input.resourcesPath, "acp-mcp-bridge", executable)] : []),
    // Packaged server: resources/{app,server}.asar/apps/server/dist -> resources/acp-mcp-bridge.
    path.resolve(input.moduleDirectory, "../../../../acp-mcp-bridge", executable),
    path.join(path.dirname(input.executablePath), "resources", "acp-mcp-bridge", executable),
    path.resolve(path.dirname(input.executablePath), "../Resources/acp-mcp-bridge", executable),
  ];
  // packages/provider-acp/src/server and apps/server/dist both sit below the repo root.
  const development = [
    path.resolve(input.moduleDirectory, "../../../../native/acp-mcp-bridge"),
    path.resolve(input.moduleDirectory, "../../../native/acp-mcp-bridge"),
  ].flatMap((crate) =>
    ["release", "debug"].map((profile) => path.join(crate, "target", profile, executable)),
  );
  return [...new Set([...bundled, ...development])];
}

function currentResourcesPath(): string | undefined {
  const resourcesPath = (process as NodeJS.Process & { readonly resourcesPath?: string })
    .resourcesPath;
  return typeof resourcesPath === "string" && resourcesPath.length > 0 ? resourcesPath : undefined;
}

/** The native bridge to spawn, or undefined to keep the Node `acp-mcp-bridge` subcommand. */
export const resolveNativeAcpMcpBridge = Effect.fn("nativeAcpMcpBridge.resolve")(function* () {
  const fileSystem = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const environment = yield* HostProcess.Environment;
  const override = environment[ACP_MCP_BRIDGE_PATH_ENV]?.trim();
  if (override?.toLowerCase() === NODE_ACP_MCP_BRIDGE) return undefined;
  const candidates = override
    ? [override]
    : acpMcpBridgeCandidates({
        path,
        platform: yield* HostProcess.Platform,
        executablePath: yield* HostProcess.ExecutablePath,
        resourcesPath: currentResourcesPath(),
        moduleDirectory: import.meta.dirname,
      });
  for (const candidate of candidates) {
    const info = yield* fileSystem.stat(candidate).pipe(Effect.option);
    if (Option.isSome(info) && info.value.type === "File") return candidate;
  }
  return undefined;
});
