import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import "~/index.css";

import { render } from "../../../test/render";
import { LegacyWorkflowDesigner } from "./LegacyWorkflowDesigner";
import type { AgentsWorkspaceState } from "./types";
import { createAgent } from "./workspaceData";

const agent = createAgent({ name: "Builder", groupId: "team-1" });

const { workspace } = vi.hoisted(() => ({
  workspace: {
    state: null as unknown,
    selectedIds: new Set<string>(),
    activeAgentId: null as string | null,
    activeAgent: null as unknown,
    connectMode: false,
    showDependenciesOnly: false,
    selectOnly: () => {},
    selectAll: () => {},
    addEdge: () => {},
    removeEdge: () => {},
    updateAgent: () => {},
    toggleSelected: () => {},
    setViewport: () => {},
    updateGroup: () => {},
    setConnectMode: () => {},
    setShowDependenciesOnly: () => {},
    setInspectorTab: () => {},
    setState: () => {},
  },
}));

vi.mock("./AgentsWorkspaceContext", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./AgentsWorkspaceContext")>();
  return {
    ...actual,
    useAgentsWorkspaceContext: () => ({
      workspace,
      activeGroup: null,
      members: [],
      providerOptions: [],
    }),
  };
});

function stateWith(agents: AgentsWorkspaceState["agents"]): AgentsWorkspaceState {
  return {
    version: 1,
    projectId: "project-1",
    agents,
    edges: [],
    groups: [],
    tasks: [],
    messages: {},
    events: [],
    viewport: { x: 0, y: 0, zoom: 1 },
    updatedAt: new Date(0).toISOString(),
  };
}

it("collapses the agent prompt panel so the canvas gets the room", async () => {
  workspace.state = stateWith([agent]);
  workspace.activeAgentId = agent.id;
  workspace.activeAgent = agent;

  await page.viewport(1366, 768);
  await using screen = await render(
    <div style={{ display: "flex", height: 600, width: 1200 }}>
      <LegacyWorkflowDesigner scope={stateWith([agent])} />
    </div>,
  );

  await expect.element(page.getByText("Agent instructions")).toBeVisible();

  await userEvent.click(screen.getByRole("button", { name: "Hide agent panel" }));
  await expect.element(screen.getByRole("button", { name: "Show agent panel" })).toBeVisible();
  await expect.element(page.getByText("Agent instructions")).not.toBeInTheDocument();

  await userEvent.click(screen.getByRole("button", { name: "Show agent panel" }));
  await expect.element(page.getByText("Agent instructions")).toBeVisible();
  await expect.element(screen.getByRole("button", { name: "Hide agent panel" })).toBeVisible();
});
