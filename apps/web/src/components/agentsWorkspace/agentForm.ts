import type { ProviderDriverKind } from "@ortres/contracts";
import { msg } from "gt-react";

import { ROLE_COLORS, type WorkspaceAgent } from "./types";
import { createAgent } from "./workspaceData";

/** A model the picker shows by a friendly label while the agent stores its slug. */
export interface AgentModelOption {
  readonly slug: string;
  readonly name: string;
  readonly shortName?: string | undefined;
  readonly subProvider?: string | undefined;
  readonly aliases?: ReadonlyArray<string> | undefined;
  readonly isCustom?: boolean | undefined;
  readonly isUnavailable?: boolean | undefined;
}

export interface ProviderOption {
  readonly id: string;
  readonly label: string;
  readonly models: ReadonlyArray<AgentModelOption>;
  /** The provider's brand, so a row can show its logo instead of repeating its name. */
  readonly driverKind?: ProviderDriverKind | undefined;
  readonly accentColor?: string | undefined;
  readonly acpRegistryAgentId?: string | undefined;
  readonly acpRegistryIconUrl?: string | undefined;
}

/** Whether the chosen provider or model is gone. Says no while the providers or models still load. */
export function isModelMissing(
  providerOptions: ReadonlyArray<ProviderOption>,
  providerInstanceId: string,
  model: string,
): boolean {
  if (providerOptions.length === 0) return false;
  const provider = providerOptions.find((option) => option.id === providerInstanceId);
  if (provider === undefined) return true;
  return provider.models.length > 0 && !provider.models.some((option) => option.slug === model);
}

function defaultModelSlug(provider: ProviderOption | undefined): string {
  return provider?.models[0]?.slug ?? "";
}

function providerHasModel(provider: ProviderOption, slug: string): boolean {
  return provider.models.some((model) => model.slug === slug);
}

/**
 * Keeps the model across a provider switch only when the new provider offers the same model,
 * by slug or by the label the old provider showed. Never falls back to list order.
 */
export function modelAfterProviderSwitch(
  previousProvider: ProviderOption | undefined,
  nextProvider: ProviderOption | undefined,
  currentModel: string,
): string {
  if (nextProvider === undefined || currentModel.trim().length === 0) return "";
  const previousModel = previousProvider?.models.find((model) => model.slug === currentModel);
  const names = new Set(
    [currentModel, previousModel?.name, previousModel?.shortName].filter(
      (name): name is string => name !== undefined && name.length > 0,
    ),
  );
  const match = nextProvider.models.find(
    (model) =>
      names.has(model.slug) ||
      names.has(model.name) ||
      (model.shortName !== undefined && names.has(model.shortName)) ||
      model.aliases?.some((alias) => names.has(alias)) === true,
  );
  return match?.slug ?? "";
}

/** The fields a provider switch changes: never the first model, and the harness follows. */
export function providerSwitchPatch(
  current: {
    readonly providerInstanceId: string;
    readonly providerLabel: string;
    readonly model: string;
    readonly harness: string;
  },
  nextProviderId: string,
  providerOptions: ReadonlyArray<ProviderOption>,
): {
  providerInstanceId: string;
  providerLabel: string;
  model: string;
  harness: string;
} | null {
  if (nextProviderId === current.providerInstanceId) return null;
  const next = providerOptions.find((option) => option.id === nextProviderId);
  if (next === undefined) return null;
  const previous = providerOptions.find((option) => option.id === current.providerInstanceId);
  return {
    providerInstanceId: next.id,
    providerLabel: next.label,
    model: modelAfterProviderSwitch(previous, next, current.model),
    harness: next.label,
  };
}

export interface AgentDraft {
  readonly name: string;
  readonly role: string;
  readonly description: string;
  readonly specialization: string;
  readonly instructions: string;
  readonly favorite: boolean;
  readonly color: string;
  readonly avatar: string | undefined;
  readonly providerInstanceId: string;
  readonly providerLabel: string;
  readonly model: string;
  readonly effort: string;
  readonly harness: string;
  readonly tools: string;
  readonly skills: string;
  readonly mcpServers: ReadonlyArray<string>;
  readonly mcpTools: ReadonlyArray<string>;
  readonly integrations: ReadonlyArray<string>;
  readonly memory: WorkspaceAgent["memory"];
  readonly executionMode: WorkspaceAgent["executionMode"];
  readonly maxDelegationDepth: number;
  readonly parentId: string;
  readonly worktree: string;
}

function splitList(value: string): ReadonlyArray<string> {
  return value
    .split(",")
    .map((item) => item.trim())
    .filter(Boolean);
}

export type AgentDraftIssue = "name" | "provider" | "model";

/** The wizard step that owns an issue, so validation can point at the right place. */
export function agentDraftIssueStep(issue: AgentDraftIssue): "basics" | "model" {
  return issue === "name" ? "basics" : "model";
}

/** The form can only create an agent the runtime can start: a name, provider, and model. */
export function agentDraftIssues(
  draft: AgentDraft,
  providerOptions: ReadonlyArray<ProviderOption>,
): ReadonlyArray<AgentDraftIssue> {
  const issues: AgentDraftIssue[] = [];
  if (draft.name.trim().length === 0) issues.push("name");
  const provider = providerOptions.find((option) => option.id === draft.providerInstanceId);
  if (provider === undefined) {
    issues.push("provider", "model");
  } else if (!providerHasModel(provider, draft.model)) {
    issues.push("model");
  }
  return issues;
}

/** Providers can arrive after the form mounts; the first one becomes the draft's default. */
export function adoptDefaultProvider(
  draft: AgentDraft,
  providerOptions: ReadonlyArray<ProviderOption>,
): AgentDraft {
  if (providerOptions.length === 0 || draft.providerInstanceId !== "") return draft;
  const first = providerOptions[0]!;
  return {
    ...draft,
    providerInstanceId: first.id,
    providerLabel: first.label,
    model: draft.model || defaultModelSlug(first),
  };
}

export function initialAgentDraft(
  defaultProvider: ProviderOption | undefined,
  overrides: Partial<AgentDraft> = {},
): AgentDraft {
  return {
    name: "",
    // Custom configuration starts blank; a template fills these through its overrides.
    role: "",
    description: "",
    specialization: "",
    instructions: "",
    favorite: false,
    color: ROLE_COLORS[0]!,
    avatar: undefined,
    providerInstanceId: defaultProvider?.id ?? "",
    providerLabel: defaultProvider?.label ?? msg("Default provider"),
    model: defaultModelSlug(defaultProvider),
    effort: "",
    harness: "ACP",
    tools: "",
    skills: "",
    mcpServers: [],
    mcpTools: [],
    integrations: [],
    memory: "project",
    executionMode: "supervised",
    maxDelegationDepth: 2,
    parentId: "",
    worktree: "",
    ...overrides,
  };
}

/** The agent fields the form owns; ids, status, placement on the canvas, and team state stay put. */
export function agentPatchFromDraft(draft: AgentDraft): Partial<WorkspaceAgent> {
  return {
    name: draft.name.trim() || "New Agent",
    role: draft.role.trim(),
    specialization: draft.specialization.trim(),
    description: draft.description.trim() || draft.specialization.trim(),
    favorite: draft.favorite,
    avatar: draft.avatar,
    instructions: draft.instructions.trim(),
    providerInstanceId: draft.providerInstanceId,
    providerLabel: draft.providerLabel,
    model: draft.model.trim(),
    effort: draft.effort.trim(),
    harness: draft.harness.trim() || "ACP",
    tools: splitList(draft.tools),
    skills: splitList(draft.skills),
    mcpServers: draft.mcpServers,
    mcpTools: draft.mcpTools,
    integrations: draft.integrations,
    memory: draft.memory,
    executionMode: draft.executionMode,
    maxDelegationDepth: Math.max(0, Math.min(8, draft.maxDelegationDepth)),
    parentId: draft.parentId.trim() || null,
    worktree: draft.worktree.trim(),
    color: draft.color,
  };
}

export function agentDraftFromAgent(agent: WorkspaceAgent): AgentDraft {
  return {
    name: agent.name,
    role: agent.role,
    description: agent.description ?? "",
    specialization: agent.specialization,
    instructions: agent.instructions,
    favorite: agent.favorite ?? false,
    color: agent.color,
    avatar: agent.avatar,
    providerInstanceId: agent.providerInstanceId,
    providerLabel: agent.providerLabel,
    model: agent.model,
    effort: agent.effort ?? "",
    harness: agent.harness,
    tools: agent.tools.join(", "),
    skills: agent.skills.join(", "),
    mcpServers: agent.mcpServers ?? [],
    mcpTools: agent.mcpTools ?? [],
    integrations: agent.integrations ?? [],
    memory: agent.memory,
    executionMode: agent.executionMode,
    maxDelegationDepth: agent.maxDelegationDepth,
    parentId: agent.parentId ?? "",
    worktree: agent.worktree,
  };
}

export function buildAgentFromDraft(
  draft: AgentDraft,
  fallbackParentId: string | null = null,
): WorkspaceAgent {
  const patch = agentPatchFromDraft(draft);
  return createAgent({
    ...patch,
    name: patch.name!,
    parentId: patch.parentId ?? fallbackParentId,
  });
}
