import {
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
  Outlet,
  RouterProvider,
} from "@tanstack/react-router";
import { useEffect } from "react";
import { describe, expect, it, vi } from "vite-plus/test";
import { page } from "vite-plus/test/browser";
import "~/index.css";

import { act, render } from "../../test/render";
import { ChatRouteLayout } from "./ChatRouteLayout";
import { SidebarInset } from "./ui/sidebar";

vi.mock("./ThreadRouteView", () => ({ ThreadRouteView: () => null }));
vi.mock("./M3PluginSlotHost", () => ({ M3PluginSlotHost: () => null }));
vi.mock("./chat/GlobalVoiceInputIndicator", () => ({
  GlobalVoiceInputIndicator: () => null,
}));
vi.mock("./promptLinks/ThreadLinkPrompt", () => ({
  ThreadLinkPrompt: () => null,
}));

let agentsMounts = 0;

/** Stands in for the Agents page: a full-height inset with the header buttons the issue names. */
function AgentsPage() {
  useEffect(() => {
    agentsMounts += 1;
  }, []);
  return (
    <SidebarInset className="h-dvh">
      <header className="flex items-center gap-1">
        <button type="button" aria-label="New agent">
          +
        </button>
        <button type="button" aria-label="New agent team">
          Team
        </button>
      </header>
      <Outlet />
    </SidebarInset>
  );
}

function CreateModal() {
  return (
    <div role="dialog" aria-label="New agent">
      Create an agent
    </div>
  );
}

function ChatShell() {
  return (
    <div className="flex min-h-0 min-w-0 flex-1 flex-col">
      <ChatRouteLayout />
    </div>
  );
}

function createAppRouter(initialPath: string) {
  const rootRoute = createRootRoute({ component: Outlet });
  const chatRoute = createRoute({
    getParentRoute: () => rootRoute,
    id: "_chat",
    component: ChatShell,
  });
  const agentsRoute = createRoute({
    getParentRoute: () => chatRoute,
    path: "agents",
    component: AgentsPage,
  });
  const createRouteMatch = createRoute({
    getParentRoute: () => agentsRoute,
    path: "new",
    component: CreateModal,
  });
  return createRouter({
    routeTree: rootRoute.addChildren([
      chatRoute.addChildren([agentsRoute.addChildren([createRouteMatch])]),
    ]),
    history: createMemoryHistory({ initialEntries: [initialPath] }),
    // A crash must fail the test instead of turning into a negative assertion.
    disableGlobalCatchBoundary: true,
  });
}

describe("ChatRouteLayout create window over the Agents page", () => {
  it("keeps the Agents page mounted and its header buttons in place", async () => {
    agentsMounts = 0;
    await page.viewport(1280, 800);
    const router = createAppRouter("/agents");
    await router.load();
    await using screen = await render(<RouterProvider router={router} />, { router: false });

    const before = screen
      .getByRole("button", { name: "New agent" })
      .element()
      .getBoundingClientRect();
    expect(agentsMounts).toBe(1);

    await act(() => router.navigate({ href: "/agents/new?type=agent" }));
    await expect.element(page.getByRole("dialog", { name: "New agent" })).toBeInTheDocument();

    expect(agentsMounts).toBe(1);
    const during = screen
      .getByRole("button", { name: "New agent" })
      .element()
      .getBoundingClientRect();
    expect(during.top).toBe(before.top);
    expect(during.left).toBe(before.left);
    // One page background only: no extra full-height sibling squeezes the page.
    expect(screen.container.querySelectorAll('[data-slot="sidebar-inset"]').length).toBe(1);

    await act(() => router.history.back());
    await vi.waitFor(() => expect(router.state.location.pathname).toBe("/agents"));
    await expect.element(page.getByRole("dialog", { name: "New agent" })).not.toBeInTheDocument();

    expect(agentsMounts).toBe(1);
    const after = screen
      .getByRole("button", { name: "New agent" })
      .element()
      .getBoundingClientRect();
    expect(after.top).toBe(before.top);
    expect(after.left).toBe(before.left);
  });
});
