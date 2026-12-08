import {
  EnvironmentId,
  type MarketplaceInstallation,
  type MarketplaceItem,
} from "@t3tools/contracts";
import { describe, expect, it } from "vite-plus/test";

import {
  createInstallDialog,
  dependencyInstallToast,
  finishInstallDialog,
  installedMarketplaceItems,
  installedScopeLabel,
  marketplaceAgentOptions,
  marketplaceProjectOptions,
  setInstallDialogBusy,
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

function item(id: string): MarketplaceItem {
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
  };
}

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

describe("installedMarketplaceItems", () => {
  const installed = (id: string, overrides: Partial<MarketplaceInstallation> = {}) => ({
    ...item(id),
    installation: installation({ itemId: id, ...overrides }),
  });

  it("hides disabled installations", () => {
    const items = [installed("on"), installed("off", { enabled: false })];
    expect(installedMarketplaceItems(items, "skill").map((entry) => entry.id)).toEqual(["on"]);
  });

  it("offers a project install only in the projects it names", () => {
    const items = [installed("scoped", { scope: "project", projectIds: ["project-a"] })];
    expect(
      installedMarketplaceItems(items, "skill", { projectId: "project-a" }).map(
        (entry) => entry.id,
      ),
    ).toEqual(["scoped"]);
    expect(installedMarketplaceItems(items, "skill", { projectId: "project-b" })).toEqual([]);
    expect(installedMarketplaceItems(items, "skill")).toEqual([]);
  });

  it("offers an agent install only to the agents it names", () => {
    const items = [installed("agent-scoped", { scope: "agent", agentIds: ["agent-a"] })];
    expect(
      installedMarketplaceItems(items, "skill", { agentId: "agent-a" }).map((entry) => entry.id),
    ).toEqual(["agent-scoped"]);
    expect(installedMarketplaceItems(items, "skill", { agentId: "agent-b" })).toEqual([]);
  });

  it("keeps global installs in every project and agent", () => {
    const items = [installed("global")];
    expect(
      installedMarketplaceItems(items, "skill", { projectId: "p", agentId: "a" }),
    ).toHaveLength(1);
    expect(installedMarketplaceItems(items, "skill")).toHaveLength(1);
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
