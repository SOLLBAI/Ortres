import { describe, expect, it, vi } from "vite-plus/test";
import { userEvent } from "vite-plus/test/browser";

import { act, fakeTimers, render } from "../../../test/render";
import { WorkflowCanvasPanel } from "./AgentsWorkspacePage";
import type { AgentsWorkspaceState } from "./types";
import { NODE_HEIGHT } from "./types";
import { createAgent } from "./workspaceData";
import { teamWorkflowLockReason } from "./workflowLock";

const { workspace } = vi.hoisted(() => ({
  workspace: {
    selectedIds: new Set<string>(),
    activeAgentId: null,
    connectMode: false,
    showDependenciesOnly: false,
    selectOnly: () => {},
    addEdge: () => {},
    removeEdge: () => {},
    updateAgent: () => {},
    toggleSelected: () => {},
    setViewport: vi.fn(),
    updateGroup: () => {},
    setConnectMode: () => {},
    setState: () => {},
  },
}));

vi.mock("./AgentsWorkspaceContext", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./AgentsWorkspaceContext")>();
  return {
    ...actual,
    useAgentsWorkspaceContext: () => ({ workspace }),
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

describe("WorkflowCanvasPanel", () => {
  it("gives the canvas the panel height", async () => {
    const agent = createAgent({ name: "Builder", groupId: "team-1" });
    await using screen = await render(
      <div style={{ display: "flex", flexDirection: "column", height: 400 }}>
        <WorkflowCanvasPanel scope={stateWith([agent])} onOpenAgent={() => {}} />
      </div>,
    );
    const node = screen.container.querySelector("[data-agent-node]");
    expect(node).not.toBeNull();
    const canvas = node!.parentElement!.parentElement!;
    expect(canvas.getBoundingClientRect().height).toBeGreaterThan(0);
  });

  it("fits a team the saved viewport leaves off screen", async () => {
    workspace.setViewport.mockClear();
    const agent = createAgent({ name: "Builder", groupId: "team-1", x: 80, y: 4200 });
    await using screen = await render(
      <div style={{ display: "flex", flexDirection: "column", height: 400 }}>
        <WorkflowCanvasPanel scope={stateWith([agent])} onOpenAgent={() => {}} />
      </div>,
    );
    const node = screen.container.querySelector("[data-agent-node]")!;
    const canvasHeight = node.parentElement!.parentElement!.getBoundingClientRect().height;
    await vi.waitFor(() => expect(workspace.setViewport).toHaveBeenCalled());
    const viewport = workspace.setViewport.mock.calls.at(-1)![0]!;
    const top = viewport.y + agent.y * viewport.zoom;
    expect(top).toBeGreaterThanOrEqual(0);
    expect(top + NODE_HEIGHT * viewport.zoom).toBeLessThanOrEqual(canvasHeight + 1);
  });

  it("keeps a saved viewport that already shows the team", async () => {
    using _timers = fakeTimers();
    workspace.setViewport.mockClear();
    const agent = createAgent({ name: "Builder", groupId: "team-1", x: 80, y: 80 });
    await using _screen = await render(
      <div style={{ display: "flex", flexDirection: "column", height: 400 }}>
        <WorkflowCanvasPanel scope={stateWith([agent])} onOpenAgent={() => {}} />
      </div>,
    );
    await act(() => {
      vi.advanceTimersToNextFrame();
    });
    expect(workspace.setViewport).not.toHaveBeenCalled();
  });

  it("shows an empty state with a Design workflow action", async () => {
    const onDesignWorkflow = vi.fn();
    await using screen = await render(
      <WorkflowCanvasPanel
        scope={stateWith([])}
        onOpenAgent={() => {}}
        onDesignWorkflow={onDesignWorkflow}
      />,
    );
    await userEvent.click(screen.getByRole("button", { name: "Design workflow" }));
    expect(onDesignWorkflow).toHaveBeenCalledTimes(1);
  });

  it("is read-only without a Design workflow action", async () => {
    const agent = createAgent({ name: "Builder", groupId: "team-1" });
    const onDesignWorkflow = vi.fn();
    await using screen = await render(
      <WorkflowCanvasPanel
        scope={stateWith([agent])}
        onOpenAgent={() => {}}
        onDesignWorkflow={onDesignWorkflow}
        readOnly
      />,
    );
    await expect.element(screen.getByText("Read-only")).toBeVisible();
    expect(screen.getByRole("button", { name: "Connect agents" }).query()).toBeNull();
    expect(onDesignWorkflow).not.toHaveBeenCalled();
  });

  it("shows the paused banner and keeps editing disabled while the team runs", async () => {
    const agent = createAgent({ name: "Alex", groupId: "team-1" });
    const lock = teamWorkflowLockReason(
      [{ id: agent.id, status: agent.status, name: agent.name }],
      [],
      [{ agentId: agent.id, status: "running" }],
    );
    await using screen = await render(
      <WorkflowCanvasPanel
        scope={stateWith([agent])}
        onOpenAgent={() => {}}
        workflowLockReason={lock}
      />,
    );
    await expect.element(screen.getByText("Running: editing is paused")).toBeVisible();
    await expect
      .element(screen.getByText("The team is running (Alex is working).", { exact: false }))
      .toBeVisible();
    await expect.element(screen.getByRole("button", { name: "Connect agents" })).toBeDisabled();
  });

  it("edits again once the team is idle", async () => {
    const agent = createAgent({ name: "Alex", groupId: "team-1" });
    await using screen = await render(
      <WorkflowCanvasPanel scope={stateWith([agent])} onOpenAgent={() => {}} />,
    );
    expect(screen.getByText("Running: editing is paused").query()).toBeNull();
    await expect.element(screen.getByRole("button", { name: "Connect agents" })).toBeEnabled();
  });
});
