import type { MarketplaceInstallation } from "@t3tools/contracts";
import { EnvironmentId } from "@t3tools/contracts";
import { describe, expect, it } from "vite-plus/test";

import {
  dependencyInstallToast,
  installedScopeLabel,
  marketplaceAgentOptions,
  marketplaceProjectOptions,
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
