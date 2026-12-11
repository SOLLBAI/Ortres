// @effect-diagnostics nodeBuiltinImport:off -- Reads the app's shared library for provider adapters.
import * as NodeFSP from "node:fs/promises";
import * as NodePath from "node:path";

import {
  marketplaceInstallationAppliesToSession,
  readMarketplaceMcpInstallations,
  type MarketplaceMcpSessionScope,
} from "./mcpScope.ts";

/** A server from the app's shared library, in a transport-neutral shape every adapter can map. */
export interface LibraryMcpServer {
  readonly name: string;
  readonly transport: "stdio" | "http" | "sse";
  readonly command?: string;
  readonly args: ReadonlyArray<string>;
  readonly env?: Readonly<Record<string, string>>;
  readonly url?: string;
  readonly headers?: Readonly<Record<string, string>>;
}

/** The shared library's servers a session may use, and the Marketplace tools it turned off. */
export interface LibraryMcpSelection {
  readonly servers: ReadonlyArray<LibraryMcpServer>;
  /** Marketplace tool ids keyed by server name, for harnesses with a per-tool deny option. */
  readonly disabledTools: Readonly<Record<string, ReadonlyArray<string>>>;
}

const LIBRARY_MCP_FILE_NAME = "mcp.json";

function isRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function stringRecord(value: unknown): Record<string, string> | undefined {
  if (!isRecord(value)) return undefined;
  const entries = Object.entries(value).filter(
    (entry): entry is [string, string] => typeof entry[1] === "string",
  );
  return entries.length === 0 ? undefined : Object.fromEntries(entries);
}

/** The app library lives beside the server's state directory, sharing it with every harness. */
function libraryDirectoryOf(baseDir: string): string {
  return NodePath.join(baseDir, "library");
}

/**
 * The shared library's enabled MCP servers, filtered to the session's Marketplace scope and tool
 * availability. A hand-written `mcp.json` and the Marketplace write the same
 * `mcpServers`/`mcp`/`servers` groups, so each is read the same way.
 */
export async function readLibraryMcpSelection(
  baseDir: string,
  scope?: MarketplaceMcpSessionScope,
): Promise<LibraryMcpSelection> {
  let contents: string;
  try {
    contents = await NodeFSP.readFile(
      NodePath.join(libraryDirectoryOf(baseDir), LIBRARY_MCP_FILE_NAME),
      "utf8",
    );
  } catch {
    return { servers: [], disabledTools: {} };
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(contents) as unknown;
  } catch {
    return { servers: [], disabledTools: {} };
  }
  if (!isRecord(parsed)) return { servers: [], disabledTools: {} };
  const installations = await readMarketplaceMcpInstallations(libraryDirectoryOf(baseDir));
  const servers: LibraryMcpServer[] = [];
  const disabledTools: Record<string, ReadonlyArray<string>> = {};
  const seen = new Set<string>();
  for (const group of [parsed.mcpServers, parsed.mcp, parsed.servers]) {
    if (!isRecord(group)) continue;
    for (const [rawName, raw] of Object.entries(group)) {
      const name = rawName.trim();
      if (name === "" || seen.has(name) || !isRecord(raw)) continue;
      seen.add(name);
      if (raw.disabled === true) continue;
      const installation = installations.get(name);
      if (installation !== undefined) {
        if (!marketplaceInstallationAppliesToSession(installation, scope)) continue;
        if (installation.disabledTools.length > 0) {
          disabledTools[name] = installation.disabledTools;
        }
      }
      const env = stringRecord(raw.env);
      const headers = stringRecord(raw.headers);
      const url = typeof raw.url === "string" ? raw.url.trim() : "";
      const command = typeof raw.command === "string" ? raw.command.trim() : "";
      if (command !== "") {
        servers.push({
          name,
          transport: "stdio",
          command,
          args: Array.isArray(raw.args) ? raw.args.map(String) : [],
          ...(env === undefined ? {} : { env }),
        });
      } else if (url !== "") {
        servers.push({
          name,
          transport: raw.type === "sse" || raw.transport === "sse" ? "sse" : "http",
          args: [],
          url,
          ...(headers === undefined ? {} : { headers }),
        });
      }
    }
  }
  return { servers, disabledTools };
}
