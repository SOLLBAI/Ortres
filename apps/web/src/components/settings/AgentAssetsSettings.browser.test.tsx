import type { AgentAssetSkill, MarketplaceItem } from "@ortres/contracts";
import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";
import "~/index.css";

const state = vi.hoisted(() => ({
  catalogItems: [] as ReadonlyArray<MarketplaceItem>,
  calls: [] as Array<{ readonly command: unknown; readonly input: unknown }>,
  skills: [
    {
      name: "Testing & Debugging",
      slug: "testing-debugging",
      description: "Reproduce defects.",
      directory: "/library/skills/testing-debugging",
      source: "Ortres",
      origin: "library",
    },
    {
      name: "Code Review",
      slug: "code-review",
      description: "Review changes.",
      directory: "/library/skills/code-review",
      source: "Ortres",
      origin: "library",
    },
  ] as ReadonlyArray<AgentAssetSkill>,
  listAgentAssets: { label: "listAgentAssets" },
  updateMarketplaceItem: { label: "updateMarketplaceItem" },
}));

vi.mock("@ortres/client-runtime/state/runtime", async (original) => ({
  ...(await original()),
  runAtomCommand: async (
    _registry: unknown,
    command: unknown,
    args: { readonly input?: unknown },
  ) => {
    const input = args.input;
    state.calls.push({ command, input });
    if (command === state.listAgentAssets) {
      return {
        _tag: "Success",
        value: {
          skills: state.skills,
          mcpServers: [],
          libraryPath: "/library",
          scannedAt: "2026-12-16T00:00:00.000Z",
          scannedPaths: [],
        },
      };
    }
    return { _tag: "Success", value: {} };
  },
}));

vi.mock("../../state/entities", async (original) => ({
  ...(await original()),
  useProjects: (() => []) as never,
}));

vi.mock("../../state/server", async (original) => {
  const { Atom } = await import("effect/reactivity");
  return {
    ...(await original()),
    serverEnvironment: {
      listAgentAssets: state.listAgentAssets,
      updateMarketplaceItem: state.updateMarketplaceItem,
      installAgentSkill: { permissionAtom: () => Atom.make(true) },
    },
  };
});

vi.mock("../marketplace/useMarketplaceCatalog", () => ({
  useMarketplaceCatalog: () => ({
    items: state.catalogItems,
    loading: false,
    error: null,
    refresh: vi.fn(),
  }),
}));

import { render } from "../../../test/render";
import { AgentAssetsLibrary } from "./AgentAssetsSettings";

function catalogItem(id: string, updateAvailable: boolean): MarketplaceItem {
  return {
    id,
    name: id,
    summary: "",
    description: "",
    category: "skill",
    icon: "boxes",
    accent: "#ffffff",
    publisher: "publisher",
    version: "2.0.0",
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
    installation: {
      itemId: id,
      version: "1.0.0",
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
      updateAvailable,
      lastCheckedAt: null,
    },
  };
}

it("shows Update only for a library skill with a newer catalog version", async () => {
  state.calls = [];
  state.catalogItems = [catalogItem("skill:testing-debugging", true)];
  await using screen = await render(<AgentAssetsLibrary environmentId={"env-1" as never} />);

  await expect.element(screen.getByText("Testing & Debugging")).toBeVisible();
  const updateButton = screen.getByRole("button", { name: "Update" });
  await expect.element(updateButton).toBeVisible();

  await userEvent.click(updateButton);
  await vi.waitFor(() =>
    expect(state.calls.some((call) => call.command === state.updateMarketplaceItem)).toBe(true),
  );
  expect(state.calls.find((call) => call.command === state.updateMarketplaceItem)?.input).toEqual({
    itemId: "skill:testing-debugging",
  });
});

it("shows no Update button when the Updates tab has nothing newer", async () => {
  state.calls = [];
  state.catalogItems = [catalogItem("skill:testing-debugging", false)];
  await page.viewport(1280, 900);
  await using screen = await render(<AgentAssetsLibrary environmentId={"env-1" as never} />);

  await expect.element(screen.getByText("Testing & Debugging")).toBeVisible();
  expect(screen.getByRole("button", { name: "Update" }).query()).toBeNull();
});
