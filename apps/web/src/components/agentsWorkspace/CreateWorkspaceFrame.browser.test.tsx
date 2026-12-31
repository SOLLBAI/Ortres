import {
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
  Outlet,
  RouterProvider,
  useLocation,
  type AnyRouter,
} from "@tanstack/react-router";
import { useState, type ReactNode } from "react";
import { describe, expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";
import "~/index.css";

import { act, render } from "../../../test/render";
import { startMainAppLocationTracking } from "../sidebar/mainAppLocation";
import { CreateWorkspaceFrame } from "./CreateWorkspaceFrame";
import { addTeamToState } from "./teamWorkspace";
import type { AgentsWorkspaceState } from "./types";

vi.mock("../chat/GlobalVoiceInputIndicator", () => ({
  GlobalVoiceInputIndicator: () => null,
}));

const { project, providerOptions, providers, marketplace, selectConversation, workspace } =
  vi.hoisted(() => ({
    project: { id: "project-one", environmentId: "env-one", workspaceRoot: "/workspace" },
    providerOptions: [
      {
        id: "provider-one",
        label: "Provider One",
        models: [{ slug: "model-a", name: "Model A" }] as ReadonlyArray<{
          slug: string;
          name: string;
        }>,
      },
      {
        id: "provider-empty",
        label: "Provider Empty",
        models: [] as ReadonlyArray<{ slug: string; name: string }>,
      },
    ],
    providers: [] as ReadonlyArray<never>,
    marketplace: {
      items: [] as ReadonlyArray<never>,
      error: null as string | null,
      loading: false,
      refresh: vi.fn(),
    },
    selectConversation: vi.fn(),
    workspace: {
      state: {
        agents: [] as ReadonlyArray<never>,
        groups: [] as ReadonlyArray<never>,
        messages: {} as Record<string, never>,
        tasks: [] as ReadonlyArray<never>,
        events: [] as ReadonlyArray<never>,
        edges: [] as ReadonlyArray<never>,
      },
      updateAgent: vi.fn(),
      saveNow: vi.fn(),
      addAgent: vi.fn(),
      removeAgents: vi.fn(),
      addTeam: vi.fn(),
    },
  }));

vi.mock("./AgentsWorkspaceContext", () => ({
  AgentsWorkspaceProvider: ({ children }: { children: ReactNode }) => children,
  useAgentsWorkspaceContext: () => ({
    project,
    workspace,
    providerOptions,
    providers,
    marketplace,
    selectConversation,
  }),
}));

const rootRoute = createRootRoute({ component: Outlet });

// Ad-hoc route trees are not registered, so the router's typed search resolves to `never`.
type AgentsSearch = { readonly team?: string | undefined; readonly agent?: string | undefined };
type CreateSearch = {
  readonly type?: "agent" | "team" | undefined;
  readonly template?: string | undefined;
  readonly parent?: string | undefined;
  readonly groupId?: string | undefined;
};

/**
 * Stands in for the Agents workspace page: the selected conversation comes from the URL search,
 * and the middle tab is component state that a remount would drop.
 */
function AgentsPage() {
  const search = useLocation({ select: (location) => location.search }) as AgentsSearch;
  const [middleTab, setMiddleTab] = useState("chat");
  const selected = search.team ?? search.agent ?? "none";
  return (
    <div>
      <output>{selected}</output>
      <button type="button" onClick={() => setMiddleTab("workflow")}>
        Workflow tab
      </button>
      <output>{middleTab}</output>
      <Outlet />
    </div>
  );
}

function CreateModal() {
  const search = useLocation({ select: (location) => location.search }) as CreateSearch;
  return (
    <CreateWorkspaceFrame
      initialType={search.type}
      templateId={search.template}
      parentId={search.parent}
      groupId={search.groupId}
    />
  );
}

const agentsRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: "/agents",
  validateSearch: (search: Record<string, unknown>) => ({
    team: typeof search.team === "string" ? search.team : undefined,
    agent: typeof search.agent === "string" ? search.agent : undefined,
  }),
  component: AgentsPage,
});

const createModalRoute = createRoute({
  getParentRoute: () => agentsRoute,
  path: "/new",
  validateSearch: (search: Record<string, unknown>) => ({
    type:
      search.type === "team"
        ? ("team" as const)
        : search.type === "agent"
          ? ("agent" as const)
          : undefined,
    template: typeof search.template === "string" ? search.template : undefined,
    parent: typeof search.parent === "string" ? search.parent : undefined,
    groupId: typeof search.groupId === "string" ? search.groupId : undefined,
  }),
  component: CreateModal,
});

function createAppRouter(initialPath: string) {
  return createRouter({
    routeTree: rootRoute.addChildren([agentsRoute.addChildren([createModalRoute])]),
    history: createMemoryHistory({ initialEntries: [initialPath] }),
  });
}

// The tracker records on onResolved, which the router emits only once React commits the page.
async function settled(router: AnyRouter, navigation: Promise<void>) {
  await navigation;
  await vi.waitFor(() =>
    expect(router.state.resolvedLocation?.href).toBe(router.state.location.href),
  );
}

describe("CreateWorkspaceFrame close", () => {
  it("offers installed Marketplace agent templates and prefills their fields", async () => {
    vi.clearAllMocks();
    const installation = {
      enabled: true,
      scope: "global",
      projectIds: [],
      agentIds: [],
    };
    marketplace.items = [
      {
        id: "mcp:browser",
        name: "Browser MCP",
        category: "mcp",
        installation,
        agentTemplate: null,
      },
      {
        id: "skill:ui",
        name: "UI Skill",
        category: "skill",
        installation,
        agentTemplate: null,
      },
      {
        id: "frontend-developer",
        name: "Frontend Developer",
        category: "agent-template",
        installation,
        agentTemplate: {
          role: "Frontend Developer",
          instructions: "Own the UI layer.",
          recommendedModel: null,
          recommendedHarness: null,
          recommendedTools: ["read", "edit"],
          recommendedSkillIds: ["skill:ui"],
          suggestedMcpServerIds: ["mcp:browser"],
          executionBehavior: "supervised",
          suggestedPermissions: [],
        },
      },
    ] as never;
    workspace.state = {
      agents: [],
      groups: [],
      messages: {},
      tasks: [],
      events: [],
      edges: [],
    } as never;
    workspace.addAgent.mockResolvedValue({ ok: true });
    try {
      const router = createAppRouter("/agents/new?type=agent");
      await router.load();
      await using _screen = await render(<RouterProvider router={router} />, { router: false });
      using _tracking = { [Symbol.dispose]: startMainAppLocationTracking(router) };
      const dialog = page.getByRole("dialog", { name: "New agent" });
      await expect.element(dialog).toBeInTheDocument();

      await userEvent.click(dialog.getByRole("combobox").first());
      const option = page.getByRole("option", { name: "Frontend Developer" });
      await expect.element(option).toBeVisible();
      await userEvent.click(option);

      expect(
        (dialog.getByRole("textbox", { name: "Name" }).element() as HTMLInputElement).value,
      ).toBe("Frontend Developer");
      expect(
        (
          dialog
            .getByRole("textbox", { name: "Job title (optional)" })
            .element() as HTMLInputElement
        ).value,
      ).toBe("Frontend Developer");

      for (let step = 0; step < 4; step += 1) {
        await userEvent.click(dialog.getByRole("button", { name: "Next" }));
      }
      await userEvent.click(page.getByRole("button", { name: "Create agent" }));
      await vi.waitFor(() => expect(workspace.addAgent).toHaveBeenCalledTimes(1));
      const created = workspace.addAgent.mock.calls[0]![0] as {
        readonly name: string;
        readonly role: string;
        readonly instructions: string;
        readonly tools: ReadonlyArray<string>;
        readonly skills: ReadonlyArray<string>;
        readonly mcpServers: ReadonlyArray<string>;
      };
      expect(created).toMatchObject({
        name: "Frontend Developer",
        role: "Frontend Developer",
        instructions: "Own the UI layer.",
        tools: ["read", "edit"],
        skills: ["UI Skill"],
        mcpServers: ["mcp:browser"],
      });
    } finally {
      marketplace.items = [] as never;
    }
  });

  it("creates a second team when every agent is already in one", async () => {
    vi.clearAllMocks();
    const existing = {
      ...workspace.state,
      groups: [teamOne],
      agents: [deputyAgent, teamCopy],
    } as unknown as AgentsWorkspaceState;
    workspace.state = existing as never;
    let state = existing;
    workspace.addTeam.mockImplementation(
      (input: {
        group: AgentsWorkspaceState["groups"][number];
        agents: AgentsWorkspaceState["agents"];
        leaderId: string;
      }) => {
        state = addTeamToState(state, input.group, input.agents, input.leaderId);
      },
    );

    const router = createAppRouter("/agents?team=team-one");
    await router.load();
    await using _screen = await render(<RouterProvider router={router} />, { router: false });
    using _tracking = { [Symbol.dispose]: startMainAppLocationTracking(router) };
    await settled(router, router.navigate({ href: "/agents/new?type=team" }));

    const dialog = page.getByRole("dialog", { name: "New team" });
    await expect.element(dialog).toBeInTheDocument();
    // No standalone agents exist, so the picker opens on the harness tab.
    await userEvent.fill(dialog.getByRole("textbox", { name: "Team name" }), "Team Two");
    await userEvent.fill(dialog.getByPlaceholder("What the team calls it, e.g. Alex"), "Alex");
    await userEvent.click(dialog.getByRole("button", { name: "Add to team" }));
    await expect.element(dialog.getByText("Alex", { exact: true })).toBeVisible();

    await userEvent.click(dialog.getByRole("button", { name: "Create team" }));
    await vi.waitFor(() => expect(workspace.addTeam).toHaveBeenCalledTimes(1));
    expect(state.groups).toHaveLength(2);
    expect(state.groups.map((group) => group.name)).toEqual(["Team One", "Team Two"]);
    expect(state.agents.filter((agent) => agent.groupId === state.groups[1]!.id)).toHaveLength(1);
  });
  it("closing with the X returns to the Agents page behind it", async () => {
    vi.clearAllMocks();
    const router = createAppRouter("/agents?team=team-one");
    await router.load();
    await using screen = await render(<RouterProvider router={router} />, { router: false });
    using _tracking = { [Symbol.dispose]: startMainAppLocationTracking(router) };
    const timeOrigin = performance.timeOrigin;

    await userEvent.click(screen.getByRole("button", { name: "Workflow tab" }));
    await expect.element(screen.getByText("workflow")).toBeInTheDocument();

    await settled(router, router.navigate({ href: "/agents/new?type=agent" }));
    const dialog = page.getByRole("dialog", { name: "New agent" });
    await expect.element(dialog).toBeInTheDocument();

    await userEvent.click(page.getByRole("button", { name: "Close" }));
    await expect.element(dialog).not.toBeInTheDocument();

    await vi.waitFor(() => expect(router.state.location.pathname).toBe("/agents"));
    await expect.element(screen.getByText("team-one")).toBeInTheDocument();
    await expect.element(screen.getByText("workflow")).toBeInTheDocument();
    expect(performance.timeOrigin).toBe(timeOrigin);
    expect(workspace.addAgent).not.toHaveBeenCalled();
  });

  it("closing with Esc returns to the Agents page behind it", async () => {
    vi.clearAllMocks();
    const router = createAppRouter("/agents?team=team-one");
    await router.load();
    await using screen = await render(<RouterProvider router={router} />, { router: false });
    using _tracking = { [Symbol.dispose]: startMainAppLocationTracking(router) };
    const timeOrigin = performance.timeOrigin;

    await userEvent.click(screen.getByRole("button", { name: "Workflow tab" }));
    await settled(router, router.navigate({ href: "/agents/new?type=agent" }));
    const dialog = page.getByRole("dialog", { name: "New agent" });
    await expect.element(dialog).toHaveFocus();

    await userEvent.keyboard("{Escape}");
    await expect.element(dialog).not.toBeInTheDocument();

    await vi.waitFor(() => expect(router.state.location.pathname).toBe("/agents"));
    await expect.element(screen.getByText("team-one")).toBeInTheDocument();
    await expect.element(screen.getByText("workflow")).toBeInTheDocument();
    expect(performance.timeOrigin).toBe(timeOrigin);
  });

  it("cancelling a team returns to the Agents page behind it", async () => {
    vi.clearAllMocks();
    const router = createAppRouter("/agents?team=team-one");
    await router.load();
    await using screen = await render(<RouterProvider router={router} />, { router: false });
    using _tracking = { [Symbol.dispose]: startMainAppLocationTracking(router) };
    const timeOrigin = performance.timeOrigin;

    await userEvent.click(screen.getByRole("button", { name: "Workflow tab" }));
    await settled(router, router.navigate({ href: "/agents/new?type=team" }));
    const dialog = page.getByRole("dialog", { name: "New team" });
    await expect.element(dialog).toBeInTheDocument();

    await userEvent.click(page.getByRole("button", { name: "Cancel" }));
    await expect.element(dialog).not.toBeInTheDocument();

    await vi.waitFor(() => expect(router.state.location.pathname).toBe("/agents"));
    await expect.element(screen.getByText("team-one")).toBeInTheDocument();
    await expect.element(screen.getByText("workflow")).toBeInTheDocument();
    expect(performance.timeOrigin).toBe(timeOrigin);
    expect(workspace.addTeam).not.toHaveBeenCalled();
  });

  it("a team menu creates the new agent inside that team", async () => {
    vi.clearAllMocks();
    workspace.state = {
      ...workspace.state,
      groups: [teamOne] as never,
      agents: [deputyAgent, teamCopy, standaloneCopy] as never,
    };
    workspace.addAgent.mockResolvedValue({ ok: true });

    const router = createAppRouter("/agents?team=team-one");
    await router.load();
    await using screen = await render(<RouterProvider router={router} />, { router: false });
    using _tracking = { [Symbol.dispose]: startMainAppLocationTracking(router) };
    await router.navigate({ href: "/agents/new?type=agent&groupId=team-one&parent=deputy" });

    await expect.element(page.getByRole("dialog", { name: "New agent" })).toBeInTheDocument();
    await userEvent.fill(screen.getByPlaceholder("Backend Platform Agent"), "Helper");
    for (let step = 0; step < 4; step += 1) {
      await userEvent.click(screen.getByRole("button", { name: "Next" }));
    }

    await expect
      .element(page.getByText("This agent joins Team One.", { exact: false }))
      .toBeVisible();
    await expect.element(page.getByText("Team member", { exact: true })).toBeVisible();

    await userEvent.click(page.getByRole("button", { name: "Create agent" }));
    await vi.waitFor(() => expect(workspace.addAgent).toHaveBeenCalledTimes(1));
    const created = workspace.addAgent.mock.calls[0]![0] as {
      readonly name: string;
      readonly groupId: string | null;
      readonly parentId: string | null;
    };
    expect(created).toMatchObject({
      name: "Helper",
      groupId: "team-one",
      parentId: "deputy",
    });
  });

  it("does not repeat a team member's name in a standalone parent list", async () => {
    vi.clearAllMocks();
    workspace.state = {
      ...workspace.state,
      groups: [teamOne] as never,
      agents: [deputyAgent, teamCopy, standaloneCopy] as never,
    };

    const router = createAppRouter("/agents?team=team-one");
    await router.load();
    await using screen = await render(<RouterProvider router={router} />, { router: false });
    using _tracking = { [Symbol.dispose]: startMainAppLocationTracking(router) };
    await router.navigate({ href: "/agents/new?type=agent" });

    await expect.element(page.getByRole("dialog", { name: "New agent" })).toBeInTheDocument();
    await userEvent.fill(
      page.getByRole("dialog", { name: "New agent" }).getByRole("textbox", { name: "Name" }),
      "Solo",
    );
    for (let step = 0; step < 4; step += 1) {
      await userEvent.click(screen.getByRole("button", { name: "Next" }));
    }

    // Only the standalone agent is offered; its same-named team copy stays out.
    await userEvent.click(page.getByRole("combobox").first());
    expect(page.getByRole("option", { name: /Agent A Test/ }).all()).toHaveLength(1);
    await expect.element(page.getByText("Standalone agent", { exact: true })).toBeVisible();
  });

  it("validates each step and lists what the last step is missing", async () => {
    vi.clearAllMocks();
    const viewport = { width: window.innerWidth, height: window.innerHeight };
    await page.viewport(1280, 900);
    await using _viewport = {
      [Symbol.asyncDispose]: () => page.viewport(viewport.width, viewport.height),
    };
    const router = createAppRouter("/agents?team=team-one");
    await router.load();
    await using _screen = await render(<RouterProvider router={router} />, { router: false });
    using _tracking = { [Symbol.dispose]: startMainAppLocationTracking(router) };
    await router.navigate({ href: "/agents/new?type=agent" });
    const dialog = page.getByRole("dialog", { name: "New agent" });
    await expect.element(dialog).toBeInTheDocument();

    // Next stays on Basics and marks the empty name.
    await userEvent.click(dialog.getByRole("button", { name: "Next" }));
    await expect.element(dialog.getByText("Step 1 of 5")).toBeVisible();
    await expect.element(dialog.getByText("Give the agent a name.")).toBeVisible();
    await vi.waitFor(() =>
      expect(dialog.getByRole("textbox", { name: "Name" }).element()).toHaveFocus(),
    );

    await userEvent.fill(dialog.getByRole("textbox", { name: "Name" }), "Solo");
    await userEvent.click(dialog.getByRole("button", { name: "Next" }));
    await expect.element(dialog.getByText("Step 2 of 5")).toBeVisible();

    // The technical fields are folded until asked for.
    await expect.element(dialog.getByText("Harness")).not.toBeVisible();
    await userEvent.click(dialog.getByText("Advanced", { exact: true }));
    await expect.element(dialog.getByText("Harness")).toBeVisible();

    // A provider without models cannot pass the model step.
    await userEvent.click(dialog.getByRole("combobox").first());
    await userEvent.click(page.getByRole("option", { name: "Provider Empty" }));
    await userEvent.click(dialog.getByRole("button", { name: "Next" }));
    await expect.element(dialog.getByText("Step 2 of 5")).toBeVisible();
    await expect.element(dialog.getByText(/This provider has no models/)).toBeVisible();

    // A forward jump is blocked on the step that has the error.
    await userEvent.click(dialog.getByRole("button", { name: /Placement/ }));
    await expect.element(dialog.getByText("Step 2 of 5")).toBeVisible();

    // Choose a valid provider and model, then jump to the last step.
    await userEvent.click(dialog.getByRole("combobox").first());
    await userEvent.click(page.getByRole("option", { name: "Provider One" }));
    await userEvent.click(dialog.getByRole("combobox").nth(1));
    await userEvent.click(page.getByRole("option", { name: "Model A" }));
    await userEvent.click(dialog.getByRole("button", { name: /Placement/ }));
    await expect.element(dialog.getByText("Step 5 of 5")).toBeVisible();
    await expect.element(dialog.getByRole("button", { name: "Create agent" })).toBeEnabled();
  });

  it("closing a direct /agents/new URL lands on /agents without reloading", async () => {
    vi.clearAllMocks();
    const router = createAppRouter("/agents/new?type=agent");
    await router.load();
    await using _screen = await render(<RouterProvider router={router} />, { router: false });
    using _tracking = { [Symbol.dispose]: startMainAppLocationTracking(router) };
    const timeOrigin = performance.timeOrigin;
    const dialog = page.getByRole("dialog", { name: "New agent" });
    await expect.element(dialog).toBeInTheDocument();

    // Custom configuration opens with an empty job title and no error before any interaction.
    const role = dialog
      .getByRole("textbox", { name: "Job title (optional)" })
      .element() as HTMLInputElement;
    expect(role.value).toBe("");
    await expect.element(dialog.getByText("Give the agent a name.")).not.toBeInTheDocument();

    // Leaving the name field shows the error; Next also shows it instead of advancing.
    await userEvent.click(dialog.getByRole("textbox", { name: "Name" }));
    await userEvent.click(role);
    await expect.element(dialog.getByText("Give the agent a name.")).toBeVisible();
    await userEvent.click(dialog.getByRole("button", { name: "Next" }));
    await expect.element(dialog.getByText("Give the agent a name.")).toBeVisible();

    await userEvent.click(page.getByRole("button", { name: "Close" }));
    await expect.element(dialog).not.toBeInTheDocument();

    await vi.waitFor(() => expect(router.state.location.pathname).toBe("/agents"));
    // The replace fallback leaves no modal entry for history to step back into.
    act(() => router.history.back());
    await vi.waitFor(() => expect(router.state.location.pathname).toBe("/agents"));
    expect(performance.timeOrigin).toBe(timeOrigin);
  });
});
const teamOne = {
  id: "team-one",
  name: "Team One",
  description: "",
  color: "#6366f1",
};

function fixtureAgent(id: string, name: string, groupId: string | null) {
  return {
    id,
    name,
    role: "Specialist",
    specialization: "",
    description: "",
    favorite: false,
    instructions: "",
    status: "idle",
    progress: 0,
    currentTask: "No active task",
    providerInstanceId: "provider-one",
    providerLabel: "Provider One",
    model: "model-a",
    harness: "ACP",
    tools: [],
    skills: [],
    mcpServers: [],
    mcpTools: [],
    integrations: [],
    memory: "project",
    executionMode: "supervised",
    maxDelegationDepth: 2,
    parentId: null,
    groupId,
    worktree: "",
    color: "#6366f1",
    x: 0,
    y: 0,
    createdAt: new Date(0).toISOString(),
  };
}

const deputyAgent = fixtureAgent("deputy", "Deputy", "team-one");
const teamCopy = fixtureAgent("team-copy", "Agent A Test", "team-one");
const standaloneCopy = fixtureAgent("standalone", "Agent A Test", null);
