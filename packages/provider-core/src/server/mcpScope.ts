// @effect-diagnostics nodeBuiltinImport:off -- Reads the marketplace state stored beside mcp.json.
import * as NodeFSP from "node:fs/promises";
import * as NodePath from "node:path";

const MARKETPLACE_STATE_FILE_NAME = "marketplace-state.json";

/** What a session is, for deciding whether a Marketplace MCP install applies to it. */
export interface MarketplaceMcpSessionScope {
  readonly projectId?: string | null;
  readonly providerInstanceId?: string | null;
  readonly agentProfileId?: string | null;
}

export interface MarketplaceMcpInstallation {
  /** The name the library's mcp.json uses for this server. */
  readonly serverName: string;
  readonly enabled: boolean;
  readonly scope: "global" | "project" | "agent";
  readonly projectIds: ReadonlyArray<string>;
  readonly agentIds: ReadonlyArray<string>;
  /** Tools the user turned off in the Marketplace. */
  readonly disabledTools: ReadonlyArray<string>;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function stringArray(value: unknown): string[] {
  return Array.isArray(value)
    ? value.filter((entry): entry is string => typeof entry === "string")
    : [];
}

/** Marketplace item ids carry a category prefix; the library names its servers by the slug alone. */
function marketplaceServerName(itemId: string): string {
  return itemId.slice(itemId.indexOf(":") + 1).replace(/[^a-zA-Z0-9._-]+/g, "-");
}

/**
 * The Marketplace installs that name an MCP server, keyed by the server name in mcp.json. An
 * unreadable state file yields nothing, so a hand-written mcp.json still loads.
 */
export async function readMarketplaceMcpInstallations(
  libraryDirectory: string,
): Promise<ReadonlyMap<string, MarketplaceMcpInstallation>> {
  const installations = new Map<string, MarketplaceMcpInstallation>();
  let raw: string;
  try {
    raw = await NodeFSP.readFile(
      NodePath.join(libraryDirectory, MARKETPLACE_STATE_FILE_NAME),
      "utf8",
    );
  } catch {
    return installations;
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw) as unknown;
  } catch {
    return installations;
  }
  if (!isRecord(parsed) || !isRecord(parsed.installations)) return installations;
  for (const [key, stored] of Object.entries(parsed.installations)) {
    if (!isRecord(stored)) continue;
    const itemId = typeof stored.itemId === "string" ? stored.itemId : key;
    if (!itemId.startsWith("mcp:")) continue;
    const serverName = marketplaceServerName(itemId);
    installations.set(serverName, {
      serverName,
      enabled: stored.enabled !== false,
      scope: stored.scope === "project" || stored.scope === "agent" ? stored.scope : "global",
      projectIds: stringArray(stored.projectIds),
      agentIds: stringArray(stored.agentIds),
      disabledTools: Array.isArray(stored.tools)
        ? stored.tools.flatMap((tool) =>
            isRecord(tool) && tool.enabled === false && typeof tool.name === "string"
              ? [tool.name]
              : [],
          )
        : [],
    });
  }
  return installations;
}

async function forgetMarketplaceInstallation(
  libraryDirectory: string,
  prefix: "skill:" | "mcp:",
  slug: string,
): Promise<void> {
  const statePath = NodePath.join(libraryDirectory, MARKETPLACE_STATE_FILE_NAME);
  let raw: string;
  try {
    raw = await NodeFSP.readFile(statePath, "utf8");
  } catch {
    return;
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw) as unknown;
  } catch {
    return;
  }
  if (!isRecord(parsed) || !isRecord(parsed.installations)) return;
  const installations = { ...parsed.installations };
  let changed = false;
  for (const [key, stored] of Object.entries(installations)) {
    if (!isRecord(stored)) continue;
    const itemId = typeof stored.itemId === "string" ? stored.itemId : key;
    if (!itemId.startsWith(prefix)) continue;
    if (marketplaceServerName(itemId) !== slug) continue;
    delete installations[key];
    changed = true;
  }
  if (!changed) return;
  await NodeFSP.writeFile(statePath, JSON.stringify({ ...parsed, installations }), "utf8").catch(
    () => undefined,
  );
}

/**
 * Drops skill installations for one library folder slug from the state file, so a skill removed
 * in Settings stops reading as Marketplace-installed. Best-effort: an unreadable state file is
 * left alone rather than overwritten.
 */
export function forgetMarketplaceSkillInstallation(
  libraryDirectory: string,
  slug: string,
): Promise<void> {
  return forgetMarketplaceInstallation(libraryDirectory, "skill:", slug);
}

/** Drops MCP installations for one library server name; see the skill variant above. */
export function forgetMarketplaceMcpInstallation(
  libraryDirectory: string,
  serverName: string,
): Promise<void> {
  return forgetMarketplaceInstallation(libraryDirectory, "mcp:", serverName);
}

/**
 * Scope with no target list applies everywhere, matching installs saved before the workspace sent
 * project or agent ids.
 */
export function marketplaceInstallationAppliesToSession(
  installation: MarketplaceMcpInstallation,
  scope: MarketplaceMcpSessionScope | undefined,
): boolean {
  if (!installation.enabled) return false;
  if (scope === undefined || installation.scope === "global") return true;
  if (installation.scope === "project") {
    return (
      installation.projectIds.length === 0 ||
      (scope.projectId != null && installation.projectIds.includes(scope.projectId))
    );
  }
  return (
    installation.agentIds.length === 0 ||
    (scope.providerInstanceId != null &&
      installation.agentIds.includes(scope.providerInstanceId)) ||
    (scope.agentProfileId != null && installation.agentIds.includes(scope.agentProfileId))
  );
}
