import type { MarketplaceItem } from "@ortres/contracts";
import { useState } from "react";
import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import "~/index.css";
import { render } from "../../../test/render";
import { AgentDetailsWindow } from "./AgentDetailsWindow";
import { ROLE_COLORS, type WorkspaceAgent } from "./types";
import { createAgent } from "./workspaceData";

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

function window_(
  overrides: Partial<Parameters<typeof createAgent>[0]> = {},
  onUpdate = vi.fn(),
  tab: "context" | "tasks" | "settings" = "settings",
  onClose = vi.fn(),
  parentOptions?: ReadonlyArray<{ id: string; name: string }>,
) {
  return (
    <WindowHarness
      overrides={overrides}
      onUpdate={onUpdate}
      tab={tab}
      onClose={onClose}
      parentOptions={parentOptions}
    />
  );
}

/** The page owns the active tab, so the harness keeps it across rail clicks. */
function WindowHarness({
  overrides,
  onUpdate,
  tab,
  onClose,
  parentOptions,
}: {
  overrides: Partial<Parameters<typeof createAgent>[0]>;
  onUpdate: (patch: Partial<WorkspaceAgent>) => void;
  tab: "context" | "tasks" | "settings";
  onClose: () => void;
  parentOptions?: ReadonlyArray<{ id: string; name: string }> | undefined;
}) {
  const [activeTab, setActiveTab] = useState(tab);
  const agent = createAgent({
    name: "Kilo Code 4",
    role: "Builder",
    providerInstanceId: "p1",
    providerLabel: "Kilo",
    model: LONG_MODEL,
    ...overrides,
  });
  return (
    <AgentDetailsWindow
      open
      agent={agent}
      tab={activeTab}
      providerOptions={[...PROVIDER_OPTIONS]}
      marketplaceItems={[...MARKETPLACE_ITEMS]}
      tasks={[]}
      onDelete={() => {}}
      onTabChange={(next) => setActiveTab(next as typeof activeTab)}
      onUpdate={onUpdate}
      onClose={onClose}
      parentOptions={parentOptions}
    />
  );
}

/** Tools and skills, and Advanced, start folded; open the one a test uses. */
async function openGroup(title: "Tools and skills" | "Advanced" | "Model and access") {
  await userEvent.click(page.getByText(title, { exact: true }));
}

it("opens in the create-style window with the agent's identity in the rail", async () => {
  await page.viewport(1280, 900);
  await using _screen = await render(window_());

  const dialog = page.getByRole("dialog", { name: "Agent details" });
  await expect.element(dialog).toBeVisible();
  // The rail names the agent and its role; the selected tab is the window's current step.
  await expect.element(dialog.getByText("Kilo Code 4", { exact: true })).toBeVisible();
  await expect
    .element(dialog.getByRole("button", { name: "Settings" }))
    .toHaveAttribute("aria-current", "step");
  // Settings uses the create form's width, inside the same max-w-2xl content column.
  await expect.element(dialog.getByRole("textbox", { name: "Name" })).toBeVisible();
});

it("switches tabs from the rail", async () => {
  await page.viewport(1280, 900);
  await using _screen = await render(window_());

  await userEvent.click(page.getByRole("button", { name: "Tasks" }));
  await expect.element(page.getByText("No tasks yet.")).toBeVisible();

  await userEvent.click(page.getByRole("button", { name: "Instructions" }));
  await expect
    .element(page.getByRole("textbox", { name: "Instructions", exact: true }))
    .toBeVisible();
});

it("closes without saving when nothing changed", async () => {
  const onClose = vi.fn();
  const onUpdate = vi.fn();
  await using _screen = await render(window_({}, onUpdate, "settings", onClose));

  await userEvent.click(page.getByRole("button", { name: "Close" }));
  expect(onClose).toHaveBeenCalledTimes(1);
  expect(onUpdate).not.toHaveBeenCalled();
});

it("saves edited instructions from the footer", async () => {
  const onUpdate = vi.fn();
  await using _screen = await render(window_({}, onUpdate, "context"));

  const instructions = page.getByRole("textbox", { name: "Instructions", exact: true });
  await userEvent.fill(instructions, "Ship the API.");
  await userEvent.click(page.getByRole("button", { name: "Save" }));

  expect(onUpdate).toHaveBeenCalledWith({ instructions: "Ship the API." });
});

it("compares drafts with what was saved when it opened, not the live agent", async () => {
  const onUpdate = vi.fn();
  await using screen = await render(window_({ instructions: "Old." }, onUpdate, "context"));
  await expect.element(page.getByRole("button", { name: "Save" })).not.toBeInTheDocument();

  // The manager rewrites the instructions while the window is open.
  await screen.rerender(window_({ instructions: "From the manager." }, onUpdate, "context"));
  await expect.element(page.getByText("You have unsaved changes.")).not.toBeInTheDocument();

  // An avatar pick saves only the avatar, so the manager's instructions are not overwritten.
  await userEvent.click(page.getByRole("button", { name: "Change avatar" }));
  await userEvent.click(page.getByRole("button", { name: "Use 🦊 as the avatar" }));
  await userEvent.click(page.getByRole("button", { name: "Done" }));
  await userEvent.click(page.getByRole("button", { name: "Save" }));
  expect(onUpdate).toHaveBeenCalledExactlyOnceWith({ avatar: "🦊" });
  await expect.element(page.getByRole("button", { name: "Save" })).not.toBeInTheDocument();
});

it("keeps every settings field inside the window, with a long model id", async () => {
  await using _screen = await render(window_());
  const scroller = document.querySelector<HTMLElement>('[data-slot="agent-details-scroll"]');
  expect(scroller).not.toBeNull();
  expect(scroller!.scrollWidth).toBeLessThanOrEqual(scroller!.clientWidth);

  await openGroup("Model and access");
  // The long model id truncates in the trigger instead of stretching the window.
  const trigger = page.getByRole("combobox", { name: "Model" });
  await expect.element(trigger).toBeVisible();
  expect(trigger.element()!.scrollWidth).toBeLessThanOrEqual(trigger.element()!.clientWidth + 1);

  // Inputs render at the window's text size, not the primitive's larger default.
  const nameInput = page.getByRole("textbox", { name: "Name" }).element()!;
  const nameFontSize = Number.parseFloat(getComputedStyle(nameInput).fontSize);
  expect(nameFontSize).toBeLessThanOrEqual(13);
});

it("edits color, delegation and parent from Settings", async () => {
  const onUpdate = vi.fn();
  await using _screen = await render(
    window_({}, onUpdate, "settings", vi.fn(), [{ id: "lead", name: "Lead" }]),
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
});

it("hides a stale completed badge, but shows a live one", async () => {
  await page.viewport(1280, 900);
  await using screen = await render(window_({ status: "completed" }));
  await expect.element(page.getByRole("button", { name: "Settings" })).toBeVisible();
  await expect.element(page.getByText("Completed", { exact: true })).not.toBeInTheDocument();

  await screen.rerender(window_({ status: "running" }));
  await expect.element(page.getByText("Running", { exact: true })).toBeVisible();
});

it("says what a running agent is working on", async () => {
  await page.viewport(1280, 900);
  await using screen = await render(
    window_({ status: "running", currentTask: "Wire the login form" }),
  );
  await expect.element(page.getByText("Working on: Wire the login form")).toBeVisible();

  await screen.rerender(window_({ status: "idle", currentTask: "Wire the login form" }));
  await expect.element(page.getByText("Working on: Wire the login form")).not.toBeInTheDocument();
});

it("applies the avatar only on Save, and shows it in the rail", async () => {
  const onUpdate = vi.fn();
  await using screen = await render(window_({}, onUpdate));

  // Cancel puts the pick back.
  await userEvent.click(page.getByRole("button", { name: "Change avatar" }));
  await userEvent.click(page.getByRole("button", { name: "Use 🤖 as the avatar" }));
  await userEvent.click(page.getByRole("button", { name: "Cancel" }));
  expect(page.getByRole("button", { name: "Save" }).query()).toBeNull();

  await userEvent.click(page.getByRole("button", { name: "Change avatar" }));
  await userEvent.click(page.getByRole("button", { name: "Use 🦊 as the avatar" }));
  await userEvent.click(page.getByRole("button", { name: "Done" }));
  // Reopening keeps the unsaved pick, and Cancel returns to it rather than the saved avatar.
  await userEvent.click(page.getByRole("button", { name: "Change avatar" }));
  await userEvent.click(page.getByRole("button", { name: "Use 🤖 as the avatar" }));
  await userEvent.click(page.getByRole("button", { name: "Cancel" }));
  await userEvent.click(page.getByRole("button", { name: "Save" }));
  expect(onUpdate).toHaveBeenCalledExactlyOnceWith({ avatar: "🦊" });

  await screen.rerender(window_({ avatar: "🦊" }, onUpdate));
  await expect.element(page.getByText("🦊")).toBeVisible();
});

it("saves a chosen skill to the agent, from an installed marketplace skill", async () => {
  const onUpdate = vi.fn();
  await using screen = await render(window_({}, onUpdate));
  await openGroup("Tools and skills");
  await userEvent.click(page.getByRole("combobox", { name: "Skills" }));
  await userEvent.click(page.getByRole("option", { name: "Deep Research" }));
  expect(onUpdate).toHaveBeenCalledWith({ skills: ["Deep Research"] });

  await screen.rerender(window_({ skills: ["Deep Research"] }, onUpdate));
  // The window starts from the saved fields, so the folded group opens again.
  await openGroup("Tools and skills");
  // The chip's remove button names the selection; the open popup's option has none.
  await expect.element(page.getByRole("button", { name: "Remove Deep Research" })).toBeVisible();
});

it("saves a chosen MCP server", async () => {
  const onUpdate = vi.fn();
  await using _screen = await render(window_({}, onUpdate));
  await openGroup("Tools and skills");
  await userEvent.click(page.getByRole("combobox", { name: "MCP servers" }));
  await userEvent.click(page.getByRole("option", { name: "GitHub" }));
  expect(onUpdate).toHaveBeenCalledWith({ mcpServers: ["mcp-github"], mcpTools: [] });
});

it("offers only an MCP server's enabled tools as options", async () => {
  const onUpdate = vi.fn();
  await using _screen = await render(window_({}, onUpdate));
  await openGroup("Tools and skills");
  await userEvent.click(page.getByRole("combobox", { name: "MCP tools" }));
  await expect.element(page.getByRole("option", { name: "read-repository" })).toBeVisible();
  await userEvent.click(page.getByRole("option", { name: "read-repository" }));
  expect(onUpdate).toHaveBeenCalledWith({ mcpTools: ["mcp-github/read-repository"] });
});

it("offers the harness's tools, so a legacy tool still shows as a chip", async () => {
  await using _screen = await render(window_({ tools: ["legacy-tool"] }));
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
    window_({ skills: ["Removed Skill"], integrations: ["removed-integration"] }, onUpdate),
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
    <AgentDetailsWindow
      open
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
      onClose={() => {}}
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

it("scrolls the settings body inside the window", async () => {
  await page.viewport(1280, 480);
  await using _screen = await render(window_({ instructions: "Ship the API." }));
  await openGroup("Tools and skills");
  await openGroup("Advanced");

  // The window keeps the viewport's height instead of growing with its content, so the
  // settings body has something to scroll against.
  const dialog = page.getByRole("dialog", { name: "Agent details" }).element();
  expect(dialog.getBoundingClientRect().height).toBeLessThanOrEqual(480);
  const scroller = document.querySelector<HTMLElement>('[data-slot="agent-details-scroll"]')!;
  expect(scroller.clientHeight).toBeLessThan(scroller.scrollHeight);

  scroller.scrollTop = scroller.scrollHeight;
  expect(scroller.scrollTop).toBeGreaterThan(0);
});

it("opens on Settings when no tab of its own is chosen", async () => {
  await using _screen = await render(window_({}, vi.fn(), "chat" as never));
  await expect.element(page.getByRole("textbox", { name: "Name" })).toBeVisible();
});

it("says on a folded group that it holds a changed or invalid value", async () => {
  await page.viewport(1280, 900);
  await using _screen = await render(window_({ worktree: "/tmp/w", model: "gone-model" }));

  await expect.element(page.getByText("Needs attention", { exact: true })).toBeVisible();
  await expect.element(page.getByText("Changed", { exact: true })).toBeVisible();
});
