import type { MarketplaceItem } from "@ortres/contracts";
import { describe, expect, it } from "vite-plus/test";

import { installedAgentTemplateFields } from "./workspaceTemplates";

function item(overrides: Partial<MarketplaceItem>): MarketplaceItem {
  return {
    id: "item",
    name: "Item",
    summary: "summary",
    description: "description",
    category: "skill",
    icon: "boxes",
    accent: "#ffffff",
    publisher: "publisher",
    version: null,
    sourceUrl: null,
    repositoryUrl: null,
    updatedAt: null,
    tags: [],
    capabilities: [],
    compatibility: { platforms: [], harnesses: [], notes: null },
    permissions: [],
    integration: null,
    mcp: null,
    skill: null,
    agentTemplate: null,
    installation: null,
    ...overrides,
  };
}

const template = item({
  id: "frontend-developer",
  name: "Frontend Developer",
  category: "agent-template",
  agentTemplate: {
    role: "Frontend Developer",
    instructions: "Own the UI layer.",
    recommendedModel: null,
    recommendedHarness: null,
    recommendedTools: ["read", "edit"],
    recommendedSkillIds: ["skill:ui", "skill:untracked"],
    suggestedMcpServerIds: ["mcp:browser"],
    executionBehavior: "supervised",
    suggestedPermissions: [],
  },
});

const uiSkill = item({ id: "skill:ui", name: "UI Skill", category: "skill" });

describe("installedAgentTemplateFields", () => {
  it("carries an installed Marketplace template's fields into a new agent draft", () => {
    expect(installedAgentTemplateFields(template, [uiSkill])).toEqual({
      name: "Frontend Developer",
      role: "Frontend Developer",
      instructions: "Own the UI layer.",
      tools: "read, edit",
      // Installed skills use their names; one that is not installed keeps its id.
      skills: "UI Skill, skill:untracked",
      mcpServers: ["mcp:browser"],
    });
  });

  it("ignores items that are not agent templates", () => {
    expect(installedAgentTemplateFields(uiSkill, [uiSkill])).toBeNull();
  });
});
