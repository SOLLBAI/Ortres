import {
  effectiveMarketplaceScope,
  type AgentAssetSkill,
  type EnvironmentId,
  type MarketplaceCategory,
  type MarketplaceCredentialField,
  type MarketplaceInstallScope,
  type MarketplaceInstallation,
  type MarketplaceItem,
  marketplaceItemSlug,
} from "@ortres/contracts";
import { msg } from "gt-react";
import { m, type MessageResolver } from "../../i18n/messages";
import { resolveEnvironmentOptionLabel } from "../BranchToolbar.logic";

export type MarketplaceSection = "discover" | MarketplaceCategory | "installed" | "updates";
export type MarketplaceSort = "recommended" | "recent" | "name" | "publisher";

/**
 * The machine picker's items. Base UI's Select shows the matching item label for the selected
 * value, so passing these to `items` is what keeps the raw environment id out of the trigger.
 */
export function marketplaceEnvironmentItems(
  environments: ReadonlyArray<{
    readonly environmentId: EnvironmentId;
    readonly label: string;
    readonly isPrimary: boolean;
  }>,
  resolve: MessageResolver = m,
): ReadonlyArray<{ readonly value: EnvironmentId; readonly label: string }> {
  return environments.map((environment) => ({
    value: environment.environmentId,
    label: resolveEnvironmentOptionLabel(
      {
        isPrimary: environment.isPrimary,
        environmentId: environment.environmentId,
        runtimeLabel: environment.label,
      },
      resolve,
    ),
  }));
}

export const MARKETPLACE_CATEGORY_LABELS: Readonly<Record<MarketplaceCategory, string>> = {
  integration: msg("Integrations"),
  mcp: msg("MCP Servers"),
  skill: msg("Skills"),
  "agent-template": msg("Agent Templates"),
};

export const MARKETPLACE_SECTION_LABELS: Readonly<Record<MarketplaceSection, string>> = {
  discover: msg("Discover"),
  integration: msg("Integrations"),
  mcp: msg("MCP Servers"),
  skill: msg("Skills"),
  "agent-template": msg("Agent Templates"),
  installed: msg("Installed"),
  updates: msg("Updates"),
};

export const MARKETPLACE_CATEGORY_DESCRIPTIONS: Readonly<Record<MarketplaceCategory, string>> = {
  integration: msg(
    "Connect an external service with a token. Ortres verifies and stores it; nothing uses it yet.",
  ),
  mcp: msg("Install MCP servers, discover their tools, and decide which tools stay available."),
  skill: msg(
    "Add reusable instructions and workflows to the shared skill library used by compatible agents.",
  ),
  "agent-template": msg(
    "Start from a focused role with recommended instructions, tools, skills, and MCP servers.",
  ),
};

export function categoryOf(section: MarketplaceSection): MarketplaceCategory | null {
  return section === "discover" || section === "installed" || section === "updates"
    ? null
    : section;
}

export function installedItems(
  items: ReadonlyArray<MarketplaceItem>,
): ReadonlyArray<MarketplaceItem> {
  return items.filter((item) => item.installation !== null);
}

export interface MarketplaceAssignmentScope {
  /** The project the picker is editing; project-scoped installs apply only here. */
  readonly projectId?: string | null;
  /** The agent being edited; agent-scoped installs apply only to it. */
  readonly agentId?: string | null;
}

/** Whether an installation is usable and scoped to the project or agent being edited. */
function installationAppliesTo(
  installation: MarketplaceInstallation,
  scope: MarketplaceAssignmentScope = {},
): boolean {
  if (!installation.enabled) return false;
  switch (installation.scope) {
    case "global":
      return true;
    case "project":
      return scope.projectId != null && installation.projectIds.includes(scope.projectId);
    case "agent":
      return scope.agentId != null && installation.agentIds.includes(scope.agentId);
  }
}

/**
 * Enabled, in-scope items of one category. A disabled item, or one installed for another project
 * or agent, must not be offered by the agent capability pickers.
 */
export function installedMarketplaceItems(
  items: ReadonlyArray<MarketplaceItem>,
  category: MarketplaceCategory,
  scope: MarketplaceAssignmentScope = {},
): ReadonlyArray<MarketplaceItem> {
  return items.filter(
    (item) =>
      item.category === category &&
      item.installation !== null &&
      installationAppliesTo(item.installation, scope),
  );
}

export const MARKETPLACE_UPDATED_EVENT = "ortres:marketplace-updated";

export interface MarketplaceInstallDialogState {
  readonly item: MarketplaceItem;
  readonly scope: MarketplaceInstallScope;
  readonly projectIds: string[];
  readonly agentIds: string[];
  readonly credentials: Record<string, string>;
  readonly clearedCredentialKeys: ReadonlySet<string>;
  readonly error: string | null;
  readonly submitting: boolean;
}

/**
 * Whether scope and Enable controls mean anything for this item. Integrations store a
 * verified token that nothing reads yet, so scoping or toggling them changes nothing.
 */
export function marketplaceScopeApplies(item: MarketplaceItem): boolean {
  return item.category !== "integration";
}

export function createInstallDialog(item: MarketplaceItem): MarketplaceInstallDialogState {
  const scope = effectiveMarketplaceScope(item.category, item.installation?.scope ?? "global");
  const scoped = scope !== "global";
  return {
    item,
    scope,
    projectIds: scoped ? [...(item.installation?.projectIds ?? [])] : [],
    agentIds: scoped ? [...(item.installation?.agentIds ?? [])] : [],
    credentials: {},
    clearedCredentialKeys: new Set<string>(),
    error: null,
    submitting: false,
  };
}

export function setInstallDialogBusy(
  current: MarketplaceInstallDialogState | null,
  itemId: string,
  busy: boolean,
  error: string | null = null,
): MarketplaceInstallDialogState | null {
  if (current === null || current.item.id !== itemId) return current;
  return { ...current, submitting: busy, error };
}

/**
 * Returns the credential field keys that are marked required but have no value in the form.
 * Used to block install/submit until the user fills every required credential.
 */
export function missingRequiredCredentials(
  fields: ReadonlyArray<MarketplaceCredentialField>,
  credentials: Record<string, string>,
): ReadonlyArray<string> {
  return fields
    .filter((field) => field.required && (credentials[field.key] ?? "").trim() === "")
    .map((field) => field.key);
}

/**
 * A scope is only meaningful with at least one selection: "project" needs a project,
 * "agent" needs an agent. "global" is always valid.
 */
export function hasValidScopeSelection(
  scope: MarketplaceInstallScope,
  projectIds: ReadonlyArray<string>,
  agentIds: ReadonlyArray<string>,
): boolean {
  if (scope === "project") return projectIds.length > 0;
  if (scope === "agent") return agentIds.length > 0;
  return true;
}

/**
 * The credential keys the form should display as already saved. These come from the
 * installation record; the actual secret values are never sent back to the client.
 */
export function configuredCredentialKeysOf(item: MarketplaceItem): ReadonlyArray<string> {
  return item.installation?.configuredCredentialKeys ?? [];
}

/**
 * Toggles a credential key in the cleared set. The server removes a saved secret only
 * when the form submits with the key in this set.
 */
export function toggleClearedCredentialKey(
  current: MarketplaceInstallDialogState | null,
  key: string,
): MarketplaceInstallDialogState | null {
  if (current === null) return current;
  const next = new Set(current.clearedCredentialKeys);
  if (next.has(key)) next.delete(key);
  else next.add(key);
  return { ...current, clearedCredentialKeys: next };
}

export function finishInstallDialog(
  current: MarketplaceInstallDialogState | null,
  itemId: string,
): MarketplaceInstallDialogState | null {
  return current !== null && current.item.id === itemId ? null : current;
}

/**
 * Whether the install/configure button should be enabled. It is disabled while the
 * form is submitting, the target is unknown, the user lacks operate permission, or the
 * form is missing required credentials / scope selections.
 */
export function canSubmitInstall(
  current: MarketplaceInstallDialogState | null,
  canOperate: boolean,
  fields: ReadonlyArray<MarketplaceCredentialField>,
): boolean {
  if (current === null || !canOperate || current.submitting) return false;
  if (missingRequiredCredentials(fields, current.credentials).length > 0) return false;
  const scope = effectiveMarketplaceScope(current.item.category, current.scope);
  if (!hasValidScopeSelection(scope, current.projectIds, current.agentIds)) return false;
  return true;
}

export function withItemBusy(
  current: ReadonlySet<string>,
  itemId: string,
  busy: boolean,
): ReadonlySet<string> {
  if (current.has(itemId) === busy) return current;
  const next = new Set(current);
  if (busy) next.add(itemId);
  else next.delete(itemId);
  return next;
}

export function notifyMarketplaceUpdated(): void {
  window.dispatchEvent(new Event(MARKETPLACE_UPDATED_EVENT));
}

export function updateItems(items: ReadonlyArray<MarketplaceItem>): ReadonlyArray<MarketplaceItem> {
  return items.filter((item) => item.installation?.updateAvailable === true);
}

/** The catalog skill that owns a library folder, when it has a newer version to apply. */
export function skillUpdateItem(
  items: ReadonlyArray<MarketplaceItem>,
  skill: Pick<AgentAssetSkill, "slug">,
): MarketplaceItem | null {
  const slug = skill.slug.toLowerCase();
  return (
    items.find(
      (item) =>
        item.category === "skill" &&
        item.installation?.updateAvailable === true &&
        marketplaceItemSlug(item.id).toLowerCase() === slug,
    ) ?? null
  );
}

export function allTags(items: ReadonlyArray<MarketplaceItem>): ReadonlyArray<string> {
  const tags = new Set<string>();
  for (const item of items) {
    for (const tag of item.tags) tags.add(tag);
  }
  return [...tags].sort((left, right) => left.localeCompare(right));
}

export function filterMarketplaceItems(
  items: ReadonlyArray<MarketplaceItem>,
  options: {
    readonly category?: MarketplaceCategory | null;
    readonly query?: string;
    readonly tag?: string | null;
    readonly sort?: MarketplaceSort;
    readonly installedOnly?: boolean;
    readonly updatesOnly?: boolean;
  } = {},
): ReadonlyArray<MarketplaceItem> {
  const query = options.query?.trim().toLowerCase() ?? "";
  const tag = options.tag ?? null;
  const filtered = items.filter((item) => {
    if (options.category != null && item.category !== options.category) return false;
    if (options.installedOnly === true && item.installation === null) return false;
    if (options.updatesOnly === true && item.installation?.updateAvailable !== true) return false;
    if (tag !== null && !item.tags.includes(tag)) return false;
    if (query === "") return true;
    const haystack = [
      item.name,
      item.summary,
      item.description,
      item.publisher,
      item.category,
      ...item.tags,
      ...item.capabilities,
    ]
      .join("\n")
      .toLowerCase();
    return haystack.includes(query);
  });

  const sort = options.sort ?? "recommended";
  if (sort === "name") {
    return [...filtered].sort((left, right) => left.name.localeCompare(right.name));
  }
  if (sort === "publisher") {
    return [...filtered].sort(
      (left, right) =>
        left.publisher.localeCompare(right.publisher) || left.name.localeCompare(right.name),
    );
  }
  if (sort === "recent") {
    return [...filtered].sort((left, right) => {
      const leftTime = left.updatedAt === null ? -1 : Date.parse(left.updatedAt);
      const rightTime = right.updatedAt === null ? -1 : Date.parse(right.updatedAt);
      return rightTime - leftTime || left.name.localeCompare(right.name);
    });
  }
  return filtered;
}

export function searchSuggestions(
  items: ReadonlyArray<MarketplaceItem>,
  query: string,
  limit = 6,
): ReadonlyArray<MarketplaceItem> {
  const normalized = query.trim().toLowerCase();
  if (normalized.length < 2) return [];
  const scored = items
    .map((item) => {
      const name = item.name.toLowerCase();
      const tags = item.tags.map((tag) => tag.toLowerCase());
      const score = name.startsWith(normalized)
        ? 0
        : name.includes(normalized)
          ? 1
          : tags.some((tag) => tag.includes(normalized))
            ? 2
            : item.summary.toLowerCase().includes(normalized)
              ? 3
              : 4;
      return { item, score };
    })
    .filter((entry) => entry.score < 4)
    .sort(
      (left, right) => left.score - right.score || left.item.name.localeCompare(right.item.name),
    );
  return scored.slice(0, limit).map((entry) => entry.item);
}

/**
 * Where an item actually goes. The card used to count operating systems and show only the
 * first harness, so MCP servers read as "3 platforms · Claude Code" even though they reach
 * every harness in the library.
 */
export function marketplaceReach(item: MarketplaceItem): {
  readonly count: number;
  readonly label: string;
} {
  return {
    count: item.compatibility.harnesses.length,
    label: item.compatibility.harnesses.join(", "),
  };
}

export type MarketplaceDependencyKind = "skill" | "mcp";

export interface MarketplaceDependency {
  readonly id: string;
  readonly label: string;
  readonly kind: MarketplaceDependencyKind;
  readonly installed: boolean;
}

export function agentTemplateDependencies(
  item: MarketplaceItem,
  items: ReadonlyArray<MarketplaceItem>,
): ReadonlyArray<MarketplaceDependency> {
  if (item.agentTemplate === null) return [];
  const byId = new Map(items.map((entry) => [entry.id, entry]));
  return [
    ...item.agentTemplate.recommendedSkillIds.map((id) => ({
      id,
      label: byId.get(id)?.name ?? id,
      kind: "skill" as const,
      installed: byId.get(id)?.installation != null,
    })),
    ...item.agentTemplate.suggestedMcpServerIds.map((id) => ({
      id,
      label: byId.get(id)?.name ?? id,
      kind: "mcp" as const,
      installed: byId.get(id)?.installation != null,
    })),
  ];
}

/** The template's recommended resources that are not installed yet. */
export function missingAgentTemplateDependencies(
  item: MarketplaceItem,
  items: ReadonlyArray<MarketplaceItem>,
): ReadonlyArray<MarketplaceDependency> {
  return agentTemplateDependencies(item, items).filter((dependency) => !dependency.installed);
}

export interface MarketplaceDependencyInstall {
  readonly label: string;
  readonly error: string | null;
}

export function dependencyInstallToast(
  results: ReadonlyArray<MarketplaceDependencyInstall>,
  resolve: MessageResolver = m,
) {
  const failed = results.filter((result) => result.error !== null);
  if (failed.length === 0) {
    return {
      type: "success" as const,
      title: resolve(msg("Dependencies installed")),
      description: resolve(msg("Missing recommended resources were installed.")),
    };
  }
  return {
    type: "error" as const,
    title: resolve(
      msg(
        "{count, plural, one {{count} dependency was not installed} other {{count} dependencies were not installed}}",
        { count: failed.length },
      ),
    ),
    description: failed
      .map((result) =>
        resolve(msg("{label}: {error}", { label: result.label, error: result.error ?? "" })),
      )
      .join("; "),
  };
}

/**
 * The machine installs land on: the user's own choice while it is still connected, else the
 * active project's environment, then the primary machine, then the first connected one.
 */
export function resolveMarketplaceEnvironmentId(params: {
  readonly machines: ReadonlyArray<{ readonly environmentId: EnvironmentId }>;
  readonly chosenEnvironmentId: EnvironmentId | null;
  readonly projectEnvironmentId: EnvironmentId | null;
  readonly primaryEnvironmentId: EnvironmentId | null;
}): EnvironmentId | null {
  const connected = (environmentId: EnvironmentId) =>
    params.machines.some((machine) => machine.environmentId === environmentId);
  if (params.chosenEnvironmentId !== null && connected(params.chosenEnvironmentId)) {
    return params.chosenEnvironmentId;
  }
  if (params.projectEnvironmentId !== null && connected(params.projectEnvironmentId)) {
    return params.projectEnvironmentId;
  }
  if (params.primaryEnvironmentId !== null && connected(params.primaryEnvironmentId)) {
    return params.primaryEnvironmentId;
  }
  return params.machines[0]?.environmentId ?? null;
}

export function marketplaceProjectOptions(
  projects: ReadonlyArray<{
    readonly id: string;
    readonly title: string;
    readonly environmentId: EnvironmentId;
  }>,
  environmentId: EnvironmentId | null,
) {
  return projects
    .filter((project) => project.environmentId === environmentId)
    .map((project) => ({ id: project.id, label: project.title }));
}

export function marketplaceAgentOptions(
  providersByEnvironment: ReadonlyMap<
    EnvironmentId,
    ReadonlyArray<{ readonly instanceId: string; readonly displayName?: string | undefined }>
  >,
  environmentId: EnvironmentId | null,
) {
  if (environmentId === null) return [];
  return (providersByEnvironment.get(environmentId) ?? []).map((provider) => ({
    id: provider.instanceId,
    label: provider.displayName?.trim() || provider.instanceId,
  }));
}

export function statusLabel(installation: MarketplaceInstallation): string {
  if (!installation.enabled) return msg("Disabled");
  switch (installation.health) {
    case "connected":
      return msg("Connected");
    case "needs-setup":
      return msg("Needs setup");
    case "error":
      return msg("Error");
    case "disabled":
      return msg("Disabled");
    case "ready":
      return msg("Installed");
    case "unknown":
      return msg("Installed");
  }
}

export function installedScopeLabel(
  installation: MarketplaceInstallation,
  resolve: MessageResolver = m,
): string {
  switch (installation.scope) {
    case "global":
      return resolve(msg("Global"));
    case "project":
      return installation.projectIds.length === 0
        ? resolve(msg("Project"))
        : resolve(
            msg("{count, plural, one {{count} project} other {{count} projects}}", {
              count: installation.projectIds.length,
            }),
          );
    case "agent":
      return installation.agentIds.length === 0
        ? resolve(msg("Agent-specific"))
        : resolve(
            msg("{count, plural, one {{count} agent} other {{count} agents}}", {
              count: installation.agentIds.length,
            }),
          );
  }
}
