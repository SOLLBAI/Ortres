import { ROLE_COLORS } from "./types";
import type { MarketplaceItem } from "@ortres/contracts";
import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import "~/index.css";
import { render } from "../../../test/render";
import { AgentInspector } from "./AgentInspector";
import { createAgent } from "./workspaceData";

// The panel is 340px; the marketplace contract is large, so fixtures carry only what is read.
const LONG_MODEL = "tokenrouter/deepseek/deepseek-v4.1-flash-reasoning-experimental";
const PROVIDER_OPTIONS = [
  {
    id: "p1",
    label: "Kilo",
    models: [
      { slug: LONG_MODEL, name: LONG_MODEL, isCustom: false },
      { slug: "sonnet/haiku", name: "sonnet/haiku", isCustom: false },
    ],
  },
];

function marketplaceItem(
  input: Pick<MarketplaceItem, "id" | "name" | "category"> & {
    readonly installation?: MarketplaceItem["installation"];
  },
): MarketplaceItem {
  return { installation: null, ...input } as unknown as MarketplaceItem;
}

const MCP_INSTALLATION: MarketplaceItem["installation"] = {
  itemId: "mcp-github",
  version: null,
  installedAt: "2026-12-06T00:00:00.000Z",
  updatedAt: "2026-12-06T00:00:00.000Z",
  enabled: true,
  scope: "global",
  projectIds: [],
  agentIds: [],
  health: "ready",
  healthMessage: null,
  accountLabel: null,
  configuredCredentialKeys: [],
  tools: [
    { name: "read-repository", description: null, enabled: true },
    { name: "write-repository", description: null, enabled: false },
  ],
  updateAvailable: false,
  lastCheckedAt: null,
};

const MARKETPLACE_ITEMS: ReadonlyArray<MarketplaceItem> = [
  marketplaceItem({
    id: "skill-deep-research",
    name: "Deep Research",
    category: "skill",
    // `installed` items only count when an installation is on them.
    installation: {
      itemId: "skill-deep-research",
      version: null,
      installedAt: "2026-12-06T00:00:00.000Z",
      updatedAt: "2026-12-06T00:00:00.000Z",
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
    },
  }),
  marketplaceItem({
    id: "mcp-github",
    name: "GitHub",
    category: "mcp",
    installation: MCP_INSTALLATION,
  }),
];

function inspector(
  overrides: Partial<Parameters<typeof createAgent>[0]> = {},
  onUpdate = () => {},
  tab: "context" | "tasks" | "settings" = "settings",
  parentOptions?: ReadonlyArray<{ id: string; name: string }>,
) {
  const agent = createAgent({
    name: "Kilo Code 4",
    role: "Builder",
    providerInstanceId: "p1",
    providerLabel: "Kilo",
    model: LONG_MODEL,
    ...overrides,
  });
  return (
    <AgentInspector
      agent={agent}
      tab={tab}
      providerOptions={[...PROVIDER_OPTIONS]}
      marketplaceItems={[...MARKETPLACE_ITEMS]}
      tasks={[]}
      onDelete={() => {}}
      onTabChange={() => {}}
      onUpdate={onUpdate}
      parentOptions={parentOptions}
    />
  );
}

/** Tools and skills, and Advanced, start folded; open the one a test uses. */
async function openGroup(title: "Tools and skills" | "Advanced") {
  await userEvent.click(page.getByText(title, { exact: true }));
}

it("keeps every settings field inside the panel, with a long model id", async () => {
  await using _screen = await render(inspector());
  const scroller = document.querySelector('[data-slot="agent-inspector-scroll"]')!;
  // A template-less grid lets the widest child push the column past the panel.
  expect(scroller.scrollWidth).toBeLessThanOrEqual(scroller.clientWidth);

  // The long model id truncates in the trigger instead of stretching the panel.
  const trigger = page.getByRole("combobox", { name: "Model" });
  await expect.element(trigger).toBeVisible();
  expect(trigger.element()!.scrollWidth).toBeLessThanOrEqual(trigger.element()!.clientWidth + 1);

  // Inputs render at the panel's text size, not the primitive's larger default.
  const nameInput = page.getByRole("textbox", { name: "Name" }).element()!;
  const nameFontSize = Number.parseFloat(getComputedStyle(nameInput).fontSize);
  expect(nameFontSize).toBeLessThanOrEqual(13);
});

it("edits what the Edit agent dialog used to hold: color, delegation and parent", async () => {
  const onUpdate = vi.fn();
  await using _screen = await render(
    inspector({}, onUpdate, "settings", [{ id: "lead", name: "Lead" }]),
  );
  await openGroup("Advanced");
  await expect.element(page.getByText("Harness")).toBeVisible();
  await expect.element(page.getByText("Worktree")).toBeVisible();
  await userEvent.click(page.getByRole("button", { name: ROLE_COLORS[1]! }));
  expect(onUpdate).toHaveBeenCalledWith({ color: ROLE_COLORS[1] });
  await userEvent.fill(page.getByRole("spinbutton", { name: "Delegation depth" }), "3");
  expect(onUpdate).toHaveBeenCalledWith({ maxDelegationDepth: 3 });
  await userEvent.click(page.getByRole("combobox", { name: "Parent" }));
  await userEvent.click(page.getByRole("option", { name: "Lead" }));
  expect(onUpdate).toHaveBeenCalledWith({ parentId: "lead" });
  await expect.element(page.getByRole("button", { name: "More settings" })).not.toBeInTheDocument();
});

it("has no Status row and hides a stale completed badge, but shows a live one", async () => {
  await using _screen = await render(inspector({ status: "completed" }));
  await expect.element(page.getByText("Settings")).toBeVisible();
  await expect.element(page.getByText("Completed")).not.toBeInTheDocument();
  expect(page.elementLocator(document.body).element()!.textContent).not.toContain("Status");
});

it("shows the status badge while the agent is working", async () => {
  await using _screen = await render(inspector({ status: "running" }));
  await expect.element(page.getByText("Running")).toBeVisible();
});

it("applies the avatar only on Save, and shows it in the header", async () => {
  const onUpdate = vi.fn();
  await using screen = await render(inspector({}, onUpdate));
  await expect.element(page.getByText("KI")).toBeVisible();

  // Cancel discards the pick.
  await userEvent.click(page.getByRole("button", { name: "Change avatar" }));
  await userEvent.click(page.getByRole("button", { name: "Use 🤖 as the avatar" }));
  await userEvent.click(page.getByRole("button", { name: "Cancel" }));
  expect(onUpdate).not.toHaveBeenCalledWith({ avatar: "🤖" });

  // Save applies it and the header then shows the chosen avatar.
  await userEvent.click(page.getByRole("button", { name: "Change avatar" }));
  await userEvent.click(page.getByRole("button", { name: "Use 🦊 as the avatar" }));
  await userEvent.click(page.getByRole("button", { name: "Save" }));
  expect(onUpdate).toHaveBeenCalledWith({ avatar: "🦊" });
  expect(onUpdate).not.toHaveBeenCalledWith({ avatar: "🤖" });

  await screen.rerender(inspector({ avatar: "🦊" }, onUpdate));
  await expect.element(page.getByText("🦊")).toBeVisible();
});

it("saves a chosen skill to the agent, from an installed marketplace skill", async () => {
  const onUpdate = vi.fn();
  await using screen = await render(inspector({}, onUpdate));
  await openGroup("Tools and skills");
  await userEvent.click(page.getByRole("combobox", { name: "Skills" }));
  await userEvent.click(page.getByRole("option", { name: "Deep Research" }));
  expect(onUpdate).toHaveBeenCalledWith({ skills: ["Deep Research"] });

  await screen.rerender(inspector({ skills: ["Deep Research"] }, onUpdate));
  // The chip's remove button names the selection; the open popup's option has none.
  await expect.element(page.getByRole("button", { name: "Remove Deep Research" })).toBeVisible();
});

it("saves a chosen MCP server", async () => {
  const onUpdate = vi.fn();
  await using _screen = await render(inspector({}, onUpdate));
  await openGroup("Tools and skills");
  await userEvent.click(page.getByRole("combobox", { name: "MCP servers" }));
  await userEvent.click(page.getByRole("option", { name: "GitHub" }));
  expect(onUpdate).toHaveBeenCalledWith({ mcpServers: ["mcp-github"], mcpTools: [] });
});

it("offers only an MCP server's enabled tools as options", async () => {
  const onUpdate = vi.fn();
  await using _screen = await render(inspector({}, onUpdate));
  await openGroup("Tools and skills");
  await userEvent.click(page.getByRole("combobox", { name: "MCP tools" }));
  await expect.element(page.getByRole("option", { name: "read-repository" })).toBeVisible();
  await userEvent.click(page.getByRole("option", { name: "read-repository" }));
  expect(onUpdate).toHaveBeenCalledWith({ mcpTools: ["mcp-github/read-repository"] });
});

it("offers the harness's tools, so a legacy tool still shows as a chip", async () => {
  await using _screen = await render(inspector({ tools: ["legacy-tool"] }));
  await openGroup("Tools and skills");
  await expect.element(page.getByText("legacy-tool")).toBeVisible();
  await userEvent.click(page.getByRole("combobox", { name: "Tools" }));
  await expect.element(page.getByRole("option", { name: "legacy-tool" })).toBeVisible();
  await userEvent.click(page.getByRole("option", { name: "terminal" }));
  await expect.element(page.getByRole("option", { name: "terminal" })).toBeVisible();
});

it("keeps an assignment whose marketplace item is gone, marked Unavailable and removable", async () => {
  const onUpdate = vi.fn();
  await using _screen = await render(
    inspector({ skills: ["Removed Skill"], integrations: ["removed-integration"] }, onUpdate),
  );
  await openGroup("Tools and skills");
  await expect.element(page.getByText("Unavailable").first()).toBeVisible();
  await userEvent.click(page.getByRole("button", { name: "Remove Removed Skill" }));
  expect(onUpdate).toHaveBeenCalledWith({ skills: [] });
  await userEvent.click(page.getByRole("button", { name: "Remove removed-integration" }));
  expect(onUpdate).toHaveBeenCalledWith({ integrations: [] });
});

it("replaces the capability pickers with a retry when the catalog fails to load", async () => {
  const onRetry = vi.fn();
  await using _screen = await render(
    <AgentInspector
      agent={createAgent({ name: "Kilo Code 4", role: "Builder" })}
      tab="settings"
      providerOptions={[]}
      marketplaceItems={[]}
      marketplaceError="The environment request failed."
      onRetryMarketplace={onRetry}
      tasks={[]}
      onDelete={() => {}}
      onTabChange={() => {}}
      onUpdate={() => {}}
    />,
  );
  await openGroup("Tools and skills");
  await expect
    .element(page.getByRole("alert"))
    .toHaveTextContent("The environment request failed.");
  expect(page.getByRole("combobox", { name: "Skills" }).query()).toBeNull();
  await userEvent.click(page.getByRole("button", { name: "Retry" }));
  expect(onRetry).toHaveBeenCalledOnce();
});

it("scrolls the settings body inside the details pane", async () => {
  const container = document.createElement("div");
  container.style.height = "320px";
  container.style.width = "340px";

  await using screen = await render(
    <div className="flex h-full min-h-0 flex-col">
      <div className="min-h-0 flex-1 overflow-hidden">
        <AgentInspector
          agent={createAgent({
            name: "Backend",
            role: "Specialist",
            instructions: "Ship the API.",
          })}
          tab="settings"
          providerOptions={[]}
          marketplaceItems={[]}
          tasks={[]}
          onDelete={() => {}}
          onTabChange={() => {}}
          onUpdate={vi.fn()}
        />
      </div>
    </div>,
    { container },
  );

  const aside = screen.container.querySelector("aside");
  expect(aside).not.toBeNull();
  const scroller = aside!.querySelector<HTMLElement>(".overflow-y-auto");
  expect(scroller).not.toBeNull();

  // The aside has to take the pane's height instead of growing with its content,
  // otherwise the settings body has nothing to scroll against.
  expect(aside!.clientHeight).toBe(320);
  expect(scroller!.clientHeight).toBeLessThan(scroller!.scrollHeight);

  scroller!.scrollTop = scroller!.scrollHeight;
  expect(scroller!.scrollTop).toBeGreaterThan(0);
});

it("opens on Settings when no tab of its own is chosen", async () => {
  await using _screen = await render(inspector({}, vi.fn(), "chat" as never));
  await expect.element(page.getByRole("textbox", { name: "Name" })).toBeVisible();
});
