import { msg } from "gt-react";

import { ROLE_COLORS, type WorkspaceAgent } from "./types";
import { createAgent, roleTemplates } from "./workspaceData";

export interface ProviderOption {
  readonly id: string;
  readonly label: string;
  readonly models: ReadonlyArray<string>;
}

export interface AgentDraft {
  readonly name: string;
  readonly role: string;
  readonly description: string;
  readonly specialization: string;
  readonly instructions: string;
  readonly favorite: boolean;
  readonly color: string;
  readonly providerInstanceId: string;
  readonly providerLabel: string;
  readonly model: string;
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

export function initialAgentDraft(
  defaultProvider: ProviderOption | undefined,
  overrides: Partial<AgentDraft> = {},
): AgentDraft {
  return {
    name: "",
    role: msg("Project Manager"),
    description: "",
    specialization: "",
    instructions: roleTemplates[0]!.instructions,
    favorite: false,
    color: ROLE_COLORS[0]!,
    providerInstanceId: defaultProvider?.id ?? "",
    providerLabel: defaultProvider?.label ?? msg("Default provider"),
    model: defaultProvider?.models[0] ?? "",
    harness: "ACP",
    tools: roleTemplates[0]!.tools.join(", "),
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

export function buildAgentFromDraft(
  draft: AgentDraft,
  fallbackParentId: string | null = null,
): WorkspaceAgent {
  return createAgent({
    name: draft.name.trim() || "New Agent",
    role: draft.role.trim() || "Specialist",
    specialization: draft.specialization.trim(),
    description: draft.description.trim() || draft.specialization.trim(),
    favorite: draft.favorite,
    instructions: draft.instructions.trim(),
    providerInstanceId: draft.providerInstanceId,
    providerLabel: draft.providerLabel,
    model: draft.model.trim(),
    harness: draft.harness.trim() || "ACP",
    tools: splitList(draft.tools),
    skills: splitList(draft.skills),
    mcpServers: draft.mcpServers,
    mcpTools: draft.mcpTools,
    integrations: draft.integrations,
    memory: draft.memory,
    executionMode: draft.executionMode,
    maxDelegationDepth: Math.max(0, Math.min(8, draft.maxDelegationDepth)),
    parentId: draft.parentId || fallbackParentId,
    worktree: draft.worktree.trim(),
    color: draft.color,
  });
}
