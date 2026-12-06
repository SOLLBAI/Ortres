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

vi.mock("../chat/GlobalVoiceInputIndicator", () => ({
  GlobalVoiceInputIndicator: () => null,
}));

const { providerOptions, marketplace, selectConversation, workspace } = vi.hoisted(() => ({
  providerOptions: [
    { id: "provider-one", label: "Provider One", models: ["model-a"] as ReadonlyArray<string> },
  ],
  marketplace: { items: [] as ReadonlyArray<never> },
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
    workspace,
    providerOptions,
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

  it("closing a direct /agents/new URL lands on /agents without reloading", async () => {
    vi.clearAllMocks();
    const router = createAppRouter("/agents/new?type=agent");
    await router.load();
    await using _screen = await render(<RouterProvider router={router} />, { router: false });
    using _tracking = { [Symbol.dispose]: startMainAppLocationTracking(router) };
    const timeOrigin = performance.timeOrigin;
    const dialog = page.getByRole("dialog", { name: "New agent" });
    await expect.element(dialog).toBeInTheDocument();

    // Custom configuration opens with an empty Role and no error before any interaction.
    const role = dialog.getByRole("textbox", { name: "Role" }).element() as HTMLInputElement;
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
