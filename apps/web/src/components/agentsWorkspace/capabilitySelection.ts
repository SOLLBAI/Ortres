import type { MarketplaceItem } from "@t3tools/contracts";

/**
 * One row in a capability picker. `unavailable` marks an assignment whose marketplace item is
 * gone, disabled, or out of scope; it is still shown so it can be removed.
 */
export interface CapabilityEntry {
  readonly id: string;
  readonly label: string;
  readonly checked: boolean;
  readonly unavailable: boolean;
}

export interface CapabilityOption {
  readonly id: string;
  readonly label: string;
}

export function enabledMcpTools(item: MarketplaceItem) {
  return (item.installation?.tools ?? []).filter((tool) => tool.enabled);
}

/**
 * MCP tools are stored as `serverId/toolName`, so two servers that both expose `search` are
 * independent selections.
 */
export function mcpToolKey(serverId: string, toolName: string): string {
  return `${serverId}/${toolName}`;
}

export function parseMcpToolKey(key: string): { serverId: string; toolName: string } | null {
  const separator = key.indexOf("/");
  if (separator <= 0 || separator === key.length - 1) return null;
  return { serverId: key.slice(0, separator), toolName: key.slice(separator + 1) };
}

export function mcpToolKeysOf(item: MarketplaceItem): ReadonlyArray<string> {
  return enabledMcpTools(item).map((tool) => mcpToolKey(item.id, tool.name));
}

export function isToolOfServer(key: string, serverId: string): boolean {
  return key.startsWith(`${serverId}/`);
}

/**
 * Rows for a picker: every available option plus any assigned id that no longer has one, so an
 * orphaned assignment still has a remove control instead of silently staying in the agent.
 */
export function capabilityEntries(
  available: ReadonlyArray<CapabilityOption>,
  assigned: ReadonlyArray<string>,
): ReadonlyArray<CapabilityEntry> {
  const availableIds = new Set(available.map((option) => option.id));
  const assignedIds = new Set(assigned);
  return [
    ...available.map((option) => ({
      id: option.id,
      label: option.label,
      checked: assignedIds.has(option.id),
      unavailable: false,
    })),
    ...[...assignedIds]
      .filter((id) => !availableIds.has(id))
      .sort()
      .map((id) => ({ id, label: id, checked: true, unavailable: true })),
  ];
}
