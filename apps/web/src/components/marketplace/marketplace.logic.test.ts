import {
  EnvironmentId,
  type MarketplaceInstallation,
  type MarketplaceItem,
} from "@ortres/contracts";
import { describe, expect, it } from "vite-plus/test";

import {
  canSubmitInstall,
  configuredCredentialKeysOf,
  createInstallDialog,
  marketplaceScopeApplies,
  dependencyInstallToast,
  finishInstallDialog,
  hasValidScopeSelection,
  installedScopeLabel,
  marketplaceAgentOptions,
  marketplaceEnvironmentItems,
  marketplaceProjectOptions,
  marketplaceReach,
  missingAgentTemplateDependencies,
  missingRequiredCredentials,
  setInstallDialogBusy,
  skillUpdateItem,
  toggleClearedCredentialKey,
  withItemBusy,
} from "./marketplace.logic";

function installation(overrides: Partial<MarketplaceInstallation> = {}): MarketplaceInstallation {
  return {
    itemId: "item",
    version: null,
    installedAt: "2026-01-01T00:00:00.000Z",
    updatedAt: "2026-01-01T00:00:00.000Z",
    enabled: true,
    scope: "global",
    projectIds: [],
    agentIds: [],
    health: "ready",
    healthMessage: null,
    accountLabel: null,
    configuredCredentialKeys: [],
    tools: [],
    updateAvailable: false,
    lastCheckedAt: null,
    ...overrides,
  } as MarketplaceInstallation;
}

function item(id: string, overrides: Partial<MarketplaceItem> = {}): MarketplaceItem {
  return {
    id,
    name: id,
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

describe("install dialog scope", () => {
  it("resets a stale narrower scope for a category that cannot honour it", () => {
    const skill = item("skill:review", {
      installation: installation({ itemId: "skill:review", scope: "project", projectIds: ["a"] }),
    });
    const dialog = createInstallDialog(skill);

    expect(dialog.scope).toBe("global");
    expect(dialog.projectIds).toEqual([]);
    expect(dialog.agentIds).toEqual([]);
    expect(canSubmitInstall(dialog, true, [])).toBe(true);
  });

  it("keeps the scope for an MCP server and still requires its selection", () => {
    const mcp = item("mcp:memory", {
      category: "mcp",
      installation: installation({ itemId: "mcp:memory", scope: "project", projectIds: ["a"] }),
    });
    const dialog = createInstallDialog(mcp);

    expect(dialog.scope).toBe("project");
    expect(dialog.projectIds).toEqual(["a"]);
    expect(canSubmitInstall({ ...dialog, projectIds: [] }, true, [])).toBe(false);
  });

  it("hides scope and enable controls for integrations, whose token nothing reads yet", () => {
    const integration = { ...item("integration:github"), category: "integration" as const };
    expect(marketplaceScopeApplies(integration)).toBe(false);
    expect(marketplaceScopeApplies(item("skill:code-review"))).toBe(true);
    expect(marketplaceScopeApplies({ ...item("mcp:memory"), category: "mcp" as const })).toBe(true);
  });

  it("forces a global install scope for an integration, ignoring any stored scope", () => {
    const dialog = createInstallDialog({
      ...item("integration:github"),
      category: "integration" as const,
      installation: installation({ scope: "project", projectIds: ["p1"] }),
    });
    expect(dialog.scope).toBe("global");
    expect(dialog.projectIds).toEqual([]);
    expect(dialog.agentIds).toEqual([]);
  });
});

describe("dependencyInstallToast", () => {
  it("reports success only when every dependency installed", () => {
    expect(
      dependencyInstallToast([
        { label: "Linear", error: null },
        { label: "Context7", error: null },
      ]).type,
    ).toBe("success");
  });

  it("names each dependency that failed instead of reporting success", () => {
    expect(
      dependencyInstallToast([
        { label: "Linear", error: null },
        { label: "Context7", error: "npx exited with code 1" },
        { label: "Sentry", error: "Not in the catalog" },
      ]),
    ).toEqual({
      type: "error",
      title: "2 dependencies were not installed",
      description: "Context7: npx exited with code 1; Sentry: Not in the catalog",
    });
  });
});

describe("installedScopeLabel", () => {
  it("translates the global scope instead of returning an encoded message", () => {
    expect(installedScopeLabel(installation())).toBe("Global");
    expect(installedScopeLabel(installation())).not.toContain("message:");
  });

  it("uses plural-aware project counts", () => {
    expect(installedScopeLabel(installation({ scope: "project" }))).toBe("Project");
    expect(installedScopeLabel(installation({ scope: "project", projectIds: ["a"] }))).toBe(
      "1 project",
    );
    expect(installedScopeLabel(installation({ scope: "project", projectIds: ["a", "b"] }))).toBe(
      "2 projects",
    );
  });

  it("uses plural-aware agent counts", () => {
    expect(installedScopeLabel(installation({ scope: "agent", agentIds: ["a"] }))).toBe("1 agent");
    expect(installedScopeLabel(installation({ scope: "agent", agentIds: ["a", "b"] }))).toBe(
      "2 agents",
    );
  });
});

describe("install dialog state", () => {
  it("only closes the dialog belonging to the finished item", () => {
    const dialogA = createInstallDialog(item("a"));
    const dialogB = createInstallDialog(item("b"));

    expect(finishInstallDialog(dialogA, "b")).toBe(dialogA);
    expect(finishInstallDialog(dialogB, "b")).toBeNull();
  });

  it("clears busy and records the error only for the failing item", () => {
    const dialogA = { ...createInstallDialog(item("a")), submitting: true };
    const failed = setInstallDialogBusy(dialogA, "a", false, "install failed");
    expect(failed).toEqual({ ...dialogA, submitting: false, error: "install failed" });

    expect(setInstallDialogBusy(failed, "b", false, "other failure")).toBe(failed);
  });

  it("tracks busy cards independently", () => {
    const first = withItemBusy(new Set<string>(), "a", true);
    const second = withItemBusy(first, "b", true);
    expect([...second].sort()).toEqual(["a", "b"]);
    expect([...withItemBusy(second, "a", false)]).toEqual(["b"]);
    expect(withItemBusy(second, "a", true)).toBe(second);
  });
});

describe("marketplaceEnvironmentItems", () => {
  const environmentId = EnvironmentId.make("75b101f7-9c37-4319-843b-1c2d3e4f5a6b");

  it("labels the picker with the environment name instead of its id", () => {
    expect(
      marketplaceEnvironmentItems([{ environmentId, label: "DESKTOP-KC26JPQ", isPrimary: false }]),
    ).toEqual([{ value: environmentId, label: "DESKTOP-KC26JPQ" }]);
  });

  it("names the primary machine This device when its stored label is generic", () => {
    expect(
      marketplaceEnvironmentItems([{ environmentId, label: "local", isPrimary: true }])[0]?.label,
    ).toBe("This device");
  });

  it("falls back to the environment id only when no name exists", () => {
    expect(
      marketplaceEnvironmentItems([{ environmentId, label: "", isPrimary: false }])[0]?.label,
    ).toBe(environmentId);
  });
});

describe("install targets", () => {
  const target = EnvironmentId.make("target");
  const other = EnvironmentId.make("other");

  it("offers only the target environment's projects", () => {
    const projects = [
      { id: "shared", title: "Here", environmentId: target },
      { id: "shared", title: "Elsewhere", environmentId: other },
      { id: "local", title: "Local", environmentId: target },
    ];
    expect(marketplaceProjectOptions(projects, target)).toEqual([
      { id: "shared", label: "Here" },
      { id: "local", label: "Local" },
    ]);
    expect(marketplaceProjectOptions(projects, null)).toEqual([]);
  });

  it("offers only the target environment's agents", () => {
    const providers = new Map([
      [target, [{ instanceId: "codex", displayName: " Codex " }, { instanceId: "claude" }]],
      [other, [{ instanceId: "codex", displayName: "Codex elsewhere" }]],
    ]);
    expect(marketplaceAgentOptions(providers, target)).toEqual([
      { id: "codex", label: "Codex" },
      { id: "claude", label: "claude" },
    ]);
    expect(marketplaceAgentOptions(providers, null)).toEqual([]);
  });
});

describe("missingAgentTemplateDependencies", () => {
  const frontend = item("agent:frontend", {
    category: "agent-template",
    agentTemplate: {
      role: "Frontend Developer",
      instructions: "",
      recommendedModel: null,
      recommendedHarness: null,
      recommendedTools: [],
      recommendedSkillIds: ["skill:frontend", "skill:review"],
      suggestedMcpServerIds: ["mcp:github"],
      executionBehavior: "",
      suggestedPermissions: [],
    } as NonNullable<MarketplaceItem["agentTemplate"]>,
  });

  it("returns only the recommended skills and servers that are not installed", () => {
    const installedSkill = item("skill:frontend", {
      name: "Frontend Development",
      installation: installation({ itemId: "skill:frontend" }),
    });
    const review = item("skill:review", { name: "Code Review" });
    const github = item("mcp:github", { name: "GitHub" });

    const missing = missingAgentTemplateDependencies(frontend, [
      frontend,
      installedSkill,
      review,
      github,
    ]);

    expect(missing.map((dependency) => dependency.id)).toEqual(["skill:review", "mcp:github"]);
    expect(missing.map((dependency) => dependency.label)).toEqual(["Code Review", "GitHub"]);
  });

  it("returns nothing once every dependency is installed", () => {
    const items = [
      frontend,
      item("skill:frontend", { installation: installation({ itemId: "skill:frontend" }) }),
      item("skill:review", { installation: installation({ itemId: "skill:review" }) }),
      item("mcp:github", { installation: installation({ itemId: "mcp:github" }) }),
    ];

    expect(missingAgentTemplateDependencies(frontend, items)).toEqual([]);
  });
});

describe("missingRequiredCredentials", () => {
  const fields = [
    {
      key: "token",
      label: "Token",
      secret: true,
      required: true,
      placeholder: null,
      description: null,
    },
    {
      key: "name",
      label: "Name",
      secret: false,
      required: false,
      placeholder: null,
      description: null,
    },
  ];

  it("returns required keys that are empty", () => {
    expect(missingRequiredCredentials(fields, { token: "" })).toEqual(["token"]);
    expect(missingRequiredCredentials(fields, {})).toEqual(["token"]);
  });

  it("returns nothing when every required field is filled", () => {
    expect(missingRequiredCredentials(fields, { token: "abc" })).toEqual([]);
  });

  it("ignores non-required fields", () => {
    expect(missingRequiredCredentials(fields, { token: "abc", name: "" })).toEqual([]);
  });
});

describe("hasValidScopeSelection", () => {
  it("accepts global", () => {
    expect(hasValidScopeSelection("global", [], [])).toBe(true);
  });

  it("requires at least one project for project scope", () => {
    expect(hasValidScopeSelection("project", [], [])).toBe(false);
    expect(hasValidScopeSelection("project", ["a"], [])).toBe(true);
  });

  it("requires at least one agent for agent scope", () => {
    expect(hasValidScopeSelection("agent", [], [])).toBe(false);
    expect(hasValidScopeSelection("agent", [], ["a"])).toBe(true);
  });
});

describe("configuredCredentialKeysOf", () => {
  it("returns the keys recorded on an installed item", () => {
    const installed: MarketplaceItem = {
      ...item("a"),
      installation: installation({ configuredCredentialKeys: ["token", "url"] }),
    };
    expect(configuredCredentialKeysOf(installed)).toEqual(["token", "url"]);
  });

  it("returns an empty array for uninstalled items", () => {
    expect(configuredCredentialKeysOf(item("a"))).toEqual([]);
  });
});

describe("toggleClearedCredentialKey", () => {
  it("adds a key to the cleared set", () => {
    const dialog = createInstallDialog(item("a"));
    const toggled = toggleClearedCredentialKey(dialog, "token");
    expect(toggled?.clearedCredentialKeys.has("token")).toBe(true);
  });

  it("removes a key from the cleared set when toggled again", () => {
    const dialog = createInstallDialog(item("a"));
    const toggled = toggleClearedCredentialKey(dialog, "token");
    const back = toggleClearedCredentialKey(toggled, "token");
    expect(back?.clearedCredentialKeys.has("token")).toBe(false);
  });

  it("does nothing when no dialog is open", () => {
    expect(toggleClearedCredentialKey(null, "token")).toBe(null);
  });
});

describe("canSubmitInstall", () => {
  const tokenField = {
    key: "token",
    label: "Token",
    secret: true,
    required: true,
    placeholder: null,
    description: null,
  };

  it("enables the button when required credentials are filled and scope is valid", () => {
    const dialog = { ...createInstallDialog(item("a")), credentials: { token: "abc" } };
    expect(canSubmitInstall(dialog, true, [tokenField])).toBe(true);
  });

  it("disables when a required credential is missing", () => {
    const dialog = { ...createInstallDialog(item("a")), credentials: {} };
    expect(canSubmitInstall(dialog, true, [tokenField])).toBe(false);
  });

  it("disables when project scope has no projects selected", () => {
    const dialog = {
      ...createInstallDialog(item("a", { category: "mcp" })),
      scope: "project" as const,
      credentials: { token: "abc" },
      projectIds: [],
    };
    expect(canSubmitInstall(dialog, true, [tokenField])).toBe(false);
  });

  it("disables when the user lacks operate permission", () => {
    const dialog = { ...createInstallDialog(item("a")), credentials: { token: "abc" } };
    expect(canSubmitInstall(dialog, false, [tokenField])).toBe(false);
  });

  it("disables while submitting", () => {
    const dialog = {
      ...createInstallDialog(item("a")),
      submitting: true,
      credentials: { token: "abc" },
    };
    expect(canSubmitInstall(dialog, true, [tokenField])).toBe(false);
  });

  it("disables when no dialog is open", () => {
    expect(canSubmitInstall(null, true, [tokenField])).toBe(false);
  });
});

describe("marketplace reach", () => {
  it("counts every harness an MCP item reaches, not the operating systems", () => {
    const mcp = item("mcp:sequential-thinking", {
      category: "mcp",
      compatibility: {
        platforms: ["macOS", "Windows", "Linux"],
        harnesses: ["Claude Code", "Codex", "Cursor", "OpenCode", "Muse", "ACP agents"],
        notes: null,
      },
    });

    expect(marketplaceReach(mcp)).toEqual({
      count: 6,
      label: "Claude Code, Codex, Cursor, OpenCode, Muse, ACP agents",
    });
  });

  it("keeps a skill at the harnesses it is linked into", () => {
    const skill = item("skill:review", {
      category: "skill",
      compatibility: {
        platforms: ["macOS", "Windows", "Linux"],
        harnesses: ["Claude Code"],
        notes: null,
      },
    });

    expect(marketplaceReach(skill)).toEqual({ count: 1, label: "Claude Code" });
  });
});

describe("skillUpdateItem", () => {
  it("finds the catalog skill that has an update for a library skill", () => {
    const updating = item("skill:testing-debugging", {
      installation: installation({ itemId: "skill:testing-debugging", updateAvailable: true }),
    });
    expect(skillUpdateItem([updating], { slug: "testing-debugging" })).toBe(updating);
  });

  it("returns nothing when the catalog skill has no newer version", () => {
    const current = item("skill:testing-debugging", {
      installation: installation({ itemId: "skill:testing-debugging", updateAvailable: false }),
    });
    expect(skillUpdateItem([current], { slug: "testing-debugging" })).toBeNull();
    expect(
      skillUpdateItem([item("skill:testing-debugging")], { slug: "testing-debugging" }),
    ).toBeNull();
  });

  it("does not match a skill to another category or another slug", () => {
    const mcp = item("mcp:testing-debugging", {
      category: "mcp",
      installation: installation({ itemId: "mcp:testing-debugging", updateAvailable: true }),
    });
    const other = item("skill:code-review", {
      installation: installation({ itemId: "skill:code-review", updateAvailable: true }),
    });
    expect(skillUpdateItem([mcp, other], { slug: "testing-debugging" })).toBeNull();
  });
});
