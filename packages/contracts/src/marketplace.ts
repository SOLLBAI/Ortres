import * as Schema from "effect/Schema";

import { IsoDateTime, TrimmedNonEmptyString } from "./baseSchemas.ts";

export const MarketplaceCategory = Schema.Literals([
  "integration",
  "mcp",
  "skill",
  "agent-template",
]);
export type MarketplaceCategory = typeof MarketplaceCategory.Type;

export const MarketplaceInstallScope = Schema.Literals(["global", "project", "agent"]);
export type MarketplaceInstallScope = typeof MarketplaceInstallScope.Type;

/** The library folder a catalog item installs under: the id after its category, sanitized. */
export function marketplaceItemSlug(itemId: string): string {
  return itemId.slice(itemId.indexOf(":") + 1).replace(/[^a-zA-Z0-9._-]+/g, "-");
}

/**
 * Only MCP servers read their install scope. Skills and agent templates are shared by every
 * session, and integrations run once per machine, so a narrower scope cannot be honoured.
 */
export function marketplaceScopeEnforced(category: MarketplaceCategory): boolean {
  return category === "mcp";
}

export function effectiveMarketplaceScope(
  category: MarketplaceCategory,
  scope: MarketplaceInstallScope,
): MarketplaceInstallScope {
  return marketplaceScopeEnforced(category) ? scope : "global";
}

export const MarketplaceHealth = Schema.Literals([
  "ready",
  "needs-setup",
  "connected",
  "error",
  "disabled",
  "unknown",
]);
export type MarketplaceHealth = typeof MarketplaceHealth.Type;

export const MarketplaceCompatibility = Schema.Struct({
  platforms: Schema.Array(TrimmedNonEmptyString),
  harnesses: Schema.Array(TrimmedNonEmptyString),
  notes: Schema.NullOr(TrimmedNonEmptyString),
});
export type MarketplaceCompatibility = typeof MarketplaceCompatibility.Type;

export const MarketplacePermission = Schema.Struct({
  id: TrimmedNonEmptyString,
  label: TrimmedNonEmptyString,
  description: TrimmedNonEmptyString,
  sensitive: Schema.Boolean,
});
export type MarketplacePermission = typeof MarketplacePermission.Type;

export const MarketplaceCredentialField = Schema.Struct({
  key: TrimmedNonEmptyString,
  label: TrimmedNonEmptyString,
  description: Schema.NullOr(TrimmedNonEmptyString),
  secret: Schema.Boolean,
  required: Schema.Boolean,
  placeholder: Schema.NullOr(TrimmedNonEmptyString),
});
export type MarketplaceCredentialField = typeof MarketplaceCredentialField.Type;

export const MarketplaceIntegrationDetails = Schema.Struct({
  authMethods: Schema.Array(Schema.Literals(["oauth", "api-token", "bot-token"])),
  credentials: Schema.Array(MarketplaceCredentialField),
  scopes: Schema.Array(TrimmedNonEmptyString),
  docsUrl: Schema.NullOr(TrimmedNonEmptyString),
  capabilities: Schema.Array(TrimmedNonEmptyString),
});
export type MarketplaceIntegrationDetails = typeof MarketplaceIntegrationDetails.Type;

export const MarketplaceTool = Schema.Struct({
  name: TrimmedNonEmptyString,
  description: Schema.NullOr(TrimmedNonEmptyString),
});
export type MarketplaceTool = typeof MarketplaceTool.Type;

export const MarketplaceMcpDetails = Schema.Struct({
  transport: Schema.Literals(["stdio", "http", "sse", "streamable-http"]),
  command: Schema.NullOr(TrimmedNonEmptyString),
  args: Schema.Array(Schema.String),
  url: Schema.NullOr(TrimmedNonEmptyString),
  /** Request headers for a remote server; `${KEY}` is replaced with that credential. */
  headers: Schema.optional(Schema.Record(Schema.String, Schema.String)),
  requiredEnv: Schema.Array(MarketplaceCredentialField),
  tools: Schema.Array(MarketplaceTool),
  installInstructions: Schema.NullOr(TrimmedNonEmptyString),
  repositoryUrl: Schema.NullOr(TrimmedNonEmptyString),
});
export type MarketplaceMcpDetails = typeof MarketplaceMcpDetails.Type;

export const MarketplaceSkillFile = Schema.Struct({
  path: TrimmedNonEmptyString,
  contents: Schema.String,
});
export type MarketplaceSkillFile = typeof MarketplaceSkillFile.Type;

export const MarketplaceSkillDetails = Schema.Struct({
  format: TrimmedNonEmptyString,
  files: Schema.Array(MarketplaceSkillFile),
  dependencies: Schema.Array(TrimmedNonEmptyString),
  environments: Schema.Array(TrimmedNonEmptyString),
});
export type MarketplaceSkillDetails = typeof MarketplaceSkillDetails.Type;

export const MarketplaceAgentTemplateDetails = Schema.Struct({
  role: TrimmedNonEmptyString,
  instructions: Schema.String,
  recommendedModel: Schema.NullOr(TrimmedNonEmptyString),
  recommendedHarness: Schema.NullOr(TrimmedNonEmptyString),
  recommendedTools: Schema.Array(TrimmedNonEmptyString),
  recommendedSkillIds: Schema.Array(TrimmedNonEmptyString),
  suggestedMcpServerIds: Schema.Array(TrimmedNonEmptyString),
  executionBehavior: TrimmedNonEmptyString,
  suggestedPermissions: Schema.Array(TrimmedNonEmptyString),
});
export type MarketplaceAgentTemplateDetails = typeof MarketplaceAgentTemplateDetails.Type;

export const MarketplaceDiscoveredTool = Schema.Struct({
  name: TrimmedNonEmptyString,
  description: Schema.NullOr(TrimmedNonEmptyString),
  enabled: Schema.Boolean,
});
export type MarketplaceDiscoveredTool = typeof MarketplaceDiscoveredTool.Type;

export const MarketplaceInstallation = Schema.Struct({
  itemId: TrimmedNonEmptyString,
  version: Schema.NullOr(TrimmedNonEmptyString),
  installedAt: IsoDateTime,
  updatedAt: IsoDateTime,
  enabled: Schema.Boolean,
  scope: MarketplaceInstallScope,
  projectIds: Schema.Array(TrimmedNonEmptyString),
  agentIds: Schema.Array(TrimmedNonEmptyString),
  health: MarketplaceHealth,
  healthMessage: Schema.NullOr(TrimmedNonEmptyString),
  accountLabel: Schema.NullOr(TrimmedNonEmptyString),
  configuredCredentialKeys: Schema.Array(TrimmedNonEmptyString),
  tools: Schema.Array(MarketplaceDiscoveredTool),
  updateAvailable: Schema.Boolean,
  lastCheckedAt: Schema.NullOr(IsoDateTime),
});
export type MarketplaceInstallation = typeof MarketplaceInstallation.Type;

export const MarketplaceItem = Schema.Struct({
  id: TrimmedNonEmptyString,
  name: TrimmedNonEmptyString,
  summary: TrimmedNonEmptyString,
  description: Schema.String,
  category: MarketplaceCategory,
  icon: TrimmedNonEmptyString,
  accent: TrimmedNonEmptyString,
  publisher: TrimmedNonEmptyString,
  version: Schema.NullOr(TrimmedNonEmptyString),
  sourceUrl: Schema.NullOr(TrimmedNonEmptyString),
  repositoryUrl: Schema.NullOr(TrimmedNonEmptyString),
  updatedAt: Schema.NullOr(IsoDateTime),
  tags: Schema.Array(TrimmedNonEmptyString),
  capabilities: Schema.Array(TrimmedNonEmptyString),
  compatibility: MarketplaceCompatibility,
  permissions: Schema.Array(MarketplacePermission),
  integration: Schema.NullOr(MarketplaceIntegrationDetails),
  mcp: Schema.NullOr(MarketplaceMcpDetails),
  skill: Schema.NullOr(MarketplaceSkillDetails),
  agentTemplate: Schema.NullOr(MarketplaceAgentTemplateDetails),
  installation: Schema.NullOr(MarketplaceInstallation),
});
export type MarketplaceItem = typeof MarketplaceItem.Type;

export const MarketplaceSnapshot = Schema.Struct({
  items: Schema.Array(MarketplaceItem),
  libraryPath: TrimmedNonEmptyString,
  checkedAt: IsoDateTime,
});
export type MarketplaceSnapshot = typeof MarketplaceSnapshot.Type;

export const MarketplaceListInput = Schema.Struct({
  category: Schema.optional(MarketplaceCategory),
});
export type MarketplaceListInput = typeof MarketplaceListInput.Type;

export const MarketplaceKeyValue = Schema.Struct({
  key: TrimmedNonEmptyString,
  value: Schema.String,
});
export type MarketplaceKeyValue = typeof MarketplaceKeyValue.Type;

export const MarketplaceInstallInput = Schema.Struct({
  itemId: TrimmedNonEmptyString,
  scope: MarketplaceInstallScope,
  projectIds: Schema.Array(TrimmedNonEmptyString),
  agentIds: Schema.Array(TrimmedNonEmptyString),
  configuration: Schema.Array(MarketplaceKeyValue),
  credentials: Schema.Array(MarketplaceKeyValue),
});
export type MarketplaceInstallInput = typeof MarketplaceInstallInput.Type;

export const MarketplaceConfigureInput = Schema.Struct({
  itemId: TrimmedNonEmptyString,
  configuration: Schema.Array(MarketplaceKeyValue),
  credentials: Schema.Array(MarketplaceKeyValue),
});
export type MarketplaceConfigureInput = typeof MarketplaceConfigureInput.Type;

export const MarketplaceAssignmentInput = Schema.Struct({
  itemId: TrimmedNonEmptyString,
  scope: MarketplaceInstallScope,
  projectIds: Schema.Array(TrimmedNonEmptyString),
  agentIds: Schema.Array(TrimmedNonEmptyString),
});
export type MarketplaceAssignmentInput = typeof MarketplaceAssignmentInput.Type;

export const MarketplaceSetEnabledInput = Schema.Struct({
  itemId: TrimmedNonEmptyString,
  enabled: Schema.Boolean,
});
export type MarketplaceSetEnabledInput = typeof MarketplaceSetEnabledInput.Type;

export const MarketplaceSetToolInput = Schema.Struct({
  itemId: TrimmedNonEmptyString,
  toolName: TrimmedNonEmptyString,
  enabled: Schema.Boolean,
});
export type MarketplaceSetToolInput = typeof MarketplaceSetToolInput.Type;

export const MarketplaceItemInput = Schema.Struct({
  itemId: TrimmedNonEmptyString,
});
export type MarketplaceItemInput = typeof MarketplaceItemInput.Type;

export const MarketplaceTestResult = Schema.Struct({
  health: MarketplaceHealth,
  message: Schema.NullOr(TrimmedNonEmptyString),
  accountLabel: Schema.NullOr(TrimmedNonEmptyString),
  tools: Schema.Array(MarketplaceDiscoveredTool),
  checkedAt: IsoDateTime,
});
export type MarketplaceTestResult = typeof MarketplaceTestResult.Type;

export class MarketplaceError extends Schema.TaggedError<MarketplaceError>()("MarketplaceError", {
  detail: Schema.String,
}) {
  override get message(): string {
    return this.detail;
  }
}
