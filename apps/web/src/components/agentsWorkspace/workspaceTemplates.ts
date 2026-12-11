import type { MarketplaceItem } from "@ortres/contracts";
import { msg } from "gt-react";

import { ROLE_COLORS } from "./types";

export interface WorkspaceTemplate {
  readonly id: string;
  readonly kind: "agent" | "team";
  readonly name: string;
  readonly description: string;
  readonly roles: ReadonlyArray<string>;
  readonly color: string;
}

const workspaceTemplates: ReadonlyArray<WorkspaceTemplate> = [
  {
    id: "software-dev",
    kind: "team",
    name: msg("Software Dev Team"),
    description: msg("PM + Backend + Frontend + QA + DevOps"),
    roles: ["Project Manager", "Backend Agent", "Frontend Agent", "QA Agent", "DevOps Agent"],
    color: ROLE_COLORS[0]!,
  },
  {
    id: "solo-backend",
    kind: "agent",
    name: msg("Backend Platform Agent"),
    description: msg("One agent owning APIs, data, and tests"),
    roles: ["Backend Agent"],
    color: ROLE_COLORS[1]!,
  },
  {
    id: "solo-reviewer",
    kind: "agent",
    name: msg("Quality Reviewer"),
    description: msg("One agent reproducing bugs and proving fixes"),
    roles: ["QA Agent"],
    color: ROLE_COLORS[6]!,
  },
];

export function findWorkspaceTemplate(id: string | undefined): WorkspaceTemplate | null {
  if (id === undefined || id.length === 0) return null;
  return workspaceTemplates.find((template) => template.id === id) ?? null;
}

export interface InstalledAgentTemplateFields {
  readonly name: string;
  readonly role: string;
  readonly instructions: string;
  readonly tools: string;
  readonly skills: string;
  readonly mcpServers: ReadonlyArray<string>;
}

/** The draft fields a Marketplace agent template contributes; installed skills map to their names. */
export function installedAgentTemplateFields(
  item: MarketplaceItem,
  installedSkills: ReadonlyArray<MarketplaceItem>,
): InstalledAgentTemplateFields | null {
  if (item.category !== "agent-template" || item.agentTemplate === null) return null;
  const details = item.agentTemplate;
  return {
    name: item.name,
    role: details.role,
    instructions: details.instructions,
    tools: details.recommendedTools.join(", "),
    skills: details.recommendedSkillIds
      .map((skillId) => installedSkills.find((skill) => skill.id === skillId)?.name ?? skillId)
      .join(", "),
    mcpServers: [...details.suggestedMcpServerIds],
  };
}
